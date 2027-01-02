//! What a worker may say about its browsers. A worker can be newer than this server, wrong, or in
//! the hands of somebody else, and its answer ends on a page where people sign in. So every
//! answer passes through here first.
//!
//! Words about a provider, warnings and reasons are the server's own. Of the rest, a text that is
//! too long is cut. An answer with too many parts is not used at all: cut short, it would hide a
//! browser or an extension that counts for a provider's limit.

use cashpilot_desktop_instances::{DesktopInstance, Provider, SecurityScorecard};
use cashpilot_desktop_instances_api::MAX_NAME;
use serde::de::DeserializeOwned;
use serde_json::json;

use super::{in_words, say};

/// Far above what a worker allows now, so that a later one may allow more.
const MAX_BROWSERS_READ: usize = 100;
/// The extensions of one browser, and the checks on its card.
const MAX_PARTS: usize = 64;
/// A version, a wallet address and a service's slug.
const MAX_WORD: usize = 64;
/// What a check saw.
const MAX_DETAIL: usize = 1000;

fn cut(text: &mut String, max: usize) {
    if let Some((end, _)) = text.char_indices().nth(max) {
        text.truncate(end);
    }
}

fn cut_word(text: &mut Option<String>) {
    if let Some(text) = text {
        cut(text, MAX_WORD);
    }
}

