#!/usr/bin/env bash
#
# 4.0.0 release-rehearsal proof: the Desktop setting "logins as a file" keeps a made-up earner
# login OUT of the Docker container config, while still delivering it to the started program.
#
# A standalone check, not part of the app's own code. Runs against the BUILT linux-amd64 Desktop artifact.
#
# ── SHAPE ────────────────────────────────────────────────────────────────────────────────────────
#   ONE run = ONE mode on ONE fresh throwaway machine:
#       proof.sh file       # the window sets earnerSecrets=file
#       proof.sh control    # the setting is left at its default ("env")
#   The script DELETES NOTHING: it stops no container, removes no volume, drops no firewall rule.
#   A machine that deletes nothing cannot delete anything foreign. Between runs YOU reset from
#   OUTSIDE the script (a new VM, or a clone of a prepared one, or a second GitHub runner). The
#   start guard refuses a second run on the same machine (it is no longer empty).
#
#   The whole proof holds only when BOTH `file` and `control` pass on the SAME app file — each run
#   prints the app's SHA-256 so the two can be matched.
#
# ── VENUE (hard rule) ──────────────────────────────────────────────────────────────────────────
#   A THROWAWAY x86_64 machine with its OWN Docker and NO containers or volumes of any kind.
#     1st choice: a GitHub runner (ubuntu-24.04). Public code + a made-up login only.
#     else:       a throwaway Lima VM, discarded afterwards.
#   Needs root: it brings up a network namespace and inserts an iptables rule (never removed).
#   No host names live in this script (it is public).
#
# ── WHY A NETWORK NAMESPACE ──────────────────────────────────────────────────────────────────────
#   The app does NOT only pass the login to the container: after a deploy it also runs a HOST-SIDE
#   earnings collector that authenticates to the provider with the saved login (desktop-start
#   deploy.rs -> start_post_deploy_collect; the live collector posts email+password). A container-
#   only firewall rule would not stop that. So the app (and tauri-driver, WebKitWebDriver, Xvfb)
#   run in their own net namespace with no way out. Docker still works because the daemon is
#   reached through its unix socket (the socket file crosses the namespace), and the containers it
#   starts live OUTSIDE the namespace — which is why the DOCKER-USER DROP is still needed for them.
#
set -euo pipefail
export DOCKER_HOST="unix:///var/run/docker.sock"   # talk only to the local daemon (script + app)
unset DOCKER_CONTEXT                               # a context must not override the socket above

say() { printf '\n=== %s ===\n' "$*"; }
die() { printf '\nFAIL: %s\n' "$*" >&2; exit 1; }

MODE="${1:?usage: proof.sh file|control}"
case "$MODE" in file|control) ;; *) die "mode must be 'file' or 'control', not '$MODE'" ;; esac
# Demo-only negative controls (keep the deliberate RED cases reproducible), for `file` mode:
#   REHEARSAL_DEMO_FILE_OFF=1   the window skips the file-mode step, so the login stays in env mode
#                               and check 2 must catch it (a standing RED proof of check 2).
#   REHEARSAL_DEMO_GREP_BREAK=1 forces a grep error inside the absence search, so the script must go
#                               RED instead of reading the error as "absent" (a standing RED proof of
#                               the herestring fix).
# Never set either for a real proof. Each must be unset/empty or EXACTLY 1 (0 is a misconfig -> die),
# and reaching PASS with one set is itself RED (see the end guard) — the demo MUST fail earlier.
DEMO_OFF="${REHEARSAL_DEMO_FILE_OFF:-}"
DEMO_GREP="${REHEARSAL_DEMO_GREP_BREAK:-}"
case "$DEMO_OFF"  in ""|1) ;; *) die "REHEARSAL_DEMO_FILE_OFF must be unset/empty or exactly 1, not '$DEMO_OFF'" ;; esac
case "$DEMO_GREP" in ""|1) ;; *) die "REHEARSAL_DEMO_GREP_BREAK must be unset/empty or exactly 1, not '$DEMO_GREP'" ;; esac
in_demo() { [ -n "$DEMO_OFF$DEMO_GREP" ]; }

