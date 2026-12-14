use std::sync::LazyLock;

use axum::http::StatusCode;
use cashpilot_i18n::Catalog;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone)]
pub struct Fixture(pub Value);

#[derive(Clone, Copy)]
pub enum WorkerChoice {
    Auto,
    Id(i64),
    Invalid,
}

/// None in a numeric path slot represents an invalid integer.
#[derive(Clone, Copy)]
pub enum Operation<'a> {
    Service(&'a str),
    Backup(&'a str),
    Fleet,
    Identities,
    Identity(Option<i64>),
    Wallet(&'a str, WorkerChoice),
    Vm(Option<i64>),
    Encryption,
}

/// Only this module can construct a decision. There is no permit variant.
#[derive(Debug)]
pub struct Denial(StatusCode, Value);

impl Denial {
    pub fn status(&self) -> StatusCode {
        self.0
    }
    pub fn detail(&self) -> &Value {
        &self.1
    }
}

fn message(key: &str, params: &Value) -> String {
    static EN: LazyLock<Value> =
        LazyLock::new(|| serde_json::from_str(include_str!("en.json")).unwrap());
    Catalog::web("en", &EN, &Value::Null).t(key, params)
}

fn error(status: StatusCode, key: &str) -> Denial {
    Denial(status, message(key, &Value::Null).into())
}

fn unsupported() -> Denial {
    Denial(
        StatusCode::NOT_IMPLEMENTED,
        json!("Protected operation unsupported: provider not linked"),
    )
}

fn invalid_integer(location: &str, field: &str) -> Denial {
    Denial(
        StatusCode::UNPROCESSABLE_ENTITY,
        json!([{
            "type":"int_parsing", "loc":[location,field],
            "msg":"Input should be a valid integer, unable to parse string as an integer"
        }]),
    )
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Facts {
    public_slug: Option<String>,
    known_service: bool,
    identity_ids: Vec<i64>,
    body_object: bool,
    invalid_types: bool,
    option_count: u8,
    confirmation_required: bool,
    confirmation_matches: bool,
    critical_state: bool,
    worker_id: Option<i64>,
    wallet_supported: bool,
    recent_reveals: u32,
    step_up: StepUp,
    workers: Vec<Worker>,
    ui: Ui,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Worker {
    id: i64,
    label: Option<u32>,
    kind: Kind,
    #[serde(default)]
    receiving: bool,
    #[serde(default)]
    runs_service: bool,
    #[serde(default)]
    state_backup: bool,
    #[serde(default)]
    wallet_feature: bool,
    #[serde(default)]
    has_vm: bool,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Host,
    Desktop,
    Android,
    Vm,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Ui {
    #[default]
    Invalid,
    Ipv6,
    PublicHttp,
    Eligible,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StepUp {
    #[default]
    Missing,
    Failed,
    Limited,
    Confirmed,
}

fn consent(uid: i64, step: StepUp, prompt: &str) -> Denial {
    let (code, text) = match step {
        StepUp::Missing => ("step_up_required", prompt.to_owned()),
        _ if uid == 0 => (
            "step_up_api_key",
            message("api.needs_owner_s_password_cannot", &Value::Null),
        ),
        StepUp::Failed => (
            "step_up_failed",
            message("api.password_not_correct", &Value::Null),
        ),
        StepUp::Limited => {
            return Denial(
                StatusCode::TOO_MANY_REQUESTS,
                json!("Too many login attempts. Try again in a few minutes."),
            );
        }
        StepUp::Confirmed => return unsupported(),
    };
    Denial(StatusCode::FORBIDDEN, json!({"error":code, "message":text}))
}

/// Trusted, per-request synthetic observations only. The role check precedes
/// all metadata lookups, including deserialization of the fixture.
pub fn decide(caller: Option<&Caller>, fixture: Option<&Fixture>, op: Operation<'_>) -> Denial {
    let Some(caller) = caller else {
        return error(StatusCode::UNAUTHORIZED, "api.not_authenticated");
    };
    let dashboard = matches!(
        op,
        Operation::Identities | Operation::Identity(_) | Operation::Wallet(..)
    );
    match caller.role.as_str() {
        "reader" => return error(StatusCode::FORBIDDEN, "api.read_only_token"),
        "fleet" => return error(StatusCode::FORBIDDEN, "api.fleet_key_only_enrolls_workers"),
        "owner" if dashboard && caller.uid <= 0 => {
            return error(StatusCode::FORBIDDEN, "api.sign_dashboard_owner_see_device");
        }
        "owner" => (),
        _ => return error(StatusCode::FORBIDDEN, "api.owner_access_required"),
    }
    match op {
        Operation::Service("") | Operation::Backup("") | Operation::Wallet("", _) => {
            return Denial(StatusCode::BAD_REQUEST, json!("Invalid service slug"));
        }
        Operation::Identity(None) => return invalid_integer("path", "identity_id"),
        Operation::Vm(None) => return invalid_integer("path", "worker_id"),
        Operation::Wallet(_, WorkerChoice::Invalid) => {
            return invalid_integer("query", "worker_id");
        }
        _ => (),
    }
    let facts = match fixture {
        Some(Fixture(value)) => match Facts::deserialize(value) {
            Ok(facts) => facts,
            Err(_) => return unsupported(),
        },
        None => Facts::default(),
    };
    match op {
        Operation::Service(slug) if !facts.known_service => {
            facts.service_error(slug, "api.unknown_service")
        }
        Operation::Backup(slug) => facts.backup(slug),
        Operation::Identities => consent(
            caller.uid,
            facts.step_up,
            &message("api.download_holds_every_device_id", &Value::Null),
        ),
        Operation::Identity(Some(id)) if !facts.identity_ids.contains(&id) => {
            error(StatusCode::NOT_FOUND, "api.no_such_device_id")
        }
        Operation::Wallet(slug, worker) => facts.wallet(caller.uid, slug, worker),
        Operation::Vm(Some(id)) => facts.vm(id),
        Operation::Encryption => consent(
            caller.uid,
            facts.step_up,
            "The key decrypts every credential CashPilotClub stores. Enter your password to show it.",
        ),
        _ => unsupported(),
    }
}

impl Facts {
    // A request path alone is never a display label.
    fn service_error(&self, slug: &str, key: &str) -> Denial {
        let Some(label) = self.public_slug.as_deref().filter(|s| *s == slug) else {
            return unsupported();
        };
        Denial(
            StatusCode::NOT_FOUND,
            message(key, &json!({"slug":label})).into(),
        )
    }

    fn backup(&self, slug: &str) -> Denial {
        if !self.body_object {
            return error(StatusCode::BAD_REQUEST, "api.expected_json_object");
        }
        if self.invalid_types {
            return error(
                StatusCode::BAD_REQUEST,
                "api.passphrase_public_key_must_text",
            );
        }
        if self.option_count != 1 {
            return error(
                StatusCode::BAD_REQUEST,
                "api.give_either_passphrase_recipient_public",
            );
        }
        if self.confirmation_required && !self.confirmation_matches {
            return error(
                StatusCode::BAD_REQUEST,
                "api.two_passphrases_differ_type_again",
            );
        }
        if self.public_slug.as_deref() != Some(slug) || !self.critical_state {
            return error(
                StatusCode::NOT_FOUND,
                "api.service_keeps_no_irreplaceable_state",
            );
        }
        let Some(id) = self.worker_id else {
            return error(StatusCode::BAD_REQUEST, "api.worker_id_must_number");
        };
        let Some(worker) = self
            .workers
            .iter()
            .find(|w| w.id == id && w.runs_service && w.kind != Kind::Android)
        else {
            return error(StatusCode::NOT_FOUND, "api.box_does_not_run_service");
        };
        if !worker.state_backup {
            return error(StatusCode::CONFLICT, "api.backup_worker_too_old");
        }
        unsupported()
    }

    fn wallet(self, uid: i64, slug: &str, choice: WorkerChoice) -> Denial {
        if !self.body_object {
            return Denial(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!([{"type":"missing","loc":["body"],"msg":"Field required"}]),
            );
        }
        if self.invalid_types {
            return Denial(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!([{"type":"string_type","loc":["body","step_up_password"],"msg":"Input should be a valid string"}]),
            );
        }
        if self.public_slug.as_deref() != Some(slug) || !self.wallet_supported {
            return self.service_error(slug, "api.keeps_no_wallet_seed");
        }
        let worker = match choice {
            WorkerChoice::Auto => {
                let mut available = self
                    .workers
                    .iter()
                    .filter(|w| w.receiving && w.kind != Kind::Desktop);
                let Some(first) = available.next() else {
                    return error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "api.no_workers_online_can_receive",
                    );
                };
                if available.next().is_some() {
                    return error(
                        StatusCode::BAD_REQUEST,
                        "api.worker_id_required_multiple_workers",
                    );
                }
                Some(first)
            }
            WorkerChoice::Id(id) => self.workers.iter().find(|w| w.id == id),
            WorkerChoice::Invalid => return invalid_integer("query", "worker_id"),
        };
        if !worker.is_some_and(|w| w.wallet_feature) {
            return error(StatusCode::CONFLICT, "api.worker_too_old_keep_seed");
        }
        if self.recent_reveals >= 5 {
            return error(
                StatusCode::TOO_MANY_REQUESTS,
                "api.too_many_seed_reveals_try",
            );
        }
        consent(
            uid,
            self.step_up,
            &message("api.whoever_sees_seed_phrase_can", &Value::Null),
        )
    }

    fn vm(&self, id: i64) -> Denial {
        let Some(host) = self.workers.iter().find(|w| w.id == id) else {
            return Denial(StatusCode::NOT_FOUND, json!("Worker not found"));
        };
        if host.kind != Kind::Host {
            return error(StatusCode::BAD_REQUEST, "secure_vm.cmd.not_a_host");
        }
        if let Some(label) = host.label
            && self
                .workers
                .iter()
                .filter(|w| w.kind != Kind::Vm && w.label == Some(label))
                .count()
                > 1
        {
            return Denial(
                StatusCode::CONFLICT,
                message(
                    "secure_vm.cmd.same_name",
                    &json!({"name":format!("Box {label}")}),
                )
                .into(),
            );
        }
        if host.has_vm {
            return unsupported();
        }
        let key = match self.ui {
            Ui::Invalid => "secure_vm.cmd.bad_ui_url",
            Ui::Ipv6 => "secure_vm.cmd.ipv6_ui",
            Ui::PublicHttp => "secure_vm.cmd.public_http",
            Ui::Eligible => return unsupported(),
        };
        error(StatusCode::BAD_REQUEST, key)
    }
}
