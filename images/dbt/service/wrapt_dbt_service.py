"""Runs dbt when the Wrapt server asks for it.

An installation has no Docker access for the server, so the wrapt-dbt image also starts as this
small service next to it (`revenue-dbt` in compose.selfhost.yaml). It is reachable inside the
Compose network only, needs a token for everything except `GET /health`, and can do one thing: run
one of three dbt commands of the built-in project against a build database. Standard library only.

    POST   /runs                       start a run -> 201 {"id": ...}
    GET    /runs/<id>                  {"state": "running"} or {"state": "exited", "code": 0}
    GET    /runs/<id>/artefacts/<file> manifest.json or run_results.json
    DELETE /runs/<id>                  forget a run, ending it first
    POST   /stop {"build_db": ...}     end every run of a build database

A restart forgets every run: `GET /runs/<id>` then answers 404 `unknown_run`, and the server starts
the step again.
"""

import hmac
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import threading
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

MAX_BODY = 64 * 1024
MIN_TOKEN = 32
ARTEFACTS = ("manifest.json", "run_results.json")
# How long dbt may take to cancel its queries before it is killed.
GRACE_SECONDS = 5

BUILD_DB = re.compile(r"(?:[a-z0-9_]{1,60}_)?revenue_b[0-9]{1,10}", re.ASCII)
SELECTOR = re.compile(r"[A-Za-z0-9_][A-Za-z0-9_:.]{0,99}", re.ASCII)
TIMEZONE = re.compile(r"[A-Za-z][A-Za-z0-9_+/-]{0,63}", re.ASCII)
VAR_NAME = re.compile(r"[a-z][a-z0-9_]{0,63}", re.ASCII)
VAR_VALUE = re.compile(r"[A-Za-z0-9_:.,+/ -]{0,200}", re.ASCII)
SETTING = re.compile(r"[0-9]{1,20}", re.ASCII)
SETTINGS = {
    "max_threads": "DBT_CLICKHOUSE_SETTING_MAX_THREADS",
    "max_memory_usage": "DBT_CLICKHOUSE_SETTING_MAX_MEMORY_USAGE",
    "priority": "DBT_CLICKHOUSE_SETTING_PRIORITY",
}


class Refused(Exception):
    """A request that is answered with an error: a status, a code and a sentence."""

    def __init__(self, status, code, detail):
        super().__init__(detail)
        self.status, self.code, self.detail = status, code, detail


def bad(detail):
    return Refused(400, "invalid_request", detail)


def text(value, pattern, name):
    if not isinstance(value, str) or not pattern.fullmatch(value):
        raise bad(f"{name} is not allowed")
    return value


def only(body, allowed, name):
    if not isinstance(body, dict):
        raise bad(f"{name} must be an object")
    unknown = sorted(set(body) - set(allowed))
    if unknown:
        raise bad(f"{name} has unknown fields")
    return body


def dbt_arguments(command):
    """The arguments of dbt. They are built here; nothing of the caller is a flag."""
    only(command, ("name", "select", "exclude"), "command")
    name = command.get("name")
    if name == "run" and set(command) == {"name"}:
        return ["run"]
    if name == "test" and set(command) == {"name", "select"}:
        return ["test", "--select", text(command["select"], SELECTOR, "select")]
    if name == "build" and set(command) == {"name", "exclude"}:
        return ["build", "--exclude", text(command["exclude"], SELECTOR, "exclude")]
    raise bad("command is not one of run, test and build")


