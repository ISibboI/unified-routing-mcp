use serde_json::{Value, json};
use unified_routing_mcp::{
    avoid::{AvoidList, parse},
    core::*,
    transit::{IdCache, RouteRequest, Task, id_cache, transit},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string_contains, method, path},
};

const AT: &str = "2026-12-05T14:30:00+02:00";
const LIST: &str = r#"
[[avoid]]
line = "650"
operator = "onnibus"
reason = "Long-distance coach, no space for a pram"
"#;

fn place(country: &str) -> Place {
    Place {
        id: "test".into(),
        name: "Station".into(),
        display_name: "Test Station".into(),
        latitude: 60.,
        longitude: 24.,
        country_code: Some(country.into()),
        kind: "station".into(),
    }
}
fn http(server: &MockServer) -> Http {
    Http {
        client: reqwest::Client::new(),
        digi: format!("{}/graphql", server.uri()),
        imtakt: server.uri(),
        motis: server.uri(),
        key: Some("fixture".into()),
        photon: String::new(),
        osrm: String::new(),
        overpass: String::new(),
    }
}
/// A Digitransit itinerary on one bus line, leaving at `dep` (minutes after 12:00 UTC).
fn digi_itinerary(line: &str, id: &str, agency: &str, dep: u32, minutes: u32) -> Value {
    let t = |m: u32| format!("2026-12-05T{:02}:{:02}:00Z", 12 + m / 60, m % 60);
    json!({"node":{"legs":[{"mode":"BUS","distance":30000.0,"headsign":"Turku",
        "route":{"gtfsId":id,"shortName":line,"agency":{"name":agency}},
        "from":{"name":"Kamppi","stop":{"platformCode":"5"}},"to":{"name":"Turku","stop":null},
        "start":{"scheduledTime":t(dep),"estimated":null},"end":{"scheduledTime":t(dep+minutes),"estimated":null},
        "tripOnServiceDate":null}]}})
}
fn plan(edges: Vec<Value>) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .set_body_json(json!({"data":{"planConnection":{"routingErrors":[],"edges":edges}}}))
}
async fn route(s: &MockServer, avoid: &AvoidList, ids: &IdCache) -> Result<Value> {
    let to = place("FI");
    transit(
        &http(s),
        &place("FI"),
        Task::Route(RouteRequest {
            to: &to,
            arrive: false,
            alternatives: 3,
            avoid,
            ids,
        }),
        AT,
    )
    .await
}

#[test]
fn avoid_list_parsing_reports_problems() {
    let list = parse(LIST, "test");
    assert_eq!(list.entries.len(), 1);
    assert!(list.problems.is_empty());

    let list = parse(
        "[[avoid]]\nreason = \"no matcher\"\n[[avoid]]\nline = \"1\"\nreason = \" \"\n[[avoid]]\nroute_id = \"HSL:1\"\nreason = \"ok\"",
        "test",
    );
    assert_eq!(list.entries.len(), 1);
    assert_eq!(list.problems.len(), 2);

    let broken = parse("[[avoid]]\nline = 650\nreason = \"x\"", "test");
    assert!(broken.entries.is_empty());
    assert!(broken.problems[0].contains("could not be read"));
    let unknown = parse("[[avoid]]\nlin = \"650\"\nreason = \"typo\"", "test");
    assert!(unknown.entries.is_empty() && !unknown.problems.is_empty());
}

#[test]
fn entries_match_transit_legs_only() {
    let e = &parse(LIST, "test").entries[0];
    let leg = |mode: &str, route: &str, op: &str| json!({"mode":mode,"route":route,"operator":op});
    assert!(e.matches(Provider::Digitransit, &leg("bus", "650", "OnniBus.com Oy")));
    assert!(!e.matches(Provider::Digitransit, &leg("bus", "65", "OnniBus.com Oy")));
    assert!(!e.matches(Provider::Digitransit, &leg("bus", "650", "HSL")));
    assert!(!e.matches(Provider::Digitransit, &leg("walk", "650", "OnniBus.com Oy")));
    let only_rail = parse(
        "[[avoid]]\nline = \"R\"\nmode = \"rail\"\nprovider = \"digitransit\"\nreason = \"x\"",
        "t",
    );
    let e = &only_rail.entries[0];
    assert!(e.matches(Provider::Digitransit, &leg("rail", "R", "VR")));
    assert!(!e.matches(Provider::Digitransit, &leg("bus", "R", "VR")));
    assert!(!e.matches(Provider::Transitous, &leg("rail", "R", "VR")));
}

