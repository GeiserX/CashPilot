"""Instrument just the window test. Keep its original source line numbers."""
from pathlib import Path
import shutil
import sys

source = Path(sys.argv[1])
text = source.read_text()
lines = text.splitlines()
script = Path(__file__).resolve().parent


def replace(old, new):
    global text
    if text.count(old) != 1:
        raise ValueError(f"anchor count {text.count(old)}, expected one for {old}")
    text = text.replace(old, new)


replace('use tauri::async_runtime::block_on;', 'include!("trace.rs");')
replace("fn call(command:", "fn window_call(command:")
for name, statement in [
    ("commands", "every_command_without_a_secret(&master);"),
    ("broken-files", "a_broken_or_old_file(&master);"),
    ("worker", "a_worker_that_repeats();"),
    ("desktop-new", "let desktop = Desktop::new(parts, events);"),
    ("commands-shutdown", "let _ = desk.app.shutdown();"),
    ("broken-shutdown", "let _ = app.shutdown();"),
    ("worker-shutdown", "app.shutdown().unwrap();"),
    ("lan-address", "let lan = cashpilot_desktop_app::first_lan_address();"),
    ("heartbeat-connect", "let mut stream = std::net::TcpStream::connect(hub).unwrap();"),
    ("heartbeat-eof", "stream.read_to_string(&mut answer).unwrap();"),
]:
    replace(statement, f'trace_window("enter", "{name}", line!()); {statement} trace_window("leave", "{name}", line!());')
for name, anchor in [
    ("child-output", "let output = std::process::Command::new("),
    ("child-returned", "let printed = [output.stdout, output.stderr]"),
    ("provider-wait", "while !asked.lock().unwrap()"),
    ("heartbeat-wait", "while asked.lock().unwrap().len()"),
    ("desktop-start", "desktop\n        .start(opts,"),
    ("child-finished", 'eprintln!("all parts ran");'),
]:
    replace(anchor, f'trace_window("stage", "{name}", line!()); {anchor}')
replace("    desktop\n}", '    trace_window("stage", "desktop-started", line!()); desktop\n}')
if "let turn = WorkTurn::for_window(" in text:
    replace("let turn = WorkTurn::for_window(", 'trace_window("stage", "work-turn", line!()); let turn = WorkTurn::for_window(')
if len(text.splitlines()) != len(lines):
    raise ValueError("line numbers changed")
source.write_text(text)
shutil.copyfile(script / "trace.rs", source.with_name("trace.rs"))
print(f"Instrumented {len(lines)} lines. Original line numbers retained.")
