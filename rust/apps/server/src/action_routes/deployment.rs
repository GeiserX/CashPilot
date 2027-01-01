//! Catalog validation, recorded devices, and deployment writes used by both deploy APIs.
use super::*;
use rusqlite::{TransactionBehavior, params};
use sha2::{Digest, Sha256};

pub(super) fn internal(_: impl std::fmt::Display) -> ApiError {
    ApiError::internal_plain()
}
pub(super) fn rows(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
pub(super) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
pub(super) fn custom(store: &ServerStore, slug: &str, reveal: bool, owner: bool) -> Option<Value> {
    try_custom(store, slug, reveal, owner).unwrap_or_default()
}
pub(super) fn try_custom(
    store: &ServerStore,
    slug: &str,
    reveal: bool,
    owner: bool,
) -> Result<Option<Value>, ApiError> {
    use rusqlite::OptionalExtension;
    if !slug.starts_with("custom-") {
        return Ok(None);
    }
    let enc = store
        .with_connection(|c| {
            c.query_row(
                "SELECT definition_encrypted FROM custom_services WHERE slug=?",
                [slug],
                |r| r.get::<_, String>(0),
            )
            .optional()
        })
        .map_err(internal)?;
    Ok(enc.and_then(|enc| custom_document(store, slug, reveal, owner, &enc)))
}
fn custom_document(
    store: &ServerStore,
    slug: &str,
    reveal: bool,
    owner: bool,
    enc: &str,
) -> Option<Value> {
    let definition: Value = serde_json::from_str(&store.fernet().decrypt_value(enc).ok()?).ok()?;
    let image = definition["image"].as_str()?;
    let name = definition["name"].as_str()?;
    let data = text(&definition["data_path"]);
    let mut docker = json!({"image":image,"volumes":[],"env":[],"resources":{"mem_limit":definition["mem_limit"].as_str().filter(|s|!s.is_empty()).unwrap_or("512m")}});
    if !data.is_empty() {
        docker["volumes"] = json!([format!("cashpilot-{slug}-data:{data}")]);
    }
    let command = text(&definition["command"]);
    if !command.is_empty() && (owner || reveal) {
        docker["command"] = json!(command)
    }
    let mut svc = json!({"slug":slug,"name":name,"category":"custom","status":"custom","custom":true,
        "description":format!("Added by you from {image}. CashPilotClub has not reviewed this image."),
        "short_description":format!("Your image: {image}"),"docker":docker});
    let vars = rows(&definition["env"]);
    if reveal {
        svc["docker"]["env"]=Value::Array(vars.iter().map(|e|json!({"key":e["key"],"label":e["key"],"default":text(&e["value"]),"secret":e["secret"]==true})).collect());
    } else {
        let mut masked = json!({"image":image,"name":name,"command":if owner{command}else{""},"mem_limit":text(&definition["mem_limit"]),"data_path":data});
        if !owner {
            masked["command_set"] = json!(!command.is_empty())
        }
        masked["env"]=Value::Array(vars.iter().map(|e|json!({"key":e["key"],"value":if owner&&e["secret"]!=true{text(&e["value"])}else{""},"is_set":!text(&e["value"]).is_empty(),"secret":e["secret"]==true})).collect());
        svc["definition"] = masked;
        let tag = image
            .rsplit('/')
            .next()?
            .split_once(':')
            .map(|(_, t)| t)
            .unwrap_or_default();
        svc["warnings"] = if !image.contains('@') && matches!(tag, "" | "latest") {
            json!([
                "No version tag: every redeploy pulls whatever the publisher pushed last. Pin a tag or digest."
            ])
        } else {
            json!([])
        };
    }
    Some(svc)
}

pub(super) fn raw_hostname_prefix() -> String {
    std::env::var("CASHPILOT_HOSTNAME_PREFIX").unwrap_or_else(|_| "cashpilot".to_owned())
}

pub(super) fn hostname_prefix() -> String {
    let prefix = raw_hostname_prefix().to_ascii_lowercase();
    let clean = Regex::new("[^a-z0-9-]+").unwrap().replace_all(&prefix, "-");
    let clean = clean.trim_matches('-');
    let prefix = clean[..clean.len().min(32)].trim_matches('-');
    if prefix.is_empty() {
        "cashpilot".to_owned()
    } else {
        prefix.to_owned()
    }
}

/// `device_name_suffix(client_id)`: 8 hex characters of a hash of the client id.
pub(crate) fn device_name_suffix(client_id: &str) -> String {
    let hash = hex::encode(Sha256::digest(format!("cashpilot-device-name:{client_id}")));
    hash[..8].to_owned()
}

pub(super) fn device_hostname_for(client_id: Option<&str>, id: i64) -> String {
    let prefix = hostname_prefix();
    let fallback = format!("worker-id:{id}");
    let cid = client_id.filter(|s| !s.is_empty()).unwrap_or(&fallback);
    format!("{prefix}-{}", device_name_suffix(cid))
}

pub(super) fn device_hostname(w: Option<&WorkerRecord>, id: i64) -> String {
    device_hostname_for(w.map(|w| w.client_id.as_str()), id)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeviceRename {
    pub key: String,
    pub label: String,
    pub old: String,
    pub new: String,
}

fn var_default_text(var: &Value) -> String {
    match var.get("default") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => crate::placement::py_str(other),
    }
}

/// Port of `app/main.py:_device_names` (`main.py:5466-5522`).
/// Shared by both `POST /api/deploy/{slug}/device-names` preview and `deploy_locked`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn device_renames<'a>(
    slug: &str,
    docker_env: &[Value],
    hostname: Option<&str>,
    posted_env: impl Fn(&str) -> Option<&'a str>,
    worker_client_id: Option<&str>,
    worker_containers_raw: Option<&str>,
    worker_id: i64,
    recorded: Option<&Value>,
) -> Vec<DeviceRename> {
    if hostname.is_some_and(|h| !h.is_empty()) {
        return Vec::new();
    }
    let own = device_hostname_for(worker_client_id, worker_id);
    let templated: Vec<&Value> = docker_env
        .iter()
        .filter(|v| {
            var_default_text(v).contains("{hostname}") && !crate::placement::truthy(v.get("secret"))
        })
        .collect();
    if templated.is_empty() {
        return Vec::new();
    }
    let running_unrecorded = recorded.is_none()
        && worker_containers_raw.is_some_and(|raw| {
            serde_json::from_str::<Value>(raw)
                .ok()
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default()
                .iter()
                .any(|c| c.get("slug").and_then(Value::as_str) == Some(slug))
        });
    let recorded_env = recorded.and_then(|r| r.get("env"));
    let prefix = raw_hostname_prefix();
    let mut renames = Vec::new();
    for var in templated {
        let key = var
            .get("key")
            .filter(|v| !v.is_null())
            .map(crate::placement::py_str)
            .unwrap_or_default();
        let template = var_default_text(var);
        let posted = posted_env(&key).map_or("", str::trim);
        if !posted.is_empty() && posted != template {
            continue;
        }
        let legacy = template.replace("{hostname}", &prefix);
        let old = if let Some(Value::Object(env)) = recorded_env {
            match env.get(&key).and_then(Value::as_str) {
                Some(old) if old == legacy || old == template => old.to_owned(),
                _ => continue,
            }
        } else if running_unrecorded {
            legacy
        } else {
            continue;
        };
        let new = template.replace("{hostname}", &own);
        if old != new {
            let label = match var
                .get("label")
                .filter(|v| !v.is_null())
                .map(crate::placement::py_str)
                .unwrap_or_default()
            {
                l if l.is_empty() => key.clone(),
                l => l,
            };
            renames.push(DeviceRename {
                key,
                label,
                old,
                new,
            });
        }
    }
    renames
}