#[tokio::test]
async fn digitransit_marks_avoided_lines_and_adds_avoid_free_routes() {
    let s = MockServer::start().await;
    Mock::given(body_string_contains("routes(name"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{"routes":[
            {"gtfsId":"MATKA:650","shortName":"650","mode":"BUS","agency":{"name":"OnniBus.com Oy"}},
            {"gtfsId":"Lahti:650","shortName":"650","mode":"BUS","agency":{"name":"LSL"}},
            {"gtfsId":"MATKA:6500","shortName":"6500","mode":"BUS","agency":{"name":"OnniBus.com Oy"}}]}})))
        .expect(1)
        .mount(&s)
        .await;
    Mock::given(body_string_contains("\"p\":null"))
        .respond_with(plan(vec![
            digi_itinerary("650", "MATKA:650", "OnniBus.com Oy", 0, 120),
            digi_itinerary("900", "MATKA:900", "Koiviston Auto", 30, 110),
        ]))
        .expect(2)
        .mount(&s)
        .await;
    Mock::given(body_string_contains("\"routes\":[\"MATKA:650\"]"))
        .respond_with(plan(vec![
            digi_itinerary("900", "MATKA:900", "Koiviston Auto", 30, 110),
            digi_itinerary("910", "MATKA:910", "Koiviston Auto", 60, 150),
        ]))
        .expect(2)
        .mount(&s)
        .await;
    let (avoid, ids) = (parse(LIST, "test"), id_cache(60));
    let r = route(&s, &avoid, &ids).await.unwrap();
    let its = r["itineraries"].as_array().unwrap();
    assert_eq!(its.len(), 3, "duplicates are merged: {r}");
    assert_eq!(its[0]["legs"][0]["route"], "650");
    assert!(
        its[0]["avoid_warnings"][0]
            .as_str()
            .unwrap()
            .contains("no space for a pram")
    );
    assert!(its[1].get("avoid_warnings").is_none());
    assert_eq!(its[1]["legs"][0]["route_id"], "MATKA:900");
    assert_eq!(its[1]["legs"][0]["operator"], "Koiviston Auto");
    assert!(
        r["warnings"][0]
            .as_str()
            .unwrap()
            .contains("Prefer the others")
    );
    // The second request reuses the cached route IDs: one lookup in total.
    route(&s, &avoid, &ids).await.unwrap();
}

#[tokio::test]
async fn stale_cached_route_ids_are_looked_up_again() {
    let s = MockServer::start().await;
    Mock::given(body_string_contains("routes(name"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{"routes":[
            {"gtfsId":"MATKA:new","shortName":"650","mode":"BUS","agency":{"name":"OnniBus.com Oy"}}]}})))
        .expect(1)
        .mount(&s)
        .await;
    let avoided = || digi_itinerary("650", "MATKA:new", "OnniBus.com Oy", 0, 120);
    Mock::given(body_string_contains("\"p\":null"))
        .respond_with(plan(vec![avoided()]))
        .mount(&s)
        .await;
    // Digitransit ignores unknown route IDs, so the line is not excluded.
    Mock::given(body_string_contains("MATKA:old"))
        .respond_with(plan(vec![avoided()]))
        .expect(1)
        .mount(&s)
        .await;
    Mock::given(body_string_contains("\"routes\":[\"MATKA:new\"]"))
        .respond_with(plan(vec![digi_itinerary(
            "900",
            "MATKA:900",
            "Koiviston Auto",
            30,
            110,
        )]))
        .expect(1)
        .mount(&s)
        .await;
    let (avoid, ids) = (parse(LIST, "test"), id_cache(60));
    ids.insert(avoid.entries[0].key(), vec!["MATKA:old".into()])
        .await;
    let r = route(&s, &avoid, &ids).await.unwrap();
    let its = r["itineraries"].as_array().unwrap();
    assert_eq!(its.len(), 2);
    assert!(its.iter().any(|i| i.get("avoid_warnings").is_none()));
}

