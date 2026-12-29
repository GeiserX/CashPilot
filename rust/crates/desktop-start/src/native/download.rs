//! The download of a program. The engine checks what came, and this keeps the way there safe.

use cashpilot_desktop_app::BoxFuture;
use cashpilot_desktop_fleet::protocol::http_client_builder;
use cashpilot_desktop_native::native::Downloader;
use reqwest::Url;
use reqwest::redirect::Policy;
use std::time::Duration;

/// Go's limit for a whole download.
const LIMIT: Duration = Duration::from_secs(10 * 60);
const CONNECT_LIMIT: Duration = Duration::from_secs(30);
const MAX_REDIRECTS: usize = 10;

/// Asks an address only when `allowed` says so, and each address that it is sent on to.
pub struct Download {
    client: Result<reqwest::Client, String>,
    allowed: fn(&Url) -> bool,
}

impl Download {
    pub fn product() -> Self {
        Self::with(|url| url.scheme() == "https")
    }

    pub fn with(allowed: fn(&Url) -> bool) -> Self {
        let each = Policy::custom(move |next| {
            if next.previous().len() > MAX_REDIRECTS {
                next.error("the download was sent on too many times")
            } else if !allowed(next.url()) {
                next.error("the download was sent on to an address without HTTPS")
            } else {
                next.follow()
            }
        });
        let client = http_client_builder()
            .redirect(each)
            .connect_timeout(CONNECT_LIMIT)
            .timeout(LIMIT)
            .build();
        Self {
            client: client.map_err(|e| e.to_string()),
            allowed,
        }
    }

    async fn read(&self, url: &str, max: u64) -> Result<(u16, Vec<u8>), String> {
        let at = Url::parse(url).map_err(|e| format!("{url:?}: {e}"))?;
        if !(self.allowed)(&at) {
            return Err(format!("refusing the address {url:?} without HTTPS"));
        }
        let client = self.client.as_ref().map_err(Clone::clone)?;
        let mut answer = client.get(at).send().await.map_err(with_causes)?;
        let status = answer.status().as_u16();
        let mut body = Vec::new();
        // One byte more than allowed is enough to know that it is too much.
        let most = usize::try_from(max.saturating_add(1)).unwrap_or(usize::MAX);
        while body.len() < most
            && let Some(part) = answer.chunk().await.map_err(with_causes)?
        {
            let room = most - body.len();
            body.extend_from_slice(&part[..part.len().min(room)]);
        }
        Ok((status, body))
    }
}

/// The text of `reqwest` leaves out why, as "sent on to an address without HTTPS".
fn with_causes(e: reqwest::Error) -> String {
    let mut text = e.to_string();
    let mut cause = std::error::Error::source(&e);
    while let Some(why) = cause {
        text.push_str(&format!(": {why}"));
        cause = why.source();
    }
    text
}

impl Downloader for Download {
    fn get<'a>(&'a self, url: &'a str, max: u64) -> BoxFuture<'a, Result<(u16, Vec<u8>), String>> {
        Box::pin(self.read(url, max))
    }
}
