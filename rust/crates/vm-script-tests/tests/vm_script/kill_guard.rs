//! The guard that keeps a test from signalling a process it did not start.

use super::lab::*;
use super::stubs::*;
use std::path::Path;

/// Runs `body` with the guard, its real `kill` or `pkill` replaced by a recorder. The
/// first line of the output is the shell's PID; `$$` in `refused` and `passed` is it.
fn recorded(tool: &str, body: &str, dir: &Path, refused: &[&str], passed: &[&str]) {
    let (log, ran, fake) = (dir.join("refused"), dir.join("ran"), dir.join(tool));
    let quoted = path_str(&ran).replace('\'', "'\\''");
    executable(&fake, &format!("#!/bin/sh\necho \"$*\" >>'{quoted}'\n"));
    let out = Bash::new(&["-c", body])
        .env("CPVM_KILL_LOG", &path_str(&log))
        .env(
            &format!("CPVM_REAL_{}", tool.to_uppercase()),
            &path_str(&fake),
        )
        .done();
    let (shell, lines) = head(out.stdout.split_lines());
    let named = |calls: &[&str]| {
        calls
            .iter()
            .map(|c| c.replace("$$", &shell))
            .collect::<Vec<_>>()
    };
    let (refused, passed) = (named(refused), named(passed));
    let mut want: Vec<_> = refused.iter().map(|c| format!("{c}=1")).collect();
    want.extend(passed.iter().map(|c| format!("{tool} {c}=0")));
    assert_eq!(lines, want, "{}{}", out.stdout, out.stderr);
    assert_eq!(read(&log).split_lines(), refused);
    assert_eq!(read(&ran).split_lines(), passed);
}

#[test]
fn the_kill_guard_signals_only_the_tests_own_processes() {
    // The guard's own red. PID 1 is never the test's. A made-up PID that is
    // not there was never the test's either, in a fresh container too. A
    // process group (a negative target) after any form of signal is refused,
    // and so is a kill with no target. pkill is refused unless it names one
    // numeric parent of the test, and when it is inverted. The test's own
    // children get their signals, also once they are gone: a child the guard
    // saw, or the shell's last background job even unseen. An unseen gone
    // child that is no longer the last job gets none.
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("refused");
    let body = r#"
r() { "$@" 2>/dev/null; echo "$*=$?"; }
echo "$$"
r kill 1
r kill -9 4242
r kill -9 -4242
r kill -TERM -1
r kill -s KILL -1
r kill -n 9 -1
r kill -- -1
r kill -9
r pkill -P 1 -x init
r pkill -v -P "$$" -x nothing
r pkill --inverse -P "$$" -x nothing
r pkill -fv -P "$$" nothing
r pkill -P "$$" -P "$$" -x nothing
r pkill -P "$$,1" -x nothing
kill -0 1 2>/dev/null || true # sends nothing: never refused, whatever the kernel answers
sleep 30 & c=$!
r kill "$c"
wait "$c" 2>/dev/null; echo "child=$?"
sleep 30 & d=$!
r kill "$c"
r pkill -P "$$" -x sleep
wait "$d" 2>/dev/null; echo "pchild=$?"
( exit 0 ) & e=$!; wait "$e"
r kill -9 "$e"
( exit 0 ) & f=$!; wait "$f"
echo "$e"
r kill -9 "$e"
"#;
    let out = Bash::new(&["-c", body])
        .env("CPVM_KILL_LOG", &path_str(&log))
        .done();
    let refused = [
        "kill 1",
        "kill -9 4242",
        "kill -9 -4242",
        "kill -TERM -1",
        "kill -s KILL -1",
        "kill -n 9 -1",
        "kill -- -1",
        "kill -9",
        "pkill -P 1 -x init",
        "pkill -v -P $$ -x nothing",
        "pkill --inverse -P $$ -x nothing",
        "pkill -fv -P $$ nothing",
        "pkill -P $$ -P $$ -x nothing",
        "pkill -P $$,1 -x nothing",
    ];
    let (shell, lines) = head(out.stdout.split_lines());
    let refused: Vec<_> = refused.iter().map(|c| c.replace("$$", &shell)).collect();
    let (first, rest) = lines.split_at(refused.len());
    let want: Vec<_> = refused.iter().map(|c| format!("{c}=1")).collect();
    assert_eq!(first, want, "{}{}", out.stdout, out.stderr);
    let own: Vec<_> = rest
        .iter()
        .map(|ln| ln.split('=').next().unwrap())
        .collect();
    let gone = &lines[lines.len() - 2];
    let want = [
        format!("{}=0", own[0]),
        "child=143".to_string(),
        format!("{}=1", own[2]),
        format!("pkill -P {shell} -x sleep=0"),
        "pchild=143".to_string(),
        format!("kill -9 {gone}=1"),
        gone.clone(),
        format!("kill -9 {gone}=1"),
    ];
    assert_eq!(rest, want, "{}{}", out.stdout, out.stderr);
    let mut logged = refused;
    logged.push(format!("kill -9 {gone}"));
    assert_eq!(read(&log).split_lines(), logged);
}

