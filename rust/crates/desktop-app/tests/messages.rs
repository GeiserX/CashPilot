//! What the user reads about a deploy, its recovery, a start and a lock is in the language of
//! the user.

use cashpilot_desktop_app::i18n::{messages_for, set_current, t};
use cashpilot_desktop_app::{Back, ContainerError, Recovery};
use regex::Regex;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn crates() -> PathBuf {
    let app = Path::new(env!("CARGO_MANIFEST_DIR"));
    app.parent().unwrap().to_path_buf()
}

/// The string literals of a source file, up to its tests.
fn literals(file: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(file).unwrap().replace("\r\n", "\n");
    let code = text.split("#[cfg(test)]\nmod tests").next().unwrap();
    let token = r#"//[^\n]*|'(?:\\.|[^\\'])'|"((?:[^"\\]|\\.)*)""#;
    let token = Regex::new(&format!("(?s){token}")).unwrap();
    let broken = Regex::new(r"\\\n\s*").unwrap();
    let found = token.captures_iter(code).filter_map(|c| c.get(1));
    found
        .map(|s| broken.replace_all(s.as_str(), "").into_owned())
        .collect()
}

/// Four words or more are a sentence.
fn is_sentence(text: &str) -> bool {
    let word =
        |w: &&str| w.len() > 1 && w.chars().all(|c| c.is_alphabetic() || ".,':;".contains(c));
    text.split_whitespace().filter(word).count() >= 4
}

/// A new text in these files is a key of the messages. `diagnostics.txt` has those that stay
/// English: details of a failure, for a report, and faults of the catalog.
#[test]
fn no_text_for_the_user_is_fixed_english() {
    let files = [
        "desktop-app/src/lib.rs",
        "desktop-app/src/traits/container.rs",
        "desktop-fence/src/setaside.rs",
        "docker-engine/src/api.rs",
        "docker-engine/src/settle.rs",
    ];
    let known: BTreeSet<String> = include_str!("diagnostics.txt")
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect();
    let all = files.iter().flat_map(|f| literals(&crates().join(f)));
    let fixed: BTreeSet<String> = all.filter(|s| is_sentence(s)).collect();
    let new: Vec<_> = fixed.difference(&known).collect();
    assert!(new.is_empty(), "fixed English: {new:#?}");
    let gone: Vec<_> = known.difference(&fixed).collect();
    assert!(gone.is_empty(), "not in the code any more: {gone:#?}");
}

fn sources(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let at = entry.unwrap().path();
        if at.is_dir() {
            sources(&at, into);
        } else if at.extension().is_some_and(|e| e == "rs") {
            into.push(at);
        }
    }
}

/// A key that is not there would be shown as it is.
#[test]
fn every_message_exists_and_takes_the_same_names_in_every_language() {
    let mut files = Vec::new();
    for name in [
        "desktop-app",
        "desktop-fence",
        "desktop-services",
        "desktop-start",
        "docker-engine",
    ] {
        sources(&crates().join(name).join("src"), &mut files);
    }
    let key = Regex::new(r"^go\.runtime\.[A-Za-z]+\.[A-Za-z.]+[A-Za-z]$").unwrap();
    let used: BTreeSet<String> = files
        .iter()
        .flat_map(|f| literals(f))
        .filter(|s| key.is_match(s))
        .collect();
    assert!(used.len() > 90, "{}", used.len());
    let english = |k: &str| t("en", k, &[]);
    let missing: Vec<_> = used.iter().filter(|k| english(k) == **k).collect();
    assert!(missing.is_empty(), "{missing:?}");

    let names = Regex::new(r"\{(\w+)\}").unwrap();
    let names =
        |s: &str| -> BTreeSet<String> { names.captures_iter(s).map(|c| c[1].to_owned()).collect() };
    let new = ["recover", "lock", "start", "route", "guard"];
    let new: Vec<_> = used
        .iter()
        .filter(|k| new.contains(&k.split('.').nth(2).unwrap()))
        .collect();
    let mut wrong = Vec::new();
    for (locale, _) in &cashpilot_i18n::LANGUAGES[1..] {
        let texts = messages_for(locale).unwrap();
        for k in &new {
            match texts.get(*k) {
                Some(text) if names(text) == names(&english(k)) && *text != english(k) => {}
                // It has no word.
                Some(_) if k.ends_with(".join") => {}
                _ => wrong.push(format!("{locale} {k}")),
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_recovery_and_a_lock_speak_the_language_of_the_user() {
    let undone = Recovery::Undone(Back::Refused("nur über Proxys".to_owned()));
    let english = undone.text("cashpilot-pawns");
    assert_eq!(
        english,
        "Undid the last deploy of cashpilot-pawns, which did not finish. The previous container was put back and is kept stopped: nur über Proxys"
    );
    set_current("de");
    let german = undone.text("cashpilot-pawns");
    let closing = ContainerError::Cancelled.to_string();
    set_current("zh-Hans");
    let chinese = undone.text("cashpilot-pawns");
    set_current("en");
    assert_eq!(
        german,
        "Die letzte Bereitstellung von cashpilot-pawns wurde nicht fertig und wurde rückgängig gemacht. Der vorherige Container wurde zurückgestellt und bleibt gestoppt: nur über Proxys"
    );
    assert_eq!(
        closing,
        "CashPilot Club Desktop wird beendet, daher wurde das nicht ausgeführt"
    );
    assert!(
        chinese.contains("该部署未完成。已恢复之前的容器"),
        "{chinese}"
    );
}
