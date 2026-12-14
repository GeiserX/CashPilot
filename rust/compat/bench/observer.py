"""Loopback-only probe. Output contains event names, timestamps and HTTP codes only."""

import http.client
import json
import threading
import time
from contextlib import closing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HOST = "127.0.0.1"
LIMIT = 1024 * 1024
OUTPUT = threading.Lock()


def emit(event, code=0):
    with OUTPUT:
        print(event, time.monotonic_ns(), code, flush=True)


def ok(payload):
    return isinstance(payload, dict) and payload.get("status") == "ok"


def probe(role, port):
    while True:
        try:
            with closing(http.client.HTTPConnection(HOST, port, timeout=0.5)) as conn:
                conn.request("GET", "/api/health")
                response = conn.getresponse()
                if response.status == 200 and ok(json.loads(response.read(LIMIT))):
                    emit(role, 200)
                    return
        except (OSError, ValueError, http.client.HTTPException):
            pass
        time.sleep(0.05)


class Relay(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        if self.path != "/api/workers/heartbeat":
            self.send_error(404)
            return
        try:
            self.connection.settimeout(5)
            length = int(self.headers.get("Content-Length", "0"))
            if not 0 < length <= LIMIT:
                self.send_error(413)
                return
            body = self.rfile.read(length)
            if json.loads(body)["name"] != "bench-worker":
                self.send_error(400)
                return
            headers = {"Content-Type": "application/json", "Authorization": self.headers.get("Authorization", "")}
            with closing(http.client.HTTPConnection(HOST, 8080, timeout=5)) as conn:
                conn.request("POST", self.path, body, headers)
                response = conn.getresponse()
                data = response.read(LIMIT + 1)
                if len(data) > LIMIT:
                    self.send_error(502)
                    return
                accepted = False
                if response.status == 200:
                    result = json.loads(data)
                    accepted = ok(result) and type(result.get("worker_id")) is int and result["worker_id"] > 0
                emit("accepted" if accepted else "rejected", response.status)
                # Return the real body, including enrollment data, without logging it.
                self.send_response(response.status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
        except (OSError, ValueError, KeyError, TypeError, http.client.HTTPException):
            emit("error")
            self.close_connection = True


with ThreadingHTTPServer((HOST, 8090), Relay) as relay:
    for role, port in (("server", 8080), ("worker", 8081)):
        threading.Thread(target=probe, args=(role, port), daemon=True).start()
    emit("listening")
    relay.serve_forever()
