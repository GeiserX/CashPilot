//! L08 (`GetLanguageState`) and L09 (`SetLanguage`).
//!
//! Matches Go `i18n_app.go:26-108` JSON contract and `cashpilot_i18n` locale rules.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One selectable language in the picker (matches Go `i18n.Language`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanguageOption {
    pub code: String,
    pub name: String,
}

/// Snapshot returned by `GetLanguageState` and `SetLanguage` (matches Go `LanguageState`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanguageState {
    /// Saved choice from `config.json`, or `""` to follow the system.
    pub preference: String,
    /// Active locale currently in use.
    pub active: String,
    /// System locale (OS first, else webview), or `""` if none matches a shipped locale.
    pub system: String,
    /// All 20 shipped languages in picker order.
    pub languages: Vec<LanguageOption>,
    /// Active locale's translations; `None` (serialized as `null` in Go) when `active == "en"`.
    pub messages: Option<BTreeMap<String, String>>,
}

/// Return all 20 shipped languages in picker order, matching `cashpilot_i18n::LANGUAGES`.
pub fn shipped_languages() -> Vec<LanguageOption> {
    cashpilot_i18n::LANGUAGES
        .iter()
        .map(|&(code, name)| LanguageOption {
            code: code.to_owned(),
            name: name.to_owned(),
        })
        .collect()
}

/// Resolve the system locale from OS tags first, then webview `navigator.languages`.
pub fn resolve_system_locale(os_locales: &[String], webview: &[String]) -> String {
    let os_refs: Vec<&str> = os_locales.iter().map(String::as_str).collect();
    if let Some(code) = cashpilot_i18n::match_locale(&os_refs) {
        return code.to_owned();
    }
    let wv_refs: Vec<&str> = webview.iter().map(String::as_str).collect();
    cashpilot_i18n::match_locale(&wv_refs)
        .unwrap_or("")
        .to_owned()
}

/// Resolve `(system, active)` for a saved `preference`, OS locales, and webview locales.
pub fn resolve_active_locale(
    preference: &str,
    os_locales: &[String],
    webview: &[String],
) -> (String, String) {
    let system = resolve_system_locale(os_locales, webview);
    let active = if !preference.is_empty() {
        cashpilot_i18n::supported(preference)
            .unwrap_or(cashpilot_i18n::SOURCE)
            .to_owned()
    } else if !system.is_empty() {
        system.clone()
    } else {
        cashpilot_i18n::SOURCE.to_owned()
    };
    (system, active)
}

/// Validate a language code passed to `SetLanguage` (`""` or an exact shipped code).
pub fn validate_language_code(code: &str) -> Result<(), String> {
    if code.is_empty() || cashpilot_i18n::supported(code) == Some(code) {
        Ok(())
    } else {
        Err(format!("unsupported language code: {code}"))
    }
}

/// Build a [`LanguageState`] from resolved values and optional loaded translations.
pub fn build_language_state(
    preference: &str,
    system: &str,
    active: &str,
    messages: Option<BTreeMap<String, String>>,
) -> LanguageState {
    let msgs = if active == cashpilot_i18n::SOURCE {
        None
    } else {
        Some(messages.unwrap_or_default())
    };
    LanguageState {
        preference: preference.to_owned(),
        active: active.to_owned(),
        system: system.to_owned(),
        languages: shipped_languages(),
        messages: msgs,
    }
}

/// Tray menu labels (`Show`, `Quit`) for a supported locale (English fallback).
pub fn tray_labels_for(locale: &str) -> (&'static str, &'static str) {
    match locale {
        "es" => ("Mostrar CashPilotClub", "Salir"),
        "pt-BR" => ("Mostrar CashPilotClub", "Sair"),
        "fr" => ("Afficher CashPilotClub", "Quitter"),
        "de" => ("CashPilotClub anzeigen", "Beenden"),
        "it" => ("Mostra CashPilotClub", "Esci"),
        "nl" => ("CashPilotClub tonen", "Afsluiten"),
        "pl" => ("Pokaż CashPilotClub", "Zakończ"),
        "ru" => ("Показать CashPilotClub", "Выход"),
        "uk" => ("Показати CashPilotClub", "Вийти"),
        "tr" => ("CashPilotClub'ı Göster", "Çıkış"),
        "ar" => ("إظهار CashPilotClub", "خروج"),
        "hi" => ("CashPilotClub दिखाएं", "बाहर निकलें"),
        "id" => ("Tampilkan CashPilotClub", "Keluar"),
        "vi" => ("Hiện CashPilotClub", "Thoát"),
        "th" => ("แสดง CashPilotClub", "ออก"),
        "fil" => ("Ipakita ang CashPilotClub", "Isara"),
        "zh-Hans" => ("显示 CashPilotClub", "退出"),
        "ja" => ("CashPilotClub を表示", "終了"),
        "ko" => ("CashPilotClub 표시", "종료"),
        _ => ("Show CashPilotClub", "Quit"),
    }
}
