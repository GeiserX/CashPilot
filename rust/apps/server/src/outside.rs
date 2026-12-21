//! The only upstream boundary used by the interactive routes.
pub use crate::ip_checks::Settings;
use async_trait::async_trait;
use cashpilot_collectors_live::{ClaimOutcome, EndpointOverrides, HttpClient, providers};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};
type Config = BTreeMap<String, String>;

#[derive(Debug)]
pub enum Failure {
    Unavailable,
    RateLimited(i64),
}
#[async_trait]
pub trait Client: Send + Sync {
    async fn reward(
        &self,
        slug: &str,
        config: &Config,
        check: bool,
    ) -> Result<ClaimOutcome, Failure>;
    async fn nodes(&self, slug: &str, config: &Config) -> Result<Vec<Value>, Failure>;
    async fn download(&self, url: &str) -> Result<Vec<u8>, Failure>;
    async fn lookup(&self, id: &str, ip: &str, key: &str) -> Result<Value, Failure>;
}
#[derive(Default)]
pub struct Live;
#[async_trait]
impl Client for Live {
    async fn reward(
        &self,
        slug: &str,
        config: &Config,
        check: bool,
    ) -> Result<ClaimOutcome, Failure> {
        let adapter = providers::claim_adapter(slug, config).ok_or(Failure::Unavailable)?;
        let http = HttpClient::new(Duration::from_secs(30));
        let endpoints = EndpointOverrides::new();
        Ok(if check {
            adapter.status(&http, &endpoints).await
        } else {
            adapter.claim(&http, &endpoints).await
        })
    }
    async fn nodes(&self, slug: &str, config: &Config) -> Result<Vec<Value>, Failure> {
        providers::per_node(
            slug,
            config,
            &HttpClient::new(Duration::from_secs(30)),
            &EndpointOverrides::new(),
        )
        .await
        .ok_or(Failure::Unavailable)
    }
    async fn download(&self, url: &str) -> Result<Vec<u8>, Failure> {
        let secure = url.to_ascii_lowercase().starts_with("https:");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .redirect(reqwest::redirect::Policy::custom(move |a| {
                if a.previous().len() >= 20 || secure && a.url().scheme() != "https" {
                    a.stop()
                } else {
                    a.follow()
                }
            }))
            .build()
            .map_err(|_| Failure::Unavailable)?;
        let mut resp = client
            .get(url)
            .send()
            .await
            .map_err(|_| Failure::Unavailable)?;
        if !resp.status().is_success() {
            return Err(Failure::Unavailable);
        }
        let mut buf = vec![];
        while let Some(chunk) = resp.chunk().await.map_err(|_| Failure::Unavailable)? {
            if buf.len() + chunk.len() > 64 * 1024 * 1024 {
                return Err(Failure::Unavailable);
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(buf)
    }
    async fn lookup(&self, id: &str, ip: &str, key: &str) -> Result<Value, Failure> {
        let http = HttpClient::new(Duration::from_secs(if id == "custom_url" { 3 } else { 5 }));
        let escaped: String = url::form_urlencoded::byte_serialize(ip.as_bytes()).collect();
        let response = match id {
            "proxycheck" => {
                let mut url = format!("https://proxycheck.io/v3/{escaped}");
                if !key.is_empty() {
                    url.push('?');
                    url.push_str(
                        &url::form_urlencoded::Serializer::new(String::new())
                            .append_pair("key", key)
                            .finish(),
                    );
                }
                http.get(&url, &[], None, false).await
            }
            "ipapi_is" => {
                http.post_json(
                    "https://api.ipapi.is",
                    &[],
                    &json!({"q":ip,"key":key}),
                    None,
                )
                .await
            }
            "abuseipdb" => {
                http.get(
                    &format!(
                        "https://api.abuseipdb.com/api/v2/check?ipAddress={escaped}&maxAgeInDays=90"
                    ),
                    &[("Key", key), ("Accept", "application/json")],
                    None,
                    false,
                )
                .await
            }
            "custom_url" => {
                let url = key.replace("{ip}", &escaped);
                if !url::Url::parse(&url).is_ok_and(|u| u.scheme() == "https" && u.host().is_some())
                {
                    return Err(Failure::Unavailable);
                }
                http.get(&url, &[], None, false).await
            }
            _ => return Err(Failure::Unavailable),
        }
        .map_err(|_| Failure::Unavailable)?;
        if response.status == 429 {
            let now = Utc::now().timestamp();
            let raw = response.header("retry-after").unwrap_or_default().trim();
            let seconds = raw
                .parse::<u64>()
                .ok()
                .map(|s| s.min(86400) as i64)
                .or_else(|| {
                    DateTime::parse_from_rfc2822(raw)
                        .ok()
                        .map(|d| d.timestamp() - now)
                })
                .unwrap_or_else(|| 86400 - now.rem_euclid(86400));
            return Err(Failure::RateLimited(seconds.clamp(60, 86400)));
        }
        if !(200..300).contains(&response.status) {
            return Err(Failure::Unavailable);
        }
        Ok(response.json())
    }
}
