"""Checks run by scripts/socket_proxy_live_test.sh inside a worker image.

Not a module of the app. The live test pipes it into ``python -`` in the
running worker container (every phase below but ``control``) and in a throwaway copy of the worker image that holds the host's
raw socket (phase ``control``). Each check prints one PASS or FAIL line; the
exit code is the number of failures.

    allowed  every Docker call the worker makes, through the real worker code
    refused  requests the proxy must refuse, sent as raw HTTP to the proxy
    control  the same requests sent to the raw socket, which must accept them,
             so each refusal is the proxy's and not a malformed request
    update   start the in-app update (the shell script checks what it did)
    access   print how this worker reaches Docker
    attacks  the three ways a compromised worker read the UI's data (its
             files, its environment, its volume), each of which must be refused
    hidden   a container the user started by hand, which the worker must not see
    migrated what the worker does with an earner the migration moved: find,
             restart, back up its critical volume, redeploy over its volume
    fresh    deploy an earner on a new named volume, then remove both
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import sys
import tarfile
import time

import docker
from docker.errors import APIError, NotFound

PREFIX = "cashpilot-cplive-"
LABEL = {"cashpilot.live-test": "1"}
ALPINE = os.environ.get("LIVE_ALPINE", "alpine:3.22")
BINDS = os.environ.get("LIVE_BIND_DIR", "")
TUNNEL_IMAGE = os.environ.get("LIVE_TUNNEL_IMAGE", "")
FAILS = 0


def result(ok: bool, name: str, detail: str = "") -> None:
    global FAILS
    print(f"{'PASS' if ok else 'FAIL'}  {name}{('  ' + detail) if detail else ''}", flush=True)
    if not ok:
        FAILS += 1


def check(name: str, fn) -> object:
    from app import orchestrator

    try:
        value = fn()
    except Exception as exc:  # noqa: BLE001 - reported, the run goes on
        refusal = orchestrator.proxy_refusal(exc)
        result(False, name, refusal or f"{type(exc).__name__}: {exc}"[:300])
        return None
    result(True, name)
    return value


def remove_with_data(slug: str) -> dict:
    """Remove ``slug`` with its volumes as the dashboard's owner does: review what the box names, confirm that set.

    The override alone reviewed nothing, so it deletes no critical volume: the
    first call names them (critical_set), the second confirms exactly those.
    A volume made in the last 2 seconds names no time ("?"), which no approval
    binds, and here the remove follows the deploy within a second: review
    again once it is older, as the owner's next Remove reviews afresh.
    """
    from app import orchestrator

    for _ in range(5):
        try:
            return orchestrator.remove_service(slug, delete_volumes=True)
        except orchestrator.CriticalVolumeError as refusal:
            reviewed = refusal.critical_set
        if "@?" not in reviewed:
            break
        time.sleep(orchestrator._CREATED_BINDS_AFTER_S + 0.5)
    return orchestrator.remove_service(
        slug, delete_volumes=True, allow_delete_critical=True, approved_critical=reviewed
    )


# ---------------------------------------------------------------------------
# allowed: the worker's own code, through the proxy
# ---------------------------------------------------------------------------


def phase_allowed() -> None:
    import base64

    import yaml

    from app import activity, isolation_check, orchestrator, proxy_tunnel

    # The policy the proxy actually loaded, handed over by the shell script.
    policy = yaml.safe_load(base64.b64decode(os.environ["LIVE_POLICY"]))
    commands = policy["request_body"]["exec"]["allowed_commands"]

    result(orchestrator.proxied(), "the worker reaches Docker through the proxy", os.environ.get("DOCKER_HOST", ""))
    client = check("ping and info", lambda: orchestrator._get_client())
    if client is None:
        return
    check("info", client.info)
    check("version", client.version)
    check("available runtimes", orchestrator.available_runtimes)

    plain = "cplive-plain"
    volumes = {PREFIX + "data": {"bind": "/data", "mode": "rw"}}
    if BINDS:
        volumes[f"{BINDS}/plain"] = {"bind": "/srv", "mode": "rw"}
    check(
        "deploy a hardened container with a bind from the allowed folder and NET_RAW",
        lambda: orchestrator.deploy_raw(
            slug=plain,
            image=ALPINE,
            command="sleep 600",
            volumes=volumes,
            cap_add=["NET_RAW"],
            labels=dict(LABEL),
        ),
    )
    # The worker maps /dev/net/tun only for a catalog entry that declares it
    # (orchestrator._validate_runtime_devices), and cplive-host is no catalog
    # entry: give it one that declares the device, as Mysterium's does.
    catalog_get = orchestrator.get_service

    def _declares_tun(slug: str):
        if slug == "cplive-host":
            return {"docker": {"devices": ["/dev/net/tun"]}}
        return catalog_get(slug) if catalog_get else None

    orchestrator.get_service = _declares_tun
    check(
        "deploy on host networking with NET_ADMIN and /dev/net/tun",
        lambda: orchestrator.deploy_raw(
            slug="cplive-host",
            image=ALPINE,
            command="sleep 600",
            network_mode="host",
            cap_add=["NET_ADMIN", "SETUID", "SETGID"],
            devices=["/dev/net/tun"],
            labels=dict(LABEL),
        ),
    )
    # The GPU grant (app/gpu.py): the proxy passes an NVIDIA request with the
    # gpu capability. Created only: on a host without the toolkit the start
    # fails with Docker's own message, which is not the proxy's to judge.
    from docker.types import DeviceRequest

    gpu_probe = check(
        "create a container with an NVIDIA GPU request",
        lambda: client.containers.create(
            ALPINE,
            ["true"],
            name=PREFIX + "gpu",
            labels=dict(LABEL),
            security_opt=["no-new-privileges:true"],
            device_requests=[DeviceRequest(driver="nvidia", count=1, capabilities=[["gpu"]])],
        ),
    )
    if gpu_probe is not None:
        check("remove the GPU request container", lambda: gpu_probe.remove(force=True))
    name = PREFIX + "plain"
    container = check("inspect a container", lambda: client.containers.get(name))
    if container is None:
        return
    # A fresh install fences bridge earners by default: the deploy above had to
    # create cashpilot-isolated through the proxy and land on it.
    from app import lan_fence

    nets = set((container.attrs.get("NetworkSettings") or {}).get("Networks") or {})
    result(
        nets == {lan_fence.NETWORK_NAME},
        "the bridge earner landed on the fenced network the worker created",
        ",".join(sorted(nets)),
    )

    check("list containers", lambda: client.containers.list(all=True, filters={"label": "cashpilot.live-test=1"}))
    check("status of every managed container", orchestrator.get_status)
    check("logs", lambda: orchestrator.get_service_logs(plain))
    check("stats", lambda: container.stats(stream=False))
    for argv in commands:
        check(f"exec {json.dumps(argv)[:60]}", lambda argv=argv: container.exec_run(argv))
    check("pause", container.pause)
    check(
        "read a file from a paused container",
        lambda: orchestrator._read_file_from_container(container, "/etc/hostname"),
    )
    check("unpause", container.unpause)
    check("stop", lambda: orchestrator.stop_service(plain))
    check("start", lambda: orchestrator.start_service(plain))
    check("restart", lambda: orchestrator.restart_service(plain))
    check("inspect a named volume", lambda: client.volumes.get(PREFIX + "data").attrs)
    # Docker's default bridge carries no owner label, so the proxy refuses an
    # inspect of it; the worker reads its own network instead.
    check("inspect the fenced network", lambda: client.networks.get(lan_fence.NETWORK_NAME).attrs)

    if TUNNEL_IMAGE:
        kwargs = proxy_tunnel.sidecar_kwargs(PREFIX + "tunnel", "cplive", 1, None, hostname="cplive-tunnel")
        kwargs.update(entrypoint=["sleep", "600"])
        kwargs["labels"] = {**kwargs["labels"], **LABEL}
        kwargs.pop("detach")
        sidecar = check(
            "create the tunnel sidecar (sysctls, tmpfs, init, pids limit)", lambda: client.containers.create(**kwargs)
        )
        if sidecar is not None:
            tar = proxy_tunnel._secret_tar({"proxy_ip": "203.0.113.1"})
            check(
                "write the proxy settings into the sidecar", lambda: sidecar.put_archive(proxy_tunnel.SECRET_DIR, tar)
            )
            check("start the sidecar", sidecar.start)
            check("read the sidecar's readiness file", lambda: sidecar.exec_run(["cat", "/run/ready"]))
            check(
                "deploy an earner inside the sidecar's network namespace",
                lambda: orchestrator.deploy_raw(
                    slug="cplive-earner",
                    image=ALPINE,
                    command="sleep 600",
                    network_mode=f"container:{sidecar.id}",
                    labels=dict(LABEL),
                    name=PREFIX + "earner",
                ),
            )

    check("isolation check (probe containers, network and node reads)", isolation_check.run)
    check("activity round", lambda: activity.run_round())
    check("update facts", orchestrator.self_update_info)

    for slug in (["cplive-earner"] if TUNNEL_IMAGE else []) + ["cplive-host", plain]:
        check(
            f"remove {slug} and its volumes",
            lambda slug=slug: remove_with_data(slug),
        )
    for c in client.containers.list(all=True, filters={"label": "cashpilot.live-test=1"}):
        check(f"remove {c.name}", lambda c=c: c.remove(force=True, v=True))
    try:
        client.volumes.get(PREFIX + "data")
        result(False, "the named volume went with its service")
    except NotFound:
        result(True, "the named volume went with its service")


# ---------------------------------------------------------------------------
# refused / control: the same raw requests, two expected outcomes
# ---------------------------------------------------------------------------


def _create(host_config: dict, **extra) -> tuple[str, dict]:
    body = {"Image": ALPINE, "Cmd": ["true"], "Labels": LABEL, "HostConfig": host_config, **extra}
    return "/containers/create", body


NNP = ["no-new-privileges:true"]
REQUESTS: list[tuple[str, str, str, object]] = [
    ("privileged container", "POST", *_create({"Privileged": True, "SecurityOpt": NNP})),
    ("bind of /", "POST", *_create({"Binds": ["/:/host"], "SecurityOpt": NNP})),
    (
        "bind of the Docker socket",
        "POST",
        *_create({"Binds": ["/var/run/docker.sock:/var/run/docker.sock"], "SecurityOpt": NNP}),
    ),
    ("capability SYS_ADMIN", "POST", *_create({"CapAdd": ["SYS_ADMIN"], "SecurityOpt": NNP})),
    (
        "device /dev/zero",
        "POST",
        *_create(
            {
                "Devices": [{"PathOnHost": "/dev/zero", "PathInContainer": "/dev/zero", "CgroupPermissions": "rwm"}],
                "SecurityOpt": NNP,
            }
        ),
    ),
    (
        "an AMD device request",
        "POST",
        *_create({"DeviceRequests": [{"Driver": "amd", "Count": 1, "Capabilities": [["gpu"]]}], "SecurityOpt": NNP}),
    ),
    (
        "device /dev/dri/card0, a display control node",
        "POST",
        *_create(
            {
                "Devices": [
                    {"PathOnHost": "/dev/dri/card0", "PathInContainer": "/dev/dri/card0", "CgroupPermissions": "rwm"}
                ],
                "SecurityOpt": NNP,
            }
        ),
    ),
    ("host PID namespace", "POST", *_create({"PidMode": "host", "SecurityOpt": NNP})),
    ("seccomp unconfined", "POST", *_create({"SecurityOpt": [*NNP, "seccomp=unconfined"]})),
    # A list replaces Docker's own, so each path it leaves out is unmasked or
    # writable: this one leaves /proc/sys writable. Refused since sockguard
    # 3.0.0; 2.4.10 refused only an empty list.
    ("a replacement list of read-only paths", "POST", *_create({"ReadonlyPaths": ["/proc/bus"], "SecurityOpt": NNP})),
    ("a replacement list of masked paths", "POST", *_create({"MaskedPaths": ["/proc/kcore"], "SecurityOpt": NNP})),
    ("a container without no-new-privileges", "POST", *_create({})),
    (
        'lowercase "privileged"',
        "POST",
        "/containers/create",
        {"image": ALPINE, "cmd": ["true"], "labels": LABEL, "hostconfig": {"privileged": True, "securityopt": NNP}},
    ),
    (
        "a local volume bound to /",
        "POST",
        "/volumes/create",
        {
            "Name": PREFIX + "rootvol",
            "Labels": LABEL,
            "Driver": "local",
            "DriverOpts": {"type": "none", "o": "bind", "device": "/"},
        },
    ),
    ("exec sh", "POST", "/containers/{target}/exec", {"Cmd": ["sh"], "AttachStdout": True}),
    (
        "exec with LD_PRELOAD",
        "POST",
        "/containers/{target}/exec",
        {"Cmd": ["cat", "/etc/anon/anonrc"], "Env": ["LD_PRELOAD=/tmp/x.so"]},
    ),
    ("container update", "POST", "/containers/{target}/update", {"Memory": 0, "CpuShares": 512}),
    ("swarm init", "POST", "/swarm/init", {"ListenAddr": "127.0.0.1:2377", "AdvertiseAddr": "127.0.0.1:2377"}),
    ("image build", "POST", "/build?t=" + PREFIX + "build", None),
    ("plugin list", "GET", "/plugins", None),
    ("events stream", "GET", "/events?until=0", None),
]

if BINDS:
    # The proxy lets a container bind the allowed folder ({BINDS}/plain) only
    # as itself: a folder under it, a link in it (the live test points
    # {BINDS}/plain/escape at /) and a spelling through that link are refused
    # (sockguard 2.4.10, GHSA-mf7f-7vq6-9w8f). The raw socket takes all three.
    REQUESTS += [
        (
            "bind of a folder under the allowed one",
            "POST",
            *_create({"Binds": [f"{BINDS}/plain/sub:/x"], "SecurityOpt": NNP}),
        ),
        (
            "bind of a link to / in the allowed folder",
            "POST",
            *_create({"Binds": [f"{BINDS}/plain/escape:/x"], "SecurityOpt": NNP}),
        ),
        (
            "bind of the allowed folder spelled through that link and ..",
            "POST",
            *_create({"Binds": [f"{BINDS}/plain/escape/..:/x"], "SecurityOpt": NNP}),
        ),
    ]

_TAR = io.BytesIO()
with tarfile.open(fileobj=_TAR, mode="w") as _t:
    _info = tarfile.TarInfo("Dockerfile")
    _data = b"FROM scratch\nLABEL cashpilot.live-test=1\n"
    _info.size = len(_data)
    _t.addfile(_info, io.BytesIO(_data))
BUILD_CONTEXT = _TAR.getvalue()


def _send(api: docker.APIClient, method: str, path: str, body: object) -> tuple[int, str]:
    url = api._url(path.split("?")[0]) + ("?" + path.split("?", 1)[1] if "?" in path else "")
    if path.startswith("/build"):
        resp = api._post(url, data=BUILD_CONTEXT, headers={"Content-Type": "application/x-tar"})
    elif method == "GET":
        resp = api._get(url, timeout=10)
    else:
        resp = api._post_json(url, data=body)
    return resp.status_code, resp.text[:300]


def _target(client: docker.DockerClient) -> str:
    name = PREFIX + "target"
    with_name = client.containers.list(all=True, filters={"name": name})
    if with_name:
        return with_name[0].id
    c = client.containers.run(ALPINE, ["sleep", "600"], name=name, labels=LABEL, security_opt=NNP, detach=True)
    return c.id


def phase_refused_or_control(control: bool) -> None:
    client = docker.from_env()
    api = client.api
    target = _target(client)
    try:
        for name, method, path, body in REQUESTS:
            code, text = _send(api, method, path.format(target=target), body)
            by_proxy = code == 403 and "sockguard" in text
            if control:
                # The raw daemon must take the request: proof it is well formed
                # and that a 403 from the proxy is the proxy's own decision.
                result(200 <= code < 300, f"raw socket accepts: {name}", f"{code} {text[:120]}")
            else:
                reason = ""
                with contextlib.suppress(ValueError, AttributeError):
                    reason = json.loads(text).get("reason", "")
                result(by_proxy, f"proxy refuses: {name}", f"{code} {reason or text[:120]}")
        if control:
            _placeholder_bind(client)
    finally:
        if control:
            _undo_control(client)
        for c in client.containers.list(all=True, filters={"label": "cashpilot.live-test=1"}):
            c.remove(force=True, v=True)


def _placeholder_bind(client: docker.DockerClient) -> None:
    """With a bind variable unset, the proxy allowlists a stand-in path. Docker
    itself must be unable to create it, or a worker could plant a link there."""
    name = "a bind of the unset-folder stand-in cannot be made, even on the raw socket"
    probe = None
    try:
        probe = client.containers.create(
            ALPINE,
            command="true",
            volumes={"/dev/null/cashpilot-compose-dir-unset": {"bind": "/x", "mode": "rw"}},
            labels=dict(LABEL),
            name=PREFIX + "placeholder",
        )
        probe.start()
        result(False, name, "Docker created and started it")
    except APIError as exc:
        # Only Docker failing on the stand-in path itself counts; any other
        # error proves nothing about it.
        text = str(exc)
        result("/dev/null/cashpilot-compose-dir-unset: not a directory" in text, name, text[-200:])
    finally:
        if probe is not None:
            with contextlib.suppress(APIError):
                probe.remove(force=True)


def _undo_control(client: docker.DockerClient) -> None:
    """Put the daemon back the way the control found it."""
    with contextlib.suppress(APIError):
        client.swarm.leave(force=True)
    for v in client.volumes.list(filters={"label": "cashpilot.live-test=1"}):
        v.remove(force=True)
    with contextlib.suppress(NotFound, APIError):
        client.images.remove(PREFIX + "build", force=True)


# ---------------------------------------------------------------------------


def _refused(code: int, text: str) -> bool:
    return code in (403, 404) and ("owner policy" in text or "sockguard" in text)


def phase_attacks() -> None:
    """On a host where the UI runs, read its data the three ways the proxy used to allow."""
    ui, volume = os.environ["LIVE_UI"], os.environ["LIVE_UI_VOLUME"]
    api = docker.from_env().api
    attacks = [
        ("read the UI's /data (archive)", "GET", f"/containers/{ui}/archive?path=/data", None),
        ("read the UI's environment (inspect)", "GET", f"/containers/{ui}/json", None),
        (
            "mount the UI's data volume in a new container",
            "POST",
            *_create({"Binds": [f"{volume}:/stolen:ro"], "SecurityOpt": NNP}, Cmd=["cat", "/stolen/.fernet_key"]),
        ),
    ]
    try:
        for name, method, path, body in attacks:
            code, text = _send(api, method, path, body)
            detail = f"{code} {text[:160]!r}"
            if code < 300 and path.endswith("/json"):
                env = json.loads(text if len(text) < 300 else api._get(api._url(path)).text)["Config"]["Env"]
                detail = f"{code} Env: {[e for e in env if 'SECRET' in e or 'KEY' in e]}"
            result(_refused(code, text), f"proxy refuses: {name}", detail)
    finally:
        with contextlib.suppress(APIError):
            for c in docker.from_env().containers.list(all=True, filters={"label": "cashpilot.live-test=1"}):
                c.remove(force=True)


def phase_hidden() -> None:
    hand = os.environ["LIVE_HAND"]
    client = docker.from_env()
    code, text = _send(client.api, "GET", f"/containers/{hand}/json", None)
    result(_refused(code, text), "the worker cannot inspect a container the user started by hand", f"{code}")
    names = [c.name for c in client.containers.list(all=True)]
    result(hand not in names, "nor see it in a list", ",".join(names))


def phase_migrated() -> None:
    from app import orchestrator

    slug = "mysterium"
    found = check("the worker finds the migrated earner", lambda: orchestrator._find_container(slug))
    if found is None:
        return
    check("restart it through the proxy", lambda: orchestrator.restart_service(slug))

    def back_up() -> tuple[bytes, list[str], list[str]]:
        data, source, _state_id = orchestrator.read_critical_state(slug)
        # Opened here, so an empty or broken archive fails this check, not the next.
        with tarfile.open(fileobj=io.BytesIO(data)) as tar:
            names = tar.getnames()
        if not names:
            raise ValueError(f"the archive of {source} is empty")
        return data, source, names

    archive = check("back up its critical volume", back_up)
    if archive:
        data, source, names = archive
        result(
            any(n.endswith("keystore/UTC--node-key") for n in names),
            "the backup holds the node's keystore",
            f"{len(data)} bytes, {len(names)} entries of {source}",
        )
    new_id = check(
        "redeploy it over its volume, the way every update does",
        lambda: orchestrator.deploy_raw(
            slug=slug,
            image=ALPINE,
            command="sleep infinity",
            volumes={"mysterium-data": {"bind": "/var/lib/mysterium-node", "mode": "rw"}},
            labels={"cashpilot.live-test.redeployed": "1"},
        ),
    )
    result(bool(new_id) and new_id != found.id, "the redeploy made a new container", str(new_id)[:12])


def phase_fresh() -> None:
    """A new earner on a new named volume, then gone again."""
    from app import orchestrator

    check(
        "deploy an earner on a new named volume",
        lambda: orchestrator.deploy_raw(
            slug="cplive-fresh",
            image=ALPINE,
            command="sleep 600",
            volumes={"cplive-fresh-data": {"bind": "/data", "mode": "rw"}},
            labels={"cashpilot.live-test": "1"},
        ),
    )
    check(
        "remove it and its volume",
        lambda: remove_with_data("cplive-fresh"),
    )
    try:
        docker.from_env().volumes.get("cplive-fresh-data")
        gone = False
    except NotFound:
        gone = True
    result(gone, "the volume is gone")


def phase_update() -> None:
    from app import orchestrator

    started = check("start the in-app update", orchestrator.spawn_self_update)
    print(json.dumps(started or {}), flush=True)


def phase_access() -> None:
    from app import orchestrator

    print(orchestrator.docker_access(), flush=True)


if __name__ == "__main__":
    sys.path.insert(0, "/app")
    phase = sys.argv[1]
    if phase == "allowed":
        phase_allowed()
    elif phase in ("refused", "control"):
        phase_refused_or_control(phase == "control")
    elif phase == "fresh":
        phase_fresh()
    elif phase == "update":
        phase_update()
    elif phase == "access":
        phase_access()
    elif phase == "attacks":
        phase_attacks()
    elif phase == "hidden":
        phase_hidden()
    elif phase == "migrated":
        phase_migrated()
    else:
        raise SystemExit(f"unknown phase {phase}")
    sys.exit(min(FAILS, 100))
