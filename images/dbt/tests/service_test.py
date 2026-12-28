"""Tests of images/dbt/service: `python3 images/dbt/tests/service_test.py`.

A stub stands in for dbt. It writes down how it was called, waits while a file named `hold` exists
and exits with the code in `code`. The real dbt is tested by service-build.sh.
"""

import http.client
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

SERVICE = Path(__file__).parents[1] / "service" / "wrapt_dbt_service.py"
TOKEN = "test-only-token-0123456789abcdef-0123"
STUB = """#!/bin/sh
printf '%s\\n' "$@" > "$STUB_DIR/arguments"
env | sort > "$STUB_DIR/environment"
echo $$ > "$STUB_DIR/pid"
[ -f "$STUB_DIR/stubborn" ] && trap '' INT
while [ -f "$STUB_DIR/hold" ]; do sleep 0.05; done
mkdir -p "$DBT_TARGET_PATH"
echo '{"nodes":{}}' > "$DBT_TARGET_PATH/manifest.json"
echo '{"results":[]}' > "$DBT_TARGET_PATH/run_results.json"
exit "$(cat "$STUB_DIR/code" 2>/dev/null || echo 0)"
"""


def request(**changes):
    return {
        "build_db": "revenue_b12",
        "command": {"name": "run"},
        "vars": {"raw_cutoff": "2026-07-01 09:58:00"},
        "timezone": "Europe/London",
        "settings": {"max_threads": "8", "max_memory_usage": "17179869184", "priority": "10"},
        **changes,
    }


class ServiceTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.dir = Path(directory.name)
        stub = self.dir / "bin" / "dbt"
        stub.parent.mkdir()
        stub.write_text(STUB)
        stub.chmod(0o755)
        self.start()

    def start(self, token=TOKEN):
        env = {
            **os.environ,
            "PATH": f"{self.dir / 'bin'}:{os.environ['PATH']}",
            "STUB_DIR": str(self.dir),
            "WRAPT_DBT_SERVICE_TOKEN": token,
            "WRAPT_DBT_SERVICE_LISTEN": "127.0.0.1:0",
            "WRAPT_DBT_SERVICE_DIR": str(self.dir / "runs"),
        }
        self.process = subprocess.Popen(
            [sys.executable, str(SERVICE)],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        self.addCleanup(self.close, self.process)
        ready = self.process.stdout.readline()
        self.port = int(ready.rsplit(" ", 1)[1]) if ready else None

    @staticmethod
    def close(process):
        # Asked to stop it ends its runs too. A run left over writes while the directory is removed.
        process.terminate()
        try:
            process.wait(20)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        process.stdout.close()
        process.stderr.close()

    def call(self, method, path, body=None, token=TOKEN, raw=None):
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=20)
        headers = {"Authorization": f"Bearer {token}"} if token else {}
        payload = raw if raw is not None else (json.dumps(body) if body is not None else None)
        connection.request(method, path, payload, headers)
        response = connection.getresponse()
        answer = json.loads(response.read())
        connection.close()
        return response.status, answer

    def hold(self):
        (self.dir / "hold").touch()

    def release(self):
        (self.dir / "hold").unlink()

    def begin(self, **changes):
        status, answer = self.call("POST", "/runs", request(**changes))
        self.assertEqual(status, 201, answer)
        return answer["id"]

    def finished(self, run_id):
        for _ in range(200):
            status, answer = self.call("GET", f"/runs/{run_id}")
            self.assertEqual(status, 200)
            if answer["state"] == "exited":
                return answer["code"]
            time.sleep(0.05)
        self.fail("the run did not end")

    def pid(self):
        """The process of the stub, once it runs."""
        for _ in range(200):
            path = self.dir / "pid"
            if path.exists() and path.read_text().strip():
                return int(path.read_text())
            time.sleep(0.05)
        self.fail("the stub did not start")

    def assert_gone(self, pid):
        with self.assertRaises(ProcessLookupError):
            os.kill(pid, 0)

    def test_a_run_from_start_to_cleanup(self):
        self.hold()
        run = self.begin()
        self.pid()
        self.assertEqual(self.call("GET", f"/runs/{run}"), (200, {"state": "running"}))
        self.assertEqual(self.call("GET", f"/runs/{run}/artefacts/manifest.json")[0], 404)
        self.release()
        self.assertEqual(self.finished(run), 0)
        self.assertEqual(
            self.call("GET", f"/runs/{run}/artefacts/manifest.json"), (200, {"nodes": {}})
        )
        self.assertEqual(
            self.call("GET", f"/runs/{run}/artefacts/run_results.json"), (200, {"results": []})
        )
        self.assertEqual(self.call("DELETE", f"/runs/{run}")[0], 200)
        self.assertEqual(self.call("GET", f"/runs/{run}")[1]["error"], "unknown_run")
        self.assertEqual(list((self.dir / "runs").iterdir()), [])
        self.assertEqual(self.call("DELETE", f"/runs/{run}")[0], 200, "harmless when it is gone")

    def test_dbt_gets_the_arguments_and_the_environment_of_the_run(self):
        for command, arguments in [
            ({"name": "run"}, ["run"]),
            ({"name": "test", "select": "tag:critical"}, ["test", "--select", "tag:critical"]),
            ({"name": "build", "exclude": "tag:real_data"}, ["build", "--exclude", "tag:real_data"]),
        ]:
            with self.subTest(command=command):
                self.finished(self.begin(command=command))
                called = (self.dir / "arguments").read_text().splitlines()
                self.assertEqual(
                    called, [*arguments, "--vars", '{"raw_cutoff": "2026-07-01 09:58:00"}']
                )
        environment = (self.dir / "environment").read_text()
        for line in [
            "DBT_BUILD_SCHEMA=revenue_b12",
            "DBT_REPORTING_TIMEZONE=Europe/London",
            "DBT_CLICKHOUSE_SETTING_MAX_THREADS=8",
            "DBT_CLICKHOUSE_SETTING_MAX_MEMORY_USAGE=17179869184",
            "DBT_CLICKHOUSE_SETTING_PRIORITY=10",
        ]:
            self.assertIn(f"{line}\n", environment)
        self.assertNotIn(TOKEN, environment)

    def test_a_failed_run_reports_its_code(self):
        (self.dir / "code").write_text("2")
        run = self.begin()
        self.assertEqual(self.finished(run), 2)
        self.assertEqual(self.call("GET", f"/runs/{run}/artefacts/run_results.json")[0], 200)

    def test_one_run_at_a_time_and_the_same_request_twice_is_one_run(self):
        self.hold()
        run = self.begin()
        self.assertEqual(self.begin(), run)
        for other in [
            {"build_db": "revenue_b13"},
            {"command": {"name": "test", "select": "tag:critical"}},
        ]:
            status, answer = self.call("POST", "/runs", request(**other))
            self.assertEqual((status, answer["error"]), (409, "busy"))
        self.release()
        self.finished(run)
        # A finished run that nobody cleaned up does not block the build database.
        again = self.begin()
        self.assertNotEqual(again, run)
        self.assertEqual(self.call("GET", f"/runs/{run}")[0], 404)

    def test_stop_ends_the_runs_of_that_build_only(self):
        self.hold()
        run = self.begin()
        pid = self.pid()
        self.assertEqual(self.call("POST", "/stop", {"build_db": "revenue_b1"})[0], 200)
        os.kill(pid, 0)
        self.assertEqual(self.call("POST", "/stop", {"build_db": "revenue_b12"})[0], 200)
        self.assert_gone(pid)
        self.assertEqual(self.call("GET", f"/runs/{run}")[0], 404)

    def test_a_run_that_ignores_the_first_signal_is_killed(self):
        (self.dir / "stubborn").touch()
        self.hold()
        self.begin()
        pid = self.pid()
        self.assertEqual(self.call("POST", "/stop", {"build_db": "revenue_b12"})[0], 200)
        self.assert_gone(pid)

    def test_nothing_works_without_the_token_except_health(self):
        self.assertEqual(self.call("GET", "/health", token=None), (200, {"status": "ok"}))
        for token in [None, "", "wrong", TOKEN[:-1], TOKEN + "x"]:
            for method, path in [
                ("POST", "/runs"),
                ("GET", "/runs/x"),
                ("DELETE", "/runs/x"),
                ("GET", "/runs/x/artefacts/manifest.json"),
                ("POST", "/stop"),
            ]:
                status, answer = self.call(method, path, request(), token=token)
                self.assertEqual((status, answer["error"]), (401, "unauthorized"), (token, path))
        self.assertFalse((self.dir / "arguments").exists())

    def test_it_runs_nothing_but_the_three_commands(self):
        refused = [
            {"build_db": "revenue_raw"},
            {"build_db": "default"},
            {"build_db": "revenue_b1; DROP DATABASE x"},
            {"build_db": "revenue_b1\n"},
            {"build_db": None},
            {"command": {"name": "run-operation"}},
            {"command": {"name": "run", "select": "x"}},
            {"command": {"name": "test"}},
            {"command": {"name": "test", "select": "--profiles-dir=/tmp"}},
            {"command": {"name": "test", "select": "$(id)"}},
            {"command": {"name": "build", "exclude": "a b"}},
            {"command": ["run"]},
            {"vars": {"raw_cutoff": "{{ env_var('DBT_CLICKHOUSE_PASSWORD') }}"}},
            {"vars": {"Raw-Cutoff": "1"}},
            {"vars": {"raw_cutoff": 1}},
            {"vars": []},
            {"settings": {"readonly": "0"}},
            {"settings": {"max_threads": "8, 9"}},
            {"timezone": "../../etc/passwd"},
            {"timezone": ""},
            {"environment": {"PATH": "/tmp"}},
        ]
        for change in refused:
            with self.subTest(change=change):
                status, answer = self.call("POST", "/runs", request(**change))
                self.assertEqual((status, answer["error"]), (400, "invalid_request"))
        self.assertEqual(self.call("POST", "/runs", raw="not json")[0], 400)
        self.assertEqual(self.call("POST", "/runs", raw="[]")[0], 400)
        self.assertEqual(self.call("POST", "/runs", raw=" " * (64 * 1024 + 1))[0], 413)
        self.assertEqual(self.call("GET", "/../../etc/passwd")[0], 404)
        run = self.begin()
        self.finished(run)
        for name in ["..%2f..%2fx", "manifest.json/..", "logs"]:
            self.assertEqual(self.call("GET", f"/runs/{run}/artefacts/{name}")[0], 404)

    def test_a_restart_forgets_the_runs_and_leaves_nothing_running(self):
        self.hold()
        run = self.begin()
        pid = self.pid()
        self.process.send_signal(signal.SIGTERM)
        self.assertEqual(self.process.wait(20), 0)
        self.assert_gone(pid)
        self.release()
        (self.dir / "runs" / "left-behind").mkdir(parents=True)
        self.start()
        self.assertEqual(self.call("GET", f"/runs/{run}")[1]["error"], "unknown_run")
        self.assertFalse((self.dir / "runs").exists())
        self.assertEqual(self.finished(self.begin()), 0)

    def test_a_short_token_is_refused_at_the_start(self):
        self.start(token="short")
        self.assertIsNone(self.port)
        self.assertNotEqual(self.process.wait(10), 0)
        self.assertNotIn("short", self.process.stderr.read())


if __name__ == "__main__":
    unittest.main()
