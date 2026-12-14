//! Synthetic worker backups. Only a manifest digest crosses the wire. No archive,
//! key, passphrase or approval is stored, opened, or used as a fixture lookup.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path as FsPath;
use std::sync::OnceLock;

use axum::{
    Extension, Json, Router,
    body::to_bytes,
    extract::{Path, Request},
    http::{StatusCode, header::CONTENT_LENGTH},
    routing::post,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::Fixture;

const MAX_BACKUP: usize = 64 * 1024 * 1024;
const MAX_RESTORE: usize = (MAX_BACKUP + 1024 * 1024) * 4 / 3 + 256 * 1024;
const TOO_BIG: &str = "The restore request is larger than any backup can be";
const MALFORMED: &str = "The deploy spec of the restore is malformed";
const NOT_BUNDLE: &str = "Not a CashPilotClub backup bundle.";
const CANNOT_OPEN: &str = "Could not decrypt this bundle. Either the passphrase or key is wrong, or the file has been altered. There is no recovery path — that is the point of the design.";
const CHECKSUM: &str = "Bundle decrypted but its contents do not match the recorded checksum.";
const DOCKER_DOWN: &str = "Docker socket not available. Mount /var/run/docker.sock to enable container management. If it is mounted, Docker may have replaced it (a Docker update does this): restart this worker.";

type Error = (StatusCode, Json<Value>);
type Reply = Result<Json<Value>, Error>;
type Tree = BTreeMap<String, (String, u32, i64, i64, String)>;
type Manifest = BTreeMap<String, Tree>;
type Header<'a> = (Value, &'a [u8], &'a [u8]);

pub fn routes() -> Router {
    Router::new()
        .route("/api/containers/{slug}/backup", post(export))
        .route("/api/containers/{slug}/backup/verify", post(verify))
        .route("/api/containers/{slug}/restore", post(restore))
}

fn error(status: StatusCode, detail: impl Into<Value>) -> Error {
    (status, Json(json!({"detail":detail.into()})))
}

fn bad(detail: impl Into<Value>) -> Error {
    error(StatusCode::BAD_REQUEST, detail)
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn manifest_digest(manifest: &Manifest) -> String {
    sha(&serde_json::to_vec(manifest).expect("manifest has string keys"))
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

// Catalog facts are request-local so uncommon services need no filesystem catalog.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Catalog {
    targets: BTreeMap<String, String>,
    mounts: Vec<String>,
    image: String,
    command: String,
    env: Vec<String>,
    cap_add: Vec<String>,
    devices: Vec<String>,
    host_network: bool,
    fence_gated: bool,
}

fn services_catalog() -> &'static cashpilot_catalog::Catalog {
    static SERVICES: OnceLock<cashpilot_catalog::Catalog> = OnceLock::new();
    SERVICES.get_or_init(|| {
        let base = FsPath::new(env!("CARGO_MANIFEST_DIR"));
        let root = [
            "../../../services",
            "../../../server/services",
            "../../../../server/services",
        ]
        .into_iter()
        .map(|p| base.join(p))
        .find(|p| p.is_dir())
        .expect("CashPilot services directory");
        cashpilot_catalog::Catalog::load(&root).expect("CashPilot catalog")
    })
}

fn catalog_image(slug: &str) -> String {
    services_catalog()
        .get(slug)
        .and_then(|service| service.data()["docker"]["image"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("missing docker.image for {slug} in CashPilot services catalog"))
}

fn catalog(slug: &str, obs: &Value) -> Catalog {
    let data = if obs["catalog"].is_object() {
        obs["catalog"].clone()
    } else {
        match slug {
            "proxybase-xyz" => json!({
                "targets":{"/home/proxybase/.proxybase":"proxybase-data"},
                "image": catalog_image("proxybase-xyz"),
                "command":"proxybase-cli seller start --foreground", "env":["PROXYBASE_BACKEND"]
            }),
            "mysterium" => json!({
                "targets":{"/var/lib/mysterium-node":"mysterium-data"},
                "image": catalog_image("mysterium"),
                "command":"--ui.address=0.0.0.0 --tequilapi.address=127.0.0.1 --firewall.protected.networks=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,127.0.0.0/8,100.64.0.0/10,169.254.0.0/16 --udp.ports=${UDP_PORTS} service --agreed-terms-and-conditions",
                "env":["UI_ADDRESS","UDP_PORTS"], "cap_add":["NET_ADMIN","SETUID","SETGID"], "devices":["/dev/net/tun"], "fence_gated":true
            }),
            "anyone-protocol" => json!({
                "targets":{"/var/lib/anon":"anon-data"}, "mounts":["/etc/anon","/run/anon"],
                "image": catalog_image("anyone-protocol")
            }),
            "storj" => json!({"targets":{"/app/identity":"","/app/config":""}}),
            "sia-hostd" => json!({"targets":{"/data":"sia-hostd-data","/storage":""}}),
            _ => return Catalog::default(),
        }
    };
    serde_json::from_value(data).unwrap_or_default()
}

fn folder(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
}

fn manifest(source: &Value, catalog: &Catalog) -> Result<Manifest, Error> {
    if !source.is_null() {
        return serde_json::from_value(source.clone())
            .map_err(|_| bad("Invalid synthetic manifest"));
    }
    Ok(catalog
        .targets
        .keys()
        .map(|path| {
            let tree = BTreeMap::from([(
                "sample".into(),
                ("file".into(), 0o600, 0, 0, sha(b"synthetic")),
            )]);
            (folder(path).to_owned(), tree)
        })
        .collect())
}

fn read(slug: &str, obs: &Value, catalog: &Catalog) -> Result<Manifest, Error> {
    if catalog.targets.is_empty() {
        return Err(bad(format!(
            "{slug} declares no critical_volumes, so there is no irreplaceable state to export. Adding a backup for a service whose state is re-downloadable would teach a false habit."
        )));
    }
    let conflict = StatusCode::CONFLICT;
    match obs["read"].as_str() {
        Some("missing") => return Err(bad(format!("Container for {slug} not found"))),
        Some("restoring") => {
            return Err(error(
                conflict,
                format!(
                    "A restore of {slug} is running on this box, so it was not read for a backup. Try again when it ends."
                ),
            ));
        }
        Some("unfinished") => {
            return Err(error(
                conflict,
                format!(
                    "A restore of {slug} did not finish, so its data may be half-written and it was not read for a backup. Remove the service with its data (Remove from this box, in the service's dashboard panel, offers it), then restore the backup again."
                ),
            ));
        }
        Some("deploying") => {
            return Err(error(
                conflict,
                format!(
                    "A deploy of {slug} is running, so it was not read for a backup. Try again once the deploy has finished."
                ),
            ));
        }
        Some("unavailable") => return Err(error(StatusCode::SERVICE_UNAVAILABLE, DOCKER_DOWN)),
        Some("failed") => {
            return Err(error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not read the data this service keeps on disk",
            ));
        }
        _ => {}
    }
    let mut total = 0_u64;
    for target in catalog.targets.keys() {
        total = total.saturating_add(obs["sizes"][target].as_u64().unwrap_or_default());
        if total > MAX_BACKUP as u64 {
            return Err(bad(format!(
                "{slug}'s state is larger than 64 MB, too big to export here. That is a data folder, not an identity: Storj and Sia keep their whole storage folder there. Back up {target} at the disk level with your own tools, then use I have a backup."
            )));
        }
    }
    manifest(&obs["live"], catalog)
}

fn validate_manifest(data: &Manifest, obs: &Value) -> Result<(), String> {
    let count: usize = data.values().map(Tree::len).sum();
    if count > 20_000 || obs["entry_count"].as_u64().unwrap_or_default() > 20_000 {
        return Err("The backup holds more than 20000 entries and was not restored (entry cap). That is a data folder, not an identity: back it up at the disk level.".into());
    }
    if obs["unpacked_bytes"].as_u64().unwrap_or_default() > 256 * 1024 * 1024 {
        return Err("The backup unpacks to more than 256 MB and was not restored (size cap). No export is that large.".into());
    }
    for (top, tree) in data {
        for (path, (kind, _, _, _, content)) in tree {
            let name = if path == "." {
                top.clone()
            } else {
                format!("{top}/{path}")
            };
            let refused = |why: &str| {
                format!("The backup holds an unsafe entry and was not restored: '{name}' {why}.")
            };
            if !matches!(kind.as_str(), "file" | "dir" | "symlink" | "hardlink") {
                return Err(refused(
                    "is a device, pipe or other special entry, not a file, folder or link",
                ));
            }
            if [top, path].iter().any(|s| s.starts_with(['/', '\\'])) {
                return Err(refused("is an absolute path"));
            }
            if top.is_empty() || top.contains('/') || name.split('/').any(|part| part == "..") {
                return Err(refused("leaves its folder"));
            }
            if path.match_indices('/').any(|(i, _)| {
                tree.get(&path[..i])
                    .is_some_and(|entry| matches!(entry.0.as_str(), "symlink" | "hardlink"))
            }) {
                return Err(refused("is written through a link"));
            }
            if matches!(kind.as_str(), "symlink" | "hardlink") {
                if content.is_empty()
                    || content.starts_with(['/', '\\'])
                    || content.split('/').any(|part| part == "..")
                {
                    return Err(refused(&format!(
                        "links to '{content}', outside its folder"
                    )));
                }
                if kind == "hardlink" && tree.get(content).is_none_or(|e| e.0 != "file") {
                    return Err(refused(&format!(
                        "hard-links to '{content}', which is not a file earlier in the same folder"
                    )));
                }
            }
        }
    }
    Ok(())
}

async fn model(request: Request, verify: bool) -> Result<Value, Error> {
    // FastAPI answers a body it could not read with 400, never as a missing one.
    let bytes = to_bytes(request.into_body(), usize::MAX)
        .await
        .map_err(|_| bad("There was an error parsing the body"))?;
    let body: Value =
        if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).map_err(|e| {
            let offset = bytes.split_inclusive(|b| *b == b'\n')
                .take(e.line().saturating_sub(1))
                .map(<[u8]>::len).sum::<usize>()
                + e.column().saturating_sub(usize::from(!e.is_eof()));
            error(StatusCode::UNPROCESSABLE_ENTITY,
                json!([{"type":"json_invalid","loc":["body",offset],"msg":"JSON decode error"}]))
        })?
        };
    let mut issues = Vec::new();
    if !body.is_object() {
        let (kind, msg) = if body.is_null() {
            ("missing", "Field required")
        } else {
            (
                "model_attributes_type",
                "Input should be a valid dictionary or object to extract fields from",
            )
        };
        issues.push(json!({"loc":["body"],"msg":msg,"type":kind}));
    } else {
        let mut fields = vec!["passphrase", "recipient_public_key"];
        if verify {
            fields.extend(["bundle_b64", "recipient_private_key"]);
        }
        for key in fields {
            if let Some(value) = body.get(key)
                && !value.is_string()
                && (key == "bundle_b64" || !value.is_null())
            {
                issues.push(json!({"loc":["body",key],"msg":"Input should be a valid string","type":"string_type"}));
            }
        }
    }
    if issues.is_empty() {
        Ok(body)
    } else {
        Err(error(
            StatusCode::UNPROCESSABLE_ENTITY,
            Value::Array(issues),
        ))
    }
}

