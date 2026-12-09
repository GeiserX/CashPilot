"""Seed a throwaway CashPilot database with demo data, and optionally serve it.

For UI work: screenshots, design proposals, visual review. Every number, name,
address and credential below is invented. Nothing here talks to a provider.

    # seed only
    uv run python scripts/ui_demo_seed.py /tmp/cp-demo

    # seed, then serve the seeded UI on :8100, a first-run UI on :8101 and an
    # empty dashboard on :8102
    uv run python scripts/ui_demo_seed.py /tmp/cp-demo --serve 8100

Login: user ``demo``, password ``demo-password-1`` (owner). A second account,
``guest`` with the same password, has the read-only viewer role: the web demo
on cashpilot.club is exported from that account (scripts/ui_demo_export.mjs).

The data dir is wiped first, but only if it is empty or was seeded by this
script before (it carries a ``.cashpilot-ui-demo`` marker); anything else is
refused. Expect a fenced fleet of three boxes (nas-01, pi-kitchen and a desktop
with a GPU) running earners from six groups: bandwidth (Honeygain,
Traffmonetizer, MystNodes), storage (Storj), mining (XMRig, read through
SupportXMR), sensors (onocoy), and Grass and Salad running outside the fleet.
60 days of balance history in USD, MYST, XMR and GRASS points, two confirmed
payouts, one pending payout prompt and one app image that needs a redeploy.

``--serve`` runs uvicorn in-process with the network jobs stubbed: earnings
collection, exchange-rate refresh and the release checks become no-ops, rates
are fixed, and the stale-worker job re-stamps the demo workers' heartbeats
instead of marking them offline. Worker URLs point at 127.0.0.1:9, which
refuses at once, so a button that would reach a worker fails fast and locally.
The second instance on port+1 has no users, so /onboarding renders there. The
third on port+2 has the demo login and nothing deployed: the empty dashboard.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import random
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from datetime import UTC, datetime, timedelta
from pathlib import Path

DEMO_USER = "demo"
DEMO_PASSWORD = "demo-password-1"
# The read-only account the web demo is exported from.
DEMO_VIEWER = "guest"
# app.layers_ui.FENCE_NETWORK; seed() checks the two still match.
FENCE_NETWORK = "cashpilot-isolated"

# Fixed so every run, and every proposal lane, sees the same numbers.
RATES = {"MYST": 0.172, "ANYONE": 0.61, "XMR": 168.0}
FIAT = {"USD": 1.0, "EUR": 0.92, "GBP": 0.79}

# slug -> (currency, earned per day, daily jitter, starting balance)
SERVICES = {
    "honeygain": ("USD", 0.21, 0.05, 14.60),
    "traffmonetizer": ("USD", 0.06, 0.02, 9.10),
    "mysterium": ("MYST", 0.62, 0.20, 4.80),
    "storj": ("USD", 0.09, 0.02, 2.30),
    "salad": ("USD", 0.27, 0.09, 1.10),
    "supportxmr": ("XMR", 0.00045, 0.00012, 0.0041),
    "grass": ("GRASS", 420.0, 120.0, 9000.0),
}

# Payouts the history shows: (slug, days ago, amount, method). The balance drops
# by `amount` that day and a confirmed payout row records it.
CONFIRMED_PAYOUTS = [
    ("honeygain", 24, 20.00, "PayPal"),
    ("salad", 41, 5.00, "PayPal"),
]
# A drop the user has not answered yet: shows as the pending payout prompt.
PENDING_PAYOUT = ("traffmonetizer", 1, 10.00)

DAYS = 60


def _fenced(name: str, os_name: str, arch: str, ip: str, disk: tuple[int, int], gpu: dict | None) -> dict:
    """A worker's heartbeat facts, with the LAN fence on and applied."""
    return {
        "os": os_name,
        "arch": arch,
        "hostname": name,
        "docker_available": True,
        # Docker reached through the socket proxy only, as a default install does.
        "docker_access": "proxy",
        "features": ["instances", "isolation_check"],
        "version": "demo",
        "egress_ip": ip,
        "egress_network_type": "residential",
        "disk": {"path": "/data", "free_bytes": disk[0] * 2**30, "total_bytes": disk[1] * 2**30},
        "gpu": gpu,
        "isolation": {
            "mode": "on",
            "network": FENCE_NETWORK,
            "fence": {"state": "applied"},
            "earners_outside": [],
            "earners_outside_stopped": [],
            "guard": {},
            "unfenced": [],
        },
    }


