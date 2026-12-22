//! Port of Go `internal/runtime/secretenv.go`: earner credentials outside Docker's
//! container config (`CASHPILOT_EARNER_SECRETS=file`).
//!
//! With the mode on, a catalog earner is created without the values of its secret
//! variables. Between create and start Desktop copies `/run/cashpilot-secret/env` and
//! the `cashpilot-env` start program into the container; the entrypoint becomes that
//! program and the arguments are the earner's own entrypoint and command.

use crate::secretshim::{self, Var};
use crate::tar;
use std::collections::BTreeMap;

/// Go: secretenv.go:54.
pub const EARNER_SECRETS_ENV: &str = "CASHPILOT_EARNER_SECRETS";
/// Go: secretenv.go:55-58.
pub const SECRET_DIR: &str = "/run/cashpilot-secret";
pub const SECRET_SHIM_NAME: &str = "cashpilot-env";
pub const SECRET_ENV_NAME: &str = "env";
pub const SECRET_SHIM_PATH: &str = "/run/cashpilot-secret/cashpilot-env";
/// Go: secretenv.go:60, the names (never the values) of the variables in the file.
pub const LABEL_SECRET_KEYS: &str = "cashpilot.secret-env";
/// Go: secretenv.go:63, how many leading arguments were the earner's own entrypoint.
pub const LABEL_SECRET_ENTRYPOINT: &str = "cashpilot.secret-env-entrypoint";
/// Go catalog.CustomPrefix.
pub const CUSTOM_PREFIX: &str = "custom-";

/// Go `EarnerSecretsMode` (secretenv.go:70-75) for a given value of the setting.
pub fn earner_secrets_mode_of(value: Option<&str>) -> &'static str {
    if value.is_some_and(|v| v.trim().eq_ignore_ascii_case("file")) {
        "file"
    } else {
        "env"
    }
}

/// Go `EarnerSecretsMode`, reading this process's environment.
pub fn earner_secrets_mode() -> &'static str {
    earner_secrets_mode_of(std::env::var(EARNER_SECRETS_ENV).ok().as_deref())
}

/// Go `EarnerSecretsReport` (secretenv.go:79-85): "unavailable" when the mode is on and
/// this build carries no start program for either family.
pub fn earner_secrets_report(
    mode: &str,
    shim_for: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> &'static str {
    if mode == "file" {
        if shim_for("amd64").is_none() && shim_for("arm64").is_none() {
            return "unavailable";
        }
        return "file";
    }
    "env"
}

/// One `docker.env` entry of a catalog service, as far as this file reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvItem {
    pub key: String,
    pub secret: bool,
    /// Whether the entry carries a `seed_file` block (seedfile.go keeps it in a file).
    pub seed_file: bool,
}

/// The parts of a catalog service that decide the plan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretService {
    pub custom: bool,
    /// `docker.secrets_in_file`; `Some(false)` opts the service out.
    pub secrets_in_file: Option<bool>,
    pub env: Vec<EnvItem>,
}