fn hex_shape(s: &str) -> bool {
    s.split_ascii_whitespace()
        .all(|part| part.len().is_multiple_of(2) && part.bytes().all(|b| b.is_ascii_hexdigit()))
        && s.split_ascii_whitespace().map(str::len).sum::<usize>() == 64
}

async fn export(
    Path(slug): Path<String>,
    Extension(Fixture(fixture)): Extension<Fixture>,
    request: Request,
) -> Reply {
    let obs = &fixture["backup"];
    let body = model(request, false).await?;
    let catalog = catalog(&slug, obs);
    let live = read(&slug, obs, &catalog)?;
    validate_manifest(&live, obs).map_err(bad)?;
    let mode = match (
        nonempty(&body["passphrase"]),
        nonempty(&body["recipient_public_key"]),
    ) {
        (Some(s), None) if s.chars().count() < 12 => {
            return Err(bad(
                "Passphrase must be at least 12 characters. This is the only thing standing between a stolen bundle and a node identity.",
            ));
        }
        (Some(_), None) => "passphrase",
        (None, Some(s)) if !hex_shape(s) => {
            return Err(bad(
                "Recipient public key must be 32 bytes of hex (an X25519 public key).",
            ));
        }
        (None, Some(s))
            if obs["recipient_usable"] == false
                || s.bytes().all(|c| c == b'0' || c.is_ascii_whitespace()) =>
        {
            return Err(bad(
                "Recipient public key is not a usable X25519 point, so no shared key can be derived.",
            ));
        }
        (None, Some(_)) => "recipient",
        _ => {
            return Err(bad(
                "Provide exactly one of a passphrase or a recipient public key.",
            ));
        }
    };
    let targets: Vec<_> = catalog.targets.keys().collect();
    let header = json!({"magic":"CASHPILOT-BACKUP","version":1,"synthetic":true,"mode":mode,
        "metadata":{"slug":slug,"worker":obs["worker"].as_str().unwrap_or("synthetic"),"targets":targets},
        "sha256":manifest_digest(&live)});
    // Keep Python's header framing. A checksum detects accidental changes in
    // replay, and is deliberately independent of any request credentials.
    let encoded = header.to_string();
    let mut bundle = (encoded.len() as u32).to_be_bytes().to_vec();
    bundle.extend_from_slice(encoded.as_bytes());
    bundle.extend_from_slice(&Sha256::digest(encoded.as_bytes()));
    Ok(Json(
        json!({"slug":slug,"targets":targets,"bytes":bundle.len(),
        "bundle_b64":STANDARD.encode(bundle),"state_id":obs["state_id"].as_str()}),
    ))
}

