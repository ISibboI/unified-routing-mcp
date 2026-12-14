use crate::avoid::{AvoidList, Entry, mark};
use crate::core::*;
use chrono::DateTime;
use moka::future::Cache;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// Provider route IDs resolved for avoid list entries, by entry key.
pub type IdCache = Cache<String, Vec<String>>;
pub fn id_cache(ttl_seconds: u64) -> IdCache {
    Cache::builder()
        .max_capacity(256)
        .time_to_live(Duration::from_secs(ttl_seconds))
        .build()
}

#[derive(Clone, Copy)]
pub struct RouteRequest<'a> {
    pub to: &'a Place,
    pub arrive: bool,
    /// How many itineraries to ask each provider query for.
    pub alternatives: usize,
    pub avoid: &'a AvoidList,
    pub ids: &'a IdCache,
}

#[derive(Clone, Copy)]
pub enum Task<'a> {
    Route(RouteRequest<'a>),
    Departures { limit: usize },
}

pub async fn transit(h: &Http, from: &Place, task: Task<'_>, at: &str) -> Result<Value> {
    let country = from.country_code.as_deref();
    let dest = match task {
        Task::Route(r) => r.to.country_code.as_deref(),
        Task::Departures { .. } => country,
    };
    let primary = select(country, dest);
    let invoke = |p| async move {
        let now = Instant::now();
        let result = match p {
            Provider::Digitransit => digi(h, from, task, at).await,
            Provider::Imtakt => imtakt(h, from, task, at).await,
            Provider::Transitous => motis(h, from, task, at).await,
        };
        tracing::info!(provider=?p,milliseconds=now.elapsed().as_millis(),error=?result.as_ref().err(),"transit request");
        result
    };
    let (mut value, used) = match invoke(primary).await {
        Ok(v) => (v, primary),
        Err(e) if primary != Provider::Transitous && e.fallback() => {
            tracing::warn!(original=?primary,cause=%e,"trying Transitous");
            (invoke(Provider::Transitous).await?, Provider::Transitous)
        }
        Err(e) => return Err(e),
    };
    value["provider"] = json!(used);
    value["fallback_used"] = json!(used != primary);
    if used != primary {
        value["original_provider"] = json!(primary);
        value["provider_note"] = json!(
            "The national provider could not supply this result. The times and legs shown are from Transitous."
        );
    }
    if used == Provider::Transitous {
        value["attribution"] =
            json!("Transitous · https://transitous.org/sources/ · © OpenStreetMap contributors")
    }
    Ok(value)
}
fn coord(p: &Place) -> Value {
    json!({"label":p.display_name,"location":{"coordinate":{"latitude":p.latitude,"longitude":p.longitude}}})
}
const PLAN: &str = r#"query($a:PlanLabeledLocationInput!,$b:PlanLabeledLocationInput!,$t:PlanDateTimeInput!,$n:Int!,$p:PlanPreferencesInput){
 planConnection(origin:$a,destination:$b,dateTime:$t,first:$n,preferences:$p){
 routingErrors{code} edges{node{legs{mode distance headsign route{gtfsId shortName agency{name}} from{name stop{platformCode}} to{name stop{platformCode}} start{scheduledTime estimated{time}} end{scheduledTime estimated{time}} tripOnServiceDate{realTimeTripState{updated canceled}}}}}}}"#;
const ROUTES_BY_NAME: &str =
    r#"query($n:String!){routes(name:$n){gtfsId shortName mode agency{name}}}"#;
