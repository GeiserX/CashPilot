//! Port of Go `internal/services/routes.go` (S06 DeployServiceRouted, R38
//! HoldDirect) and the route rows of `internal/store/routes.go`: a service can run
//! through one of the owner's proxies from its first start, so it never runs once
//! from this machine's own IP, and `CASHPILOT_PROXIED_ONLY` holds every direct one.

use cashpilot_desktop_native::i18n::{Arg, t, ts};
use cashpilot_store_desktop::Store;
use rusqlite::{OptionalExtension, params};
use std::collections::BTreeMap;
use std::fmt;

/// Go routes.go:24.
pub const PROXIED_ONLY_ENV: &str = "CASHPILOT_PROXIED_ONLY";

/// Go `ProxiedOnly` (routes.go:27-33) over the variable's value.
pub fn proxied_only_value(raw: &str) -> bool {
    matches!(
        raw.trim().to_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Go `ProxiedOnly`: only whoever starts the app can set it.
pub fn proxied_only() -> bool {
    proxied_only_value(&std::env::var(PROXIED_ONLY_ENV).unwrap_or_default())
}

/// Go `RouteError` (routes.go:37-42): code is route_locked, route_unknown or proxied_only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteError {
    pub code: &'static str,
    pub message: String,
}

impl fmt::Display for RouteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RouteError {}

/// The route rows of the store (Go store/routes.go), and the rows the route rules
/// read beside them.
pub trait RouteStore {
    fn get_route(&self, slug: &str) -> Result<Option<i64>, String>;
    /// Go `SetRoute`: the route before, if any.
    fn set_route(&mut self, slug: &str, proxy_id: i64) -> Result<Option<i64>, String>;
    fn delete_route(&mut self, slug: &str) -> Result<(), String>;
    fn list_routes(&self) -> Result<BTreeMap<String, i64>, String>;
    /// Go `GetDeployment(slug)`'s found flag.
    fn has_deployment(&self, slug: &str) -> Result<bool, String>;
    /// Go `ListProxiedCopies(proxyID)`'s slugs.
    fn proxied_copy_slugs(&self, proxy_id: i64) -> Result<Vec<String>, String>;
    /// Go `UpsertDeployment` of the status, when the deployment exists.
    fn set_deployment_status(&mut self, slug: &str, status: &str) -> Result<(), String>;
    fn record_event(&mut self, slug: &str, event: &str, detail: &str);
}

/// [`RouteStore`] over the Desktop database, with Go's SQL.
pub struct SqlRoutes<'a>(pub &'a mut Store);

fn e(err: impl fmt::Display) -> String {
    err.to_string()
}

impl RouteStore for SqlRoutes<'_> {
    fn get_route(&self, slug: &str) -> Result<Option<i64>, String> {
        self.0
            .connection()
            .query_row(
                "SELECT proxy_id FROM routes WHERE slug = ?",
                params![slug],
                |r| r.get(0),
            )
            .optional()
            .map_err(e)
    }
    fn set_route(&mut self, slug: &str, proxy_id: i64) -> Result<Option<i64>, String> {
        let before = self.get_route(slug)?;
        self.0
            .write(|tx| {
                tx.execute(
                    "INSERT INTO routes(slug, proxy_id, created_at) VALUES(?, ?, datetime('now')) \
                     ON CONFLICT(slug) DO UPDATE SET proxy_id = excluded.proxy_id",
                    params![slug, proxy_id],
                )
                .map_err(Into::into)
            })
            .map_err(e)?;
        Ok(before)
    }
    fn delete_route(&mut self, slug: &str) -> Result<(), String> {
        self.0
            .write(|tx| {
                tx.execute("DELETE FROM routes WHERE slug = ?", params![slug])
                    .map_err(Into::into)
            })
            .map(|_| ())
            .map_err(e)
    }
    fn list_routes(&self) -> Result<BTreeMap<String, i64>, String> {
        let conn = self.0.connection();
        let mut stmt = conn
            .prepare("SELECT slug, proxy_id FROM routes ORDER BY slug")
            .map_err(e)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(e)?;
        rows.collect::<Result<BTreeMap<_, _>, _>>().map_err(e)
    }
    fn has_deployment(&self, slug: &str) -> Result<bool, String> {
        self.0
            .connection()
            .query_row(
                "SELECT 1 FROM deployments WHERE slug = ?",
                params![slug],
                |_| Ok(()),
            )
            .optional()
            .map(|r| r.is_some())
            .map_err(e)
    }
    fn proxied_copy_slugs(&self, proxy_id: i64) -> Result<Vec<String>, String> {
        let conn = self.0.connection();
        let mut stmt = conn
            .prepare("SELECT slug FROM proxied_copies WHERE proxy_id = ? ORDER BY proxy_id, slug")
            .map_err(e)?;
        let rows = stmt
            .query_map(params![proxy_id], |r| r.get::<_, String>(0))
            .map_err(e)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(e)
    }
    fn set_deployment_status(&mut self, slug: &str, status: &str) -> Result<(), String> {
        self.0
            .write(|tx| {
                tx.execute("UPDATE deployments SET status = ?, updated_at = datetime('now') WHERE slug = ?", params![status, slug])
                    .map_err(Into::into)
            })
            .map(|_| ())
            .map_err(e)
    }
    fn record_event(&mut self, slug: &str, event: &str, detail: &str) {
        let _ = self.0.write(|tx| {
            tx.execute(
                "INSERT INTO runtime_events(slug, event, detail, created_at) VALUES(?, ?, ?, datetime('now'))",
                params![slug, event, detail],
            )
            .map_err(Into::into)
        });
    }
}

