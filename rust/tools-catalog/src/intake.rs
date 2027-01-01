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
