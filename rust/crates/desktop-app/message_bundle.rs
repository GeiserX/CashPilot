//! Merge screen texts with messages used only by the native app.
//! The input paths are relative to the desktop-app crate.
use cashpilot_i18n::{LANGUAGES, SOURCE, source_hash};
use serde::{
    Serializer,
    de::{self, Deserializer, MapAccess, Visitor},
    ser::SerializeMap,
};
use std::{collections::BTreeMap, fmt, fs, path::Path};

pub const INPUTS: [&str; 3] = [
    "../../apps/desktop/frontend/src/locales",
    "../../apps/desktop/i18n/source-hashes",
    "locales",
];

type Messages = BTreeMap<String, String>;

// Deserializing straight into a map silently replaces duplicate keys.
struct UniqueTexts;
impl<'de> Visitor<'de> for UniqueTexts {
    type Value = Messages;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a map of message keys to strings")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Messages, M::Error> {
        let mut texts = Messages::new();
        while let Some(key) = map.next_key::<String>()? {
            if texts.contains_key(&key) {
                return Err(de::Error::custom(format!("duplicate key: {key}")));
            }
            let value = map
                .next_value::<String>()
                .map_err(|e| de::Error::custom(format!("not a text: {key}: {e}")))?;
            texts.insert(key, value);
        }
        Ok(texts)
    }
}

fn read(path: &Path) -> Result<Messages, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut input = serde_json::Deserializer::from_slice(&bytes);
    input
        .deserialize_map(UniqueTexts)
        .and_then(|texts| input.end().map(|()| texts))
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub fn generate(app: &Path) -> Result<Vec<u8>, String> {
    let [screens, hashes, native] = INPUTS.map(|dir| app.join(dir));
    let english = read(&screens.join("en.json"))?;
    let mut bytes = Vec::new();
    // Preserve picker order between languages, sorted keys within each language.
    let mut serializer = serde_json::Serializer::new(&mut bytes);
    let mut table = serializer
        .serialize_map(Some(LANGUAGES.len()))
        .map_err(|e| e.to_string())?;
    for (code, _) in LANGUAGES {
        let file = format!("{code}.json");
        let mut messages = if code == SOURCE {
            english.clone()
        } else {
            read(&screens.join(&file))?
        };
        let extra = read(&native.join(&file))?;
        if let Some(key) = extra.keys().find(|key| messages.contains_key(*key)) {
            return Err(format!(
                "{code}: duplicate key in screen and native messages: {key}"
            ));
        }
        let sidecar = hashes.join(&file);
        if code != SOURCE
            && sidecar
                .try_exists()
                .map_err(|e| format!("{}: {e}", sidecar.display()))?
        {
            for (key, stored) in read(&sidecar)? {
                if messages.contains_key(&key)
                    && stored != source_hash(english.get(&key).map_or("", String::as_str))
                {
                    messages.remove(&key);
                }
            }
        }
        messages.extend(extra);
        table
            .serialize_entry(code, &messages)
            .map_err(|e| e.to_string())?;
    }
    table.end().map_err(|e| e.to_string())?;
    Ok(bytes)
}
