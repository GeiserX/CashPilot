//! The reading of the balances: what it is put together from, and its loops.

use crate::fleet::Fleet;
use cashpilot_catalog::Catalog;
use cashpilot_desktop_app::{BoxFuture, DesktopApp};
use cashpilot_desktop_earnings::noderead::{
    ExecRunner, LocalHttp, MYSTERIUM_TEQUILAPI, NodeReadDeps, Output,
};
use cashpilot_desktop_earnings::{
    DesktopPostCycle, EarningsApp, EarningsDeps, EarningsLink, Exchange, HttpRateSource,
    LiveCollectorRegistry, LiveEarningsCatalog, RateSource, RuntimeContainers, SystemClock,
};
use cashpilot_docker_engine::DockerEngine;
use std::sync::Arc;
use std::time::Duration;

/// Who is asked for balances and for exchange rates. A test names others.
pub struct Providers {
    pub balances: LiveCollectorRegistry,
    pub rates: Arc<dyn RateSource>,
    /// Where a Mysterium node that runs here without Docker answers.
    pub node: String,
}

impl Providers {
    pub fn product() -> Self {
        Self {
            balances: LiveCollectorRegistry::default(),
            rates: Arc::new(HttpRateSource::default()),
            node: MYSTERIUM_TEQUILAPI.to_owned(),
        }
    }
}

/// Asks a node in its container for its figures.
struct InContainers(DockerEngine);

impl ExecRunner for InContainers {
    fn exec_running<'a>(
        &'a self,
        slug: &'a str,
        cmd: &'a [String],
        timeout: Duration,
    ) -> BoxFuture<'a, Result<Vec<Output>, String>> {
        Box::pin(async move {
            let all = self.0.exec_running(slug, cmd, timeout).await;
            let all = all.map_err(|e| e.to_string())?.into_iter().map(|ran| {
                let instance = i64::from(ran.instance);
                match ran.ended {
                    Ok((text, code)) => Output {
                        instance,
                        text,
                        exit_code: i32::try_from(code).unwrap_or(-1),
                        err: None,
                    },
                    Err(e) => Output {
                        instance,
                        err: Some(e.to_string()),
                        ..Output::default()
                    },
                }
            });
            Ok(all.collect())
        })
    }
}

/// `link` is the one that the settings of `app` have.
pub fn put_together(
    app: &Arc<DesktopApp>,
    services: Arc<Catalog>,
    link: &EarningsLink,
    providers: Providers,
    fleet: &Arc<Fleet>,
    docker: &DockerEngine,
) -> (Arc<EarningsApp>, Arc<LiveEarningsCatalog>) {
    let catalog = Arc::new(LiveEarningsCatalog::new(services, None));
    let clock = Arc::new(SystemClock);
    // One registry: the collection and the check of a login share what it knows.
    let balances = providers.balances;
    let devices = Arc::clone(balances.devices());
    app.register_device_check(move |slug, id, login| devices.missing(slug, id, login));
    let nodes = link.node_reader(Arc::new(NodeReadDeps {
        runner: Arc::new(InContainers(docker.clone())),
        local_http: Arc::new(LocalHttp::default()),
        node_url: providers.node,
    }));
    let balances = balances.with_previous_balance(link.previous_balance());
    let balances = Arc::new(balances.with_node_reader(nodes));
    let deps = EarningsDeps {
        catalog: Arc::clone(&catalog) as _,
        exchange: Arc::new(Exchange::new(providers.rates, Arc::clone(&clock) as _)),
        collectors: Arc::clone(&balances) as _,
        checker: Some(balances),
        clock,
    };
    let earnings = EarningsApp::new(Arc::clone(app), deps);
    link.attach(&earnings);
    let beside = Arc::clone(fleet);
    let containers = RuntimeContainers {
        runtime: Arc::clone(&app.engines().runtime),
        and_programs: Box::new(move |cancel, docker| beside.with_programs(cancel, docker)),
    };
    let (sweeps, tell) = (Arc::clone(fleet), fleet.announcer());
    let sweep = Arc::new(move |offline, mobile, reap| sweeps.sweep(offline, mobile, reap));
    let containers = Some(Arc::new(containers) as _);
    let after = DesktopPostCycle::new(&earnings, containers, Some(sweep), Some(tell));
    earnings.set_post_cycle(Arc::new(after));
    (earnings, catalog)
}

/// Read the rates until the app closes.
pub async fn keep_the_rates(app: Arc<DesktopApp>, earnings: Arc<EarningsApp>) {
    let rates = earnings
        .exchange()
        .start_refresh_loop(app.cancellation_token());
    if let Err(fault) = rates.await
        && fault.is_panic()
    {
        std::panic::resume_unwind(fault.into_panic());
    }
}
