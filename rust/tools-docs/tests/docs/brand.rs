//! The mark is the same drawing everywhere: the black jet of the banner on the same sun.
use cashpilot_tools_docs::{re, read, site};

const BANNER: &str = "docs/images/banner.svg";
const LOGO: &str = "docs/images/logo.svg";
/// The pages hold the drawing itself, so that a header needs no extra request.
const MARKS: [&str; 7] = [
    "app/static/favicon.svg",
    "docs/images/icon.svg",
    LOGO,
    "app/templates/auth.html",
    "app/templates/base.html",
    "app/templates/onboarding.html",
    "rust/apps/desktop/frontend/src/app/shell.ts",
];

/// The five parts of the jet in the banner.
fn jet() -> Vec<String> {
    let banner = read(BANNER);
    let group = re(r#"(?s)<g\b[^>]*\bid="plane"[^>]*>(.*?)</g>"#);
    let group = &group.captures(&banner).expect("the plane of the banner")[1];
    let parts: Vec<_> = re(r#"\bd="([^"]+)""#)
        .captures_iter(group)
        .map(|path| path[1].to_owned())
        .collect();
    assert_eq!(parts.len(), 5);
    parts
}

fn mark_problems(text: &str, jet: &[String], banner: bool) -> Vec<&'static str> {
    let pairs = |pattern: &str, text: &str| -> Vec<(String, String)> {
        re(pattern)
            .captures_iter(text)
            .map(|found| (found[1].to_owned(), found[2].to_owned()))
            .collect()
    };
    let is = |found: Vec<(String, String)>, wanted: &[(&str, &str)]| {
        found
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .eq(wanted.iter().copied())
    };
    // A plane that lets light through turns brown on the orange.
    let solid = re(r#"<g\b([^>]*)>\s*<path d="M37,1\.2 "#)
        .captures(text)
        .is_some_and(|group| {
            group[1].contains(r##"fill="#0a0608""##) && group[1].contains(r#"opacity="1""#)
        });
    let sun = re(r#"(?s)<linearGradient id="(?:cpSun|sun)".*?</linearGradient>"#);
    let sun = sun.find(text).map_or("", |found| found.as_str());
    let stops = pairs(r#"offset="([^"]+)" stop-color="([^"]+)""#, sun);
    let bands = pairs(
        r##"<rect x="16" y="(\d+)" width="224" height="(\d+)" fill="#000"/>"##,
        text,
    );
    // One jet on each sun: the start page draws several.
    let suns = text.matches(r#"mask="url(#cpBands)""#).count()
        + text.matches(r#"clip-path="url(#sun-clip)""#).count();
    let one_jet_each = suns > 0 && jet.iter().all(|part| text.matches(part).count() == suns);
    let old = text.contains("M0,-46") || text.contains("M0,-25");
    [
        (!solid, "the plane is not solid black"),
        (
            !is(
                stops,
                &[
                    ("0%", "#FFD54F"),
                    ("40%", "#FF9800"),
                    ("72%", "#E91E63"),
                    ("100%", "#AB47BC"),
                ],
            ),
            "the colours of the sun",
        ),
        (
            !is(bands, &[("150", "10"), ("172", "13"), ("197", "16")]),
            "the bands of the sun",
        ),
        (
            !banner && (!one_jet_each || old),
            "not the jet of the banner",
        ),
    ]
    .into_iter()
    .filter_map(|(wrong, what)| wrong.then_some(what))
    .collect()
}

#[test]
fn every_mark_is_the_drawing_of_the_banner() {
    let jet = jet();
    assert_eq!(mark_problems(&read(BANNER), &jet, true), [""; 0]);
    for mark in MARKS {
        assert_eq!(mark_problems(&read(mark), &jet, false), [""; 0], "{mark}");
    }
    let broken = read(LOGO)
        .replace("#0a0608", "#FFFFFF")
        .replace("#FFD54F", "#FFD550")
        .replace(r#"y="172""#, r#"y="171""#)
        .replace(&jet[0], "M0,-46");
    assert_eq!(mark_problems(&broken, &jet, false).len(), 4);
}

/// The icon of a tab has a plate, because the tab may be light. The header is dark already.
#[test]
fn only_the_icon_has_a_plate() {
    let icon = read("docs/images/icon.svg");
    assert!(icon.contains(r#"rx="56""#) && icon.contains(r##"fill="#0d0025""##));
    assert!(!read(LOGO).contains("rx="));
}

#[test]
fn the_name_in_the_header_has_the_pink_of_the_banner() {
    let (css, banner) = (read("docs/stylesheets/theme.css"), read(BANNER));
    for colour in ["#f43f5e", "#fb7185"] {
        assert!(css.contains(colour) && banner.contains(colour), "{colour}");
    }
    for rule in [
        // Without these two the gradient fills the box behind the letters.
        "background-clip: text",
        "color: transparent",
        ".md-header__button.md-logo",
        ".md-header__title",
        ".md-header__topic:first-child .md-ellipsis",
    ] {
        assert!(css.contains(rule), "{rule}");
    }
    // The title of the page takes this place while the reader scrolls. It keeps its colour.
    assert!(!re(r"(?m)^\.md-header__topic \.md-ellipsis").is_match(&css));
}

#[test]
fn the_site_loads_these_files() {
    let site = site();
    assert_eq!(site["theme"]["logo"].as_str(), Some("images/logo.svg"));
    assert_eq!(site["theme"]["favicon"].as_str(), Some("images/icon.svg"));
    let css = site["extra_css"].as_array().expect("extra_css");
    assert!(
        css.iter()
            .any(|file| file.as_str() == Some("stylesheets/theme.css"))
    );
}
