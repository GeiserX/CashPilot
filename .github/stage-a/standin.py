#!/usr/bin/env python3
"""A made-up internet for one test: a SOCKS5 proxy, a resolver, the address pages and the owner's own lookup page.

    standin.py ADDRESS FOLDER

FOLDER/state.json says what the pages answer: {"exit": address, "own": address or null}. null means the
own lookup is down. Every page request goes to FOLDER/requests.log, one JSON line each. Nothing is
passed on to a real network: an unknown name or port is refused.
"""

from __future__ import annotations

import http.server
import ipaddress
import json
import socket
import socketserver
import ssl
import struct
import sys
import threading
import time
from pathlib import Path

ADDRESS, FOLDER = sys.argv[1], Path(sys.argv[2])
PAGES = {"api.ipify.org", "ifconfig.me", "icanhazip.com"}
#: The one address our resolver gives for every name. Only our own proxy ever sees it.
WEB = "203.0.113.80"
lock = threading.Lock()


def log(kind: str, **more: str) -> None:
    with lock, (FOLDER / "requests.log").open("a") as fh:
        fh.write(json.dumps({"at": time.time(), "kind": kind, **more}) + "\n")


def state() -> dict:
    return json.loads((FOLDER / "state.json").read_text())


class Page(http.server.BaseHTTPRequestHandler):
    def reply(self, status: int, text: str) -> None:
        body = text.encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_: object) -> None:
        pass


class Own(Page):
    """What the worker asks for the computer's own address."""

    def do_GET(self) -> None:
        own = state()["own"]
        log("own", answer=own or "down")
        self.reply(200 if own else 503, own or "down")


class Web(Page):
    """What a program behind the proxy sees at the address pages."""

    def do_GET(self) -> None:
        host = (self.headers.get("Host") or "").split(":")[0]
        if host in PAGES:
            log("exit", host=host)
            self.reply(200, state()["exit"])
        elif host == "ipinfo.io":
            self.reply(200, "ZZ")
        else:
            self.reply(404, "")


def read(sock: socket.socket, size: int) -> bytes:
    data = b""
    while len(data) < size:
        part = sock.recv(size - len(data))
        if not part:
            raise ConnectionError("closed")
        data += part
    return data


def resolve(sock: socket.socket) -> None:
    """Names over TCP: every A question gets WEB, every other question an empty answer."""
    while True:
        query = read(sock, struct.unpack("!H", read(sock, 2))[0])
        end = 12
        while query[end]:
            end += query[end] + 1
        end += 5
        log("name", query=query[12 : end - 4].hex())
        is_a = query[end - 4 : end - 2] == b"\x00\x01"
        answer = query[:2] + b"\x81\x80\x00\x01" + (b"\x00\x01" if is_a else b"\x00\x00") + b"\x00\x00\x00\x00" + query[12:end]
        if is_a:
            answer += b"\xc0\x0c\x00\x01\x00\x01\x00\x00\x00\x05\x00\x04" + ipaddress.ip_address(WEB).packed
        sock.sendall(struct.pack("!H", len(answer)) + answer)


class Socks(socketserver.BaseRequestHandler):
    def handle(self) -> None:
        sock = self.request
        sock.settimeout(60)
        try:
            read(sock, read(sock, 2)[1])
            sock.sendall(b"\x05\x00")
            _, command, _, kind = read(sock, 4)
            read(sock, {1: 4, 4: 16}.get(kind) or read(sock, 1)[0])
            port = struct.unpack("!H", read(sock, 2))[0]
            log("connect", port=str(port))
            good = command == 1 and port in (53, 443)
            sock.sendall(b"\x05" + (b"\x00" if good else b"\x02") + b"\x00\x01\x00\x00\x00\x00\x00\x00")
            if good and port == 53:
                resolve(sock)
            elif good:
                with tls.wrap_socket(sock, server_side=True) as inner:
                    Web(inner, self.client_address, self.server)
        except (OSError, IndexError, struct.error):
            pass  # a client that went away


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = daemon_threads = True


tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
tls.load_cert_chain(FOLDER / "leaf.pem", FOLDER / "leaf.key")
threading.Thread(target=Server((ADDRESS, 8090), Own).serve_forever, daemon=True).start()
Server((ADDRESS, 1080), Socks).serve_forever()
