#!/usr/bin/env bash
pause() { : > "$PAUSE_DIR/reached"; while [ ! -e "$PAUSE_DIR/go" ]; do sleep 0.05; done; }
log() { if [ -n "$CALLS" ]; then echo "$1" >> "$CALLS"; fi; }
alive() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null; }
case "$1" in
  inspect)
    case "$*" in
      *Config.Env*) echo PATH=/usr/bin; if [ -n "$FAKE_WORKER_ENV" ]; then printf '%s\n' "$FAKE_WORKER_ENV"; fi;;
      *Mounts*) printf '%s\n' "${FAKE_WORKER_MOUNTS-/data}";;
      *) echo cashpilot-image;;
    esac
    exit 0;;
  run)
    script="${@: -1}"
    name=copy
    prev=
    for arg in "$@"; do
      if [ "$prev" = --name ]; then name="$arg"; fi
      if [ "$prev" = -e ]; then case "$arg" in LOCK_ID=*) export "$arg";; esac; fi
      if [ "$prev" = -e ]; then case "$arg" in DATA=/data*) export DATA="$FAKE_WORKER_DATA${arg#DATA=/data}";; esac; fi
      prev="$arg"
    done
    if [ -n "$FAKE_STATE" ] && [ -e "$FAKE_STATE/leftover-$name" ]; then
      echo "Conflict. The container name \"/$name\" is already in use" >&2
      exit 125
    fi
    case "$*" in
      *"--volumes-from cashpilot-worker"*)
        log worker-copy
        script="${script//\/saved/$FAKE_WORKER_BACKUP}"
        script="${script//\/data/$FAKE_WORKER_DATA}"
        hook="$WORKER_HOOK";;
      *)
        case "$*" in
          *"--entrypoint mkdir "*" /data/.restore.lock") script="mkdir /data/.restore.lock" ;;
          *"--entrypoint rmdir "*" /data/.restore.lock") script="rmdir /data/.restore.lock" ;;
        esac
        case "$script" in
          *"mkdir /data/.restore.lock"*) log take-lock ;;
          *"rmdir /data/.restore.lock"*)
            log release-lock
            for f in "$FAKE_STATE"/container-*.pid; do
              if [ -n "$FAKE_STATE" ] && alive "$f"; then log copy-running-at-release; fi
            done
            if [ "$LOCK_FAULT" = stuck ]; then exit 130; fi
            case "$LOCK_FAULT" in
              drop|signal)
                if mkdir "$FAKE_DATA/drop-failed" 2>/dev/null; then
                  if [ "$LOCK_FAULT" = signal ]; then kill -INT "$PPID"; exit 130; fi
                  exit 125
                fi
                if [ "$LOCK_FAULT" = drop ] && mkdir "$FAKE_DATA/drop-failed-twice" 2>/dev/null; then exit 2; fi ;;
            esac ;;
        esac
        script="${script//\/backup/$FAKE_BACKUP}"
        script="${script//\/data/$FAKE_DATA}"
        case "$LOCK_FAULT:$script" in
          partial:*"mkdir $FAKE_DATA/.restore.lock"*)
            mkdir "$FAKE_DATA/.restore.lock"
            exit 130 ;;
          take:*"mkdir $FAKE_DATA/.restore.lock"*)
            sh -c "$script" || exit 1
            kill -INT "$PPID"
            exit 130 ;;
          halfdrop:*"rmdir $FAKE_DATA/.restore.lock"*)
            if mkdir "$FAKE_DATA/drop-failed" 2>/dev/null; then
              rmdir "$FAKE_DATA/.restore.lock/$LOCK_ID"
              exit 130
            fi ;;
          successor:*"rmdir $FAKE_DATA/.restore.lock"*)
            if mkdir "$FAKE_DATA/drop-succeeded" 2>/dev/null; then
              sh -c "$script" || exit 1
              mkdir -p "$FAKE_DATA/.restore.lock/other"
              exit 130
            fi ;;
        esac
        hook=
        if [ -n "$PAUSE_AFTER" ]; then
          hook='cp() { command cp "$@" || return; case "$1" in */"$PAUSE_AFTER")
            : > "$PAUSE_DIR/reached"; while [ ! -e "$PAUSE_DIR/go" ]; do sleep 0.05; done;; esac; }'
        fi;;
    esac
    case "$*" in *":/backup:ro"*|*":/saved:ro"*)
      if [ -n "$FAKE_STATE" ]; then
        echo "$$" > "$FAKE_STATE/client.pid"
        sh -c "stat() { echo 0:0; }; chown() { :; }; $hook