pub(super) fn validate_vars(
    docker: &Value,
    env: &BTreeMap<String, String>,
    lang: &str,
) -> Result<(), ApiError> {
    let mut invalid = Vec::new();
    for v in rows(&docker["env"]) {
        let key = text(&v["key"]);
        let Some(value) = env.get(key).filter(|s| !s.is_empty()) else {
            continue;
        };
        let pattern = text(&v["pattern"]);
        let bad_pattern = !pattern.is_empty()
            && !Regex::new(&format!(r"\A(?:{pattern})\z")).is_ok_and(|re| re.is_match(value));
        let bad_ports = v["port_range"] == true
            && !value.split_once(':').is_some_and(|(a, b)| {
                [a, b].iter().all(|v| v.bytes().all(|c| c.is_ascii_digit()))
                    && matches!((a.parse::<u16>(),b.parse::<u16>()),(Ok(a),Ok(b)) if a>0&&a<=b)
            });
        if bad_pattern || bad_ports {
            invalid.push(v["label"].as_str().unwrap_or(key));
        }
    }
    if invalid.is_empty() {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                lang,
                "api.invalid_value",
                json!({"invalid":invalid.join(", ")}),
            ),
        ))
    }
}

pub(super) fn identifiers(svc: &Value, env: &Value, per_device: bool) -> BTreeMap<String, String> {
    let fields = rows(&svc["docker"]["env"]);
    fields
        .iter()
        .filter(|v| v["per_device"] == true || (!per_device && v["identifier"] == true))
        .filter_map(|v| {
            let k = v["key"].as_str()?;
            if fields.iter().any(|f| f["key"] == k && f["secret"] == true) {
                return None;
            }
            let val = text(&env[k]).trim();
            (!val.is_empty() && val.chars().count() <= 256).then(|| (k.to_owned(), val.to_owned()))
        })
        .collect()
}
pub(super) fn shared(
    store: &ServerStore,
    svc: &Value,
    slug: &str,
    id: i64,
    env: &Value,
    lang: &str,
) -> Result<(), ApiError> {
    for (key, value) in identifiers(svc, env, true) {
        let names=store.with_connection(|c|->rusqlite::Result<_>{
            let mut stmt=c.prepare("SELECT d.worker_id,d.value_encrypted,w.name FROM device_identities d LEFT JOIN workers w ON w.id=d.worker_id WHERE d.slug=? AND d.worker_id!=? AND d.kind='env' AND d.status='active' AND d.name=? ORDER BY d.worker_id")?;
            let mut query=stmt.query(params![slug,id,key])?;
            let mut found=BTreeMap::new();
            while let Some(row)=query.next()?{
                let other=row.get::<_,i64>(0)?;
                if store.fernet().decrypt_value(&row.get::<_,String>(1)?).is_ok_and(|s|s==value){
                    found.insert(other,row.get::<_,Option<String>>(2)?.unwrap_or_else(||format!("a removed worker (#{other})")));
                }
            }
            Ok(found.into_values().collect::<Vec<_>>())
        }).map_err(internal)?;
        if !names.is_empty() {
            let label = rows(&svc["docker"]["env"])
                .iter()
                .find(|f| f["key"] == key)
                .and_then(|f| f["label"].as_str())
                .unwrap_or(&key);
            let names = if names.len() == 1 {
                names[0].clone()
            } else {
                format!(
                    "{} and {}",
                    names[..names.len() - 1].join(", "),
                    names.last().unwrap()
                )
            };
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                json!({"error":"identity_in_use","message":tr(lang,"api.already_runs_two_boxes_one",json!({"label":label,"name":svc["name"],"names":names}))}),
            ));
        }
    }
    Ok(())
}

