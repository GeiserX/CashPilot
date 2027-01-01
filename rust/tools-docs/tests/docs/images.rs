//! What the published images are built from, and which of their files the app may change.
use cashpilot_tools_docs::{files, re, read};
use std::collections::BTreeSet;

const SERVER: &str = "rust/packaging/docker/Dockerfile";
const WORKER: &str = "rust/packaging/docker/Dockerfile.worker";

/// A Dockerfile without comments, with one instruction a line.
fn instructions(text: &str) -> Vec<String> {
    let code = re(r"(?m)^\s*#.*\n").replace_all(text, "");
    let joined = re(r"\\\s*\n\s*").replace_all(&code, " ").into_owned();
    joined.lines().map(str::to_owned).collect()
}

/// The images that a build takes as they are on that day, because no digest fixes them.
fn unpinned(text: &str) -> Vec<String> {
    let from = re(r"(?i)^FROM(?:\s+--\S+)*\s+(\S+)(?:\s+AS\s+(\S+))?\s*$");
    let copied = re(r"(?i)^(?:COPY|ADD)\s.*--from=(\S+)");
    let pinned = re(r"^[^@]+@sha256:[0-9a-f]{64}$");
    let mut stages = vec![];
    let mut found = vec![];
    for line in instructions(text) {
        let image = if let Some(stage) = from.captures(&line) {
            let image = stage[1].to_owned();
            // `bin-${BIN_LAYOUT}` is one of the stages above it.
            let earlier = match image.split_once("${") {
                Some((start, _)) => {
                    !start.is_empty() && stages.iter().any(|s: &String| s.starts_with(start))
                }
                None => image == "scratch" || stages.contains(&image),
            };
            stages.extend(stage.get(2).map(|name| name.as_str().to_owned()));
            (!earlier).then_some(image)
        } else {
            copied
                .captures(&line)
                .map(|source| source[1].to_owned())
                .filter(|source| !stages.contains(source))
        };
        found.extend(image.filter(|image| !pinned.is_match(image)));
    }
    assert!(!stages.is_empty() || re(r"(?m)^FROM ").is_match(text));
    found
}

/// The Dockerfiles of the images that a release publishes.
fn published() -> BTreeSet<String> {
    let build = read(".github/workflows/build.yml");
    let named = re(r"[\w./-]*Dockerfile[\w.-]*");
    build
        .lines()
        .filter(|line| line.trim_start().starts_with("file: "))
        .flat_map(|line| named.find_iter(line).map(|name| name.as_str().to_owned()))
        .chain(files("images", &["Dockerfile"]))
        .collect()
}

#[test]
fn every_base_image_has_a_digest() {
    let published = published();
    for name in [
        SERVER,
        WORKER,
        "Dockerfile.tunnel",
        "images/xmrig/Dockerfile",
    ] {
        assert!(published.contains(name), "{name}: {published:?}");
    }
    for name in published {
        assert_eq!(unpinned(&read(&name)), [""; 0], "{name}");
    }
}

#[test]
fn a_base_image_without_a_digest_is_found() {
    let text = read(SERVER);
    let pin = re("@sha256:[0-9a-f]{64}");
    let loose = pin.replace(&text, "");
    assert_eq!(unpinned(&loose), ["debian:trixie-slim"]);
    assert_eq!(unpinned(&pin.replace(&text, "@sha256:12")).len(), 1);
    let copied = format!("{text}\nCOPY --chmod=755 --from=ghcr.io/astral-sh/uv:0.14 /uv /bin/uv\n");
    assert_eq!(unpinned(&copied), ["ghcr.io/astral-sh/uv:0.14"]);
    let chosen = text.replace("FROM bin-${BIN_LAYOUT}", "FROM ${BASE}");
    assert!(unpinned(&chosen).contains(&"${BASE}".to_owned()));
}

/// The app runs as user 1000. What it owns outside of its data, an attacker in it can rewrite.
fn given_to_the_app(text: &str) -> Vec<String> {
    let mut found = vec![];
    for line in instructions(text) {
        if re(r"(?i)^(?:COPY|ADD)\s.*--chown=").is_match(&line) {
            found.push(line);
            continue;
        }
        for command in re("&&|;").split(&line) {
            if re(r"\bchown\b|\binstall\b.*\s(?:-o|--owner)").is_match(command) {
                let paths = command.split_whitespace().filter(|word| word.contains('/'));
                found.extend(
                    paths
                        .filter(|path| !["/data", "/fleet"].contains(path))
                        .map(str::to_owned),
                );
            }
        }
    }
    found
}

#[test]
fn the_app_owns_its_data_and_none_of_its_code() {
    for name in [SERVER, WORKER] {
        let text = read(name);
        assert_eq!(given_to_the_app(&text), [""; 0], "{name}");
        assert!(text.contains("install -d -m 0700 -o 1000 -g 0 /data /fleet"));
        for bad in [
            "COPY --chown=1000:0 services /app/services",
            "RUN true && chown -R cashpilot /app",
            "RUN install -d -o 1000 /data \\\n    /app/web",
        ] {
            let found = given_to_the_app(&format!("{text}\n{bad}\n"));
            assert_eq!(found.len(), 1, "{bad}: {found:?}");
        }
    }
}

/// The worker starts this image with the Docker socket to update itself.
#[test]
fn the_image_that_updates_the_worker_has_a_digest() {
    let source = read("rust/apps/worker/src/self_update.rs");
    let pinned =
        re(r#"(?m)^pub const UPDATER_IMAGE: &str =\s*"docker:[\w.-]+@sha256:[0-9a-f]{64}";"#);
    assert!(pinned.is_match(&source));
    assert!(!pinned.is_match(&re("@sha256:[0-9a-f]{64}").replace_all(&source, "")));
}
