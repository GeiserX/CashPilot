//! The rule URL ownership check: a shared country second level such as
//! `co.uk` is a public suffix, so it matches no site.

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