pub(super) struct Hold<'a> {
    store: &'a ServerStore,
    slug: &'a str,
    id: i64,
    instance: String,
    values: BTreeMap<String, String>,
    slot: Option<String>,
}
impl<'a> Hold<'a> {
    pub(super) fn copy(
        store: &'a ServerStore,
        slug: &'a str,
        id: i64,
        instance: String,
        svc: &Value,
        env: &Value,
    ) -> Result<(), ApiError> {
        Self {
            store,
            slug,
            id,
            instance,
            values: identifiers(svc, env, false),
            slot: None,
        }
        .finish(true)
    }
    pub(super) fn reserve(
        store: &'a ServerStore,
        slug: &'a str,
        id: i64,
        copy: i64,
        env: &Value,
        lang: &str,
    ) -> Result<Self, ApiError> {
        let values = load_catalog()
            .get(slug)
            .map(|s| identifiers(s.data(), env, false))
            .unwrap_or_default();
        let mut hold = Self {
            store,
            slug,
            id,
            instance: copy.to_string(),
            values,
            slot: None,
        };
        if hold.values.is_empty() {
            return Ok(hold);
        }
        let base = format!("u{copy}");
        let slot=store.with_connection_mut(|c|->rusqlite::Result<_>{
            let tx=c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut held=BTreeMap::<String,BTreeMap<String,String>>::new();
            {
                let mut stmt=tx.prepare("SELECT instance,name,value_encrypted FROM device_identities WHERE slug=? AND worker_id=? AND kind='env' AND status='active' AND (instance=? OR instance LIKE ?) ORDER BY id")?;
                let mut q=stmt.query(params![slug,id,base,format!("{base}.%")])?;
                while let Some(r)=q.next()?{
                    held.entry(r.get(0)?).or_default().insert(r.get(1)?,store.fernet().decrypt_value(&r.get::<_,String>(2)?).unwrap_or_default());
                }
            }
            let slot=if let Some((slot,_))=held.iter().find(|(_,v)|**v==hold.values){
                tx.execute("UPDATE device_identities SET holders=holders+1,last_seen=datetime('now') WHERE slug=? AND worker_id=? AND instance=? AND kind='env' AND status='active'",params![slug,id,slot])?;
                slot.clone()
            }else{
                let mut slot=base.clone();
                let mut n=1;
                while held.contains_key(&slot){n+=1;slot=format!("{base}.{n}");}
                hold.write(&tx,&slot)?;
                slot
            };
            tx.commit()?;
            Ok(slot)
        }).map_err(|_|ApiError::new(StatusCode::SERVICE_UNAVAILABLE,tr(lang,"api.device_ids_deploy_sends_could",json!({"copy":"none"}))))?;
        hold.slot = Some(slot);
        Ok(hold)
    }
    fn write(&self, c: &rusqlite::Connection, instance: &str) -> rusqlite::Result<()> {
        let mut kept = HashSet::new();
        {
            let mut stmt=c.prepare("SELECT id,name,value_encrypted,status FROM device_identities WHERE slug=? AND worker_id=? AND instance=? AND kind='env' ORDER BY status,id DESC")?;
            let mut q = stmt.query(params![self.slug, self.id, instance])?;
            while let Some(r) = q.next()? {
                let row = r.get::<_, i64>(0)?;
                let key = r.get::<_, String>(1)?;
                let value = self
                    .store
                    .fernet()
                    .decrypt_value(&r.get::<_, String>(2)?)
                    .ok();
                if value.is_some() && self.values.get(&key) == value.as_ref() && kept.insert(key) {
                    c.execute("UPDATE device_identities SET status='active',last_seen=datetime('now'),retired_at=NULL,holders=1 WHERE id=?",[row])?;
                } else if r.get::<_, String>(3)? == "active" {
                    c.execute("UPDATE device_identities SET status='retired',retired_at=datetime('now') WHERE id=?",[row])?;
                }
            }
        }
        for (key, val) in &self.values {
            if kept.contains(key) {
                continue;
            }
            let encrypted = self
                .store
                .fernet()
                .encrypt_value(val)
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            c.execute("INSERT INTO device_identities(slug,worker_id,instance,kind,name,value_encrypted,source,holders) VALUES(?,?,?,'env',?,?,'deploy',1)",params![self.slug,self.id,instance,key,encrypted])?;
        }
        Ok(())
    }
    pub(super) fn finish(self, success: bool) -> Result<(), ApiError> {
        self.store.with_connection_mut(|c|->rusqlite::Result<()>{
            let tx=c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if success{self.write(&tx,&self.instance)?;}
            if let Some(slot)=&self.slot{
                let mut held=BTreeMap::new();
                {
                    let mut stmt=tx.prepare("SELECT name,value_encrypted FROM device_identities WHERE slug=? AND worker_id=? AND instance=? AND kind='env' AND status='active'")?;
                    let mut q=stmt.query(params![self.slug,self.id,slot])?;
                    while let Some(r)=q.next()?{held.insert(r.get::<_,String>(0)?,self.store.fernet().decrypt_value(&r.get::<_,String>(1)?).unwrap_or_default());}
                }
                if held==self.values{
                    tx.execute("DELETE FROM device_identities WHERE slug=? AND worker_id=? AND instance=? AND kind='env' AND status='active' AND holders<=1",params![self.slug,self.id,slot])?;
                    tx.execute("UPDATE device_identities SET holders=holders-1 WHERE slug=? AND worker_id=? AND instance=? AND kind='env' AND status='active'",params![self.slug,self.id,slot])?;
                }
            }
            tx.commit()
        }).map_err(internal)
    }
}