#[test]
fn the_pkill_guard_passes_only_its_one_shape() {
    the_pkill_guard_passes_one_shape_in(tempfile::tempdir().unwrap().path());
}

fn the_pkill_guard_passes_one_shape_in(dir: &Path) {
    // Each refused call is one a list of refusals let through: an abbreviated
    // --inverse, a -- that makes -P$$ the pattern, a bundled -fP 1 that sets
    // the parent to init. The real pkill is a recorder here, so a guard that
    // lets one through signals nothing on the test box. The shapes the script
    // and the tests use still pass, and each reaches pkill unchanged.
    let body = r#"
r() { "$@" 2>/dev/null; echo "$*=$?"; }
echo "$$"
r pkill --inv -P "$$" -x nothing
r pkill -- -P"$$"
r pkill -P "$$" -fP 1 nothing
r pkill -P"$$" -x nothing
r pkill --parent "$$" -x nothing
r pkill -P "$$" -x -nothing
r pkill -x nothing -P "$$"
r pkill -P "$$" -x nothing extra
r pkill -9 -P "$$"
r pkill -P "$$"
r pkill -P "$$" -x ip
"#;
    let refused = [
        "pkill --inv -P $$ -x nothing",
        "pkill -- -P$$",
        "pkill -P $$ -fP 1 nothing",
        "pkill -P$$ -x nothing",
        "pkill --parent $$ -x nothing",
        "pkill -P $$ -x -nothing",
        "pkill -x nothing -P $$",
        "pkill -P $$ -x nothing extra",
        "pkill -9 -P $$",
    ];
    recorded("pkill", body, dir, &refused, &["-P $$", "-P $$ -x ip"]);
}

#[test]
fn the_kill_guard_passes_only_its_allowed_shapes() {
    the_kill_guard_passes_allowed_shapes_in(tempfile::tempdir().unwrap().path());
}

fn the_kill_guard_passes_allowed_shapes_in(dir: &Path) {
    // Bash's builtin kill keeps parsing -s SIG and -n NUM after -0, so a guard
    // that skips checks after -0 lets kill -0 -s 9 PID signal any process. The
    // stand-in recorder receives every call that passes the guard, so nothing
    // real gets signalled if a bypass slips through.
    let body = r#"
r() { "$@" 2>/dev/null; echo "$*=$?"; }
echo "$$"
r kill -0 -s 9 1
r kill -0 -n 9 1
r kill -s 0 -s 9 1
r kill -n 0 -s 9 1
r kill -0 -s TERM 1
r kill -0 -- 1
r kill -- 1
r kill -9 -s 15 "$$"
r kill -s -9 "$$"
r kill -n TERM "$$"
r kill -0 0
r kill -l -s 9 1
r kill -0 1
r kill -s 0 1
r kill -n 0 1
r kill "$$"
r kill -9 "$$"
r kill -TERM "$$"
r kill -s TERM "$$"
r kill -n 9 "$$"
r kill -l
r kill -l 9
"#;
    let refused = [
        "kill -0 -s 9 1",
        "kill -0 -n 9 1",
        "kill -s 0 -s 9 1",
        "kill -n 0 -s 9 1",
        "kill -0 -s TERM 1",
        "kill -0 -- 1",
        "kill -- 1",
        "kill -9 -s 15 $$",
        "kill -s -9 $$",
        "kill -n TERM $$",
        "kill -0 0",
        "kill -l -s 9 1",
    ];
    let passed = [
        "-0 1",
        "-s 0 1",
        "-n 0 1",
        "$$",
        "-9 $$",
        "-TERM $$",
        "-s TERM $$",
        "-n 9 $$",
        "-l",
        "-l 9",
    ];
    recorded("kill", body, dir, &refused, &passed);
}

