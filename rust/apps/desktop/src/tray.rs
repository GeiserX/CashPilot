// The two native menu messages in frontend/src/locales at 26eaf87a.
// Only the tray needs to exist before the shared web client loads.
pub fn labels(locale: &str) -> Option<(&'static str, &'static str)> {
    Some(match locale {
        "en" => ("Show CashPilotClub Desktop", "Quit CashPilotClub Desktop"),
        "es" => (
            "Mostrar CashPilotClub Desktop",
            "Salir de CashPilotClub Desktop",
        ),
        "pt-BR" => (
            "Mostrar o CashPilotClub Desktop",
            "Sair do CashPilotClub Desktop",
        ),
        "fr" => (
            "Afficher CashPilotClub Desktop",
            "Quitter CashPilotClub Desktop",
        ),
        "de" => (
            "CashPilotClub Desktop anzeigen",
            "CashPilotClub Desktop beenden",
        ),
        "it" => (
            "Mostra CashPilotClub Desktop",
            "Esci da CashPilotClub Desktop",
        ),
        "nl" => (
            "CashPilotClub Desktop tonen",
            "CashPilotClub Desktop afsluiten",
        ),
        "pl" => (
            "Pokaż CashPilotClub Desktop",
            "Zakończ CashPilotClub Desktop",
        ),
        "ru" => (
            "Показать CashPilotClub Desktop",
            "Выйти из CashPilotClub Desktop",
        ),
        "uk" => (
            "Показати CashPilotClub Desktop",
            "Вийти з CashPilotClub Desktop",
        ),
        "tr" => (
            "CashPilotClub Desktop'u göster",
            "CashPilotClub Desktop'tan çık",
        ),
        "ar" => ("إظهار CashPilotClub Desktop", "إنهاء CashPilotClub Desktop"),
        "hi" => ("CashPilotClub Desktop दिखाएँ", "CashPilotClub Desktop बंद करें"),
        "id" => (
            "Tampilkan CashPilotClub Desktop",
            "Keluar dari CashPilotClub Desktop",
        ),
        "vi" => ("Hiện CashPilotClub Desktop", "Thoát CashPilotClub Desktop"),
        "th" => ("แสดง CashPilotClub Desktop", "ออกจาก CashPilotClub Desktop"),
        "fil" => (
            "Ipakita ang CashPilotClub Desktop",
            "Isara ang CashPilotClub Desktop",
        ),
        "zh-Hans" => ("显示 CashPilotClub Desktop", "退出 CashPilotClub Desktop"),
        "ja" => (
            "CashPilotClub Desktop を表示",
            "CashPilotClub Desktop を終了",
        ),
        "ko" => ("CashPilotClub Desktop 보기", "CashPilotClub Desktop 종료"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_picker_locales_have_both_menu_items() {
        for (code, _) in cashpilot_i18n::LANGUAGES {
            let (show, quit) = labels(code).unwrap();
            assert_ne!(show, quit);
            assert!(show.contains("CashPilotClub Desktop"));
            assert!(quit.contains("CashPilotClub Desktop"));
        }
        assert_eq!(labels("other"), None);
        let code = cashpilot_i18n::resolve_desktop("", &["es_MX.UTF-8"], &[]);
        assert_eq!(labels(code).unwrap().0, "Mostrar CashPilotClub Desktop");
    }
}