fn header(bundle: &[u8]) -> Result<Header<'_>, String> {
    let (size, rest) = bundle.split_at_checked(4).ok_or(NOT_BUNDLE)?;
    let len = u32::from_be_bytes(size.try_into().expect("four bytes")) as usize;
    let (raw, tail) = rest.split_at_checked(len).ok_or(NOT_BUNDLE)?;
    let data: Value = serde_json::from_slice(raw).map_err(|_| NOT_BUNDLE)?;
    if data["magic"] != "CASHPILOT-BACKUP" {
        return Err(NOT_BUNDLE.into());
    }
    if data["version"] != 1 {
        return Err(format!("Unsupported bundle version {}.", data["version"]));
    }
    Ok((data, raw, tail))
}

fn opened<'a>(
    header: &'a Value,
    raw: &[u8],
    tail: &[u8],
    body: &Value,
    obs: &Value,
) -> Result<&'a str, &'static str> {
    if header["synthetic"] != true {
        return Err(
            if header["salt"].is_string() && header["nonce"].is_string() {
                CANNOT_OPEN
            } else {
                "Bundle header is malformed."
            },
        );
    }
    match header["mode"].as_str() {
        Some("passphrase") if nonempty(&body["passphrase"]).is_none() => {
            return Err("This bundle needs the passphrase it was created with.");
        }
        Some("recipient") => match nonempty(&body["recipient_private_key"]) {
            None => {
                return Err(
                    "This bundle needs the private key matching the recipient it was created for.",
                );
            }
            Some(s) if !hex_shape(s) => {
                return Err("Bundle header is malformed, or the private key is not valid X25519.");
            }
            _ => {}
        },
        Some("passphrase") => {}
        _ => return Err("Bundle header is malformed."),
    }
    if obs["opens"] == false || tail != &Sha256::digest(raw)[..] {
        return Err(CANNOT_OPEN);
    }
    if obs["checksum_ok"] == false {
        return Err(CHECKSUM);
    }
    nonempty(&header["sha256"])
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("Bundle header is malformed.")
}