/// Go `orText`.
pub fn or_text(s: &str, fallback: &str) -> String {
    if s.trim().is_empty() {
        fallback.to_owned()
    } else {
        s.to_owned()
    }
}

/// Go `directAllowed` (routes.go:52-71): the proxy the service leaves, when
/// `leave_route` lets it.
pub fn direct_allowed(
    store: &dyn RouteStore,
    svc_name: &str,
    slug: &str,
    leave_route: bool,
    proxied_only: bool,
) -> Result<Option<i64>, RouteError> {
    let name = or_text(svc_name, slug);
    if proxied_only {
        return Err(RouteError {
            code: "proxied_only",
            message: format!(
                "This computer runs services only through a proxy ({PROXIED_ONLY_ENV} is set), so {name} was not started from its own IP. \
                 Deploy it with a route through one of your proxies."
            ),
        });
    }
    let route = store.get_route(slug).map_err(|err| RouteError {
        code: "route_unknown",
        message: format!("Could not read whether {name} runs through a proxy ({err}), so it was not started from this computer's own IP."),
    })?;
    if route.is_some() && !leave_route {
        return Err(RouteError {
            code: "route_locked",
            message: format!(
                "{name} runs through a proxy on this computer. Running it from this computer's own IP shows that IP to {name}. \
                 Confirm to switch it, or deploy it again with its route. Nothing was deployed."
            ),
        });
    }
    Ok(route)
}

/// Go `routeLeftError` (routes.go:87-100).
pub fn route_left_error(
    svc_name: &str,
    slug: &str,
    id: i64,
    proxy_name: Option<&str>,
    err: &str,
) -> String {
    let proxy = match proxy_name {
        Some(n) if !n.trim().is_empty() => n.to_owned(),
        _ => t("route.proxyN", &[("id", Arg::N(id))]),
    };
    ts(
        "go.services.routeLeftRefused",
        &[
            ("name", &or_text(svc_name, slug)),
            ("detail", err.trim()),
            ("proxy", &proxy),
        ],
    )
}

/// Go `Route` (routes.go:186-205): routed, with a copy through that proxy and no
/// container of its own here.
pub fn route(store: &dyn RouteStore, slug: &str) -> Option<i64> {
    running_route(store, slug).ok().flatten()
}

/// [`route`], with a row that could not be read as an error and not as "no route".
fn running_route(store: &dyn RouteStore, slug: &str) -> Result<Option<i64>, String> {
    let Some(id) = store.get_route(slug)? else {
        return Ok(None);
    };
    if store.has_deployment(slug)? {
        return Ok(None);
    }
    let copies = store.proxied_copy_slugs(id)?;
    Ok(copies.iter().any(|s| s == slug).then_some(id))
}

/// Go `Routes` (routes.go:208-219).
pub fn routes(store: &dyn RouteStore) -> BTreeMap<String, i64> {
    let Ok(all) = store.list_routes() else {
        return BTreeMap::new();
    };
    all.keys()
        .filter_map(|slug| route(store, slug).map(|id| (slug.clone(), id)))
        .collect()
}