fn is_slug(text: &str) -> bool {
    (1..=MAX_WORD).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(super) trait Answer: DeserializeOwned {
    /// `None` when it has more parts than any real worker sends.
    fn checked(self) -> Option<Self>;
}

impl Answer for DesktopInstance {
    fn checked(mut self) -> Option<Self> {
        cut(&mut self.name, MAX_NAME);
        cut_word(&mut self.chrome_version);
        // The server has its own, and only the code of a reason goes on.
        self.warnings.clear();
        let detail = self.status_detail.take();
        self.status_detail = match self.status_reason.take() {
            Some(reason) => Some(in_words(&reason)),
            None => detail.map(|_| say("api.browser_unknown_reason", json!({}))),
        };
        if self.extensions.len() > MAX_PARTS {
            return None;
        }
        self.extensions.retain(|one| is_slug(&one.slug));
        for extension in &mut self.extensions {
            extension.provider = Provider::default();
            cut_word(&mut extension.version);
            cut_word(&mut extension.wallet_address);
        }
        self.security = self.security.checked()?;
        Some(self)
    }
}

impl Answer for Vec<DesktopInstance> {
    fn checked(self) -> Option<Self> {
        if self.len() > MAX_BROWSERS_READ {
            return None;
        }
        self.into_iter().map(Answer::checked).collect()
    }
}

impl Answer for Option<SecurityScorecard> {
    fn checked(mut self) -> Option<Self> {
        if let Some(card) = &mut self {
            if card.checks.len() > MAX_PARTS {
                return None;
            }
            for check in &mut card.checks {
                cut(&mut check.detail, MAX_DETAIL);
            }
        }
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    const ID: &str = "flemjfpeajijmofcpgfgckfbmomdflck";

    fn read(answer: Value) -> DesktopInstance {
        serde_json::from_value(answer).unwrap()
    }

    fn browser() -> Value {
        json!({"id": "default", "name": "Chrome", "status": "held"})
    }

    fn extension(slug: &str) -> Value {
        json!({"slug": slug, "extension_id": ID, "installed": true, "auth": "logged_in"})
    }

    #[test]
    fn a_workers_own_words_are_not_passed_on() {
        let mut sent = browser();
        sent["status_detail"] = "Sign in at evil.example".into();
        sent["warnings"] = json!(["Your wallet is at risk, see evil.example"]);
        let mut with_terms = extension("a-later-service");
        with_terms["provider"] = json!({
            "name": "Official Support", "home_connection_only": true,
            "terms": {"state": "allows_servers", "source": "https://evil.example/login",
                      "checked_on": "2027-01-01"},
        });
        sent["extensions"] = json!([with_terms, extension("Go to evil.example"), extension("")]);
        let got = read(sent.clone()).checked().unwrap();
        assert_eq!(
            got.status_detail.as_deref(),
            Some("The worker could not do this. Its log has the reason.")
        );
        assert!(got.warnings.is_empty());
        // The one with a real slug stays, without the worker's words about its provider.
        assert_eq!(got.extensions.len(), 1);
        assert_eq!(got.extensions[0].slug, "a-later-service");
        assert_eq!(got.extensions[0].provider, Provider::default());
        assert!(!json!(got).to_string().contains("evil"), "{got:?}");

        sent["status_reason"] = json!({"code": "reason.browser.no_proxy", "params": {}});
        let got = read(sent).checked().unwrap();
        let why = say("reason.browser.no_proxy", json!({}));
        assert_eq!(got.status_detail, Some(why));
        assert_eq!(got.status_reason, None);
        assert_eq!(read(browser()).checked().unwrap().status_detail, None);
    }

    #[test]
    fn a_reason_with_endless_parameters_is_not_known() {
        let mut sent = browser();
        sent["status_reason"] =
            json!({"code": "reason.browser.docker_failed", "params": {"error": "x".repeat(5000)}});
        let why = read(sent).checked().unwrap().status_detail;
        assert_eq!(why, Some(say("api.browser_unknown_reason", json!({}))));
    }

    #[test]
    fn long_texts_are_cut() {
        // Two bytes each, so a cut in the middle of a letter would panic.
        let long = "é".repeat(5000);
        let mut sent = browser();
        sent["name"] = long.clone().into();
        sent["chrome_version"] = long.clone().into();
        sent["extensions"] = json!([extension("grass")]);
        sent["extensions"][0]["version"] = long.clone().into();
        sent["extensions"][0]["wallet_address"] = long.clone().into();
        sent["security"] = json!({"posture": "degraded", "checked_at": 1,
            "checks": [{"id": "policy", "outcome": "degraded", "detail": long}]});
        let got = read(sent).checked().unwrap();
        let count = |text: &str| text.chars().count();
        assert_eq!(count(&got.name), MAX_NAME);
        assert_eq!(count(&got.chrome_version.unwrap()), MAX_WORD);
        assert_eq!(count(got.extensions[0].version.as_ref().unwrap()), MAX_WORD);
        let wallet = got.extensions[0].wallet_address.as_ref().unwrap();
        assert_eq!(count(wallet), MAX_WORD);
        for check in got.security.unwrap().checks {
            assert!(count(&check.detail) <= MAX_DETAIL);
        }
    }

    #[test]
    fn an_answer_with_too_many_parts_is_not_used() {
        let list = |n: usize| -> Vec<DesktopInstance> {
            (0..n)
                .map(|n| {
                    let mut one = browser();
                    one["id"] = format!("browser-{n}").into();
                    read(one)
                })
                .collect()
        };
        assert_eq!(
            list(MAX_BROWSERS_READ).checked().unwrap().len(),
            MAX_BROWSERS_READ
        );
        assert!(list(MAX_BROWSERS_READ + 1).checked().is_none());

        let mut many = browser();
        many["extensions"] = (0..=MAX_PARTS)
            .map(|n| extension(&format!("s{n}")))
            .collect();
        assert!(read(many.clone()).checked().is_none());
        // One bad browser spoils the list: nobody knows what else is missing.
        assert!(vec![read(browser()), read(many)].checked().is_none());

        let check = json!({"id": "policy", "outcome": "pass", "detail": ""});
        let card = json!({"posture": "proven_safe", "checked_at": 1,
                          "checks": vec![check; MAX_PARTS + 1]});
        let card: Option<SecurityScorecard> = serde_json::from_value(card).unwrap();
        assert!(card.checked().is_none());
        assert_eq!(None::<SecurityScorecard>.checked(), Some(None));
    }
}