# Every name and address is invented; the egress IPs are RFC 5737 documentation ranges.
WORKERS = {
    "nas-01": {
        "client_id": "demo-nas-01",
        "system_info": _fenced("nas-01", "Linux 6.8.0-45-generic", "x86_64", "198.51.100.23", (1630, 3726), None),
        "containers": [
            ("honeygain", "running", 1.8, 38),
            ("mysterium", "running", 4.1, 142),
            ("storj", "running", 3.2, 211),
            ("traffmonetizer", "running", 1.2, 31),
            ("xmrig", "running", 38.0, 260),
        ],
    },
    "pi-kitchen": {
        "client_id": "demo-pi-kitchen",
        "system_info": _fenced("pi-kitchen", "Linux 6.6.51-v8+", "aarch64", "198.51.100.23", (38, 117), None),
        "containers": [
            ("honeygain", "running", 2.2, 35),
            ("onocoy", "running", 3.4, 48),
        ],
    },
    "desktop": {
        "client_id": "demo-desktop",
        "system_info": _fenced(
            "desktop",
            "Linux 6.8.0-49-generic",
            "x86_64",
            "198.51.100.23",
            (412, 931),
            {"available": True, "vendors": {"nvidia": {"render_nodes": ["/dev/dri/renderD128"]}}},
        ),
        "containers": [
            ("honeygain", "running", 1.6, 34),
            ("xmrig", "running", 42.0, 280),
        ],
    },
}

# The one container that needs attention: Traffmonetizer on nas-01 still runs the
# provider's old image, so the dashboard asks for a redeploy.
OUTDATED = {("nas-01", "traffmonetizer"): "traffmonetizer/cli:latest"}

# Earners that run outside the fleet (a browser extension, a desktop app): no
# container anywhere, only a balance.
EXTERNAL = ["grass", "salad"]

# Obviously fake collector credentials, so Settings shows the services as
# configured. Collection is stubbed in --serve, so none of these is ever sent.
CREDENTIALS = {
    "honeygain_email": "demo@example.com",
    "honeygain_password": "not-a-real-password",
    "mysterium_email": "demo@example.com",
    "mysterium_password": "not-a-real-password",
    "traffmonetizer_token": "demo-token",
    "storj_api_url": "http://nas-01.example:14002",
    "salad_auth_cookie": "demo-cookie",
    "supportxmr_address": "4" + ("DemoAddressNotReal" * 6)[:94],
    "grass_access_token": "demo-token",
}


def _prepare_env(data_dir: Path) -> None:
    """Point the app at the demo dir. Must run before anything imports app.*."""
    os.environ["CASHPILOT_DATA_DIR"] = str(data_dir)
    os.environ["CASHPILOT_FLEET_DIR"] = str(data_dir / "fleet")
    os.environ.setdefault("CASHPILOT_UPDATE_CHECK", "0")
    os.environ.setdefault("CASHPILOT_SECURE_COOKIE", "false")
    os.environ.setdefault("CASHPILOT_VERSION", "demo")
    # The deployment loop is driven from here, not by the UI, but a stray
    # deploy attempt must not reach a real machine.
    os.environ.setdefault("CASHPILOT_WORKER_URL_POLICY", "permissive")


# Written into every dir this script seeds. A dir is only ever wiped when it
# carries this marker or is empty, so pointing the script at a real CashPilot
# data dir stops instead of deleting its database.
_MARKER = ".cashpilot-ui-demo"


