use super::*;
use cashpilot_catalog::Service;
use chrono::{Local, NaiveDate};
use std::{cmp::Reverse, fmt::Write};

const PAGE: &str = "docs/ratings.md";
const BEGIN: &str = "<!-- BEGIN GENERATED: ratings -->";
const END: &str = "<!-- END GENERATED: ratings -->";
fn cell(v: &Value) -> String {
    text(v)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('|', "\\|")
}
fn method(out: &mut String, rules: &Value) -> Result<()> {
    out.push_str("## The criteria\n\n| Criterion | The question | Good | Fair | Poor |\n|---|---|---|---|---|\n");
    for row in list(&rules["criteria"]) {
        writeln!(
            out,
            "| {} |",
            ["title", "question", "good", "fair", "poor"]
                .map(|k| cell(&row[k]))
                .join(" | ")
        )?;
    }
    let pts = &rules["points"];
    writeln!(
        out,
        "\nEach verdict scores points: good {}, fair {}, poor {}, unknown {}. Unknown scores the same as poor, so a provider we could not check is graded as cautiously as one with bad evidence.\n\n| Grade | Share of the maximum score |\n|---|---|",
        pts["good"], pts["fair"], pts["poor"], pts["unknown"]
    )?;
    for b in list(&rules["bands"]) {
        writeln!(
            out,
            "| {} | {}% or more |",
            text(&b["grade"]),
            b["min_percent"]
        )?
    }
    out.push_str("\nCeilings, applied whatever the score:\n\n");
    for cap in list(&rules["caps"]) {
        writeln!(
            out,
            "- **Capped at {}.** {}",
            text(&cap["max_grade"]),
            cell(&cap["reason"])
        )?
    }
    out.push_str("\nWhat evidence a con or pro can use:\n\n");
    for (k, v) in rules["kinds"]
        .as_object()
        .context("rating kinds must be a mapping")?
    {
        writeln!(out, "- `{k}`: {}", cell(v))?
    }
    Ok(())
}
fn provider(out: &mut String, s: &Value, r: &Value) -> Result<()> {
    let slug = text(&s["slug"]);
    let name = text(&s["name"]);
    writeln!(
        out,
        "<a id=\"{slug}\"></a>\n\n### {name}\n\n**Grade {}**, {} of {} points, {} of {} criteria unchecked, reviewed {}. Setup guide: [{name}](guides/{slug}.md).\n",
        text(&r["grade"]),
        r["score"],
        r["max"],
        r["unknown_count"],
        list(&r["verdicts"]).len(),
        text(&r["reviewed_on"])
    )?;
    let pv = &s["payout_verified"];
    if present(&pv["quarter"]) && present(&pv["method"]) {
        writeln!(
            out,
            "**Last confirmed payout:** {} ({}).\n",
            text(&pv["quarter"]),
            text(&pv["method"])
        )?
    }
    for cap in list(&r["caps"]) {
        writeln!(
            out,
            "- Capped at {}: {}",
            text(&cap["max_grade"]),
            cell(&cap["reason"])
        )?
    }
    if present(&r["caps"]) {
        out.push('\n')
    }
    out.push_str("| Criterion | Verdict | Note |\n|---|---|---|\n");
    for v in list(&r["verdicts"]) {
        let verdict = match text(&v["verdict"]) {
            "good" => "Good",
            "fair" => "Fair",
            "poor" => "Poor",
            _ => "Unknown",
        };
        writeln!(
            out,
            "| {} | {verdict} | {} |",
            cell(&v["title"]),
            cell(&r["notes"][text(&v["key"])])
        )?;
    }
    for (key, label) in [("cons", "Cons"), ("pros", "Pros")] {
        writeln!(out, "\n**{label}**\n")?;
        if list(&r[key]).is_empty() {
            out.push_str("- None found.\n")
        }
        for item in list(&r[key]) {
            write!(out, "- {}", cell(&item["text"]))?;
            let date = text(&item["checked_on"]);
            if let Some(url) = item["source"].as_str().filter(|s| !s.is_empty()) {
                write!(out, " [Source]({url}), checked {date}.")?
            } else if !date.is_empty() {
                write!(out, " Checked {date}.")?
            }
            out.push('\n')
        }
    }
    if present(&s["incidents"]) {
        out.push_str("\n**Notable incidents**\n\n");
        for i in list(&s["incidents"]) {
            writeln!(
                out,
                "- **{} — {}**: {} [Source]({}).",
                text(&i["date"]),
                cell(&i["title"]),
                cell(&i["summary"]),
                text(&i["source_url"])
            )?
        }
    }
    out.push('\n');
    Ok(())
}
fn render(src: &str, c: &Catalog, rules: &Value) -> Result<String> {
    let (head, tail) = src
        .split_once(BEGIN)
        .and_then(|(h, r)| r.split_once(END).map(|(_, t)| (h, t)))
        .with_context(|| format!("{PAGE}: the {BEGIN} / {END} markers are missing"))?;
    let mut out = format!("{head}{BEGIN}\n\n");
    method(&mut out, rules)?;
    let mut rows: Vec<&Service> = c
        .visible()
        .filter(|s| s.rating()["rated"] == true)
        .collect();
    rows.sort_by_cached_key(|s| {
        (
            text(&s.rating()["grade"]).to_owned(),
            Reverse(s.rating()["score"].as_u64()),
            text(&s.data()["name"]).to_lowercase(),
        )
    });
    out.push_str("\n## All providers\n\n<div class=\"ratings-summary\" markdown>\n\n| Provider | Grade | Score | Unchecked | Worst con | Reviewed |\n|---|:---:|:---:|:---:|---|---|\n");
    for s in &rows {
        let r = s.rating();
        let worst = list(&r["cons"])
            .first()
            .map_or_else(|| "None found".into(), |i| cell(&i["text"]))
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let title = worst.replace('"', "&quot;").replace('\'', "&#x27;");
        writeln!(
            out,
            "| <a href=\"#{}\">{}</a> | {} | {} of {} | {} | <span class=\"ratings-con\" title=\"{title}\">{worst}</span> | {} |",
            s.slug(),
            cell(&s.data()["name"]),
            text(&r["grade"]),
            r["score"],
            r["max"],
            r["unknown_count"],
            text(&r["reviewed_on"])
        )?;
    }
    out.push_str("\n</div>\n\n## Provider details\n\n");
    for s in rows {
        provider(&mut out, s.data(), s.rating())?
    }
    write!(out, "{END}{tail}")?;
    Ok(out)
}
// Runtime validation drops malformed rating blocks. CI also requires a note
// for every verdict and rejects evidence dated after the current day.
fn problems(s: &Service, today: NaiveDate) -> Vec<String> {
    let mut errors = vec![];
    let r = s.rating();
    if r["rated"] != true {
        let raw: Value = serde_norway::from_slice(s.source()).unwrap_or_default();
        errors.push(
            if raw["requirements"]
                .get("container_prohibited")
                .is_some_and(|v| !v.is_boolean())
            {
                "requirements.container_prohibited must be true or false"
            } else if raw.get("rating").is_none() {
                "not rated"
            } else {
                "invalid rating: check verdicts, evidence and review date"
            }
            .into(),
        );
        return errors;
    }
    let future = |v: &Value| text(v).parse::<NaiveDate>().is_ok_and(|d| d > today);
    if future(&r["reviewed_on"]) {
        errors.push("rating.reviewed_on is in the future".into())
    }
    for section in ["cons", "pros"] {
        for (i, item) in list(&r[section]).iter().enumerate() {
            if future(&item["checked_on"]) {
                errors.push(format!("rating.{section}[{i}].checked_on is in the future"))
            }
        }
    }
    let missing: Vec<_> = list(&r["verdicts"])
        .iter()
        .map(|v| text(&v["key"]))
        .filter(|k| text(&r["notes"][*k]).trim().is_empty())
        .collect();
    if !missing.is_empty() {
        errors.push(format!(
            "rating.notes has no note for {missing:?}; every row needs one"
        ))
    }
    errors
}
pub fn run(root: &Path, c: &Catalog, check: bool) -> Result<bool> {
    let today = Local::now().date_naive();
    let mut bad = false;
    for s in c.visible() {
        for e in problems(s, today) {
            println!("Rating problem: {}: {e}", s.slug());
            bad = true
        }
    }
    for s in c.visible() {
        if let Ok(date) = text(&s.rating()["reviewed_on"]).parse::<NaiveDate>()
            && (today - date).num_days() > 365
        {
            println!(
                "Review is over 365 days old: {} (reviewed {date})",
                s.slug()
            )
        }
    }
    let path = root.join(PAGE);
    let src = read(&path)?;
    let rules = serde_norway::from_str(&read(root.join("services/_ratings.yml"))?)?;
    let want = render(&src, c, &rules)?;
    if check {
        if bad {
            return Ok(false);
        }
        if src != want {
            println!("{PAGE} is out of date. Run: {RUN} generate-ratings-page");
            return Ok(false);
        }
        println!("{PAGE} matches the catalog.");
    } else if src != want {
        fs::write(path, want)?;
        println!("{PAGE} updated.")
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn container_prohibition_must_be_a_boolean_before_grading() -> Result<()> {
        let services = root().join("services");
        let path = Path::new("bandwidth/earnapp.yml");
        let source = read(services.join(path))?;
        let rules = fs::read(services.join("_ratings.yml"))?;
        let field = "container_prohibited: true";
        assert!(source.contains(field));
        for value in ["true", "false", "yes", "{source: docs}", "null", "1"] {
            let raw = source.replacen(field, &format!("container_prohibited: {value}"), 1);
            let catalog = Catalog::load_entries([(path.to_owned(), raw.as_bytes())], Some(&rules))?;
            let service = catalog.get("earnapp").unwrap();
            let valid = matches!(value, "true" | "false");
            assert_eq!(service.rating()["rated"], valid, "{value}");
            let errors = problems(service, Local::now().date_naive());
            if valid {
                assert!(errors.is_empty(), "{value}: {errors:?}");
            } else {
                assert_eq!(
                    errors,
                    ["requirements.container_prohibited must be true or false"]
                );
            }
        }
        Ok(())
    }

    #[test]
    fn full_page_is_current_and_hand_edits_are_detected() -> Result<()> {
        let root = root();
        let c = Catalog::load(root.join("services"))?;
        let page = read(root.join(PAGE))?;
        let rules = serde_norway::from_str(&read(root.join("services/_ratings.yml"))?)?;
        let edited = page.replacen("## The criteria", "## Changed", 1);
        assert_ne!(page, edited);
        assert_eq!(render(&edited, &c, &rules)?, page);
        assert!(render("", &c, &rules).is_err());
        let mut out = String::new();
        let s = json!({"slug":"example","name":"Example","incidents":[{"date":"2026-05-01","title":"Payout delay","source_url":"https://example.com/delay","summary":"Payouts paused for 3 days."}],"payout_verified":{"quarter":"2026-Q4","method":"fiat"}});
        let r = json!({"cons":[{"text":"The pool charges a fee.","checked_on":"2026-11-29"}]});
        provider(&mut out, &s, &r)?;
        for s in [
            "**Last confirmed payout:** 2026-Q4 (fiat).",
            "The pool charges a fee. Checked 2026-11-29.",
            "**Notable incidents**",
            "**2026-05-01 — Payout delay**: Payouts paused for 3 days. [Source](https://example.com/delay).",
        ] {
            assert!(out.contains(s))
        }
        Ok(())
    }
    #[test]
    fn strict_gate_rejects_future_invalid_missing_and_unexplained_ratings() -> Result<()> {
        let services = root().join("services");
        let c = Catalog::load(&services)?;
        let src = c
            .visible()
            .find(|s| {
                list(&s.rating()["cons"]).iter().any(|v| {
                    s.rating()["verdicts"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|k| k["key"] == v["criterion"] && k["verdict"] == "poor")
                })
            })
            .unwrap();
        let source: Value = serde_norway::from_slice(src.source())?;
        let rules = fs::read(services.join("_ratings.yml"))?;
        let check = |s: &Value| -> Result<Vec<String>> {
            let raw = s.to_string();
            let catalog =
                Catalog::load_entries([(src.path().to_owned(), raw.as_bytes())], Some(&rules))?;
            Ok(problems(
                catalog.get(src.slug()).unwrap(),
                Local::now().date_naive(),
            ))
        };
        assert!(check(&source)?.is_empty());
        let mut s = source.clone();
        s["rating"]["grade"] = "A".into();
        assert!(!check(&s)?.is_empty());
        let mut s = source.clone();
        s.as_object_mut().unwrap().shift_remove("rating");
        assert_eq!(check(&s)?, ["not rated"]);
        let mut s = source.clone();
        s["rating"]["reviewed_on"] = "2999-01-01".into();
        assert!(check(&s)?.join(" ").contains("future"));
        let mut s = source.clone();
        s["rating"]["cons"][0]["checked_on"] = "2999-01-01".into();
        assert!(check(&s)?.join(" ").contains("future"));
        let mut s = source.clone();
        let key = source["rating"]["verdicts"]
            .as_object()
            .unwrap()
            .iter()
            .find(|(_, v)| v.as_str() == Some("poor"))
            .unwrap()
            .0;
        s["rating"]["notes"]
            .as_object_mut()
            .unwrap()
            .shift_remove(key);
        assert!(check(&s)?.join(" ").contains("every row needs one"));
        Ok(())
    }
}
