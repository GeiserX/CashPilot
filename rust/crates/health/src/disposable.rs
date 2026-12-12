use std::{
    env,
    future::ready,
    io,
    net::{Ipv4Addr, SocketAddr},
    time::Instant,
};

use axum::Router;
use serde::de::DeserializeOwned;
use tokio::{net::TcpListener, signal};

use crate::{Health, routes};

const USAGE: &str = "usage: --disposable [--port PORT] [--state-json JSON]";

struct Options<T> {
    port: u16,
    snapshot: Option<T>,
}

fn parse<T: DeserializeOwned>(
    mut args: impl Iterator<Item = String>,
) -> Result<Options<T>, &'static str> {
    if args.next().as_deref() != Some("--disposable") {
        return Err(USAGE);
    }
    let mut port = None;
    let mut snapshot = None;
    while let Some(flag) = args.next() {
        let value = args.next().ok_or(USAGE)?;
        match flag.as_str() {
            "--port" if port.is_none() => port = Some(value.parse().map_err(|_| USAGE)?),
            "--state-json" if snapshot.is_none() => {
                snapshot =
                    Some(serde_json::from_str(&value).map_err(|_| "invalid health snapshot")?);
            }
            _ => return Err(USAGE),
        }
    }
    Ok(Options {
        port: port.unwrap_or(0),
        snapshot,
    })
}

pub async fn run_disposable<T>(wrap: impl FnOnce(Router) -> Router) -> io::Result<()>
where
    T: Health + DeserializeOwned + Clone + Send + Sync + 'static,
{
    let Options { port, snapshot } = parse::<T>(env::args().skip(1))
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
    let start = Instant::now();
    let app = wrap(routes(move || {
        ready(snapshot.clone().map(|s| (s, start.elapsed())))
    }));
    #[cfg(unix)]
    let mut terminate = signal::unix::signal(signal::unix::SignalKind::terminate())?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    println!("http://{}/api/health", listener.local_addr()?);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        #[cfg(unix)]
        tokio::select! {
            _ = signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
        #[cfg(not(unix))]
        let _ = signal::ctrl_c().await;
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Server, Worker};

    #[test]
    fn parses_complete_snapshots_and_rejects_raw_error_or_timestamp_text() {
        let args = |json: &str| {
            ["--disposable", "--state-json", json]
                .map(String::from)
                .into_iter()
        };
        let server = r#"{"scheduler_running":true,"collection_interval_minutes":60,"collection_age_ms":0,"database_readable":true}"#;
        assert!(parse::<Server>(args(server)).unwrap().snapshot.is_some());
        let worker = r#"{"worker":"box","heartbeat":{"state":"configured","consecutive_failures":12,"last_success_age_ms":660000,"last_heartbeat":"23:59:59 UTC","error":"connection"},"docker":{"state":"reachable"}}"#;
        assert!(parse::<Worker>(args(worker)).unwrap().snapshot.is_some());
        for bad in [
            worker.replace("23:59:59 UTC", "raw error"),
            worker.replace("23:59:59 UTC", "24:00:00 UTC"),
            worker.replace("connection", "raw error"),
            worker.replace("reachable", "unknown"),
        ] {
            assert!(parse::<Worker>(args(&bad)).is_err());
        }
    }

    #[test]
    fn requires_explicit_disposable_mode_and_complete_input() {
        let args = |s: &str| parse::<Server>(s.split_whitespace().map(String::from));
        let options = args("--disposable").unwrap();
        assert_eq!(options.port, 0);
        assert!(options.snapshot.is_none());
        assert_eq!(args("--disposable --port 8123").unwrap().port, 8123);
        for bad in [
            "",
            "--port 9000",
            "--disposable --bind 0.0.0.0",
            "--disposable --port 65536",
            "--disposable --port 1 --port 2",
            "--disposable --state-json {}",
            "--disposable --state-json null",
        ] {
            assert!(args(bad).is_err(), "{bad}");
        }
    }
}