def _fresh_dir(data_dir: Path) -> None:
    if data_dir.exists():
        if not data_dir.is_dir():
            sys.exit(f"{data_dir} is not a directory; refusing to touch it.")
        if any(data_dir.iterdir()) and not (data_dir / _MARKER).is_file():
            sys.exit(
                f"{data_dir} is not empty and was not made by this script (no {_MARKER} file). "
                "Refusing to wipe it; pass a new or empty directory."
            )
        shutil.rmtree(data_dir)
    (data_dir / "fleet").mkdir(parents=True)
    (data_dir / _MARKER).write_text("Demo data from scripts/ui_demo_seed.py; safe to delete.\n")


def _image(slug: str) -> str:
    """The catalog's own image, so the dashboard does not flag every row as outdated.

    Without its digest: a digest of the same repository is not a difference
    (main._image_outdated), and the dashboard shows the short name.
    """
    from app import catalog

    return (((catalog.get_service(slug) or {}).get("docker") or {}).get("image") or "").split("@")[0]


def _cid(worker: str, idx: int) -> str:
    """A container id, the same for a worker's heartbeat and its deployment row."""
    return f"{list(WORKERS).index(worker) + 10:x}{idx:011x}"


def _container(slug: str, status: str, cpu: float, mem: int, worker: str, idx: int) -> dict:
    c = {
        "slug": slug,
        "name": f"cashpilot-{slug}",
        "status": status,
        "image": OUTDATED.get((worker, slug)) or _image(slug),
        "network": FENCE_NETWORK,
        "cpu_percent": cpu,
        "memory_mb": mem,
        "net_rx_bytes": (idx + 3) * 917_000_000 if status == "running" else None,
        "net_tx_bytes": (idx + 2) * 1_430_000_000 if status == "running" else None,
        "created": (datetime.now(UTC) - timedelta(days=30 + idx)).isoformat(),
        "container_id": _cid(worker, idx),
        "deployed_by": "cashpilot",
        "category": "",
        "instance": 1,
        "restart_policy": "unless-stopped",
    }
    if status != "running":
        c["finished_at"] = (datetime.now(UTC) - timedelta(hours=9)).isoformat()
        c["exit_code"] = 137
    return c


def _balances(rng: random.Random) -> dict[str, list[tuple[str, float]]]:
    """Running balances per day, oldest first, with the payout drops applied."""
    today = datetime.now(UTC).date()
    drops: dict[tuple[str, int], float] = {}
    for slug, ago, amount, _ in CONFIRMED_PAYOUTS:
        drops[(slug, ago)] = amount
    drops[(PENDING_PAYOUT[0], PENDING_PAYOUT[1])] = PENDING_PAYOUT[2]

    out: dict[str, list[tuple[str, float]]] = {}
    for slug, (_cur, per_day, jitter, start) in SERVICES.items():
        bal = start
        rows = []
        for ago in range(DAYS, -1, -1):
            bal += max(0.0, rng.gauss(per_day, jitter))
            bal -= drops.get((slug, ago), 0.0)
            rows.append(((today - timedelta(days=ago)).isoformat(), round(bal, 4)))
        out[slug] = rows
    return out


