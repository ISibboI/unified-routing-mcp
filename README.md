# unified-routing-mcp

A local Rust MCP server for walking, cycling, driving and public transport. The client supplies place names and a mode. The server resolves the endpoints and chooses a provider. It communicates over stdio and writes diagnostics to stderr.

| Tool | Example arguments |
|---|---|
| `find_place` | `{"query":"Kamppi","near":"Helsinki"}` |
| `route` | `{"origin":"Kamppi, Helsinki","destination":"Helsinki Airport","mode":"transit","arrival_time":"2026-12-05T14:30:00+02:00"}` |
| `nearby_places` | `{"location":"Kamppi metro station, Helsinki","category":"supermarket","walk_minutes":10}` |
| `departures` | `{"location":"Berlin Hauptbahnhof","limit":4}` |
| `list_avoided_lines` | `{}` |
| `avoid_line` | `{"line":"OB11","operator":"OnniBus","reason":"Long-distance coach, no space for a pram"}` |
| `unavoid_line` | `{"number":1}` |

Use ISO 8601 timestamps with a UTC offset or Z. Omit the time for now. Transit routes return up to `alternatives` itineraries (1–5, default 3) per provider query, sorted by arrival, each with its transfers and legs. Transit legs name the line, operator and, where the provider has one, its route ID. Geocoding uses the first match; include the city for ambiguous names and check the resolved endpoints. For nearby searches, ordinary distances are straight-line metres. With a walking limit, the server checks street routes to up to five nearby candidates. Street durations exclude live traffic.

## Providers

Photon resolves names and ISO country codes. FOSSGIS OSRM serves separate foot, bicycle and car profiles. Nearby search uses a bounded Photon category query, then Overpass when Photon returns no matches or is unavailable. Finnish domestic transit uses Digitransit. German domestic transit uses ImTakt and reports station-to-station times. Other, cross-border and unknown-country trips use Transitous. A national outage, timeout, rate limit, invalid response or empty result can trigger Transitous. Results identify a fallback. Missing credentials and invalid user inputs surface directly. Realtime estimates are included when provided.

Public services receive the requested locations. Use these defaults for light interactive use. For commercial use or higher volumes, configure appropriate endpoints, in particular a licensed MOTIS endpoint for transit. Public Transitous is for open-source noncommercial projects. See [attribution and provider policies](ATTRIBUTION.md).

## Avoid list

Lines the user prefers not to use, such as long-distance coaches that cannot take a pram, go in a TOML avoid list. Agents manage it with `list_avoided_lines`, `avoid_line` and `unavoid_line`, which check entries before saving, keep comments and formatting in the file, and replace it in one step. A file that is not valid TOML is never changed by them. The file can also be edited by hand. Routes using one are kept but carry `avoid_warnings` with the reason, so a client can still offer them when nothing better exists. The file is read for every route request, so edits take effect immediately. A missing file is an empty list. An unreadable file or invalid entry is reported in the route's `warnings`.

```toml
[[avoid]]
line = "OB11"            # line name as shown in route results
operator = "onnibus"     # optional, case-insensitive part of the operator name
mode = "bus"             # optional, a leg mode as shown in route results
provider = "digitransit" # optional: digitransit, imtakt or transitous
route_id = "MATKA:24577" # optional provider route ID, as shown in route results
reason = "Long-distance coach, no space for a pram"
```

Every given field must match. An entry needs a line, an operator or a route ID, and a reason. The file is `ROUTING_AVOID_LIST`, else `$XDG_CONFIG_HOME/unified-routing-mcp/avoid.toml`, else `~/.config/unified-routing-mcp/avoid.toml`.

With Digitransit the server plans twice: once without restrictions and once excluding the avoided lines, so the best routes without them are always included. Results are merged without duplicates. Line names are resolved to Digitransit route IDs and cached for `AVOID_ID_CACHE_SECONDS`. These IDs come from the operators' timetable data and can change; Digitransit silently ignores unknown IDs, so when an avoided line still appears in the restricted results, the server looks the IDs up again and retries once. ImTakt and Transitous cannot exclude lines; their routes are only marked.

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
| ROUTING_AVOID_LIST | `$XDG_CONFIG_HOME` or `~/.config` + `/unified-routing-mcp/avoid.toml` |
| AVOID_ID_CACHE_SECONDS | 86400 for Digitransit route IDs of avoided lines |
| RUST_LOG | info |

Run `cargo fmt --check`, `cargo clippy --locked --all-targets --all-features -- -D warnings`, and `cargo test --locked`. The ordinary tests use local fixtures and require no subscription or external services.

© [OpenStreetMap contributors](https://www.openstreetmap.org/copyright). Public transport data from [Digitransit](https://digitransit.fi/), [ImTakt](https://imtakt.dev/) and [Transitous and its data sources](https://transitous.org/sources/).

For opt-in end-to-end live checks, set the Digitransit key, run `cargo build --locked` and then `python3 scripts/smoke.py`. This contacts the real providers using public landmarks. CI runs offline provider fixtures instead.