# ── inputs ───────────────────────────────────────────────────────────────────────────────────────
APP_TARBALL="${APP_TARBALL:?path to CashPilot-Desktop-linux-amd64.tar.gz}"
SERVICE="${SERVICE:-honeygain}"
SECRET_KEY="${SECRET_KEY:-HONEYGAIN_PASSWORD}"
IMAGE="${IMAGE:?the catalog image:tag for $SERVICE (pulled first, then egress is cut)}"
PROBE_IMAGE="${PROBE_IMAGE:-busybox:1.37.0}"   # pinned tag, never :latest
NET_PROBE_URL="${NET_PROBE_URL:-http://example.com}"
WEBDRIVER_PORT="${CASHPILOT_TAURI_DRIVER_PORT:-4444}"

NONCE="INSPECTPROOF-$(cat /proc/sys/kernel/random/uuid 2>/dev/null || uuidgen)"
NONCE_B64="$(printf '%s' "$NONCE" | base64 | tr -d '\n')"
WORK="$(mktemp -d)"
APP_DIR="$WORK/app"
APP_BIN="$APP_DIR/CashPilot Desktop"   # the packaged binary name (tauri mainBinaryName)
CONTAINER="cashpilot-$SERVICE"
DATA_DIR="$WORK/data"
LOG="$DATA_DIR/logs/desktop.log"       # the app's own log (desktop-app app.rs: logs/desktop.log)
PROBE_IDS=""                           # full ids of THIS script's own probe containers, to exclude

# ── start guard (empty throwaway daemon) ──────────────────────────────────────────────────────────
guard_throwaway() {
  local b; for b in docker unshare ip iptables curl python3 sha256sum tauri-driver WebKitWebDriver xvfb-run tar; do
    command -v "$b" >/dev/null || die "$b is required"
  done
  [ "$(id -u)" = 0 ] || die "run as root: unshare --net and iptables need it"
  [ "${CASHPILOT_REHEARSAL_THROWAWAY:-}" = "1" ] || die \
    "set CASHPILOT_REHEARSAL_THROWAWAY=1 to confirm this is a throwaway box with its own Docker"
  unshare --net -- true || die "unshare --net does not work here (need a user/root namespace)"
  docker info >/dev/null 2>&1 || die "the docker daemon is not reachable on $DOCKER_HOST"
  # Must be EMPTY: no containers at all, no cashpilot volumes. This also makes a second run on the
  # same machine refuse. An inventory that errors stops the run; it never reads as "empty".
  local containers vols
  containers="$(docker ps -aq)" || die "could not list containers"
  [ -z "$containers" ] || die "this docker has containers; refusing (not an empty throwaway daemon)"
  vols="$(docker volume ls -q)" || die "could not list volumes"
  [ -z "$vols" ] || die "this docker has volumes; refusing (not an empty throwaway daemon)"
  return 0
}

# ── app lifecycle + deploy driver ─────────────────────────────────────────────────────────────────
seed_config() {
  mkdir -p "$DATA_DIR"
  # Skip first-run onboarding so the driver opens straight to the main UI. mode:"lead" is exactly
  # what complete_onboarding writes for "run everything here" (desktop-app app.rs) and is REQUIRED:
  # firstRunComplete with an empty mode is refused as a Desktop 1.x config (config.rs
  # detect_desktop_1x). earnerSecrets is NOT seeded: the window is the only thing that sets it.
  printf '{"firstRunComplete":true,"mode":"lead"}\n' > "$DATA_DIR/config.json"
}

config_mode() {  # on-disk earnerSecrets, lowercased (empty if the key is absent). RED if the file
                 # is missing or malformed — never silently empty.
  python3 -IB -c 'import json,sys
d=json.load(open(sys.argv[1]))
print((d.get("earnerSecrets") or "").strip().lower())' "$DATA_DIR/config.json" \
    || die "config.json is missing or malformed at $DATA_DIR/config.json"
}