async fn verify(
    Path(slug): Path<String>,
    Extension(Fixture(fixture)): Extension<Fixture>,
    request: Request,
) -> Reply {
    let obs = &fixture["backup"];
    let body = model(request, true).await?;
    let bundle = STANDARD
        .decode(body["bundle_b64"].as_str().unwrap_or_default())
        .map_err(|_| bad("Bundle is not valid base64"))?;
    let (metadata, raw, tail) =
        header(&bundle).map_err(|_| bad("That file is not a CashPilot backup bundle"))?;
    let live = read(&slug, obs, &catalog(&slug, obs))?;
    let backup = match opened(&metadata, raw, tail, &body, obs) {
        Ok(digest) => digest,
        Err(reason) => return Ok(Json(json!({"ok":false,"matches":false,"reason":reason}))),
    };
    let current = manifest_digest(&live);
    let matches = backup == current;
    let reason = if matches {
        "This backup matches the state currently on disk."
    } else {
        "This backup opens correctly but no longer matches the live volume — it is out of date."
    };
    Ok(Json(
        json!({"ok":true,"matches":matches,"backup_sha256":backup,"live_sha256":current,"reason":reason}),
    ))
}

fn forbidden(detail: impl Into<Value>) -> Error {
    error(StatusCode::FORBIDDEN, detail)
}

fn integer(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.trim().parse().ok())
}

fn strings(v: &Value) -> impl Iterator<Item = &str> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str)
}

fn norm(path: &str) -> &str {
    match path.trim_end_matches('/') {
        "" => "/",
        p => p,
    }
}

fn valid_spec(body: &Value) -> bool {
    let string_map = |v: &Value| {
        v.as_object()
            .is_some_and(|m| m.values().all(Value::is_string))
    };
    let pair = |v: &Value| matches!(v.as_array().map(Vec::as_slice),Some([host,port]) if host.is_string() && integer(port).is_some());
    let resources = &body["resources"];
    body["image"].is_string()
        && ["env", "labels"]
            .iter()
            .all(|k| body.get(*k).is_none_or(string_map))
        && body
            .get("volumes")
            .is_none_or(|v| v.as_object().is_some_and(|m| m.values().all(string_map)))
        && body.get("ports").is_none_or(|v| {
            v.as_object().is_some_and(|m| {
                m.values().all(|p| {
                    integer(p).is_some()
                        || pair(p)
                        || p.as_array().is_some_and(|a| a.iter().all(pair))
                })
            })
        })
        && [
            "network_mode",
            "runtime",
            "runtime_choice",
            "command",
            "hostname",
            "route_approval",
        ]
        .iter()
        .all(|k| body[*k].is_null() || body[*k].is_string())
        && ["cap_add", "devices", "moved_mounts"].iter().all(|k| {
            body.get(*k).is_none_or(|v| {
                (v.is_null() && *k != "moved_mounts")
                    || v.as_array().is_some_and(|a| a.iter().all(Value::is_string))
            })
        })
        && body.get("privileged").is_none_or(Value::is_boolean)
        && body.get("instance").is_none_or(|v| integer(v).is_some())
        && body
            .get("settle_seconds")
            .is_none_or(|v| integer(v).is_some_and(|n| (0..=600).contains(&n)))
        && body.get("expect_image").is_none_or(|v| {
            v == ""
                || v.as_str()
                    .and_then(|s| s.strip_prefix("sha256:"))
                    .is_some_and(|s| {
                        s.len() == 64
                            && s.bytes()
                                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                    })
        })
        && (resources.is_null() || resources.is_object())
        && ["mem_limit", "mem_reservation"]
            .iter()
            .all(|k| resources[*k].is_null() || resources[*k].is_string())
        && ["oom_score_adj", "cpu_shares"]
            .iter()
            .all(|k| resources[*k].is_null() || integer(&resources[*k]).is_some())
}

