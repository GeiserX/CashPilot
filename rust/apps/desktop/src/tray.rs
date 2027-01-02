pub fn preferred_locale(locales: impl Iterator<Item = String>) -> &'static str {
    let locales: Vec<_> = locales.collect();
    let tags: Vec<_> = locales.iter().map(String::as_str).collect();
    cashpilot_i18n::resolve_desktop("", &tags, &[])
}

// The two native menu messages in frontend/src/locales at 26eaf87a.
// Only the tray needs to exist before the shared web client loads.
pub fn labels(locale: &str) -> Option<(&'static str, &'static str)> {
    Some(match locale {
        "en" => ("Show CashPilot Club Desktop", "Quit CashPilot Club Desktop"),
        "es" => (
            "Mostrar CashPilot Club Desktop",
            "Salir de CashPilot Club Desktop",
        ),
        "pt-BR" => (
            "Mostrar o CashPilot Club Desktop",
            "Sair do CashPilot Club Desktop",
        ),
        "fr" => (
            "Afficher CashPilot Club Desktop",
            "Quitter CashPilot Club Desktop",
        ),
        "de" => (
            "CashPilot Club Desktop anzeigen",
            "CashPilot Club Desktop beenden",
        ),
        "it" => (
            "Mostra CashPilot Club Desktop",
            "Esci da CashPilot Club Desktop",
        ),
        "nl" => (
            "CashPilot Club Desktop tonen",
            "CashPilot Club Desktop afsluiten",
        ),
        "pl" => (
            "Pokaż CashPilot Club Desktop",
            "Zakończ CashPilot Club Desktop",
        ),
        "ru" => (
            "Показать CashPilot Club Desktop",
            "Выйти из CashPilot Club Desktop",
        ),
        "uk" => (
            "Показати CashPilot Club Desktop",
            "Вийти з CashPilot Club Desktop",
        ),
        "tr" => (
            "CashPilot Club Desktop'u göster",
            "CashPilot Club Desktop'tan çık",
        ),
        "ar" => (
            "إظهار CashPilot Club Desktop",
            "إنهاء CashPilot Club Desktop",
        ),
        "hi" => (
            "CashPilot Club Desktop दिखाएँ",
            "CashPilot Club Desktop बंद करें",
        ),
        "id" => (
            "Tampilkan CashPilot Club Desktop",
            "Keluar dari CashPilot Club Desktop",
        ),
        "vi" => (
            "Hiện CashPilot Club Desktop",
            "Thoát CashPilot Club Desktop",
        ),
        "th" => (
            "แสดง CashPilot Club Desktop",
            "ออกจาก CashPilot Club Desktop",
        ),
        "fil" => (
            "Ipakita ang CashPilot Club Desktop",
            "Isara ang CashPilot Club Desktop",
        ),
        "zh-Hans" => ("显示 CashPilot Club Desktop", "退出 CashPilot Club Desktop"),
        "ja" => (
            "CashPilot Club Desktop を表示",
            "CashPilot Club Desktop を終了",
        ),
        "ko" => ("CashPilot Club Desktop 보기", "CashPilot Club Desktop 종료"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_preferences_return_canonical_codes_or_english() {
        let resolve = |tags: &[&str]| preferred_locale(tags.iter().map(|tag| tag.to_string()));
        assert_eq!(resolve(&[]), "en");
        assert_eq!(resolve(&["C", "unsupported"]), "en");
        assert_eq!(resolve(&["C", "pt_BR.UTF-8", "es"]), "pt-BR");
        assert_eq!(resolve(&["zh-CN"]), "zh-Hans");
    }

    #[test]
    fn all_picker_locales_have_both_menu_items() {
        for (code, _) in cashpilot_i18n::LANGUAGES {
            let (show, quit) = labels(code).unwrap();
            assert_ne!(show, quit);
            assert!(show.contains("CashPilot Club Desktop"));
            assert!(quit.contains("CashPilot Club Desktop"));
        }
        assert_eq!(labels("other"), None);
        let code = cashpilot_i18n::resolve_desktop("", &["es_MX.UTF-8"], &[]);
        assert_eq!(labels(code).unwrap().0, "Mostrar CashPilot Club Desktop");
    }
}