#[test]
fn the_script_signals_only_through_kill_and_pkill_by_name() {
    // The guard above stands in for kill and pkill by name. A kill by path or
    // through command, builtin, env or xargs would go around it.
    let around = r"(/usr)?/s?bin/p?kill\b|\b(command|builtin|env|xargs|exec)\s+(-\S+\s+)*p?kill\b";
    let code = script_text().split_lines();
    let code = code.iter().filter(|ln| !ln.trim_start().starts_with('#'));
    let around: Vec<_> = code.filter(|ln| search(around, ln)).collect();
    assert!(around.is_empty(), "{around:?}");
}

#[test]
fn kill_and_pkill_guard_recorders_work_when_temp_path_contains_spaces() {
    // Finding 4915722691: --basetemp paths with spaces must not break either
    // fake executable recorder script.
    let tmp = tempfile::tempdir().unwrap();
    let pkill = tmp.path().join("dir with spaces pkill");
    let kill = tmp.path().join("dir with spaces kill");
    for dir in [&pkill, &kill] {
        std::fs::create_dir(dir).unwrap();
    }
    the_pkill_guard_passes_one_shape_in(&pkill);
    the_kill_guard_passes_allowed_shapes_in(&kill);
}

#[test]
fn stand_in_wait_confirms_exe_and_cmdline_before_publishing_pid() {
    // Finding 4915722713: wait_stand_in blocks until a delayed child actually
    // execs the target qemu-* binary with process=cashpilot-vm, so the very
    // first guest_pidfile_proc check immediately returns 0.
    let body = [r#"trap 'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"' EXIT
"#, STAND_IN_QEMU, r#"
sh -c 'sleep 0.25; exec "$1" -c "while :; do sleep 0.2; done" qemu-system-x86_64 -name cashpilot-vm,process=cashpilot-vm' sh "$T/qemu-system-x86_64" >/dev/null 2>&1 &
P=$!
echo "$P" >>"$T/stand-ins"
wait_stand_in "$P" 'qemu-*' 'process=cashpilot-vm'
e=$(command readlink "/proc/$P/exe")
echo "EXE=${e##*/}"
rc=0; guest_pidfile_proc "$P" || rc=$?
echo "PROC_RC=$rc"
"#].concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert_eq!(out, ["EXE=qemu-system-x86_64", "PROC_RC=0"], "{out:?}");
}

#[test]
fn stand_in_and_watcher_propagate_readiness_failure() {
    // Finding 4922452679 (Minor): stand_in and watcher must propagate a failed
    // wait_stand_in without publishing the PID, and kill the unready child.
    let body = [r#"trap 'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"' EXIT
"#, STAND_IN_QEMU, r#"
wait_stand_in() { return 1; }
rc1=0; out1=$(stand_in) || rc1=$?
rc2=0; out2=$(watcher) || rc2=$?
echo "stand_in rc=$rc1 out=$out1"
echo "watcher rc=$rc2 out=$out2"
pids=()
while IFS= read -r q; do
  [ -n "$q" ] && pids+=("$q")
done <"$T/stand-ins"
echo "recorded=${#pids[@]}"
alive=0
for q in "${pids[@]}"; do
  for ((i = 0; i < 50; i++)); do
    builtin kill -0 "$q" 2>/dev/null || break
    command sleep 0.02
  done
  if builtin kill -0 "$q" 2>/dev/null; then
    alive=$((alive + 1))
  fi
done
echo "alive_before_trap=$alive"
"#].concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert_eq!(
        out,
        [
            "stand_in rc=1 out=",
            "watcher rc=1 out=",
            "recorded=2",
            "alive_before_trap=0"
        ],
        "{out:?}"
    );
}