def parse_run(body):
    """`(build database, dbt arguments, environment of the run)` of a `POST /runs` body."""
    only(body, ("build_db", "command", "vars", "timezone", "settings"), "the request")
    build_db = text(body.get("build_db"), BUILD_DB, "build_db")
    arguments = dbt_arguments(body.get("command"))
    variables = body.get("vars", {})
    if not isinstance(variables, dict):
        raise bad("vars must be an object")
    for name, value in variables.items():
        text(name, VAR_NAME, "the name of a variable")
        text(value, VAR_VALUE, "the value of a variable")
    settings = only(body.get("settings", {}), SETTINGS, "settings")
    env = {
        "DBT_BUILD_SCHEMA": build_db,
        "DBT_REPORTING_TIMEZONE": text(body.get("timezone"), TIMEZONE, "timezone"),
    }
    for name, value in settings.items():
        env[SETTINGS[name]] = text(value, SETTING, "the value of a setting")
    arguments += ["--vars", json.dumps(variables, sort_keys=True)]
    return build_db, arguments, env


class Run:
    """One dbt process with a directory of its own."""

    def __init__(self, root, build_db, arguments, env):
        self.id = uuid.uuid4().hex
        self.build_db = build_db
        self.arguments = arguments
        self.directory = root / self.id
        self.directory.mkdir(parents=True)
        # Its output goes to the log of the container. A session of its own, so that everything it
        # starts can be ended with it.
        self.process = subprocess.Popen(
            ["dbt", *arguments],
            env={
                **os.environ,
                **env,
                "DBT_TARGET_PATH": str(self.directory / "target"),
                "DBT_LOG_PATH": str(self.directory / "logs"),
            },
            stdin=subprocess.DEVNULL,
            start_new_session=True,
        )

    def code(self):
        """The exit code, or None while it runs. A signal gives 128 + its number, like Docker."""
        code = self.process.poll()
        return 128 - code if code is not None and code < 0 else code

    def end(self):
        """Ends the process and everything it started. SIGINT lets dbt cancel its queries."""
        for number in (signal.SIGINT, signal.SIGKILL):
            # Its number may belong to another process once it has ended.
            if self.process.poll() is not None:
                return
            try:
                os.killpg(self.process.pid, number)
                self.process.wait(GRACE_SECONDS)
            except (ProcessLookupError, subprocess.TimeoutExpired):
                continue
        if self.process.poll() is None:
            raise Refused(500, "still_running", "the run could not be ended")

    def forget(self):
        self.end()
        shutil.rmtree(self.directory, ignore_errors=True)


