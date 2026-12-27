"""Calculate revenue once through the `revenue-dbt` service of a self-hosted stack.

Runs inside that service's container (.github/workflows/selfhost-boot.yml), which has its own token:
    docker compose ... exec -T revenue-dbt python - < dev/selfhost-revenue-check.py
It builds every table of the revenue project into the database revenue_b999999, which nothing reads.
"""

import json
import os
import sys
import time
import urllib.request

TOKEN = os.environ["WRAPT_DBT_SERVICE_TOKEN"]
RUN = {
    "build_db": "revenue_b999999",
    "command": {"name": "run"},
    "vars": {"raw_cutoff": "2100-01-01 00:00:00"},
    "timezone": "Europe/London",
    "settings": {"max_threads": "8", "max_memory_usage": "17179869184", "priority": "10"},
}


def call(method, path, body=None):
    request = urllib.request.Request(
        "http://127.0.0.1:8700" + path,
        json.dumps(body).encode() if body else None,
        method=method,
        headers={"Authorization": f"Bearer {TOKEN}"},
    )
    with urllib.request.urlopen(request, timeout=60) as answer:
        return json.load(answer)


run = call("POST", "/runs", RUN)["id"]
started = time.monotonic()
while (state := call("GET", f"/runs/{run}"))["state"] == "running":
    if time.monotonic() - started > 600:
        sys.exit("FAIL: the calculation did not end within 10 minutes")
    time.sleep(2)
if state["code"] != 0:
    sys.exit(f"FAIL: dbt ended with {state['code']}; see the logs of revenue-dbt")
results = call("GET", f"/runs/{run}/artefacts/run_results.json")["results"]
print(f"ok: {len(results)} tables and views calculated in {time.monotonic() - started:.0f} s")
