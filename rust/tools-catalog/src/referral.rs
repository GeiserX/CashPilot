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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn audit(r: Value, status: &str) -> Audit {
        let mut a = Audit::default();
        a.add(&json!({"referral":r,"status":status}), "test");
        a
    }
    #[test]
    fn anchor_is_a_whole_path_segment_or_query_value() {
        for suffix in [
            "/i/abc",
            "/abc/",
            "/?ref=abc",
            "/?abc",
            "/?abc=",
            "/?key=%61bc",
        ] {
            assert!(anchored("abc", &format!("https://example.com{suffix}")))
        }
        for url in [
            "https://abc.example",
            "https://example.com/abcd",
            "https://example.com/?abc=no",
            "https://example.com/?ref=xabc",
            "https://example.com/#abc",
        ] {
            assert!(!anchored("abc", url))
        }
        for addr in [
            "http://example.com",
            "https://:443",
            "https://example",
            "https://999.999.999.999",
            "https://example.123",
            "https://example-.com",
            "https://example.com:99999",
            "https://exam ple.com",
            "https://[example.com/",
        ] {
            assert!(!https(&json!(addr)), "{addr}")
        }
        for addr in [
            "https://bücher.example",
            "https://example.com.",
            "https://example.com:8443",
            "https://192.0.2.1",
            "https://4-you.example2.com",
        ] {
            assert!(https(&json!(addr)), "{addr}")
        }
    }
    #[test]
    fn errors_actions_and_unknowns_are_distinct() {
        let url = "https://example.com/?ref=abc";
        for status in ["active", "dead"] {
            for r in [
                json!(true),
                json!({"program":"true"}),
                json!({"program":1}),
                json!({"code":123}),
                json!({"code":""}),
                json!({"code":"abc"}),
                json!({"code":"abc","signup_url":"https://abc.example"}),
                json!({"code":"abc","signup_url":url,"program":false}),
                json!({"code_entry":"abc"}),
                json!({"code":"abc","signup_url":url,"code_entry":123}),
                json!({"code":"abc","signup_url":url,"code_entry":"bad"}),
            ] {
                assert!(!audit(r, status).passes(false))
            }
            assert!(
                audit(
                    json!({"code":"abc","signup_url":url,"code_entry":"abc","program":true}),
                    status
                )
                .passes(true)
            );
        }
        let a = audit(json!({"signup_url":url,"program":true}), "active");
        assert!(a.passes(false) && !a.passes(true));
        assert_eq!(audit(json!({}), "beta").actions.len(), 1);
        assert_eq!(audit(json!({"signup_url":url}), "active").unknowns.len(), 1);
        assert!(audit(json!({"signup_url":url}), "dead").unknowns.is_empty());
        assert!(audit(json!({"signup_url":url,"program":false}), "active").passes(true));
        for code in [
            "PROMO-CODE-PENDING",
            "TODO",
            "pending",
            "TBD",
            "PLACEHOLDER",
        ] {
            assert_eq!(
                placeholders(&json!({"code":code,"code_entry":code})).len(),
                2
            )
        }
        assert!(placeholders(&json!({"code":"SPENDING-1"})).is_empty())
    }
    #[test]
    fn missing_or_malformed_files_fail() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let mut code = 2;
        assert!(run(dir, vec![], &mut code).is_err());
        assert_eq!(code, 2);
        fs::create_dir_all(dir.join("services/a"))?;
        for raw in ["", "broken: ["] {
            fs::write(dir.join("services/a/item.yml"), raw)?;
            let err = run(dir, vec![], &mut code).unwrap_err();
            assert!(err.to_string().contains("item.yml"));
            assert_eq!(code, 1)
        }
        Ok(())
    }
}