fn validate_deploy(slug: &str, body: &Value, cat: &Catalog, obs: &Value) -> Result<(), Error> {
    if !valid_spec(body) {
        return Err(bad(MALFORMED));
    }
    if integer(&body["instance"]).unwrap_or(1) != 1 {
        return Err(bad(
            "A restore creates the first copy, as the catalog runs it",
        ));
    }
    if let Some(runtime) = nonempty(&body["runtime"]) {
        if obs.get("runtimes").is_some_and(Value::is_null) {
            return Err(error(
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "Cannot verify the '{runtime}' runtime — the Docker daemon is not answering."
                ),
            ));
        }
        let runtimes = if obs["runtimes"].is_array() {
            strings(&obs["runtimes"]).collect::<BTreeSet<_>>()
        } else {
            BTreeSet::from(["runc"])
        };
        if !runtimes.contains(runtime) {
            let available = if runtimes.is_empty() {
                "none reported".to_owned()
            } else {
                format!("{:?}", runtimes.into_iter().collect::<Vec<_>>()).replace('"', "'")
            };
            return Err(bad(format!(
                "This host's Docker daemon does not provide a '{runtime}' runtime. Available: {available}."
            )));
        }
    }
    if let Some(choice) = body["runtime_choice"].as_str()
        && !matches!(choice, "runc" | "gvisor")
    {
        return Err(bad(format!(
            "runtime_choice is '{choice}'; it takes one of runc, gvisor."
        )));
    }
    let env = body["env"].as_object().into_iter().flat_map(|m| m.keys());
    let gpu: Vec<_> = env
        .filter(|k| k.to_uppercase().starts_with("NVIDIA_"))
        .map(String::as_str)
        .collect();
    if !gpu.is_empty() {
        return Err(forbidden(format!(
            "CashPilot sets the NVIDIA_ variables itself; refused: {}",
            gpu.join(", ")
        )));
    }
    if body["ports"].as_object().is_some_and(|m| m.len() > 1024) {
        return Err(bad("At most 1024 ports can be published"));
    }
    if body["privileged"] == true {
        return Err(forbidden("Privileged containers are not allowed"));
    }
    for (field, label, allowed) in [
        ("cap_add", "capabilities", &cat.cap_add),
        ("devices", "devices", &cat.devices),
    ] {
        let blocked: BTreeSet<_> = strings(&body[field])
            .map(|s| {
                if field == "cap_add" {
                    s.to_uppercase()
                } else {
                    s.to_owned()
                }
            })
            .filter(|item| !allowed.contains(item))
            .collect();
        if !blocked.is_empty() {
            return Err(forbidden(format!(
                "Blocked {label}: {}",
                blocked.into_iter().collect::<Vec<_>>().join(", ")
            )));
        }
    }
    match body["network_mode"].as_str().unwrap_or("") {
        "host" if !cat.host_network => {
            return Err(forbidden(format!(
                "Network mode 'host' is not allowed for '{slug}'"
            )));
        }
        "host" | "" | "bridge" | "none" => {}
        other => return Err(forbidden(format!("Network mode '{other}' is not allowed"))),
    }
    if cat.fence_gated {
        if cat.image.is_empty() || body["image"] != cat.image {
            return Err(forbidden(format!(
                "'{slug}' runs only the image this worker's catalog pins"
            )));
        }
        if !matches!(body["network_mode"].as_str(), None | Some("" | "bridge")) {
            return Err(forbidden(format!(
                "'{slug}' runs only on the fenced bridge"
            )));
        }
    }
    for source in body["volumes"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
    {
        if matches!(
            source.as_str(),
            "cashpilot-docker-api-owned" | "cashpilot-docker-api"
        ) {
            return Err(forbidden(format!(
                "Volume '{source}' is the worker's Docker socket"
            )));
        }
        if source.starts_with('/') {
            let mut parts = source.split('/').filter(|s| !s.is_empty());
            let root = parts.next().unwrap_or("");
            let system = matches!(
                root,
                "" | "etc"
                    | "root"
                    | "proc"
                    | "sys"
                    | "boot"
                    | "dev"
                    | "var"
                    | "usr"
                    | "lib"
                    | "lib64"
                    | "bin"
                    | "sbin"
                    | "run"
            );
            if system
                || matches!(
                    root,
                    "home" | "mnt" | "media" | "opt" | "srv" | "data" | "tmp"
                )
            {
                let mut message = format!("Volume mount '{source}' is blocked");
                if !system && parts.count() >= 2 {
                    message.push_str(". To allow it, add the path to CASHPILOT_ALLOWED_VOLUME_ROOTS on this worker and restart it");
                }
                return Err(forbidden(message));
            }
        }
    }
    let resources = &body["resources"];
    for field in ["mem_limit", "mem_reservation"] {
        if let Some(s) = resources[field].as_str() {
            let digits = s
                .strip_suffix(['b', 'B', 'k', 'K', 'm', 'M', 'g', 'G'])
                .unwrap_or(s);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad(format!(
                    "Invalid {field} '{s}': expected a size like '768m' or '2g'"
                )));
            }
        }
    }
    if let Some(n) = integer(&resources["oom_score_adj"])
        && !(-1000..=1000).contains(&n)
    {
        return Err(bad(format!(
            "Invalid oom_score_adj '{n}': must be between -1000 and 1000"
        )));
    }
    if let Some(n) = integer(&resources["cpu_shares"])
        && !(2..=262144).contains(&n)
    {
        return Err(bad(format!(
            "Invalid cpu_shares '{n}': must be between 2 and 262144 (Docker's default is 1024)"
        )));
    }
    Ok(())
}