async def seed(data_dir: Path) -> None:
    from app import auth, catalog, database, layers_ui

    if layers_ui.FENCE_NETWORK != FENCE_NETWORK:
        sys.exit(f"The app's fence network is now {layers_ui.FENCE_NETWORK!r}; update FENCE_NETWORK here.")
    rng = random.Random(20261029)
    await database.init_db()
    await database.connect_shared()
    catalog.load_services()

    uid = await database.create_first_owner(DEMO_USER, auth.hash_password(DEMO_PASSWORD))
    await database.save_user_preferences(
        uid,
        setup_mode="fresh",
        selected_categories=json.dumps(["bandwidth", "depin"]),
        timezone="Europe/Madrid",
        setup_completed=True,
    )
    # A viewer sees the fleet and its earnings and cannot change anything.
    vid = await database.create_user(DEMO_VIEWER, auth.hash_password(DEMO_PASSWORD), "viewer")
    await database.save_user_preferences(vid, timezone="Europe/Madrid", setup_completed=True)

    # Workers and the containers their last heartbeat reported.
    worker_ids: dict[str, int] = {}
    for name, w in WORKERS.items():
        containers = [_container(s, st, cpu, mem, name, i) for i, (s, st, cpu, mem) in enumerate(w["containers"])]
        wid = await database.upsert_worker(
            w["client_id"],
            name=name,
            url="http://127.0.0.1:9",
            containers=json.dumps(containers),
            system_info=json.dumps(w["system_info"]),
        )
        await database.confirm_worker_key(w["client_id"])
        worker_ids[name] = wid

    # Deployments: one fleet-wide row per service plus a per-worker spec.
    for name, w in WORKERS.items():
        for i, (slug, status, _cpu, _mem) in enumerate(w["containers"]):
            spec = {"image": _image(slug), "environment": {"DEVICE_NAME": f"{name}-{slug}"}}
            await database.save_deployment(
                slug,
                _cid(name, i),
                status="running",
                spec=spec,
                worker_id=worker_ids[name],
            )
    for slug in EXTERNAL:
        await database.save_deployment(slug, "", status="external")

    await database.set_config_bulk(CREDENTIALS)
    # Credentials entered weeks ago, not this second, so Settings shows real ages.
    cdb = await database._get_db()
    for i, key in enumerate(sorted(CREDENTIALS)):
        when = (datetime.now(UTC) - timedelta(days=9 + 3 * i, hours=i)).strftime("%Y-%m-%d %H:%M:%S")
        await cdb.execute("UPDATE config SET updated_at = ? WHERE key = ?", (when, key))
    await cdb.commit()

    # Earnings history.
    today = datetime.now(UTC).date()
    for slug, rows in _balances(rng).items():
        currency = SERVICES[slug][0]
        for date, bal in rows:
            if currency == "USD":
                fx = 1.0
            elif currency in RATES:
                # A token moves; store the rate of the day like a collector does.
                ago = (today - datetime.fromisoformat(date).date()).days
                fx = round(RATES[currency] * (1 + 0.12 * ((ago % 17) - 8) / 8), 4)
            else:
                fx = None  # GRASS points are unpriced by design.
            await database.upsert_earnings(slug, bal, currency, date=date, fx_rate_usd=fx)

    # Payouts: two confirmed, one waiting for an answer.
    db = await database._get_db()
    for slug, ago, amount, method in CONFIRMED_PAYOUTS:
        pid = await database.record_probable_payout(slug, amount, "USD", 1.0)
        await database.confirm_payout(pid, method)
        when = (datetime.now(UTC) - timedelta(days=ago)).strftime("%Y-%m-%d %H:%M:%S")
        await db.execute("UPDATE payouts SET detected_at = ?, confirmed_at = ? WHERE id = ?", (when, when, pid))
    p_slug, p_ago, p_amount = PENDING_PAYOUT
    pid = await database.record_probable_payout(p_slug, p_amount, "USD", 1.0)
    when = (datetime.now(UTC) - timedelta(days=p_ago)).strftime("%Y-%m-%d %H:%M:%S")
    await db.execute("UPDATE payouts SET detected_at = ? WHERE id = ?", (when, pid))
    await db.commit()
    await database.record_alert(
        "payout",
        p_slug,
        f"Balance fell by ${p_amount:.2f} since the last reading. Was this a payout?",
    )

    # App image updates: one installed, one undone, so the Fleet page's history has rows.
    first = next(iter(worker_ids.values()))
    await database.record_image_update(
        first,
        "honeygain",
        "updated",
        old_image="sha256:" + "a" * 64,
        new_image="sha256:" + "b" * 64,
        old_digest="sha256:" + "c" * 64,
        new_digest="sha256:" + "d" * 64,
        detail="The old image stays on disk: the Docker socket proxy does not let CashPilotClub delete images.",
    )
    # Why Traffmonetizer still runs its old image: the update was tried and undone.
    await database.record_image_update(
        first,
        "traffmonetizer",
        "rolled_back",
        old_digest="sha256:" + "e" * 64,
        new_digest="sha256:" + "f" * 64,
        detail="The new cashpilot-traffmonetizer stopped (exited with code 1) within its 120 s check, so it was undone.",
    )

    # A week of hourly readings per container, so the resource charts have lines.
    start = time.time() - 7 * 86400
    for name, w in WORKERS.items():
        counters: dict[int, list[int]] = {}
        for h in range(7 * 24 + 1):
            beat = []
            for i, (slug, status, cpu, mem) in enumerate(w["containers"]):
                c = _container(slug, status, cpu, mem, name, i)
                c["cpu_percent"] = round(cpu * (0.7 + 0.6 * rng.random()), 2)
                c["memory_mb"] = round(mem * (0.95 + 0.1 * rng.random()), 1)
                rx, tx = counters.setdefault(i, [c["net_rx_bytes"] or 0, c["net_tx_bytes"] or 0])
                counters[i] = [rx + int(rng.uniform(20, 90) * 2**20), tx + int(rng.uniform(40, 160) * 2**20)]
                c["net_rx_bytes"], c["net_tx_bytes"] = counters[i]
                beat.append(c)
            await database.record_usage(worker_ids[name], beat, now=start + h * 3600)

    # Health checks every 30 minutes for a week; Storj was down for three hours.
    now = datetime.now(UTC)
    events = []
    for slug in dict.fromkeys(s for w in WORKERS.values() for s, *_ in w["containers"]):
        for half_hours in range(7 * 48):
            at = now - timedelta(minutes=30 * half_hours)
            down = slug == "storj" and 120 <= half_hours < 126
            events.append((slug, "check_down" if down else "check_ok", "exited" if down else "", at))
    events.append(("mysterium", "restarted", "restarted by worker", now - timedelta(days=3)))
    await db.executemany(
        "INSERT INTO health_events (slug, event, detail, created_at) VALUES (?, ?, ?, ?)",
        [(s, e, d, at.strftime("%Y-%m-%d %H:%M:%S")) for s, e, d, at in events],
    )
    await db.commit()
    await database.close_shared()


