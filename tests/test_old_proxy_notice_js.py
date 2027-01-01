"""The dashboard and the Fleet page say which computer runs a socket proxy too old for its worker.

The update button renews the server and the worker, never cashpilot-socket-proxy.
The worker reports an old proxy as ``system_info.socket_proxy``
(rust/apps/worker/src/proxy_notice.rs); both pages turn it into the same notice,
with the commands to renew the proxy. The real code of both pages runs in node.
"""

from __future__ import annotations

import html
import json
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

APP = Path(__file__).resolve().parent.parent / "app"

_HARNESS = r"""
const fs = require('fs');
const [appJs, fleet, worker] = process.argv.slice(-3);
const cut = (text, from, to) => {
  const a = text.indexOf(from), b = text.indexOf(to, a);
  if (a < 0 || b < 0) throw new Error('moved: ' + from);
  return text.slice(a, b);
};
const js = fs.readFileSync(appJs, 'utf8');
const escape = cut(js, '  function escapeHtml(str) {', '\n  }\n') + '\n  }\n';
const notice = cut(js, '  function oldProxyNotice(w) {', '  function attentionItemHtml(');
const loop = cut(js, '    for (const w of (workers || [])) {\n      const why = oldProxyNotice(w);', '    for (const svc of services) {');
const row = cut(fs.readFileSync(fleet, 'utf8'), '${CP.oldProxyNotice(w) ?', '\n');
const document = { createElement: () => ({ set textContent(v) { this.innerHTML = String(v).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;'); } }) };
const run = new Function('document', 'workers', `${escape}${notice}
  const items = [];
  ${loop}
  const CP = { oldProxyNotice }, esc = escapeHtml, w = workers[0];
  return { items, row: \`${row}\` };`);
console.log(JSON.stringify(run(document, [JSON.parse(worker)])));
"""


def _pages(proxy, *, status: str = "online") -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    info = {"docker_available": True}
    if proxy is not None:
        info["socket_proxy"] = proxy
    worker = {"id": 7, "name": "attic", "status": status, "system_info": info}
    out = subprocess.run(
        [
            node,
            *NODE_T,
            "-e",
            _HARNESS,
            str(APP / "static/js/app.js"),
            str(APP / "templates/fleet.html"),
            json.dumps(worker),
        ],
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert out.returncode == 0, out.stderr[-2000:]
    return json.loads(out.stdout)


def _old(version: str = "4.0", args: str | None = "", image: str = "drumsergio/cashpilot-socket-proxy:4.1") -> dict:
    return {"version": version, "image": image, "compose_args": args}


def _why(proxy) -> str:
    pages = _pages(proxy)
    [item] = pages["items"]
    assert item["what"] == "attic" and item["level"] == "warn" and item["tag"] == "Update needed"
    assert item["why"] in pages["row"], "the Fleet page shows the same notice"
    return html.unescape(item["why"])


@pytest.mark.parametrize("args", ["", "-f docker-compose.worker.yml "])
def test_the_notice_names_the_new_tag_first_and_then_the_two_commands(args):
    why = _why(_old(args=args))
    tag = why.index("set the image of cashpilot-socket-proxy to drumsergio/cashpilot-socket-proxy:4.1.")
    commands = (
        f"docker compose {args}pull cashpilot-socket-proxy\ndocker compose {args}up -d cashpilot-socket-proxy</pre>"
    )
    assert "older than this worker needs" in why[:tag]
    assert why.index(commands) > tag


def test_a_3x_proxy_needs_its_whole_service_replaced():
    why = _why(_old("3"))
    assert "replace the whole cashpilot-socket-proxy service first" in why
    assert "set the image of" not in why
    assert "docker compose pull cashpilot-socket-proxy" in why


@pytest.mark.parametrize(
    "proxy",
    [
        _old(args=None),
        _old(args="-f x.yml; reboot "),
        _old(args="$(reboot) "),
        _old(args="-f x.yml\nreboot "),
        _old(image="a b; reboot"),
        _old(image="<img src=x>"),
    ],
)
def test_no_commands_without_a_compose_file_or_for_names_that_are_not_plain(proxy):
    why = _why(proxy)
    assert "Update CashPilot Club in the app store or tool" in why
    assert "docker compose" not in why and "reboot" not in why and "<img" not in why


@pytest.mark.parametrize("proxy", [None, "4.0", True, {}, {"version": 4}])
def test_no_notice_when_the_worker_reports_no_old_proxy(proxy):
    assert _pages(proxy) == {"items": [], "row": ""}


def test_no_notice_for_an_offline_worker():
    """Its last report says nothing about now, and it has its own item."""
    assert _pages(_old(), status="offline") == {"items": [], "row": ""}