/// The catalog fields DeployRouted checks.
#[derive(Debug, Clone, Default)]
pub struct RoutedService {
    pub name: String,
    pub manual_only: bool,
    pub custom: bool,
}

/// The Manager steps of DeployRouted that sit outside this crate: the catalog,
/// the retired, proxy and held refusals, and running the proxied copy.
pub trait RoutedDeploy {
    fn service(&self, slug: &str) -> Option<RoutedService>;
    /// Go `refuseRetired`, `ProxyRefusal` and `refuseHeld(slug, "deployed")`, in order.
    fn refusal(&self, slug: &str) -> Option<String>;
    /// Go `runProxied(..., routed=true, ...)`.
    fn run_proxied(&mut self, slug: &str, proxy_id: i64) -> Result<serde_json::Value, String>;
}

/// Go `deployRouted` (routes.go:236-284), under the slug's lock. When a failed deploy
/// cannot take its route back either, the error says which route is still recorded:
/// it goes on refusing a start from this computer's own IP. A route
/// through another proxy is replaced only once it is read that no copy runs through it:
/// an error there ends the deploy, or a second copy would start beside the first.
pub fn deploy_routed(
    store: &mut dyn RouteStore,
    deploy: &mut dyn RoutedDeploy,
    slug: &str,
    id: i64,
) -> Result<serde_json::Value, String> {
    let svc = deploy
        .service(slug)
        .ok_or_else(|| ts("go.services.unknownService", &[("slug", slug)]))?;
    if svc.manual_only {
        return Err(ts("go.services.manual", &[("name", &svc.name)]));
    }
    if svc.custom {
        return Err(ts("go.services.route.custom", &[("name", &svc.name)]));
    }
    if let Some(why) = deploy.refusal(slug) {
        return Err(why);
    }
    if store.has_deployment(slug)? {
        return Err(ts("go.services.route.ownIP", &[("name", &svc.name)]));
    }
    let before = store.get_route(slug)?;
    if before.is_some_and(|b| b != id) && running_route(&*store, slug)?.is_some() {
        return Err(ts("go.services.route.otherProxy", &[("name", &svc.name)]));
    }
    store.set_route(slug, id).map_err(|err| {
        format!(
            "{}: {err}",
            ts("go.services.route.notRecorded", &[("name", &svc.name)])
        )
    })?;
    match deploy.run_proxied(slug, id) {
        Ok(r) => Ok(r),
        Err(err) => {
            let undone = match before {
                // The route was this one already: nothing to take back.
                Some(b) if b == id => return Err(err),
                Some(b) => store.set_route(slug, b).map(|_| ()),
                None => store.delete_route(slug),
            };
            let Err(undo) = undone else {
                return Err(err);
            };
            if store.get_route(slug).is_ok_and(|now| now == before) {
                return Err(err);
            }
            Err(format!(
                "{}. The route of {} through {} is still recorded, because it could not be taken back ({undo}). Deploy it again through a proxy, or confirm to run it from this computer's own IP",
                err.trim_end().trim_end_matches('.'),
                or_text(&svc.name, slug),
                t("route.proxyN", &[("id", Arg::N(id))]),
            ))
        }
    }
}

/// One unit `Manager.List` answers.
#[derive(Debug, Clone)]
pub struct Unit {
    pub slug: String,
    pub instance: i64,
    pub status: String,
}

/// The Manager steps HoldDirect takes.
pub trait HoldHost {
    fn list(&mut self) -> Result<Vec<Unit>, String>;
    /// Go `tryLockWithin`: false when another change holds the lock.
    fn try_lock(&mut self, slug: &str) -> bool;
    fn unlock(&mut self, slug: &str);
    /// Go `providerForSlug(slug).Stop` or `stopCopy` for n > 1.
    fn stop(&mut self, slug: &str, n: i64) -> Result<(), String>;
}

