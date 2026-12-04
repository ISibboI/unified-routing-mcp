use crate::core::*;
use chrono::DateTime;
use serde_json::{Value, json};
use std::time::Instant;

#[derive(Clone, Copy)]
pub enum Task<'a> {
    Route { to: &'a Place, arrive: bool },
    Departures { limit: usize },
}

pub async fn transit(h: &Http, from: &Place, task: Task<'_>, at: &str) -> Result<Value> {
    let country = from.country_code.as_deref();
    let dest = match task {
        Task::Route { to, .. } => to.country_code.as_deref(),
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
        value["original_provider"] = json!(primary)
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
const PLAN: &str = r#"query($a:PlanLabeledLocationInput!,$b:PlanLabeledLocationInput!,$t:PlanDateTimeInput!){
 planConnection(origin:$a,destination:$b,dateTime:$t,first:1){
 routingErrors{code} edges{node{legs{mode distance headsign route{shortName} from{name stop{platformCode}} to{name stop{platformCode}} start{scheduledTime estimated{time}} end{scheduledTime estimated{time}} tripOnServiceDate{realTimeTripState{updated canceled}}}}}}}"#;
const BOARD: &str = r#"query($lat:Float!,$lon:Float!,$time:Long!){
 stopsByRadius(lat:$lat,lon:$lon,radius:650,first:8){edges{node{stop{name platformCode stoptimesWithoutPatterns(startTime:$time,numberOfDepartures:10,omitCanceled:false,omitNonPickups:true){serviceDay scheduledDeparture realtimeDeparture realtime realtimeState headsign trip{routeShortName}}}}}}}"#;
async fn digi(h: &Http, p: &Place, task: Task<'_>, at: &str) -> Result<Value> {
    let (document, vars) = match task {
        Task::Route { to, arrive } => {
            let when = if arrive {
                json!({"latestArrival":at})
            } else {
                json!({"earliestDeparture":at})
            };
            (PLAN, json!({"a":coord(p),"b":coord(to),"t":when}))
        }
        Task::Departures { .. } => (
            BOARD,
            json!({"lat":p.latitude,"lon":p.longitude,"time":timestamp(at)?.timestamp()}),
        ),
    };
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
    match task {
        Task::Route { to, .. } => {
            let edges = rows(&data, "/data/planConnection/edges")?;
            let first = edges.first().ok_or(Error::NoRoute)?;
            itinerary(p, to, Provider::Digitransit, rows(first, "/node/legs")?)
        }
        Task::Departures { limit } => {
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
        Task::Route { to, arrive } => {
            let to_id = station(h, to).await?;
            let v=fetch(h.client.post(format!("{}/v1/plan",h.imtakt)).json(&json!({"fromId":id,"toId":to_id,"direction":if arrive{"arrive"}else{"depart"},"at":at,"limit":1,"view":"full"}))).await?;
            let j = rows(&v, "/journeys")?.first().ok_or(Error::NoRoute)?;
            let mut result = itinerary(p, to, Provider::Imtakt, rows(j, "/legs")?)?;
            result["warnings"] = json!([
                "Station-to-station times. Access walks to the first and from the last station are excluded."
            ]);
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
        Task::Route { to, arrive } => {
            let v = fetch(h.client.get(format!("{}/v6/plan", h.motis)).query(&[
                ("fromPlace", p.coords()),
                ("toPlace", to.coords()),
                ("time", at.to_string()),
                ("arriveBy", arrive.to_string()),
                ("numItineraries", "1".into()),
            ]))
            .await?;
            let i = rows(&v, "/itineraries")?.first().ok_or(Error::NoRoute)?;
            itinerary(p, to, Provider::Transitous, rows(i, "/legs")?)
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
fn itinerary(p: &Place, to: &Place, provider: Provider, legs: &[Value]) -> Result<Value> {
    if legs.is_empty() {
        return Err(Error::NoRoute);
    }
    let mut out = Vec::new();
    for l in legs {
        let (
            mode,
            start,
            end,
            line,
            scheduled_dep,
            scheduled_arr,
            actual_dep,
            actual_arr,
            platform,
            alight,
            rt,
            cancel,
        ) = match provider {
            Provider::Digitransit => (
                string(l, "/mode")?,
                string(l, "/from/name")?,
                string(l, "/to/name")?,
                &l["route"]["shortName"],
                string(l, "/start/scheduledTime")?,
                string(l, "/end/scheduledTime")?,
                l.pointer("/start/estimated/time"),
                l.pointer("/end/estimated/time"),
                &l["from"]["stop"]["platformCode"],
                &l["to"]["stop"]["platformCode"],
                l.pointer("/tripOnServiceDate/realTimeTripState/updated")
                    == Some(&Value::Bool(true)),
                l.pointer("/tripOnServiceDate/realTimeTripState/canceled")
                    == Some(&Value::Bool(true)),
            ),
            Provider::Imtakt => (
                string(l, "/line/mode")?,
                string(l, "/origin/name")?,
                string(l, "/destination/name")?,
                &l["line"]["name"],
                string(l, "/plannedDeparture")?,
                string(l, "/plannedArrival")?,
                l.get("departure"),
                l.get("arrival"),
                &l["platform"],
                &l["arrivalPlatform"],
                l["realTime"] == true,
                l["cancelled"] == true,
            ),
            Provider::Transitous => (
                string(l, "/mode")?,
                string(l, "/from/name")?,
                string(l, "/to/name")?,
                &l["displayName"],
                string(l, "/scheduledStartTime")?,
                string(l, "/scheduledEndTime")?,
                l.get("startTime"),
                l.get("endTime"),
                &l["from"]["track"],
                &l["to"]["track"],
                l["realTime"] == true,
                l["cancelled"] == true,
            ),
        };
        let departure = actual_dep.and_then(Value::as_str).unwrap_or(scheduled_dep);
        let arrival = actual_arr.and_then(Value::as_str).unwrap_or(scheduled_arr);
        out.push(compact(json!({"mode":mode.to_lowercase(),"start":start,"end":end,"route":line,"headsign":l["headsign"],"platform":platform,"arrival_platform":alight,"departure_time":departure,"arrival_time":arrival,"duration_seconds":seconds(departure,arrival)?,"distance_meters":l["distance"],"realtime":rt,"scheduled_departure":(scheduled_dep!=departure).then_some(scheduled_dep),"scheduled_arrival":(scheduled_arr!=arrival).then_some(scheduled_arr),"delay_seconds":if rt{Some(seconds(scheduled_dep,departure)?)}else{None},"cancelled":cancel.then_some(true)})));
    }
    let dep = string(&out[0], "/departure_time")?;
    let arr = string(out.last().ok_or(Error::NoRoute)?, "/arrival_time")?;
    Ok(
        json!({"mode":"transit","origin":p.display_name,"destination":to.display_name,"departure_time":dep,"arrival_time":arr,"duration_seconds":seconds(dep,arr)?,"realtime":out.iter().any(|l|l["realtime"]==true),"legs":out}),
    )
}
