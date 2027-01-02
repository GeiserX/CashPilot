use super::*;
use chrono::Local;
use regex::Regex;
use std::{collections::BTreeSet, fmt::Write};
use url::Url;

fn display(v: &Value) -> String {
    match v {
        Value::Null => "Not documented".into(),
        Value::Bool(true) => "Yes".into(),
        Value::Bool(false) => "No".into(),
        Value::String(s) => s.clone(),
        Value::Number(n) if n.as_f64() == Some(0.) => "Unlimited".into(),
        _ => v.to_string(),
    }
}
fn guide(s: &Value) -> String {
    let slug = text(&s["slug"]);
    let name = text(&s["name"]);
    let category = text(&s["category"]);
    let mut status = text(&s["status"]).to_owned();
    if let Some(c) = status.get_mut(..1) {
        c.make_ascii_uppercase()
    }
    let website = text(&s["website"]);
    let parsed = Url::parse(website).ok();
    let host = parsed.as_ref().and_then(Url::host_str).unwrap_or(website);
    let website_label = host.strip_prefix("www.").unwrap_or(host);
    let r = &s["referral"];
    let signup = r["signup_url"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(website);
    let mut header_note = String::new();
    let mut referral_note = String::new();
    let mut header_url = website;
    if present(&r["code"]) && present(&r["signup_url"]) {
        let note = "<small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>";
        header_note = format!("\n>\n> {note}");
        header_url = signup;
        if present(&r["code_entry"]) {
            header_note.push_str(&format!("\n>\n> When the signup asks for a referral code, type `{}`: the link does not fill it in.",text(&r["code_entry"])))
        }
        referral_note = format!("\n\n    {note}\n");
    }
    let description = text(&s["description"]).trim();
    let payment = &s["payment"];
    let mut methods = list(&payment["methods"])
        .iter()
        .map(text)
        .collect::<Vec<_>>()
        .join(", ");
    if methods.is_empty() {
        methods = "Not documented".into()
    }
    let minimum = display(&payment["minimum_payout"]);
    let req = &s["requirements"];
    let (residential_label, residential) = if req["residential_ip"] == true && req["vps_ip"] == true
    {
        (
            "Residential IP",
            "Preferred; VPS/datacenter allowed".to_owned(),
        )
    } else {
        ("Residential IP required", display(&req["residential_ip"]))
    };
    let vps = display(&req["vps_ip"]);
    let per_account = display(&req["devices_per_account"]);
    let per_ip = display(&req["devices_per_ip"]);
    format!(
        include_str!("template.in"),
        name = name,
        category = category,
        status = status,
        website_label = website_label,
        header_url = header_url,
        header_note = header_note,
        description = description,
        methods = methods,
        minimum = minimum,
        residential_label = residential_label,
        residential = residential,
        vps = vps,
        per_account = per_account,
        per_ip = per_ip,
        signup = signup,
        referral_note = referral_note,
        slug = slug
    )
}
pub fn stub(root: &Path, mut args: Vec<String>, code: &mut u8) -> Result<bool> {
    let force = flag(&mut args, "--force");
    let [slug] = args.as_slice() else {
        bail!("Usage: new-service-stub <slug> [--force]")
    };
    *code = 1;
    let c = Catalog::load(root.join("services"))?;
    let service = c.get(slug).with_context(|| {
        format!("No catalog entry for '{slug}'. Write services/<category>/{slug}.yml first.")
    })?;
    let path = root.join("docs/guides").join(format!("{slug}.md"));
    ensure!(
        force || !path.exists(),
        "{} already exists; pass --force to overwrite.",
        path.display()
    );
    fs::write(&path, guide(service.data()))?;
    println!("Wrote {}", path.display());
    Ok(true)
}
fn entry(
    root: &Path,
    category: &str,
    slug: &str,
    name: &str,
    image: &str,
    today: &str,
) -> Result<String> {
    let rules: Value = serde_norway::from_str(&read(root.join("services/_ratings.yml"))?)?;
    let keys = list(&rules["criteria"]).iter().map(|v| text(&v["key"]));
    let todo = "TODO(scaffold)";
    let verdicts = keys
        .clone()
        .map(|k| format!("    {k}: unknown"))
        .collect::<Vec<_>>()
        .join("\n");
    let notes = keys
        .map(|k| format!("    {k}: \"{todo}: what was searched, and what was found\""))
        .collect::<Vec<_>>()
        .join("\n");
    let mining_block = if category == "mining" {
        format!(include_str!("mining_block.in"), todo = todo)
    } else {
        String::new()
    };
    let hosting_note = if category == "mining" && !image.is_empty() {
        format!(include_str!("hosting_note.in"), todo = todo)
    } else {
        String::new()
    };
    let (platforms, app_platforms) = if image.is_empty() {
        ("", "")
    } else {
        (
            "\"TODO(scaffold): linux/amd64, linux/arm64 or both, as the image manifest lists\"",
            "docker",
        )
    };
    Ok(format!(
        include_str!("yaml_template.in"),
        name_yaml = serde_json::to_string(name)?,
        category = category,
        slug = slug,
        todo = todo,
        image = image,
        platforms = platforms,
        app_platforms = app_platforms,
        mining_block = mining_block,
        hosting_note = hosting_note,
        today = today,
        verdicts = verdicts,
        notes = notes
    ))
}
pub fn new_service(root: &Path, mut args: Vec<String>, code: &mut u8) -> Result<bool> {
    let name = option(&mut args, "--name")?.context("--name is required")?;
    let image = option(&mut args, "--image")?.unwrap_or_default();
    let dest = option(&mut args, "--root")?
        .map(PathBuf::from)
        .unwrap_or_else(|| root.to_owned());
    let [category, slug] = args.as_slice() else {
        bail!("Usage: new-service <category> <slug> --name NAME [--image IMAGE]")
    };
    ensure!(
        readme::CATEGORIES.contains(&category.as_str()),
        "unknown category {category}"
    );
    ensure!(
        Regex::new("^[a-z0-9]+(-[a-z0-9]+)*$")?.is_match(slug),
        "slug '{slug}' must be lowercase letters and digits joined by single hyphens"
    );
    let services = dest.join("services");
    for file in intake::files(&services)? {
        ensure!(
            file.file_stem().unwrap() != slug.as_str(),
            "services/{} already exists",
            file.display()
        )
    }
    if let Some(e) = intake::image_problem(&Value::from(image.clone()), true) {
        bail!("{e}")
    }
    let yaml = services.join(category).join(format!("{slug}.yml"));
    let id = slug.replace('-', "_");
    let test = dest.join(format!("rust/tools-catalog/tests/service_{id}.rs"));
    let guide = dest.join(format!("docs/guides/{slug}.md"));
    for p in [&test, &guide] {
        ensure!(
            !p.exists(),
            "{} already exists",
            p.strip_prefix(&dest)?.display()
        )
    }
    *code = 1;
    let raw = entry(
        root,
        category,
        slug,
        &name,
        &image,
        &Local::now().date_naive().to_string(),
    )?;
    let test_body = format!(
        r#"use cashpilot_catalog::Catalog;
use std::path::Path;

#[test]
fn service_{id}_is_admitted() {{
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let catalog = Catalog::load(root.join("services")).unwrap();
    let service = catalog.get("{slug}").unwrap();
    assert_eq!(service.category(), "{category}");
    assert!(!String::from_utf8_lossy(service.source()).contains("TODO(scaffold)"));
    let baseline =
        std::fs::read_to_string(root.join("scripts/catalog_intake_baseline.txt")).unwrap();
    assert!(!baseline.lines().any(|line| line.trim() == service.slug()));
}}
"#
    );
    fs::create_dir_all(yaml.parent().unwrap())?;
    fs::create_dir_all(test.parent().unwrap())?;
    fs::write(&yaml, raw)?;
    fs::write(&test, test_body)?;
    let mut written = vec![yaml, test];
    if dest == root {
        stub(root, vec![slug.clone()], code)?;
        written.push(guide)
    }
    for path in written {
        println!("Wrote {}", path.strip_prefix(&dest)?.display())
    }
    println!(
        "\nNext: fill in every TODO(scaffold) in the entry, then run\n  {RUN} new-service-stub {slug} --force\n  {RUN} check-catalog-intake\n  python scripts/catalog_i18n.py && {RUN} generate-readme-tables && {RUN} sync-docs-nav"
    );
    Ok(true)
}

fn needs(s: &Value) -> String {
    let r = &s["requirements"];
    let mut parts = vec![];
    if present(&r["gpu"]) {
        parts.push("GPU".into())
    }
    if present(&r["residential_ip"]) {
        parts.push(
            if r["vps_ip"] == true {
                "Residential IP preferred"
            } else {
                "Residential IP"
            }
            .into(),
        )
    }
    for (key, prefix) in [("min_storage", "Storage "), ("min_bandwidth", "")] {
        if present(&r[key]) && !display(&r[key]).trim().is_empty() {
            parts.push(format!("{prefix}{}", display(&r[key])))
        }
    }
    if s["docker"]["serial_devices"] == true {
        parts.push("USB receiver".into())
    }
    if parts.is_empty() {
        "—".into()
    } else {
        parts.join(", ")
    }
}
fn toml_key(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        s.into()
    } else {
        Value::from(s).to_string()
    }
}
fn render(c: &Catalog, config: &str) -> Result<(String, String)> {
    let services = c.services();
    ensure!(
        !services.is_empty(),
        "no services found; refusing to write an empty nav"
    );
    let groups: BTreeSet<_> = services.iter().map(|s| s.category()).collect();
    for group in &groups {
        ensure!(
            readme::CATEGORIES.contains(group),
            "categories with no entry in CATEGORY_TITLES, so their guides would be dropped: {group}"
        )
    }
    let mut index = format!(
        include_str!("guide_index.in"),
        count = services.len(),
        groups = groups.len()
    );
    index.push('\n');
    let mut nav =
        String::from("  { \"Service guides\" = [\n      { Overview = \"guides/index.md\" },\n");
    for (key, title) in readme::CATEGORIES.into_iter().zip([
        "Bandwidth Sharing",
        "DePIN",
        "GPU Compute",
        "Storage",
        "Mining",
        "Sensors",
    ]) {
        let mut rows: Vec<_> = services.iter().filter(|s| s.category() == key).collect();
        if rows.is_empty() {
            continue;
        }
        rows.sort_by_cached_key(|s| text(&s.data()["name"]).to_lowercase());
        writeln!(nav, "      {{ {} = [", toml_key(title))?;
        writeln!(
            index,
            "## {title}\n\n| Service | Needs | Runs as | Minimum payout | Status |\n|---|---|---|---|---|"
        )?;
        for row in rows {
            let s = row.data();
            let name = text(&s["name"]);
            let slug = row.slug();
            writeln!(
                nav,
                "          {{ {} = \"guides/{slug}.md\" }},",
                toml_key(name)
            )?;
            let runs = if !text(&s["docker"]["image"]).trim().is_empty() {
                "Docker"
            } else if key != "mining" {
                "App only"
            } else if s["collector"]["type"] == "api" {
                "Tracked pool"
            } else {
                "External miner"
            };
            let min = &s["payment"]["minimum_payout"];
            let value = display(min);
            let payout = if present(min) && !value.trim().is_empty() {
                value.trim()
            } else {
                "—"
            };
            writeln!(
                index,
                "| [{name}]({slug}.md) | {} | {runs} | {payout} | {} |",
                needs(s),
                row.status()
            )?;
        }
        nav.push_str("        ] },\n");
        index.push('\n');
    }
    nav.push_str("    ] },\n");
    index.push_str("## Not a service guide\n\n- [Prometheus metrics](prometheus-metrics.md) — what CashPilotClub exports for scraping.\n- [Livepeer Open Pool](livepeer-open-pool.md) — guide only; why CashPilotClub does not deploy it as a catalog container.\n");
    let pattern = Regex::new(r#"(?m)^  \{ "Service guides" = \[\n(?:.*\n)*?^    \] \},\n"#)?;
    ensure!(
        pattern.is_match(config),
        "zensical.toml has no '  {{ \"Service guides\" = [' section to replace"
    );
    Ok((
        index,
        pattern.replace(config, regex::NoExpand(&nav)).into_owned(),
    ))
}
pub fn nav(root: &Path, c: &Catalog, check: bool) -> Result<bool> {
    let config = read(root.join("zensical.toml"))?;
    let (index, updated) = render(c, &config)?;
    for file in fs::read_dir(root.join("docs/guides"))? {
        let p = file?.path();
        if p.extension().is_some_and(|ext| ext == "md") {
            let slug = p.file_stem().unwrap().to_string_lossy();
            ensure!(
                matches!(
                    slug.as_ref(),
                    "index" | "prometheus-metrics" | "livepeer-open-pool"
                ) || c.get(&slug).is_some(),
                "guides with no catalog entry, so they cannot be placed: {slug}"
            );
        }
    }
    let mut stale = vec![];
    for (file, content) in [("docs/guides/index.md", index), ("zensical.toml", updated)] {
        let path = root.join(file);
        if read(&path)? != content {
            stale.push(file);
            if !check {
                fs::write(path, content)?
            }
        }
    }
    let n = c.services().len();
    if check {
        if !stale.is_empty() {
            println!(
                "Out of date with the catalog: {}\nRun: {RUN} sync-docs-nav",
                stale.join(", ")
            );
            return Ok(false);
        }
        println!("Up to date: {n} services.");
    } else if stale.is_empty() {
        println!("Already up to date.")
    } else {
        println!("Wrote nav and index for {n} services.")
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guide_bytes_and_disclosure() -> Result<()> {
        let root = root();
        let c = Catalog::load(root.join("services"))?;
        for (slug, want) in [
            ("honeygain", include_str!("../fixtures/honeygain.md")),
            ("dawn", include_str!("../fixtures/dawn.md")),
            ("idlepay", include_str!("../fixtures/idlepay.md")),
        ] {
            let s = c.get(slug).unwrap().data();
            assert_eq!(guide(s), want.replace("\r\n", "\n"));
        }
        let mut both = 0;
        let mut earning = 0;
        for s in c.services() {
            let data = s.data();
            let rendered = guide(data);
            let req = &data["requirements"];
            if req["residential_ip"] == true && req["vps_ip"] == true {
                both += 1;
                let expected = "| Residential IP | Preferred; VPS/datacenter allowed |";
                let file = read(root.join(format!("docs/guides/{}.md", s.slug())))?;
                assert_eq!(
                    file.lines()
                        .filter(|l| l.starts_with("| Residential IP"))
                        .collect::<Vec<_>>(),
                    [expected]
                );
                assert!(rendered.contains(expected))
            }
            if present(&data["earnings"]["monthly_high"]) {
                earning += 1;
                assert!(!rendered.contains("(estimate)") && !rendered.contains("| Monthly"))
            }
            let r = &data["referral"];
            let header = rendered.split("## Description").next().unwrap();
            if present(&r["code"]) && present(&r["signup_url"]) {
                assert!(header.contains(text(&r["signup_url"]))&&header.contains("<small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>"))
            } else {
                assert!(!header.contains("<small>Referral link:"))
            }
            if matches!(s.slug(), "dawn" | "gradient") {
                assert_eq!(r["code_entry"], r["code"]);
                assert!(header.contains(&format!("`{}`", text(&r["code"]))))
            }
        }
        assert!(both > 0 && earning > 0);
        assert_eq!(display(&Value::Null), "Not documented");
        assert_eq!(display(&0.into()), "Unlimited");
        assert_eq!(display(&true.into()), "Yes");
        assert_eq!(display(&false.into()), "No");
        assert!(stub(&root, vec!["no-such-service".into()], &mut 2).is_err());
        assert!(stub(&root, vec!["honeygain".into()], &mut 2).is_err());
        Ok(())
    }
    #[test]
    fn nav_has_every_guide_once_and_refuses_drift() -> Result<()> {
        let root = root();
        let c = Catalog::load(root.join("services"))?;
        let config = read(root.join("zensical.toml"))?;
        let (index, nav_text) = render(&c, &config)?;
        assert!(
            index.starts_with("<!-- GENERATED")
                && index.contains(&format!("**{} services**", c.services().len()))
        );
        assert!(needs(c.get("onocoy").unwrap().data()).contains("USB receiver"));
        let nav_text = nav_text
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        let mut refs = BTreeSet::new();
        for cap in Regex::new(r"guides/([\w.-]+)\.md")?.captures_iter(&nav_text) {
            assert!(
                refs.insert(cap[1].to_string()),
                "duplicate guide {}",
                &cap[1]
            );
            assert!(root.join("docs").join(&cap[0]).is_file());
        }
        for file in fs::read_dir(root.join("docs/guides"))? {
            let path = file?.path();
            if path.extension().is_some_and(|x| x == "md") {
                let key = path.file_stem().unwrap().to_string_lossy();
                if key != "index" && key != "prometheus-metrics" {
                    assert!(refs.contains(key.as_ref()), "unlisted guide {key}");
                }
            }
        }
        assert!(index.contains("| [OCEAN](ocean.md) | — | Tracked pool |"));
        for s in c.services() {
            let p = format!("guides/{}.md", s.slug());
            assert_eq!(nav_text.matches(&p).count(), 1);
            assert!(index.contains(&format!("]({}.md)", s.slug())));
            assert!(root.join("docs").join(p).is_file())
        }
        for k in [
            "Bandwidth Sharing",
            "DePIN",
            "GPU Compute",
            "Storage",
            "Mining",
        ] {
            assert!(nav_text.contains(&format!("{{ {} = [", toml_key(k))))
        }
        assert!(render(&c, "").is_err());
        assert!(render(&Catalog::default(), &config).is_err());
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        fs::create_dir_all(dir.join("docs/guides"))?;
        fs::write(dir.join("zensical.toml"), config.replace('\n', "\r\n"))?;
        fs::write(dir.join("docs/guides/index.md"), "stale")?;
        for slug in ["honeygain", "iproyal", "traffmonetizer"] {
            let p = format!("docs/guides/{slug}.md");
            assert!(read(root.join(&p))?.contains("http"));
            fs::copy(root.join(&p), dir.join(&p))?;
        }
        assert!(!nav(dir, &c, true)?);
        assert!(nav(dir, &c, false)?);
        assert!(nav(dir, &c, true)?);
        let generated = dir.join("docs/guides/index.md");
        assert_eq!(fs::read(&generated)?, index.as_bytes());
        fs::write(generated, index.replace('\n', "\r\n"))?;
        assert!(nav(dir, &c, true)?);
        for slug in ["honeygain", "iproyal", "traffmonetizer"] {
            let p = format!("docs/guides/{slug}.md");
            assert_eq!(read(root.join(&p))?, read(dir.join(&p))?)
        }
        fs::write(dir.join("docs/guides/orphan.md"), "# Orphan")?;
        assert!(nav(dir, &c, false).is_err());
        Ok(())
    }
    #[test]
    fn scaffold_matches_source_and_rejects_duplicates() -> Result<()> {
        let root = root();
        let image = format!("example/node:1.2.3@sha256:{}", "a".repeat(64));
        let yaml = entry(
            &root,
            "mining",
            "new-miner",
            "Foo: Bar # \"Pro\"",
            &image,
            "2026-12-09",
        )?;
        assert_eq!(
            yaml,
            include_str!("../fixtures/miner.yml").replace("\r\n", "\n")
        );
        let rules = fs::read(root.join("services/_ratings.yml"))?;
        for (category, img) in [
            ("mining", image.as_str()),
            ("mining", ""),
            ("bandwidth", ""),
        ] {
            let raw = entry(&root, category, "new-miner", "New miner", img, "2026-12-09")?;
            let c = Catalog::load_entries(
                [(format!("{category}/new-miner.yml").into(), raw.as_bytes())],
                Some(&rules),
            )?;
            let s = c
                .get("new-miner")
                .context("new service failed validation")?;
            assert_eq!(s.rating()["rated"], true);
            assert_eq!(
                present(&s.data()["requirements"]["hosting_note"]),
                !img.is_empty()
            )
        }
        for slug in ["123", "on", "no", "1-0"] {
            let raw = entry(&root, "bandwidth", slug, "X", "", "2026-12-09")?;
            let data: Value = serde_norway::from_str(&raw)?;
            assert_eq!(data["slug"], slug)
        }
        let temp = tempfile::tempdir()?;
        let d = temp.path();
        let mut code = 2;
        let args = |slug: &str, img: &str| {
            vec![
                "bandwidth".into(),
                slug.into(),
                "--name".into(),
                "New Earner".into(),
                "--root".into(),
                d.display().to_string(),
                "--image".into(),
                img.into(),
            ]
        };
        assert!(new_service(&root, args("bad_slug", ""), &mut code).is_err());
        assert!(new_service(&root, args("x", "a/b:latest"), &mut code).is_err());
        assert!(!d.join("services").exists());
        assert!(new_service(&root, args("new-earner", &image), &mut code)?);
        assert!(new_service(&root, args("new-earner", ""), &mut code).is_err());
        let test = read(d.join("rust/tools-catalog/tests/service_new_earner.rs"))?;
        assert!(test.contains("fn service_new_earner_is_admitted()"));
        assert!(test.lines().all(|line| line.len() <= 100));
        assert!(!intake::run(d, vec![], &mut code)?);
        let p = d.join("services/bandwidth/new-earner.yml");
        let filled = Regex::new(r#"platforms: \["TODO\(scaffold\)[^"]*"\]"#)?
            .replace(&read(&p)?, "platforms: [linux/amd64]")
            .replace("TODO(scaffold)", "filled")
            .replace("code: \"filled\"", "code: \"CODE\"");
        fs::write(p, filled)?;
        fs::create_dir_all(d.join("docs/guides"))?;
        fs::write(d.join("docs/guides/new-earner.md"), "# New Earner")?;
        assert!(intake::run(d, vec![], &mut code)?);
        Ok(())
    }
}