impl SecretService {
    /// Reads the catalog document (`cashpilot_catalog::Service::data`).
    pub fn from_catalog(data: &serde_json::Value, custom: bool) -> Self {
        let docker = &data["docker"];
        Self {
            custom,
            secrets_in_file: docker["secrets_in_file"].as_bool(),
            env: docker["env"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .map(|v| EnvItem {
                            key: v["key"].as_str().unwrap_or_default().to_owned(),
                            secret: v["secret"] == true,
                            seed_file: v.get("seed_file").is_some_and(|s| !s.is_null()),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        }
    }
}

/// Go `secretKeys` (secretenv.go:89-97): the secret variables in catalog order; a seed
/// kept in its file is not one.
pub fn secret_keys(svc: &SecretService) -> Vec<String> {
    svc.env
        .iter()
        .filter(|i| i.secret && !i.seed_file && !i.key.is_empty())
        .map(|i| i.key.clone())
        .collect()
}

/// Go `coversSecrets` (secretenv.go:100-108).
pub fn covers_secrets(svc: &SecretService, slug: &str) -> bool {
    if svc.custom || slug.starts_with(CUSTOM_PREFIX) {
        return false;
    }
    if svc.secrets_in_file == Some(false) {
        return false;
    }
    !secret_keys(svc).is_empty()
}

/// Go `secretPlan` (secretenv.go:111-121).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretPlan {
    pub env: Vec<String>,
    pub entrypoint: Vec<String>,
    pub cmd: Vec<String>,
    pub keys: Vec<String>,
    pub entrypoint_len: usize,
    pub file: Vec<u8>,
    pub shim: Vec<u8>,
    pub uid: u32,
    pub mode: u32,
}

/// Go `imageRun` (secretenv.go:124-127): what the image runs and as whom.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageRun {
    pub entrypoint: Vec<String>,
    pub cmd: Vec<String>,
    pub user: String,
}

/// The container config fields a plan sets (Go `container.Config`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretConfig {
    pub env: Vec<String>,
    pub entrypoint: Option<Vec<String>>,
    pub cmd: Option<Vec<String>>,
    pub labels: BTreeMap<String, String>,
}

/// The inputs of Go `planSecrets` (secretenv.go:132).
pub struct PlanInput<'a> {
    pub mode: &'a str,
    pub svc: &'a SecretService,
    pub slug: &'a str,
    pub env: &'a BTreeMap<String, String>,
    /// `None` keeps the image's command (Go nil), and so does an empty list when the
    /// entrypoint is `None` or empty too, as Docker reads it.
    pub cmd: Option<&'a [String]>,
    /// `None` keeps the image's entrypoint (Go nil).
    pub entrypoint: Option<&'a [String]>,
    pub image: &'a ImageRun,
    pub family: &'a str,
    pub shim_for: &'a dyn Fn(&str) -> Option<Vec<u8>>,
}