fn image_parts(image: &str) -> (String, &str, String) {
    let image = image.trim();
    let (path, digest) = image.split_once('@').unwrap_or((image, ""));
    let (repo, tag) = path
        .rsplit_once(':')
        .filter(|(_, tag)| !tag.contains('/'))
        .unwrap_or((path, ""));
    let lower = repo.to_lowercase();
    let repo = ["docker.io/", "index.docker.io/", "registry-1.docker.io/"]
        .iter()
        .find_map(|p| lower.strip_prefix(*p))
        .unwrap_or(&lower);
    (
        repo.strip_prefix("library/").unwrap_or(repo).to_owned(),
        tag,
        digest.to_lowercase(),
    )
}

fn validate_catalog(slug: &str, body: &Value, cat: &Catalog) -> Result<(), Error> {
    if cat.targets.is_empty()
        || cat.targets.values().any(|s| {
            !s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        })
    {
        return Err(error(
            StatusCode::CONFLICT,
            format!(
                "{slug} cannot be restored from the dashboard: it keeps its state in a host folder, or none. Use the command line steps in the backup guide."
            ),
        ));
    }
    let mut found = Vec::new();
    let image = body["image"].as_str().unwrap_or_default();
    let (repo, tag, digest) = image_parts(image);
    let (pinned, version, hash) = image_parts(&cat.image);
    if repo != pinned || pinned.is_empty() {
        found.push(format!("the image {image} is not the catalog's"));
    } else if (!version.is_empty() && version != tag) || (!hash.is_empty() && hash != digest) {
        found.push(format!("the image {image} is not the {} this worker's catalog pins. If the UI was updated and this worker was not, update the worker",cat.image));
    }
    let mut command = cat.command.clone();
    let mut extra = Vec::new();
    for (key, value) in body["env"].as_object().into_iter().flatten() {
        if !cat.env.contains(key) {
            extra.push(key.as_str());
        }
        command = command.replace(&format!("${{{key}}}"), value.as_str().unwrap_or_default());
    }
    if !command.split_whitespace().eq(body["command"]
        .as_str()
        .unwrap_or_default()
        .split_whitespace())
    {
        found.push("the command is not the catalog's".into());
    }
    if !extra.is_empty() {
        found.push(format!(
            "the env sets {}, which the catalog does not declare",
            extra.join(", ")
        ));
    }
    let mounted: BTreeMap<_, _> = body["volumes"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(source, m)| (norm(m["bind"].as_str().unwrap_or("")), source))
        .collect();
    let declared: BTreeSet<_> = cat
        .targets
        .keys()
        .chain(&cat.mounts)
        .map(|path| norm(path))
        .collect();
    let strange: Vec<_> = mounted
        .keys()
        .copied()
        .filter(|p| !declared.contains(p))
        .collect();
    if !strange.is_empty() {
        found.push(format!(
            "it mounts {}, which the catalog does not",
            strange.join(", ")
        ));
    }
    if !found.is_empty() {
        return Err(forbidden(format!(
            "A restore runs {slug} exactly as this worker's catalog does, and this one differs: {}. Nothing was restored.",
            found.join("; ")
        )));
    }
    for (target, volume) in &cat.targets {
        if mounted.get(norm(target)).copied() != Some(volume) {
            return Err(bad(format!(
                "A restore writes {target} into the volume {volume}, as this worker's catalog runs {slug}, and this deploy spec does not mount it there. Nothing was restored."
            )));
        }
    }
    Ok(())
}

