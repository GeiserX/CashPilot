//! L28: check the build provenance file a release publishes beside its downloads,
//! before the release goes out.
//!
//! Ported from CashPilot-Desktop `cmd/provenancecheck/main.go` at `9aeb83bc`. The file
//! holds one Sigstore bundle per line, the format `gh attestation verify <file>
//! --bundle <this file>` reads. It passes only when every line is a signed bundle
//! around an in-toto SLSA provenance statement, and every file listed in
//! `CashPilot-Desktop-SHA256SUMS`, the checksums that Desktop has apart from the
//! server's, is a subject of one of them with the same digest. So a release cannot
//! publish a provenance file that is missing, empty, unsigned, or silent about one of
//! its downloads. It checks the shape and the coverage, not the signature itself: the
//! release job runs `gh attestation verify` for that.

use std::collections::BTreeMap;
use std::path::Path;

use base64::Engine;
use serde::Deserialize;

const BUNDLE_MEDIA_PREFIX: &str = "application/vnd.dev.sigstore.bundle";
const IN_TOTO_PAYLOAD_TYPE: &str = "application/vnd.in-toto+json";
const STATEMENT_TYPE: &str = "https://in-toto.io/Statement/v1";
const SLSA_PROVENANCE: &str = "https://slsa.dev/provenance/v1";

/// The usage line every argument error carries.
pub const USAGE: &str = "usage: desktop-provenancecheck -sums CHECKSUMS <provenance.intoto.jsonl>";

#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    payload: String,
    #[serde(default, rename = "payloadType")]
    payload_type: String,
    #[serde(default)]
    signatures: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct Bundle {
    #[serde(default, rename = "mediaType")]
    media_type: String,
    #[serde(default, rename = "verificationMaterial")]
    verification_material: Option<serde_json::Value>,
    #[serde(default, rename = "dsseEnvelope")]
    dsse_envelope: Option<Envelope>,
}

#[derive(Deserialize)]
struct Subject {
    #[serde(default)]
    name: String,
    #[serde(default)]
    digest: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Statement {
    #[serde(default, rename = "_type")]
    kind: String,
    #[serde(default, rename = "predicateType")]
    predicate_type: String,
    #[serde(default)]
    subject: Vec<Subject>,
}

/// File name → sha256 from `sha256sum` output (Go `readSums`).
pub fn read_sums(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut sums = BTreeMap::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let ok = line
            .split_once("  ")
            .filter(|(digest, name)| digest.len() == 64 && !name.is_empty());
        let Some((digest, name)) = ok else {
            return Err(format!(
                "SHA256SUMS line {} is not \"<sha256>  <file>\": {line:?}",
                i + 1
            ));
        };
        sums.insert(
            name.strip_prefix('*').unwrap_or(name).to_owned(),
            digest.to_lowercase(),
        );
    }
    if sums.is_empty() {
        return Err("SHA256SUMS lists no files".to_owned());
    }
    Ok(sums)
}

