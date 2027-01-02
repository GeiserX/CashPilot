//! The service list of the window, over the catalog that ships.

use cashpilot_catalog::Overlay;
use cashpilot_desktop_services::catalog_view::{
    Build, EnvVar, LOCALES, ServiceView, Shipped, shipped, view,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// `tests/desktop_referrals.json`: the sign-up link and code of every service in the older
/// app. A wanted change edits that file in the same pull request.
fn frozen() -> BTreeMap<String, BTreeMap<String, String>> {
    serde_json::from_str(include_str!("../../../../tests/desktop_referrals.json")).unwrap()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// The build test of the catalog: one entry that is left out is one service less on offer.
#[test]
fn no_entry_that_ships_is_broken() {
    let shipped = shipped();
    assert_eq!(shipped.skipped(), [], "entries of services/ were left out");
    let files = cashpilot_bundled_assets::service_entries().count();
    assert_eq!(shipped.catalog().services().len(), files);
    let offered = shipped.catalog().visible().count();
    assert!(offered > 60, "only {offered} services");
    for locale in LOCALES {
        assert_eq!(shipped.services(locale).len(), offered, "{locale}");
    }
}

#[test]
fn a_broken_entry_is_named_and_the_others_stay() {
    let good = cashpilot_bundled_assets::service_entries().map(|(p, b)| (PathBuf::from(p), b));
    let broken = [
        (PathBuf::from("compute/not-yaml.yml"), &b"slug: ["[..]),
        (
            PathBuf::from("compute/no-name.yml"),
            &b"slug: no-name\n"[..],
        ),
    ];
    let mixed = Shipped::from_entries(good.chain(broken), cashpilot_bundled_assets::ratings_yml());
    let named: Vec<_> = mixed.skipped().iter().map(|(path, _)| path).collect();
    assert_eq!(
        named,
        [
            &PathBuf::from("compute/no-name.yml"),
            &PathBuf::from("compute/not-yaml.yml")
        ]
    );
    assert_eq!(mixed.services("en").len(), shipped().services("en").len());
}

/// Each sign-up link and code, letter by letter, in every language.
#[test]
fn every_referral_link_and_code_is_the_one_of_the_older_app() {
    let frozen = frozen();
    let codes = frozen.values().filter(|f| f.contains_key("code")).count();
    assert_eq!((frozen.len(), codes), (81, 48));
    for locale in LOCALES {
        for service in shipped().services(locale).iter() {
            let slug = text(&service["slug"]);
            let referral = &service["referral"];
            for (key, sent) in [
                ("signup_url", &referral["signupUrl"]),
                ("code", &referral["code"]),
                ("code_entry", &referral["codeEntry"]),
            ] {
                let old = frozen[slug].get(key).map_or("", String::as_str);
                assert_eq!(text(sent), old, "{locale} {slug} {key}");
            }
        }
    }
}

/// Every string of the record that is a whole address.
fn addresses<'a>(value: &'a Value, at: &str, found: &mut Vec<(String, &'a str)>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                addresses(value, &format!("{at}.{key}"), found);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| addresses(v, at, found)),
        Value::String(text) if text.starts_with("http") && !text.contains(' ') => {
            found.push((at.to_owned(), text));
        }
        _ => {}
    }
}

/// A new address field of the record is on the list of links, or named here with a reason.
#[test]
fn every_address_of_the_record_can_be_opened() {
    let links: BTreeSet<&str> = shipped().links().iter().map(String::as_str).collect();
    let mut left = BTreeSet::new();
    for locale in LOCALES {
        for service in shipped().services(locale).iter() {
            let mut found = Vec::new();
            addresses(service, "", &mut found);
            for (at, link) in found {
                if !links.contains(link) {
                    left.insert((at, link.to_owned()));
                }
            }
        }
    }
    let fields: BTreeSet<&str> = left.iter().map(|(at, _)| at.as_str()).collect();
    // A device link has a gap for the id of the device, and the app shows it as text. The
    // default of a setting is text too.
    let known = [
        ".cashout.dashboardUrl",
        ".deviceLink.url",
        ".docker.env.default",
    ];
    assert_eq!(fields, BTreeSet::from(known), "{left:?}");
    // The dashboards on this computer are http and stand on the fixed list.
    for (_, link) in left.iter().filter(|(at, _)| at == known[0]) {
        assert_eq!(
            cashpilot_desktop_app::check_link("en", link, &[]),
            Ok(()),
            "{link}"
        );
    }
}

#[test]
fn a_missing_minimum_is_not_a_minimum_of_zero() {
    let services = shipped().services("en");
    let minimum = |slug: &str| {
        let service = services.iter().find(|s| s["slug"] == slug).unwrap();
        service["cashout"]["minAmount"].clone()
    };
    let catalog = shipped().catalog();
    for service in catalog.visible() {
        let written = &service.data()["cashout"]["min_amount"];
        assert_eq!(
            minimum(service.slug()).as_f64(),
            written.as_f64(),
            "{}",
            service.slug()
        );
    }
    assert!(services.iter().any(|s| s["cashout"]["minAmount"].is_null()));
}

#[test]
fn proxylite_exposes_regional_methods_and_null_minimum() {
    let services = shipped().services("en");
    let proxylite = services
        .iter()
        .find(|s| s["slug"] == "proxylite")
        .expect("proxylite must be present in shipped catalog");
    assert_eq!(
        proxylite["payment"]["methods"],
        serde_json::json!(["sberbank", "phone_top_up", "yoomoney", "belarusian_cards"])
    );
    assert_eq!(
        proxylite["payment"]["minimumPayout"],
        "1,000 coins (10 RUB); Belarusian cards 30,000 coins (300 RUB)"
    );
    assert!(
        proxylite["cashout"]["minAmount"].is_null(),
        "proxylite cashout.minAmount must stay null when minimums vary in coins/RUB, got {}",
        proxylite["cashout"]["minAmount"]
    );
}

/// The field names of an interface of `wails.d.ts`, with those of the interfaces in it.
fn fields_of(types: &str, name: &str, at: &str, out: &mut BTreeSet<String>) {
    let head = format!("\nexport interface {name} {{\n");
    let body = types.split_once(&head).expect(name).1;
    let body = body.split_once("\n}\n").expect(name).0;
    let mut path = vec![at.to_owned()];
    // One name, one bracket or one type at a time, without the comments.
    let mut code = String::new();
    let mut comment = false;
    for line in body.lines().map(str::trim) {
        comment |= line.starts_with("/**");
        if !comment && !line.starts_with("//") {
            code.push_str(line);
            code.push(' ');
        }
        comment &= !line.ends_with("*/");
    }
    for part in code.replace('{', "{;").replace('}', ";};").split(';') {
        let part = part.trim();
        if part.starts_with('}') {
            path.pop();
            continue;
        }
        let Some((field, kind)) = part.split_once(':') else {
            continue;
        };
        let here = format!("{}.{}", path.last().unwrap(), field.trim_end_matches('?'));
        out.insert(here.clone());
        if kind.contains('{') {
            path.push(here);
        } else if let Some(other) = kind
            .split(|c: char| !c.is_ascii_alphanumeric())
            .find(|word| types.contains(&format!("\nexport interface {word} {{\n")))
        {
            fields_of(types, other, &here, out);
        }
    }
}

fn keys(value: &Value, at: &str, out: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                let here = format!("{at}.{key}");
                out.insert(here.clone());
                keys(value, &here, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| keys(v, at, out)),
        _ => {}
    }
}