fn approval(slug: &str, digest: &str, obs: &Value) -> Result<(), Error> {
    let reason = match obs["approval"].as_str() {
        Some("accepted")
            if obs["approved_sha256"].as_str().is_none_or(|s| s == digest)
                && obs["approved_slug"].as_str().is_none_or(|s| s == slug) =>
        {
            return Ok(());
        }
        Some("used") => "The password confirmation was already used; confirm again",
        Some("expired") => "The password confirmation has expired; confirm again",
        Some("unsigned") => "The password confirmation was not signed by this worker's UI",
        Some("accepted" | "mismatch") => "The password confirmation was given for another action",
        _ => "The password confirmation is missing or malformed",
    };
    Err(forbidden(
        json!({"error":"step_up_rejected","message":format!("{reason}. Nothing was restored.")}),
    ))
}

fn differences(want: &Tree, got: &Tree) -> Vec<String> {
    let paths: BTreeSet<_> = want.keys().chain(got.keys()).collect();
    let mut lines = Vec::new();
    for path in paths {
        let why = match (want.get(path), got.get(path)) {
            (None, Some(v)) if v.0 == "dir" => continue,
            (None, _) => "not in the backup".into(),
            (_, None) => "missing".into(),
            (Some(a), Some(b)) if a.0 != b.0 => format!("a {}, not a {}", b.0, a.0),
            (Some(a), Some(b)) if a.4 != b.4 => "different content".into(),
            (Some(a), Some(b)) if (a.1 & 0o777, a.2, a.3) != (b.1 & 0o777, b.2, b.3) => {
                "owner or permissions differ".into()
            }
            _ => continue,
        };
        let label = if path == "." {
            "the folder itself"
        } else {
            path.as_str()
        };
        lines.push(format!("{label}: {why}"));
    }
    lines
}

fn refused(status: StatusCode, detail: impl Into<String>, left: &[&str]) -> Error {
    let mut body = json!({"detail":detail.into()});
    if left.is_empty() {
        body["restored"] = json!(false);
    } else {
        body["left"] = json!(left);
    }
    (status, Json(body))
}

fn outcome(slug: &str, digest: &str, cat: &Catalog, expected: &Manifest, obs: &Value) -> Reply {
    let targets: Vec<_> = cat.targets.keys().collect();
    let want: BTreeSet<_> = targets.iter().map(|s| folder(s)).collect();
    let have: BTreeSet<_> = expected.keys().map(String::as_str).collect();
    if want.len() != targets.len() || want != have {
        let want = want.into_iter().collect::<Vec<_>>().join(", ");
        let have = if have.is_empty() {
            "nothing".into()
        } else {
            have.into_iter().collect::<Vec<_>>().join(", ")
        };
        return Err(refused(
            StatusCode::BAD_REQUEST,
            format!(
                "this backup holds {have}, but {slug} keeps {want}. It is not a backup of {slug}."
            ),
            &[],
        ));
    }
    let conflict = StatusCode::CONFLICT;
    match obs["restore"].as_str() {
        Some("unavailable") => {
            return Err(refused(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("Nothing was restored: {DOCKER_DOWN}"),
                &[],
            ));
        }
        Some("busy") => {
            return Err(refused(
                conflict,
                "Nothing was restored: another restore is running on this box. Try again when it ends.",
                &[],
            ));
        }
        Some("deploying") => {
            return Err(refused(
                conflict,
                format!(
                    "Nothing was restored: a deploy of {slug} is running on this box. Try again when it ends."
                ),
                &[],
            ));
        }
        Some("removing") => {
            return Err(refused(
                conflict,
                format!(
                    "Nothing was restored: a removal of {slug} is running on this box. Try again when it ends."
                ),
                &[],
            ));
        }
        _ => {}
    }
    if let Some(name) = nonempty(&obs["existing_container"]) {
        return Err(refused(
            conflict,
            format!(
                "Nothing was restored. {slug} already has a container on this box ({name}). A restore only creates a new one: back the running one up, remove it from the dashboard and say yes to deleting its data, then restore."
            ),
            &[],
        ));
    }
    if let Some(volume) = cat
        .targets
        .values()
        .find(|v| strings(&obs["existing_volumes"]).any(|s| s == v.as_str()))
    {
        return Err(refused(
            conflict,
            format!(
                "Nothing was restored. The volume {volume} already exists on this box. A restore never writes into an existing volume: if it holds nothing you need, remove it, then restore."
            ),
            &[],
        ));
    }
    if obs["restore"] == "failed" {
        let left: Vec<_> = strings(&obs["left"]).collect();
        // The worker names what its cleanup could not remove whenever it answers `left`.
        let note = match left.as_slice() {
            [] => String::new(),
            [one] => format!(" Could not remove the container {one}: remove it by hand."),
            many => format!(
                " Could not remove the containers {}: remove them by hand.",
                many.join(", ")
            ),
        };
        return Err(refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("The restore failed and was undone.{note}"),
            &left,
        ));
    }
    let readback = if obs["readback"].is_null() {
        None
    } else {
        Some(manifest(&obs["readback"], cat)?)
    };
    let mut files = 0;
    let empty = Tree::new();
    for target in &targets {
        let top = folder(target);
        let got = readback
            .as_ref()
            .unwrap_or(expected)
            .get(top)
            .unwrap_or(&empty);
        let diff = differences(&expected[top], got);
        if !diff.is_empty() {
            let mut shown = diff[..diff.len().min(5)].join("; ");
            if diff.len() > 5 {
                shown.push_str(&format!("; and {} more", diff.len() - 5));
            }
            let left: Vec<_> = cat.targets.values().map(String::as_str).collect();
            let (noun, verb, pronoun) = if left.len() == 1 {
                ("volume", "stays", "it is still the one")
            } else {
                ("volumes", "stay", "they are still the ones")
            };
            let note = format!(
                "The {noun} {} that this restore made {verb} on this box, so {slug} stays held: Docker deletes a volume by name only, so the worker cannot prove at the delete that {pronoun} this restore made. Remove the service with its data (Remove from this box, in the service's dashboard panel, offers it), then restore the backup again.",
                left.join(", ")
            );
            return Err(refused(
                conflict,
                format!(
                    "{target} does not read back as the backup: {shown}. The containers it made were removed. {note}"
                ),
                &left,
            ));
        }
        files += got.values().filter(|entry| entry.0 == "file").count();
    }
    Ok(Json(json!({"status":"restored","bundle_sha256":digest,
        "container_id":obs["container_id"].as_str().unwrap_or("synthetic-container"),
        "targets":targets,"files":files,"started":obs["started"]!=false,"state_id":obs["restored_state_id"].as_str()})))
}