/// Go `planSecrets` (secretenv.go:132-228): the plan for this earner, or `None` to
/// create it as before. `log` gets Go's log lines.
pub fn plan_secrets(input: &PlanInput<'_>, log: &mut dyn FnMut(String)) -> Option<SecretPlan> {
    let slug = input.slug;
    if input.mode != "file" || !covers_secrets(input.svc, slug) {
        return None;
    }
    let mut vars: Vec<Var> = Vec::new();
    for key in secret_keys(input.svc) {
        if let Some(value) = input.env.get(&key).filter(|v| !v.is_empty()) {
            vars.push(Var::new(&key, value));
        }
    }
    if vars.is_empty() {
        return None;
    }
    let Some(shim) = (input.shim_for)(input.family) else {
        log(format!(
            "{EARNER_SECRETS_ENV}=file is set, but this build has no start program for {:?}; {slug} keeps its credentials in its environment",
            input.family
        ));
        return None;
    };
    let mut secret = std::collections::BTreeSet::new();
    for v in &vars {
        if v.value.contains(&0) {
            log(format!(
                "A credential of {slug} holds a NUL byte; it keeps its credentials in its environment"
            ));
            return None;
        }
        secret.insert(v.name.clone());
    }
    let contains = |hay: &str, v: &Var| {
        hay.as_bytes()
            .windows(v.value.len())
            .any(|w| w == v.value.as_slice())
    };
    let mut rest = Vec::new();
    for (key, value) in input.env {
        if secret.contains(key) {
            continue;
        }
        for v in &vars {
            if contains(value, v) {
                log(format!(
                    "{key} of {slug} holds a credential; it keeps its credentials in its environment"
                ));
                return None;
            }
        }
        rest.push(format!("{key}={value}"));
    }
    rest.sort();

    let mut base: Vec<String> = input.image.entrypoint.clone();
    if let Some(entrypoint) = input.entrypoint {
        base = entrypoint.to_vec();
        if base.len() == 1 && base[0].is_empty() {
            // Docker reads [""] as no entrypoint, so nothing precedes the command.
            base = Vec::new();
        }
    }
    let mut tokens: Vec<String> = input.cmd.map(<[String]>::to_vec).unwrap_or_default();
    if tokens.is_empty() && input.entrypoint.is_none_or(<[String]>::is_empty) {
        // Docker drops the image's CMD when the entrypoint is set on create. It goes by
        // length, so an empty list sets nothing; Go's callers only ever pass nil here.
        tokens = input.image.cmd.clone();
    }
    for token in base.iter().chain(tokens.iter()) {
        for v in &vars {
            if token.contains(&format!("${{{}}}", v.name)) {
                log(format!(
                    "The command of {slug} already holds ${{{}}}; it keeps its credentials in its environment",
                    v.name
                ));
                return None;
            }
        }
    }
    for token in &base {
        for v in &vars {
            if contains(token, v) {
                log(format!(
                    "The entrypoint of {slug} holds a credential; it keeps its credentials in its environment"
                ));
                return None;
            }
        }
    }
    for token in tokens.iter_mut() {
        *token = secretshim::hide_str(token, &vars);
    }
    let entrypoint_len = base.len();
    let mut argv = base;
    argv.extend(tokens);
    if argv.is_empty() {
        log(format!(
            "{slug} has no entrypoint or command to start; it keeps its credentials in its environment"
        ));
        return None;
    }
    // The start program must read back exactly these variables: with a name it refuses,
    // too many of them or too large a file, the earner would never start.
    let file = secretshim::encode(&vars);
    match secretshim::parse(&file) {
        Ok(back) if back == vars => {}
        other => {
            let why = other
                .err()
                .unwrap_or_else(|| "a name holds \"=\"".to_owned());
            log(format!(
                "The start program cannot read the credentials of {slug} ({why}); it keeps its credentials in its environment"
            ));
            return None;
        }
    }
    let (uid, mode) = secret_owner(&input.image.user);
    Some(SecretPlan {
        env: rest,
        entrypoint: vec![SECRET_SHIM_PATH.to_owned()],
        cmd: argv,
        keys: vars.iter().map(|v| v.name.clone()).collect(),
        entrypoint_len,
        file,
        shim,
        uid,
        mode,
    })
}

