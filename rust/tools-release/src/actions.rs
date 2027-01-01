//! A missing ref or false version claim fails the audit. An outage is inconclusive.
use crate::{option, usage};
use anyhow::{Result, bail};
use regex::Regex;
use std::{
    collections::HashMap,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::LazyLock,
};

#[derive(Debug)]
struct Action {
    repo: String,
    reference: String,
    claim: Option<String>,
    location: String,
}

fn parse(path: &Path, text: &str) -> Vec<Action> {
    static USES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^\s*-?\s*uses:\s*([A-Za-z0-9._-]+/[A-Za-z0-9._-]+)(?:/[A-Za-z0-9._-]+)*@([A-Za-z0-9._/-]+)\s*(?:#\s*(v?[0-9]\S*))?"
    ).unwrap()
    });
    text.lines()
        .enumerate()
        .filter_map(|(i, line)| {
            let c = USES.captures(line)?;
            Some(Action {
                repo: c[1].into(),
                reference: c[2].into(),
                claim: c.get(3).map(|s| s.as_str().into()),
                location: format!("{}:{}", path.display(), i + 1),
            })
        })
        .collect()
}

fn collect(dir: &Path, composite: bool, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() && composite {
            collect(&path, true, files)?;
        } else if matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("yml" | "yaml")
        ) && (!composite || path.file_stem().is_some_and(|s| s == "action"))
        {
            files.push(path);
        }
    }
    Ok(())
}

fn read(dir: &Path, composite: bool) -> Result<Vec<Action>> {
    let mut files = vec![];
    collect(dir, composite, &mut files)?;
    files.sort();
    let mut actions = vec![];
    for file in files {
        actions.extend(parse(&file, &fs::read_to_string(&file)?));
    }
    Ok(actions)
}

#[derive(Clone, Debug, PartialEq)]
enum Resolution {
    Found(String),
    Missing,
    Unknown,
}

fn response(bytes: &[u8]) -> Resolution {
    let Some((body, code)) = bytes.split_last_chunk::<3>() else {
        return Resolution::Unknown;
    };
    match code {
        b"404" | b"422" => Resolution::Missing,
        [b'2', ..] => serde_json::from_slice::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v["sha"].as_str().map(|s| Resolution::Found(s.into())))
            .unwrap_or(Resolution::Unknown),
        _ => Resolution::Unknown,
    }
}

fn github(repo: &str, reference: &str) -> Result<Resolution> {
    let mut cmd = Command::new("curl");
    cmd.args([
        "-q",
        "-4",
        "-s",
        "--max-time",
        "20",
        "-w",
        "%{http_code}",
        "-A",
        "CashPilot-action-pin-check",
        "-H",
        "Accept: application/vnd.github+json",
    ]);
    let token = ["GITHUB_TOKEN", "GH_TOKEN"]
        .into_iter()
        .filter_map(|name| env::var(name).ok())
        .find(|s| !s.is_empty());
    // Pass credentials on stdin only. Never follow a redirect to another host.
    if token.is_some() {
        cmd.args(["-H", "@-"]).stdin(Stdio::piped());
    }
    let mut child = cmd
        .arg(format!(
            "https://api.github.com/repos/{repo}/commits/{reference}"
        ))
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_TOKEN")
        .stdout(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = writeln!(stdin, "Authorization: Bearer {}", token.unwrap());
    }
    let out = child.wait_with_output()?;
    Ok(if out.status.success() {
        response(&out.stdout)
    } else {
        Resolution::Unknown
    })
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Ok,
    Problem(String),
    Unknown(String),
}

