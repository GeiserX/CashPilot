#!/usr/bin/env bash
# Never merge. Runs each new test on the fixed code, where it must pass, and on the code without
# its fix, where exactly this test must fail. A build that fails proves nothing and is an error.
# Usage: prove-browser-review.sh <b|c|d> [breaks]. With "breaks" it builds nothing and only shows
# what each break changes. Commit first: the clean-up after a break takes every change back.
set -uo pipefail
block=${1:?b, c or d} only=${2:-}
[ -z "$(git status --porcelain --untracked-files=no)" ] || { echo "commit your changes first"; exit 1; }
cd "$(git rev-parse --show-toplevel)/rust" || exit 1
bad=0
run() { # <log> <package> <target...> -- <test>
    local log=$1 package=$2 test=${!#}; shift 2; set -- "${@:1:$#-2}"
    timeout 1500 cargo test --locked --no-fail-fast -p "$package" "$@" -- "$test" >"$log" 2>&1
}
prove() { # <how> <package> <target...> -- <test>, with the breaking command in $BREAK
    local how=$1 test=${!#} log; shift; log=$(mktemp)
    if [ "$only" = breaks ]; then
        printf '\n=== %s (%s)\n' "$test" "$how"
        eval "$BREAK" && git diff HEAD --stat | sed '$d'
        [ -n "$(git status --porcelain --untracked-files=no)" ] || { echo "nothing was broken"; bad=1; }
        git grep -qE "fn $test\(" HEAD || { echo "no such test"; bad=1; }
        git checkout -q HEAD -- "$(git rev-parse --show-toplevel)"; return
    fi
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

edit() { perl -0pi -e "$2" "$1"; } # <file> <perl>

if [ "$block" = b ]; then
# Finding 1: no browser behind a proxy.
BREAK="old f9264df90 app/i18n rust/apps/worker/src/desktops/mod.rs"
prove "the code before the fix" cashpilot-worker --test worker_browsers -- no_browser_runs_behind_a_proxy
BREAK="old 0c6123eb8 rust/apps/worker/src/desktops/saved.rs"
prove "the code before the fix" cashpilot-worker --test worker_browsers -- a_saved_browser_without_a_way_out_stays_stopped
# The worker refused this before. So the check itself is taken out.
BREAK="edit apps/worker/src/desktops/mod.rs 's/\n    if state.proxied_only \{\n/\n    if false {\n/'"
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
BREAK="edit apps/worker/src/lifecycle.rs 's/timeout_at\(dl, state.gated_lock.lock\(\)\)/timeout(state.start_wait, state.gated_lock.lock())/'"
prove "with a wait of its own for the second lock" cashpilot-worker --test worker_lan_fence_regressions -- gated_start_shares_one_wait_budget_across_service_and_gated_locks
fi

if [ "$block" = c ]; then
STREAM=crates/desktop-stream-api/src DESKTOPS=apps/server/src/desktops
# Finding 1: the pages are for people who signed in.
BREAK="old 7bc42f64b^ rust/crates/pages-api/src/browsers.rs"
prove "the code before the fix" cashpilot-pages-api --test browsers -- an_api_key_and_an_unknown_role_get_nothing_and_no_worker_is_asked
prove "the code before the fix" cashpilot-server --test browser_desktops -- no_api_key_gets_a_page_with_browsers
# This one was right before. So the template is broken.
BREAK="edit ../app/templates/base.html \"s/active_page == 'browsers'/active_page == 'browser'/\""
prove "without the mark of the active tab" cashpilot-pages-api --test browsers -- the_browsers_tab_is_the_active_one_on_both_pages

# Finding 2: three screens of a browser, eight of a person.
BREAK="edit $STREAM/viewers.rs 's/>= MAX_OPEN_PER_BROWSER \\{/>= usize::MAX {/'"
prove "without the limit of a browser" cashpilot-desktop-stream-api --lib -- a_browser_has_three_viewers_and_a_person_eight
BREAK="edit $STREAM/viewers.rs 's/>= MAX_OPEN_PER_USER \\{/>= usize::MAX {/'"
prove "without the limit of a person" cashpilot-desktop-stream-api --lib -- a_browser_has_three_viewers_and_a_person_eight
BREAK="edit $STREAM/server.rs 's/= server.viewers.full\\(&grant\\)/= None::<Full>/'"
prove "without the look when a ticket is asked for" cashpilot-desktop-stream-api --test stream -- the_fourth_viewer_is_told_why_and_a_closed_tab_makes_room
BREAK="edit $STREAM/worker.rs 's/\\*count >= MAX_OPEN_PER_BROWSER/*count == usize::MAX/'"
prove "without the count of the worker" cashpilot-desktop-stream-api --test stream -- the_worker_counts_its_relays_itself
BREAK="edit $STREAM/server.rs 's/ *\\(\\) = sleep_until\\(silent_at\\) => break,\\n//'"
prove "without the limit for a silent page" cashpilot-desktop-stream-api --test stream -- a_page_that_answers_no_ping_is_closed
BREAK="edit $DESKTOPS/ways.rs 's/\"api.browser_viewers_user\", MAX_OPEN_PER_USER/\"api.browser_viewers_browser\", MAX_OPEN_PER_USER/'"
prove "with the text of a full browser for a full person" cashpilot-server --lib -- a_full_browser_and_a_full_person_have_a_text_with_the_limit

# Finding 3: a worker's own words, and how much of them is read.
BREAK="old 9eb5c49bb^ rust/apps/server/src/desktops.rs"
prove "the code before the fix" cashpilot-server --test browser_desktops -- a_bad_worker_puts_no_link_no_text_and_no_warning_on_the_page
BREAK="edit apps/server/src/worker_proxy.rs 's/(MAX_BROWSER_ANSWER: usize = )1024 \\* 1024/\${1}MAX_WORKER_ANSWER/'"
prove "with the limit of the other answers" cashpilot-server --test browser_desktops -- an_answer_that_is_too_large_or_too_long_is_not_shown_and_hides_nobody
BREAK="edit $DESKTOPS/answers.rs 's/self.warnings.clear\\(\\);//'"
prove "with the worker's warnings" cashpilot-server --lib -- a_workers_own_words_are_not_passed_on
BREAK="edit $DESKTOPS.rs 's/let reason = reason.as_object\\(\\).and_then\\(safe_refusal\\);/let reason = Some(reason.clone());/'"
prove "without the check of a reason" cashpilot-server --lib -- a_reason_with_endless_parameters_is_not_known
BREAK="edit $DESKTOPS/answers.rs 's/text.truncate\\(end\\);/let _ = end;/'"
prove "without the cut" cashpilot-server --lib -- long_texts_are_cut
BREAK="edit $DESKTOPS/answers.rs 's/self.extensions.len\\(\\) > MAX_PARTS/self.extensions.len() == usize::MAX/'"
prove "without the limit of the parts" cashpilot-server --lib -- an_answer_with_too_many_parts_is_not_used

# Finding 4: the unused tickets of an unpaired worker.
BREAK="edit $DESKTOPS/viewers.rs 's/\\n *\\| \\(&Method::POST, \\[\"api\", \"workers\", id, \"unpair\"\\]\\)//'"
prove "the code before the fix" cashpilot-server --lib -- a_ticket_ends_with_the_worker_or_its_pairing_and_not_with_a_refusal

# Finding 5: the name and the count before the row is written. The tests use names that the older
# file does not have, so each check is taken out instead.
BREAK="edit $DESKTOPS/limits.rs 's/if browser_name\\(name\\).is_none\\(\\)/if false/'"
prove "without the check of the name" cashpilot-server --lib -- a_name_the_worker_would_refuse_writes_no_row
BREAK="edit $DESKTOPS/limits.rs 's/>= MAX_BROWSERS as i64/== i64::MAX/'"
prove "without the count" cashpilot-server --lib -- a_worker_gets_twenty_browsers_and_the_unconfirmed_ones_count
BREAK="edit $DESKTOPS/limits.rs 's/if wanted.contains\\(slug\\)/if false/'"
prove "without the look for a second one" cashpilot-server --lib -- an_extension_that_is_named_many_times_is_kept_once
fi

if [ "$block" = d ]; then
# A worker on a full disk.
STORE=crates/store-worker/src/lib.rs
BREAK="edit $STORE 's/is_ok_and\\(\\|recorded\\| recorded.trim\\(\\) == now\\)/is_ok_and(|_| false)/'"
prove "with a write at each start" cashpilot-store-worker --test full_disk -- a_restart_on_a_full_disk_starts_the_worker
BREAK="edit $STORE 's/(        )(create_pre_upgrade_backup\\(&BackupSpec::worker\\(data_dir, PRE_4_0_BACKUP_NAME\\), lock\\))\\?;/\$1let _ = \$2;/; s/(PRE_4_1_BACKUP_NAME\\), lock\\))\\?;/\$1.unwrap_or(BackupOutcome::AlreadyExists);/; s/atomic_write_synced\\(&path, now.as_bytes\\(\\), 0o600\\)\\?;/let _ = atomic_write_synced(&path, now.as_bytes(), 0o600);/'"
prove "without the stop when the snapshot fails" cashpilot-store-worker --test full_disk -- a_first_start_on_a_full_disk_is_refused
BREAK="edit $STORE 's/Ok\\(recorded.trim\\(\\) == live_seal\\(data_dir\\)\\?\\)/Ok(!recorded.is_empty())/'"
prove "without the comparison of the seal" cashpilot-store-worker --test full_disk -- a_key_from_an_older_worker_still_makes_the_snapshot_stale
BREAK="edit $STORE 's/\"\\{path\\} cannot be read/\"A file cannot be read/'"
prove "without the name of the file" cashpilot-store-worker --test full_disk -- a_file_that_cannot_be_read_is_named_with_the_repair
# A snapshot that is renewed once, not at each restart.
BREAK="edit $STORE 's/\\(restored && path_exists\\(&backups.join\\(PRE_4_0_BACKUP_NAME\\)\\)\\?\\)/false/'"
prove "without the second try of a renewal" cashpilot-store-worker --test rollback_4_1 -- a_renewal_of_pre_4_0_that_was_cut_off_is_made_again_once
BREAK="edit $STORE 's/if restored && !owed_4_0 \\{/if false {/'"
prove "with the stamp left behind" cashpilot-store-worker --test rollback_4_1 -- a_restore_after_a_deleted_pre_4_0_snapshot_costs_one_new_snapshot
fi
exit $bad