# Element-based driver via tauri-driver + WebKitWebDriver (Linux), shipped markup only (data-*),
# no test-only code in the app. For the FILE run it sets the mode in the window; for the CONTROL
# run (MODE=env) it never touches the setting. Selectors from the 4.0.0 frontend:
#   Settings   button[data-view="settings"] -> #settings-variables
#   file mode  input[data-setting="earnerSecrets"] (set "file") -> #save-settings ; [data-save-note="saved"]
#   wizard     button[data-view="wizard"] : step1 button[data-category] -> #wizard-next ->
#              step2 button[data-wizard-service="<slug>"] -> #wizard-next -> step3 setup
#   login      input[data-wizard-env="<KEY>"]
#   deploy     button[data-wizard-action="deploy"][data-slug="<slug>"]
#   consent    [data-deploy-consent="go"] ; replace confirm [data-answer="yes"]
#   result     [data-deploy-panel="<slug>"] [data-deploy-notice="ok"|"failed"|"missing"]
# Service-specific points (category, extra fields, consent copy) were checked in an earlier run.
write_wd_client() {  # $1 = path for the Python W3C WebDriver client (stdlib only)
  cat > "$1" <<'PYEOF'
import json, os, sys, time, urllib.request, urllib.error

BASE = "http://127.0.0.1:" + os.environ["WD_PORT"]
APP, DATA = os.environ["APP_BIN"], os.environ["DATA_DIR"]
SERVICE, KEY = os.environ["SERVICE"], os.environ["SECRET_KEY"]
VAL = os.environ["SECRET_VALUE"]
# "file" only when the window should set file mode; "env" (control) or the demo never touches it.
SET_FILE = os.environ["EARNER_SECRETS"] == "file" and os.environ.get("DEMO_OFF", "") != "1"
EKEY = "element-6066-11e4-a52e-4f735466cecf"

def log(m): print("[driver] " + m, file=sys.stderr, flush=True)

def req(method, path, body=None):
    data = json.dumps(body).encode() if body is not None else None
    r = urllib.request.Request(BASE + path, data=data, method=method,
                               headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(r, timeout=60) as resp:
        return json.loads(resp.read() or "{}")

caps = {"capabilities": {"alwaysMatch": {
    "tauri:options": {"application": APP, "args": ["--data-dir", DATA]}}}}
SID = None
for _ in range(60):
    try:
        SID = req("POST", "/session", caps)["value"]["sessionId"]; break
    except Exception:
        time.sleep(0.5)
if not SID:
    log("could not create a WebDriver session"); sys.exit(2)
S = "/session/" + SID

def _eid(v):
    return (v or {}).get(EKEY) or (next(iter(v.values()), None) if isinstance(v, dict) else None)

def find(css, timeout=20):
    end = time.time() + timeout
    while time.time() < end:
        try:
            eid = _eid(req("POST", S + "/element", {"using": "css selector", "value": css}).get("value"))
            if eid: return eid
        except Exception:
            pass
        time.sleep(0.3)
    return None

def find_all(css):
    try:
        return [_eid(v) for v in req("POST", S + "/elements",
                {"using": "css selector", "value": css}).get("value", []) if _eid(v)]
    except Exception:
        return []

def quit_fail(msg):
    log("FAIL " + msg)
    try: req("DELETE", S)
    except Exception: pass
    sys.exit(3)

def need(css, timeout=20):
    eid = find(css, timeout)
    if not eid: quit_fail("element not found: " + css)
    return eid

def click_eid(eid): req("POST", S + "/element/%s/click" % eid, {})
def click(css, timeout=20): click_eid(need(css, timeout))
def set_value(eid, text):
    req("POST", S + "/element/%s/clear" % eid, {})
    req("POST", S + "/element/%s/value" % eid, {"text": text})
def prop(eid, name):
    return req("GET", S + "/element/%s/property/%s" % (eid, name)).get("value")
def attr(eid, name):
    return req("GET", S + "/element/%s/attribute/%s" % (eid, name)).get("value")
def present(css, timeout=3):
    return find(css, timeout) is not None

try:
    if SET_FILE:
        log("open Settings, set earnerSecrets=file")
        click('button[data-view="settings"]'); need('#settings-variables')
        set_value(need('input[data-setting="earnerSecrets"]'), "file")
        click('#save-settings')
        if not present('[data-save-note="saved"]', 20):
            quit_fail("the Save did not report saved (no [data-save-note=\"saved\"])")
        if ((prop(need('input[data-setting="earnerSecrets"]'), "value") or "").strip().lower() != "file"):
            quit_fail("earnerSecrets in the window is not file after Save")

    log("open wizard")
    click('button[data-view="wizard"]')
    values = []
    for c in find_all('button[data-category]'):   # read before any click: a click redraws the page
        v = attr(c, "data-category")
        if v and v not in values: values.append(v)
    if not values: quit_fail("no wizard categories on step 1")
    for v in values:
        css = 'button[data-category="%s"]' % v
        if attr(need(css), "aria-pressed") != "true": click(css)
        if attr(need(css), "aria-pressed") != "true": quit_fail("category not selected: " + v)
    click('#wizard-next')
    log("pick service " + SERVICE)
    click('button[data-wizard-service="%s"]' % SERVICE)
    click('#wizard-next')

    set_value(need('input[data-wizard-env="%s"]' % KEY), VAL)
    for eid in find_all('input[data-wizard-env]'):
        try:
            if not (prop(eid, "value") or ""):
                set_value(eid, "rehearsal-filler")
        except Exception:
            pass
    if (prop(need('input[data-wizard-env="%s"]' % KEY), "value") or "") != VAL:
        set_value(need('input[data-wizard-env="%s"]' % KEY), VAL)

    log("click Deploy")
    click('button[data-wizard-action="deploy"][data-slug="%s"]' % SERVICE)
    if present('[data-deploy-consent="go"]', 5):
        log("consent -> go"); click('[data-deploy-consent="go"]', 5)
    if present('[data-answer="yes"]', 3):
        log("replace confirm -> yes"); click('[data-answer="yes"]', 3)
    panel = '[data-deploy-panel="%s"]' % SERVICE
    end = time.time() + 120
    while time.time() < end:
        if present(panel + ' [data-deploy-notice="ok"]', 1):
            log("deploy ok"); break
        if present(panel + ' [data-deploy-notice="failed"]', 1):
            quit_fail("deploy reported failed")
        if present(panel + ' [data-deploy-notice="missing"]', 1):
            quit_fail("deploy reported missing fields")
        time.sleep(0.5)
    else:
        quit_fail("deploy did not reach the ok state in time")

    req("DELETE", S)   # ends the session; tauri-driver stops the app
    log("session closed")
except SystemExit:
    raise
except Exception as e:
    quit_fail("unexpected: " + repr(e))
PYEOF
}

drive() {  # launch the app inside its own net namespace and drive it; $1 = file|env
  export TAURI_WEBVIEW_AUTOMATION=true
  local client="$WORK/wd_client.py"
  write_wd_client "$client"
  # One net namespace (no way out) holds the app + tauri-driver + WebKitWebDriver + Xvfb, so the
  # host-side post-deploy collector cannot send the login out. The app starts with NO CASHPILOT_*
  # in its environment (nothing can taint earnerSecrets) plus TAURI_WEBVIEW_AUTOMATION and the
  # GDK/webkit vars that let webkit render under Xvfb (as packaging/desktop/open.sh does).
  WD_PORT="$WEBDRIVER_PORT" APP_BIN="$APP_BIN" DATA_DIR="$DATA_DIR" SERVICE="$SERVICE" \
  SECRET_KEY="$SECRET_KEY" SECRET_VALUE="$NONCE" EARNER_SECRETS="$1" DEMO_OFF="$DEMO_OFF" \
  CLIENT="$client" TD_LOG="$DATA_DIR/tauri-driver.log" \
  GDK_BACKEND=x11 LIBGL_ALWAYS_SOFTWARE=1 WEBKIT_DISABLE_DMABUF_RENDERER=1 \
  unshare --net -- xvfb-run -a -s "-screen 0 1280x900x24" bash -c '
    set -e
    unset ${!CASHPILOT_@} 2>/dev/null || true   # the app sees no CASHPILOT_* at all
    ip link set lo up || { echo "ip link set lo up failed" >&2; exit 1; }
    tauri-driver --port "$WD_PORT" --native-driver "$(command -v WebKitWebDriver)" > "$TD_LOG" 2>&1 &
    tdpid=$!
    trap "kill $tdpid 2>/dev/null || true" EXIT
    python3 -IB "$CLIENT"
  ' || die "the WebDriver session could not drive the window (see $DATA_DIR/tauri-driver.log and $LOG). If the app or webkit will not start without a network, STOP and report before loosening isolation."
}

deploy() {  # $1 = file|env — fresh folder, drive, wait for the container
  rm -rf "$DATA_DIR"; seed_config
  m="$(config_mode)" || die "config.json is missing or malformed at $DATA_DIR/config.json"
  [ "$m" != file ] || die "the seed already says earnerSecrets=file — the window must set it"
  drive "$1"
  local n
  for n in $(seq 1 60); do docker inspect "$CONTAINER" >/dev/null 2>&1 && break; sleep 1; done
  docker inspect "$CONTAINER" >/dev/null 2>&1 || die "the deploy did not create $CONTAINER (mode=$1)"
}

# ── network isolation probes (a command error stops RED; only a real network failure = blocked) ───
host_reaches() { curl -sS --max-time 10 -o /dev/null "$NET_PROBE_URL"; }   # 0 = reached
ns_reaches() {   # 0 = reached, 1 = network-blocked, else die
  local rc=0
  unshare --net -- bash -c 'ip link set lo up 2>/dev/null; curl -sS --max-time 10 -o /dev/null "$1"' _ "$NET_PROBE_URL" || rc=$?
  case $rc in 0) return 0 ;; 6|7|28) return 1 ;; *) die "the namespace probe failed unexpectedly (curl rc=$rc)" ;; esac
}
container_reaches() {  # $1 = container name; 0 = reached, 1 = network-blocked, else die; leaves the container
  local rc=0
  docker run --name "$1" "$PROBE_IMAGE" sh -c 'wget -T 10 -q -O /dev/null "$1"' sh "$NET_PROBE_URL" || rc=$?
  PROBE_IDS="$PROBE_IDS $(docker inspect -f '{{.Id}}' "$1" 2>/dev/null || true)"
  case $rc in 0) return 0 ;; 1) return 1 ;; *) die "the probe container could not run (docker rc=$rc); cannot judge egress" ;; esac
}

