"""Fixed public input files and requests, shared with the isolated ASGI child."""

from dataclasses import dataclass, field
from hashlib import sha256

FILES = {
    "css/theme.css": "/* café */\nbody { color: navy; }\n",
    "img/test image.png": [137, 80, 78, 71, 13, 10, 26, 10, 0, 255, 128, 42],
    "small.txt": "x" * 1023,
    "large.txt": "y" * 1024,
}
HTML = "<b>Hello {name}!</b>"
STAMP = sha256(HTML.encode()).hexdigest()[:12]
CATALOGS = {
    "en": {"z_html": HTML, "b": "B", "a": "A"},
    "es": {
        "z_html": {"text": "<b>¡Hola {name}!</b>", "source": STAMP},
        "b": {"text": "old", "source": "stale"},
        "a": {"text": "", "source": sha256(b"A").hexdigest()[:12]},
        "orphan": {"text": "unlisted", "source": STAMP},
    },
    "ar": {"z_html": {"text": "<b>مرحبا {name}!</b>", "source": STAMP}},
    "fr": {"z_html": {"text": "é" * 600, "source": STAMP}},
}
# Independent known tag for the short ordered Spanish bundle in assets-api/tests/routes.rs.
SPANISH_TAG = '"1af392b6f3f44a94"'
CSS = "text/css; charset=utf-8"
TEXT = "text/plain; charset=utf-8"
JS = "text/javascript; charset=utf-8"
JSON = "application/json"
STYLE = "/static/css/theme.css"
IMAGE = "/static/img/test%20image.png"
SPANISH = "/i18n/es.js"
GZIP = {"accept-encoding": "gzip"}
OBSERVED = (
    "accept-ranges",
    "cache-control",
    "content-encoding",
    "content-length",
    "content-range",
    "etag",
    "last-modified",
    "vary",
)


@dataclass(frozen=True)
class Case:
    method: str
    path: str
    media: str | None
    status: int = 200
    headers: dict = field(default_factory=dict)
    role: str | None = None
    version: str = "9.8.7"
    compressed: bool = False

    @property
    def group(self):
        if self.path.startswith("/static/"):
            return "static"
        if self.path.startswith("/i18n/"):
            return "i18n"
        return "disabled-docs"

    def request(self, assets):
        fixture = {"version": self.version}
        if self.group == "static":
            fixture["assets"] = assets
        elif self.group == "i18n":
            fixture["catalogs"] = CATALOGS
        return dict(method=self.method, path=self.path, role=self.role, headers=self.headers, fixture=fixture)


def assets_at(work):
    from starlette.responses import FileResponse

    # Fixture metadata comes from the filesystem before either HTTP replay.
    # Starlette owns the stat-based validator format. Both routers infer MIME.
    assets = {}
    for name, body in FILES.items():
        path = work / "static" / name
        metadata = FileResponse(path, stat_result=path.stat()).headers
        assets[name] = dict(body=body, etag=metadata["etag"], last_modified=metadata["last-modified"])
    return assets


def recorded(assets):
    style = assets["css/theme.css"]
    tag, modified = style["etag"], style["last_modified"]
    for method in ("GET", "HEAD"):
        yield Case(method, STYLE, CSS)
        yield Case(method, STYLE + "?v=old&%76=%769.8.7", CSS, role="viewer")
        yield Case(method, STYLE + "?v=v9.8.6", CSS)
        yield Case(method, STYLE + "?v=dev", CSS, version="dev")
        yield Case(method, STYLE + "?v=v9.8.7", None, 304, {"if-none-match": f'"old", W/{tag}'})
        yield Case(method, STYLE, None, 304, {"if-modified-since": modified})
        yield Case(method, STYLE, CSS, headers={"if-none-match": '"old"', "if-modified-since": modified})
        yield Case(method, IMAGE, "image/png")
        yield Case(method, IMAGE, "image/png", 206, {"range": "bytes=7-10"})
        yield Case(method, "/static/missing.css", JSON, 404)
        yield Case(method, "/i18n/en.js", JS)
        yield Case(method, SPANISH, JS)
        yield Case(method, "/i18n/ar.js", JS, role="reader")
        yield Case(method, SPANISH + "?v=old&v=v9.8.7", JS)
        yield Case(method, SPANISH + "?v=dev", JS, version="dev")
        yield Case(method, SPANISH, None, 304, {"if-none-match": SPANISH_TAG})
        yield Case(method, SPANISH + "?v=v9.8.7", None, 304, {"if-none-match": SPANISH_TAG})
        yield Case(method, SPANISH, JS, headers={"if-none-match": "W/" + SPANISH_TAG})
        for locale in ("de", "ES", "es-MX", "unknown"):
            yield Case(method, f"/i18n/{locale}.js", TEXT, 404)
        yield Case(method, "/i18n/unknown.txt", TEXT, 404)

    yield Case("GET", STYLE, CSS, 206, {"range": "bytes=-7", "if-range": tag})
    yield Case("GET", STYLE, CSS, 206, {"range": "bytes=4-", "if-range": modified})
    yield Case("GET", STYLE, CSS, headers={"range": "bytes=4-", "if-range": '"old"'})
    yield Case("GET", IMAGE, TEXT, 416, {"range": "bytes=12-"})
    yield Case("GET", "/static/small.txt", TEXT, headers=GZIP)
    yield Case("GET", "/static/large.txt", TEXT, headers=GZIP, compressed=True)
    yield Case("GET", "/i18n/fr.js", JS, headers=GZIP, compressed=True)
    for path in ("/docs", "/openapi.json"):
        for role in (None, "viewer", "owner"):
            yield Case("GET", path, JSON, 404, role=role)
