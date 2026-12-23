use super::*;
use cashpilot_collectors_live::{self as collectors, DeviceRegisterOutcome};

pub(super) fn alone(r: &Value) -> bool {
    !rows(&r["devices"]).is_empty()
        || caps_of(r)
            .iter()
            .any(|c| matches!(c.as_str(), "NET_ADMIN" | "NET_RAW"))
}
pub(in crate::action_routes) fn command(template: &str, env: &Value) -> Option<String> {
    if !template.contains("${") {
        return Some(template.into());
    }
    let words = shlex::split(template)?;
    let quoted = words
        .iter()
        .map(|word| {
            let filled = var_placeholder_re().replace_all(word, |c: &regex::Captures<'_>| {
                env[&c[1]].as_str().unwrap_or(&c[0]).to_owned()
            });
            if !filled.is_empty()
                && filled
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&c))
            {
                filled.into_owned()
            } else {
                format!("'{}'", filled.replace('\'', "'\"'\"'"))
            }
        })
        .collect::<Vec<_>>();
    Some(quoted.join(" "))
}
impl Target<'_> {
    pub(super) fn runtime(&self) -> Result<(), ApiError> {
        if let Some(w) = try_worker(self.store(), self.wid)? {
            runtime::choice(
                self.store(),
                &w,
                self.slug,
                self.svc,
                true,
                text(&self.svc["docker"]["network_mode"]),
                self.lang,
            )?;
        }
        Ok(())
    }
    pub(super) fn earner(
        &self,
        r: &Value,
        pid: i64,
        w: Option<&WorkerRecord>,
    ) -> Result<Value, ApiError> {
        let docker = &self.svc["docker"];
        let malformed = || {
            self.error(
                StatusCode::BAD_REQUEST,
                "api.deploy_worker_first_proxied_copy",
            )
        };
        let refused = |key: &str, args: Value| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                format!("{}: {}", self.name(), tr(self.lang, key, args)),
            )
        };
        let mut env = r["env"].clone();
        if env.is_null() {
            env = json!({})
        }
        if !env.is_object()
            || (!r["labels"].is_null() && !r["labels"].is_object())
            || (!r["volumes"].is_null() && !r["volumes"].is_object())
        {
            return Err(malformed());
        }
        let mut replacements = vec![];
        for f in rows(&docker["env"]) {
            let k = text(&f["key"]);
            if text(&f["default"]).contains("{hostname}") && !text(&env[k]).is_empty() {
                env[k] = json!(format!("{}-p{pid}", text(&env[k])))
            }
            if f["per_device"] != true {
                continue;
            }
            let old = text(&env[k]);
            if old.is_empty() {
                if f["required"] == true {
                    return Err(refused(
                        "err.proxies.deployment_has_no_copy_cannot",
                        json!({"key":k}),
                    ));
                }
                continue;
            }
            let new = removal::device_id(old, pid)
                .ok_or_else(|| refused("err.proxies.device_id_not_format_copy", Value::Null))?;
            if !matches_pattern(f, &new) {
                return Err(refused(
                    "err.proxies.device_id_derived_copy_does",
                    Value::Null,
                ));
            }
            replacements.push((old.to_owned(), new));
        }
        let rename = |s: &str| {
            replacements
                .iter()
                .fold(s.to_owned(), |value, (old, new)| value.replace(old, new))
        };
        for v in env.as_object_mut().unwrap().values_mut() {
            if let Some(s) = v.as_str() {
                *v = json!(rename(s))
            }
        }
        let mut image = &r["image"];
        if !text(&r["custom_image"]).is_empty() {
            image = &r["custom_image"]
        } else if let Some(arch) = w.and_then(WorkerRecord::arch)
            && !text(&docker["image_by_arch"][arch]).is_empty()
        {
            image = &docker["image_by_arch"][arch]
        }
        let mut out = json!({"image":image,"env":env,"cap_add":r.get("cap_add").filter(|v|!rows(v).is_empty()),"labels":r.get("labels").filter(|v|v.is_object()).cloned().unwrap_or_else(||json!({}))});
        if let Some(volumes) = r["volumes"].as_object() {
            for (src, mount) in volumes {
                if src.starts_with(['/', '.', '~', '$']) {
                    return Err(refused("err.proxies.copy_host_folder", Value::Null));
                }
                let name = format!("{src}-p{pid}");
                if volumes.contains_key(&name) {
                    return Err(refused(
                        "err.proxies.copy_volume_taken",
                        json!({"volume":name}),
                    ));
                }
                if !mount.is_object() {
                    return Err(malformed());
                }
                out["volumes"][name] = mount.clone();
            }
        }
        for k in ["devices", "resources"] {
            if !r[k].is_null() && r[k] != json!([]) && r[k] != json!({}) {
                out[k] = r[k].clone()
            }
        }
        if !text(&r["command"]).is_empty() {
            let template = text(&docker["command"]);
            out["command"] = json!(if template.is_empty() {
                rename(text(&r["command"]))
            } else {
                command(template, &env).ok_or_else(malformed)?
            });
        }
        Ok(out)
    }
    pub(super) fn response(&self, pid: i64, result: &Value) -> Result<Value, ApiError> {
        let ip = crate::fleet_bridge::public_ipv4(result["exit"].get("ip"));
        let workers = try_workers(self.store()).map_err(internal)?;
        let slugs = collect_worker_containers(&workers)
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        let used = compute_in_use_map(
            self.store(),
            &workers,
            &list_deployed_slugs(self.store()),
            &slugs,
        );
        let mut out = json!({"status":"deployed","exit_ip":ip,"country":result["exit"]["country"].as_str().filter(|s|!s.is_empty()),"in_use":used.get(self.slug)});
        if let Some(ip) = ip {
            let mut others = vec![];
            for w in workers {
                let name = if w.name.is_empty() {
                    w.id.to_string()
                } else {
                    w.name
                };
                let list: Value = serde_json::from_str(&w.containers_raw).unwrap_or_default();
                if w.system_info["egress_ip"] == ip
                    && rows(&list)
                        .iter()
                        .any(|r| r["slug"] == self.slug && r["status"] == "running")
                {
                    others.push(format!("{name} (its own connection)"));
                }
                for e in rows(&w.system_info["proxied"]) {
                    if (w.id != self.wid || e["proxy_id"] != pid)
                        && e["slug"] == self.slug
                        && e["status"] == "running"
                        && e["exit_ip"] == ip
                    {
                        others.push(format!("{name} (through proxy {})", e["proxy_id"]));
                    }
                }
            }
            if !others.is_empty() {
                let reason = if self.svc["requirements"]["devices_per_ip"] == 1 {
                    "Its provider allows one device per IP, so this copy earns nothing there."
                } else {
                    "Copies on one IP share its bandwidth, and the provider may limit devices per IP."
                };
                out["warning"] = json!(format!(
                    "{} already leaves from {ip} on {}. {reason}",
                    self.name(),
                    others.join(", ")
                ));
            }
        }
        Ok(out)
    }
    pub(super) async fn link(&self, env: &Value, session: bool) -> Option<Value> {
        let link = &self.svc["device_link"];
        let id = env[link["id_env"].as_str()?].as_str()?.trim();
        if id.is_empty() {
            return None;
        }
        let name = text(&env["DEVICE_NAME"]).trim();
        let name = if name.is_empty() || name.contains("${") {
            format!("cashpilot-{}", id.chars().take(8).collect::<String>())
        } else {
            name.into()
        };
        let mut outcome = DeviceRegisterOutcome::Failed;
        if self.slug == "proxyrack"
            && let Ok(config) = self.store().get_all_config()
            && let Some(key) = config.get("proxyrack_api_key").filter(|v| !v.is_empty())
        {
            let timeout = Duration::from_secs(20);
            outcome = tokio::time::timeout(
                timeout,
                collectors::providers::proxyrack::register_device(
                    key,
                    id,
                    &name,
                    &collectors::HttpClient::new(timeout),
                    &collectors::EndpointOverrides::new(),
                ),
            )
            .await
            .unwrap_or(DeviceRegisterOutcome::Failed);
            if outcome==DeviceRegisterOutcome::RetryLater && self.store().with_connection(|c|c.execute("INSERT INTO pending_device_links(slug,device_id,name,next_at) VALUES(?,?,?,datetime('now','+6 minutes')) ON CONFLICT(slug,device_id) DO UPDATE SET name=excluded.name,gave_up=0,first_at=CASE WHEN gave_up THEN datetime('now') ELSE first_at END,attempts=CASE WHEN gave_up THEN 0 ELSE attempts END,next_at=CASE WHEN gave_up THEN excluded.next_at ELSE min(next_at,excluded.next_at) END",params![self.slug,id,name])).is_err(){
                eprintln!("Could not store the device registration to retry");
                outcome=DeviceRegisterOutcome::Failed;
            }
        }
        let mut step = json!({"steps":text(&link["steps"]).trim(),"registered":outcome==DeviceRegisterOutcome::Registered,"retrying":outcome==DeviceRegisterOutcome::RetryLater});
        if session {
            step["id"] = json!(id);
            step["url"] = json!(var_placeholder_re().replace_all(
                text(&link["url"]),
                |cap: &regex::Captures<'_>| {
                    text(&env[&cap[1]])
                        .bytes()
                        .map(|b| {
                            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                                (b as char).to_string()
                            } else {
                                format!("%{b:02X}")
                            }
                        })
                        .collect::<String>()
                }
            ));
        } else {
            step["id"] = json!(if id.chars().count() > 8 {
                format!(
                    "...{}",
                    id.chars().skip(id.chars().count() - 4).collect::<String>()
                )
            } else {
                "...".into()
            });
        }
        Some(step)
    }
}
pub(super) fn matches_pattern(var: &Value, value: &str) -> bool {
    let pattern = text(&var["pattern"]);
    pattern.is_empty()
        || Regex::new(&format!(r"\A(?:{pattern})\z")).is_ok_and(|r| r.is_match(value))
}