# ── searches (grep rc 1 = not found [fine]; rc >= 2 = error [RED]) ─────────────────────────────────
search_stdin() {  # 0 = nonce present, 1 = absent, die on grep error (rc>=2).
  # MUST be fed by a herestring or `<` redirect, NEVER `... | search_stdin`: a pipe runs this in a
  # subshell, so its die would exit only that subshell and the caller would read it as "absent".
  local rc=0
  if [ -n "$DEMO_GREP" ]; then
    # DEMO: force a grep error (rc 2, a missing file) to prove a broken search goes RED, not "absent".
    grep -F -e "$NONCE" -e "$NONCE_B64" -- /nonexistent/rehearsal-demo-grep-break >/dev/null 2>&1 || rc=$?
  else
    grep -F -e "$NONCE" -e "$NONCE_B64" >/dev/null || rc=$?
  fi
  case $rc in 0) return 0 ;; 1) return 1 ;; *) die "grep failed (rc=$rc)" ;; esac
}

entrypoint_is_file_mode() {  # 0 = cashpilot-env entrypoint (file mode), 1 = not, die on grep error
  local ep rc=0; ep="$(docker inspect "$CONTAINER" -f '{{json .Config.Entrypoint}}')" || die "could not inspect $CONTAINER entrypoint"
  grep -qF '/run/cashpilot-secret/cashpilot-env' <<<"$ep" || rc=$?
  case $rc in 0) return 0 ;; 1) return 1 ;; *) die "grep of the entrypoint failed (rc=$rc)" ;; esac
}
# File mode copies /run/cashpilot-secret/{env,cashpilot-env} INTO the container filesystem between
# `docker create` and `docker start` (desktop-native secretenv.rs: tar entries, NOT a bind mount /
# volume / tmpfs). So prove the copied FILE is in the container fs (works on a created/exited one),
# never a Mounts check — a Mounts check for /run/cashpilot-secret is ALWAYS false here.
secret_file_in_container() {
  docker cp "$CONTAINER:/run/cashpilot-secret/env" - 2>/dev/null | tar -tf - >/dev/null 2>&1 \
    || die "file mode was not active: /run/cashpilot-secret/env is not in the container filesystem"
}
secret_file_absent_in_container() {  # the control (env mode) must NOT have the copied-in secret file.
  # Accept ONLY Docker's genuine "not present" answer as proof of absence. Any other cp
  # failure (container vanished, daemon error, permission) is RED — never a silent "absent".
  local err rc=0
  err="$(docker cp "$CONTAINER:/run/cashpilot-secret/env" - 2>&1 >/dev/null)" || rc=$?
  if [ "$rc" = 0 ]; then
    die "the control has /run/cashpilot-secret/env in the container — that is file mode, not env"
  fi
  grep -qi 'could not find the file' <<<"$err" \
    || die "docker cp of /run/cashpilot-secret/env failed for another reason (rc=$rc), cannot judge absence: $err"
  return 0
}
config_env_lacks_nonce() {  # file mode: the login value must NOT be in the plain container config
  local j rc=0; j="$(docker inspect "$CONTAINER" --format '{{json .Config.Env}}')" || die "could not inspect $CONTAINER Config.Env"
  grep -qF -e "$NONCE" -e "$NONCE_B64" <<<"$j" || rc=$?
  case $rc in 0) die "file mode leaked: the login value is in the container Config.Env" ;; 1) return 0 ;; *) die "grep of Config.Env failed (rc=$rc)" ;; esac
}
prove_file_mode_active() {
  entrypoint_is_file_mode || die "file mode was not active: entrypoint is not cashpilot-env"
  secret_file_in_container
  config_env_lacks_nonce
}
prove_not_file_mode() {
  if entrypoint_is_file_mode; then die "the control is in file mode (cashpilot-env entrypoint) — it must not be"; fi
  secret_file_absent_in_container
  return 0
}

