//! What the form of a deploy may not ask for, in the language of the user (Go `Manager.deploy`,
//! `validateRequired`, `checkPublished`, `ValidateImage` and `ScalingLimit`).

use cashpilot_desktop_app::DeploymentRecord;
use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_services::{ServiceRecord, deploy_rules};
use regex::Regex;
use serde::Serialize;

use super::{Choice, Values};

/// Go `MaxInstances`, a ceiling against a typo.
const MAX_COPIES: u32 = 10;

/// Go `imageRef`: `repository[:tag][@digest]`, with a registry before it.
const IMAGE: &str = concat!(
    r"^(?:[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?(?::[0-9]{1,5})?/)?",
    r"[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*",
    r"(?:/[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*)*",
    r"(?::[A-Za-z0-9_][A-Za-z0-9_.-]{0,127})?",
    r"(?:@sha256:[a-f0-9]{64})?$",
);

/// How many copies of a service this computer may run. `reason` is empty when more than one may.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CopyLimit {
    pub max: u32,
    pub reason: String,
}

/// Go `ScalingLimit`, with its English texts. No service runs as a program here.
pub fn copy_limit(service: &ServiceRecord) -> CopyLimit {
    let docker = &service.docker;
    let device = service.raw["device_link"]["id_env"].as_str();
    let device = device.filter(|key| !key.is_empty());
    let host_folder = |v: &String| v.starts_with(['/', '.', '~', '$']);
    let why = if service.raw["requirements"]["devices_per_ip"].as_i64() == Some(1) {
        "allows one device per IP address, so a second copy on one machine earns nothing."
            .to_owned()
    } else if docker.gpu.is_some() {
        "uses this computer's GPU, which two copies would share.".to_owned()
    } else if docker.serial_devices {
        "reads this computer's USB receiver, whose data two copies would split between them."
            .to_owned()
    } else if !docker.volumes.is_empty() && !docker.per_copy_volumes() {
        let place = if docker.volumes.iter().any(host_folder) {
            "a host directory"
        } else {
            "a named volume"
        };
        format!("keeps data in {place}, which two copies would share.")
    } else if docker.publishes_ports() {
        "publishes a port on the host, which two copies cannot share.".to_owned()
    } else if let Some(key) = device {
        let label = label(service, key);
        format!("knows each device by its {label}, which two copies would share.")
    } else {
        return CopyLimit {
            max: MAX_COPIES,
            reason: String::new(),
        };
    };
    CopyLimit {
        max: 1,
        reason: format!("{} {why}", service.name),
    }
}

/// The entry of a setting as the catalog has it, with what [`ServiceRecord::docker`] leaves out.
fn entry<'a>(service: &'a ServiceRecord, key: &str) -> Option<&'a serde_json::Value> {
    let all = service.raw["docker"]["env"].as_array()?;
    all.iter().find(|e| e["key"] == key)
}

fn label<'a>(service: &'a ServiceRecord, key: &'a str) -> &'a str {
    let label = entry(service, key).and_then(|e| e["label"].as_str());
    label.filter(|l| !l.is_empty()).unwrap_or(key)
}

/// Go `IsPortRange`: `start:end`, in digits only.
fn port_range(value: &str) -> bool {
    let port = |s: &str| {
        let digits = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| s.parse::<u16>().ok()).flatten()
    };
    let ends = value.split_once(':');
    let ends = ends.and_then(|(from, to)| Some((port(from)?, port(to)?)));
    ends.is_some_and(|(from, to)| 1 <= from && from <= to)
}

/// Whether the user runs the service without this app. An image in the entry does not change that.
pub(super) fn manual_only(service: &ServiceRecord) -> bool {
    let raw = &service.raw;
    let said = raw["manual_only"] == true || raw["docker"]["manual_only"] == true;
    said || service.docker.image.trim().is_empty()
}

/// Refuse what Go refuses, and answer how many copies to ask for. `None` keeps their number.
pub(super) fn check(
    service: &ServiceRecord,
    creds: &Values,
    choice: &Choice,
    before: Option<&DeploymentRecord>,
) -> Result<Option<u32>, String> {
    let name = ("name", service.name.as_str());
    if manual_only(service) {
        return Err(say("go.services.manual", &[name]));
    }
    if deploy_rules::is_retired_status(&service.status) {
        let status = format!("{:?}", service.status);
        return Err(say("go.services.retired", &[name, ("status", &status)]));
    }
    let typed_image = choice.image.as_deref().map(str::trim);
    if service.custom && typed_image.is_some_and(|i| !i.is_empty()) {
        return Err(say("go.services.customImageInForm", &[]));
    }
    settings(service, creds)?;

    // Only a typed one can be wrong in its form. The recorded one was checked then.
    if typed_image.is_some_and(|i| !i.is_empty() && !image(i)) {
        let format = ("format", "repository[:tag][@digest]");
        return Err(say("go.services.invalidImage", &[format]));
    }
    let limit = copy_limit(service);
    if choice
        .instances
        .is_some_and(|n| !(1..=MAX_COPIES).contains(&n))
    {
        let max = MAX_COPIES.to_string();
        return Err(say("go.services.instancesRange", &[("max", &max)]));
    }
    if choice.instances.is_some_and(|n| n > limit.max) {
        return Err(limit.reason);
    }
    // More rights than others have are for the image that was reviewed.
    let own_image = typed_image.or(before.map(|d| d.custom_image.as_str()));
    if !service.custom && own_image.is_some_and(|i| !i.is_empty()) {
        if service.docker.fence_gated {
            return Err(say("go.services.pinnedNetAdmin", &[name]));
        }
        if service.docker.gpu.is_some() {
            return Err(say("go.services.pinnedGPU", &[name]));
        }
    }
    // The catalog can allow less than it did when they were made.
    let too_many = before.is_some_and(|d| i64::from(d.instances) > i64::from(limit.max));
    Ok(choice.instances.or(too_many.then_some(limit.max)))
}

