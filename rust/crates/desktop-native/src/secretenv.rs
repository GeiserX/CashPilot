//! Port of Go `internal/runtime/secretenv.go`: earner credentials outside Docker's
//! container config (`CASHPILOT_EARNER_SECRETS=file`).
//!
//! With the mode on, a catalog earner is created without the values of its secret
//! variables. Between create and start Desktop copies `/run/cashpilot-secret/env` and
//! the `cashpilot-env` start program into the container; the entrypoint becomes that
//! program and the arguments are the earner's own entrypoint and command.

use crate::secretshim::{self, Var};
use crate::tar;
use cashpilot_desktop_runtime::start_program::StartPrograms;
use std::collections::BTreeMap;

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

/// Go `EarnerSecretsReport` (secretenv.go:79-85): "unavailable" when secrets as a file are
/// chosen and this build has no start program.
pub fn earner_secrets_report(chosen: bool, programs: StartPrograms) -> &'static str {
    match (chosen, programs.any()) {
        (true, true) => "file",
        (true, false) => "unavailable",
        (false, _) => "env",
    }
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

/// Go `secretPlan` (secretenv.go:111-121). `file` has the values, so `Debug` shows only names.
#[derive(Clone, PartialEq, Eq)]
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

impl std::fmt::Debug for SecretPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretPlan")
            .field("keys", &self.keys)
            .field("uid", &self.uid)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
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
    pub slug: &'a str,
    /// The variables that go into the file: [`keys_in_file`].
    pub keys: &'a [String],
    pub env: &'a BTreeMap<String, String>,
    /// An empty list keeps the image's command when no entrypoint is set, as Docker reads it.
    pub cmd: &'a [String],
    /// `None` keeps the image's entrypoint (Go nil).
    pub entrypoint: Option<&'a [String]>,
    pub image: &'a ImageRun,
    /// The start program for the machine that Docker runs on.
    pub shim: Option<&'a [u8]>,
}

/// Why a service cannot get its logins as a file. No text has a value in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoPlan {
    /// This build has no start program for the machine.
    NoProgram,
    Because(String),
}

/// The variables of `svc` that go into the file, or none when it is not covered.
pub fn keys_in_file(svc: &SecretService, slug: &str) -> Vec<String> {
    if covers_secrets(svc, slug) {
        secret_keys(svc)
    } else {
        Vec::new()
    }
}

fn holds(text: &str, v: &Var) -> bool {
    text.as_bytes()
        .windows(v.value.len())
        .any(|w| w == v.value.as_slice())
}

/// The variables with a value among `keys`, unless Docker would keep one of the values after all
/// or the start program cannot hand it on. It needs no image, so ask before anything is changed.
pub fn values_for_file(
    slug: &str,
    keys: &[String],
    env: &BTreeMap<String, String>,
) -> Result<Vec<Var>, String> {
    let with_value = |key: &String| env.get(key).filter(|v| !v.is_empty());
    let vars: Vec<Var> = keys
        .iter()
        .filter_map(|key| Some(Var::new(key, with_value(key)?)))
        .collect();
    let why = |what: String| {
        format!(
            "{slug} cannot get its logins as a file: {what}, or set \"Earner secrets delivery\" to env. Nothing was changed"
        )
    };
    for v in &vars {
        let name = &v.name;
        if v.value.contains(&0) {
            return Err(why(format!(
                "{name} holds a NUL character. Enter it again without that"
            )));
        }
        for (key, value) in env {
            if !vars.iter().any(|v| v.name == *key) && holds(value, v) {
                return Err(why(format!(
                    "the text of {name} is also in {key}, which Docker shows to every program that may ask it. Give them different texts"
                )));
            }
        }
    }
    // The start program must read back exactly these variables: with a name it refuses,
    // too many of them or too large a file, the earner would never start.
    let file = secretshim::encode(&vars);
    match secretshim::parse(&file) {
        Ok(back) if back == vars => Ok(vars),
        other => {
            let what = other.err().unwrap_or("a name holds \"=\"".to_owned());
            Err(why(format!(
                "the start program cannot read them ({what}). Use shorter texts"
            )))
        }
    }
}

