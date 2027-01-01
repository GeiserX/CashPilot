//! The addresses the window may ask the system browser to open.
//!
//! The page names an address, and Rust opens only one it knows: an address the page
//! made up could carry data out. No provider link stands here. Those come from the
//! service record that Rust sends to the screens.

use crate::i18n;
use url::Url;

/// Opened letter by letter: the dashboards three services have on this computer, the two
/// ways to support the project, Microsoft's Windows download and our source code.
const EXACT: &[&str] = &[
    "http://localhost:9980",
    "http://localhost:14002",
    "http://localhost:1633",
    "https://github.com/sponsors/GeiserX",
    "https://www.buymeacoffee.com/geiser",
    "https://www.microsoft.com/software-download/windows11",
    "https://github.com/GeiserX/CashPilot",
    "https://github.com/GeiserX/CashPilot-Club",
];

/// Our own pages: every address under one of these.
const OURS: &[&str] = &[
    "https://geiserx.github.io/CashPilot/",
    "https://geiserx.github.io/CashPilot-Club/",
    "https://github.com/GeiserX/CashPilot/",
    "https://github.com/GeiserX/CashPilot-Club/",
];

/// Whether `url` is a fixed link or under one of our own pages. The parser must give the
/// address back unchanged, so `..`, an upper-case host or a hidden character is no match.
fn known(url: &str) -> bool {
    EXACT.contains(&url)
        || (OURS.iter().any(|start| url.starts_with(start))
            && !url.contains('\\')
            && !url.to_ascii_lowercase().contains("%2e")
            && Url::parse(url).is_ok_and(|parsed| parsed.as_str() == url))
}

/// Whether the page may ask for `url` at all: https, a host and no user name. The screens
/// have the same rule (`mayOpen` in bridge/app.ts), and one table tests both.
fn may_ask(url: &str) -> bool {
    url.starts_with("https://")
        && !url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\' || c == '\u{feff}')
        && Url::parse(url).is_ok_and(|parsed| {
            parsed.has_host() && parsed.username().is_empty() && parsed.password().is_none()
        })
}

/// `Ok` when `open_link` may open `url`. `also` holds the links that other parts of Rust
/// sent to the screens. The error is the text for the user.
pub fn check_link(locale: &str, url: &str, also: &[String]) -> Result<(), String> {
    if known(url) {
        return Ok(());
    }
    if may_ask(url) && also.iter().any(|link| link == url) {
        return Ok(());
    }
    Err(i18n::t(locale, "go.app.link.refused", &[]))
}

/// The saved server address as `open_my_server` opens it: http or https, with a host and
/// without a user name or password.
pub fn server_link(locale: &str, saved: &str) -> Result<String, String> {
    let saved = saved.trim();
    if saved.is_empty() {
        return Err(i18n::t(locale, "go.app.link.noServer", &[]));
    }
    let refused = || i18n::t(locale, "go.app.link.server", &[]);
    let parsed = Url::parse(saved).map_err(|_| refused())?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.has_host()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(refused());
    }
    Ok(parsed.into())
}

/// A saved address as the window may see it: without the user name and password an older
/// version accepted, also when the address is broken or has the `@` in code. When it is not
/// clear, less is shown. An address without them comes back letter by letter.
///
/// The screen sends this text back with every save, so an address that works is never shown
/// as nothing: that would mean that the user removed it.
pub fn shown_address(saved: &str) -> String {
    let address = address_without_login(saved);
    let text = address.trim();
    match Url::parse(text) {
        Ok(url) if url.has_host() => match url.host_str() {
            _ if !may_have_at_sign(text) => address,
            // `https://name:12/34@host` is a server "name" to the parser, and the rest of
            // the password is its path.
            Some(host) if !host.contains('%') => format!("{}://{host}", url.scheme()),
            _ => String::new(),
        },
        // Only a name, as in `host` or `host:8080/path`.
        _ if !text.contains("//")
            && !may_have_at_sign(text)
            && Url::parse(&format!("https://{text}")).is_ok() =>
        {
            address
        }
        _ => String::new(),
    }
}

/// Whether there is an `@` in `text`, also in code: `%40`, `%2540` when coded twice, and one
/// more `25` for each time after that. Every character is looked at once.
fn may_have_at_sign(text: &str) -> bool {
    let coded = |code: &str| code.trim_start_matches("25").starts_with("40");
    text.contains('@') || text.split('%').skip(1).any(coded)
}

/// A saved address to connect to, without its user name and password. The rest stays as it
/// is, so only [`shown_address`] is for the user.
pub fn address_without_login(saved: &str) -> String {
    match Url::parse(saved.trim()) {
        Ok(url) if url.has_host() && url.username().is_empty() && url.password().is_none() => {
            saved.to_owned()
        }
        Ok(mut url) if url.has_host() => {
            if url.set_username("").is_err() || url.set_password(None).is_err() {
                return String::new();
            }
            url.as_str().trim_end_matches('/').to_owned()
        }
        // Not an address. With an @ in it, it could still hold a password.
        _ if saved.contains('@') => String::new(),
        _ => saved.to_owned(),
    }
}