const AGENCY_ROUTES: &str = r#"{agencies{name routes{gtfsId mode}}}"#;
async fn digi_query(h: &Http, document: &str, vars: Value) -> Result<Value> {
    let key = h.key.as_ref().ok_or(Error::AuthenticationError)?;
    let data = fetch(
        h.client
            .post(&h.digi)
            .header("digitransit-subscription-key", key)
            .json(&json!({"query":document,"variables":vars})),
    )
    .await?;
    if data.get("errors").is_some() {
        return Err(Error::InvalidProviderResponse);
    }
    Ok(data)
}
/// Digitransit itineraries; `banned` route IDs are excluded by the provider.
async fn digi_plan(
    h: &Http,
    p: &Place,
    r: RouteRequest<'_>,
    at: &str,
    banned: &[String],
) -> Result<Vec<Value>> {
    let when = if r.arrive {
        json!({"latestArrival":at})
    } else {
        json!({"earliestDeparture":at})
    };
    let prefs = if banned.is_empty() {
        Value::Null
    } else {
        json!({"transit":{"filters":[{"exclude":[{"routes":banned}]}]}})
    };
    let data = digi_query(
        h,
        PLAN,
        json!({"a":coord(p),"b":coord(r.to),"t":when,"n":r.alternatives,"p":prefs}),
    )
    .await?;
    let mut out = Vec::new();
    for edge in rows(&data, "/data/planConnection/edges")? {
        out.extend(itinerary(Provider::Digitransit, rows(edge, "/node/legs")?)?);
    }
    Ok(out)
}
/// Digitransit route IDs for avoid list entries. With `refresh`, cached IDs
/// are looked up again. Returns the IDs and whether any came from the cache.
async fn digi_ids(
    h: &Http,
    cache: &IdCache,
    entries: &[&Entry],
    refresh: bool,
) -> Result<(Vec<String>, bool)> {
    let mut ids = Vec::new();
    let mut cached = false;
    let mut agencies: Option<Value> = None;
    for e in entries {
        let key = e.key();
        if refresh {
            cache.invalidate(&key).await;
        } else if let Some(found) = cache.get(&key).await {
            ids.extend(found);
            cached = true;
            continue;
        }
        let found: Vec<String> = if let Some(id) = &e.route_id {
            // Digitransit rejects the whole query for an ID without a feed
            // prefix ("Invalid FeedScopedId"); such an ID belongs to another
            // provider. Unknown well-formed IDs are silently ignored by it.
            let id = id.trim();
            match id.split_once(':') {
                Some((feed, rest)) if !feed.is_empty() && !rest.is_empty() => vec![id.to_owned()],
                _ => Vec::new(),
            }
        } else if let Some(line) = &e.line {
            let data = digi_query(h, ROUTES_BY_NAME, json!({"n":line.trim()})).await?;
            rows(&data, "/data/routes")?
                .iter()
                .filter(|r| {
                    r["shortName"].as_str().is_some_and(|n| e.line_matches(n))
                        && e.operator_matches(r.pointer("/agency/name").and_then(Value::as_str))
                        && r["mode"].as_str().is_some_and(|m| e.mode_matches(m))
                })
                .filter_map(|r| r["gtfsId"].as_str().map(str::to_owned))
                .collect()
        } else {
            if agencies.is_none() {
                agencies = Some(digi_query(h, AGENCY_ROUTES, json!({})).await?);
            }
            let data = agencies.as_ref().ok_or(Error::InvalidProviderResponse)?;
            let mut found = Vec::new();
            for a in rows(data, "/data/agencies")? {
                if e.operator_matches(a["name"].as_str()) {
                    for r in a["routes"].as_array().into_iter().flatten() {
                        if r["mode"].as_str().is_some_and(|m| e.mode_matches(m))
                            && let Some(id) = r["gtfsId"].as_str()
                        {
                            found.push(id.to_owned());
                        }
                    }
                }
            }
            found
        };
        cache.insert(key, found.clone()).await;
        ids.extend(found);
    }
    ids.sort();
    ids.dedup();
    Ok((ids, cached))
}
/// Plans with Digitransit twice when the avoid list applies: once without
/// restrictions and once excluding the avoided lines, so that the best
/// avoid-free itineraries are always among the results.
async fn digi_route(
    h: &Http,
    p: &Place,
    r: RouteRequest<'_>,
    at: &str,
) -> Result<(Vec<Value>, Vec<String>)> {
    let mut all = digi_plan(h, p, r, at, &[]).await?;
    let mut notes = Vec::new();
    let entries: Vec<&Entry> = r
        .avoid
        .entries
        .iter()
        .filter(|e| e.applies_to(Provider::Digitransit))
        .collect();
    if entries.is_empty() {
        return Ok((all, notes));
    }
    let avoid_free = async {
        let (ids, cached) = digi_ids(h, r.ids, &entries, false).await?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut clean = digi_plan(h, p, r, at, &ids).await?;
        // Route IDs can change with timetable updates. An avoided line in
        // the restricted results means a cached ID is stale.
        if cached && mark(r.avoid, Provider::Digitransit, &mut clean.clone()) > 0 {
            let (ids, _) = digi_ids(h, r.ids, &entries, true).await?;
            clean = digi_plan(h, p, r, at, &ids).await?;
        }
        Ok::<_, Error>(clean)
    };
    match avoid_free.await {
        Ok(clean) => all.extend(clean),
        Err(Error::NoRoute) => {}
        Err(e) => {
            tracing::warn!(cause=%e, "avoid-free Digitransit query failed");
            notes.push(format!(
                "Could not search for routes without the avoided lines ({e}); the routes shown may all use one."
            ));
        }
    }
    Ok((all, notes))
}
const BOARD: &str = r#"query($lat:Float!,$lon:Float!,$time:Long!){
 stopsByRadius(lat:$lat,lon:$lon,radius:650,first:8){edges{node{stop{name platformCode stoptimesWithoutPatterns(startTime:$time,numberOfDepartures:10,omitCanceled:false,omitNonPickups:true){serviceDay scheduledDeparture realtimeDeparture realtime realtimeState headsign trip{routeShortName}}}}}}}"#;
