use crate::{list, present, string};
use serde_json::{Value, json};

fn split_image(image: &str) -> (&str, &str, &str) {
    let (reference, digest) = image.split_once('@').unwrap_or((image, ""));
    let (repo, tag) = reference
        .rsplit_once(':')
        .filter(|(_, tag)| !tag.contains('/'))
        .unwrap_or((reference, ""));
    (repo, tag, digest)
}

fn short(image: &str) -> &str {
    let image = ["docker.io/", "index.docker.io/", "registry-1.docker.io/"]
        .iter()
        .find_map(|&prefix| image.strip_prefix(prefix))
        .unwrap_or(image);
    image.strip_prefix("library/").unwrap_or(image)
}

pub(crate) fn outdated(running: &str, wanted: &str, custom: bool) -> bool {
    let (running, wanted) = if custom {
        (short(running), short(wanted))
    } else {
        (running, wanted)
    };
    if running.is_empty() || wanted.is_empty() || running.starts_with("sha256:") {
        return false;
    }
    let (repo, tag, digest) = split_image(running);
    let (target, target_tag, target_digest) = split_image(wanted);
    if repo != target {
        return true;
    }
    if !custom {
        return !digest.is_empty() && !target_digest.is_empty() && digest != target_digest;
    }
    if !digest.is_empty() || !target_digest.is_empty() {
        return digest != target_digest;
    }
    let tag = if tag.is_empty() { "latest" } else { tag };
    let target_tag = if target_tag.is_empty() {
        "latest"
    } else {
        target_tag
    };
    tag != target_tag
}

pub(crate) fn definition<'a>(slug: &str, fixture: &'a Value) -> Option<&'a Value> {
    fixture["custom_services"]
        .get(slug)
        .filter(|v| slug.starts_with("custom-") && v.is_object())
}

pub(crate) fn detail(slug: &str, fixture: &Value, owner: bool) -> Option<Value> {
    let source = definition(slug, fixture)?;
    let image = string(&source["image"]);
    let path = string(&source["data_path"]);
    let command = string(&source["command"]);
    let memory = string(&source["mem_limit"]);
    let env: Vec<_> = list(&source["env"])
        .iter()
        .map(|field| {
            let secret = field["secret"] == true;
            json!({
                "key":field["key"], "secret":secret,
                "value":if owner && !secret { string(&field["value"]) } else { "" },
                "is_set":field["is_set"].as_bool().unwrap_or_else(|| present(&field["value"])),
            })
        })
        .collect();
    let mut definition = json!({
        "name":source["name"], "image":image, "data_path":path, "mem_limit":memory,
        "command":if owner { command } else { "" }, "env":env,
    });
    let volumes: Vec<_> = (!path.is_empty())
        .then(|| format!("cashpilot-{slug}-data:{path}"))
        .into_iter()
        .collect();
    let mut docker = json!({
        "image":image, "volumes":volumes, "env":[],
        "resources":{"mem_limit":if memory.is_empty() { "512m" } else { memory }}
    });
    if !owner {
        definition["command_set"] = (!command.is_empty()).into();
    } else if !command.is_empty() {
        docker["command"] = command.into();
    }
    let (_, tag, digest) = split_image(image);
    let mut warnings = Vec::new();
    if digest.is_empty() && matches!(tag, "" | "latest") {
        warnings.push("No version tag: every redeploy pulls whatever the publisher pushed last. Pin a tag or digest.");
    }
    Some(json!({
        "slug":slug, "name":source["name"], "category":"custom", "status":"custom", "custom":true,
        "description":format!("Added by you from {image}. CashPilotClub has not reviewed this image."),
        "short_description":format!("Your image: {image}"), "docker":docker,
        "definition":definition, "warnings":warnings,
    }))
}
