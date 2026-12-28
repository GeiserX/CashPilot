//! E13: node reads. Go `node_read.go` and `internal/noderead` at `9aeb83bc`.
//!
//! The command comes from the catalog's `collector.node_read`, never from a
//! request, and only the matched groups leave this module. Running it inside a
//! container is the container engine's, behind [`ExecRunner`]; a natively run
//! Mysterium node is read over its TequilAPI here.

use crate::EarningsApp;
use crate::catalog::NodeReadSpec;
use crate::exchange::RateSource;
use cashpilot_collectors_live::HttpClient;
use cashpilot_desktop_app::BoxFuture;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

/// Go `ReadTimeout`.
pub const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Go `ErrNotDeclared`.
pub const ERR_NOT_DECLARED: &str = "the catalog declares no node_read for this service";
/// Go `MysteriumTequilAPI`.
pub const MYSTERIUM_TEQUILAPI: &str = "http://127.0.0.1:4050";
/// Go `maxTequilAPIBody`.
pub const MAX_TEQUILAPI_BODY: usize = 1 << 20;
/// How long the node has for each answer.
const NODE_TIMEOUT: Duration = Duration::from_secs(5);
/// Go `runtime.NativeRuntimeKind`.
pub const NATIVE_RUNTIME: &str = "native";

/// Go `noderead.Reader`.
#[derive(Debug, Clone)]
pub struct Reader {
    pub command: Vec<String>,
    node: Regex,
    balance: Regex,
    lifetime: Regex,
    settled: Option<(Regex, Regex)>,
}

/// Go `noderead.Reading`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reading {
    pub instance: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node: String,
    pub balance: f64,
    pub lifetime: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_net: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_fees: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

impl Reading {
    /// Go `Reading.OK`.
    pub fn ok(&self) -> bool {
        self.error.is_empty() && !self.node.is_empty()
    }
}

/// Go `noderead.Output`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    pub instance: i64,
    pub text: String,
    pub exit_code: i32,
    /// Set when the command could not be run at all.
    pub err: Option<String>,
}

/// Go `noderead.Runner`: run a command in every running container of a service.
pub trait ExecRunner: Send + Sync {
    fn exec_running<'a>(
        &'a self,
        slug: &'a str,
        cmd: &'a [String],
        timeout: Duration,
    ) -> BoxFuture<'a, Result<Vec<Output>, String>>;
}

fn amount(text: &str) -> Option<f64> {
    let v: f64 = text.parse().ok()?;
    (v.is_finite() && v >= 0.0).then_some(v)
}

/// Go `Compile`.
pub fn compile(spec: Option<&NodeReadSpec>) -> Option<Reader> {
    let spec = spec?;
    if spec.command.is_empty() {
        return None;
    }
    let need = |p: &str| -> Option<Regex> {
        if p.is_empty() {
            return None;
        }
        let re = Regex::new(p).ok()?;
        (re.captures_len() > 1).then_some(re)
    };
    let (node, balance, lifetime) = (
        need(&spec.node)?,
        need(&spec.balance)?,
        need(&spec.lifetime)?,
    );
    let settled = match (
        Regex::new(&spec.settled_net),
        Regex::new(&spec.settled_fees),
    ) {
        (Ok(net), Ok(fees))
            if !spec.settled_net.is_empty()
                && !spec.settled_fees.is_empty()
                && net.captures_len() == 2
                && fees.captures_len() == 2 =>
        {
            Some((net, fees))
        }
        _ => None,
    };
    Some(Reader {
        command: spec.command.clone(),
        node,
        balance,
        lifetime,
        settled,
    })
}

fn sum_all(re: &Regex, text: &str) -> Option<f64> {
    let mut sum = 0.0;
    let mut any = false;
    for caps in re.captures_iter(text) {
        any = true;
        sum += amount(caps.get(1).map_or("", |m| m.as_str()))?;
    }
    any.then_some(sum)
}

impl Reader {
    /// Go `Extract`.
    pub fn extract(&self, output: &str) -> Option<Reading> {
        let mut found: [String; 3] = Default::default();
        for (i, re) in [&self.node, &self.balance, &self.lifetime]
            .iter()
            .enumerate()
        {
            let caps = re.captures(output)?;
            found[i] = caps.get(1).map_or("", |m| m.as_str()).to_owned();
        }
        let balance = amount(&found[1]);
        let lifetime = amount(&found[2]);
        let (Some(balance), Some(lifetime)) = (balance, lifetime) else {
            return None;
        };
        if found[0].is_empty() || lifetime < balance {
            return None;
        }
        let mut out = Reading {
            node: found[0].clone(),
            balance,
            lifetime,
            ..Default::default()
        };
        if let Some((net, fees)) = &self.settled
            && let (Some(n), Some(f)) = (sum_all(net, output), sum_all(fees, output))
        {
            out.settled_net = Some(n);
            out.settled_fees = Some(f);
        }
        Some(out)
    }