async fn digi(h: &Http, p: &Place, task: Task<'_>, at: &str) -> Result<Value> {
    match task {
        Task::Route(r) => {
            let (itineraries, notes) = digi_route(h, p, r, at).await?;
            routes(p, r, Provider::Digitransit, itineraries, notes)
        }
        Task::Departures { limit } => {
            let data = digi_query(
                h,
                BOARD,
                json!({"lat":p.latitude,"lon":p.longitude,"time":timestamp(at)?.timestamp()}),
            )
            .await?;
            let mut out = Vec::new();
            for edge in rows(&data, "/data/stopsByRadius/edges")? {
                let stop = &edge["node"]["stop"];
                for d in rows(stop, "/stoptimesWithoutPatterns")? {
                    let day = d["serviceDay"]
                        .as_i64()
                        .ok_or(Error::InvalidProviderResponse)?;
                    let clock = |field: &str| -> Result<String> {
                        DateTime::from_timestamp(
                            day + d[field].as_i64().ok_or(Error::InvalidProviderResponse)?,
                            0,
                        )
                        .map(|t| t.to_rfc3339())
                        .ok_or(Error::InvalidProviderResponse)
                    };
                    let rt = d["realtime"].as_bool() == Some(true);
                    out.push(board_row(
                        &stop["name"],
                        &d["trip"]["routeShortName"],
                        &d["headsign"],
                        &stop["platformCode"],
                        &clock("scheduledDeparture")?,
                        if rt {
                            Some(clock("realtimeDeparture")?)
                        } else {
                            None
                        },
                        d["realtimeState"] == "CANCELED",
                    )?);
                }
            }
            board(p, out, limit)
        }
    }
}
fn board_row(
    stop: &Value,
    line: &Value,
    direction: &Value,
    platform: &Value,
    scheduled: &str,
    estimated: Option<String>,
    cancelled: bool,
) -> Result<Value> {
    let delay = estimated
        .as_ref()
        .map(|t| seconds(scheduled, t))
        .transpose()?;
    Ok(compact(
        json!({"stop":stop,"route":line,"destination":direction,"platform":platform,"scheduled_time":scheduled,"realtime_time":estimated,"delay_seconds":delay,"cancelled":cancelled}),
    ))
}
fn board(p: &Place, mut items: Vec<Value>, limit: usize) -> Result<Value> {
    if items.is_empty() {
        return Err(Error::NoRoute);
    }
    items.sort_by_key(|r| {
        r.get("realtime_time")
            .unwrap_or(&r["scheduled_time"])
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
    });
    items.truncate(limit);
    Ok(json!({"location":p.display_name,"departures":items}))
}
async fn station(h: &Http, p: &Place) -> Result<String> {
    let data = fetch(
        h.client
            .post(format!("{}/v1/find", h.imtakt))
            .json(&json!({"lat":p.latitude,"lng":p.longitude,"limit":1})),
    )
    .await?;
    data.pointer("/best/stopId")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(Error::NoRoute)
}
async fn imtakt(h: &Http, p: &Place, task: Task<'_>, at: &str) -> Result<Value> {
    let id = station(h, p).await?;
    match task {
        Task::Route(r) => {
            let to_id = station(h, r.to).await?;
            let v=fetch(h.client.post(format!("{}/v1/plan",h.imtakt)).json(&json!({"fromId":id,"toId":to_id,"direction":if r.arrive{"arrive"}else{"depart"},"at":at,"limit":r.alternatives,"view":"full"}))).await?;
            let mut itineraries = Vec::new();
            for j in rows(&v, "/journeys")? {
                itineraries.extend(itinerary(Provider::Imtakt, rows(j, "/legs")?)?);
            }
            let notes = vec![
                "Station-to-station times. Access walks to the first and from the last station are excluded.".into(),
            ];
            let mut result = routes(p, r, Provider::Imtakt, itineraries, notes)?;
            result["attribution"] = v["attribution"].clone();
            Ok(result)
        }
        Task::Departures { limit } => {
            let mut url =
                reqwest::Url::parse(&h.imtakt).map_err(|_| invalid("Invalid IMTAKT_API_URL"))?;
            url.path_segments_mut()
                .map_err(|_| invalid("Invalid IMTAKT_API_URL"))?
                .pop_if_empty()
                .extend(["v1", "stops", &id, "board"]);
            let v = fetch(
                h.client
                    .get(url)
                    .query(&[("at", at), ("direction", "depart")]),
            )
            .await?;
            let mut out = Vec::new();
            for d in rows(&v, "/departures")? {
                out.push(board_row(
                    &v["stop"]["name"],
                    &d["line"]["name"],
                    &d["direction"],
                    &d["platform"],
                    string(d, "/plannedTime")?,
                    d["predictedTime"]
                        .as_str()
                        .filter(|_| d["realTime"] == true)
                        .map(str::to_owned),
                    d["cancelled"] == true || d["tripCancelled"] == true,
                )?);
            }
            let mut result = board(p, out, limit)?;
            result["attribution"] = v["attribution"].clone();
            Ok(result)
        }
    }
}
async fn motis(h: &Http, p: &Place, task: Task<'_>, at: &str) -> Result<Value> {
    match task {
        Task::Route(r) => {
            let v = fetch(h.client.get(format!("{}/v6/plan", h.motis)).query(&[
                ("fromPlace", p.coords()),
                ("toPlace", r.to.coords()),
                ("time", at.to_string()),
                ("arriveBy", r.arrive.to_string()),
                ("numItineraries", r.alternatives.to_string()),
            ]))
            .await?;
            let mut itineraries = Vec::new();
            for i in rows(&v, "/itineraries")? {
                itineraries.extend(itinerary(Provider::Transitous, rows(i, "/legs")?)?);
            }
            routes(p, r, Provider::Transitous, itineraries, Vec::new())
        }
        Task::Departures { limit } => {
            let v = fetch(h.client.get(format!("{}/v6/stoptimes", h.motis)).query(&[
                ("center", p.coords()),
                ("radius", "650".into()),
                ("time", at.to_string()),
                ("n", limit.to_string()),
            ]))
            .await?;
            let mut out = Vec::new();
            for d in rows(&v, "/stopTimes")? {
                let s = &d["place"];
                out.push(board_row(
                    &s["name"],
                    &d["displayName"],
                    &d["headsign"],
                    &s["track"],
                    string(s, "/scheduledDeparture")?,
                    s["departure"]
                        .as_str()
                        .filter(|_| d["realTime"] == true)
                        .map(str::to_owned),
                    d["cancelled"] == true || d["tripCancelled"] == true,
                )?);
            }
            board(p, out, limit)
        }
    }
}
struct LegFields<'a> {
    mode: &'a str,
    start: &'a str,
    end: &'a str,
    line: &'a Value,
    operator: &'a Value,
    route_id: &'a Value,
    scheduled_dep: &'a str,
    scheduled_arr: &'a str,
    actual_dep: Option<&'a Value>,
    actual_arr: Option<&'a Value>,
    platform: &'a Value,
    alight: &'a Value,
    rt: bool,
    cancel: bool,
}
/// Normalises one provider itinerary. Itineraries with a cancelled leg are
/// left out (`None`).
fn itinerary(provider: Provider, legs: &[Value]) -> Result<Option<Value>> {
    if legs.is_empty() {
        return Ok(None);
    }
    let mut out = Vec::new();
    for l in legs {
        let LegFields {
            mode,
            start,
            end,
            line,
            operator,
            route_id,
            scheduled_dep,
            scheduled_arr,
            actual_dep,
            actual_arr,
            platform,
            alight,
            rt,
            cancel,
        } = match provider {
            Provider::Digitransit => LegFields {
                mode: string(l, "/mode")?,
                start: string(l, "/from/name")?,
                end: string(l, "/to/name")?,
                line: &l["route"]["shortName"],
                operator: &l["route"]["agency"]["name"],
                route_id: &l["route"]["gtfsId"],
                scheduled_dep: string(l, "/start/scheduledTime")?,
                scheduled_arr: string(l, "/end/scheduledTime")?,
                actual_dep: l.pointer("/start/estimated/time"),
                actual_arr: l.pointer("/end/estimated/time"),
                platform: &l["from"]["stop"]["platformCode"],
                alight: &l["to"]["stop"]["platformCode"],
                rt: l.pointer("/tripOnServiceDate/realTimeTripState/updated")
                    == Some(&Value::Bool(true)),
                cancel: l.pointer("/tripOnServiceDate/realTimeTripState/canceled")
                    == Some(&Value::Bool(true)),
            },
            Provider::Imtakt => LegFields {
                mode: string(l, "/line/mode")?,
                start: string(l, "/origin/name")?,
                end: string(l, "/destination/name")?,
                line: &l["line"]["name"],
                operator: &l["line"]["operator"],
                route_id: &Value::Null,
                scheduled_dep: string(l, "/plannedDeparture")?,
                scheduled_arr: string(l, "/plannedArrival")?,
                actual_dep: l.get("departure"),
                actual_arr: l.get("arrival"),
                platform: &l["platform"],
                alight: &l["arrivalPlatform"],
                rt: l["realTime"] == true,
                cancel: l["cancelled"] == true,
            },
            Provider::Transitous => LegFields {
                mode: string(l, "/mode")?,
                start: string(l, "/from/name")?,
                end: string(l, "/to/name")?,
                line: if l["routeShortName"].as_str().is_some_and(|s| !s.is_empty()) {
                    &l["routeShortName"]
                } else {
                    &l["displayName"]
                },
                operator: &l["agencyName"],
                route_id: &l["routeId"],
                scheduled_dep: string(l, "/scheduledStartTime")?,
                scheduled_arr: string(l, "/scheduledEndTime")?,
                actual_dep: l.get("startTime"),
                actual_arr: l.get("endTime"),
                platform: &l["from"]["track"],
                alight: &l["to"]["track"],
                rt: l["realTime"] == true,
                cancel: l["cancelled"] == true,
            },
        };
        let departure = actual_dep.and_then(Value::as_str).unwrap_or(scheduled_dep);
        let arrival = actual_arr.and_then(Value::as_str).unwrap_or(scheduled_arr);
        if cancel {
            return Ok(None);
        }
        out.push(compact(json!({
            "mode":mode.to_lowercase(), "start":start, "end":end,
            "route":line, "operator":operator, "route_id":route_id, "headsign":l["headsign"], "platform":platform, "arrival_platform":alight,
            "departure_time":departure, "arrival_time":arrival,
            "duration_seconds":seconds(departure,arrival)?, "distance_meters":l["distance"],
            "realtime":rt,
            "scheduled_departure":(scheduled_dep!=departure).then_some(scheduled_dep),
            "scheduled_arrival":(scheduled_arr!=arrival).then_some(scheduled_arr),
            "delay_seconds":if rt{Some(seconds(scheduled_dep,departure)?)}else{None}
        })));
    }
    let dep = string(&out[0], "/departure_time")?;
    let arr = string(out.last().ok_or(Error::NoRoute)?, "/arrival_time")?;
    let vehicles = out
        .iter()
        .filter(|l| {
            !matches!(
                l["mode"].as_str(),
                Some("walk" | "bicycle" | "bike" | "car")
            )
        })
        .count();
    Ok(Some(
        json!({"departure_time":dep,"arrival_time":arr,"duration_seconds":seconds(dep,arr)?,"transfers":vehicles.saturating_sub(1),"realtime":out.iter().any(|l|l["realtime"]==true),"legs":out}),
    ))
}
/// Identifies an itinerary by its vehicle legs, to drop duplicates.
fn signature(it: &Value) -> String {
    let legs = it["legs"].as_array().map(Vec::as_slice).unwrap_or_default();
    let vehicles: Vec<String> = legs
        .iter()
        .filter(|l| l.get("route").is_some())
        .map(|l| format!("{}@{}", l["route"], l["departure_time"]))
        .collect();
    if vehicles.is_empty() {
        format!("{}-{}", it["departure_time"], it["arrival_time"])
    } else {
        vehicles.join("|")
    }
}
/// Builds a route result: drops duplicates, sorts by arrival, marks
/// itineraries that use avoided lines and adds notes.
fn routes(
    p: &Place,
    r: RouteRequest<'_>,
    provider: Provider,
    mut itineraries: Vec<Value>,
    mut notes: Vec<String>,
) -> Result<Value> {
    let mut seen = std::collections::HashSet::new();
    itineraries.retain(|it| seen.insert(signature(it)));
    if itineraries.is_empty() {
        return Err(Error::NoRoute);
    }
    let time = |it: &Value, k: &str| {
        it[k]
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
    };
    itineraries.sort_by(|a, b| {
        time(a, "arrival_time")
            .cmp(&time(b, "arrival_time"))
            .then(time(b, "departure_time").cmp(&time(a, "departure_time")))
    });
    let marked = mark(r.avoid, provider, &mut itineraries);
    notes.extend(r.avoid.problems.iter().cloned());
    if marked > 0 {
        notes.push(if marked == itineraries.len() {
            "Every route found uses a line on the avoid list; see avoid_warnings.".into()
        } else {
            "Routes with avoid_warnings use a line on the avoid list. Prefer the others unless they are clearly worse.".into()
        });
    }
    let mut result = json!({"mode":"transit","origin":p.display_name,"destination":r.to.display_name,"itineraries":itineraries});
    if !notes.is_empty() {
        result["warnings"] = json!(notes);
    }
    Ok(result)
}
