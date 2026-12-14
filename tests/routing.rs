use serde_json::json;
use unified_routing_mcp::{
    avoid::AvoidList,
    core::*,
    transit::{RouteRequest, Task, id_cache, transit},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};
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
#[test]
fn jurisdictions_and_clock() {
    for (a, b, provider) in [
        (Some("FI"), Some("FI"), Provider::Digitransit),
        (Some("DE"), Some("DE"), Provider::Imtakt),
        (Some("DE"), Some("CZ"), Provider::Transitous),
        (Some("FR"), Some("FR"), Provider::Transitous),
        (None, None, Provider::Transitous),
    ] {
        assert_eq!(select(a, b), provider)
    }
    assert!(timestamp("2026-12-05T14:30:00").is_err());
    assert_eq!(
        seconds("2026-12-05T14:30:00+02:00", "2026-12-05T13:00:00Z").unwrap(),
        1800
    );
}
#[test]
fn error_policy() {
    for e in [
        Error::RateLimited,
        Error::NoRoute,
        Error::Timeout,
        Error::InvalidProviderResponse,
        Error::ProviderUnavailable,
    ] {
        assert!(e.fallback())
    }
    for e in [
        invalid("time"),
        Error::LocationNotFound,
        Error::AuthenticationError,
    ] {
        assert!(!e.fallback())
    }
}
fn test_http(server: &MockServer) -> Http {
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
const AT: &str = "2026-12-05T14:30:00+02:00";
#[tokio::test]
async fn fallback_and_normalization() {
    for country in ["FI", "DE", "FR"] {
        let s = MockServer::start().await;
        let h = test_http(&s);
        if country != "FR" {
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(503))
                .expect(1)
                .mount(&s)
                .await;
        }
        let leg = json!({"mode":"RAIL","from":{"name":"A","track":"2"},"to":{"name":"B"},"realTime":true,"scheduledStartTime":"2026-12-05T12:30:00Z","startTime":"2026-12-05T12:32:00Z","scheduledEndTime":"2026-12-05T12:45:00Z","endTime":"2026-12-05T12:47:00Z","displayName":"R1"});
        Mock::given(path("/v6/plan"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"itineraries":[{"legs":[leg]}]})),
            )
            .expect(1)
            .mount(&s)
            .await;
        let p = place(country);
        let (avoid, ids) = (AvoidList::default(), id_cache(60));
        let r = transit(
            &h,
            &p,
            Task::Route(RouteRequest {
                to: &p,
                arrive: false,
                alternatives: 3,
                avoid: &avoid,
                ids: &ids,
            }),
            AT,
        )
        .await
        .unwrap();
        assert_eq!(r["fallback_used"], country != "FR");
        assert_eq!(r["provider"], "transitous");
        let it = &r["itineraries"][0];
        assert_eq!(it["duration_seconds"], 900);
        assert_eq!(it["transfers"], 0);
        assert_eq!(it["legs"][0]["delay_seconds"], 120);
        assert_eq!(it["legs"][0]["platform"], "2");
    }
}
#[tokio::test]
async fn authentication_error_stays_visible() {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&s)
        .await;
    let p = place("FI");
    assert_eq!(
        transit(&test_http(&s), &p, Task::Departures { limit: 3 }, AT)
            .await
            .unwrap_err(),
        Error::AuthenticationError
    );
}

#[tokio::test]
async fn finnish_departures_preserve_delays_and_cancellations() {
    let s = MockServer::start().await;
    let sample = json!({"name":"Asema","platformCode":"3","stoptimesWithoutPatterns":[{"serviceDay":1796335200,"scheduledDeparture":3600,"realtimeDeparture":3660,"realtime":true,"realtimeState":"UPDATED","headsign":"Airport","trip":{"routeShortName":"I"}},{"serviceDay":1796335200,"scheduledDeparture":3700,"realtimeDeparture":3700,"realtime":false,"realtimeState":"CANCELED","headsign":"Centre","trip":{"routeShortName":"P"}}]});
    Mock::given(method("POST"))
        .and(wiremock::matchers::header(
            "digitransit-subscription-key",
            "fixture",
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"data":{"stopsByRadius":{"edges":[{"node":{"stop":sample}}]}}}),
            ),
        )
        .mount(&s)
        .await;
    let v = transit(
        &test_http(&s),
        &place("FI"),
        Task::Departures { limit: 2 },
        AT,
    )
    .await
    .unwrap();
    let board = v["departures"].as_array().unwrap();
    assert_eq!(board[0]["delay_seconds"], 60);
    assert_eq!(board[0]["platform"], "3");
    assert_eq!(board[1]["cancelled"], true);
    assert!(board[1].get("realtime_time").is_none());
}
#[tokio::test]
async fn cross_border_does_not_contact_national_endpoints() {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&s)
        .await;
    Mock::given(method("GET"))
        .and(path("/v6/plan"))
        .and(wiremock::matchers::query_param("arriveBy", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"itineraries":[]})))
        .expect(1)
        .mount(&s)
        .await;
    let (avoid, ids) = (AvoidList::default(), id_cache(60));
    assert_eq!(
        transit(
            &test_http(&s),
            &place("DE"),
            Task::Route(RouteRequest {
                to: &place("CZ"),
                arrive: true,
                alternatives: 3,
                avoid: &avoid,
                ids: &ids,
            }),
            AT
        )
        .await
        .unwrap_err(),
        Error::NoRoute
    );
}

#[tokio::test]
async fn metro_search_and_walking_limit_are_verified_by_backends() {
    use unified_routing_mcp::osm::Osm;
    use wiremock::matchers::query_param;
    let s = MockServer::start().await;
    let mut h = test_http(&s);
    h.photon = s.uri();
    h.osrm = s.uri();
    let feature = |name: &str, key: &str, value: &str, lat: f64| json!({"properties":{"name":name,"osm_key":key,"osm_value":value,"osm_type":"N","osm_id":123,"city":"Helsinki","countrycode":"FI"},"geometry":{"coordinates":[24.9,lat]}});
    Mock::given(query_param("q", "kamppi, Helsinki"))
        .and(query_param("include", "osm.railway.station"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"features":[feature("Kamppi","railway","station",60.1)]})),
        )
        .expect(1)
        .mount(&s)
        .await;
    Mock::given(query_param("include", "osm.shop.supermarket"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"features":[feature("Nearby shop","shop","supermarket",60.101)]}),
        ))
        .expect(1)
        .mount(&s)
        .await;
    Mock::given(path("/routed-foot/route/v1/driving/24.9,60.1;24.9,60.101"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code":"Ok","routes":[{"distance":500,"duration":390}]})),
        )
        .expect(2)
        .mount(&s)
        .await;
    let osm = Osm::new(60);
    let p = osm
        .resolve(&h, "Kamppi metro station, Helsinki")
        .await
        .unwrap();
    let result = osm
        .walkable(&h, &p, "supermarket", 700, 10, 1)
        .await
        .unwrap();
    assert_eq!(result["places"][0]["walk_seconds"], 390);
    assert_eq!(result["places"][0]["distance_meters"], 500);
    let too_far = osm
        .walkable(&h, &p, "supermarket", 700, 5, 1)
        .await
        .unwrap();
    assert!(too_far["places"].as_array().unwrap().is_empty());
}
