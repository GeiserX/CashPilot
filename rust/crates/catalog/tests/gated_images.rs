//! The worker stops a fence-gated container whose image the catalog does not name. So an
//! upgrade keeps such a node running only if the catalog still names the image that the
//! earlier release deployed.
use cashpilot_catalog::Catalog;
use serde_json::Value;
use std::{collections::BTreeSet, path::Path};

/// Every image with a digest that a release pinned for a fence-gated service. Add a line for
/// a new pin and never remove one: people upgrade from any earlier release.
const RELEASED_PINS: &[(&str, &str)] = &[
    (
        "mysterium",
        "mysteriumnetwork/myst:1.39.9-alpine@sha256:f89347d244efeeaf29555e876404cf8aebcd41561c5cbed06c365ba64beb8564",
    ),
    (
        "mysterium",
        "mysteriumnetwork/myst:1.42.0-alpine@sha256:2d76ea87229a8cabcebd79cd2fe6bda6b41c45d159d5a710a8c6eda06fc5bd23",
    ),
    (
        "mysterium",
        "mysteriumnetwork/myst:1.43.10-alpine@sha256:ab89c632767a79be984f95ffe5d64aeada9465737b8b8845b4843a0de9202f63",
    ),
];

fn problems(slug: &str, docker: &Value, released: &[(&str, &str)]) -> Vec<String> {
    let texts = |v: &Value| -> BTreeSet<String> {
        let values: Vec<&Value> = match v {
            Value::Array(list) => list.iter().collect(),
            Value::Object(map) => map.values().collect(),
            other => vec![other],
        };
        let texts = values.into_iter().filter_map(Value::as_str);
        texts.map(str::to_owned).collect()
    };
    let mut current = texts(&docker["image"]);
    current.extend(texts(&docker["image_by_arch"]));
    let earlier = texts(&docker["earlier_images"]);
    let released: BTreeSet<String> = released
        .iter()
        .filter(|(s, _)| *s == slug)
        .map(|(_, image)| (*image).to_owned())
        .collect();
    let mut out = Vec::new();
    for image in current.difference(&released) {
        out.push(format!("{slug}: add {image} to RELEASED_PINS"));
    }
    for image in &released {
        if !current.contains(image) && !earlier.contains(image) {
            out.push(format!("{slug}: add {image} to docker.earlier_images"));
        }
    }
    for image in earlier.difference(&released) {
        out.push(format!(
            "{slug}: {image} in docker.earlier_images was never released"
        ));
    }
    out
}

#[test]
fn every_released_pin_of_a_gated_service_is_still_accepted() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    let catalog = Catalog::load(root).unwrap();
    let mut gated = BTreeSet::new();
    let mut found = Vec::new();
    for service in catalog.services() {
        let docker = &service.data()["docker"];
        if docker["fence_gated"] == true {
            gated.insert(service.slug());
            found.extend(problems(service.slug(), docker, RELEASED_PINS));
        }
    }
    assert!(
        gated.contains("mysterium"),
        "the check read no gated service"
    );
    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn a_new_pin_without_the_old_one_is_reported() {
    let docker = |image: &str, earlier: &[&str]| serde_json::json!({"image": image, "earlier_images": earlier});
    let old = [("node", "a/b:1@sha256:1")];
    let both = [("node", "a/b:1@sha256:1"), ("node", "a/b:2@sha256:2")];
    assert_eq!(
        problems("node", &docker("a/b:1@sha256:1", &[]), &old),
        [""; 0]
    );
    assert_eq!(
        problems("node", &docker("a/b:2@sha256:2", &[]), &old),
        [
            "node: add a/b:2@sha256:2 to RELEASED_PINS",
            "node: add a/b:1@sha256:1 to docker.earlier_images",
        ]
    );
    assert_eq!(
        problems("node", &docker("a/b:2@sha256:2", &[]), &both),
        ["node: add a/b:1@sha256:1 to docker.earlier_images"]
    );
    let kept = docker("a/b:2@sha256:2", &["a/b:1@sha256:1"]);
    assert_eq!(problems("node", &kept, &both), [""; 0]);
    let extra = docker("a/b:2@sha256:2", &["a/b:1@sha256:1", "a/b:0@sha256:0"]);
    assert_eq!(
        problems("node", &extra, &both),
        ["node: a/b:0@sha256:0 in docker.earlier_images was never released"]
    );
}