fn check(action: &Action, mut resolve: impl FnMut(&str) -> Resolution) -> Verdict {
    static FULL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^v?\d+\.\d+\.\d+").unwrap());
    let Action {
        repo,
        reference,
        claim,
        ..
    } = action;
    match resolve(reference) {
        Resolution::Missing => {
            return Verdict::Problem(format!(
                "{repo}@{reference} does not exist (no such commit, tag or branch)"
            ));
        }
        Resolution::Unknown => {
            return Verdict::Unknown(
                "could not reach the GitHub API (rate limit or network)".into(),
            );
        }
        Resolution::Found(_) => {}
    }
    let Some(tag) = claim else { return Verdict::Ok };
    if reference.len() != 40
        || !reference
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Verdict::Ok;
    }
    let alternate = tag
        .strip_prefix('v')
        .map(str::to_string)
        .unwrap_or_else(|| format!("v{tag}"));
    for spelling in [tag, &alternate] {
        match resolve(spelling) {
            Resolution::Missing => continue,
            Resolution::Unknown => {
                return Verdict::Unknown(format!(
                    "ref resolves, but {tag} could not be checked (rate limit or network)"
                ));
            }
            // Major and minor tags move. Only a full version promises a particular commit.
            Resolution::Found(sha) if FULL.is_match(tag) && sha != *reference => {
                return Verdict::Problem(format!(
                    "comment claims {tag}, which is {sha}, not the pinned {reference}"
                ));
            }
            Resolution::Found(_) => return Verdict::Ok,
        }
    }
    Verdict::Problem(format!("comment claims {tag}, but {repo} has no such tag"))
}

fn audit(actions: &[Action], mut resolve: impl FnMut(&str, &str) -> Resolution) -> Result<()> {
    let mut cache = HashMap::new();
    let mut problems = vec![];
    let mut unknown = vec![];
    for a in actions {
        let verdict = check(a, |r| {
            cache
                .entry((a.repo.clone(), r.to_owned()))
                .or_insert_with(|| resolve(&a.repo, r))
                .clone()
        });
        match verdict {
            Verdict::Problem(detail) => problems.push(format!("ERROR   {}  {detail}", a.location)),
            Verdict::Unknown(detail) => unknown.push(format!(
                "UNKNOWN {}  {}@{} — {detail}",
                a.location, a.repo, a.reference
            )),
            Verdict::Ok => {}
        }
    }
    for line in problems.iter().chain(&unknown) {
        println!("{line}")
    }
    println!(
        "\n{}/{} reference(s) verified, {} problem(s), {} inconclusive",
        actions.len() - unknown.len(),
        actions.len(),
        problems.len(),
        unknown.len()
    );
    if !problems.is_empty() {
        bail!("")
    }
    Ok(())
}