pub(super) fn refusal(
    store: &ServerStore,
    actor: Option<&Principal>,
    slug: &str,
    id: i64,
    err: &ApiError,
) {
    if let Some(
        code @ ("critical_volume_mount"
        | "step_up_required"
        | "step_up_rejected"
        | "route_locked"
        | "proxied_only"),
    ) = err.error_code()
    {
        let _ = audit(
            store,
            actor,
            "deploy",
            slug,
            &format!("refused: {code}"),
            Some(id),
            text(&err.detail["message"]),
        );
    }
}

pub(super) struct Confirmation<'a> {
    pub state: &'a ActionState,
    pub actor: Option<&'a Principal>,
    pub slug: &'a str,
    pub svc: &'a Value,
    pub password: &'a str,
    pub ip: &'a str,
    pub lang: &'a str,
}
impl Confirmation<'_> {
    fn name(&self) -> &str {
        self.svc["name"].as_str().unwrap_or(self.slug)
    }
    async fn verify(&self, action: &str, target: &str) -> Result<(), ApiError> {
        verify_owner_step_up_password(
            &self.state.auth,
            self.actor,
            self.password,
            action,
            target,
            self.ip,
            self.lang,
        )
        .await
    }
    pub(super) async fn check(&self, image: &str, carries_id: bool) -> Result<bool, ApiError> {
        let critical = self.svc["custom"] != true
            && rows(&self.svc["docker"]["critical_volumes"])
                .iter()
                .any(|v| !text(&v["target"]).is_empty());
        if (!critical && !carries_id) || (self.password.is_empty() && image.is_empty()) {
            return Ok(false);
        }
        if self.password.is_empty() {
            let key = if critical {
                "api.running_another_image_identity"
            } else {
                "api.running_another_image_device_id"
            };
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                json!({"error":"step_up_required","message":tr(self.lang,key,json!({"name":self.name()}))}),
            ));
        }
        let image = if image.is_empty() {
            text(&self.svc["docker"]["image"])
        } else {
            image
        };
        self.verify(ACTION_CUSTOM_IMAGE, &format!("{}|{image}", self.slug))
            .await?;
        Ok(critical)
    }
    pub(super) async fn leave(&self, id: i64, pid: i64) -> Result<String, ApiError> {
        let slug = self.slug;
        let store = &self.state.store;
        let worker = load_worker(store, id);
        let name = worker
            .as_ref()
            .map(|w| w.name.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("worker {id}"));
        let mut params = json!({"box":name,"name":self.name()});
        let status = proxy_to_worker(
            store,
            self.state.fleet_key.as_ref(),
            id,
            Method::GET,
            "/api/status",
            None,
            None,
            None,
            self.lang,
            Duration::from_secs(30),
        )
        .await
        .map_err(|e| {
            params["detail"] = e.detail;
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                tr(self.lang, "api.could_not_ask_whether_runs", params.clone()),
            )
        })?;
        match status["proxied_only"].as_bool() {
            None => {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    tr(self.lang, "api.did_not_say_whether_runs", params),
                ));
            }
            Some(true) => {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    json!({"error":"proxied_only","message":tr(self.lang,"api.runs_services_only_through_proxy",params)}),
                ));
            }
            Some(false) => {}
        }
        if self.password.is_empty() {
            let ip = crate::fleet_bridge::public_ipv4(
                worker.as_ref().and_then(|w| w.system_info.get("egress_ip")),
            );
            params["value"] = json!(ip.map(|s| format!(" ({s})")).unwrap_or_default());
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                json!({"error":"step_up_required","message":tr(self.lang,"api.runs_through_proxy_running_s",params)}),
            ));
        }
        self.verify(ACTION_LEAVE_ROUTE, &format!("{slug}|{id}"))
            .await?;
        routed::remove_copy(self.state, pid, id, slug, self.lang, true).await?;
        if let Some(mut record) = get_recorded_spec(store, slug, id)
            && let Some(obj) = record.as_object_mut()
        {
            obj.remove("route");
            save_deployment_records(store, slug, id, "remote", &record)?;
        }
        crate::worker_proxy::sign_for_worker_for(store, id, ACTION_LEAVE_ROUTE, slug, self.lang)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A service the owner adds from an image gets nothing that only the catalog can grant.
    #[test]
    fn a_custom_service_carries_no_grant() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) =
            ServerStore::open(dir.path(), cashpilot_store_server::OpenOptions::default()).unwrap();
        let stored = json!({
            "name": "x", "image": "x/y:1", "data_path": "/data", "command": "run", "env": [],
            "ports": ["80:80"], "cap_add": ["NET_ADMIN"], "devices": ["/dev/kmsg"],
            "network_mode": "host", "privileged": true, "entrypoint": "sh",
            "volumes": ["/:/host"]
        });
        let stored = store.fernet().encrypt_value(&stored.to_string()).unwrap();
        let service = custom_document(&store, "custom-x", true, true, &stored).unwrap();
        let docker = service["docker"].as_object().unwrap();
        let mut keys: Vec<_> = docker.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["command", "env", "image", "resources", "volumes"]);
        assert_eq!(docker["volumes"], json!(["cashpilot-custom-x-data:/data"]));
        assert_eq!(docker["resources"], json!({"mem_limit": "512m"}));
    }
}
