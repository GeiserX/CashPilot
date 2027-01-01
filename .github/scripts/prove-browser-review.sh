#!/usr/bin/env bash
# Never merge. Runs each new test on the fixed code, where it must pass, and on the code without
# its fix, where exactly this test must fail. A build that fails proves nothing and is an error.
set -uo pipefail
cd "$(git rev-parse --show-toplevel)/rust" || exit 1
bad=0
run() { # <log> <package> <target...> -- <test>
    local log=$1 package=$2 test=${!#}; shift 2; set -- "${@:1:$#-2}"
    timeout 1500 cargo test --locked --no-fail-fast -p "$package" "$@" -- "$test" >"$log" 2>&1
}
prove() { # <how> <package> <target...> -- <test>, with the breaking command in $BREAK
    local how=$1 test=${!#} log; shift; log=$(mktemp)
    if run "$log" "$@" && grep -qE "^test (.*::)?$test \.\.\. ok$" "$log"; then
        echo "green    $test"
    else
        echo "::error::$test does not pass with its fix"; tail -60 "$log"; bad=1; return
    fi
    eval "$BREAK" || { echo "::error::could not break the code for $test"; bad=1; git checkout -q HEAD -- "$(git rev-parse --show-toplevel)"; return; }
    [ -n "$(git status --porcelain --untracked-files=no)" ] || { echo "::error::nothing was broken for $test"; bad=1; return; }
    if run "$log" "$@"; then
        echo "::error::$test passes without its fix ($how)"; bad=1
    elif grep -qE "^test (.*::)?$test \.\.\. FAILED$" "$log"; then
        echo "red      $test ($how)"; grep -A6 "panicked at" "$log" | head -8 | sed 's/^/         /'
    else
        echo "::error::$test did not run without its fix ($how)"; tail -60 "$log"; bad=1
    fi
    git checkout -q HEAD -- "$(git rev-parse --show-toplevel)"
}
old() { local from=$1; shift; (cd "$(git rev-parse --show-toplevel)" && git checkout -q "$from" -- "$@"); }

# Finding 1: no browser behind a proxy.
BREAK="old f9264df90 app/i18n rust/apps/worker/src/desktops/mod.rs"
prove "the code before the fix" cashpilot-worker --test worker_browsers -- no_browser_runs_behind_a_proxy
BREAK="old 0c6123eb8 rust/apps/worker/src/desktops/saved.rs"
prove "the code before the fix" cashpilot-worker --test worker_browsers -- a_saved_browser_without_a_way_out_stays_stopped
# The worker refused this before. So the check itself is taken out.
BREAK="sed -i 's/^    if state.proxied_only {\$/    if false {/' apps/worker/src/desktops/mod.rs"
prove "without the check" cashpilot-worker --test worker_browsers -- no_browser_runs_on_a_worker_for_proxies_only
BREAK="old 201c71e69 app/templates"
prove "the pages before the fix" cashpilot-pages-api --test browsers -- whoever_makes_a_browser_reads_which_connection_it_uses

# Finding 2: the rights of a browser.
BREAK="old 12d8367c5 rust/crates/browser-runtime/src/lib.rs rust/crates/worker-runtime/src/docker.rs"
prove "the code before the fix" cashpilot-worker-runtime --test browser_rights -- no_create_carries_what_is_a_browser_s
prove "the code before the fix" cashpilot-worker-runtime --test browser_rights -- no_other_exec_runs_the_viewer
# Finding 3: the read-only root and the folders in memory.
BREAK="old 55cf0bafb rust/crates/browser-runtime/src/lib.rs rust/crates/browser-runtime/src/drift.rs"
prove "the code before the fix" cashpilot-browser-runtime --lib -- drift_finds_every_changed_or_missing_setting
prove "the code before the fix" cashpilot-browser-runtime --lib -- nothing_runs_from_a_folder_in_memory
prove "the code before the fix" cashpilot-worker --test worker_browsers -- a_root_it_can_write_to_stops_the_browser_and_a_new_container_replaces_it

# The older copy of the worker's files.
BREAK="old ab2a4af74 rust/crates/store-worker/src/lib.rs"
prove "the code before the fix" cashpilot-store-worker --test rollback_4_1 -- a_key_that_4_0_saved_without_its_seal_does_not_replace_the_3x_snapshot

# A start has one wait for both of its locks.
BREAK="sed -i 's/timeout_at(dl, state.gated_lock.lock())/timeout(state.start_wait, state.gated_lock.lock())/' apps/worker/src/lifecycle.rs"
prove "with a wait of its own for the second lock" cashpilot-worker --test worker_lan_fence_regressions -- gated_start_shares_one_wait_budget_across_service_and_gated_locks
exit $bad
