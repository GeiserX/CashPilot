use super::*;
use url::Url;

pub fn https(value: &Value) -> bool {
    let s = text(value).trim();
    if s.contains(char::is_whitespace)
        || !s
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        || s[8..].starts_with('/')
    {
        return false;
    }
    let Ok(url) = Url::parse(s) else { return false };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.strip_suffix('.').unwrap_or(host);
    host.contains('.')
        && host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

pub fn anchored(code: &str, link: &str) -> bool {
    Url::parse(link).is_ok_and(|url| {
        url.query_pairs()
            .any(|(k, v)| v == code || (v.is_empty() && k == code))
            || url.path().split('/').any(|part| part == code)
    })
}

pub fn placeholders(r: &Value) -> Vec<String> {
    ["code", "code_entry"]
        .into_iter()
        .filter(|k| {
            matches!(
                text(&r[*k]).trim().to_uppercase().as_str(),
                "PENDING" | "TODO" | "TBD" | "PLACEHOLDER" | "PROMO-CODE-PENDING"
            )
        })
        .map(|k| {
            format!(
                "referral.{k} is a placeholder ({:?}): record the real code",
                text(&r[k])
            )
        })
        .collect()
}

#[derive(Default)]
struct Audit {
    errors: Vec<String>,
    actions: Vec<String>,
    unknowns: Vec<String>,
}
impl Audit {
    fn add(&mut self, s: &Value, file: &str) {
        let slug = s["slug"].as_str().unwrap_or(file);
        let r = &s["referral"];
        let mut err = |msg: &str| self.errors.push(format!("{slug}: {msg}"));
        if !r.is_null() && !r.is_object() {
            return err("referral must be a mapping");
        }
        let program = &r["program"];
        if !program.is_null() && !program.is_boolean() {
            return err(&format!(
                "referral.program must be true, false, or absent -- got {program}"
            ));
        }
        for msg in placeholders(r) {
            err(&msg)
        }
        let signup = &r["signup_url"];
        if !r["code"].is_null() {
            let Some(code) = r["code"].as_str() else {
                return err("referral.code must be a quoted string");
            };
            if code.trim().is_empty() {
                err(
                    "referral.code is empty -- delete the key or record the real code; empty is not a value",
                )
            } else if !present(signup) {
                err("has a referral.code but no referral.signup_url to carry it")
            } else if !https(signup) {
                err(&format!(
                    "referral.signup_url {signup} is not a usable https:// link"
                ))
            } else if !anchored(code, text(signup)) {
                err(&format!(
                    "referral.code '{code}' is not anchored in signup_url '{link}' -- the link lost its attribution. If the provider migrated domains, leave code untouched and flag it in the PR: only the account holder can re-issue the link",
                    link = text(signup)
                ))
            }
            if program == false {
                err("has a referral.code but says program: false -- one of the two is wrong")
            }
        }
        if !r["code_entry"].is_null() {
            if !r["code_entry"].is_string() {
                err("referral.code_entry must be a quoted string")
            } else if r["code_entry"] != r["code"] {
                err(
                    "referral.code_entry must equal referral.code -- the UI asks users to type it, so any other value credits nobody",
                )
            }
        }
        if matches!(text(&s["status"]), "active" | "beta") && r["code"].is_null() {
            if !present(signup) {
                self.actions.push(format!(
                    "{slug}: no referral.signup_url recorded -- users have nowhere to sign up from"
                ))
            } else if program == true {
                self.actions.push(format!("{slug}: provider runs a referral program but no code is recorded -- sign up and add referral.code (lost revenue until then)"))
            } else if program.is_null() {
                self.unknowns.push(format!("{slug}: nobody has checked whether the provider runs a referral program -- research it, then record program: true/false"))
            }
        }
    }
    fn passes(&self, strict: bool) -> bool {
        self.errors.is_empty() && (!strict || self.actions.is_empty())
    }
}
pub fn run(root: &Path, mut args: Vec<String>, code: &mut u8) -> Result<bool> {
    let strict = flag(&mut args, "--strict");
    let dir = option(&mut args, "--services-dir")?
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("services"));
    done(&args)?;
    ensure!(dir.is_dir(), "services dir not found: {}", dir.display());
    *code = 1;
    let mut audit = Audit::default();
    let mut files = vec![];
    for sub in fs::read_dir(&dir)? {
        let sub = sub?.path();
        if !sub.is_dir() || sub.file_name().unwrap().to_string_lossy().starts_with('_') {
            continue;
        }
        for f in fs::read_dir(sub)? {
            let path = f?.path();
            if path.extension().is_some_and(|x| x == "yml") {
                files.push(path)
            }
        }
    }
    files.sort();
    for file in files {
        let s: Value = serde_norway::from_str(&read(&file)?)
            .with_context(|| format!("{}: unparseable YAML", file.display()))?;
        ensure!(s.is_object(), "{}: expected a mapping", file.display());
        audit.add(
            &s,
            &file
                .strip_prefix(dir.parent().unwrap_or(&dir))?
                .display()
                .to_string(),
        );
    }
    for (label, lines) in [
        ("ERROR  ", &audit.errors),
        ("ACTION ", &audit.actions),
        ("UNKNOWN", &audit.unknowns),
    ] {
        for line in lines {
            println!("{label} {line}")
        }
    }
    println!(
        "\n{} error(s), {} action item(s), {} unresearched",
        audit.errors.len(),
        audit.actions.len(),
        audit.unknowns.len()
    );
    Ok(audit.passes(strict))
}
