//! The rule URL ownership check: a shared country second level such as
//! `co.uk` is a public suffix, so it matches no site; and a rule URL must sit
//! on a service host or below it, so `unrelated.github.io` is not `service.github.io`.

use cashpilot_desktop_obligations::registrable_domain;

#[test]
fn a_site_is_its_last_two_labels() {
    assert_eq!(
        registrable_domain("https://www.example.com/payouts"),
        "example.com"
    );
    assert_eq!(registrable_domain("https://app.Example.IO."), "example.io");
    assert_eq!(registrable_domain("http://example.com"), "");
    assert_eq!(registrable_domain("https://localhost"), "");
}

#[test]
fn a_shared_country_second_level_matches_nothing() {
    for url in [
        "https://service.co.uk/cash",
        "https://unrelated.co.uk/",
        "https://shop.com.au/",
        "https://x.org.br/",
    ] {
        assert_eq!(registrable_domain(url), "", "{url}");
    }
    // A two-letter country code on its own is still a site.
    assert_eq!(registrable_domain("https://example.de/"), "example.de");
    assert_eq!(registrable_domain("https://pay.service.co/"), "service.co");
}

#[test]
fn a_rule_url_must_be_on_the_site_host_or_below_it() {
    use cashpilot_desktop_obligations::owns_rule_url;
    // Two people's pages under one hosting suffix are not the same site.
    assert!(!owns_rule_url(
        "https://unrelated.github.io/pay",
        &["https://service.github.io/"]
    ));
    assert!(!owns_rule_url(
        "https://unrelated.co.uk/pay",
        &["https://service.co.uk/"]
    ));
    // The site's own host and its subdomains belong to it.
    assert!(owns_rule_url(
        "https://www.example.com/payouts",
        &["https://example.com/"]
    ));
    assert!(owns_rule_url(
        "https://Example.com./payouts",
        &["", "https://example.com"]
    ));
    assert!(owns_rule_url(
        "https://app.service.github.io/pay",
        &["https://service.github.io/"]
    ));
    // A look-alike host that only ends with the same letters is not below it.
    assert!(!owns_rule_url(
        "https://badexample.com/",
        &["https://example.com/"]
    ));
    // Plain http on either side never counts.
    assert!(!owns_rule_url(
        "http://www.example.com/",
        &["https://example.com/"]
    ));
    assert!(!owns_rule_url(
        "https://www.example.com/",
        &["http://example.com/"]
    ));
}