/// Go `secretOwner` (secretenv.go:235-246).
pub fn secret_owner(user: &str) -> (u32, u32) {
    let trimmed = user.trim();
    let name = trimmed.split_once(':').map_or(trimmed, |(n, _)| n);
    if name.is_empty() || name == "root" || name == "0" {
        return (0, 0o400);
    }
    if is_digits(name) {
        // Go strconv.Atoi: a number too large for an int falls through to 0, 0o444.
        if let Ok(uid) = name.parse::<i64>()
            && let Ok(uid) = u32::try_from(uid)
        {
            return (uid, 0o400);
        }
    }
    (0, 0o444)
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

impl SecretPlan {
    /// Go `apply` (secretenv.go:258-267).
    pub fn apply(&self, cfg: &mut SecretConfig) {
        cfg.env = self.env.clone();
        cfg.entrypoint = Some(self.entrypoint.clone());
        cfg.cmd = Some(self.cmd.clone());
        cfg.labels
            .insert(LABEL_SECRET_KEYS.to_owned(), self.keys.join(","));
        cfg.labels.insert(
            LABEL_SECRET_ENTRYPOINT.to_owned(),
            self.entrypoint_len.to_string(),
        );
    }

    /// Go `archive` (secretenv.go:272-299): the folder as a tar for CopyToContainer at
    /// "/". Only run/cashpilot-secret is in it, so the image's /run keeps its owner.
    pub fn archive(&self, mtime: u64) -> Vec<u8> {
        let dir = SECRET_DIR.trim_start_matches('/');
        let mut w = tar::Writer::new();
        w.dir(&format!("{dir}/"), 0o755, mtime);
        w.file(
            &format!("{dir}/{SECRET_SHIM_NAME}"),
            &self.shim,
            0o555,
            0,
            mtime,
        );
        w.file(
            &format!("{dir}/{SECRET_ENV_NAME}"),
            &self.file,
            self.mode,
            self.uid,
            mtime,
        );
        w.finish()
    }
}

/// Go `secretShaped` (secretenv.go:302-304).
pub fn secret_shaped(cfg: Option<&SecretConfig>) -> bool {
    cfg.is_some_and(|c| {
        c.entrypoint.as_deref() == Some(&[SECRET_SHIM_PATH.to_owned()][..])
            && c.labels
                .get(LABEL_SECRET_KEYS)
                .is_some_and(|v| !v.is_empty())
    })
}

/// Go `secretLogicalView` (secretenv.go:308-321): the earner's own entrypoint and the
/// secret keys of a container made by a plan.
pub fn secret_logical_view(cfg: &SecretConfig) -> (Vec<String>, Vec<String>) {
    let n: usize = cfg
        .labels
        .get(LABEL_SECRET_ENTRYPOINT)
        .and_then(|v| v.parse::<i64>().ok())
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);
    let cmd = cfg.cmd.clone().unwrap_or_default();
    let entrypoint = if n > 0 && n <= cmd.len() {
        cmd[..n].to_vec()
    } else {
        Vec::new()
    };
    let keys = cfg
        .labels
        .get(LABEL_SECRET_KEYS)
        .map(|v| {
            v.split(',')
                .filter(|k| !k.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    (entrypoint, keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The test password, assembled at run time so no literal looks like one. It
    /// keeps Go's shape: a symbol and a space, which the command must carry whole.
    fn pass() -> String {
        ["p@", "ss", " ", "wo", "rd"].concat()
    }

    const TEST_SHIM: &[u8] = b"#!fake start program";

    fn shim_on(family: &str) -> Option<Vec<u8>> {
        (family == "amd64" || family == "arm64").then(|| TEST_SHIM.to_vec())
    }

    // Go: secretenv_test.go:31-41.
    fn honeygain() -> SecretService {
        SecretService {
            custom: false,
            secrets_in_file: None,
            env: vec![
                EnvItem {
                    key: "HONEYGAIN_EMAIL".into(),
                    ..Default::default()
                },
                EnvItem {
                    key: "HONEYGAIN_PASSWORD".into(),
                    secret: true,
                    seed_file: false,
                },
                EnvItem {
                    key: "HONEYGAIN_DEVICE_NAME".into(),
                    ..Default::default()
                },
            ],
        }
    }

    fn honeygain_env() -> BTreeMap<String, String> {
        [
            ("HONEYGAIN_EMAIL", "me@example.com"),
            ("HONEYGAIN_PASSWORD", pass().as_str()),
            ("HONEYGAIN_DEVICE_NAME", "box"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
    }

    /// Go buildCommandArgs of the Honeygain template with honeygain_env().
    fn honeygain_cmd() -> Vec<String> {
        [
            "-tou-accept",
            "-email",
            "me@example.com",
            "-pass",
            pass().as_str(),
            "-device",
            "box",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    // Go's table helper takes each input on its own.
    #[allow(clippy::too_many_arguments)]
    fn plan(
        mode: &str,
        svc: &SecretService,
        slug: &str,
        env: &BTreeMap<String, String>,
        cmd: Option<&[String]>,
        entrypoint: Option<&[String]>,
        image: &ImageRun,
        family: &str,
    ) -> (Option<SecretPlan>, Vec<String>) {
        let mut logs = Vec::new();
        let p = plan_secrets(
            &PlanInput {
                mode,
                svc,
                slug,
                env,
                cmd,
                entrypoint,
                image,
                family,
                shim_for: &shim_on,
            },
            &mut |l| logs.push(l),
        );
        (p, logs)
    }

    fn honeygain_plan(user: &str) -> Option<SecretPlan> {
        let image = ImageRun {
            entrypoint: vec!["./honeygain".into()],
            user: user.into(),
            ..Default::default()
        };
        plan(
            "file",
            &honeygain(),
            "honeygain",
            &honeygain_env(),
            Some(&honeygain_cmd()),
            None,
            &image,
            "amd64",
        )
        .0
    }

    // Go: secretenv_test.go:54-68.
    #[test]
    fn nothing_changes_until_the_owner_turns_it_on() {
        for value in ["", "env", "files", "1"] {
            assert_eq!(earner_secrets_mode_of(Some(value)), "env");
        }
        assert_eq!(earner_secrets_mode_of(None), "env");
        assert_eq!(earner_secrets_mode_of(Some(" FILE ")), "file");
        let image = ImageRun {
            entrypoint: vec!["./honeygain".into()],
            ..Default::default()
        };
        assert!(
            plan(
                "env",
                &honeygain(),
                "honeygain",
                &honeygain_env(),
                Some(&honeygain_cmd()),
                None,
                &image,
                "amd64"
            )
            .0
            .is_none()
        );
        assert!(honeygain_plan("").is_some());
    }

    // Go: secretenv_test.go:70-104.
    #[test]
    fn the_password_leaves_the_config_and_the_earner_gets_the_same_arguments() {
        let p = honeygain_plan("appuser").unwrap();
        let mut cfg = SecretConfig::default();
        cfg.labels
            .insert("cashpilot.service".into(), "honeygain".into());
        p.apply(&mut cfg);
        let entry = cfg.entrypoint.clone().unwrap();
        let cmd = cfg.cmd.clone().unwrap();
        for item in cfg.env.iter().chain(entry.iter()).chain(cmd.iter()) {
            assert!(!item.contains(&pass()), "{item}");
        }
        assert_eq!(entry, vec![SECRET_SHIM_PATH.to_owned()]);
        let vars = secretshim::parse(&p.file).unwrap();
        let got: Vec<String> = cmd
            .iter()
            .map(|a| secretshim::expand_str(a, &vars))
            .collect();
        assert_eq!(
            got,
            [
                "./honeygain",
                "-tou-accept",
                "-email",
                "me@example.com",
                "-pass",
                pass().as_str(),
                "-device",
                "box"
            ]
        );
        // The fixed vector: the config Docker would keep.
        assert_eq!(
            cmd,
            [
                "./honeygain",
                "-tou-accept",
                "-email",
                "me@example.com",
                "-pass",
                "${HONEYGAIN_PASSWORD}",
                "-device",
                "box"
            ]
        );
        assert_eq!(
            cfg.env,
            [
                "HONEYGAIN_DEVICE_NAME=box",
                "HONEYGAIN_EMAIL=me@example.com"
            ]
        );
        assert_eq!(cfg.labels[LABEL_SECRET_KEYS], "HONEYGAIN_PASSWORD");
        assert_eq!(cfg.labels[LABEL_SECRET_ENTRYPOINT], "1");
        assert_eq!(cfg.labels["cashpilot.service"], "honeygain");
        assert!(secret_shaped(Some(&cfg)));
        assert_eq!(
            secret_logical_view(&cfg),
            (
                vec!["./honeygain".to_owned()],
                vec!["HONEYGAIN_PASSWORD".to_owned()]
            )
        );
    }

    // Go: secretenv_test.go:127-168.
    #[test]
    fn the_files_belong_to_the_earners_user() {
        for (user, uid, mode) in [
            ("", 0, 0o400),
            ("root", 0, 0o400),
            ("0:0", 0, 0o400),
            ("1000", 1000, 0o400),
            ("1000:1000", 1000, 0o400),
            ("1000000000", 1_000_000_000, 0o400),
            ("appuser", 0, 0o444),
        ] {
            let p = honeygain_plan(user).unwrap();
            let entries = tar::read_all(&p.archive(1_700_000_000)).unwrap();
            let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(
                names,
                [
                    "run/cashpilot-secret/",
                    "run/cashpilot-secret/cashpilot-env",
                    "run/cashpilot-secret/env"
                ]
            );
            let env = &entries[2];
            let shim = &entries[1];
            assert_eq!((env.uid, env.gid, env.mode), (uid, uid, mode), "{user}");
            assert_eq!((shim.uid, shim.mode), (0, 0o555), "{user}");
            assert_eq!(entries[0].mode, 0o755);
            assert_eq!(
                env.data,
                format!("HONEYGAIN_PASSWORD={}\0", pass()).into_bytes()
            );
            assert_eq!(shim.data, TEST_SHIM);
        }
    }

    // Go: secretenv_test.go:170-219, with Go's log line for each refusal.
    #[test]
    fn the_earner_keeps_its_environment_when_the_plan_cannot_work() {
        let image = ImageRun {
            entrypoint: vec!["./honeygain".into()],
            ..Default::default()
        };
        let run = |svc: SecretService,
                   slug: &str,
                   env: BTreeMap<String, String>,
                   cmd: Vec<String>,
                   ep: Option<Vec<String>>,
                   family: &str| {
            plan(
                "file",
                &svc,
                slug,
                &env,
                Some(&cmd),
                ep.as_deref(),
                &image,
                family,
            )
        };
        let mut custom = honeygain();
        custom.custom = true;
        assert_eq!(
            run(
                custom,
                "custom-honeygain",
                honeygain_env(),
                honeygain_cmd(),
                None,
                "amd64"
            ),
            (None, vec![])
        );
        let mut opted = honeygain();
        opted.secrets_in_file = Some(false);
        assert_eq!(
            run(
                opted,
                "honeygain",
                honeygain_env(),
                honeygain_cmd(),
                None,
                "amd64"
            ),
            (None, vec![])
        );
        let mut env = honeygain_env();
        env.insert("HONEYGAIN_PASSWORD".into(), String::new());
        assert_eq!(
            run(
                honeygain(),
                "honeygain",
                env,
                honeygain_cmd(),
                None,
                "amd64"
            ),
            (None, vec![])
        );
        assert_eq!(
            run(honeygain(), "honeygain", honeygain_env(), honeygain_cmd(), None, "arm"),
            (None, vec!["CASHPILOT_EARNER_SECRETS=file is set, but this build has no start program for \"arm\"; honeygain keeps its credentials in its environment".to_owned()])
        );
        let mut env = honeygain_env();
        env.insert("HONEYGAIN_PASSWORD".into(), "a\0b".into());
        assert_eq!(
            run(honeygain(), "honeygain", env, honeygain_cmd(), None, "amd64"),
            (None, vec!["A credential of honeygain holds a NUL byte; it keeps its credentials in its environment".to_owned()])
        );
        let mut cmd = honeygain_cmd();
        cmd.push("${HONEYGAIN_PASSWORD}".into());
        assert_eq!(
            run(honeygain(), "honeygain", honeygain_env(), cmd, None, "amd64"),
            (None, vec!["The command of honeygain already holds ${HONEYGAIN_PASSWORD}; it keeps its credentials in its environment".to_owned()])
        );
        assert_eq!(
            run(honeygain(), "honeygain", honeygain_env(), honeygain_cmd(), Some(vec!["/run".into(), pass()]), "amd64"),
            (None, vec!["The entrypoint of honeygain holds a credential; it keeps its credentials in its environment".to_owned()])
        );
        let mut env = honeygain_env();
        env.insert("HONEYGAIN_DEVICE_NAME".into(), format!("box-{}", pass()));
        assert_eq!(
            run(honeygain(), "honeygain", env, honeygain_cmd(), None, "amd64"),
            (None, vec!["HONEYGAIN_DEVICE_NAME of honeygain holds a credential; it keeps its credentials in its environment".to_owned()])
        );
        // The positive control.
        assert!(
            run(
                honeygain(),
                "honeygain",
                honeygain_env(),
                honeygain_cmd(),
                None,
                "amd64"
            )
            .0
            .is_some()
        );
    }

    // A plan the start program cannot read would leave the earner at exit 126.
    #[test]
    fn credentials_the_start_program_cannot_read_stay_in_the_environment() {
        let run = |names: &[String], value: &str| {
            let svc = SecretService {
                env: names
                    .iter()
                    .map(|n| EnvItem {
                        key: n.clone(),
                        secret: true,
                        seed_file: false,
                    })
                    .collect(),
                ..Default::default()
            };
            let env = names
                .iter()
                .map(|n| (n.clone(), value.to_owned()))
                .collect();
            let image = ImageRun {
                entrypoint: vec!["/earner".into()],
                ..Default::default()
            };
            plan("file", &svc, "earner", &env, None, None, &image, "amd64")
        };
        let numbered = |n: usize| (0..n).map(|i| format!("K{i}")).collect::<Vec<_>>();
        for (names, value, why) in [
            (
                vec!["API-KEY".to_owned()],
                "v".to_owned(),
                "record 1 of the env file is not NAME=value",
            ),
            (vec!["A=B".to_owned()], "v".to_owned(), "a name holds \"=\""),
            (
                numbered(secretshim::MAX_VARS + 1),
                "v".to_owned(),
                "the env file holds too many variables",
            ),
            (
                vec!["KEY".to_owned()],
                "v".repeat(secretshim::MAX_FILE),
                "the env file is too large",
            ),
        ] {
            let (p, logs) = run(&names, &value);
            assert!(p.is_none(), "{why}");
            assert_eq!(
                logs,
                [format!(
                    "The start program cannot read the credentials of earner ({why}); it keeps its credentials in its environment"
                )]
            );
        }
        let (p, logs) = run(&numbered(secretshim::MAX_VARS), "v");
        assert!(p.is_some() && logs.is_empty(), "{logs:?}");
    }

    // Go: secretenv_test.go:221-235.
    #[test]
    fn the_image_command_is_kept_when_the_catalog_sets_none() {
        let svc = SecretService {
            env: vec![EnvItem {
                key: "RP_API_KEY".into(),
                secret: true,
                seed_file: false,
            }],
            ..Default::default()
        };
        let env: BTreeMap<String, String> = [(
            "RP_API_KEY".to_owned(),
            ["fake", "repocket", "api", "key"].join("-"),
        )]
        .into();
        let image = ImageRun {
            entrypoint: vec!["/usr/local/bin/repocket".into()],
            cmd: vec!["--serve".into()],
            ..Default::default()
        };
        let p = plan("file", &svc, "repocket", &env, None, None, &image, "arm64")
            .0
            .unwrap();
        assert_eq!(p.cmd, ["/usr/local/bin/repocket", "--serve"]);
        assert_eq!(p.entrypoint_len, 1);
        assert!(p.env.is_empty());
        let ep = vec!["/bin/run".to_owned()];
        let p = plan(
            "file",
            &svc,
            "repocket",
            &env,
            None,
            Some(&ep),
            &image,
            "arm64",
        )
        .0
        .unwrap();
        assert_eq!(p.cmd, ["/bin/run"]);
    }

    // Docker inherits the image's command when both lists are empty, and the image's
    // entrypoint only when none is given. [""] has one item, so it is a set entrypoint.
    #[test]
    fn an_empty_list_keeps_the_image_command_as_docker_does() {
        let image = ImageRun {
            entrypoint: vec!["/earner".into()],
            cmd: vec!["--serve".into()],
            ..Default::default()
        };
        let list = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let (none, blank, run, flag) = (list(&[]), list(&[""]), list(&["/run"]), list(&["-x"]));
        // (command, entrypoint, the arguments, how many are the entrypoint)
        for (cmd, entrypoint, want, len) in [
            (None, None, list(&["/earner", "--serve"]), 1),
            (Some(&none), None, list(&["/earner", "--serve"]), 1),
            (None, Some(&none), list(&["--serve"]), 0),
            (Some(&none), Some(&none), list(&["--serve"]), 0),
            (Some(&flag), None, list(&["/earner", "-x"]), 1),
            (Some(&flag), Some(&none), list(&["-x"]), 0),
            (None, Some(&run), list(&["/run"]), 1),
            (Some(&none), Some(&run), list(&["/run"]), 1),
            (Some(&flag), Some(&run), list(&["/run", "-x"]), 1),
            (None, Some(&blank), list(&[]), 0),
            (Some(&none), Some(&blank), list(&[]), 0),
        ] {
            let (p, logs) = plan(
                "file",
                &honeygain(),
                "honeygain",
                &honeygain_env(),
                cmd.map(Vec::as_slice),
                entrypoint.map(Vec::as_slice),
                &image,
                "amd64",
            );
            let got = p.map(|p| (p.cmd, p.entrypoint_len));
            let want = (!want.is_empty()).then_some((want, len));
            assert_eq!(got, want, "{cmd:?} {entrypoint:?} {logs:?}");
        }
        // An inherited command is still checked and still hides the credential.
        let image = ImageRun {
            cmd: vec!["-pass".into(), pass()],
            ..image
        };
        let p = plan(
            "file",
            &honeygain(),
            "honeygain",
            &honeygain_env(),
            Some(&none),
            None,
            &image,
            "amd64",
        )
        .0
        .unwrap();
        assert_eq!(p.cmd, ["/earner", "-pass", "${HONEYGAIN_PASSWORD}"]);
    }

    // Go: secretenv_test.go:237-249.
    #[test]
    fn an_empty_entrypoint_clears_it_and_the_command_runs_first() {
        let image = ImageRun {
            entrypoint: vec!["./honeygain".into()],
            ..Default::default()
        };
        let empty = vec![String::new()];
        let p = plan(
            "file",
            &honeygain(),
            "honeygain",
            &honeygain_env(),
            Some(&honeygain_cmd()),
            Some(&empty),
            &image,
            "amd64",
        )
        .0
        .unwrap();
        assert_eq!(p.cmd[0], "-tou-accept");
        assert_eq!(p.entrypoint_len, 0);
        let (p, logs) = plan(
            "file",
            &honeygain(),
            "honeygain",
            &honeygain_env(),
            None,
            Some(&empty),
            &image,
            "amd64",
        );
        assert!(p.is_none());
        assert_eq!(
            logs,
            [
                "honeygain has no entrypoint or command to start; it keeps its credentials in its environment"
            ]
        );
    }

    // Go: secretenv_test.go:251-267.
    #[test]
    fn the_heartbeat_reports_the_setting() {
        assert_eq!(earner_secrets_report("file", &|_| None), "unavailable");
        assert_eq!(
            earner_secrets_report("file", &|_| Some(TEST_SHIM.to_vec())),
            "file"
        );
        assert_eq!(
            earner_secrets_report("env", &|_| Some(TEST_SHIM.to_vec())),
            "env"
        );
    }

    #[test]
    fn secret_service_reads_the_catalog_document() {
        let data = serde_json::json!({"docker": {"secrets_in_file": false, "env": [
            {"key": "A", "secret": true},
            {"key": "SEED", "secret": true, "seed_file": {"path": "/data/x.yml"}},
            {"key": "B"}
        ]}});
        let svc = SecretService::from_catalog(&data, false);
        assert_eq!(svc.secrets_in_file, Some(false));
        assert_eq!(secret_keys(&svc), ["A"]);
        assert!(!covers_secrets(&svc, "x"));
    }
}