async fn restore(
    Path(slug): Path<String>,
    Extension(Fixture(fixture)): Extension<Fixture>,
    request: Request,
) -> Reply {
    let obs = &fixture["backup"];
    let too_big = || error(StatusCode::PAYLOAD_TOO_LARGE, TOO_BIG);
    if let Some(s) = request
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        && !s.is_empty()
        && s.bytes().all(|b| b.is_ascii_digit())
        && s.parse::<usize>().unwrap_or(usize::MAX) > MAX_RESTORE
    {
        return Err(too_big());
    }
    let raw = to_bytes(request.into_body(), MAX_RESTORE)
        .await
        .map_err(|_| too_big())?;
    let mut body: Value = serde_json::from_slice(&raw).unwrap_or_default();
    drop(raw);
    let object = body
        .as_object_mut()
        .ok_or_else(|| bad("Expected a JSON object"))?;
    if !["bundle_b64", "passphrase", "approval"]
        .iter()
        .all(|k| object.get(*k).and_then(nonempty).is_some())
    {
        return Err(bad(
            "A restore needs the file, its passphrase and the approval",
        ));
    }
    let encoded = object.remove("bundle_b64").expect("required field");
    object.remove("approval");
    let cat = catalog(&slug, obs);
    validate_deploy(&slug, &body, &cat, obs)?;
    validate_catalog(&slug, &body, &cat)?;
    let bundle = STANDARD
        .decode(encoded.as_str().expect("validated string"))
        .map_err(|_| bad("The backup file is not valid base64"))?;
    drop(encoded);
    let digest = sha(&bundle);
    approval(&slug, &digest, obs)?;
    let nothing = |message: String| bad(format!("{message} Nothing was restored."));
    let (metadata, raw, tail) = header(&bundle).map_err(nothing)?;
    if metadata["mode"] != "passphrase" {
        return Err(nothing("This file is sealed to a key, not a passphrase. Its private key never goes through the dashboard: restore it with the command line steps in the backup guide.".into()));
    }
    let recorded = opened(&metadata, raw, tail, &body, obs).map_err(|s| nothing(s.into()))?;
    if metadata["metadata"]["slug"] != slug {
        let other = metadata["metadata"]["slug"]
            .as_str()
            .map(|s| format!("'{s}'"))
            .unwrap_or_else(|| "None".into());
        return Err(nothing(format!(
            "This is a backup of {other}, not of {slug}."
        )));
    }
    let expected = manifest(obs.get("archived").unwrap_or(&obs["live"]), &cat)?;
    if recorded != manifest_digest(&expected) {
        return Err(nothing(CHECKSUM.into()));
    }
    validate_manifest(&expected, obs).map_err(nothing)?;
    outcome(&slug, &digest, &cat, &expected, obs)
}