class Runs:
    """The runs this process knows. At most one is running."""

    def __init__(self, root):
        self.root = root
        self.lock = threading.Lock()
        self.known = {}

    def start(self, body):
        build_db, arguments, env = parse_run(body)
        with self.lock:
            for run in list(self.known.values()):
                running = run.code() is None
                if running and run.build_db == build_db and run.arguments == arguments:
                    # The server asks again when it did not hear the first answer.
                    return run.id
                if running:
                    raise Refused(409, "busy", "another run is not finished")
                if run.build_db == build_db:
                    del self.known[run.id]
                    run.forget()
            run = Run(self.root, build_db, arguments, env)
            self.known[run.id] = run
            return run.id

    def get(self, run_id):
        with self.lock:
            run = self.known.get(run_id)
        if run is None:
            raise Refused(404, "unknown_run", "this service does not know the run")
        return run

    def artefact(self, run_id, name):
        run = self.get(run_id)
        if name not in ARTEFACTS or run.code() is None:
            raise Refused(404, "no_artefact", "there is no such file yet")
        try:
            return (run.directory / "target" / name).read_bytes()
        except OSError as error:
            raise Refused(404, "no_artefact", "dbt did not write the file") from error

    def forget(self, run_id):
        with self.lock:
            run = self.known.get(run_id)
            if run is not None:
                run.forget()
                del self.known[run_id]

    def stop(self, body):
        only(body, ("build_db",), "the request")
        build_db = text(body.get("build_db"), BUILD_DB, "build_db")
        with self.lock:
            for run in list(self.known.values()):
                if run.build_db == build_db:
                    run.forget()
                    del self.known[run.id]

    def stop_all(self):
        with self.lock:
            for run in self.known.values():
                run.forget()
            self.known.clear()


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "wrapt-dbt"
    sys_version = ""
    timeout = 30

    def log_message(self, format, *args):
        """No line per request: the server asks every 15 seconds."""

    def answer(self, status, body=None, raw=None):
        payload = raw if raw is not None else json.dumps(body or {}).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        if self.close_connection:
            self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(payload)

    def authorise(self):
        given = self.headers.get("Authorization", "")
        expected = f"Bearer {self.server.token}"
        if not hmac.compare_digest(given.encode(), expected.encode()):
            raise Refused(401, "unauthorized", "the token is missing or wrong")

    def body(self):
        length = self.headers.get("Content-Length", "")
        if not length.isdecimal():
            raise Refused(411, "length_required", "a Content-Length is needed")
        if int(length) > MAX_BODY:
            raise Refused(413, "too_large", "the request is too large")
        try:
            return json.loads(self.rfile.read(int(length)))
        except ValueError as error:
            raise bad("the request is not JSON") from error

    def handle_request(self, method):
        runs = self.server.runs
        parts = self.path.strip("/").split("/")
        # A refused request may leave a body unread, so the connection ends with it.
        try:
            if method == "GET" and parts == ["health"]:
                return self.answer(200, {"status": "ok"})
            self.authorise()
            if method == "POST" and parts == ["runs"]:
                return self.answer(201, {"id": runs.start(self.body())})
            if method == "POST" and parts == ["stop"]:
                runs.stop(self.body())
                return self.answer(200)
            if parts[0] == "runs" and len(parts) == 2:
                if method == "GET":
                    code = runs.get(parts[1]).code()
                    exited = {"state": "exited", "code": code}
                    return self.answer(200, {"state": "running"} if code is None else exited)
                if method == "DELETE":
                    runs.forget(parts[1])
                    return self.answer(200)
            if method == "GET" and len(parts) == 4 and parts[0::2] == ["runs", "artefacts"]:
                return self.answer(200, raw=runs.artefact(parts[1], parts[3]))
            raise Refused(404, "not_found", "there is nothing here")
        except Refused as refused:
            self.close_connection = True
            self.answer(refused.status, {"error": refused.code, "detail": refused.detail})
        except OSError as error:
            # dbt could not be started, or the disk is full.
            print(f"wrapt-dbt: {error}", file=sys.stderr, flush=True)
            self.close_connection = True
            self.answer(500, {"error": "failed", "detail": "the run could not be handled"})

    def do_GET(self):
        self.handle_request("GET")

    def do_POST(self):
        self.handle_request("POST")

    def do_DELETE(self):
        self.handle_request("DELETE")


def serve(host, port, token, root):
    """A server that is bound and not started yet."""
    server = ThreadingHTTPServer((host, port), Handler)
    server.daemon_threads = True
    server.token = token
    server.runs = Runs(root)
    return server


def main():
    # The runs do not need the token, so it does not stay in the environment they get.
    token = os.environ.pop("WRAPT_DBT_SERVICE_TOKEN", "")
    if len(token) < MIN_TOKEN:
        sys.exit(f"wrapt-dbt: WRAPT_DBT_SERVICE_TOKEN needs at least {MIN_TOKEN} characters")
    host, _, port = os.environ.get("WRAPT_DBT_SERVICE_LISTEN", "0.0.0.0:8700").rpartition(":")
    root = Path(os.environ.get("WRAPT_DBT_SERVICE_DIR", "/tmp/dbt/runs"))
    # Whatever an earlier start left there belongs to runs nobody knows any more.
    shutil.rmtree(root, ignore_errors=True)
    server = serve(host, int(port), token, root)

    def leave(*_):
        threading.Thread(target=server.shutdown).start()

    signal.signal(signal.SIGTERM, leave)
    signal.signal(signal.SIGINT, leave)
    print(f"wrapt-dbt: ready on port {server.server_address[1]}", flush=True)
    server.serve_forever()
    server.runs.stop_all()


if __name__ == "__main__":
    main()