/// Go `HoldDirect` (routes.go:130-162) and `holdDirect` (routes.go:166-183): the
/// slugs it stopped, "-N" for copy N.
pub fn hold_direct(
    store: &mut dyn RouteStore,
    host: &mut dyn HoldHost,
    proxied_only: bool,
) -> Vec<String> {
    if !proxied_only {
        return Vec::new();
    }
    let Ok(units) = host.list() else {
        return Vec::new();
    };
    let mut stopped = Vec::new();
    for u in units {
        if u.status != "running" && u.status != "restarting" {
            continue;
        }
        let name = if u.instance > 1 {
            format!("{}-{}", u.slug, u.instance)
        } else {
            u.slug.clone()
        };
        if !host.try_lock(&u.slug) {
            continue;
        }
        let r = host.stop(&u.slug, u.instance);
        if r.is_ok() && u.instance <= 1 && store.has_deployment(&u.slug).unwrap_or(false) {
            let _ = store.set_deployment_status(&u.slug, "stopped");
        }
        host.unlock(&u.slug);
        match r {
            Err(err) => store.record_event(&u.slug, "stop_error", &err),
            Ok(()) => {
                store.record_event(
                    &u.slug,
                    "stopped",
                    &format!(
                        "{PROXIED_ONLY_ENV} is set, so nothing runs from this computer's own IP"
                    ),
                );
                stopped.push(name);
            }
        }
    }
    stopped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        (dir, store)
    }

    fn deploy_row(store: &mut Store, slug: &str, status: &str) {
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at) \
                     VALUES(?, '', ?, '', ?, 'docker', datetime('now'), datetime('now'))",
                    params![slug, slug, status],
                )
                .map_err(Into::into)
            })
            .unwrap();
    }

    fn events(store: &Store) -> Vec<(String, String, String)> {
        let mut stmt = store
            .connection()
            .prepare("SELECT slug, event, detail FROM runtime_events ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn proxied_only_and_the_route_lock_are_gos() {
        for (raw, want) in [
            ("1", true),
            (" TRUE ", true),
            ("on", true),
            ("yes", true),
            ("0", false),
            ("", false),
        ] {
            assert_eq!(proxied_only_value(raw), want, "{raw:?}");
        }
        let (_d, mut store) = open();
        let mut s = SqlRoutes(&mut store);
        let err = direct_allowed(&s, "Pawns", "pawns", false, true).unwrap_err();
        assert_eq!(err.code, "proxied_only");
        assert_eq!(
            err.message,
            "This computer runs services only through a proxy (CASHPILOT_PROXIED_ONLY is set), so Pawns was not started from its own IP. Deploy it with a route through one of your proxies."
        );
        assert_eq!(direct_allowed(&s, "", "pawns", false, false).unwrap(), None);
        assert_eq!(s.set_route("pawns", 3).unwrap(), None);
        let err = direct_allowed(&s, "", "pawns", false, false).unwrap_err();
        assert_eq!(
            (err.code, err.message.as_str()),
            (
                "route_locked",
                "pawns runs through a proxy on this computer. Running it from this computer's own IP shows that IP to pawns. Confirm to switch it, or deploy it again with its route. Nothing was deployed."
            )
        );
        assert_eq!(
            direct_allowed(&s, "", "pawns", true, false).unwrap(),
            Some(3)
        );
        assert_eq!(
            route_left_error("Pawns", "pawns", 3, None, "port taken "),
            "Pawns did not start from this computer's own IP: port taken Its copy through proxy 3 had already been removed, so Pawns does not run through that proxy now. To run it through the proxy again, deploy Pawns with proxy 3 chosen in the Route box."
        );
    }

    struct Deploy {
        known: bool,
        fail: bool,
        runs: Vec<(String, i64)>,
    }

    impl RoutedDeploy for Deploy {
        fn service(&self, slug: &str) -> Option<RoutedService> {
            self.known.then(|| RoutedService {
                name: format!("Svc {slug}"),
                ..Default::default()
            })
        }
        fn refusal(&self, _slug: &str) -> Option<String> {
            None
        }
        fn run_proxied(&mut self, slug: &str, proxy_id: i64) -> Result<serde_json::Value, String> {
            self.runs.push((slug.into(), proxy_id));
            if self.fail {
                Err("the tunnel did not start".into())
            } else {
                Ok(serde_json::json!({"slug": slug}))
            }
        }
    }

    // routes_test.go: the route is recorded before the copy and put back on failure.
    #[test]
    fn deploy_routed_records_the_route_first_and_undoes_it() {
        let (_d, mut store) = open();
        let mut s = SqlRoutes(&mut store);
        let mut dep = Deploy {
            known: false,
            fail: false,
            runs: vec![],
        };
        assert_eq!(
            deploy_routed(&mut s, &mut dep, "pawns", 1).unwrap_err(),
            "unknown service: pawns"
        );
        dep.known = true;
        dep.fail = true;
        assert_eq!(
            deploy_routed(&mut s, &mut dep, "pawns", 1).unwrap_err(),
            "the tunnel did not start"
        );
        assert_eq!(
            s.get_route("pawns").unwrap(),
            None,
            "a failed deploy forgets a route it made"
        );
        s.set_route("pawns", 2).unwrap();
        deploy_routed(&mut s, &mut dep, "pawns", 1).unwrap_err();
        assert_eq!(
            s.get_route("pawns").unwrap(),
            Some(2),
            "and puts back the route before"
        );
        dep.fail = false;
        assert_eq!(
            deploy_routed(&mut s, &mut dep, "pawns", 1).unwrap(),
            serde_json::json!({"slug": "pawns"})
        );
        assert_eq!(
            s.list_routes().unwrap(),
            BTreeMap::from([("pawns".to_owned(), 1)])
        );
        deploy_row(&mut *s.0, "grass", "running");
        assert_eq!(
            deploy_routed(&mut s, &mut dep, "grass", 1).unwrap_err(),
            "Svc grass already runs from this computer's own IP. Remove it first and deploy it again with the route, or keep it and add a copy through the proxy on the Proxies page"
        );
        // Route() needs a copy through the proxy and no deployment of its own.
        assert_eq!(route(&s, "pawns"), None);
        s.0.write(|tx| {
            tx.execute("INSERT INTO proxies(id, value, state, created_at, updated_at) VALUES(1, 'x', '{}', datetime('now'), datetime('now'))", [])?;
            tx.execute("INSERT INTO proxied_copies(proxy_id, slug, created_at) VALUES(1, 'pawns', datetime('now'))", []).map_err(Into::into)
        })
        .unwrap();
        assert_eq!(route(&s, "pawns"), Some(1));
        assert_eq!(routes(&s), BTreeMap::from([("pawns".to_owned(), 1)]));
        assert_eq!(
            deploy_routed(&mut s, &mut dep, "pawns", 2).unwrap_err(),
            "Svc pawns runs through another proxy. Remove it, then deploy it again through this one"
        );
    }

    /// Fails the deploy, and from then on every write to the database.
    struct Broken(std::path::PathBuf);

    impl RoutedDeploy for Broken {
        fn service(&self, slug: &str) -> Option<RoutedService> {
            Some(RoutedService {
                name: format!("Svc {slug}"),
                ..Default::default()
            })
        }
        fn refusal(&self, _slug: &str) -> Option<String> {
            None
        }
        fn run_proxied(&mut self, _: &str, _: i64) -> Result<serde_json::Value, String> {
            let store = Store::open(&self.0).unwrap();
            store
                .connection()
                .execute_batch(
                    "CREATE TRIGGER no_update BEFORE UPDATE ON routes BEGIN SELECT RAISE(ABORT, 'disk trouble'); END;
                     CREATE TRIGGER no_delete BEFORE DELETE ON routes BEGIN SELECT RAISE(ABORT, 'disk trouble'); END;",
                )
                .unwrap();
            Err("the tunnel did not start.".into())
        }
    }

    // The route left behind keeps refusing a direct start, so the error names it.
    #[test]
    fn a_route_that_cannot_be_taken_back_is_reported() {
        for before in [None, Some(2), Some(1)] {
            let (dir, mut store) = open();
            let mut s = SqlRoutes(&mut store);
            if let Some(b) = before {
                s.set_route("pawns", b).unwrap();
            }
            let err =
                deploy_routed(&mut s, &mut Broken(dir.path().into()), "pawns", 1).unwrap_err();
            assert_eq!(s.get_route("pawns").unwrap(), Some(1));
            assert!(err.starts_with("the tunnel did not start."), "{err}");
            if before == Some(1) {
                assert_eq!(err, "the tunnel did not start.", "nothing was left behind");
                continue;
            }
            assert!(
                err.contains("The route of Svc pawns through proxy 1 is still recorded")
                    && err.contains("disk trouble"),
                "{err}"
            );
            assert_eq!(
                direct_allowed(&s, "", "pawns", false, false)
                    .unwrap_err()
                    .code,
                "route_locked"
            );
        }
    }

    /// A store whose routes cannot be read or written once the flag is set.
    struct Down<'a>(SqlRoutes<'a>, &'a std::cell::Cell<bool>);

    /// Fails the deploy and takes the database down with it.
    struct Outage<'a>(&'a std::cell::Cell<bool>);

    impl RoutedDeploy for Outage<'_> {
        fn service(&self, slug: &str) -> Option<RoutedService> {
            Some(RoutedService {
                name: format!("Svc {slug}"),
                ..Default::default()
            })
        }
        fn refusal(&self, _slug: &str) -> Option<String> {
            None
        }
        fn run_proxied(&mut self, _: &str, _: i64) -> Result<serde_json::Value, String> {
            self.0.set(true);
            Err("the tunnel did not start".into())
        }
    }

    impl RouteStore for Down<'_> {
        fn get_route(&self, slug: &str) -> Result<Option<i64>, String> {
            if self.1.get() {
                return Err("database is locked".into());
            }
            self.0.get_route(slug)
        }
        fn set_route(&mut self, slug: &str, id: i64) -> Result<Option<i64>, String> {
            self.get_route(slug)?;
            self.0.set_route(slug, id)
        }
        fn delete_route(&mut self, slug: &str) -> Result<(), String> {
            self.get_route(slug).map(|_| ())
        }
        fn list_routes(&self) -> Result<BTreeMap<String, i64>, String> {
            self.0.list_routes()
        }
        fn has_deployment(&self, slug: &str) -> Result<bool, String> {
            self.0.has_deployment(slug)
        }
        fn proxied_copy_slugs(&self, id: i64) -> Result<Vec<String>, String> {
            self.0.proxied_copy_slugs(id)
        }
        fn set_deployment_status(&mut self, slug: &str, status: &str) -> Result<(), String> {
            self.0.set_deployment_status(slug, status)
        }
        fn record_event(&mut self, slug: &str, event: &str, detail: &str) {
            self.0.record_event(slug, event, detail)
        }
    }

    // The same proxy as before is not a route left behind, even with the database down.
    #[test]
    fn a_failed_deploy_through_the_same_proxy_leaves_nothing_to_take_back() {
        for (before, left_behind) in [(1, false), (2, true)] {
            let (_d, mut store) = open();
            let mut routes = SqlRoutes(&mut store);
            routes.set_route("pawns", before).unwrap();
            let down = std::cell::Cell::new(false);
            let mut s = Down(routes, &down);
            let err = deploy_routed(&mut s, &mut Outage(&down), "pawns", 1).unwrap_err();
            assert_eq!(err != "the tunnel did not start", left_behind, "{err}");
            assert_eq!(err.contains("still recorded"), left_behind, "{err}");
        }
    }

    /// A store where one read of the running route fails: the named one, from its `from`th
    /// call on.
    struct Unreadable<'a> {
        inner: SqlRoutes<'a>,
        read: &'static str,
        from: usize,
        calls: std::cell::Cell<usize>,
    }

    impl Unreadable<'_> {
        fn check(&self, read: &str) -> Result<(), String> {
            if read != self.read {
                return Ok(());
            }
            self.calls.set(self.calls.get() + 1);
            if self.calls.get() >= self.from {
                return Err("database is locked".into());
            }
            Ok(())
        }
    }

    impl RouteStore for Unreadable<'_> {
        fn get_route(&self, slug: &str) -> Result<Option<i64>, String> {
            self.check("route")?;
            self.inner.get_route(slug)
        }
        fn set_route(&mut self, slug: &str, id: i64) -> Result<Option<i64>, String> {
            self.inner.set_route(slug, id)
        }
        fn delete_route(&mut self, slug: &str) -> Result<(), String> {
            self.inner.delete_route(slug)
        }
        fn list_routes(&self) -> Result<BTreeMap<String, i64>, String> {
            self.inner.list_routes()
        }
        fn has_deployment(&self, slug: &str) -> Result<bool, String> {
            self.check("deployment")?;
            self.inner.has_deployment(slug)
        }
        fn proxied_copy_slugs(&self, id: i64) -> Result<Vec<String>, String> {
            self.check("copies")?;
            self.inner.proxied_copy_slugs(id)
        }
        fn set_deployment_status(&mut self, slug: &str, status: &str) -> Result<(), String> {
            self.inner.set_deployment_status(slug, status)
        }
        fn record_event(&mut self, slug: &str, event: &str, detail: &str) {
            self.inner.record_event(slug, event, detail)
        }
    }

    // A copy may run through proxy 2: until that is read, its route stays and nothing
    // starts through proxy 1. `from` 2 fails the read that asks about the copy, after
    // the deploy's own first read of the same row went well.
    #[test]
    fn a_running_route_that_cannot_be_read_is_not_replaced() {
        for (read, from) in [("copies", 1), ("deployment", 2), ("route", 2)] {
            let (_d, mut store) = open();
            let mut routes = SqlRoutes(&mut store);
            routes.set_route("pawns", 2).unwrap();
            let mut s = Unreadable {
                inner: routes,
                read,
                from,
                calls: Default::default(),
            };
            let mut dep = Deploy {
                known: true,
                fail: false,
                runs: vec![],
            };
            let got = deploy_routed(&mut s, &mut dep, "pawns", 1);
            assert_eq!(got.unwrap_err(), "database is locked", "{read}");
            assert!(dep.runs.is_empty(), "{read}: nothing starts");
            assert_eq!(s.inner.get_route("pawns").unwrap(), Some(2), "{read}");
            // A listing still shows nothing for it, as Go's does.
            assert_eq!(route(&s, "pawns"), None, "{read}");
            // Through the same proxy there is no other route to protect.
            s.calls.set(0);
            deploy_routed(&mut s, &mut dep, "pawns", 2).unwrap();
            assert_eq!(dep.runs, [("pawns".to_owned(), 2)], "{read}");
            // Read well, and no copy there: the route is replaced as before.
            s.from = usize::MAX;
            deploy_routed(&mut s, &mut dep, "pawns", 1).unwrap();
            assert_eq!(s.inner.get_route("pawns").unwrap(), Some(1), "{read}");
        }
    }

    struct Hold {
        units: Vec<Unit>,
        busy: &'static str,
        stops: Vec<(String, i64)>,
    }

    impl HoldHost for Hold {
        fn list(&mut self) -> Result<Vec<Unit>, String> {
            Ok(self.units.clone())
        }
        fn try_lock(&mut self, slug: &str) -> bool {
            slug != self.busy
        }
        fn unlock(&mut self, _slug: &str) {}
        fn stop(&mut self, slug: &str, n: i64) -> Result<(), String> {
            self.stops.push((slug.into(), n));
            if slug == "broken" {
                Err("daemon refused".into())
            } else {
                Ok(())
            }
        }
    }

    // routes.go:130-183: running and restarting units stop, a held lock waits for the
    // next run, and the DB rows and events are Go's.
    #[test]
    fn hold_direct_stops_what_runs_from_this_ip() {
        let (_d, mut store) = open();
        deploy_row(&mut store, "pawns", "running");
        let mut s = SqlRoutes(&mut store);
        let u = |slug: &str, n: i64, st: &str| Unit {
            slug: slug.into(),
            instance: n,
            status: st.into(),
        };
        let mut host = Hold {
            units: vec![
                u("pawns", 1, "running"),
                u("pawns", 2, "restarting"),
                u("grass", 1, "exited"),
                u("busy", 1, "running"),
                u("broken", 1, "running"),
            ],
            busy: "busy",
            stops: vec![],
        };
        assert!(hold_direct(&mut s, &mut host, false).is_empty());
        assert_eq!(hold_direct(&mut s, &mut host, true), ["pawns", "pawns-2"]);
        assert_eq!(
            host.stops,
            [
                ("pawns".to_owned(), 1),
                ("pawns".to_owned(), 2),
                ("broken".to_owned(), 1)
            ]
        );
        let status: String = store
            .connection()
            .query_row(
                "SELECT status FROM deployments WHERE slug = 'pawns'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "stopped");
        let why =
            "CASHPILOT_PROXIED_ONLY is set, so nothing runs from this computer's own IP".to_owned();
        assert_eq!(
            events(&store),
            [
                ("pawns".to_owned(), "stopped".to_owned(), why.clone()),
                ("pawns".to_owned(), "stopped".to_owned(), why),
                (
                    "broken".to_owned(),
                    "stop_error".to_owned(),
                    "daemon refused".to_owned()
                ),
            ]
        );
    }
}
