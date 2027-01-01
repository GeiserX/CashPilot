//! Which socket proxy a worker talks to, and whether it is new enough for this worker.
//!
//! The in-app update renews the server and the worker, never the proxy. The worker cannot
//! inspect the proxy's container either: the policy hides it. So it reads what the proxy
//! leaves in the folder they share.

/// Written beside `policy.digest` by every proxy from 4.1 on: `<version> <policy digest>`.
/// The digest ties it to the proxy that runs now: a 4.0 proxy started later rewrites only
/// `policy.digest`.
pub const PROXY_VERSION_FILE: &str = "proxy.version";

/// The oldest proxy that is good enough for this worker. Raise it when the worker needs a newer
/// policy, or when the filter program in the proxy image gets a security fix. A proxy below it
/// gets a notice on the dashboard; a proxy that is only some patches behind gets none.
pub const OLDEST_GOOD_PROXY: &str = "4.1.0";

/// The policy and the filter program that [`OLDEST_GOOD_PROXY`] was last decided for. A test
/// fails when either changes: look at [`OLDEST_GOOD_PROXY`] first, then store the new value.
pub const DECIDED_FOR_POLICY: &str = "fd72eb5362d16ee2";
pub const DECIDED_FOR_SOCKGUARD: &str = "3.6.3";

/// What every released 4.0 proxy (4.0.0 to 4.0.7) writes into `policy.digest`.
pub const RELEASED_4_0_DIGEST: &str = "fd72eb5362d16ee2";

/// What the files in the shared folder say about the proxy.
#[derive(Debug, PartialEq, Eq)]
pub enum ProxyFound {
    /// Good enough, or nothing certain is known: a custom policy, a development build.
    NoNotice,
    /// Older than the worker needs. `4.0` when only its policy is known.
    Old(String),
    /// No `policy.digest` at all. 3.x proxies write none, and neither do custom setups.
    NoDigest,
}

/// `X.Y.Z` of a release. Anything else, such as `dev` or `4.1.0-rc1`, is no release.
pub fn release(version: &str) -> Option<(u64, u64, u64)> {
    let version = version.trim();
    let mut parts = version.strip_prefix('v').unwrap_or(version).split('.');
    let mut next = || {
        parts
            .next()
            .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))?
            .parse()
            .ok()
    };
    let found = (next()?, next()?, next()?);
    parts.next().is_none().then_some(found)
}

/// Whether the worker is a release that needs [`OLDEST_GOOD_PROXY`].
pub fn worker_needs_it(worker: &str) -> bool {
    release(worker).is_some_and(|w| Some(w) >= release(OLDEST_GOOD_PROXY))
}

/// Judge the proxy from the content of `policy.digest` and of [`PROXY_VERSION_FILE`].
pub fn judge(digest: Option<&str>, version_file: Option<&str>) -> ProxyFound {
    let Some(digest) = digest.map(str::trim).filter(|d| !d.is_empty()) else {
        return ProxyFound::NoDigest;
    };
    let named = version_file
        .and_then(|f| f.trim().split_once(' '))
        .filter(|(_, of)| *of == digest)
        .map(|(version, _)| version);
    match named {
        Some(version) if release(version).is_some_and(|p| Some(p) < release(OLDEST_GOOD_PROXY)) => {
            ProxyFound::Old(version.to_owned())
        }
        None if digest == RELEASED_4_0_DIGEST => ProxyFound::Old("4.0".to_owned()),
        _ => ProxyFound::NoNotice,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOCKERFILE: &str = include_str!("../../../packaging/docker/Dockerfile.socket-proxy");

    /// Whether the constant still belongs to this policy and this filter program.
    fn decided_for(policy: &str, dockerfile: &str) -> bool {
        let program = dockerfile
            .split_once("codeswhat/sockguard:")
            .and_then(|(_, rest)| rest.split_once('@'))
            .map(|(version, _)| version);
        policy == DECIDED_FOR_POLICY && program == Some(DECIDED_FOR_SOCKGUARD)
    }

    #[test]
    fn the_oldest_good_proxy_was_decided_for_this_policy_and_this_filter_program() {
        assert!(
            decided_for(&crate::digest().unwrap(), DOCKERFILE),
            "The proxy's policy ({}) or its sockguard changed. Does the worker need the new proxy, \
             or does the new sockguard fix a security problem? Then raise OLDEST_GOOD_PROXY to the \
             release that ships it. In both cases store the new values in DECIDED_FOR_POLICY and \
             DECIDED_FOR_SOCKGUARD.",
            crate::digest().unwrap()
        );
    }

    #[test]
    fn a_changed_policy_or_filter_program_is_noticed() {
        let policy = crate::digest().unwrap();
        assert!(!decided_for("0123456789abcdef", DOCKERFILE));
        let newer = DOCKERFILE.replace(
            &format!("codeswhat/sockguard:{DECIDED_FOR_SOCKGUARD}@"),
            "codeswhat/sockguard:99.0.0@",
        );
        assert_ne!(newer, DOCKERFILE);
        assert!(!decided_for(&policy, &newer));
        assert!(!decided_for(&policy, "FROM scratch"));
    }

    #[test]
    fn only_a_proxy_that_is_known_to_be_too_old_is_called_old() {
        let old = |v: &str| ProxyFound::Old(v.to_owned());
        let new = "0123456789abcdef";
        let file = |v: &str, d: &str| format!("{v} {d}\n");
        let judged = |d: &str, f: Option<String>| judge(Some(d), f.as_deref());

        assert_eq!(judged("fd72eb5362d16ee2\n", None), old("4.0"));
        assert_eq!(judged(new, Some(file("4.0.9", new))), old("4.0.9"));
        for good in ["4.1.0", "4.1.7", "4.10.0", "5.0.0", "dev", "4.1.0-rc1"] {
            assert_eq!(
                judged(new, Some(file(good, new))),
                ProxyFound::NoNotice,
                "{good}"
            );
        }
        // The same policy as 4.0, but the proxy says who it is.
        let same = RELEASED_4_0_DIGEST;
        assert_eq!(
            judged(same, Some(file("4.1.0", same))),
            ProxyFound::NoNotice
        );
        assert_eq!(judged(same, Some(file("dev", same))), ProxyFound::NoNotice);
        // Back from 4.1 to 4.0: the file of 4.1 stays, for another policy.
        assert_eq!(judged(same, Some(file("4.1.0", new))), old("4.0"));
        // Custom and unknown policies.
        assert_eq!(
            judged(crate::CUSTOM_POLICY_MARKER, None),
            ProxyFound::NoNotice
        );
        assert_eq!(judged(new, None), ProxyFound::NoNotice);
        assert_eq!(judged(new, Some(file("4.0.9", same))), ProxyFound::NoNotice);
        assert_eq!(judged(new, Some("4.0.9".to_owned())), ProxyFound::NoNotice);
        for none in [None, Some(""), Some(" \n")] {
            assert_eq!(judge(none, None), ProxyFound::NoDigest);
        }
    }

    #[test]
    fn only_a_release_from_the_constant_on_needs_the_new_proxy() {
        for yes in ["4.1.0", "v4.1.0", "4.1.3", "4.10.0", "5.0.0"] {
            assert!(worker_needs_it(yes), "{yes}");
        }
        for no in [
            "4.0.8",
            "3.7.7",
            "dev",
            "latest",
            "",
            "4.1",
            "4.1.0-rc1",
            "4.1.0.1",
            "4.+1.0",
        ] {
            assert!(!worker_needs_it(no), "{no}");
        }
    }
}