/// Go `planSecrets` (secretenv.go:132-228): the plan for this earner, or `None` when it has
/// nothing for the file. Go creates the container with plain variables when there can be no
/// plan. Here that is an error, because the user chose the file.
pub fn plan_secrets(input: &PlanInput<'_>) -> Result<Option<SecretPlan>, NoPlan> {
    let slug = input.slug;
    let because = |what: String| {
        NoPlan::Because(format!(
            "{slug} cannot get its logins as a file: {what}. Set \"Earner secrets delivery\" to env to deploy it. Nothing was changed"
        ))
    };
    let vars = values_for_file(slug, input.keys, input.env).map_err(NoPlan::Because)?;
    if vars.is_empty() {
        return Ok(None);
    }
    let shim = input.shim.ok_or(NoPlan::NoProgram)?;
    let mut rest: Vec<String> = input
        .env
        .iter()
        .filter(|(key, _)| !vars.iter().any(|v| v.name == **key))
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    rest.sort();

    let mut base: Vec<String> = input.image.entrypoint.clone();
    if let Some(entrypoint) = input.entrypoint {
        base = entrypoint.to_vec();
        if base.len() == 1 && base[0].is_empty() {
            // Docker reads [""] as no entrypoint, so nothing precedes the command.
            base = Vec::new();
        }
    }
    let mut tokens: Vec<String> = input.cmd.to_vec();
    if tokens.is_empty() && input.entrypoint.is_none_or(<[String]>::is_empty) {
        // Docker drops the image's CMD when the entrypoint is set on create. It goes by
        // length, so an empty list sets nothing; Go's callers only ever pass nil here.
        tokens = input.image.cmd.clone();
    }
    for v in &vars {
        let name = &v.name;
        let written = format!("${{{name}}}");
        if base.iter().chain(&tokens).any(|t| t.contains(&written)) {
            // The program would fill it in, changing an argument that is meant as written.
            return Err(because(format!("its command already holds {written}")));
        }
        if base.iter().any(|t| holds(t, v)) {
            return Err(because(format!("its entrypoint holds the text of {name}")));
        }
    }
    for token in tokens.iter_mut() {
        *token = secretshim::hide_str(token, &vars);
    }
    let entrypoint_len = base.len();
    let mut argv = base;
    argv.extend(tokens);
    if argv.is_empty() {
        return Err(because("its image has nothing to start".to_owned()));
    }
    let (uid, mode) = secret_owner(&input.image.user);
    Ok(Some(SecretPlan {
        env: rest,
        entrypoint: vec![SECRET_SHIM_PATH.to_owned()],
        cmd: argv,
        keys: vars.iter().map(|v| v.name.clone()).collect(),
        entrypoint_len,
        file: secretshim::encode(&vars),
        shim: shim.to_vec(),
        uid,
        mode,
    }))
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

    fn plan(
        svc: &SecretService,
        slug: &str,
        env: &BTreeMap<String, String>,
        cmd: &[String],
        entrypoint: Option<&[String]>,
        image: &ImageRun,
    ) -> Result<Option<SecretPlan>, String> {
        let input = PlanInput {
            slug,
            keys: &keys_in_file(svc, slug),
            env,
            cmd,
            entrypoint,
            image,
            shim: Some(TEST_SHIM),
        };
        plan_secrets(&input).map_err(|no| match no {
            NoPlan::NoProgram => "no program".to_owned(),
            NoPlan::Because(why) => why,
        })
    }

    fn honeygain_plan(user: &str) -> Option<SecretPlan> {
        let image = ImageRun {
            entrypoint: vec!["./honeygain".into()],
            user: user.into(),
            ..Default::default()
        };
        plan(
            &honeygain(),
            "honeygain",
            &honeygain_env(),
            &honeygain_cmd(),
            None,
            &image,
        )
        .unwrap()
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

    // Go: secretenv_test.go:170-219. Go keeps the plain variables in the first three cases and in
    // all the others; here the others are refused, and no refusal has a value in it.
    #[test]
    fn a_login_that_cannot_go_into_the_file_is_refused() {
        let image = ImageRun {
            entrypoint: vec!["./honeygain".into()],
            ..Default::default()
        };
        let run = |svc: &SecretService, slug: &str, env: &BTreeMap<String, String>| {
            plan(svc, slug, env, &honeygain_cmd(), None, &image)
        };
        let with = |key: &str, value: String| {
            let mut env = honeygain_env();
            env.insert(key.to_owned(), value);
            env
        };
        let (mut own, mut opted) = (honeygain(), honeygain());
        own.custom = true;
        opted.secrets_in_file = Some(false);
        let all = honeygain_env();
        assert_eq!(run(&own, "honeygain", &all), Ok(None));
        assert_eq!(run(&honeygain(), "custom-honeygain", &all), Ok(None));
        assert_eq!(run(&opted, "honeygain", &all), Ok(None));
        let empty = with("HONEYGAIN_PASSWORD", String::new());
        assert_eq!(run(&honeygain(), "honeygain", &empty), Ok(None));
        assert!(run(&honeygain(), "honeygain", &all).unwrap().is_some());

        let refused = |got: Result<Option<SecretPlan>, String>, why: &str| {
            let text = got.unwrap_err();
            for part in ["honeygain", why, "to env", "Nothing was changed"] {
                assert!(text.contains(part), "{part}: {text}");
            }
            assert!(!text.contains(&pass()), "{text}");
        };
        let env = with("HONEYGAIN_PASSWORD", "a\0b".into());
        refused(
            run(&honeygain(), "honeygain", &env),
            "HONEYGAIN_PASSWORD holds a NUL",
        );
        let both = "HONEYGAIN_PASSWORD is also in HONEYGAIN_DEVICE_NAME";
        for text in [pass(), format!("box-{}", pass())] {
            let env = with("HONEYGAIN_DEVICE_NAME", text);
            refused(run(&honeygain(), "honeygain", &env), both);
        }
        let mut cmd = honeygain_cmd();
        cmd.push("${HONEYGAIN_PASSWORD}".into());
        refused(
            plan(&honeygain(), "honeygain", &all, &cmd, None, &image),
            "already holds ${HONEYGAIN_PASSWORD}",
        );
        let ep = ["/run".to_owned(), pass()];
        refused(
            plan(
                &honeygain(),
                "honeygain",
                &all,
                &cmd[..1],
                Some(&ep),
                &image,
            ),
            "entrypoint holds the text of HONEYGAIN_PASSWORD",
        );
        let input = PlanInput {
            slug: "honeygain",
            keys: &keys_in_file(&honeygain(), "honeygain"),
            env: &all,
            cmd: &honeygain_cmd(),
            entrypoint: None,
            image: &image,
            shim: None,
        };
        assert_eq!(plan_secrets(&input), Err(NoPlan::NoProgram));
        // Without a login there is nothing that needs the program.
        assert_eq!(
            plan_secrets(&PlanInput {
                env: &empty,
                ..input
            }),
            Ok(None)
        );
    }

    // A plan the start program cannot read would leave the earner at exit 126.
    #[test]
    fn a_login_that_the_start_program_cannot_read_is_refused() {
        let run = |names: &[String], value: &str| {
            let env = names.iter().map(|n| (n.clone(), value.to_owned()));
            values_for_file("earner", names, &env.collect())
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
            let text = run(&names, &value).unwrap_err();
            assert!(text.contains(why) && text.len() < 400, "{why}");
        }
        assert!(run(&numbered(secretshim::MAX_VARS), "v").is_ok());
    }

    #[test]
    fn a_plan_never_shows_a_value() {
        let shown = format!("{:?}", honeygain_plan("").unwrap());
        assert!(shown.contains("HONEYGAIN_PASSWORD"), "{shown}");
        assert!(
            !shown.contains("file") && !shown.contains(&pass()),
            "{shown}"
        );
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
        let p = plan(&svc, "repocket", &env, &[], None, &image);
        let p = p.unwrap().unwrap();
        assert_eq!(p.cmd, ["/usr/local/bin/repocket", "--serve"]);
        assert_eq!(p.entrypoint_len, 1);
        assert!(p.env.is_empty());
        let ep = vec!["/bin/run".to_owned()];
        let p = plan(&svc, "repocket", &env, &[], Some(&ep), &image);
        let p = p.unwrap().unwrap();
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
            (&none, None, list(&["/earner", "--serve"]), 1),
            (&none, Some(&none), list(&["--serve"]), 0),
            (&flag, None, list(&["/earner", "-x"]), 1),
            (&flag, Some(&none), list(&["-x"]), 0),
            (&none, Some(&run), list(&["/run"]), 1),
            (&flag, Some(&run), list(&["/run", "-x"]), 1),
            (&none, Some(&blank), list(&[]), 0),
        ] {
            let entrypoint = entrypoint.map(Vec::as_slice);
            let env = honeygain_env();
            let p = plan(&honeygain(), "honeygain", &env, cmd, entrypoint, &image);
            if want.is_empty() {
                assert!(p.unwrap_err().contains("nothing to start"));
                continue;
            }
            let p = p.unwrap().unwrap();
            assert_eq!(
                (p.cmd, p.entrypoint_len),
                (want, len),
                "{cmd:?} {entrypoint:?}"
            );
        }
        // An inherited command is still checked and still hides the credential.
        let image = ImageRun {
            cmd: vec!["-pass".into(), pass()],
            ..image
        };
        let env = honeygain_env();
        let p = plan(&honeygain(), "honeygain", &env, &none, None, &image);
        let p = p.unwrap().unwrap();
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
        let (env, cmd) = (honeygain_env(), honeygain_cmd());
        let p = plan(&honeygain(), "honeygain", &env, &cmd, Some(&empty), &image);
        let p = p.unwrap().unwrap();
        assert_eq!(p.cmd[0], "-tou-accept");
        assert_eq!(p.entrypoint_len, 0);
    }

    // Go: secretenv_test.go:251-267.
    #[test]
    fn the_heartbeat_reports_the_setting() {
        let one = StartPrograms {
            arm64: Some(TEST_SHIM),
            ..StartPrograms::default()
        };
        let none = StartPrograms::default();
        assert_eq!(earner_secrets_report(true, none), "unavailable");
        assert_eq!(earner_secrets_report(true, one), "file");
        assert_eq!(earner_secrets_report(false, one), "env");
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
        assert!(keys_in_file(&svc, "x").is_empty());
    }
}