#[tokio::test]
async fn avoid_free_query_failure_keeps_results() {
    let s = MockServer::start().await;
    Mock::given(body_string_contains("routes(name"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&s)
        .await;
    Mock::given(body_string_contains("\"p\":null"))
        .respond_with(plan(vec![digi_itinerary(
            "650",
            "MATKA:650",
            "OnniBus.com Oy",
            0,
            120,
        )]))
        .mount(&s)
        .await;
    let (avoid, ids) = (parse(LIST, "test"), id_cache(60));
    let r = route(&s, &avoid, &ids).await.unwrap();
    assert!(r["itineraries"][0]["avoid_warnings"].is_array());
    let warnings = r["warnings"].to_string();
    assert!(
        warnings.contains("Could not search for routes without"),
        "{warnings}"
    );
    assert!(warnings.contains("Every route found"), "{warnings}");
}

#[tokio::test]
async fn malformed_route_id_is_not_sent_to_digitransit() {
    let s = MockServer::start().await;
    Mock::given(body_string_contains("\"p\":null"))
        .respond_with(plan(vec![digi_itinerary(
            "650",
            "MATKA:650",
            "OnniBus.com Oy",
            0,
            120,
        )]))
        .expect(1)
        .mount(&s)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&s)
        .await;
    let avoid = parse("[[avoid]]\nroute_id = \"650\"\nreason = \"x\"", "test");
    route(&s, &avoid, &id_cache(60)).await.unwrap();
}

#[tokio::test]
async fn transitous_marks_without_a_second_query() {
    let s = MockServer::start().await;
    let leg = |line: &str, agency: &str, start: &str, end: &str| json!({"mode":"BUS","from":{"name":"A"},"to":{"name":"B"},"scheduledStartTime":start,"scheduledEndTime":end,"routeShortName":line,"displayName":format!("Bus {line}"),"agencyName":agency,"routeId":format!("x_{line}")});
    Mock::given(path("/v6/plan"))
        .and(wiremock::matchers::query_param("numItineraries", "3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"itineraries":[
            {"legs":[leg("650","Onnibus","2026-12-05T12:00:00Z","2026-12-05T14:00:00Z")]},
            {"legs":[{"mode":"WALK","from":{"name":"A"},"to":{"name":"C"},"scheduledStartTime":"2026-12-05T12:20:00Z","scheduledEndTime":"2026-12-05T12:30:00Z","distance":700},
                     leg("1","Arriva","2026-12-05T12:30:00Z","2026-12-05T13:00:00Z"),
                     leg("2","Arriva","2026-12-05T13:10:00Z","2026-12-05T14:30:00Z")]}]})))
        .expect(1)
        .mount(&s)
        .await;
    let to = place("SE");
    let (avoid, ids) = (parse(LIST, "test"), id_cache(60));
    let r = transit(
        &http(&s),
        &place("SE"),
        Task::Route(RouteRequest {
            to: &to,
            arrive: false,
            alternatives: 3,
            avoid: &avoid,
            ids: &ids,
        }),
        AT,
    )
    .await
    .unwrap();
    let its = r["itineraries"].as_array().unwrap();
    assert_eq!(its[0]["legs"][0]["route"], "650");
    assert!(its[0]["avoid_warnings"].is_array());
    assert_eq!(its[1]["transfers"], 1);
    assert!(its[1].get("avoid_warnings").is_none());
}
