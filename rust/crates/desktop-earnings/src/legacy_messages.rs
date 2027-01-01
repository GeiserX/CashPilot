//! Desktop reader slug list and 20-locale legacy error message rewriter.
//!
//! Saved missing-setting messages are matched in their original language.

/// All 24 desktop balance reader slugs in sorted order.
pub const DESKTOP_READER_SLUGS: &[&str] = &[
    "2miners-etc",
    "anyone-protocol",
    "bitping",
    "bytelixir",
    "earnapp",
    "earnfm",
    "grass",
    "herominers-kas",
    "herominers-prl",
    "herominers-quantus",
    "honeygain",
    "idlepay",
    "iproyal",
    "mysterium",
    "ocean",
    "packetstream",
    "proxyrack",
    "repocket",
    "salad",
    "storj",
    "supportxmr",
    "traffmonetizer",
    "unmineable",
    "vast-ai",
];

/// Whether the desktop can read balances for this service.
pub fn has_reader(slug: &str) -> bool {
    DESKTOP_READER_SLUGS.binary_search(&slug).is_ok()
}

/// Return the sorted reader slugs as owned strings.
pub fn reader_slugs() -> Vec<String> {
    DESKTOP_READER_SLUGS
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

/// Missing-setting templates used in the 20 supported locales.
const LEGACY_MISSING_KEY_TEMPLATES: &[(&str, &str)] = &[
    ("ar", "يجب ضبط {var} لجمع أرباح {provider}"),
    (
        "de",
        "{var} muss konfiguriert sein, um die Einnahmen von {provider} abzurufen",
    ),
    (
        "en",
        "{var} must be configured to collect {provider} earnings",
    ),
    (
        "es",
        "Hay que configurar {var} para recoger las ganancias de {provider}",
    ),
    (
        "fil",
        "Dapat i-configure ang {var} para makolekta ang kita sa {provider}",
    ),
    (
        "fr",
        "{var} doit être configuré pour collecter les gains {provider}",
    ),
    (
        "hi",
        "{provider} की कमाई इकट्ठा करने के लिए {var} कॉन्फ़िगर होना चाहिए",
    ),
    (
        "id",
        "{var} harus diatur untuk mengumpulkan penghasilan {provider}",
    ),
    (
        "it",
        "{var} deve essere configurato per raccogliere i guadagni di {provider}",
    ),
    (
        "ja",
        "{provider} の収益を取得するには {var} を設定する必要があります",
    ),
    (
        "ko",
        "{provider} 수익을 수집하려면 {var}을(를) 구성해야 합니다",
    ),
    (
        "nl",
        "{var} moet zijn ingesteld om inkomsten van {provider} op te halen",
    ),
    (
        "pl",
        "Aby zbierać zarobki {provider}, musisz skonfigurować {var}",
    ),
    (
        "pt-BR",
        "{var} precisa estar configurado para coletar os ganhos do {provider}",
    ),
    (
        "ru",
        "Чтобы собирать заработок {provider}, нужно настроить {var}",
    ),
    ("th", "ต้องตั้งค่า {var} เพื่อเก็บข้อมูลรายได้ {provider}"),
    (
        "tr",
        "{provider} kazancını toplamak için {var} yapılandırılmalıdır",
    ),
    (
        "uk",
        "Щоб збирати заробіток {provider}, потрібно налаштувати {var}",
    ),
    ("vi", "Phải cấu hình {var} để thu thập thu nhập {provider}"),
    ("zh-Hans", "必须配置 {var} 才能采集 {provider} 收益"),
];

fn legacy_missing_key(platform: &str) -> Option<(&'static str, &'static str)> {
    match platform {
        "earnfm" => Some(("CASHPILOT_EARNFM_SUPABASE_ANON_KEY", "Earn.fm")),
        "repocket" => Some(("CASHPILOT_REPOCKET_FIREBASE_KEY", "Repocket")),
        _ => None,
    }
}

/// Replace exact saved missing-setting messages for Earn.fm and Repocket
/// with the localized explanation that this version can read the balance.
/// Any other error text is returned unchanged.
pub fn current_message(platform: &str, saved: &str, locale: &str) -> String {
    let Some((setting, provider)) = legacy_missing_key(platform) else {
        return saved.to_owned();
    };
    for &(_loc, template) in LEGACY_MISSING_KEY_TEMPLATES {
        let rendered = template
            .replace("{var}", setting)
            .replace("{provider}", provider);
        if saved == rendered {
            return cashpilot_desktop_app::i18n::t(
                locale,
                "go.collectors.earlierVersionCouldNotRead",
                &[("provider", provider)],
            );
        }
    }
    saved.to_owned()
}