absent_everywhere() {  # the NONCE must be in NO container (except our probes) and NO volume and not the log
  local all id vol out n=0 hit=0 svc vols
  all="$(docker ps -aq --no-trunc)" || die "could not list containers"
  svc="$(docker inspect -f '{{.Id}}' "$CONTAINER")" || die "cannot read the service container id"
  printf '%s\n' "$all" | grep -qxF "$svc" || die "the service container $CONTAINER is not present"
  for id in $all; do
    case " $PROBE_IDS " in *" $id "*) continue ;; esac   # skip the script's own probe containers
    n=$((n+1))
    out="$(docker inspect "$id")" || die "could not inspect container $id"
    search_stdin <<<"$out" && { echo "  found in container config $id"; hit=1; }
  done
  [ "$n" -ge 1 ] || die "no containers to search (excluding probes) — this check would pass on nothing"
  [ -s "$LOG" ] || die "the app log $LOG is missing or empty — nothing to check"
  vols="$(docker volume ls -q)" || die "could not list volumes"
  for vol in $vols; do
    out="$(docker volume inspect "$vol")" || die "could not inspect volume $vol"
    search_stdin <<<"$out" && { echo "  found in volume $vol"; hit=1; }
  done
  search_stdin < "$LOG" && { echo "  found in app log"; hit=1; }
  return $hit
}

