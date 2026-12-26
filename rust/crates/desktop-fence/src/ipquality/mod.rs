//! R43. The hourly job downloads only fixed bulk lists. Looking up an
//! address (including the fence's cached egress) never makes a request.
mod lists;
mod score;
use crate::{
    ipquality_job::{ERR_BUSY, IpqEngine},
    lanfence::public_ip,
};
use cashpilot_desktop_app::BoxFuture;
pub use cashpilot_desktop_app::IpQualityListStatus as ListStatus;
use lists::{LISTS, MAX_BYTES, Spec};
use rusqlite::{Connection, OpenFlags};
pub use score::*;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio_util::sync::CancellationToken;

pub type Lookup = dyn Fn(&[String]) -> BTreeMap<String, Asn> + Send + Sync;
pub struct Engine {
    dir: PathBuf,
    lookup: Box<Lookup>,
    refreshing: tokio::sync::Mutex<()>,
    download: fn(&'static str) -> BoxFuture<'static, Result<String, String>>,
}

fn open(path: &Path) -> Option<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()
}

impl Engine {
    pub fn new(
        dir: PathBuf,
        lookup: impl Fn(&[String]) -> BTreeMap<String, Asn> + Send + Sync + 'static,
    ) -> Self {
        Self {
            dir,
            lookup: Box::new(lookup),
            refreshing: tokio::sync::Mutex::new(()),
            download: |url| Box::pin(fetch(url)),
        }
    }
    fn path(&self, s: Spec) -> PathBuf {
        self.dir.join(format!("ipq-{}.sqlite", s.id))
    }

    pub fn status(&self) -> Vec<ListStatus> {
        let now = SystemTime::now();
        LISTS
            .iter()
            .map(|&s| {
                let path = self.path(s);
                let data = path
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|modified| {
                        let age = now
                            .duration_since(modified)
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or_else(|e| -(e.duration().as_secs() as i64));
                        let n: String = open(&path)?
                            .query_row("SELECT v FROM meta WHERE k='rows'", [], |r| r.get(0))
                            .ok()?;
                        Some((n.parse().unwrap_or(0), age))
                    });
                ListStatus {
                    id: s.id.into(),
                    source: s.source.into(),
                    present: data.is_some(),
                    rows: data.map(|x| x.0),
                    age_seconds: data.map(|x| x.1),
                }
            })
            .collect()
    }

    pub fn scores(&self, ips: &[String], setting: &str) -> BTreeMap<String, Score> {
        let public: Vec<_> = ips
            .iter()
            .filter(|ip| mode(setting) != "off" && !public_ip(ip).is_empty())
            .cloned()
            .collect();
        let mut signals = BTreeMap::new();
        if !public.is_empty() {
            let mut asns = (self.lookup)(&public);
            for ip in &public {
                signals.entry(ip).or_insert_with(|| Local {
                    asn: asns.remove(ip),
                    ..Default::default()
                });
            }
            for &s in LISTS {
                let Some(db) = open(&self.path(s)) else {
                    continue;
                };
                for (ip, local) in &mut signals {
                    if let Ok(hit) = s.contains(&db, ip, local.asn.as_ref()) {
                        local.lists.insert(s.id, hit);
                    }
                }
            }
        }
        let mut out = BTreeMap::new();
        for ip in ips {
            out.entry(ip.clone())
                .or_insert_with(|| score(ip, signals.remove(ip).unwrap_or_default(), "", setting));
        }
        out
    }

    pub fn this_line(&self, known_ip: &str, setting: &str) -> Option<Score> {
        if known_ip.is_empty() {
            return None;
        }
        self.scores(&[known_ip.into()], setting).remove(known_ip)
    }

    async fn rebuild(&self, s: Spec, cancel: &CancellationToken) -> Result<(), String> {
        let mut texts = Vec::new();
        for &url in s.urls {
            let text = tokio::select! {
                biased;
                _=cancel.cancelled()=>return Err("context canceled".into()),
                result=(self.download)(url)=>result?
            };
            texts.push(text)
        }
        let path = self.path(s);
        tokio::task::spawn_blocking(move || s.build(&path, &texts))
            .await
            .map_err(|e| e.to_string())?
    }
}

/// The scores of a proxy's exits as the JSON that the proxy views carry. `setting` is read at
/// each call, so a change of the IP checks setting counts at once.
pub fn exit_scorer(
    engine: Arc<Engine>,
    setting: impl Fn() -> String + Send + Sync + 'static,
) -> impl Fn(&[String]) -> BTreeMap<String, serde_json::Value> + Send + Sync {
    move |ips| {
        let scores = engine.scores(ips, &setting()).into_iter();
        scores
            .filter_map(|(ip, s)| Some((ip, serde_json::to_value(s).ok()?)))
            .collect()
    }
}

impl IpqEngine for Engine {
    fn due(&self) -> Vec<String> {
        let now = SystemTime::now();
        LISTS
            .iter()
            .filter(|&&s| {
                self.path(s)
                    .metadata()
                    .and_then(|m| m.modified())
                    .map_or(true, |t| {
                        now.duration_since(t).unwrap_or_default()
                            > Duration::from_secs(s.hours * 3600)
                    })
            })
            .map(|s| s.id.to_string())
            .collect()
    }
    fn refresh<'a>(
        &'a self,
        cancel: &'a CancellationToken,
        due: &'a [String],
    ) -> BoxFuture<'a, (BTreeMap<String, String>, Option<String>)> {
        Box::pin(async move {
            let mut errs = BTreeMap::new();
            let Ok(_guard) = self.refreshing.try_lock() else {
                return (errs, Some(ERR_BUSY.into()));
            };
            for id in due {
                let Some(&s) = LISTS.iter().find(|s| s.id == id) else {
                    continue;
                };
                if let Err(e) = self.rebuild(s, cancel).await {
                    errs.insert(id.clone(), e);
                }
            }
            (errs, None)
        })
    }
}

async fn fetch(url: &str) -> Result<String, String> {
    if !url.to_ascii_lowercase().starts_with("https://") {
        return Err("a list URL must use https".into());
    }
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::custom(|a| {
            if a.url().scheme() != "https" {
                a.error("the list download was redirected off https")
            } else if a.previous().len() >= 5 {
                a.error("too many redirects")
            } else {
                a.follow()
            }
        }))
        .build()
        .map_err(|e| e.to_string())?;
    let mut response = client.get(url).send().await.map_err(|e| e.to_string())?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(format!("download: HTTP {}", response.status().as_u16()));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if bytes.len() + chunk.len() > MAX_BYTES {
            return Err("the list is larger than any real one".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests;
