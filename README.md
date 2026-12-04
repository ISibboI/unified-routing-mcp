# unified-routing-mcp

A local Rust MCP server for walking, cycling, driving and public transport. The client supplies place names and a mode. The server resolves the endpoints and chooses a provider. It communicates over stdio and writes diagnostics to stderr.

| Tool | Example arguments |
|---|---|
| `find_place` | `{"query":"Kamppi","near":"Helsinki"}` |
| `route` | `{"origin":"Kamppi, Helsinki","destination":"Helsinki Airport","mode":"transit","arrival_time":"2026-12-05T14:30:00+02:00"}` |
| `nearby_places` | `{"location":"Kamppi metro station, Helsinki","category":"supermarket","walk_minutes":10}` |
| `departures` | `{"location":"Berlin Hauptbahnhof","limit":4}` |

Use ISO 8601 timestamps with a UTC offset or Z. Omit the time for now. Geocoding uses the first match; include the city for ambiguous names and check the resolved endpoints. For nearby searches, ordinary distances are straight-line metres. With a walking limit, the server checks street routes to up to five nearby candidates. Street durations exclude live traffic.

## Providers

Photon resolves names and ISO country codes. FOSSGIS OSRM serves separate foot, bicycle and car profiles. Nearby search uses a bounded Photon category query, then Overpass when Photon returns no matches or is unavailable. Finnish domestic transit uses Digitransit. German domestic transit uses ImTakt and reports station-to-station times. Other, cross-border and unknown-country trips use Transitous. A national outage, timeout, rate limit, invalid response or empty result can trigger Transitous. Results identify a fallback. Missing credentials and invalid user inputs surface directly. Realtime estimates are included when provided.

Public services receive the requested locations. Use these defaults for light interactive use. For commercial use or higher volumes, configure appropriate endpoints, in particular a licensed MOTIS endpoint for transit. Public Transitous is for open-source noncommercial projects. See [attribution and provider policies](ATTRIBUTION.md).

## Install and configure

Build with stable Rust using `cargo build --locked --release`. Install `target/release/unified-routing-mcp` in the environment where OpenClaw launches stdio servers. Put the Digitransit subscription key in your deployment's secret environment.

```json
{
  "mcp": {"servers": {"routing": {
    "command": "/usr/local/bin/unified-routing-mcp",
    "env": {"DIGITRANSIT_API_KEY":"${DIGITRANSIT_API_KEY}"},
    "requestTimeoutMs": 90000
  }}},
  "tools": {"alsoAllow":["routing__*"]}
}
```

Merge the example with your existing configuration. The key is needed for Finnish domestic transit. The other tools can operate without it.

| Variable | Default |
|---|---|
| DIGITRANSIT_API_KEY | unset |
| DIGITRANSIT_ROUTING_URL | https://api.digitransit.fi/routing/v2/finland/gtfs/v1 |
| IMTAKT_API_URL | https://api.imtakt.dev |
| TRANSITOUS_API_URL | https://api.transitous.org/api |
| PHOTON_URL | https://photon.komoot.io/api |
| OSRM_URL | https://routing.openstreetmap.de (FOSSGIS profile-prefix layout) |
| OVERPASS_URL | https://overpass-api.de/api/interpreter |
| HTTP_USER_AGENT | package name/version and project URL |
| REQUEST_TIMEOUT_SECONDS | 25 per HTTP request |
| CACHE_TTL_SECONDS | 3600 for geocoding and POIs; no transit response cache |
| RUST_LOG | info |

Run `cargo fmt --check`, `cargo clippy --locked --all-targets --all-features -- -D warnings`, and `cargo test --locked`. The ordinary tests use local fixtures and require no subscription or external services.

© [OpenStreetMap contributors](https://www.openstreetmap.org/copyright). Public transport data from [Digitransit](https://digitransit.fi/), [ImTakt](https://imtakt.dev/) and [Transitous and its data sources](https://transitous.org/sources/).

For opt-in end-to-end live checks, set the Digitransit key, run `cargo build --locked` and then `python3 scripts/smoke.py`. This contacts the real providers using public landmarks. CI runs offline provider fixtures instead.
