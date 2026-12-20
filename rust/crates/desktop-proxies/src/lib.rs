//! Desktop proxy bindings and the once-a-minute traffic/cap reconciler.
#![forbid(unsafe_code)]
mod bindings;
pub use bindings::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyView {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub rotating: bool,
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing)]
    pub username: Option<String>,
    #[serde(default, skip_serializing)]
    pub password: Option<String>,
    #[serde(default, skip_serializing)]
    pub auth_key: Option<String>,
    #[serde(default)]
    pub cap: CapView,
    #[serde(default)]
    pub last_exit_ip: Option<String>,
    #[serde(default)]
    pub last_country: Option<String>,
    #[serde(default)]
    pub copies: Vec<ProxyCopy>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapView {
    pub enabled: bool,
    pub cap_bytes: Option<u64>,
    pub threshold_pct: u64,
    pub reset_day: Option<u64>,
    pub used_bytes: u64,
    pub period_start: Option<String>,
    pub capped_at: Option<String>,
    pub cap_reason: Option<String>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyCopy {
    pub worker_id: i64,
    pub slug: String,
    pub stopped_by_cap: bool,
    pub removing: bool,
    pub acknowledged: Vec<String>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyCandidate {
    pub slug: String,
    pub name: String,
    pub refusal: String,
    pub needs: Vec<String>,
    pub udp: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxiesState {
    pub proxies: Vec<ProxyView>,
    pub candidates: Vec<ProxyCandidate>,
    #[serde(rename = "tunnelImage")]
    pub tunnel_image: String,
    #[serde(rename = "tunnelImageError")]
    pub tunnel_image_error: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyInput {
    pub name: String,
    pub kind: String,
    pub host: String,
    pub port: u16,
    pub rotating: bool,
    pub username: Option<String>,
    pub password: Option<String>,
    pub auth_key: Option<String>,
    pub cap_bytes: Option<u64>,
    pub threshold_pct: u64,
    pub reset_day: Option<u64>,
    pub clear_username: bool,
    pub clear_password: bool,
    pub clear_auth_key: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportLine {
    pub line: usize,
    pub kind: String,
    pub host: String,
    pub port: u16,
    pub has_user: bool,
    pub has_password: bool,
    pub accepted: bool,
    pub reason: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyImportResult {
    pub lines: Vec<ImportLine>,
    pub added: Vec<i64>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyTestResult {
    pub exit_ip: Option<String>,
    pub country: Option<String>,
    pub worker: String,
    pub ms: Option<u64>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrafficObservation {
    pub proxy_id: i64,
    pub bytes: u64,
    pub exit_ip: Option<String>,
    pub country: Option<String>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapNotice {
    pub proxy_id: i64,
    pub name: String,
    pub message: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceCandidate {
    pub slug: String,
    pub name: String,
    pub needs: Vec<String>,
    pub udp: bool,
    pub prohibited: bool,
}

#[derive(Default)]
struct Inner {
    next_id: i64,
    rows: BTreeMap<i64, ProxyView>,
    candidates: BTreeMap<String, ServiceCandidate>,
    observations: BTreeMap<i64, TrafficObservation>,
}
#[derive(Clone, Default)]
pub struct ProxyDirectory {
    inner: Arc<Mutex<Inner>>,
}
impl ProxyDirectory {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn register_candidate(&self, c: ServiceCandidate) {
        self.inner
            .lock()
            .unwrap()
            .candidates
            .insert(c.slug.clone(), c);
    }
    /// Go reference: app_proxies.go:46-64.
    pub fn get_state(&self, tunnel_image: Result<String, String>) -> ProxiesState {
        let g = self.inner.lock().unwrap();
        let mut candidates: Vec<_> = g
            .candidates
            .values()
            .map(|c| ProxyCandidate {
                slug: c.slug.clone(),
                name: c.name.clone(),
                refusal: if c.prohibited {
                    "This service cannot run through a proxy.".into()
                } else {
                    String::new()
                },
                needs: c.needs.clone(),
                udp: c.udp,
            })
            .collect();
        candidates.sort_by(|a, b| a.name.cmp(&b.name));
        let (image, err) = match tunnel_image {
            Ok(v) => (v, String::new()),
            Err(e) => (String::new(), e),
        };
        ProxiesState {
            proxies: g.rows.values().cloned().collect(),
            candidates,
            tunnel_image: image,
            tunnel_image_error: err,
        }
    }
    /// Go reference: app_proxies.go:67-73.
    pub fn save_proxy(&self, id: i64, input: ProxyInput) -> Result<ProxyView, String> {
        let mut g = self.inner.lock().unwrap();
        if id != 0 && !g.rows.contains_key(&id) {
            return Err("proxy not found".into());
        }
        let id = if id == 0 {
            g.next_id += 1;
            g.next_id
        } else {
            id
        };
        let row = g.rows.entry(id).or_insert_with(|| ProxyView {
            id,
            ..Default::default()
        });
        if !input.name.trim().is_empty() {
            row.name = input.name
        }
        if !input.kind.trim().is_empty() {
            row.kind = input.kind
        }
        row.host = input.host;
        row.port = input.port;
        row.rotating = input.rotating;
        if input.clear_username {
            row.username = None
        } else if input.username.is_some() {
            row.username = input.username
        }
        if input.clear_password {
            row.password = None
        } else if input.password.is_some() {
            row.password = input.password
        }
        if input.clear_auth_key {
            row.auth_key = None
        } else if input.auth_key.is_some() {
            row.auth_key = input.auth_key
        }
        row.cap.enabled = input.cap_bytes.is_some();
        row.cap.cap_bytes = input.cap_bytes;
        row.cap.threshold_pct = input.threshold_pct;
        row.cap.reset_day = input.reset_day;
        Ok(row.clone())
    }
    pub fn delete_proxy(&self, id: i64) -> Result<(), String> {
        if self.inner.lock().unwrap().rows.remove(&id).is_none() {
            Err("proxy not found".into())
        } else {
            Ok(())
        }
    }
    /// Go reference: app_proxies.go:76-85.
    pub fn check_proxy_list(&self, text: &str, defaults: &ProxyInput) -> ProxyImportResult {
        self.parse_import(text, defaults, false)
    }
    /// Go reference: app_proxies.go:87-98.
    pub fn add_proxy_list(&self, text: &str, defaults: &ProxyInput) -> ProxyImportResult {
        self.parse_import(text, defaults, true)
    }
    fn parse_import(&self, text: &str, defaults: &ProxyInput, add: bool) -> ProxyImportResult {
        let mut out = ProxyImportResult::default();
        for (idx, raw) in text.lines().enumerate() {
            let line = idx + 1;
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            let Some((kind, rest)) = raw.split_once("://") else {
                out.lines.push(ImportLine {
                    line,
                    reason: "missing proxy scheme".into(),
                    ..Default::default()
                });
                continue;
            };
            let (auth, hostport) = if let Some((a, h)) = rest.rsplit_once('@') {
                (Some(a), h)
            } else {
                (None, rest)
            };
            let Some((host, port)) = hostport
                .rsplit_once(':')
                .and_then(|(h, p)| p.parse::<u16>().ok().map(|p| (h, p)))
            else {
                out.lines.push(ImportLine {
                    line,
                    kind: kind.into(),
                    reason: "missing host or port".into(),
                    ..Default::default()
                });
                continue;
            };
            let has_password = auth.is_some_and(|a| a.contains(':'));
            let accepted = matches!(
                kind,
                "http" | "https" | "socks5" | "wireguard" | "tailscale"
            );
            let reason = if accepted {
                String::new()
            } else {
                "unsupported proxy type".into()
            };
            out.lines.push(ImportLine {
                line,
                kind: kind.into(),
                host: host.into(),
                port,
                has_user: auth.is_some(),
                has_password,
                accepted,
                reason: reason.clone(),
            });
            if add && accepted {
                let input = ProxyInput {
                    name: if defaults.name.is_empty() {
                        format!("proxy {line}")
                    } else {
                        format!("{} {line}", defaults.name)
                    },
                    kind: kind.into(),
                    host: host.into(),
                    port,
                    ..defaults.clone()
                };
                if let Ok(p) = self.save_proxy(0, input) {
                    out.added.push(p.id)
                }
            }
        }
        out
    }
    /// Go reference: app_proxies.go:104-112.
    pub fn test_proxy(&self, id: i64) -> Result<ProxyTestResult, String> {
        let mut g = self.inner.lock().unwrap();
        let obs = g
            .observations
            .get(&id)
            .cloned()
            .ok_or_else(|| "proxy test has no observed outcome".to_owned())?;
        let row = g
            .rows
            .get_mut(&id)
            .ok_or_else(|| "proxy not found".to_owned())?;
        row.last_exit_ip = obs.exit_ip.clone();
        row.last_country = obs.country.clone();
        Ok(ProxyTestResult {
            exit_ip: obs.exit_ip,
            country: obs.country,
            worker: "local".into(),
            ms: None,
        })
    }
    pub fn set_observation(&self, o: TrafficObservation) {
        self.inner
            .lock()
            .unwrap()
            .observations
            .insert(o.proxy_id, o);
    }
    /// Go reference: app_proxies.go:115-130.
    pub fn deploy_proxied_copy(
        &self,
        slug: &str,
        id: i64,
        worker_id: i64,
        acknowledged: &[String],
    ) -> Result<ProxyCopy, String> {
        let mut g = self.inner.lock().unwrap();
        let required = g
            .candidates
            .get(slug)
            .map(|c| c.needs.clone())
            .unwrap_or_default();
        if required.iter().any(|r| !acknowledged.contains(r)) {
            return Err("acknowledge reduced isolation".into());
        }
        let p = g
            .rows
            .get_mut(&id)
            .ok_or_else(|| "proxy not found".to_owned())?;
        if p.cap.capped_at.is_some() {
            return Err("proxy reached traffic cap".into());
        }
        let c = ProxyCopy {
            worker_id,
            slug: slug.into(),
            stopped_by_cap: false,
            removing: false,
            acknowledged: required,
        };
        p.copies
            .retain(|x| !(x.worker_id == worker_id && x.slug == slug));
        p.copies.push(c.clone());
        Ok(c)
    }
    pub fn stop_proxied_copy(&self, slug: &str, id: i64, worker: i64) -> Result<(), String> {
        self.command(slug, id, worker, true)
    }
    pub fn start_proxied_copy(&self, slug: &str, id: i64, worker: i64) -> Result<(), String> {
        let mut g = self.inner.lock().unwrap();
        let p = g
            .rows
            .get_mut(&id)
            .ok_or_else(|| "proxy not found".to_owned())?;
        if p.cap.capped_at.is_some() {
            return Err("proxy reached traffic cap".into());
        }
        p.copies
            .iter_mut()
            .find(|x| x.worker_id == worker && x.slug == slug)
            .ok_or_else(|| "copy not found".to_owned())
            .map(|c| c.stopped_by_cap = false)
    }
    pub fn remove_proxied_copy(&self, slug: &str, id: i64, worker: i64) -> Result<(), String> {
        let mut g = self.inner.lock().unwrap();
        let p = g
            .rows
            .get_mut(&id)
            .ok_or_else(|| "proxy not found".to_owned())?;
        p.copies
            .retain(|x| !(x.worker_id == worker && x.slug == slug));
        Ok(())
    }
    fn command(&self, slug: &str, id: i64, worker: i64, stop: bool) -> Result<(), String> {
        let mut g = self.inner.lock().unwrap();
        let p = g
            .rows
            .get_mut(&id)
            .ok_or_else(|| "proxy not found".to_owned())?;
        p.copies
            .iter_mut()
            .find(|x| x.worker_id == worker && x.slug == slug)
            .ok_or_else(|| "copy not found".to_owned())
            .map(|c| c.stopped_by_cap = stop)
    }
    /// Go reference: app_proxies.go:153-166.
    pub fn reset_proxy(&self, id: i64) -> Result<Vec<String>, String> {
        let mut g = self.inner.lock().unwrap();
        let p = g
            .rows
            .get_mut(&id)
            .ok_or_else(|| "proxy not found".to_owned())?;
        p.cap.used_bytes = 0;
        p.cap.capped_at = None;
        let mut started = Vec::new();
        for c in &mut p.copies {
            if c.stopped_by_cap {
                c.stopped_by_cap = false;
                started.push(c.slug.clone())
            }
        }
        Ok(started)
    }
    pub fn tick(&self) -> Vec<CapNotice> {
        let mut g = self.inner.lock().unwrap();
        let observations = g.observations.values().cloned().collect::<Vec<_>>();
        let mut notices = Vec::new();
        for o in observations {
            let Some(p) = g.rows.get_mut(&o.proxy_id) else {
                continue;
            };
            p.cap.used_bytes = p.cap.used_bytes.saturating_add(o.bytes);
            if let Some(cap) = p.cap.cap_bytes {
                let threshold = cap.saturating_mul(p.cap.threshold_pct.max(1).min(100)) / 100;
                if p.cap.capped_at.is_none() && p.cap.used_bytes >= threshold {
                    p.cap.capped_at = Some(now_string());
                    let name = p.name.clone();
                    for c in &mut p.copies {
                        c.stopped_by_cap = true
                    }
                    notices.push(CapNotice {
                        proxy_id: o.proxy_id,
                        name: name.clone(),
                        message: format!("{} reached its traffic cap", name),
                    })
                }
            }
        }
        notices
    }
    /// Go reference: app_proxies.go:197-220.
    pub async fn ticker(self, cancel: CancellationToken, period: Duration) {
        let mut tick = tokio::time::interval(period);
        loop {
            tokio::select! {_=cancel.cancelled()=>break,_=tick.tick()=>{self.tick();}}
        }
    }
}
fn now_string() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn import_check_add_are_separate() {
        let d = ProxyDirectory::new();
        let def = ProxyInput {
            name: "batch".into(),
            ..Default::default()
        };
        let checked = d.check_proxy_list("http://u:p@host:8080", &def);
        assert!(checked.added.is_empty());
        assert_eq!(checked.lines[0].has_password, true);
        let added = d.add_proxy_list("http://u:p@host:8080", &def);
        assert_eq!(added.added.len(), 1);
    }
    #[test]
    fn cap_stops_copies() {
        let d = ProxyDirectory::new();
        let p = d
            .save_proxy(
                0,
                ProxyInput {
                    name: "p".into(),
                    cap_bytes: Some(100),
                    threshold_pct: 100,
                    ..Default::default()
                },
            )
            .unwrap();
        d.register_candidate(ServiceCandidate {
            slug: "demo".into(),
            needs: vec![],
            ..Default::default()
        });
        d.deploy_proxied_copy("demo", p.id, 1, &[]).unwrap();
        d.set_observation(TrafficObservation {
            proxy_id: p.id,
            bytes: 100,
            ..Default::default()
        });
        assert_eq!(d.tick()[0].proxy_id, p.id);
        assert!(d.get_state(Ok("img".into())).proxies[0].copies[0].stopped_by_cap);
    }
    #[test]
    fn secret_fields_never_in_view_json() {
        let d = ProxyDirectory::new();
        let p = d
            .save_proxy(
                0,
                ProxyInput {
                    password: Some("x".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let j = serde_json::to_string(&p).unwrap();
        assert!(!j.contains("password"), "{j}");
    }
}
