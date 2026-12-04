use serde_json::json;
use unified_routing_mcp::{
    core::*,
    transit::{Task, transit},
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
        let r = transit(
            &h,
            &p,
            Task::Route {
                to: &p,
                arrive: false,
            },
            AT,
        )
        .await
        .unwrap();
        assert_eq!(r["fallback_used"], country != "FR");
        assert_eq!(r["provider"], "transitous");
        assert_eq!(r["duration_seconds"], 900);
        assert_eq!(r["legs"][0]["delay_seconds"], 120);
        assert_eq!(r["legs"][0]["platform"], "2");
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