/// A service without an image runs its own app: the systems it lists decide, and a list that
/// names something else, or nothing, is never an answer.
#[test]
fn a_service_without_an_image_is_judged_by_its_systems() {
    use Build::{No, Unknown, Yes};
    let cases: [(&str, [Build; 3], &[&str]); 8] = [
        ("platforms: [windows]", [No, Yes, No], &["windows"]),
        ("platforms: [linux]", [No, No, Yes], &["linux"]),
        ("platforms: [ios, android]", [No; 3], &["android", "ios"]),
        (
            "platforms: [browser-extension, windows]",
            [Unknown, Yes, Unknown],
            &["windows"],
        ),
        (
            "platforms: [docker, linux]",
            [Unknown, Unknown, Yes],
            &["linux"],
        ),
        ("platforms: [web]", [Unknown; 3], &[]),
        ("platforms: []", [Unknown; 3], &[]),
        ("payout: {}", [Unknown; 3], &[]),
    ];
    let english = Overlay::from_bytes("en", None);
    for (list, wanted, systems) in cases {
        let entry = format!(
            "name: Made Up\nslug: made-up\ncategory: bandwidth\nstatus: active\n\
             website: https://made-up.example\ndescription: A test\n\
             referral:\n  signup_url: \"\"\ndocker:\n  image: \"\"\n{list}\n"
        );
        let path = PathBuf::from("bandwidth/made-up.yml");
        let made = Shipped::from_entries([(path, entry.as_bytes())].into_iter(), None);
        assert_eq!(made.skipped(), [], "{list}");
        let catalog = made.catalog();
        let service = catalog.visible().next().unwrap();
        let on = |system: &str| view(service, &english, "arm64", system).unwrap();
        let got = ["macos", "windows", "linux"].map(|system| on(system).this_computer.build);
        assert_eq!(got, wanted, "{list}");
        assert!(on("macos").manual_only && on("macos").this_computer.builds == systems);
        // A system the catalog has no word for is not known, whatever the list says.
        assert_eq!(on("").this_computer.build, Unknown, "{list}");
    }

    // The shipped record is about the computer the test runs on.
    let sent = shipped().services("en");
    let app = sent.iter().find(|s| s["slug"] == "passiveapp").unwrap();
    let wanted = if cfg!(windows) { "yes" } else { "no" };
    assert_eq!(text(&app["thisComputer"]["build"]), wanted);
}

