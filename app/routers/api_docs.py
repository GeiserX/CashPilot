"""The API schema and its reference page, for the owner only (ux-plan N13).

FastAPI's own ``/docs``, ``/redoc`` and ``/openapi.json`` stay off (app/main.py,
CashPilot-4ks): they answer anyone, and the schema maps the whole admin surface.
These two routes serve the same schema behind the owner guard instead:

* ``GET /api/openapi.json`` for scripts and agents, with an owner session or the
  ``CASHPILOT_ADMIN_API_KEY`` bearer (which resolves to the owner role);
* ``GET /api/docs``, a server-rendered page in the app's own theme. It loads no
  Swagger or ReDoc bundle and no script of its own, so it needs nothing from the
  CSP beyond what every page already has.

Neither route is in the schema itself (``include_in_schema=False``).
"""

from __future__ import annotations

import re
from typing import Any

from fastapi import APIRouter, HTTPException, Request
from fastapi.responses import HTMLResponse, JSONResponse

from app import auth as auth_module
from app import deps
from app.i18n import t
from app.routers.pages import _page

router = APIRouter()

_METHODS = ("get", "post", "put", "patch", "delete")
_REF_PREFIX = "#/components/schemas/"
# Developer notes in the handlers' docstrings: a source file or a bead id in
# parentheses, e.g. "(app/step_up.py)" or "(CashPilot-luj, tier 1)".
_DEV_NOTE = re.compile(r"\s*\((?:app/[\w/]+\.py|CashPilot-\w+(?:,[^()]*)?)\)")


@router.get("/api/openapi.json", include_in_schema=False)
async def api_openapi(request: Request) -> JSONResponse:
    deps._require_owner(request)
    # no-store: the schema is owner-only, so no shared cache may keep a copy.
    return JSONResponse(request.app.openapi(), headers={"Cache-Control": "no-store"})


def _ref_name(schema: dict[str, Any] | None) -> str:
    """A short type name for a schema: the component name, or its JSON type."""
    if not schema:
        return ""
    ref = schema.get("$ref", "")
    if ref.startswith(_REF_PREFIX):
        return ref[len(_REF_PREFIX) :]
    if schema.get("type") == "array":
        return f"{_ref_name(schema.get('items'))}[]"
    options = schema.get("anyOf") or schema.get("oneOf")
    if options:
        return " | ".join(n for n in (_ref_name(o) for o in options) if n)
    return str(schema.get("type", ""))


def _nullable_target(schema: dict[str, Any], components: dict[str, Any]) -> dict[str, Any] | None:
    """The component behind an optional model body, or None.

    FastAPI writes ``Model | None`` as ``anyOf: [{$ref: Model}, {type: null}]``.
    Its display name stays ``Model | null``; its fields are Model's.
    """
    options = schema.get("anyOf") or schema.get("oneOf") or ()
    refs = [o["$ref"] for o in options if isinstance(o, dict) and str(o.get("$ref", "")).startswith(_REF_PREFIX)]
    others = [o for o in options if isinstance(o, dict) and "$ref" not in o]
    if len(refs) != 1 or any(o.get("type") != "null" for o in others):
        return None
    return components.get(refs[0][len(_REF_PREFIX) :])


def _body(operation: dict[str, Any], components: dict[str, Any]) -> dict[str, Any] | None:
    content = (operation.get("requestBody") or {}).get("content") or {}
    if not content:
        return None
    media, spec = next(iter(content.items()))
    schema = spec.get("schema") or {}
    name = _ref_name(schema)
    target = components.get(name) or _nullable_target(schema, components) or schema
    required = set(target.get("required", ()))
    fields = [
        {"name": field, "type": _ref_name(sub), "required": field in required}
        for field, sub in (target.get("properties") or {}).items()
    ]
    return {"name": name, "media": media, "fields": fields}


def _operations(schema: dict[str, Any]) -> list[dict[str, Any]]:
    """The schema's operations, grouped by the path segment after /api/.

    The routes carry no tags, so the path is the grouping every route already
    has. Paths outside /api/ (the pages and the sign-in forms) form the last group.
    """
    components = (schema.get("components") or {}).get("schemas") or {}
    groups: dict[str, list[dict[str, Any]]] = {}
    for path, item in schema.get("paths", {}).items():
        parts = path.strip("/").split("/")
        key = parts[1] if parts[0] == "api" and len(parts) > 1 else ""
        for method in _METHODS:
            operation = item.get(method)
            if operation is None:
                continue
            # The descriptions are the handlers' docstrings, in reST: drop the
            # double backticks, which would show as literal quote marks. They are
            # also developer notes: drop the source file and bead references,
            # which mean nothing to an integrator.
            description = _DEV_NOTE.sub("", (operation.get("description") or "").replace("``", "")).strip()
            first, _, rest = description.partition("\n\n")
            summary = " ".join(first.split()) or operation.get("summary", "").removeprefix("Api ")
            groups.setdefault(key, []).append(
                {
                    "method": method.upper(),
                    "path": path,
                    "summary": summary,
                    "description": rest.strip() if first else "",
                    "params": [
                        {
                            "name": p.get("name", ""),
                            "in": p.get("in", ""),
                            "type": _ref_name(p.get("schema")),
                            "required": bool(p.get("required")),
                        }
                        for p in operation.get("parameters", ())
                    ],
                    "body": _body(operation, components),
                }
            )
    order = sorted(k for k in groups if k) + ([""] if "" in groups else [])
    return [
        {
            "key": key,
            "ops": sorted(groups[key], key=lambda o: (o["path"], _METHODS.index(o["method"].lower()))),
        }
        for key in order
    ]


def _public_base_url(request: Request) -> str:
    """The address the owner reached this page on, for the copyable curl line.

    Behind a reverse proxy that terminates TLS the app itself sees plain http,
    so request.base_url would print http:// and the owner would send the admin
    key in clear text. Honour the proxy's X-Forwarded-Proto and X-Forwarded-Host
    only with the CASHPILOT_TRUSTED_PROXY opt-in, like the cookie and HSTS code.
    """
    base = str(request.base_url).rstrip("/")
    if not deps._TRUST_PROXY:
        return base
    proto = request.headers.get("x-forwarded-proto", "").split(",")[0].strip().lower()
    host = request.headers.get("x-forwarded-host", "").split(",")[0].strip()
    scheme, _, rest = base.partition("://")
    if proto in ("http", "https"):
        scheme = proto
    if host:
        rest = host
    return f"{scheme}://{rest}"


@router.get("/api/docs", response_class=HTMLResponse, include_in_schema=False)
async def page_api_docs(request: Request):
    user = auth_module.get_current_user(request)
    if not user:
        return deps._login_redirect(request)
    if not auth_module.require_role(user, "owner"):
        raise HTTPException(status_code=403, detail=t("api.owner_access_required"))
    groups = _operations(request.app.openapi())
    context = {
        "groups": groups,
        "op_count": sum(len(g["ops"]) for g in groups),
        "base_url": _public_base_url(request),
    }
    response = await _page(request, "api_docs.html", user, context)
    response.headers["Cache-Control"] = "no-store"
    return response