program_has_login() {  # the login must be in the live environment of the SERVICE's own program.
  # Docker's init is the container's first process, and cashpilot-env only hands over, so neither
  # counts. A program may just be starting: look for up to 30 s. 0 = found, 1 = a program ran
  # without it, die = no program could be read. Prints the program, never the value.
  local n pid pids exe rc seen=0
  for n in $(seq 1 30); do
    pids="$(docker top "$CONTAINER" -o pid 2>/dev/null | awk 'NR > 1 { print $1 }')" || pids=""
    for pid in $pids; do
      exe="$(readlink "/proc/$pid/exe" 2>/dev/null)" || continue
      case "$exe" in */docker-init|*/cashpilot-env) continue ;; esac
      rc=0
      grep -zFxq -e "$SECRET_KEY=$NONCE" "/proc/$pid/environ" 2>/dev/null || rc=$?
      case $rc in
        0) echo "  the login is in the environment of $exe"; return 0 ;;
        1) seen=1 ;;
      esac   # anything else: the process has ended meanwhile
    done
    sleep 1
  done
  [ "$seen" = 0 ] || return 1
  die "no program of the service could be read within 30 s"
}

config_env_has_key_nonce() {  # the control: EXACTLY SECRET_KEY=NONCE in docker inspect Config.Env
  local j; j="$(docker inspect "$CONTAINER" --format '{{json .Config.Env}}')" || die "could not inspect $CONTAINER Config.Env"
  printf '%s' "$j" | SECRET_KEY="$SECRET_KEY" NONCE="$NONCE" python3 -IB -c 'import json,sys,os
env=json.load(sys.stdin)
sys.exit(0 if (os.environ["SECRET_KEY"]+"="+os.environ["NONCE"]) in env else 1)'
}

