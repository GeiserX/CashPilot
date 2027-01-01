use super::*;
use cashpilot_catalog::Service;
use cashpilot_collectors::PROVIDERS;
use regex::Regex;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

pub const CATEGORIES: [&str; 6] = [
    "bandwidth",
    "depin",
    "compute",
    "storage",
    "mining",
    "sensors",
];
type Counts = BTreeMap<&'static str, usize>;
const SECTIONS: [(&str, &str); 4] = [
    (
        "docker-services",
        "Bandwidth, DePIN, storage and sensor earners in Docker",
    ),
    (
        "extension-services",
        "Browser extensions, apps, and self-managed nodes, tracked",
    ),
    ("gpu-services", "GPU compute, tracked"),
    ("mining-services", "Crypto mining"),
];

fn section(s: &Service) -> usize {
    match s.category() {
        "compute" => 2,
        "mining" => 3,
        _ => usize::from(!present(&s.data()["docker"]["image"])),
    }
}
fn pinned(image: &str) -> bool {
    image.contains("@sha256:")
        || image
            .rsplit('/')
            .next()
            .unwrap()
            .split_once(':')
            .is_some_and(|(_, tag)| !tag.is_empty() && !tag.to_lowercase().contains("latest"))
}
// Count refusals for a second copy with its own network namespace.
fn refuses_proxy(s: &Value) -> bool {
    let d = &s["docker"];
    let req = &s["requirements"];
    present(&req["container_prohibited"])
        || present(&req["proxy_prohibited"])
        || d["network_mode"] == "host"
        || present(&d["ports"])
        || list(&d["volumes"])
            .iter()
            .any(|v| text(v).starts_with(['/', '.', '~', '$']))
        || present(&d["gpu"])
        || d["serial_devices"] == true
        || list(&d["devices"])
            .iter()
            .any(|v| text(v).split(':').next().unwrap().trim_end_matches('/') != "/dev/net/tun")
        || list(&d["cap_add"]).iter().any(|v| {
            matches!(
                text(v).trim().to_uppercase().trim_start_matches("CAP_"),
                "SYS_ADMIN" | "ALL"
            )
        })
}
fn counts(c: &Catalog) -> Counts {
    let mut out = Counts::from([
        ("catalogued", c.services().len()),
        ("collectors", PROVIDERS.len()),
        ("live", 0),
        ("active", 0),
        ("beta", 0),
        ("docker", 0),
        ("extension", 0),
        ("gpu", 0),
        ("mining_pools", 0),
        ("manual_miners", 0),
        ("collectors_live", 0),
        ("pinned", 0),
        ("digest_pinned", 0),
        ("noproxy", 0),
    ]);
    out.extend(CATEGORIES.map(|k| (k, 0)));
    let mut groups = BTreeSet::new();
    for svc in c.visible() {
        let s = svc.data();
        groups.insert(svc.category());
        let image = text(&s["docker"]["image"]);
        let kind = match section(svc) {
            1 => "extension",
            2 => "gpu",
            3 if image.is_empty() && s["collector"]["type"] == "api" => "mining_pools",
            3 if image.is_empty() => "manual_miners",
            _ => {
                for (key, b) in [
                    ("pinned", pinned(image)),
                    ("digest_pinned", image.contains("@sha256:")),
                    ("noproxy", refuses_proxy(s)),
                ] {
                    *out.get_mut(key).unwrap() += usize::from(b);
                }
                "docker"
            }
        };
        for key in ["live", kind, svc.status(), svc.category()] {
            if let Some(n) = out.get_mut(key) {
                *n += 1
            }
        }
    }
    out.insert(
        "collectors_live",
        PROVIDERS
            .iter()
            .filter(|p| c.get(p.slug).is_some_and(Service::visible))
            .count(),
    );
    out.insert("groups", groups.len());
    out.insert("retired", out["catalogued"] - out["live"]);
    out.insert(
        "tracked",
        out["extension"] + out["gpu"] + out["mining_pools"],
    );
    out
}
fn stats(v: &Counts) -> Result<String> {
    let categories: serde_json::Map<String, Value> = CATEGORIES
        .into_iter()
        .map(|k| (k.to_owned(), v[k].into()))
        .collect();
    let doc = json!({"earners":v["live"],"docker_one_click":v["docker"],"balance_collectors":v["collectors_live"],"active":v["active"],"beta":v["beta"],"catalogued":v["catalogued"],"retired":v["retired"],"categories":categories});
    Ok(serde_json::to_string_pretty(&doc)? + "\n")
}
fn link(s: &Value) -> String {
    let signup = text(&s["referral"]["signup_url"]);
    let url = if signup.is_empty() {
        text(&s["website"])
    } else {
        signup
    };
    let name = s["name"].as_str().unwrap_or(text(&s["slug"]));
    let mut item = format!("[{name}]({url})");
    if present(&s["requirements"]["container_prohibited"]) {
        item.push_str(" \\*")
    }
    if present(&s["payout_unverified"]) {
        item.push_str(" †")
    }
    item
}
fn render(mut src: String, c: &Catalog, v: &Counts) -> Result<String> {
    let n = v["live"];
    let badge = format!(
        r##"<a href="#supported-services"><img alt="{n} earners" src="https://img.shields.io/badge/earners-{n}-2ea44f?style=flat-square"></a>"##
    );
    let mut blocks = vec![("earners-badge", badge)];
    for (i, (key, label)) in SECTIONS.into_iter().enumerate() {
        let mut rows: Vec<_> = c.visible().filter(|s| section(s) == i).collect();
        rows.sort_by_cached_key(|s| {
            let priority = s.data()["priority"].as_u64();
            (
                priority.is_none(),
                priority,
                text(&s.data()["name"]).to_lowercase(),
            )
        });
        let links = rows
            .iter()
            .map(|s| link(s.data()))
            .collect::<Vec<_>>()
            .join(", ");
        blocks.push((key, format!("**{label} ({}):** {links}", rows.len())));
    }
    for (key, body) in blocks {
        let begin = format!("<!-- BEGIN GENERATED: {key} -->");
        let end = format!("<!-- END GENERATED: {key} -->");
        let Some((head, tail)) = src
            .split_once(&begin)
            .and_then(|(h, r)| r.split_once(&end).map(|(_, t)| (h, t)))
        else {
            bail!(
                "README is missing the {key} markers. Add:\n  {begin}\n  {end}\naround the list so it can be generated."
            )
        };
        src = format!("{head}{begin}\n{body}\n{end}{tail}");
    }
    Ok(src)
}
fn replace_counts(src: &str, v: &Counts, name: &str) -> Result<String> {
    for (i, line) in src.lines().enumerate() {
        let trimmed = line.trim_start_matches(' ');
        ensure!(
            line.len() - trimmed.len() > 3 || !trimmed.starts_with("<!-- n:"),
            "{name}:{}: a line must not start with a count marker; put a word before it",
            i + 1
        );
    }
    let mut out = String::new();
    let mut last = 0;
    for cap in Regex::new(r"<!-- n:(\w+) -->\d*<!-- /n -->")?.captures_iter(src) {
        let key = &cap[1];
        let m = cap.get(0).unwrap();
        let n = v.get(key).with_context(|| {
            format!(
                "{name}: unknown count marker n:{key}; known: {}",
                v.keys().copied().collect::<Vec<_>>().join(", ")
            )
        })?;
        out.push_str(&src[last..m.start()]);
        out.push_str(&format!("<!-- n:{key} -->{n}<!-- /n -->"));
        last = m.end();
    }
    out.push_str(&src[last..]);
    Ok(out)
}
pub fn run(root: &Path, c: &Catalog, check: bool) -> Result<bool> {
    let values = counts(c);
    let mut paths = vec![
        "README.md",
        "docs/index.md",
        "docs/getting-started.md",
        "docs/comparison.md",
        "docs/security-defaults.md",
        "CLAUDE.md",
        "ROADMAP.md",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect::<Vec<_>>();
    let mut locales = vec![];
    for e in fs::read_dir(root.join("docs/i18n"))? {
        let p = Path::new("docs/i18n")
            .join(e?.file_name())
            .join("getting-started.md");
        if root.join(&p).is_file() {
            locales.push(p)
        }
    }
    locales.sort();
    paths.extend(locales);
    let mut stale = vec![];
    for p in paths {
        let src = read(root.join(&p))?;
        let doc = if p == Path::new("README.md") {
            render(src.clone(), c, &values)?
        } else {
            src.clone()
        };
        let name = p.display().to_string();
        let new = replace_counts(&doc, &values, &name)?;
        if new != src {
            stale.push(name);
            if !check {
                fs::write(root.join(p), new)?
            }
        }
    }
    let path = "docs/catalog-stats.json";
    let published = stats(&values)?;
    if !root.join(path).is_file() || read(root.join(path))? != published {
        stale.push(path.to_owned());
        if !check {
            fs::write(root.join(path), published)?
        }
    }
    if stale.is_empty() {
        println!("README service lists and doc counts are up to date.")
    } else if check {
        bail!(
            "Out of date with the catalog: {}\nRun: {RUN} generate-readme-tables",
            stale.join(", ")
        )
    } else {
        println!("Regenerated: {}", stale.join(", "))
    }
    Ok(true)
}
