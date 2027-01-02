rc=0
red() { # test names wanted, log
  f=$(sort -u /tmp/f | tr '\n' ' '); if [ "$f" = "$1 " ]; then echo "##### OK red: $1"; else echo "##### RED wanted '$1', got '$f'"; tail -40 /tmp/red.log; rc=1; fi; git checkout -q ..; }
sub() { python3 -I - "$1" "$2" "$3" <<'P'
import sys
p,a,b=sys.argv[1:]; s=open(p).read(); assert s.count(a)==1,(p,s.count(a),a); open(p,'w').write(s.replace(a,b))
P
}
rs() { cargo test --locked -q -p cashpilot-server $1 > /tmp/red.log 2>&1; grep -E '^    [a-z_:0-9]+$' /tmp/red.log | sed 's/.*:://;s/ //g' > /tmp/f; }
py() { (cd ..; uv run --frozen --extra dev pytest -q "$1" > /tmp/red.log 2>&1); grep -E '^(FAILED|ERROR)' /tmp/red.log | sed 's/.*:://;s/ .*//;s/^test_//' > /tmp/f; }
D=apps/server/src/desktops.rs
case $1 in
rust)
sub apps/server/src/router.rs 'browser_writes.clone()' 'Arc::default()'; rs "--test browser_desktops"; red an_old_list_of_the_page_does_not_undo_a_change
sub $D 'LOOKS: u32 = 3' 'LOOKS: u32 = 1'; sub $D 'is_ok_and(|(_, kept)| kept)' 'is_ok()'; rs "--test browser_desktops"; red an_answer_that_could_not_be_kept_is_asked_for_again
sub apps/server/src/desktops/limits.rs '        both.extend(old.into_iter().filter(|slug| !extensions.contains(slug)));
' ''; rs "--lib desktops::limits"; red while_a_change_is_under_way_the_old_and_the_new_state_count;;
py)
T=tests/test_browsers_page_browser.py
(cd .. && uv run --frozen --extra dev pytest -q $T tests/test_fleet_pairing_job.py) || rc=1
J=../app/static/js/browsers.js
sub $J "        putDialog(page.getElementById('browser-add')?.innerHTML);
" ''; py $T; red a_worker_that_comes_later_can_get_a_browser_without_a_reload
sub $J 'dialog.open || ' ''; py $T; red an_open_dialog_keeps_what_was_typed
sub $J '    if (!card) { await refresh(); return; }
' ''; py $T; red a_browser_that_went_away_during_the_question_stops_nothing
sub ../.github/workflows/rust.yml '      - "UPGRADING.md"
' ''; py tests/test_fleet_pairing_job.py; red a_change_of_the_guide_alone_starts_the_workflow;;
esac
echo "##### END rc=$rc"; exit $rc
