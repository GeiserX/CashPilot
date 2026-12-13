//! Pure synthetic ledger. A record ID is an equality group assigned by the host.
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

use cashpilot_i18n::Catalog;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

pub struct Owner(());

#[derive(Debug)]
pub struct Failure {
    pub status: u16,
    pub detail: Value,
}

pub type Decision = Result<Value, Failure>;

fn messages() -> Catalog<'static> {
    static EN: LazyLock<Value> =
        LazyLock::new(|| serde_json::from_str(include_str!("en.json")).unwrap());
    static EMPTY: Value = Value::Null;
    Catalog::web("en", &EN, &EMPTY)
}

impl Failure {
    pub(crate) fn new(status: u16, detail: impl Into<Value>) -> Self {
        Self {
            status,
            detail: detail.into(),
        }
    }

    pub(crate) fn message(status: u16, key: &str) -> Self {
        Self::new(status, messages().t(key, &Value::Null))
    }

    pub(crate) fn unsupported() -> Self {
        Self::new(422, "Unsupported synthetic metadata")
    }
}

impl Owner {
    pub fn check(caller: Option<&Caller>) -> Result<Self, Failure> {
        let caller = caller.ok_or_else(|| Failure::message(401, "api.not_authenticated"))?;
        let key = match caller.role.as_str() {
            "owner" if caller.uid > 0 => return Ok(Self(())),
            "owner" => "api.sign_dashboard_owner_see_device",
            "reader" => "api.read_only_token",
            "fleet" => "api.fleet_key_only_enrolls_workers",
            _ => "api.owner_access_required",
        };
        Err(Failure::message(403, key))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Service {
    name: String,
    deployable: bool,
    fields: BTreeMap<String, String>,
    #[serde(default)]
    manual_labels: BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    slug: String,
    key: String,
    valid: bool,
    #[serde(default)]
    used_by: BTreeSet<i64>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Env,
    Manual,
    Node,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
enum Status {
    Active,
    Manual,
    Retired,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    id: i64,
    slug: String,
    worker_id: i64,
    key: String,
    #[serde(default = "first")]
    instance: String,
    #[serde(default)]
    record_id: Option<i64>,
    kind: Kind,
    status: Status,
    #[serde(default)]
    expired: bool,
    #[serde(default)]
    recorded: bool,
    #[serde(default)]
    simple_change: bool,
}

fn first() -> String {
    "1".into()
}

fn positive(s: &str) -> bool {
    !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<i64>().is_ok()
}

impl Row {
    fn copy_label(&self) -> Option<String> {
        let instance = self.instance.as_str();
        if let Some(proxy) = instance.strip_prefix('p') {
            return positive(proxy).then(|| format!("through proxy {proxy}"));
        }
        if let Some(hold) = instance.strip_prefix('u') {
            let mut parts = hold.split('.');
            let n = parts.next()?;
            if !positive(n) || parts.next().is_some_and(|v| !positive(v)) || parts.next().is_some()
            {
                return None;
            }
            return Some(if n == "1" {
                "deploy not confirmed".into()
            } else {
                format!("copy {n}, deploy not confirmed")
            });
        }
        positive(instance).then(|| {
            if instance == "1" {
                String::new()
            } else {
                format!("copy {instance}")
            }
        })
    }

    fn pending(&self) -> bool {
        self.instance.starts_with('u')
    }

    fn forgettable(&self) -> bool {
        self.kind != Kind::Env || self.status == Status::Retired || (self.pending() && self.expired)
    }

    fn active(&self) -> bool {
        self.kind == Kind::Env && self.status == Status::Active
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Seed {
    services: BTreeMap<String, Service>,
    workers: BTreeMap<i64, String>,
    records: BTreeMap<i64, Record>,
    rows: Vec<Row>,
}

pub struct Ledger {
    seed: Seed,
    last_id: i64,
}

fn public_label(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b" _-".contains(&c))
}

fn normalized(s: &str) -> String {
    s.split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

impl Service {
    fn approves(&self, key: &str) -> bool {
        self.fields.contains_key(key) || self.manual_labels.contains(key)
    }

    fn resolve(&self, label: &str) -> Option<String> {
        let wanted = normalized(label);
        self.fields
            .iter()
            .find(|(key, title)| key.eq_ignore_ascii_case(&wanted) || normalized(title) == wanted)
            .map(|(key, _)| key.clone())
            .or_else(|| self.manual_labels.get(label).cloned())
    }
}

impl Ledger {
    pub fn from_fixture(fixture: &Value) -> Result<Self, Failure> {
        let seed = Seed::deserialize(fixture).map_err(|_| Failure::unsupported())?;
        let valid_services = seed.services.iter().all(|(slug, svc)| {
            public_label(slug)
                && public_label(&svc.name)
                && svc
                    .fields
                    .iter()
                    .all(|(k, v)| public_label(k) && public_label(v))
                && svc.manual_labels.iter().all(|s| public_label(s))
        });
        let valid_workers = seed
            .workers
            .iter()
            .all(|(id, name)| *id > 0 && (name.is_empty() || public_label(name)));
        let valid_records = seed.records.iter().all(|(id, rec)| {
            *id > 0
                && seed
                    .services
                    .get(&rec.slug)
                    .is_some_and(|svc| svc.approves(&rec.key))
                && rec.used_by.iter().all(|id| *id > 0)
        });
        let mut ids = BTreeSet::new();
        let mut active = BTreeSet::new();
        for row in &seed.rows {
            if row.id <= 0
                || !ids.insert(row.id)
                || row.worker_id <= 0
                || !seed
                    .services
                    .get(&row.slug)
                    .is_some_and(|svc| svc.approves(&row.key))
                // Manual-only names never come from a deploy.
                || (row.kind == Kind::Env && !seed.services[&row.slug].fields.contains_key(&row.key))
                || row.copy_label().is_none()
                || (row.kind == Kind::Manual) != (row.status == Status::Manual)
                || (row.pending() && row.kind != Kind::Env)
                || (row.expired && !row.pending())
                || (row.active()
                    && !active.insert((&row.slug, row.worker_id, &row.instance, &row.key)))
                || row.record_id.is_some_and(|id| {
                    !seed
                        .records
                        .get(&id)
                        .is_some_and(|r| r.valid && r.slug == row.slug && r.key == row.key)
                })
            {
                return Err(Failure::unsupported());
            }
        }
        if !valid_services || !valid_workers || !valid_records {
            return Err(Failure::unsupported());
        }
        Ok(Self {
            last_id: ids.last().copied().unwrap_or(0),
            seed,
        })
    }

    fn allocate(&mut self) -> Result<i64, Failure> {
        self.last_id = self
            .last_id
            .checked_add(1)
            .ok_or_else(Failure::unsupported)?;
        Ok(self.last_id)
    }

    fn worker(&self, id: i64) -> String {
        match self.seed.workers.get(&id) {
            Some(name) if name.is_empty() => format!("worker {id}"),
            Some(name) => name.clone(),
            None => format!("a removed worker (#{id})"),
        }
    }

    fn changeable(&self, row: &Row) -> bool {
        row.active()
            && row.instance == "1"
            && self
                .seed
                .services
                .get(&row.slug)
                .is_some_and(|svc| svc.deployable && svc.fields.contains_key(&row.key))
    }

    fn view(&self, row: &Row) -> Value {
        let service = &self.seed.services[&row.slug];
        let label = match row.kind {
            Kind::Node => "Node identity",
            _ => service.fields.get(&row.key).unwrap_or(&row.key).as_str(),
        };
        let source = match row.kind {
            Kind::Env => "deploy",
            Kind::Manual => "manual",
            Kind::Node => "node",
        };
        json!({
            "id": row.id, "slug": row.slug, "service": service.name,
            "worker_id": row.worker_id, "worker": self.worker(row.worker_id),
            "copy": row.copy_label(), "kind": row.kind, "key": row.key, "label": label,
            "masked": "...", "readable": row.record_id.is_some(),
            "source": source, "status": row.status, "pending": row.pending(),
            "forgettable": row.forgettable(), "changeable": self.changeable(row),
            "first_seen": null, "last_seen": null, "retired_at": null
        })
    }

    fn ordered(&self) -> Vec<&Row> {
        let mut rows: Vec<_> = self.seed.rows.iter().collect();
        rows.sort_by_key(|&r| (r.status, &r.slug, r.worker_id, &r.instance, Reverse(r.id)));
        rows
    }

    pub fn list(&self, _owner: &Owner) -> Value {
        self.ordered().into_iter().map(|r| self.view(r)).collect()
    }

    fn in_use(&self, record_id: i64, except: Option<i64>) -> Vec<String> {
        let mut ids = self.seed.records[&record_id].used_by.clone();
        ids.extend(
            self.seed
                .rows
                .iter()
                .filter(|r| r.active() && r.record_id == Some(record_id))
                .map(|r| r.worker_id),
        );
        ids.into_iter()
            .filter(|id| Some(*id) != except && self.seed.workers.contains_key(id))
            .map(|id| self.worker(id))
            .collect()
    }

    pub fn reuse(&self, _owner: &Owner, slug: &str, key: &str, except: Option<i64>) -> Decision {
        if !self
            .seed
            .services
            .get(slug)
            .is_some_and(|s| s.fields.contains_key(key))
        {
            return Err(Failure::message(404, "api.field_keeps_no_device_ids"));
        }
        let mut seen = BTreeSet::new();
        let mut offers = Vec::new();
        for row in self.ordered() {
            let Some(id) = row.record_id else { continue };
            if row.slug == slug
                && row.key == key
                && matches!(
                    (row.kind, row.status),
                    (Kind::Env, Status::Retired) | (Kind::Manual, Status::Manual)
                )
                && seen.insert(id)
            {
                let mut view = self.view(row);
                view["in_use_on"] = json!(self.in_use(id, except));
                offers.push(view);
            }
        }
        Ok(Value::Array(offers))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
pub enum CopyNumber {
    Number(i64),
    Blank(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    pub slug: String,
    pub label: String,
    pub worker_id: Option<i64>,
    pub copy: Option<CopyNumber>,
    pub record_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub record_id: i64,
    #[serde(default)]
    pub allow_shared_identity: bool,
    #[serde(default)]
    pub replace_existing: bool,
    pub expected_containers: Option<BTreeMap<String, String>>,
}

impl Ledger {
    fn valid_record(&self, id: i64, slug: &str, key: &str) -> bool {
        self.seed
            .records
            .get(&id)
            .is_some_and(|r| r.valid && r.slug == slug && r.key == key)
    }

    pub fn create(&mut self, _owner: &Owner, body: Create) -> Decision {
        let worker_id = body
            .worker_id
            .ok_or_else(|| Failure::message(400, "api.pick_box"))?;
        let instance = match body.copy {
            None => first(),
            Some(CopyNumber::Blank(s)) if s.is_empty() => first(),
            Some(CopyNumber::Number(n @ 1..=32)) => n.to_string(),
            _ => {
                return Err(Failure::new(
                    400,
                    messages().t("api.copy_must_1", &json!({"node_identity_max_copy":32})),
                ));
            }
        };
        let label = body.label.trim();
        if !public_label(label) {
            return Err(Failure::message(400, "api.field_name_must_1_64"));
        }
        let service = self
            .seed
            .services
            .get(&body.slug)
            .ok_or_else(|| Failure::message(404, "api.no_such_service"))?;
        let key = service.resolve(label).ok_or_else(Failure::unsupported)?;
        if !self.seed.workers.contains_key(&worker_id) {
            return Err(Failure::message(404, "api.no_such_box"));
        }
        if !self.valid_record(body.record_id, &body.slug, &key) {
            return Err(Failure::message(400, "api.give_service_field_name_id"));
        }
        if self.seed.rows.iter().any(|r| {
            r.slug == body.slug
                && r.worker_id == worker_id
                && r.instance == instance
                && r.key == key
                && r.kind != Kind::Node
                && r.record_id == Some(body.record_id)
        }) {
            return Err(Failure::message(409, "api.id_already_list_service_box"));
        }
        let id = self.allocate()?;
        self.seed.rows.push(Row {
            id,
            slug: body.slug,
            worker_id,
            instance,
            key,
            record_id: Some(body.record_id),
            kind: Kind::Manual,
            status: Status::Manual,
            expired: false,
            recorded: false,
            simple_change: false,
        });
        Ok(json!({"id":id}))
    }

    fn position(&self, id: i64) -> Result<usize, Failure> {
        self.seed
            .rows
            .iter()
            .position(|r| r.id == id)
            .ok_or_else(|| Failure::message(404, "api.no_such_device_id"))
    }

    pub fn delete(&mut self, _owner: &Owner, id: i64) -> Decision {
        let index = self.position(id)?;
        let row = &self.seed.rows[index];
        if !row.forgettable() {
            return Err(if row.pending() {
                Failure::new(
                    409,
                    messages().t("api.worker_did_not_confirm_deploy", &json!({"hours":6})),
                )
            } else {
                Failure::message(409, "api.box_still_runs_id_remove")
            });
        }
        self.seed.rows.remove(index);
        Ok(json!({"status":"deleted"}))
    }

    fn check_change(&self, row: &Row, change: &Change) -> Result<(), Failure> {
        if !self.changeable(row) {
            return Err(Failure::message(409, "api.only_id_deploy_set_box"));
        }
        let svc = &self.seed.services[&row.slug];
        let label = &svc.fields[&row.key];
        let msg = messages();
        if !self.valid_record(change.record_id, &row.slug, &row.key) {
            return Err(Failure::new(
                400,
                msg.t("api.invalid_value_2", &json!({"label": label})),
            ));
        }
        if row.record_id == Some(change.record_id) {
            return Err(Failure::new(
                400,
                msg.t("api.box_already_runs", &json!({"label": label})),
            ));
        }
        if !row.recorded {
            return Err(Failure::new(
                409,
                msg.t("api.not_deployed_box_any_more", &json!({"name": svc.name})),
            ));
        }
        if !row.simple_change
            || !self.seed.workers.contains_key(&row.worker_id)
            || self.seed.rows.iter().any(|r| {
                r.active()
                    && r.slug == row.slug
                    && ((r.key == row.key && r.record_id.is_none())
                        || (r.worker_id == row.worker_id && r.instance != "1"))
            })
        {
            return Err(Failure::unsupported());
        }
        let others = self.in_use(change.record_id, Some(row.worker_id));
        if !change.allow_shared_identity && !others.is_empty() {
            let names = others.iter().map(String::as_str).collect::<Vec<_>>();
            let message = msg.t(
                "api.already_runs_two_boxes_one_2",
                &json!({
                    "name":svc.name, "label":label, "value":msg.join_and(&names)
                }),
            );
            return Err(Failure::new(
                409,
                json!({"error":"identity_in_use", "message":message}),
            ));
        }
        // The only supported target is this exact synthetic row. No external IDs.
        let targets = BTreeMap::from([("1".to_string(), row.id.to_string())]);
        if !change.replace_existing || change.expected_containers.as_ref() != Some(&targets) {
            let question = msg.t(
                "api.confirm_targets.question",
                &json!({
                    "slug": row.slug, "name":self.worker(row.worker_id)
                }),
            );
            let instance = msg.t(
                "api.confirm_targets.instance",
                &json!({"key":"1","id":row.id}),
            );
            return Err(Failure::new(
                409,
                json!({
                    "error":"confirm_deploy_targets", "message":format!("{question}\n\n{instance}"),
                    "expected_containers":targets
                }),
            ));
        }
        Ok(())
    }

    pub fn change(&mut self, _owner: &Owner, id: i64, change: Change) -> Decision {
        let index = self.position(id)?;
        let row = &self.seed.rows[index];
        self.check_change(row, &change)?;
        let prior = self.seed.rows.iter().position(|r| {
            r.kind == Kind::Env
                && r.status == Status::Retired
                && r.slug == row.slug
                && r.worker_id == row.worker_id
                && r.instance == row.instance
                && r.key == row.key
                && r.record_id == Some(change.record_id)
        });
        let mut replacement = row.clone();
        let previous = replacement.record_id.ok_or_else(Failure::unsupported)?;
        replacement.id = match prior {
            Some(i) => self.seed.rows[i].id,
            None => self.allocate()?,
        };
        replacement.record_id = Some(change.record_id);
        let response = json!({"status":"metadata_changed","id":replacement.id});
        if let Some(rec) = self.seed.records.get_mut(&previous) {
            rec.used_by.remove(&replacement.worker_id);
        }
        self.seed.rows[index].status = Status::Retired;
        match prior {
            Some(i) => self.seed.rows[i] = replacement,
            None => self.seed.rows.push(replacement),
        }
        Ok(response)
    }
}
