# Data and service credits

The BSD-2-Clause license covers this program. Upstream data and services retain their own licenses. Display the returned attribution with routes and maps.

- Map and place data © [OpenStreetMap contributors](https://www.openstreetmap.org/copyright), ODbL. [Photon](https://github.com/komoot/photon#demo-server) provides OSM-based search under a reasonable-use demo policy.
- [FOSSGIS routing servers](https://routing.openstreetmap.de/about.html) provide OSRM street routes. The public service permits at most one request per second and prohibits heavy use and scraping. The service spaces OSM requests per process; operators running multiple instances must coordinate their combined load.
- Nearby places use the [Overpass API](https://dev.overpass-api.de/overpass-doc/en/preface/commons.html). Public capacity is shared. Cache repeated lookups and avoid bulk downloads.
- Finland routing and stop times use [Digitransit](https://www.digitransit.fi/en/developers/apis/) and its transport data providers including HSL and Fintraffic. Use a subscription key and follow the terms attached to the subscription.
- German timetable and realtime results come from [ImTakt](https://imtakt.dev/en/http-api). ImTakt identifies the applicable upstream credits in its response. Schedule data © DELFI e.V. (CC BY 4.0); realtime data where shown © gtfs.de (CC BY-SA 4.0).
- International transit uses [Transitous](https://transitous.org/) and [MOTIS](https://github.com/motis-project/motis). See the [underlying data providers and licenses](https://transitous.org/sources/), [API policy](https://transitous.org/api/), and [donation page](https://transitous.org/donate/). Preserve the source link in user-visible results. Identify the application and provide a contact URL. Public Transitous permits light, noncommercial open-source use; coordinate higher load with its operators.
