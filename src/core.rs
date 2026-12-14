use chrono::{DateTime, FixedOffset};
use reqwest::{Client, RequestBuilder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{env, time::Duration};

pub type Result<T> = std::result::Result<T, Error>;
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum Error {
    #[error("Invalid input: {0}")]
    InvalidInput(String),
    #[error("Place not found. Add the city or a more specific name.")]
    LocationNotFound,
    #[error("No usable route or departures found.")]
    NoRoute,
    #[error("Provider credentials are missing or rejected.")]
    AuthenticationError,
    #[error("Provider rate limit reached.")]
    RateLimited,
    #[error("Provider unavailable.")]
    ProviderUnavailable,
    #[error("Provider timed out.")]
    Timeout,
    #[error("Invalid provider response.")]
    InvalidProviderResponse,
    #[error("{0}")]
    AvoidList(String),
}
impl Error {
    pub fn fallback(&self) -> bool {
        matches!(
            self,
            Self::NoRoute
                | Self::RateLimited
                | Self::ProviderUnavailable
                | Self::Timeout
                | Self::InvalidProviderResponse
        )
    }
}
pub fn invalid(s: &str) -> Error {
    Error::InvalidInput(s.into())
}
pub fn timestamp(s: &str) -> Result<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(s).map_err(|_| {
        invalid("Supply an ISO timestamp with UTC offset, e.g. 2026-12-05T14:30:00+02:00.")
    })
}
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Digitransit,
    Imtakt,
    Transitous,
}
pub fn select(a: Option<&str>, b: Option<&str>) -> Provider {
    match (a, b) {
        (Some("FI"), Some("FI")) => Provider::Digitransit,
        (Some("DE"), Some("DE")) => Provider::Imtakt,
        _ => Provider::Transitous,
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct Place {
    pub id: String,
    pub name: String,
    pub display_name: String,
    pub latitude: f64,
    pub longitude: f64,
    pub country_code: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
}
impl Place {
    pub fn coords(&self) -> String {
        format!("{},{}", self.latitude, self.longitude)
    }
}
pub fn seconds(a: &str, b: &str) -> Result<i64> {
    let parse = |s| DateTime::parse_from_rfc3339(s).map_err(|_| Error::InvalidProviderResponse);
    Ok((parse(b)? - parse(a)?).num_seconds())
}
pub fn string<'a>(v: &'a Value, path: &str) -> Result<&'a str> {
    v.pointer(path)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or(Error::InvalidProviderResponse)
}
pub fn rows<'a>(v: &'a Value, path: &str) -> Result<&'a Vec<Value>> {
    v.pointer(path)
        .and_then(Value::as_array)
        .ok_or(Error::InvalidProviderResponse)
}
pub fn compact(mut v: Value) -> Value {
    if let Some(obj) = v.as_object_mut() {
        obj.retain(|_, v| !v.is_null());
    }
    v
}
pub fn setting(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}
pub fn number(key: &str, default: u64) -> Result<u64> {
    setting(key, &default.to_string())
        .parse()
        .ok()
        .filter(|n| *n > 0 && *n <= 86400)
        .ok_or_else(|| invalid(&format!("Invalid {key}")))
}
#[derive(Clone)]
pub struct Http {
    pub client: Client,
    pub photon: String,
    pub osrm: String,
    pub overpass: String,
    pub digi: String,
    pub imtakt: String,
    pub motis: String,
    pub key: Option<String>,
}
impl Http {
    pub fn new() -> Result<Self> {
        let client = Client::builder()
            .user_agent(setting(
                "HTTP_USER_AGENT",
                concat!(
                    "unified-routing-mcp/",
                    env!("CARGO_PKG_VERSION"),
                    " (+https://github.com/ISibboI/unified-routing-mcp)"
                ),
            ))
            .timeout(Duration::from_secs(number("REQUEST_TIMEOUT_SECONDS", 25)?))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| invalid("Invalid HTTP configuration"))?;
        Ok(Self {
            client,
            photon: setting("PHOTON_URL", "https://photon.komoot.io/api"),
            osrm: setting("OSRM_URL", "https://routing.openstreetmap.de"),
            overpass: setting("OVERPASS_URL", "https://overpass-api.de/api/interpreter"),
            digi: setting(
                "DIGITRANSIT_ROUTING_URL",
                "https://api.digitransit.fi/routing/v2/finland/gtfs/v1",
            ),
            imtakt: setting("IMTAKT_API_URL", "https://api.imtakt.dev"),
            motis: setting("TRANSITOUS_API_URL", "https://api.transitous.org/api"),
            key: env::var("DIGITRANSIT_API_KEY")
                .ok()
                .filter(|s| !s.is_empty()),
        })
    }
}
pub async fn fetch(req: RequestBuilder) -> Result<Value> {
    let response = req.send().await.map_err(|e| {
        if e.is_timeout() {
            Error::Timeout
        } else {
            Error::ProviderUnavailable
        }
    })?;
    match response.status().as_u16() {
        200..=299 => response.json().await.map_err(|e| {
            if e.is_timeout() {
                Error::Timeout
            } else {
                Error::InvalidProviderResponse
            }
        }),
        401 | 403 => Err(Error::AuthenticationError),
        429 => Err(Error::RateLimited),
        408 | 504 => Err(Error::Timeout),
        400 | 422 => Err(Error::InvalidProviderResponse),
        _ => Err(Error::ProviderUnavailable),
    }
}
