use cashpilot_i18n::*;
use serde_json::{Value, json};
use std::path::Path;

// The web harness counts these 39 rows plus the four checks below.
#[test]
fn shared_browser_and_server_format_cases() {
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/i18n_format_cases.json"
    ))
    .unwrap();
    assert!(cases.len() >= 39);
    for row in cases {
        let actual = format_message(
            row["locale"].as_str().unwrap(),
            row["message"].as_str().unwrap(),
            &row["params"],
        );
        assert_eq!(actual, row["expected"].as_str().unwrap(), "{row}");
    }
}

#[test]
fn missing_and_prototype_names_show_the_key() {
    let empty = json!({});
    let catalog = Catalog::web("en", &empty, &empty);
    for key in [
        "missing.key",
        "toString",
        "constructor",
        "__proto__",
        "hasOwnProperty",
    ] {
        assert_eq!(catalog.t(key, &Value::Null), key);
    }
}

#[test]
fn broken_message_shows_original_text() {
    for broken in [
        "{n, plural, one {x}}",
        "{n, ordinal, other {x}}",
        "unclosed {name",
        "stray } brace",
        "{n, plural, one x}",
        "{n, select, one {yes} other {bad {name}}",
    ] {
        assert_eq!(format_message("en", broken, &json!({"n": 1})), broken);
    }
}

#[test]
fn fallback_plurals_count_in_english() {
    let plural = "{n, plural, one {# box} other {# boxes}}";
    let english = json!({"p": plural, "q": plural, "r": plural, "s": plural});
    let translated = json!({
        "p": {"text": "old", "source": source_hash("outdated")},
        "q": {"text": "{n, plural, one {# boîte} other {# boîtes}}", "source": source_hash(plural)},
        "r": {"text": "", "source": source_hash(plural)},
        "s": {"text": "no stamp"},
        "orphan": {"text": "unrecognized", "source": source_hash("")}
    });
    let catalog = Catalog::web("fr", &english, &translated);
    for key in ["p", "r", "s"] {
        assert!(catalog.is_fallback(key));
        assert_eq!(catalog.t(key, &json!({"n": 0})), "0 boxes");
    }
    assert!(!catalog.is_fallback("q"));
    assert_eq!(catalog.t("q", &json!({"n": 0})), "0 boîte");
    assert_eq!(catalog.lookup("orphan"), None);
}

#[test]
fn overlapping_language_saves_keep_the_last_choice() {
    let done = |failed, next| Finished { failed, next };
    let mut changes = LanguageChanges::default();
    assert_eq!(changes.choose("es"), Action::Save("es".into()));
    assert_eq!(changes.choose("de"), Action::Wait);
    assert_eq!(
        changes.finished(true),
        done(false, Action::Save("de".into()))
    );
    assert_eq!(changes.finished(true), done(false, Action::Reload));
    assert_eq!(changes.finished(true), done(false, Action::Wait));
    assert_eq!(changes.choose("fr"), Action::Save("fr".into()));
    assert_eq!(changes.finished(false), done(true, Action::Wait));
}

#[test]
fn a_failed_save_is_reported_even_with_a_choice_queued() {
    let done = |failed, next| Finished { failed, next };
    let mut changes = LanguageChanges::default();
    changes.choose("es");
    changes.choose("de");
    // The browser alerts on the failed "es" write and still saves "de".
    assert_eq!(
        changes.finished(false),
        done(true, Action::Save("de".into()))
    );
    assert_eq!(changes.finished(true), done(false, Action::Reload));

    // A failed final write never reloads, even after an earlier failure.
    changes.choose("es");
    changes.choose("de");
    assert_eq!(
        changes.finished(false),
        done(true, Action::Save("de".into()))
    );
    assert_eq!(changes.finished(false), done(true, Action::Wait));
}

#[test]
fn tiny_counts_use_the_server_plural_operands() {
    // app/i18n/_operands writes 4e-07 as "0" (v = 0) but 0.0001 keeps v = 4.
    let message = "{n, plural, one {one} few {few} many {many} other {other}}";
    for (n, expected) in [
        (0.0000004, "many"),
        (4.9e-7, "many"),
        (1e-300, "many"),
        (5.1e-7, "other"),
        (1.5e-6, "other"),
        (0.00001, "other"),
        (0.0001, "other"),
        (0.5, "other"),
    ] {
        for locale in ["ru", "uk", "pl"] {
            for signed in [n, -n] {
                assert_eq!(
                    plural_category(locale, signed),
                    expected,
                    "{locale} {signed}"
                );
            }
        }
        assert_eq!(
            format_message("ru", message, &json!({"n": n})),
            expected,
            "ru {n}"
        );
    }
    // Arabic reads the value itself, so a tiny count is not "zero".
    assert_eq!(plural_category("ar", 0.0000004), "other");
}

#[test]
fn all_shipped_languages_match_cldr() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/i18n_plural_cldr.json"
    ))
    .unwrap();
    let numbers = fixture["numbers"].as_array().unwrap();
    let categories = fixture["categories"].as_object().unwrap();
    assert_eq!(categories.len(), LANGUAGES.len());
    assert!(numbers.len() >= 248);
    for (code, name) in LANGUAGES {
        assert!(!name.is_empty());
        assert_eq!(direction(code), if code == "ar" { "rtl" } else { "ltr" });
        assert_eq!(match_locale(&[code]), Some(code));
        let expected = categories[code].as_array().unwrap();
        assert_eq!(numbers.len(), expected.len());
        for (n, category) in numbers.iter().zip(expected) {
            let n = n.as_f64().unwrap();
            for signed in [n, -n] {
                assert_eq!(
                    plural_category(code, signed),
                    category.as_str().unwrap(),
                    "{code} {signed}"
                );
            }
        }
    }
}

