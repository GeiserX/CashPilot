use std::{
    future::Future,
    io::{self, Write},
    time::Duration,
};

use cashpilot_desktop_core::Core;
use tokio::{runtime::Builder, task::spawn_blocking, time};

const REFRESH_PERIOD: Duration = Duration::from_secs(60);
const SIGNAL_ERROR: &str = "could not receive shutdown signals";
const WORKER_ERROR: &str = "desktop worker failed";

pub fn run() -> Result<(), &'static str> {
    Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "could not start desktop runtime")?
        .block_on(async {
            // Register before opening the store, even if a signal arrives
            // during startup or the first blocking refresh.
            let stop = shutdown_signal().map_err(|_| SIGNAL_ERROR)?;
            serve(stop, &mut io::stdout()).await
        })
}

#[cfg(unix)]
fn shutdown_signal() -> io::Result<impl Future<Output = Option<()>>> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            received = interrupt.recv() => received,
            received = terminate.recv() => received,
        }
    })
}

#[cfg(windows)]
fn shutdown_signal() -> io::Result<impl Future<Output = Option<()>>> {
    let mut interrupt = tokio::signal::windows::ctrl_c()?;
    Ok(async move { interrupt.recv().await })
}

fn status(output: &mut impl Write, line: &[u8]) -> Result<(), &'static str> {
    output
        .write_all(line)
        .and_then(|()| output.flush())
        .map_err(|_| "could not write desktop status")
}

fn refresh_schedule() -> time::Interval {
    let mut ticks = time::interval_at(time::Instant::now() + REFRESH_PERIOD, REFRESH_PERIOD);
    ticks.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    ticks
}

async fn serve(
    stop: impl Future<Output = Option<()>>,
    output: &mut impl Write,
) -> Result<(), &'static str> {
    tokio::pin!(stop);
    let mut core = spawn_blocking(Core::start)
        .await
        .map_err(|_| WORKER_ERROR)?
        .map_err(|_| "could not start desktop core")?;
    let mut schedule = None;
    let result = loop {
        // Move the sole owner into each job. Never race a blocking call
        // against shutdown or detach it when a signal arrives.
        let (returned, refreshed) = spawn_blocking(move || {
            let refreshed = core.refresh().is_ok();
            (core, refreshed)
        })
        .await
        .map_err(|_| WORKER_ERROR)?;
        core = returned;
        if !refreshed {
            break Err("could not refresh desktop dashboard");
        }
        if schedule.is_none()
            && let Err(error) = status(output, b"desktop ready\n")
        {
            break Err(error);
        }
        let ticks = schedule.get_or_insert_with(refresh_schedule);
        tokio::select! {
            biased;
            received = &mut stop => break received.ok_or(SIGNAL_ERROR),
            _ = ticks.tick() => {}
        }
    };
    spawn_blocking(move || core.shutdown())
        .await
        .map_err(|_| WORKER_ERROR)?
        .map_err(|_| "could not shut down desktop core")?;
    result?;
    status(output, b"desktop stopped\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::ready;

    #[derive(Default)]
    struct Output {
        bytes: Vec<u8>,
        flushes: Vec<usize>,
    }

    impl Write for Output {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.bytes.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes.push(self.bytes.len());
            Ok(())
        }
    }

    #[tokio::test]
    async fn refresh_timer_skips_missed_ticks_and_has_no_immediate_replay() {
        let mut ticks = refresh_schedule();
        assert_eq!(ticks.period(), Duration::from_secs(60));
        assert_eq!(ticks.missed_tick_behavior(), time::MissedTickBehavior::Skip);
        assert!(time::timeout(Duration::ZERO, ticks.tick()).await.is_err());
    }

    #[tokio::test]
    async fn pending_shutdown_still_refreshes_once_and_flushes_both_lines() {
        let mut output = Output::default();
        serve(ready(Some(())), &mut output).await.unwrap();
        assert_eq!(output.bytes, b"desktop ready\ndesktop stopped\n");
        assert_eq!(
            output.flushes,
            [b"desktop ready\n".len(), output.bytes.len()]
        );
    }

    #[tokio::test]
    async fn closed_signal_stream_is_a_fixed_error() {
        let mut output = Vec::new();
        assert_eq!(serve(ready(None), &mut output).await, Err(SIGNAL_ERROR));
        assert_eq!(output, b"desktop ready\n");
    }

    #[tokio::test]
    async fn failed_ready_write_does_not_enter_the_timer_loop() {
        let mut output: &mut [u8] = &mut [];
        let stop = std::future::poll_fn(|_| panic!("unexpected wait after failed output"));
        assert_eq!(
            serve(stop, &mut output).await,
            Err("could not write desktop status")
        );
    }
}
