// The test parent captures the child's stdout and stderr. Keep that check intact.
// Only static labels, allow-listed command names, elapsed time, PID and line numbers.
fn trace_window(edge: &str, name: &str, line: u32) {
    use std::io::Write;
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    let ms = START.get_or_init(Instant::now).elapsed().as_millis();
    let path = std::env::var_os("WINDOW_TEST_TRACE").unwrap();
    let mut out = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    let row = format!(
        "pid={} {ms}ms {edge} {name} line={line}\n",
        std::process::id()
    );
    out.write_all(row.as_bytes()).unwrap();
}

#[track_caller]
fn call(command: &str, desk: &Desk, seen: &mut Seen) {
    let line = std::panic::Location::caller().line();
    trace_window("before", command, line);
    window_call(command, desk, seen);
    trace_window("after", command, line);
}

#[track_caller]
fn block_on<F: std::future::Future>(task: F) -> F::Output {
    let line = std::panic::Location::caller().line();
    trace_window("enter", "block_on", line);
    let result = tauri::async_runtime::block_on(task);
    trace_window("leave", "block_on", line);
    result
}
