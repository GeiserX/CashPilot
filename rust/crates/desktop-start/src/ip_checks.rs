//! The IP checks: how good the address of this computer is for earning, from lists that it
//! downloads in bulk (Go `app_ipquality.go`). No address is ever sent anywhere, and while the
//! checks are off nothing is downloaded.

use crate::Desktop;
use cashpilot_desktop_activity::{IPGEO_URL, IpGeo};
use cashpilot_desktop_app::{BoxFuture, DesktopApp};
use cashpilot_desktop_fence::ipquality::{Asn, Engine, Score};
use cashpilot_desktop_fence::ipquality_job::{
    IPQ_CHECK_EVERY, IPQ_FIRST_CHECK, IpQuality, IpqEngine, MODE_OFF, NetworkTable,
};
use cashpilot_desktop_services::LineScore;
use cashpilot_desktop_services::image_updates::app_dir_of;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Where the lists and the network table come from.
#[derive(Clone)]
pub struct IpSources {
    pub lists: Arc<dyn IpqEngine>,
    pub networks: Arc<dyn NetworkTable>,
}

type OpenSources = dyn Fn(&Path) -> IpSources + Send + Sync;

/// What the job of the IP checks works with.
#[derive(Clone)]
pub struct IpChecks {
    /// The sources for a data folder. `None`: nothing is ever downloaded, which only a test wants.
    pub sources: Option<Arc<OpenSources>>,
    /// The first look comes this long after the start, so that no download slows the start down.
    pub first: Duration,
    pub every: Duration,
}

impl IpChecks {
    pub fn product() -> Self {
        Self {
            sources: Some(Arc::new(|data| IpSources {
                lists: Arc::new(engine(data)),
                networks: Arc::new(Networks(IpGeo::new(data, IPGEO_URL))),
            })),
            first: IPQ_FIRST_CHECK,
            every: IPQ_CHECK_EVERY,
        }
    }
}

/// The lists in `data`, with the network table beside them.
fn engine(data: &Path) -> Engine {
    let networks = IpGeo::new(data, IPGEO_URL);
    Engine::new(data.to_owned(), move |ips| {
        let rows = networks.as_rows(ips).into_iter();
        rows.map(|(ip, row)| {
            let asn = Asn {
                number: row.asn,
                name: row.name,
                country: row.cc,
            };
            (ip, asn)
        })
        .collect()
    })
}

struct Networks(IpGeo);

impl NetworkTable for Networks {
    fn needs_refresh(&self) -> bool {
        self.0.needs_refresh()
    }

    /// The end of the download is not waited for. When the table is being built already, that goes
    /// on under its own lock file, and replaces the old table only when it is complete.
    fn refresh<'a>(&'a self, cancel: &'a CancellationToken) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let done = cancel.run_until_cancelled(self.0.download()).await;
            done.unwrap_or(Ok(0)).map(drop)
        })
    }
}

/// The setting as it is now. One that cannot be read allows no download.
fn setting(app: &DesktopApp) -> String {
    app.live_config()
        .map_or_else(|_| MODE_OFF.to_owned(), |c| c.ip_checks)
}

fn is_off(app: &DesktopApp) -> bool {
    cashpilot_desktop_fence::ipquality::mode(&setting(app)) == MODE_OFF
}

/// This computer's public address with its score. `None` until the LAN fence has found the
/// address: nobody is asked for it here.
fn line_now(app: &DesktopApp, app_dir: &Path) -> Option<Score> {
    let ip = app.engines().lan_fence.known_egress_ip()?;
    engine(&app_dir.join("data")).this_line(&ip, &setting(app))
}

pub(crate) fn this_line(app: &DesktopApp, app_dir: &Path) -> Option<Value> {
    serde_json::to_value(line_now(app, app_dir)?).ok()
}

/// The same line for the check before a deploy.
pub(crate) fn line_to_judge(app: &DesktopApp) -> Option<LineScore> {
    let line = line_now(app, &app_dir_of(app).ok()?)?;
    Some(LineScore {
        ip: line.ip,
        verdict: line.verdict.to_owned(),
        ip_type: line.ip_type.to_owned(),
        reasons: line.reasons.into_iter().map(str::to_owned).collect(),
    })
}

impl Desktop {
    /// Look a moment after the start, then once an hour, and at once when the checks are turned
    /// on. Turning them off ends the download that runs.
    pub(crate) async fn keep_the_ip_checks(self) {
        let parts = &self.parts.ip_checks;
        let (Some(sources), Ok(app_dir)) = (&parts.sources, app_dir_of(&self.app)) else {
            return;
        };
        let data = app_dir.join("data");
        let sources = sources(&data);
        let app = Arc::clone(&self.app);
        let mut job = IpQuality::new(data, move || setting(&app));
        job.engine = Some(sources.lists);
        job.geo = Some(sources.networks);

        let cancel = self.app.cancellation_token();
        let changed = &self.app.due().ip_checks;
        let mut wait = parts.first;
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                () = changed.notified() => {}
                () = tokio::time::sleep(wait) => {}
            }
            let Ok(_work) = self.app.running().begin() else {
                return;
            };
            wait = parts.every;
            let look = job.check(&cancel);
            tokio::pin!(look);
            loop {
                tokio::select! {
                    () = &mut look => break,
                    () = changed.notified() => {
                        if is_off(&self.app) {
                            job.cancel_run();
                        } else {
                            // Turned on again while the run that "off" ended still stops.
                            wait = Duration::ZERO;
                        }
                    }
                }
            }
            let said = std::mem::take(&mut *job.log.lock().unwrap_or_else(|e| e.into_inner()));
            for line in said {
                eprintln!("{line}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server that takes the request and never answers. The end does not wait for it.
    #[tokio::test]
    async fn a_download_of_the_network_table_ends_at_once() {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/table", server.local_addr().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let table = Networks(IpGeo::new(dir.path(), url));
        assert!(table.needs_refresh());
        let cancel = CancellationToken::new();
        let asked = async {
            let open = server.accept().await.unwrap();
            cancel.cancel();
            open
        };
        let both = async { tokio::join!(table.refresh(&cancel), asked) };
        let ended = tokio::time::timeout(Duration::from_secs(20), both).await;
        assert_eq!(ended.expect("it goes on").0, Ok(()));
        assert!(table.needs_refresh());
    }

    /// The times of Go: nothing in the first half minute, then once an hour.
    #[test]
    fn the_product_looks_when_go_does() {
        let product = IpChecks::product();
        assert_eq!(product.first, Duration::from_secs(30));
        assert_eq!(product.every, Duration::from_secs(3600));
        assert!(product.sources.is_some());
    }
}