async def seed_empty() -> None:
    """The demo login, setup finished, no worker and no service."""
    from app import auth, catalog, database

    await database.init_db()
    await database.connect_shared()
    catalog.load_services()
    uid = await database.create_first_owner(DEMO_USER, auth.hash_password(DEMO_PASSWORD))
    await database.save_user_preferences(uid, setup_mode="fresh", timezone="Europe/Madrid", setup_completed=True)
    await database.close_shared()


def serve(port: int, data_dir: Path, *, ready_file: Path | None = None) -> None:
    """Run the seeded UI with every outbound job stubbed (see module docstring)."""
    import uvicorn

    from app import collectors, database, exchange_rates, main, update_check

    async def _noop(*_a, **_kw) -> None:
        return None

    async def _fixed_rates() -> None:
        exchange_rates._crypto_usd.update(RATES)
        exchange_rates._fiat_rates.update(FIAT)
        stamp = time.time()
        exchange_rates._crypto_last_fetch = stamp
        exchange_rates._fiat_last_fetch = stamp
        exchange_rates._last_fetch = stamp

    async def _keep_workers_fresh() -> None:
        db = await database._get_db()
        offline = [w["client_id"] for w in WORKERS.values() if w.get("offline_hours")]
        marks = ",".join("?" * len(offline)) or "''"
        await db.execute(
            f"UPDATE workers SET status = 'online', last_heartbeat = datetime('now') WHERE client_id NOT IN ({marks})",
            offline,
        )
        await db.commit()

    exchange_rates.refresh = _fixed_rates
    update_check.refresh = _noop
    update_check.refresh_android = _noop
    update_check.refresh_security = _noop
    main._run_collection = _noop
    # The credential test and the per-node breakdown build a live collector
    # from the seeded placeholder tokens; with no collector they answer locally.
    collectors.build_one = lambda _slug, _config: (None, [])
    main._check_stale_workers = _keep_workers_fresh

    class DemoServer(uvicorn.Server):
        async def startup(self, sockets=None):
            await super().startup(sockets)
            if self.started and ready_file is not None:
                ready_file.touch()

    server = DemoServer(uvicorn.Config(main.app, host="127.0.0.1", port=port, log_level="warning"))
    server.run()
    if not server.started:
        sys.exit(f"Demo server at http://127.0.0.1:{port} failed to start.")