    /// Go `Reader.reading`.
    pub fn reading(&self, o: &Output) -> Reading {
        let mut reading = Reading {
            instance: o.instance,
            ..Default::default()
        };
        if let Some(err) = &o.err {
            reading.error = format!("read failed: {err}");
        } else if o.exit_code != 0 {
            reading.error = format!("the read command exited with {}", o.exit_code);
        } else {
            match self.extract(&o.text) {
                None => reading.error = "no figures in the node's answer".to_owned(),
                Some(mut figures) => {
                    figures.instance = o.instance;
                    reading = figures;
                }
            }
        }
        reading
    }
}

/// Go `ReadAll`.
pub async fn read_all(
    run: &dyn ExecRunner,
    slug: &str,
    r: &Reader,
) -> Result<Vec<Reading>, String> {
    let outputs = run.exec_running(slug, &r.command, READ_TIMEOUT).await?;
    Ok(outputs.iter().map(|o| r.reading(o)).collect())
}

/// Reads the figures of the node on this computer, without a proxy.
pub struct LocalHttp(HttpClient);

impl Default for LocalHttp {
    fn default() -> Self {
        Self(HttpClient::new(NODE_TIMEOUT))
    }
}

impl RateSource for LocalHttp {
    fn get(&self, url: String) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
        self.get_capped(url, MAX_TEQUILAPI_BODY + 1)
    }

    fn get_capped(&self, url: String, cap: usize) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
        Box::pin(async move {
            let client = self.0.clone().with_max_body(cap);
            let here = IpAddr::V4(Ipv4Addr::LOCALHOST);
            let resp = client.get_pinned(&url, &[], here).await;
            let resp = resp.map_err(|e| e.to_string())?;
            Ok((resp.status, resp.body.to_vec()))
        })
    }
}

async fn tequilapi_get(http: &dyn RateSource, url: String) -> Result<String, String> {
    // Go `tequilapi.go:67`: read at most one byte past the limit while the body
    // streams, so an oversized answer is refused without buffering all of it.
    let (status, body) =
        tokio::time::timeout(NODE_TIMEOUT, http.get_capped(url, MAX_TEQUILAPI_BODY + 1))
            .await
            .map_err(|_| "TequilAPI request timed out".to_owned())??;
    if !(200..=299).contains(&status) {
        return Err(format!("TequilAPI answered {status}"));
    }
    if body.len() > MAX_TEQUILAPI_BODY {
        return Err(format!("TequilAPI answer over {MAX_TEQUILAPI_BODY} bytes"));
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Go `TequilAPIOutput`: the text Mysterium's `node_read` command prints.
pub async fn tequilapi_output(http: &dyn RateSource, base: &str) -> Result<String, String> {
    let ids = tequilapi_get(http, format!("{base}/identities")).await?;
    let re = Regex::new("0x[0-9a-fA-F]{40}").expect("valid regex");
    let Some(id) = re.find(&ids).map(|m| m.as_str().to_owned()) else {
        return Err("the node has no identity yet".to_owned());
    };
    let mut out = tequilapi_get(http, format!("{base}/identities/{id}")).await?;
    if let Ok(history) = tequilapi_get(
        http,
        format!("{base}/transactor/settle/history?page_size=1000"),
    )
    .await
    {
        out.push('\n');
        out.push_str(&history);
    }
    Ok(out)
}

/// Go `ReadNative`: one reading for the one native process.
pub async fn read_native(http: &dyn RateSource, base: &str, r: &Reader) -> Vec<Reading> {
    let mut out = Output {
        instance: 1,
        ..Default::default()
    };
    match tequilapi_output(http, base).await {
        Ok(text) => out.text = text,
        Err(e) => out.err = Some(e),
    }
    vec![r.reading(&out)]
}

/// What a node read needs from other lanes.
pub struct NodeReadDeps {
    pub runner: Arc<dyn ExecRunner>,
    /// The loopback HTTP client for a native node's TequilAPI.
    pub local_http: Arc<dyn RateSource>,
    /// Where the node of this computer gives its figures. The product has [`MYSTERIUM_TEQUILAPI`].
    pub node_url: String,
}

impl EarningsApp {
    /// E13: Go `readNodes` (`node_read.go:19-41`).
    pub async fn read_nodes(
        &self,
        deps: &NodeReadDeps,
        slug: &str,
    ) -> Result<Vec<Reading>, String> {
        let Some(svc) = self.catalog.get(slug) else {
            return Err(ERR_NOT_DECLARED.to_owned());
        };
        let Some(reader) = compile(svc.node_read.as_ref()) else {
            return Err(ERR_NOT_DECLARED.to_owned());
        };
        let runtime: Option<String> = self
            .app
            .with_store(|s| {
                s.connection()
                    .query_row(
                        "SELECT runtime FROM deployments WHERE slug = ?1",
                        [slug],
                        |r| r.get(0),
                    )
                    .ok()
            })
            .ok()
            .flatten();
        if runtime.as_deref() == Some(NATIVE_RUNTIME) {
            if slug != "mysterium" {
                return Err(self.t("go.app.node.nativeUnreadable", &[("slug", slug)]));
            }
            return Ok(read_native(deps.local_http.as_ref(), &deps.node_url, &reader).await);
        }
        read_all(deps.runner.as_ref(), slug, &reader).await
    }
}