#[test]
fn uses_original_web_catalogs_without_embedding_them() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../app/i18n");
    let read = |code: &str| -> Value {
        let data = std::fs::read(root.join(format!("{code}.json"))).unwrap();
        serde_json::from_slice(&data).unwrap()
    };
    let english = read("en");
    assert!(!english.as_object().unwrap().is_empty());
    for (code, _) in LANGUAGES {
        let translated = read(code);
        let catalog = Catalog::web(code, &english, &translated);
        assert_eq!(catalog.locale(), code);
        for key in english.as_object().unwrap().keys() {
            assert!(!catalog.lookup(key).unwrap().is_empty(), "{code} {key}");
        }
        if code != "en" {
            assert!(
                english
                    .as_object()
                    .unwrap()
                    .keys()
                    .any(|key| !catalog.is_fallback(key)),
                "{code}"
            );
        } else {
            assert_eq!(catalog.join_and(&["a", "b", "c"]), "a, b and c");
        }
    }
}

// Test data from CashPilot-Desktop 26eaf87a, internal/i18n/testdata/vectors.json.
#[test]
fn desktop_message_and_match_vectors() {
    let vectors: Value = serde_json::from_str(include_str!("desktop_vectors.json")).unwrap();
    let format = vectors["format"].as_array().unwrap();
    let matches = vectors["match"].as_array().unwrap();
    assert_eq!((format.len(), matches.len()), (38, 14));
    for row in format {
        let actual = format_desktop(
            row["locale"].as_str().unwrap(),
            row["msg"].as_str().unwrap(),
            &row["args"],
        );
        assert_eq!(actual, row["want"].as_str().unwrap(), "{row}");
    }
    for row in matches {
        let tags: Vec<_> = row["tags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tag| tag.as_str().unwrap())
            .collect();
        assert_eq!(
            match_locale(&tags).unwrap_or_default(),
            row["want"].as_str().unwrap(),
            "{row}"
        );
    }
}

#[test]
fn preference_order_availability_and_aliases() {
    assert_eq!(resolve(Some("de"), Some("es"), Some("fr")), "de");
    assert_eq!(resolve(Some("de-DE"), Some("es"), Some("fr")), "es");
    assert_eq!(resolve(None, Some("EN"), Some("fr")), "fr");
    assert_eq!(resolve(None, None, Some("*,sv,nb,en;q=0")), "en");
    assert_eq!(negotiate("sv,es;q=.7,ar-EG;q=.8,fr;q=.8"), Some("ar"));
    assert_eq!(negotiate("tl;q=0,in-ID;q=0.2,zh-Hant;q=.."), Some("id"));
    assert_eq!(negotiate("*,es;q=0"), None);
    assert_eq!(
        resolve_available(Some("fr"), None, Some("fr, pt-PT;q=.2"), |c| c == "pt-BR"),
        "pt-BR"
    );
    assert_eq!(resolve_desktop("es", &["ar"], &["fr"]), "es");
    assert_eq!(resolve_desktop("", &["ar"], &["fr"]), "ar");
    assert_eq!(resolve_desktop("", &["C"], &["fr_CA"]), "fr");
    assert_eq!(resolve_desktop("", &[], &[]), "en");
}

#[test]
fn desktop_stale_or_empty_text_falls_back_but_unstamped_text_is_allowed() {
    assert_eq!(source_hash("Save"), "1509f561f241");
    let en = json!({"a": "Save", "b": "Remove", "c": "Close", "d": "Open"});
    let es = json!({"a": "Guardar", "b": "Quitar", "c": "Cerrar", "d": ""});
    let hashes = json!({"a": source_hash("Save"), "b": source_hash("Delete")});
    let catalog = Catalog::desktop("es", &en, &es, &hashes);
    assert_eq!(catalog.lookup("a"), Some("Guardar"));
    assert_eq!(catalog.lookup("b"), Some("Remove"));
    assert_eq!(catalog.lookup("c"), Some("Cerrar"));
    assert_eq!(catalog.lookup("d"), Some("Open"));
    assert_eq!(Catalog::desktop("xx", &en, &es, &hashes).locale(), "en");
}

#[test]
fn web_html_escapes_only_the_values() {
    let en = json!({"link_html": "<b>{name}</b>", "plain": "{name}"});
    let catalog = Catalog::web("en", &en, &en);
    let params = json!({"name": "<a>'\"&"});
    assert_eq!(
        catalog.t("link_html", &params),
        "<b>&lt;a&gt;&#39;&#34;&amp;</b>"
    );
    assert_eq!(catalog.t("plain", &params), "<a>'\"&");
}

#[test]
fn nested_counts_scope_across_select_and_plural_branches() {
    let msg = "{n, plural, other {{kind, select, a {# + {m, plural, =1 {one} other {#}} = #} other {'#'}}}}";
    let params = json!({"n": -3, "m": 1, "kind": "a"});
    assert_eq!(format_message("ru", msg, &params), "-3 + one = -3");
    assert_eq!(format_desktop("en", msg, &params), "-3 + one = -3");
    assert_eq!(format_message("en", msg, &Value::Null), "#");
    assert_eq!(decimal("de", 1234.5, 2), "1234,50");
    assert_eq!(
        format_desktop("hi", "{n, plural, other {#}}", &json!({"n": 1234567})),
        "12,34,567"
    );
}
