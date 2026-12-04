use crate::core::*;
use moka::future::Cache;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    sync::Mutex,
    time::{Instant, sleep_until},
};

pub struct Osm {
    geo: Cache<String, Vec<Place>>,
    poi: Cache<String, Value>,
    last: Mutex<Instant>,
}
impl Osm {
    pub fn new(ttl: u64) -> Self {
        let ttl = Duration::from_secs(ttl);
        Self {
            geo: Cache::builder().max_capacity(512).time_to_live(ttl).build(),
            poi: Cache::builder().max_capacity(128).time_to_live(ttl).build(),
            last: Mutex::new(Instant::now()),
        }
    }
    async fn pace(&self) {
        let mut next = self.last.lock().await;
        sleep_until(*next).await;
        *next = Instant::now() + Duration::from_secs(1);
    }
    pub async fn places(&self, h: &Http, text: &str, near: Option<&Place>) -> Result<Vec<Place>> {
        let text = text.trim();
        if text.is_empty() || text.len() > 300 {
            return Err(invalid(
                "Supply a place name or address of at most 300 bytes.",
            ));
        }
        let key = format!(
            "{}|{}",
            text.to_lowercase(),
            near.map(Place::coords).unwrap_or_default()
        );
        if let Some(v) = self.geo.get(&key).await {
            tracing::debug!("geocoding cache hit");
            return Ok(v);
        }
        tracing::debug!("geocoding cache miss");
        self.pace().await;
        // A free-text "Kamppi metro station" search can rank another station's
        // entrance first. Search for the station name with a railway filter.
        let (place, city) = text.split_once(',').unwrap_or((text, ""));
        let lower = place.trim().to_ascii_lowercase();
        let station = [" metro station", " subway station"]
            .iter()
            .find_map(|suffix| lower.strip_suffix(suffix))
            .filter(|name| !name.is_empty());
        let search = match station {
            Some(name) if !city.trim().is_empty() => format!("{name},{}", city),
            Some(name) => name.to_string(),
            None => text.to_string(),
        };
        let mut req = h
            .client
            .get(format!("{}/", h.photon.trim_end_matches('/')))
            .query(&[("q", search.as_str()), ("limit", "4"), ("lang", "en")]);
        if station.is_some() {
            req = req.query(&[("include", "osm.railway.station")]);
        }
        if let Some(p) = near {
            req = req.query(&[("lat", p.latitude), ("lon", p.longitude)])
        }
        let data = fetch(req).await?;
        let mut result = Vec::new();
        for f in rows(&data, "/features")? {
            let p = &f["properties"];
            let coords = &f["geometry"]["coordinates"];
            let Some((lat, lon)) = coords[1].as_f64().zip(coords[0].as_f64()) else {
                continue;
            };
            let title = p["name"].as_str().or(p["street"].as_str()).unwrap_or(text);
            let display = [
                Some(title),
                p["housenumber"].as_str(),
                p["city"].as_str(),
                p["country"].as_str(),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", ");
            result.push(Place {
                id: format!("{}{}", p["osm_type"].as_str().unwrap_or(""), p["osm_id"]),
                name: title.into(),
                display_name: display,
                latitude: lat,
                longitude: lon,
                country_code: p["countrycode"].as_str().map(str::to_uppercase),
                kind: p["osm_value"].as_str().unwrap_or("place").into(),
            });
        }
        self.geo.insert(key, result.clone()).await;
        Ok(result)
    }
    pub async fn resolve(&self, h: &Http, text: &str) -> Result<Place> {
        self.places(h, text, None)
            .await?
            .into_iter()
            .next()
            .ok_or(Error::LocationNotFound)
    }
    pub async fn route_place(&self, h: &Http, text: &str) -> Result<Place> {
        let mut place = self.resolve(h, text).await?;
        if place.kind != "aerodrome" {
            return Ok(place);
        }
        let terminals = self
            .photon_pois(h, &place, "aeroway", "terminal", 5000)
            .await?;
        let mut passenger = terminals.iter().filter(|(_, t)| {
            let name = t["name"].as_str().unwrap_or("").to_lowercase();
            ![
                "cargo",
                "freight",
                "business",
                "vip",
                "private",
                "military",
                "general aviation",
            ]
            .iter()
            .any(|word| name.contains(word))
        });
        let Some((_, terminal)) = passenger.next() else {
            return Err(invalid(
                "Specify the airport terminal or station to route to.",
            ));
        };
        if passenger.next().is_some() {
            return Err(invalid(
                "Several terminals were found. Specify the airport terminal or station.",
            ));
        }
        place.latitude = terminal["latitude"]
            .as_f64()
            .ok_or(Error::InvalidProviderResponse)?;
        place.longitude = terminal["longitude"]
            .as_f64()
            .ok_or(Error::InvalidProviderResponse)?;
        place.display_name = format!(
            "{} — {}",
            place.name,
            terminal["name"].as_str().unwrap_or("Terminal")
        );
        place.kind = "terminal".into();
        Ok(place)
    }
    pub async fn street(&self, h: &Http, a: &Place, b: &Place, mode: &str) -> Result<Value> {
        let profile = match mode {
            "walk" => "foot",
            "bike" => "bike",
            "car" => "car",
            _ => return Err(invalid("Unknown street mode")),
        };
        self.pace().await;
        let url = format!(
            "{}/routed-{profile}/route/v1/driving/{},{};{},{}",
            h.osrm.trim_end_matches('/'),
            a.longitude,
            a.latitude,
            b.longitude,
            b.latitude
        );
        let data = fetch(
            h.client
                .get(url)
                .query(&[("overview", "false"), ("steps", "false")]),
        )
        .await?;
        if matches!(data["code"].as_str(), Some("NoRoute" | "NoSegment")) {
            return Err(Error::NoRoute);
        }
        let r = rows(&data, "/routes")?.first().ok_or(Error::NoRoute)?;
        let meters = r["distance"]
            .as_f64()
            .ok_or(Error::InvalidProviderResponse)?
            .round() as u64;
        let secs = r["duration"]
            .as_f64()
            .ok_or(Error::InvalidProviderResponse)?
            .round() as u64;
        Ok(
            json!({"provider":"osrm","mode":mode,"origin":a.display_name,"destination":b.display_name,"duration_seconds":secs,"distance_meters":meters,"realtime":false,"fallback_used":false,"legs":[{"mode":mode,"start":a.name,"end":b.name,"duration_seconds":secs,"distance_meters":meters}],"attribution":"© OpenStreetMap contributors"}),
        )
    }
    pub async fn walkable(
        &self,
        h: &Http,
        origin: &Place,
        category: &str,
        radius: u32,
        minutes: u32,
        limit: usize,
    ) -> Result<Value> {
        let nearby = self.nearby(h, origin, category, radius, 5).await?;
        let mut verified = Vec::new();
        for candidate in rows(&nearby, "/places")? {
            let label = candidate["name"].as_str().unwrap_or(category);
            let dest = Place {
                name: label.into(),
                display_name: label.into(),
                latitude: candidate["latitude"]
                    .as_f64()
                    .ok_or(Error::InvalidProviderResponse)?,
                longitude: candidate["longitude"]
                    .as_f64()
                    .ok_or(Error::InvalidProviderResponse)?,
                ..origin.clone()
            };
            let route = match self.street(h, origin, &dest, "walk").await {
                Err(Error::NoRoute) => continue,
                other => other?,
            };
            if route["duration_seconds"]
                .as_u64()
                .is_some_and(|s| s <= u64::from(minutes) * 60)
            {
                let mut hit = candidate.clone();
                hit["distance_meters"] = route["distance_meters"].clone();
                hit["walk_seconds"] = route["duration_seconds"].clone();
                verified.push(hit);
                if verified.len() == limit {
                    break;
                }
            }
        }
        Ok(
            json!({"near":origin.display_name,"distance_type":"walking route","places":verified,"attribution":"© OpenStreetMap contributors"}),
        )
    }
    pub async fn nearby(
        &self,
        h: &Http,
        p: &Place,
        category: &str,
        radius: u32,
        limit: usize,
    ) -> Result<Value> {
        if !(1..=5000).contains(&radius) || !(1..=15).contains(&limit) {
            return Err(invalid("Use max_distance 1–5000 metres and limit 1–15."));
        }
        let (k, v) = match category {
            "supermarket" => ("shop", "supermarket"),
            "pharmacy" => ("amenity", "pharmacy"),
            "cafe" => ("amenity", "cafe"),
            "restaurant" => ("amenity", "restaurant"),
            "bakery" => ("shop", "bakery"),
            other => other.split_once('=').ok_or_else(|| {
                invalid("Use supermarket, pharmacy, cafe, restaurant, bakery or an OSM key=value.")
            })?,
        };
        for s in [k, v] {
            if s.is_empty()
                || s.len() > 50
                || !s
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_:-".contains(&c))
            {
                return Err(invalid("Invalid OSM category"));
            }
        }
        let key = format!("{}:{category}:{radius}:{limit}", p.coords());
        if let Some(v) = self.poi.get(&key).await {
            return Ok(v);
        }
        let mut places = match self.photon_pois(h, p, k, v, radius).await {
            Ok(places) => places,
            Err(e) if e.fallback() => Vec::new(),
            Err(e) => return Err(e),
        };
        if places.is_empty() {
            self.pace().await;
            let q = format!(
                "[out:json][timeout:18];nwr[\"{k}\"=\"{v}\"](around:{radius},{});out center tags;",
                p.coords()
            );
            let data = fetch(h.client.post(&h.overpass).form(&[("data", q)])).await?;
            if data.get("remark").is_some() {
                return Err(Error::ProviderUnavailable);
            }
            for e in rows(&data, "/elements")? {
                let pt = e.get("center").unwrap_or(e);
                let tags = &e["tags"];
                if let Some((lat, lon)) = pt["lat"].as_f64().zip(pt["lon"].as_f64()) {
                    places.push(poi(
                        p,
                        lat,
                        lon,
                        &tags["name"],
                        &tags["addr:street"],
                        &tags["addr:housenumber"],
                    ));
                }
            }
        }
        places.retain(|(meters, _)| *meters <= u64::from(radius));
        places.sort_by_key(|x| x.0);
        let out = json!({"near":p.display_name,"category":category,"distance_type":"straight-line","places":places.into_iter().take(limit).map(|x|x.1).collect::<Vec<_>>(),"attribution":"© OpenStreetMap contributors"});
        self.poi.insert(key, out.clone()).await;
        Ok(out)
    }
    async fn photon_pois(
        &self,
        h: &Http,
        p: &Place,
        key: &str,
        value: &str,
        radius: u32,
    ) -> Result<Vec<(u64, Value)>> {
        let dy = f64::from(radius) / 110_500.;
        let dx = dy / p.latitude.to_radians().cos().max(0.001);
        let bbox = format!(
            "{},{},{},{}",
            (p.longitude - dx).max(-180.),
            (p.latitude - dy).max(-90.),
            (p.longitude + dx).min(180.),
            (p.latitude + dy).min(90.)
        );
        self.pace().await;
        let response = fetch(
            h.client
                .get(format!("{}/", h.photon.trim_end_matches('/')))
                .query(&[
                    ("include", format!("osm.{key}.{value}")),
                    ("bbox", bbox),
                    ("lat", p.latitude.to_string()),
                    ("lon", p.longitude.to_string()),
                    ("limit", "15".into()),
                ]),
        )
        .await?;
        let mut matches = Vec::new();
        for f in rows(&response, "/features")? {
            let props = &f["properties"];
            let coords = &f["geometry"]["coordinates"];
            if props["osm_key"] != key || props["osm_value"] != value {
                continue;
            }
            if let Some((lat, lon)) = coords[1].as_f64().zip(coords[0].as_f64()) {
                let item = poi(
                    p,
                    lat,
                    lon,
                    &props["name"],
                    &props["street"],
                    &props["housenumber"],
                );
                if item.0 <= u64::from(radius) {
                    matches.push(item);
                }
            }
        }
        Ok(matches)
    }
}
fn poi(
    origin: &Place,
    lat: f64,
    lon: f64,
    name: &Value,
    street: &Value,
    house: &Value,
) -> (u64, Value) {
    let meters = distance(origin.latitude, origin.longitude, lat, lon);
    (
        meters,
        compact(
            json!({"name":name,"latitude":lat,"longitude":lon,"distance_meters":meters,"street":street,"house_number":house}),
        ),
    )
}
fn distance(a: f64, b: f64, c: f64, d: f64) -> u64 {
    let h = ((c - a).to_radians() / 2.).sin().powi(2)
        + a.to_radians().cos() * c.to_radians().cos() * ((d - b).to_radians() / 2.).sin().powi(2);
    (12_742_000. * h.clamp(0., 1.).sqrt().asin()).round() as u64
}