/// Every bundle in a JSON Lines provenance file, as the sha256 of each subject it
/// signs mapped to the subject's name (Go `subjects`).
pub fn subjects(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    let mut lines = 0;
    for (i, raw) in text.lines().enumerate() {
        let n = i + 1;
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        lines += 1;
        let b: Bundle =
            serde_json::from_str(raw).map_err(|e| format!("line {n} is not JSON: {e}"))?;
        if !b.media_type.starts_with(BUNDLE_MEDIA_PREFIX) {
            return Err(format!(
                "line {n} is not a Sigstore bundle (mediaType {:?})",
                b.media_type
            ));
        }
        if b.verification_material
            .as_ref()
            .is_none_or(serde_json::Value::is_null)
        {
            return Err(format!("line {n} has no verification material"));
        }
        let Some(env) = b.dsse_envelope else {
            return Err(format!("line {n} has no DSSE envelope"));
        };
        if env.payload_type != IN_TOTO_PAYLOAD_TYPE {
            return Err(format!(
                "line {n} carries {:?}, not an in-toto statement",
                env.payload_type
            ));
        }
        if env.signatures.is_empty() {
            return Err(format!("line {n} is not signed"));
        }
        // Each entry must carry a signature: `[null]` or `[{}]` signs nothing. Go
        // checked only that the list was not empty (`cmd/provenancecheck/main.go:111`).
        let signed = |sig: &serde_json::Value| {
            sig.get("sig")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        };
        if !env.signatures.iter().all(signed) {
            return Err(format!("line {n} has a signature entry with no signature"));
        }
        // Go's base64 decoder skips line breaks inside the text.
        let compact: String = env
            .payload
            .chars()
            .filter(|c| *c != '\r' && *c != '\n')
            .collect();
        let payload = base64::engine::general_purpose::STANDARD
            .decode(compact)
            .map_err(|e| format!("line {n}: payload is not base64: {e}"))?;
        let st: Statement = serde_json::from_slice(&payload)
            .map_err(|e| format!("line {n}: payload is not a JSON statement: {e}"))?;
        if st.kind != STATEMENT_TYPE {
            return Err(format!(
                "line {n}: statement type {:?}, want {STATEMENT_TYPE:?}",
                st.kind
            ));
        }
        if st.predicate_type != SLSA_PROVENANCE {
            return Err(format!(
                "line {n}: predicate {:?}, want SLSA provenance {SLSA_PROVENANCE:?}",
                st.predicate_type
            ));
        }
        for s in st.subject {
            let d = s.digest.get("sha256").map(|d| d.to_lowercase());
            if let Some(d) = d.filter(|d| !d.is_empty()) {
                out.insert(d, s.name);
            }
        }
    }
    if lines == 0 {
        return Err("the provenance file is empty".to_owned());
    }
    Ok(out)
}

/// Pass when the provenance file signs every file in `SHA256SUMS` (Go `check`).
pub fn check(provenance: &Path, sums: &Path) -> Result<(), String> {
    let sums_text =
        std::fs::read_to_string(sums).map_err(|e| format!("{}: {e}", sums.display()))?;
    let sums = read_sums(&sums_text)?;
    let prov_text = match std::fs::read_to_string(provenance) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "{} does not exist: the release would ship without its provenance",
                provenance.display()
            ));
        }
        Err(e) => return Err(format!("{}: {e}", provenance.display())),
    };
    let signed = subjects(&prov_text).map_err(|e| format!("{}: {e}", provenance.display()))?;
    let missing: Vec<&str> = sums
        .iter()
        .filter(|(_, digest)| !signed.contains_key(*digest))
        .map(|(name, _)| name.as_str())
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "{} has no provenance for {}",
            provenance.display(),
            missing.join(", ")
        ));
    }
    Ok(())
}

/// The command line: `-sums SHA256SUMS <provenance>` (also `--sums` and `-sums=`), as
/// Go's `flag` package reads it. Returns the line to print on success.
pub fn run(args: &[String]) -> Result<String, String> {
    let mut sums: Option<String> = None;
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            rest.extend(args[i + 1..].iter().cloned());
            break;
        }
        if !a.starts_with('-') || a == "-" {
            // Go's flag package stops at the first non-flag argument.
            rest.extend(args[i..].iter().cloned());
            break;
        }
        // Go's flag package: `-name` or `--name`; a third dash is bad flag syntax.
        let name = a
            .strip_prefix("--")
            .or_else(|| a.strip_prefix('-'))
            .unwrap_or(a);
        if name.is_empty() || name.starts_with('-') || name.starts_with('=') {
            return Err(USAGE.to_owned());
        }
        let (name, inline) = match name.split_once('=') {
            Some((n, v)) => (n, Some(v.to_owned())),
            None => (name, None),
        };
        if name != "sums" {
            return Err(USAGE.to_owned());
        }
        let value = match inline {
            Some(v) => v,
            None => {
                i += 1;
                args.get(i).cloned().ok_or_else(|| USAGE.to_owned())?
            }
        };
        sums = Some(value);
        i += 1;
    }
    let sums = sums
        .filter(|s| !s.is_empty())
        .ok_or_else(|| USAGE.to_owned())?;
    if rest.len() != 1 {
        return Err(USAGE.to_owned());
    }
    check(Path::new(&rest[0]), Path::new(&sums))?;
    Ok(format!("{} covers every file in {sums}", rest[0]))
}