fn image(image: &str) -> bool {
    let form = Regex::new(IMAGE).expect("the form of an image");
    image.len() <= 255 && form.is_match(image)
}

fn settings(service: &ServiceRecord, creds: &Values) -> Result<(), String> {
    for field in &service.docker.env {
        if field.has_seed_file {
            continue;
        }
        let label = [("field", label(service, &field.key))];
        let value = creds.get(&field.key).map_or("", String::as_str);
        if field.required && value.trim().is_empty() && field.default.trim().is_empty() {
            return Err(say("go.services.missingField", &label));
        }
        // Go looks only at what was typed: the catalog vouches for its own default.
        if value.is_empty() {
            continue;
        }
        let pattern = Regex::new(&format!("^(?:{})$", field.pattern));
        let fits = field.pattern.is_empty() || pattern.is_ok_and(|p| p.is_match(value));
        let range = entry(service, &field.key).is_some_and(|e| e["port_range"] == true);
        if !fits || (range && !port_range(value)) {
            return Err(say("go.services.invalidField", &label));
        }
    }
    let host = cashpilot_desktop_app::device_hostname();
    let env = deploy_rules::build_and_validate_env(service, &Values::new(), creds, &host);
    env.map(drop).map_err(|e| {
        // What is left are ports that cannot be published, in English as in Go.
        let error = format!("invalid value for field: {e}");
        let args = [("error", error.as_str()), ("name", &service.name)];
        say("go.services.nothingDeployed", &args)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_catalog::Catalog;
    use cashpilot_desktop_services::{CustomDefinition, custom_as_service, service_from_catalog};

    /// A service with `docker` and more lines after its image.
    fn service(docker: &str, more: &str) -> ServiceRecord {
        let yml = format!(
            "name: Node\nslug: node\ncategory: bandwidth\nstatus: active\ndescription: d\n\
             short_description: d\n{more}\ndocker:\n  image: example/node:1\n{docker}\n"
        );
        let files = [("node.yml".into(), yml.as_bytes())];
        let catalog = Catalog::load_entries(files, None).unwrap();
        let wrong = catalog.diagnostics();
        assert!(wrong.is_empty(), "{wrong:?}");
        service_from_catalog(catalog.get("node").unwrap())
    }

    fn values(all: &[(&str, &str)]) -> Values {
        let all = all.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned()));
        all.collect()
    }

    fn with(image: Option<&str>, instances: Option<u32>) -> Choice {
        Choice {
            image: image.map(str::to_owned),
            instances,
            ..Choice::default()
        }
    }

    fn recorded(custom_image: &str, instances: i32) -> DeploymentRecord {
        DeploymentRecord {
            custom_image: custom_image.to_owned(),
            instances,
            ..DeploymentRecord::default()
        }
    }

    /// Mysterium has each of these settings.
    #[test]
    fn a_setting_is_named_as_the_form_names_it() {
        let node = service(
            r#"  udp_port_range:
    env: PORTS
    max_ports: 300
  env:
    - key: EMAIL
      label: Account email
      required: true
      secret: false
    - key: CODE
      required: false
      secret: false
      pattern: "[a-z]+"
    - key: PORTS
      label: UDP ports
      required: false
      secret: false
      default: "10000:10100"
      pattern: "[0-9]+:[0-9]+"
      port_range: true"#,
            "",
        );
        let ask = |more: &[(&str, &str)]| {
            let mut all = values(&[("EMAIL", "a@example.com")]);
            all.extend(values(more));
            check(&node, &all, &Choice::default(), None)
        };
        let refused = |more: &[(&str, &str)], why: &str| {
            assert_eq!(ask(more), Err(why.to_owned()), "{more:?}");
        };
        assert_eq!(ask(&[]), Ok(None));
        assert_eq!(ask(&[("PORTS", "20000:20010"), ("CODE", "abc")]), Ok(None));
        refused(&[("EMAIL", " ")], "missing required field: Account email");
        // Without a label its name is all there is.
        refused(&[("CODE", "abc1")], "invalid value for field: CODE");
        for wrong in ["20010:20000", "0:5", "1:65536", "1:2:3"] {
            refused(&[("PORTS", wrong)], "invalid value for field: UDP ports");
        }
        let wide = ask(&[("PORTS", "10000:19999")]).unwrap_err();
        assert!(
            wide.starts_with("invalid value for field: PORTS: "),
            "{wide}"
        );
        assert!(wide.contains("Nothing was deployed"), "{wide}");
    }

    #[test]
    fn an_image_has_the_form_that_go_takes() {
        let node = service("", "");
        let ask = |image: &str| {
            let choice = with(Some(image), None);
            check(&node, &Values::new(), &choice, None)
        };
        let digest = format!("example/node@sha256:{}", "a1".repeat(32));
        for good in [
            "",
            " node ",
            "node:1",
            "reg.example.com:5000/a/b_c:v1.2-x",
            &digest,
        ] {
            assert_eq!(ask(good), Ok(None), "{good}");
        }
        let long = "a".repeat(256);
        let wrong = [
            "https://example.com/node",
            "UPPERCASE/node:1",
            "node@md5:abc",
            "node:",
            "-v",
            "a b",
            &long,
        ];
        for wrong in wrong {
            let why = "image is not a valid image reference (repository[:tag][@digest])";
            assert_eq!(ask(wrong), Err(why.to_owned()), "{wrong}");
        }
    }

    #[test]
    fn what_cannot_be_deployed_says_so() {
        let mut node = service("", "");
        let ask = |node: &ServiceRecord, choice| check(node, &Values::new(), &choice, None);
        let manual = "Node is tracked manually and has no Docker image".to_owned();
        for at in ["/manual_only", "/docker/manual_only"] {
            let mut by_hand = service("", "");
            let (part, key) = at.rsplit_once('/').unwrap();
            by_hand.raw.pointer_mut(part).unwrap()[key] = true.into();
            assert_eq!(ask(&by_hand, with(None, None)), Err(manual.clone()), "{at}");
        }
        node.status = "dead".to_owned();
        let why = "Node is retired (status \"dead\") and can no longer be deployed";
        assert_eq!(ask(&node, with(None, None)), Err(why.to_owned()));
        node.docker.image = " ".to_owned();
        assert_eq!(ask(&node, with(None, None)), Err(manual));

        let mine = CustomDefinition {
            name: "Mine".to_owned(),
            image: "example/mine:1".to_owned(),
            ..CustomDefinition::default()
        };
        let mine = custom_as_service("custom-mine", &mine, false);
        assert_eq!(ask(&mine, with(Some(" "), None)), Ok(None));
        let why = ask(&mine, with(Some("example/other:1"), None)).unwrap_err();
        assert!(
            why.starts_with("a custom service's image is changed"),
            "{why}"
        );
    }

    /// Another image than the reviewed one would get the rights that the catalog gives.
    #[test]
    fn a_service_with_more_rights_runs_its_own_image_only() {
        let nothing = Values::new();
        let gated = service("  fence_gated: true", "");
        let mut gpu = service("", "");
        gpu.docker.gpu = Some(Default::default());
        for (node, why) in [(&gated, "NET_ADMIN"), (&gpu, "GPU")] {
            let mine = with(Some("example/mine:1"), None);
            let refused = check(node, &nothing, &mine, None).unwrap_err();
            assert!(refused.contains(why), "{refused}");
            // The image of an earlier deploy counts too, until the user goes back.
            let row = recorded("example/mine:1", 1);
            let refused = check(node, &nothing, &with(None, None), Some(&row)).unwrap_err();
            assert!(refused.contains(why), "{refused}");
            let back = check(node, &nothing, &with(Some(""), None), Some(&row));
            assert_eq!(back, Ok(None));
        }
    }

    #[test]
    fn only_as_many_copies_as_can_earn() {
        let nothing = Values::new();
        let node = service("", "");
        let ask = |node: &ServiceRecord, n| check(node, &nothing, &with(None, n), None);
        assert_eq!(ask(&node, Some(10)), Ok(Some(10)));
        for n in [0, 11] {
            let why = "instances must be between 1 and 10";
            assert_eq!(ask(&node, Some(n)), Err(why.to_owned()));
        }
        let one = |docker: &str, more: &str, why: &str| {
            let node = service(docker, more);
            let limit = copy_limit(&node);
            assert_eq!(limit.max, 1, "{why}");
            assert!(limit.reason.contains(why), "{}", limit.reason);
            assert_eq!(ask(&node, Some(1)), Ok(Some(1)));
            assert_eq!(ask(&node, Some(2)), Err(limit.reason));
            // The catalog allowed more when they were made.
            let row = recorded("", 3);
            let fewer = check(&node, &nothing, &with(None, None), Some(&row));
            assert_eq!(fewer, Ok(Some(1)));
        };
        one(
            "",
            "requirements:\n  devices_per_ip: 1",
            "one device per IP",
        );
        one("  volumes: [\"data:/data\"]", "", "a named volume");
        one("  volumes: [\"/srv/data:/data\"]", "", "a host directory");
        one("  ports: [\"8080:80\"]", "", "publishes a port");
        let own = "  volumes: [\"data:/data\"]\n  volume_per_copy: true";
        assert_eq!(copy_limit(&service(own, "")).max, 10);
    }
}