/// The screens read what Rust sends: the same names, at the same place.
#[test]
fn the_record_has_the_fields_of_the_screens() {
    let types = include_str!("../../../apps/desktop/frontend/src/wails.d.ts").replace('\r', "");
    let mut known = BTreeSet::new();
    fields_of(&types, "Service", "", &mut known);
    assert!(known.contains(".referral.bonus.referee") && known.contains(".docker.env.secret"));
    let mut sent = BTreeSet::new();
    // Every optional part is there, whatever the catalog holds today.
    let mut full = ServiceView {
        mining: Some(Default::default()),
        device_link: Some(Default::default()),
        daily_reward: Some(Default::default()),
        custom: true,
        ..Default::default()
    };
    full.docker.env.push(EnvVar {
        seed_file: Some(Default::default()),
        ..Default::default()
    });
    full.rating_result.caps.push(Default::default());
    full.rating_result.pros.push(Default::default());
    full.rating_result.top_cons.push(Default::default());
    keys(&serde_json::to_value(full).unwrap(), "", &mut sent);
    let not_sent: Vec<_> = known
        .difference(&sent)
        // A later part: programs without Docker.
        .filter(|name| !name.starts_with(".native"))
        .collect();
    let unknown: Vec<_> = sent.difference(&known).collect();
    assert!(
        not_sent.is_empty() && unknown.is_empty(),
        "not sent: {not_sent:?}, not known: {unknown:?}"
    );
}

/// A service that is here and that nobody can set up any more: its name and its status, and
/// nothing that leads to the provider.
#[test]
fn a_service_that_is_not_on_offer_is_named_and_never_offered() {
    let made_up = b"name: Made Up\nslug: made-up\ncategory: bandwidth\nstatus: dead\n\
        website: https://made-up.example\ndescription: A test\n\
        referral:\n  signup_url: https://made-up.example/join\n  code: example-code\n\
        docker:\n  image: example/made-up:1\n";
    let real = cashpilot_bundled_assets::service_entries().map(|(p, b)| (PathBuf::from(p), b));
    let one = (PathBuf::from("bandwidth/made-up.yml"), &made_up[..]);
    let shipped = Shipped::from_entries(real.chain([one]), cashpilot_bundled_assets::ratings_yml());
    assert_eq!(shipped.skipped(), []);

    let here = [
        "made-up",
        "iproyal",
        "peer2profit",
        "honeygain",
        "custom-x",
        "iproyal",
    ];
    let sent = serde_json::to_value(shipped.not_offered(here.into_iter())).unwrap();
    let mut sent = sent.as_array().unwrap().clone();
    sent.sort_by_key(|s| text(&s["slug"]).to_owned());
    let name = |slug: &str| {
        let catalog = shipped.catalog();
        let service = catalog.services().iter().find(|s| s.slug() == slug);
        service.unwrap().data()["name"].clone()
    };
    let expected = ["iproyal", "made-up", "peer2profit"]
        .map(|slug| serde_json::json!({"slug": slug, "name": name(slug), "status": "dead", "discontinued": true}));
    assert_eq!(sent, expected);
    assert_eq!(shipped.not_offered(std::iter::empty()), []);
    // One that is broken or left out is not on offer either, and its provider did not end it.
    for service in shipped.catalog().services().iter().filter(|s| !s.visible()) {
        let sent = shipped.not_offered([service.slug()].into_iter());
        assert_eq!(sent.len(), 1, "{}", service.slug());
        assert_eq!(sent[0].discontinued, service.status() == "dead");
    }

    let dead = shipped.discontinued();
    assert!(dead.contains("made-up") && dead.contains("peer2profit"));
    for service in shipped.catalog().services() {
        assert_eq!(dead.contains(service.slug()), service.status() == "dead");
    }
    for locale in LOCALES {
        let offered = shipped.services(locale);
        assert!(offered.iter().all(|s| !dead.contains(text(&s["slug"]))));
    }
    assert!(
        !shipped
            .links()
            .iter()
            .any(|l| l.contains("made-up.example"))
    );
}