pub fn run(args: &[&str]) -> Result<()> {
    let mut args = args.to_vec();
    let workflows = Path::new(option(&mut args, "--workflow-dir")?.unwrap_or(".github/workflows"));
    let composites = Path::new(option(&mut args, "--action-dir")?.unwrap_or(".github/actions"));
    if !workflows.is_dir() {
        return usage(format!("workflow dir not found: {}", workflows.display()));
    }
    let mut actions = read(workflows, false)?;
    if actions.is_empty() {
        return usage(format!(
            "no action references found in {} — refusing to report that as healthy",
            workflows.display()
        ));
    }
    if composites.is_dir() {
        actions.extend(read(composites, true)?);
    }
    match args.as_slice() {
        ["--offline"] => {
            println!(
                "{} action reference(s) parsed; nothing resolved (--offline)",
                actions.len()
            );
            Ok(())
        }
        [] => audit(&actions, |repo, r| {
            github(repo, r).unwrap_or(Resolution::Unknown)
        }),
        _ => {
            usage("usage: check-action-pins [--offline] [--workflow-dir PATH] [--action-dir PATH]")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Resolution::*;
    const SHA: &str = "60a0d83039c74a4aee543508d2ffcb1c3799cdea";
    const FAKE: &str = "60a0d83039c74a4aa971cc2a0930ae7e2fe2c8bd";

    #[test]
    fn parsing() {
        let actions = parse(
            Path::new("wf.yml"),
            &format!(
                "uses: ./local\nuses: docker://alpine\n# uses: x/y@v1\n - uses: actions/github-script@{FAKE} # v7.0.4\n uses: a/b/sub/path@v7 # intentionally pinned"
            ),
        );
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].repo, "actions/github-script");
        assert_eq!(actions[0].location, "wf.yml:4");
        assert_eq!(actions[0].claim.as_deref(), Some("v7.0.4"));
        assert_eq!(actions[0].reference, FAKE);
        assert_eq!(actions[1].repo, "a/b");
        assert_eq!(actions[1].reference, "v7");
        assert_eq!(actions[1].claim, None);
    }

    #[test]
    fn fake_github() {
        let action = |r: &str, tag: &str| {
            parse(Path::new("wf"), &format!("uses: a/b@{r} # {tag}")).remove(0)
        };
        let found = || Found(SHA.into());
        let lookup = |r: &str| match r {
            SHA | "v7.0.1" => found(),
            "v4" | "v4.2" | "v9.0.0" => Found("other".into()),
            "v10" => Unknown,
            _ => Missing,
        };
        for tag in ["v7.0.1", "7.0.1", "v4", "v4.2"] {
            assert_eq!(check(&action(SHA, tag), lookup), Verdict::Ok)
        }
        assert_eq!(check(&action("v4", "v9.0.0"), lookup), Verdict::Ok);
        assert!(
            matches!(check(&action(FAKE,"v7.0.4"),lookup),Verdict::Problem(s) if s.contains("does not exist"))
        );
        for tag in ["v7.0.4", "v99"] {
            assert!(
                matches!(check(&action(SHA,tag),lookup),Verdict::Problem(s) if s.contains("no such tag"))
            )
        }
        assert!(
            matches!(check(&action(SHA,"v9.0.0"),lookup),Verdict::Problem(s) if s.contains("other"))
        );
        assert!(matches!(
            check(&action(SHA, "v10"), lookup),
            Verdict::Unknown(_)
        ));
        let mut calls = 0;
        let row = action("v10", "");
        assert!(
            audit(&[row, action("v10", "")], |_, r| {
                calls += 1;
                lookup(r)
            })
            .is_ok()
        );
        assert_eq!(calls, 1);
        assert!(audit(&[action("v10", ""), action(FAKE, "")], |_, r| lookup(r)).is_err());
        assert_eq!(response(br#"{"sha":"ok"}200"#), Found("ok".into()));
        for code in [b"404", b"422"] {
            assert_eq!(response(code), Missing)
        }
        for code in [b"401", b"403", b"429", b"500", b"200"] {
            assert_eq!(response(code), Unknown)
        }
    }

    #[test]
    fn workflows_and_nested_actions() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github");
        let uses = read(&repo.join("workflows"), false).unwrap();
        assert!(uses.len() > 20 && uses.iter().all(|a| a.repo.matches('/').count() == 1));
        let local = read(&repo.join("actions"), true).unwrap();
        assert!(local.iter().any(|a| {
            a.location
                .replace('\\', "/")
                .contains("/sign-image/action.yml:")
        }));
        let sha = Regex::new("^[a-f0-9]{40}$").unwrap();
        assert!(local.iter().all(|a| sha.is_match(&a.reference)));
        let tmp = tempfile::tempdir().unwrap();
        for rel in ["x/action.yml", "group/y/action.yaml"] {
            let path = tmp.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "uses: foo/bar@v1").unwrap();
        }
        let local = read(tmp.path(), true).unwrap();
        assert_eq!(local.len(), 2);
        assert!(
            local
                .iter()
                .all(|a| a.repo == "foo/bar" && a.reference == "v1")
        );
        for path in [tmp.path().join("absent"), tmp.path().to_owned()] {
            assert!(
                run(&["--workflow-dir", path.to_str().unwrap(), "--offline"])
                    .unwrap_err()
                    .is::<crate::Usage>()
            );
        }
    }
}
