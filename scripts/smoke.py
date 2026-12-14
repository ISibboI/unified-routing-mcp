"""Opt-in live MCP tests with public landmarks. Run after cargo build."""
import argparse
import json
import subprocess
from datetime import datetime, timedelta, timezone

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="target/debug/unified-routing-mcp")
    args = parser.parse_args()
    with subprocess.Popen([args.binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as server:
        sequence = 0

        def send(message):
            server.stdin.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
            server.stdin.flush()

        def request(method, params):
            nonlocal sequence
            sequence += 1
            send({"id": sequence, "method": method, "params": params})
            for line in server.stdout:
                response = json.loads(line)
                if response.get("id") == sequence:
                    if "error" in response:
                        raise RuntimeError(response["error"])
                    return response["result"]
            raise RuntimeError("MCP server exited before replying")

        def call(name, **arguments):
            result = request("tools/call", {"name": name, "arguments": arguments})
            text = result["content"][0]["text"]
            if result.get("isError"):
                raise RuntimeError(f"{name}: {text}")
            return json.loads(text)

        request("initialize", {"protocolVersion": "2025-11-25", "capabilities": {},
                               "clientInfo": {"name": "live-smoke", "version": "1"}})
        send({"method": "notifications/initialized"})
        tools = request("tools/list", {})["tools"]
        assert {t["name"] for t in tools} == {"route", "find_place", "departures", "nearby_places", "list_avoided_lines", "avoid_line", "unavoid_line"}
        at = (datetime.now(timezone.utc) + timedelta(hours=1)).isoformat(timespec="seconds")
        for a, b, provider in [
            ("Helsinki Central Railway Station", "Helsinki Airport", "digitransit"),
            ("Berlin Hbf", "Berlin Alexanderplatz", "imtakt"),
            ("Paris Gare du Nord", "Versailles, France", "transitous"),
            ("Berlin Hbf", "Prague Main Station", "transitous"),
        ]:
            route = call("route", origin=a, destination=b, mode="transit", departure_time=at)
            assert route["provider"] == provider and route["itineraries"][0]["legs"], route
            print(f"PASS {a} → {b} ({provider})", flush=True)
        for mode in ["walk", "bike", "car"]:
            r = call("route", origin="Kamppi, Helsinki", destination="Helsinki Central Railway Station", mode=mode)
            assert r["mode"] == mode and r["duration_seconds"] > 0
        for location in ["Helsinki Central Railway Station", "Berlin Hbf", "Paris Gare du Nord"]:
            assert call("departures", location=location, limit=1)["departures"]
        result = call("nearby_places", location="Kamppi metro station, Helsinki", category="supermarket", walk_minutes=10, limit=1)
        assert 0 < result["places"][0]["walk_seconds"] <= 600
        print("PASS street modes, departures and verified supermarket walk")
        server.stdin.close()

if __name__ == "__main__":
    main()