$script" &
        echo "$!" > "$FAKE_STATE/container-$name.pid"
        wait "$!"
        exit "$?"
      fi;;
    esac
    exec sh -c "stat() { echo 0:0; }; chown() { :; }; $hook
$script";;
  rm)
    name="${@: -1}"
    log "rm $name"
    f="$FAKE_STATE/container-$name.pid"
    if [ -n "$FAIL_RM" ]; then echo "Error response from daemon: cannot remove container $name" >&2; exit 1; fi
    if [ -n "$FAKE_STATE" ] && rm "$FAKE_STATE/leftover-$name" 2>/dev/null; then exit 0; fi
    if [ -n "$FAKE_STATE" ] && alive "$f"; then
      pid="$(cat "$f")"
      pkill -9 -P "$pid"
      kill -9 "$pid"
      while kill -0 "$pid" 2>/dev/null; do sleep 0.05; done
      exit 0
    fi
    echo "Error response from daemon: No such container: $name" >&2
    exit 1;;
  ps)
    log "ps $*"
    if [ "$LIVE_COPY" = yes ]; then echo id-cashpilot-restore-copy; exit 0; fi
    want=
    for arg in "$@"; do case "$arg" in "name=^"*"$") want="${arg#name=^}"; want="${want%\$}";; esac; done
    if [ -n "$FAKE_STATE" ] && [ -n "$want" ] && [ -e "$FAKE_STATE/leftover-$want" ]; then echo "id-$want"; fi
    for f in "$FAKE_STATE"/container-*.pid; do
      name="${f##*/container-}"; name="${name%.pid}"
      if [ -n "$FAKE_STATE" ] && alive "$f" && { [ -z "$want" ] || [ "$name" = "$want" ]; }; then echo "id-$name"; fi
    done
    exit 0;;
  compose)
    if [ -n "$CALLS" ]; then echo "$2" >> "$CALLS"; fi
    if [ "$2" = up ] && [ -n "$FAKE_WORKER_DATA" ]; then
      log "up-saw-worker-id $(cat "$FAKE_WORKER_DATA/${FAKE_WORKER_READS:-.}/.worker_id" 2>/dev/null || echo none)"
    fi
    if [ "$PAUSE_AT" = "before-$2" ]; then pause; fi
    if [ "$FAIL_AT" = "$2" ]; then echo "compose $2 failed" >&2; exit 1; fi
    if [ "$2" = up ]; then echo "compose up ran"; fi
    if [ "$PAUSE_AT" = "after-$2" ]; then pause; fi
    exit 0;;
  cp)
    case "$2" in cashpilot-ui:/data/*) cp "$FAKE_DATA/${2##*/}" "$3"; exit $? ;; esac
    dest="${3#cashpilot-worker:}"
    dest="$FAKE_WORKER_DATA${dest#/data}"
    log "cp-into-worker"
    mkdir -p "$dest" && command cp -R "$2" "$dest";;
  stop|start)
    log "docker $1 $2"
    if [ "$PAUSE_AT" = "before-$1" ]; then pause; fi
    if [ "$FAIL_AT" = "$1" ]; then echo "docker $1 failed" >&2; exit 1; fi
    if [ "$PAUSE_AT" = "after-$1" ]; then pause; fi
    exit 0;;
  *) exit 0;;
esac