def _wait_for_companion(proc: subprocess.Popen, port: int, ready_file: Path, deadline: float) -> None:
    url = f"http://127.0.0.1:{port}"
    while True:
        status = proc.poll()
        if status is not None:
            sys.exit(f"Demo companion at {url} exited before startup (status {status}).")
        if ready_file.is_file():
            return
        if time.monotonic() >= deadline:
            sys.exit(f"Demo companion at {url} did not start in time.")
        time.sleep(0.05)


def main_cli() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("data_dir", type=Path)
    ap.add_argument("--serve", type=int, metavar="PORT", help="serve the seeded UI on PORT, first-run UI on PORT+1")
    ap.add_argument("--fresh", action="store_true", help=argparse.SUPPRESS)
    ap.add_argument("--empty", action="store_true", help=argparse.SUPPRESS)
    ap.add_argument("--ready-file", type=Path, help=argparse.SUPPRESS)
    args = ap.parse_args()
    data_dir = args.data_dir.resolve()
    sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

    if args.fresh:
        # Internal: the empty first-run instance, its own process and data dir.
        _fresh_dir(data_dir)
        _prepare_env(data_dir)
        serve(args.serve, data_dir, ready_file=args.ready_file)
        return

    if args.empty:
        # Internal: an account that finished setup and has deployed nothing,
        # so the empty first-run dashboard renders.
        _fresh_dir(data_dir)
        _prepare_env(data_dir)
        asyncio.run(seed_empty())
        serve(args.serve, data_dir, ready_file=args.ready_file)
        return

    _fresh_dir(data_dir)
    _prepare_env(data_dir)
    asyncio.run(seed(data_dir))
    print(f"Seeded {data_dir}. Log in as {DEMO_USER}; the demo password is in this script's docstring.")
    if args.serve:
        with tempfile.TemporaryDirectory(prefix="cashpilot-demo-") as ready_dir:
            companions = []
            # A loaded machine (a CI runner, a shared box) can take longer than
            # the default to import the app twice; the browser tests raise it.
            deadline = time.monotonic() + float(os.environ.get("CASHPILOT_DEMO_START_TIMEOUT") or 20)
            starting = True
            terminated = False

            def handle_termination(signum, _frame):
                nonlocal starting, terminated
                terminated = True
                if not starting:
                    starting = True  # defer any further signals before unwinding into cleanup
                    raise SystemExit(128 + signum)

            previous_handler = signal.signal(signal.SIGTERM, handle_termination)
            try:
                for port, mode in ((args.serve + 1, "fresh"), (args.serve + 2, "empty")):
                    ready_file = Path(ready_dir) / mode
                    proc = subprocess.Popen(
                        [
                            sys.executable,
                            __file__,
                            f"{data_dir}-{mode}",
                            "--serve",
                            str(port),
                            f"--{mode}",
                            "--ready-file",
                            str(ready_file),
                        ]
                    )
                    companions.append((proc, port, ready_file))
                    if terminated:
                        raise SystemExit(128 + signal.SIGTERM)
                starting = False
                if terminated:
                    raise SystemExit(128 + signal.SIGTERM)
                for proc, port, ready_file in companions:
                    _wait_for_companion(proc, port, ready_file, deadline)
                print(
                    f"Seeded UI http://127.0.0.1:{args.serve}  first-run UI http://127.0.0.1:{args.serve + 1}"
                    f"  empty dashboard http://127.0.0.1:{args.serve + 2}"
                )
                serve(args.serve, data_dir)
            finally:
                starting = True  # let cleanup finish even if another SIGTERM arrives
                try:
                    for proc, _, _ in companions:
                        proc.terminate()
                    for proc, _, _ in companions:
                        try:
                            proc.wait(timeout=10)
                        except subprocess.TimeoutExpired:
                            proc.kill()
                            proc.wait()
                finally:
                    signal.signal(signal.SIGTERM, previous_handler)


if __name__ == "__main__":
    main_cli()