# ── run ────────────────────────────────────────────────────────────────────────────────────────
guard_throwaway            # NO trap, NO cleanup — this machine is thrown away afterwards

say "unpack the built app (mode=$MODE)"
mkdir -p "$APP_DIR"; tar xzf "$APP_TARBALL" -C "$APP_DIR"
[ -x "$APP_BIN" ] || APP_BIN="$(find "$APP_DIR" -type f -name 'CashPilot Desktop' | head -1)"
[ -n "$APP_BIN" ] && [ -x "$APP_BIN" ] || die "the 'CashPilot Desktop' binary was not found in $APP_TARBALL"
APP_SHA="$(sha256sum "$APP_BIN" | awk '{print $1}')" || die "could not hash the app binary"
echo "  app sha256 = $APP_SHA   (both file and control must run on this same value)"

say "1. pull the image (and the probe) first, then cut container egress"
docker pull "$IMAGE"
docker pull "$PROBE_IMAGE"
container_reaches cp-rehearsal-probe-pre || die "control failed: the probe container could not reach $NET_PROBE_URL before the DROP"
iptables -I DOCKER-USER -j DROP            # never removed; this machine is discarded

say "0. prove outbound isolation (host reaches the net; the app namespace and a container do not)"
host_reaches || die "control failed: the host cannot reach $NET_PROBE_URL, so the probes prove nothing"
if ns_reaches; then die "the app namespace reached the internet; outbound isolation is not in place"; fi
if container_reaches cp-rehearsal-probe-post; then die "a container reached the internet after the DROP"; fi
echo "  OK: host reaches $NET_PROBE_URL; the app namespace and a container cannot"

if [ "$MODE" = file ]; then
  say "FILE run: the window sets earnerSecrets=file; deploy $SERVICE, login = <nonce> (never sent)"
  deploy file
  if [ -z "$DEMO_OFF" ]; then
    m="$(config_mode)" || die "config.json is missing or malformed at $DATA_DIR/config.json"
    [ "$m" = file ] || die "config.json does not say file after the UI save — the window did not set the mode"
    prove_file_mode_active
    echo "  OK: the window set file mode (on disk) and the container is in file mode"
  else
    echo "  DEMO: file-mode step skipped — expecting check 2 to catch the login"
  fi

  say "2. the login must be absent from every container (except probes), every volume and the log"
  absent_everywhere && echo "  OK: the nonce and its base64 are absent from inspect/volumes/log" \
    || die "the made-up login was found in the container config/volume/log"

  say "3. reverse check: the live program process has the exact $SECRET_KEY=<nonce> in its environment"
  program_has_login && echo "  OK: /proc/<pid>/environ has $SECRET_KEY=<nonce> — delivered, not lost" \
    || die "the login did not reach the running program under $SECRET_KEY; 'absent from inspect' would be a false pass"
else
  say "CONTROL run: the setting is left at its default (env); the nonce must be in Config.Env"
  deploy env
  m="$(config_mode)" || die "config.json is missing or malformed at $DATA_DIR/config.json"
  [ "$m" != file ] || die "the control has earnerSecrets=file on disk — it must be left at the default"
  prove_not_file_mode
  config_env_has_key_nonce && echo "  OK: the control has $SECRET_KEY=<nonce> in Config.Env, so the absence check is real" \
    || die "the control did not have $SECRET_KEY=<nonce> in Config.Env: the search is not a real check"
fi

# A deliberate-RED demo must have failed earlier (check 2 caught the leak, or the broken search went
# RED). Reaching here with a demo var set means the failure was NOT caught — that is itself RED.
if in_demo; then
  die "a demo var was set (REHEARSAL_DEMO_FILE_OFF / REHEARSAL_DEMO_GREP_BREAK) but the run reached the end: the deliberate failure was not caught, so the proof is not sound"
fi

say "PASS (mode=$MODE, app sha256=$APP_SHA) — now DISCARD this machine; it is spent (DROP rule left in place)"
