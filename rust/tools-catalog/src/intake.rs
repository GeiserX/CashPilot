//! Audit raw files, including entries the runtime loader rejects or sanitizes.
use super::*;
use chrono::NaiveDate;
use regex::Regex;
use std::{collections::BTreeSet, process::Command, sync::LazyLock};

const BASELINE: &str = "catalog_intake_baseline.txt";
const TODO: &str = "TODO(scaffold)";
type Names = BTreeSet<String>;

fn yaml(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|s| s.to_str()),
        Some("yml" | "yaml")
    ) && !path.iter().any(|s| s.to_string_lossy().starts_with('_'))
}
pub fn files(dir: &Path) -> Result<Vec<PathBuf>> {
    fn walk(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
        for entry in fs::read_dir(root.join(rel))? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with('_') {
                continue;
            }
            let p = rel.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                walk(root, &p, out)?
            } else if yaml(&p) {
                out.push(p)
            }
        }
        Ok(())
    }
    let mut out = vec![];
    if dir.is_dir() {
        walk(dir, Path::new(""), &mut out)?
    }
    out.sort();
    Ok(out)
}
fn before(root: &Path, dir: &Path, base: &str) -> Result<Names> {
    let absolute = dir.canonicalize()?;
    let rel = absolute
        .strip_prefix(root.canonicalize()?)
        .with_context(|| {
            format!(
                "--base needs --services inside this checkout, not {}",
                dir.display()
            )
        })?;
    ensure!(!base.starts_with('-'), "invalid --base {base}");
    let out = Command::new("git")
        .current_dir(root)
        .args(["ls-tree", "-r", "--name-only", base, "--"])
        .arg(rel)
        .output()?;
    ensure!(
        out.status.success(),
        "--base {base}: git cannot list services/ there: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8(out.stdout)?
        .lines()
        .filter_map(|s| Path::new(s).strip_prefix(rel).ok())
        .filter(|p| yaml(p))
        .filter_map(Path::file_stem)
        .map(|s| s.to_string_lossy().into_owned())
        .collect())
}
fn nonblank(v: &Value) -> bool {
    !text(v).trim().is_empty()
}
pub fn image_problem(v: &Value, strict: bool) -> Option<String> {
    static DIGEST: LazyLock<Regex> = LazyLock::new(|| Regex::new("@sha256:[0-9a-f]{64}$").unwrap());
    if v.is_null() || v == "" {
        return None;
    }
    if !nonblank(v) {
        return Some(format!("{v} is not an image reference"));
    }
    let image = text(v);
    let name = image.split('@').next()?.rsplit('/').next()?;
    if strict
        && name
            .split_once(':')
            .is_some_and(|(_, tag)| tag.eq_ignore_ascii_case("latest"))
    {
        return Some(format!(
            "'{image}' uses :latest; pin a semver tag and its @sha256 digest, or the bare digest (name@sha256:...) when the image has no version tags"
        ));
    }
    (!DIGEST.is_match(image)).then(|| format!("'{image}' is not pinned by @sha256 digest"))
}
fn images(d: &Value, strict: bool) -> Vec<String> {
    if present(d) && !d.is_object() {
        return vec!["docker must be a mapping".into()];
    }
    let mut out = vec![];
    if let Some(e) = image_problem(&d["image"], strict) {
        out.push(format!("docker.image: {e}"))
    }
    if let Some(map) = d["image_by_arch"].as_object() {
        for (k, v) in map {
            if let Some(e) = image_problem(v, strict) {
                out.push(format!("docker.image_by_arch.{k}: {e}"))
            }
        }
    }
    out
}
fn terms(t: &Value) -> Vec<String> {
    if t.is_null() {
        return vec![];
    }
    if !t.is_object() {
        return vec!["terms must be a mapping".into()];
    }
    let mut out = vec![];
    let extra: Vec<_> = t
        .as_object()
        .unwrap()
        .keys()
        .filter(|s| !matches!(s.as_str(), "url" | "checked" | "vm" | "vm_quote"))
        .collect();
    if !extra.is_empty() {
        out.push(format!(
            "terms has unknown keys {extra:?}; it takes ['checked', 'url', 'vm', 'vm_quote']"
        ))
    }
    if !referral::https(&t["url"]) {
        out.push("terms.url must be the provider's own https:// terms page".into())
    }
    let date = text(&t["checked"]);
    if date.parse::<NaiveDate>().is_err() || date.len() != 10 || date.starts_with("0000") {
        out.push("terms.checked must be the quoted date the terms were read, \"YYYY-MM-DD\"".into())
    }
    match text(&t["vm"]) {
        "allowed" => (),
        vm @ ("refused" | "ambiguous") => {
            if !nonblank(&t["vm_quote"]) {
                out.push(format!(
                    "terms.vm is {vm}: quote the clause in terms.vm_quote"
                ))
            }
        }
        _ => out.push(format!(
            "terms.vm must be one of ['allowed', 'ambiguous', 'refused'], got {}",
            t["vm"]
        )),
    }
    if t.get("vm_quote").is_some() && !nonblank(&t["vm_quote"]) {
        out.push("terms.vm_quote, when present, must be the clause as text".into())
    }
    out
}
fn live(s: &Value) -> bool {
    matches!(text(&s["status"]), "active" | "beta")
}
fn findings(s: &Value, guides: &Path, new: bool) -> Result<Vec<String>> {
    static PLATFORM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("^linux/[a-z0-9]+(/v[0-9]+)?$").unwrap());
    let d = &s["docker"];
    let mut out = images(d, true);
    if present(&d["image"]) || present(&d["image_by_arch"]) {
        let platforms = &d["platforms"];
        if !present(platforms) {
            out.push("docker.platforms must list what the registry publishes for the image".into())
        } else if !platforms.is_array() {
            out.push("docker.platforms must be a list, one platform per item".into())
        } else if let Some(p) = list(platforms).iter().find(|p| !PLATFORM.is_match(text(p))) {
            out.push(format!("docker.platforms has {p}: one platform per item, such as linux/amd64 or linux/arm/v7"))
        }
    }
    let r = &s["referral"];
    if present(r) && !r.is_object() {
        out.push("referral must be a mapping".into())
    }
    out.extend(referral::placeholders(r));
    match r["program"].as_bool(){
    None=>out.push("referral.program must say true or false: check whether the provider runs a referral programme".into()),
    Some(true) if !nonblank(&r["code"])||!nonblank(&r["signup_url"])=>out.push("referral.program is true but referral.code or referral.signup_url is missing: a bare sign-up link pays nobody, so get the code before the entry ships".into()),
    Some(true) if !referral::https(&r["signup_url"])=>out.push("referral.signup_url must be an https:// link".into()),
    Some(true) if !referral::anchored(text(&r["code"]),text(&r["signup_url"]))=>out.push("referral.code must sit in referral.signup_url (a query value, a bare query key or a path segment)".into()),
    Some(false) if nonblank(&r["code"])=>out.push("referral.program is false but referral.code is set: say which one is true".into()),
    _=>()
 }
    if !live(s) && (new || !matches!(text(&s["status"]), "dead" | "dropped" | "broken")) {
        out.push(format!("status is {}: a new entry is active or beta; a dead or dropped provider is never added",s["status"]))
    }
    if s["terms"].is_null() {
        out.push(
            "terms is missing: record terms.url, terms.checked and the VM verdict terms.vm".into(),
        )
    }
    out.extend(terms(&s["terms"]));
    if !referral::https(&s["website"]) {
        out.push("website must be an https:// URL".into())
    }
    if !matches!(
        text(&s["cashout"]["method"]),
        "api" | "auto" | "manual" | "redirect"
    ) {
        out.push("cashout.method must be one of ['api', 'auto', 'manual', 'redirect']: every entry says how the money comes out".into())
    }
    if !matches!(
        text(&s["payout"]["model"]),
        "external" | "internal" | "minted" | "unknown"
    ) {
        out.push("payout.model must be one of ['external', 'internal', 'minted', 'unknown']".into())
    }
    if !nonblank(&s["disclosure"]["sells"]) || !nonblank(&s["disclosure"]["third_party_traffic"]) {
        out.push("disclosure needs at least sells and third_party_traffic".into())
    }
    if list(&s["platforms"]).is_empty() {
        out.push("platforms must list where the provider runs".into())
    }
    if live(s) && !s["rating"].is_object() {
        out.push("an active or beta entry needs a rating block (services/_ratings.yml)".into())
    }
    if let Some(slug) = s["slug"].as_str() {
        let path = guides.join(format!("{slug}.md"));
        if !path.exists() {
            out.push(format!(
                "no guide: write docs/guides/{slug}.md ({RUN} new-service-stub {slug})"
            ))
        } else if read(path)?.contains(TODO) {
            out.push(format!("docs/guides/{slug}.md still has {TODO}: redraw it from the filled entry ({RUN} new-service-stub {slug} --force)"))
        }
    }
    Ok(out)
}
fn baseline(path: &Path) -> Result<Names> {
    if !path.exists() {
        return Ok(Names::new());
    }
    Ok(read(path)?
        .lines()
        .map(|s| s.split('#').next().unwrap().trim())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect())
}
fn check(
    dir: &Path,
    guides: &Path,
    base: &Names,
    old: Option<&Names>,
) -> Result<(Vec<String>, usize)> {
    let mut seen = Names::new();
    let mut out = vec![];
    let paths = files(dir)?;
    for p in &paths {
        let raw = read(dir.join(p))?;
        let rel = p.display();
        let s: Value = match serde_norway::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                out.push(format!("{rel}: does not parse: {e}"));
                continue;
            }
        };
        if !s.is_object() {
            out.push(format!("{rel}: is not a mapping"));
            continue;
        }
        let stem = p.file_stem().unwrap().to_string_lossy();
        let slug = s["slug"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(&stem);
        seen.insert(slug.into());
        if raw.contains(TODO) {
            out.push(format!(
                "{rel}: still has {TODO} placeholders; fill them in or delete the lines"
            ))
        }
        let mut issues = terms(&s["terms"]);
        if live(&s) {
            issues.extend(images(&s["docker"], false))
        }
        let new = old.is_some_and(|set| !set.contains(slug) && !set.contains(stem.as_ref()));
        let intake = findings(&s, guides, new)?;
        if !base.contains(slug) {
            issues.extend(intake)
        } else if intake.is_empty() {
            issues.push(format!(
                "now passes every intake rule; take {slug} off {BASELINE} so it stays that way"
            ))
        }
        let mut unique = Names::new();
        for msg in issues {
            if unique.insert(msg.clone()) {
                out.push(format!("{rel}: {msg}"))
            }
        }
    }
    for slug in base.difference(&seen) {
        out.push(format!(
            "{BASELINE}: {slug} has no catalog entry; take it off the baseline"
        ))
    }
    Ok((out, paths.len()))
}
pub fn run(root: &Path, mut args: Vec<String>, code: &mut u8) -> Result<bool> {
    let mut path = |key, default: &str| -> Result<PathBuf> {
        Ok(option(&mut args, key)?
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join(default)))
    };
    let dir = path("--services", "services")?;
    let guides = path("--guides", "docs/guides")?;
    let base = baseline(&path("--baseline", "scripts/catalog_intake_baseline.txt")?)?;
    let old = option(&mut args, "--base")?
        .map(|r| before(root, &dir, &r))
        .transpose()?;
    done(&args)?;
    *code = 1;
    let (out, n) = check(&dir, &guides, &base, old.as_ref())?;
    for msg in &out {
        println!("{msg}")
    }
    if out.is_empty() {
        println!(
            "Catalog intake: every entry passes ({} on the baseline, {n} files read).",
            base.len()
        )
    } else {
        println!(
            "\n{} finding(s). See services/_schema.yml for the intake rules.",
            out.len()
        )
    }
    Ok(out.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn example() -> Value {
        json!({"name":"Example","slug":"example","category":"bandwidth","status":"beta","website":"https://example.com","description":"Pays for bandwidth.","referral":{"program":true,"signup_url":"https://example.com/?ref=CODE1","code":"CODE1"},"terms":{"url":"https://example.com/terms","checked":"2026-12-09","vm":"allowed"},"docker":{"image":format!("example/node:1.2.3@sha256:{}","a".repeat(64)),"platforms":["linux/amd64"]},"cashout":{"method":"redirect"},"payout":{"model":"internal"},"disclosure":{"sells":"Bandwidth.","third_party_traffic":"Yes. Buyers route traffic through you."},"platforms":["docker"],"rating":{"reviewed_on":"2026-12-09","verdicts":{}}})
    }
    #[test]
    fn each_required_fact_can_fail() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        assert!(
            findings(&example(), dir, true)?
                .join(" ")
                .contains("no guide")
        );
        fs::write(dir.join("example.md"), "# Example")?;
        assert!(findings(&example(), dir, true)?.is_empty());
        for (ptr, value, message) in [
            ("/website", json!("http://example.com"), "website"),
            ("/cashout", Value::Null, "cashout.method"),
            ("/cashout/method", json!("invalid"), "cashout.method"),
            ("/payout", Value::Null, "payout.model"),
            ("/payout/model", json!("invalid"), "payout.model"),
            ("/disclosure/sells", json!(" "), "disclosure"),
            ("/disclosure/third_party_traffic", Value::Null, "disclosure"),
            ("/platforms", json!([]), "platforms"),
            ("/platforms", json!("docker"), "platforms"),
            ("/rating", Value::Null, "rating"),
            ("/terms", Value::Null, "terms is missing"),
            ("/terms", json!("bad"), "mapping"),
            ("/terms/url", json!("http://x.example"), "terms.url"),
            ("/terms/checked", json!("2026-02-30"), "terms.checked"),
            ("/terms/checked", json!(2026), "terms.checked"),
            ("/terms/vm", json!("maybe"), "terms.vm"),
            ("/terms/vm", json!("ambiguous"), "vm_quote"),
            ("/terms/vm", json!("refused"), "vm_quote"),
            ("/terms", json!({"vm_qoute":"typo"}), "unknown keys"),
            ("/terms", json!({"vm_quote":false}), "when present"),
            ("/referral/program", json!(1), "true or false"),
            ("/referral/program", Value::Null, "true or false"),
            ("/referral/program", json!(false), "program is false"),
            ("/referral/code", Value::Null, "pays nobody"),
            (
                "/referral/signup_url",
                json!("https://example.com/?ref=CODE12"),
                "must sit",
            ),
            (
                "/referral/signup_url",
                json!("http://example.com/CODE1"),
                "https",
            ),
            ("/referral/code", json!("pending"), "placeholder"),
            ("/docker/image", json!("repo/image:latest"), ":latest"),
            ("/docker/image", json!("repo/image"), "not pinned"),
            ("/docker/image", json!("repo/image:1.2.3"), "not pinned"),
            ("/docker/image", json!(123), "not an image reference"),
            ("/docker/image", json!(["x"]), "not an image reference"),
            ("/docker/platforms", json!([]), "must list"),
            (
                "/docker/platforms",
                json!(["linux/amd64 linux/arm64"]),
                "one platform",
            ),
            ("/docker/platforms", json!(["linux/arm/vx"]), "one platform"),
            ("/docker/platforms", json!([1]), "one platform"),
            ("/docker/platforms", json!(true), "must be a list"),
            ("/docker/platforms", json!("linux/amd64"), "must be a list"),
            ("/docker/platforms", json!(7), "must be a list"),
            (
                "/docker/platforms",
                json!({"linux/arm64":1}),
                "must be a list",
            ),
            (
                "/docker",
                json!({"image_by_arch":{"arm64":"floating"}}),
                "image_by_arch.arm64",
            ),
            ("/status", Value::Null, "never added"),
        ] {
            let mut s = example();
            *s.pointer_mut(ptr).unwrap() = value;
            let issues = findings(&s, dir, true)?;
            assert!(issues.join(" ").contains(message), "{ptr}: {issues:?}")
        }
        let mut s = example();
        s["terms"]["vm"] = "refused".into();
        s["terms"]["vm_quote"] = "No VMs.".into();
        s["referral"] = json!({"program":false});
        s["docker"]["platforms"] = json!(["linux/amd64", "linux/arm/v7"]);
        for image in ["repo/x", "registry:5000/x:1"] {
            s["docker"]["image"] = format!("{image}@sha256:{}", "b".repeat(64)).into();
            assert!(findings(&s, dir, true)?.is_empty())
        }
        s["docker"] = Value::Null;
        assert!(findings(&s, dir, true)?.is_empty());
        for status in ["dead", "dropped", "broken"] {
            s["status"] = status.into();
            assert!(findings(&s, dir, true)?.join(" ").contains("never added"));
            assert!(findings(&s, dir, false)?.is_empty())
        }
        Ok(())
    }
    #[test]
    fn exceptions_only_shrink_and_retirement_requires_admission() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let d = temp.path();
        let path = d.join("extra/example.yaml");
        fs::create_dir(d.join("extra"))?;
        fs::write(d.join("example.md"), "ok")?;
        let mut s = example();
        let write = |s: &Value| fs::write(&path, s.to_string());
        let names = Names::from(["example".into(), "gone".into()]);
        let empty = Names::new();
        write(&s)?;
        let out = check(d, d, &names, None)?.0.join(" ");
        assert!(out.contains("take example off") && out.contains("gone has no catalog entry"));
        s["terms"] = Value::Null;
        s["docker"]["image"] = "floating".into();
        write(&s)?;
        let out = check(d, d, &names, None)?.0.join(" ");
        assert!(out.contains("not pinned") && !out.contains("terms is missing"));
        assert!(
            check(d, d, &empty, None)?
                .0
                .join(" ")
                .contains("terms is missing")
        );
        s["terms"] = json!({"vm":"incorrect"});
        write(&s)?;
        assert!(
            check(d, d, &names, None)?
                .0
                .join(" ")
                .contains("terms.vm must")
        );
        s = example();
        s["status"] = "dead".into();
        write(&s)?;
        assert!(
            check(d, d, &empty, Some(&empty))?
                .0
                .join(" ")
                .contains("never added")
        );
        assert!(check(d, d, &empty, Some(&names))?.0.is_empty());
        s["terms"] = Value::Null;
        write(&s)?;
        assert!(
            check(d, d, &empty, Some(&names))?
                .0
                .join(" ")
                .contains("terms is missing")
        );
        for bad in ["a: [", "[]"] {
            fs::write(&path, bad)?;
            assert!(!check(d, d, &empty, None)?.0.is_empty())
        }
        Ok(())
    }
    #[test]
    fn baseline_and_recent_entries() -> Result<()> {
        let root = root();
        let services = root.join("services");
        let base = baseline(&root.join("scripts/catalog_intake_baseline.txt"))?;
        let allowed: Names = include_str!("../fixtures/baseline.txt")
            .lines()
            .map(String::from)
            .collect();
        assert!(base.is_subset(&allowed));
        let c = Catalog::load(&services)?;
        for slug in [
            "antgain",
            "trees-app",
            "kryptex-etc",
            "herominers-prl",
            "herominers-quantus",
        ] {
            assert!(!base.contains(slug));
            let s = c.get(slug).unwrap();
            assert!(!String::from_utf8_lossy(s.source()).contains(TODO));
            assert!(
                findings(
                    &serde_norway::from_slice(s.source())?,
                    &root.join("docs/guides"),
                    false
                )?
                .is_empty()
            );
        }
        if root.join(".git").exists() {
            let prev = before(&root, &services, "HEAD")?;
            assert!(prev.contains("honeygain"));
            assert!(!prev.iter().any(|p| p.starts_with('_')))
        }
        let mut code = 2;
        assert!(
            run(
                &root,
                vec!["--base".into(), "no-such-commit-z2".into()],
                &mut code
            )
            .is_err()
        );
        assert_eq!(code, 2);
        Ok(())
    }
}
