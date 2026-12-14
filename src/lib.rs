pub mod avoid;
pub mod core;
pub mod osm;
pub mod transit;
use core::{Http, Result as RoutingResult, invalid, number, timestamp};
use osm::Osm;
use rmcp::{
    ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use transit::{IdCache, RouteRequest, Task, id_cache, transit};

#[derive(Deserialize, JsonSchema)]
pub struct Find {
    query: String,
    near: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Walk,
    Bike,
    Car,
    Transit,
}
#[derive(Deserialize, JsonSchema)]
pub struct Route {
    origin: String,
    destination: String,
    mode: Mode,
    departure_time: Option<String>,
    arrival_time: Option<String>,
    /// Transit only: how many alternative itineraries to look for, 1–5 (default 3).
    alternatives: Option<usize>,
}
#[derive(Deserialize, JsonSchema)]
pub struct Nearby {
    location: String,
    category: String,
    max_distance: Option<u32>,
    walk_minutes: Option<u32>,
    limit: Option<usize>,
}
#[derive(Deserialize, JsonSchema)]
pub struct Departures {
    location: String,
    time: Option<String>,
    limit: Option<usize>,
}
#[derive(Deserialize, JsonSchema)]
pub struct AvoidLine {
    /// Line name as shown in route results (the leg's `route`), e.g. "OB11".
    line: Option<String>,
    /// Part of the operator name as shown in route results, e.g. "OnniBus". Narrows a line name used in several regions.
    operator: Option<String>,
    /// Leg mode as shown in route results, e.g. "bus".
    mode: Option<String>,
    /// Only for this provider: "digitransit", "imtakt" or "transitous".
    provider: Option<core::Provider>,
    /// Provider route ID as shown in route results (the leg's `route_id`). Matches only that exact route.
    route_id: Option<String>,
    /// Why the user avoids this line, in their words, e.g. "Long-distance coach, no space for a pram".
    reason: String,
}
#[derive(Deserialize, JsonSchema)]
pub struct UnavoidLine {
    /// The entry's number as returned by list_avoided_lines.
    number: usize,
}
#[derive(Clone)]
pub struct Routing {
    http: Http,
    osm: Arc<Osm>,
    ids: IdCache,
    tool_router: ToolRouter<Self>,
}
fn answer(r: RoutingResult<Value>) -> std::result::Result<String, String> {
    r.map(|v| v.to_string()).map_err(|e| e.to_string())
}
fn when(dep: Option<String>, arr: Option<String>) -> RoutingResult<(String, bool)> {
    if dep.is_some() && arr.is_some() {
        return Err(invalid("Choose departure_time or arrival_time."));
    }
    let arrive = arr.is_some();
    let s = arr
        .or(dep)
        .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
    Ok((timestamp(&s)?.to_rfc3339(), arrive))
}
#[tool_router]
impl Routing {
    pub fn new() -> RoutingResult<Self> {
        let http = Http::new()?;
        if http.key.is_none() {
            tracing::warn!("Missing DIGITRANSIT_API_KEY; Finnish transit requires configuration")
        }
        Ok(Self {
            http,
            osm: Arc::new(Osm::new(number("CACHE_TTL_SECONDS", 3600)?)),
            ids: id_cache(number("AVOID_ID_CACHE_SECONDS", 86400)?),
            tool_router: Self::tool_router(),
        })
    }
    /// Find addresses, stations or landmarks by name. Optionally bias toward another named place.
    #[tool]
    async fn find_place(
        &self,
        Parameters(q): Parameters<Find>,
    ) -> std::result::Result<String, String> {
        answer(async{
 let near=match q.near{Some(s)=>Some(self.osm.resolve(&self.http,&s).await?),None=>None};
 Ok(json!({"places":self.osm.places(&self.http,&q.query,near.as_ref()).await?,"attribution":"© OpenStreetMap contributors"}))}.await)
    }
    /// Route between named places by walk, bike, car or transit. Times require an ISO date and UTC offset. Omit for now. Transit returns several itineraries; those using a line on the user's avoid list carry avoid_warnings with the reason.
    #[tool]
    async fn route(&self, Parameters(q): Parameters<Route>) -> std::result::Result<String, String> {
        answer(
            async {
                let (at, arrive) = when(q.departure_time, q.arrival_time)?;
                let a = self.osm.route_place(&self.http, &q.origin).await?;
                let b = self.osm.route_place(&self.http, &q.destination).await?;
                match q.mode {
                    Mode::Transit => {
                        let alternatives = q.alternatives.unwrap_or(3);
                        if !(1..=5).contains(&alternatives) {
                            return Err(invalid("Use alternatives 1–5."));
                        }
                        let avoid = avoid::load();
                        let request = RouteRequest {
                            to: &b,
                            arrive,
                            alternatives,
                            avoid: &avoid,
                            ids: &self.ids,
                        };
                        transit(&self.http, &a, Task::Route(request), &at).await
                    }
                    mode => {
                        self.osm
                            .street(
                                &self.http,
                                &a,
                                &b,
                                match mode {
                                    Mode::Walk => "walk",
                                    Mode::Bike => "bike",
                                    _ => "car",
                                },
                            )
                            .await
                    }
                }
            }
            .await,
        )
    }
    /// Find nearby places such as supermarkets or pharmacies. max_distance is metres. Set walk_minutes to return only places verified within that walking time.
    #[tool]
    async fn nearby_places(
        &self,
        Parameters(q): Parameters<Nearby>,
    ) -> std::result::Result<String, String> {
        answer(
            async {
                let p = self.osm.resolve(&self.http, &q.location).await?;
                let limit = q.limit.unwrap_or(4);
                if !(1..=15).contains(&limit) {
                    return Err(invalid("Use limit 1–15."));
                }
                if let Some(minutes) = q.walk_minutes {
                    if !(1..=60).contains(&minutes) {
                        return Err(invalid("Use walk_minutes 1–60."));
                    }
                    let radius = q.max_distance.unwrap_or((minutes * 100).min(5000));
                    self.osm
                        .walkable(&self.http, &p, &q.category, radius, minutes, limit)
                        .await
                } else {
                    self.osm
                        .nearby(
                            &self.http,
                            &p,
                            &q.category,
                            q.max_distance.unwrap_or(700),
                            limit,
                        )
                        .await
                }
            }
            .await,
        )
    }
    /// List the transit lines on the user's avoid list, numbered, with the reason for each.
    #[tool]
    async fn list_avoided_lines(&self) -> std::result::Result<String, String> {
        answer(avoid::list())
    }
    /// Add a transit line the user wants to avoid, with their reason. Routes using it are still shown but carry avoid_warnings. Take line, operator, mode and route_id from route results; a line name alone may match lines in other regions, so add the operator.
    #[tool]
    async fn avoid_line(
        &self,
        Parameters(q): Parameters<AvoidLine>,
    ) -> std::result::Result<String, String> {
        answer(avoid::add(avoid::Entry {
            number: 0,
            line: q.line,
            operator: q.operator,
            mode: q.mode,
            provider: q.provider,
            route_id: q.route_id,
            reason: q.reason,
        }))
    }
    /// Remove an entry from the avoid list by its number from list_avoided_lines.
    #[tool]
    async fn unavoid_line(
        &self,
        Parameters(q): Parameters<UnavoidLine>,
    ) -> std::result::Result<String, String> {
        answer(avoid::remove(q.number))
    }
    /// Upcoming public transport departures near a named place. Optional ISO time with UTC offset.
    #[tool]
    async fn departures(
        &self,
        Parameters(q): Parameters<Departures>,
    ) -> std::result::Result<String, String> {
        answer(
            async {
                let (at, _) = when(q.time, None)?;
                let limit = q.limit.unwrap_or(5);
                if !(1..=15).contains(&limit) {
                    return Err(invalid("Use limit 1–15"));
                }
                let p = self.osm.resolve(&self.http, &q.location).await?;
                transit(&self.http, &p, Task::Departures { limit }, &at).await
            }
            .await,
        )
    }
}
#[tool_handler(router = self.tool_router)]
impl ServerHandler for Routing {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions("Call route directly with place names. Use returned times, legs and warnings. Transit routes that use a line on the user's avoid list are marked with avoid_warnings; mention the reason when you suggest one. When the user says a line is unsuitable, add it with avoid_line, using values from the route results and their reason. For a walking-time limit use nearby_places with walk_minutes. Show attribution supplied with results.")
    }
}
