use super::*;

fn valid_image(image: &str) -> bool {
    static IMAGE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?(?::[0-9]{1,5})?/)?",
            r"[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*",
            r"(?:/[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*)*",
            r"(?::[A-Za-z0-9_][A-Za-z0-9_.-]{0,127})?(?:@sha256:[a-f0-9]{64})?$"
        ))
        .unwrap()
    });
    image.len() <= 255 && IMAGE.is_match(image)
}
fn port_range(value: &str) -> bool {
    let Some((a, b)) = value.split_once(':') else {
        return false;
    };
    matches!((a.parse::<u16>(),b.parse::<u16>()),(Ok(first),Ok(last)) if first>0 && first<=last)
}
fn caps(d: &Value) -> BTreeSet<String> {
    list(&d["cap_add"])
        .iter()
        .map(|v| {
            text(v)
                .to_ascii_uppercase()
                .trim_start_matches("CAP_")
                .to_owned()
        })
        .collect()
}
fn devices(d: &Value) -> impl Iterator<Item = &str> {
    list(&d["devices"]).iter().map(|v| {
        text(v)
            .split(':')
            .next()
            .unwrap_or_default()
            .trim_end_matches('/')
    })
}

impl Target<'_> {
    pub(super) fn refusal(&self, routed: bool) -> Option<String> {
        let d = self.d;
        let req = &self.svc["requirements"];
        let mut args = json!({"name":name(self.svc)});
        for kind in ["container", "proxy"] {
            let prohibited = &req[format!("{kind}_prohibited")];
            if present(prohibited) {
                args["source"] = prohibited["source"].clone();
                let suffix = if present(&args["source"]) {
                    "_source"
                } else {
                    ""
                };
                return Some(self.m.t(&format!("api.terms_forbid_{kind}{suffix}"), &args));
            }
        }
        let key = if d["network_mode"] == "host" {
            "api.uses_host_s_network_cannot"
        } else if present(&d["ports"]) {
            "api.publishes_port_host_which_proxied"
        } else if !routed
            && list(&d["volumes"])
                .iter()
                .any(|v| text(v).starts_with(['/', '.', '~', '$']))
        {
            "api.keeps_data_host_folder"
        } else if d["gpu"].is_object() {
            "api.needs_machine_s_gpu_which"
        } else if devices(d).any(|s| s != "/dev/net/tun") || d["serial_devices"] == true {
            "api.needs_device_host_which_proxied"
        } else {
            let risky: Vec<_> = caps(d)
                .into_iter()
                .filter(|c| matches!(c.as_str(), "ALL" | "SYS_ADMIN"))
                .collect();
            if risky.is_empty() {
                return None;
            }
            args["risky"] = risky.join(", ").into();
            "api.asks_reaches_past_namespace"
        };
        Some(self.m.t(key, &args))
    }
    pub(super) fn acknowledgements(&self) -> Vec<&'static str> {
        let caps = caps(self.d);
        [
            ("net_admin", caps.contains("NET_ADMIN")),
            ("net_raw", caps.contains("NET_RAW")),
            ("tun_device", devices(self.d).any(|d| d == "/dev/net/tun")),
            ("no_inbound", present(&self.d["udp_port_range"])),
            (
                "account_risk",
                present(&self.svc["requirements"]["proxy_risk"]),
            ),
        ]
        .into_iter()
        .filter_map(|(key, needed)| needed.then_some(key))
        .collect()
    }
    fn check_route(&self, route: i64, count: i64) -> Result<Value, Error> {
        if let Some(why) = self.refusal(true) {
            return Err(error(Code::BAD_REQUEST, why));
        }
        let recorded = route_of(self.record);
        let kept = self.body.route.is_none();
        let mut ticks = BTreeSet::new();
        if recorded == Some(route) && (kept || self.body.route_acknowledged.is_none()) {
            ticks.extend(
                list(&self.record["route"]["acknowledged"])
                    .iter()
                    .filter_map(Value::as_str),
            );
        }
        ticks.extend(
            self.body
                .route_acknowledged
                .iter()
                .flatten()
                .map(String::as_str),
        );
        let needed = self.acknowledgements();
        let missing: Vec<_> = needed
            .iter()
            .copied()
            .filter(|k| !ticks.contains(k))
            .collect();
        if !missing.is_empty() {
            let key = if kept {
                "api.route_kept_needs_tick"
            } else {
                "api.lowers_isolation_tick_each"
            };
            return Err(error(
                Code::BAD_REQUEST,
                json!({"error":"acknowledge_reduced_isolation","needs":missing,"message":self.m.t(key,&json!({"name":name(self.svc)}))}),
            ));
        }
        if self.slug.ends_with("-next") || self.slug.ends_with("-moving") {
            return Err(self.fail(Code::BAD_REQUEST, "api.has_id_ending_next_moving"));
        }
        if count != 1 {
            return Err(self.fail(Code::BAD_REQUEST, "api.runs_once_per_worker_through"));
        }
        if self.w["system_info"]["device_type"] == "desktop" {
            return Err(self.fail(Code::CONFLICT, "api.cashpilot_desktop_adds_copies_run"));
        }
        if recorded.is_some_and(|old| old != route) {
            return Err(self.fail(Code::CONFLICT, "api.runs_through_another_proxy_worker"));
        }
        if list(&self.w["containers"])
            .iter()
            .any(|c| c["slug"] == self.slug)
        {
            return Err(self.fail(Code::CONFLICT, "api.already_runs_worker_s_own"));
        }
        let proxy = list(&self.f["proxies"])
            .iter()
            .find(|p| p["id"] == route)
            .ok_or_else(|| self.fail(Code::NOT_FOUND, "api.no_such_proxy"))?;
        if present(&proxy["state"]["capped_at"]) {
            return Err(self.fail(Code::CONFLICT, "api.proxy_reached_cap"));
        }
        if present(&self.d["udp_port_range"]) && matches!(text(&proxy["kind"]), "socks5" | "http") {
            return Err(self.fail(Code::BAD_REQUEST, "api.udp_needs_tailscale"));
        }
        if !self.has("route_at_deploy") {
            return Err(self.fail(Code::CONFLICT, "api.worker_too_old_deploy_service"));
        }
        if proxy["kind"] == "wireguard" && !self.has("proxy_wireguard") {
            return Err(self.fail(Code::CONFLICT, "api.worker_too_old_wireguard"));
        }
        if (present(&self.d["volumes"]) || needed.iter().any(|&s| s != "account_risk"))
            && !self.has("proxied_isolation")
        {
            return Err(self.fail(Code::CONFLICT, "api.worker_too_old_isolation"));
        }
        Ok(json!({"proxy_id":route,"acknowledged":ticks}))
    }
    fn scale(&self) -> Result<(), Error> {
        let d = self.d;
        if self.w["system_info"]["device_type"] == "desktop" {
            return Err(self.fail(Code::CONFLICT, "api.cashpilot_desktop_runs_one_copy"));
        }
        let key = if integer(&self.svc["requirements"]["devices_per_ip"]) == Some(1) {
            "api.allows_one_device_per_ip"
        } else if d["gpu"].is_object() {
            "api.uses_machine_s_gpu_which"
        } else if d["serial_devices"] == true {
            "api.reads_machine_s_receiver_which"
        } else if present(&d["volumes"]) && d["volume_per_copy"] != true {
            "api.keeps_data_volume_host_directory"
        } else if present(&d["ports"]) {
            "api.publishes_port_host_which_two"
        } else if let Some(id) = self.svc["device_link"]["id_env"].as_str() {
            let l = list(&d["env"])
                .iter()
                .find(|v| v["key"] == id)
                .map_or(id, label);
            return Err(error(
                Code::BAD_REQUEST,
                self.m.t(
                    "api.knows_each_device_which_two",
                    &json!({"name":name(self.svc),"label":l}),
                ),
            ));
        } else if !self.has("instances")
            || d["volume_per_copy"] == true && !self.has("copy_volumes")
        {
            return Err(self.fail(Code::CONFLICT, "api.worker_too_old_run_service"));
        } else {
            return Ok(());
        };
        Err(self.fail(Code::BAD_REQUEST, key))
    }
    pub(super) fn step_up(&self, custom_image: bool) -> Result<(), Error> {
        if !custom_image {
            return Ok(());
        }
        let critical = present(&self.d["critical_volumes"]) && !self.slug.starts_with("custom-");
        let carries = self
            .body
            .image
            .as_deref()
            .is_some_and(|image| image.trim() != text(&self.record["custom_image"]))
            && list(&self.d["env"]).iter().any(|v| {
                let k = text(&v["key"]);
                v["per_device"] == true
                    && (self.provided(k) || !self.posted(k).is_empty() || present(&v["default"]))
            });
        let key = if critical {
            "api.running_another_image_identity"
        } else if carries {
            "api.running_another_image_device_id"
        } else {
            return Ok(());
        };
        Err(error(
            Code::FORBIDDEN,
            json!({"error":"step_up_required","message":self.m.t(key,&json!({"name":name(self.svc)}))}),
        ))
    }
    // Keep presence flags and public template names only. Never persist the request.
    fn fields(&self, renames: &[Value]) -> Result<Value, Error> {
        let mut env = json!({});
        let mut provided = Vec::new();
        let mut invalid = Vec::new();
        let host = self.hostname();
        for var in list(&self.d["env"]) {
            let k = text(&var["key"]);
            let default = default_value(var);
            let posted = self.posted(k);
            let stored = text(&self.record["env"][k]);
            if self.provided(k) || !posted.is_empty() || !default.trim().is_empty() {
                provided.push(k)
            }
            if var["secret"] == true {
                // Check a posted secret against its constraint, then drop it unstored.
                // A presence flag alone carries no value to check.
                if !posted.is_empty() && !valid(var, posted) {
                    invalid.push(label(var));
                }
                continue;
            }
            let typed = !posted.is_empty()
                && (posted != default.trim()
                    || present(&self.svc["mining"])
                        && !default.contains("{hostname}")
                        && var["identifier"] != true
                        && var["per_device"] != true);
            let value = if let Some(change) = renames.iter().find(|r| r["key"] == k) {
                text(
                    &change[if self.body.rename_devices {
                        "new"
                    } else {
                        "old"
                    }],
                )
                .to_owned()
            } else if typed {
                posted.replace("{hostname}", &host)
            } else if !stored.is_empty() {
                stored.to_owned()
            } else {
                default.replace("{hostname}", &host)
            };
            if !value.is_empty() && !valid(var, &value) {
                invalid.push(label(var));
            }
            if default.contains("{hostname}") {
                env[k] = json!(value)
            }
        }
        if !invalid.is_empty() {
            return Err(error(
                Code::BAD_REQUEST,
                self.m
                    .t("api.invalid_value", &json!({"invalid":invalid.join(", ")})),
            ));
        }
        Ok(json!({"env":env,"present":provided}))
    }
    fn shared_identity(&self) -> Result<(), Error> {
        if self.body.allow_shared_identity {
            return Ok(());
        }
        let observations = &self.w["observations"][self.slug]["identity_workers"];
        for var in list(&self.d["env"])
            .iter()
            .filter(|v| v["per_device"] == true && v["secret"] != true)
        {
            let key = text(&var["key"]);
            if !self.provided(key) && self.posted(key).is_empty() && !present(&var["default"]) {
                continue;
            }
            let boxes: Vec<_> = list(&observations[key])
                .iter()
                .filter_map(Value::as_i64)
                .filter(|&id| id != self.id)
                .map(|id| {
                    let w = worker(self.f, id);
                    if w.is_null() {
                        format!("a removed worker (#{id})")
                    } else {
                        w["name"]
                            .as_str()
                            .filter(|n| !n.is_empty())
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("worker {id}"))
                    }
                })
                .collect();
            if !boxes.is_empty() {
                let names = self
                    .m
                    .join_and(&boxes.iter().map(String::as_str).collect::<Vec<_>>());
                let message = self.m.t(
                    "api.already_runs_two_boxes_one",
                    &json!({"name":name(self.svc),"names":names,"label":label(var)}),
                );
                return Err(error(
                    Code::CONFLICT,
                    json!({"error":"identity_in_use","message":message}),
                ));
            }
        }
        Ok(())
    }
    fn divergence(&self) -> Vec<String> {
        let mut notes = Vec::new();
        let old = self.record;
        let d = self.d;
        if !self.slug.starts_with("custom-") {
            if old["ports_changed"] == true {
                notes.push("ports: keeping the ports this service was deployed with; the catalog now declares different ports".into())
            }
            let mut moved = BTreeSet::new();
            if old["has_mounts"] == true {
                for volume in list(&d["volumes"]) {
                    let mut parts = text(volume).split(':');
                    let source = parts.next().unwrap_or_default();
                    let Some(target) = parts.next() else { continue };
                    for var in list(&d["env"]) {
                        let key = text(&var["key"]);
                        let posted = self.posted(key);
                        if !posted.is_empty()
                            && posted != default_value(var).trim()
                            && source.contains(&format!("${{{key}}}"))
                        {
                            moved.insert(target);
                        }
                    }
                }
            }
            if !moved.is_empty() {
                notes.push(format!(
                    "mounts: using the paths you supplied this deploy for {}",
                    moved.into_iter().collect::<Vec<_>>().join(", ")
                ))
            }
            if old["mounts_changed"] == true {
                notes.push("mounts: keeping the mounts this service was deployed with; the catalog now declares different mounts".into())
            }
            let current_mode = if present(&d["network_mode"]) {
                &d["network_mode"]
            } else {
                &Value::Null
            };
            if old.get("network_mode").is_some() && &old["network_mode"] != current_mode {
                notes.push("network_mode: keeping the deployed value".into())
            }
            if old.get("cap_add").is_some() && caps(old) != caps(d) {
                notes.push("cap_add: using the capabilities the catalog declares now, not the ones it was deployed with".into())
            }
            if let Some(res) = old["resources"].as_object() {
                if res
                    .iter()
                    .any(|(k, v)| d["resources"].get(k).is_some_and(|c| c != v))
                {
                    notes.push("resources: using the limits the catalog declares now, not the ones it was deployed with".into())
                }
                if res.keys().any(|k| d["resources"].get(k).is_none()) {
                    notes.push("resources: keeping a limit the catalog no longer declares".into())
                }
            }
            if present(&old["hostname"]) && self.body.hostname.as_deref().is_none_or(str::is_empty)
            {
                notes.push("hostname: keeping the hostname this service was deployed with".into())
            }
        }
        if old["command_changed"] == true && !self.slug.starts_with("custom-") {
            notes.push("command: using the catalog's current command; this service last ran a different one".into())
        }
        for mount in list(&self.w["observations"][self.slug]["kept_mounts"])
            .iter()
            .filter(|v| v.is_object())
        {
            notes.push(format!(
                "mounts: {} stays on {}, where the running container keeps it, instead of {}",
                text(&mount["target"]),
                text(&mount["kept"]),
                text(&mount["requested"])
            ));
        }
        notes
    }
    pub(super) fn validate(&self, renames: &[Value]) -> Result<(Value, Vec<String>), Error> {
        if !present(&self.d["image"]) {
            return Err(self.fail(Code::BAD_REQUEST, "api.service_has_no_docker_image"));
        }
        let image = self
            .body
            .image
            .as_deref()
            .map(str::trim)
            .unwrap_or_else(|| text(&self.record["custom_image"]));
        if self.body.image.is_some() && !image.is_empty() && !valid_image(image) {
            return Err(self.fail(Code::BAD_REQUEST, "api.image_not_valid_image_reference"));
        }
        if self.body.route.is_some_and(|r| r < 0) {
            return Err(self.fail(Code::BAD_REQUEST, "api.route_proxy_id_0_worker"));
        }
        let route = self
            .body
            .route
            .or_else(|| route_of(self.record))
            .filter(|&id| id > 0);
        let missing = self.missing();
        if !missing.is_empty() {
            return Err(error(
                Code::BAD_REQUEST,
                self.m.t(
                    "api.missing_required_fields",
                    &json!({"missing":missing.join(", ")}),
                ),
            ));
        }
        let count = self
            .body
            .instances
            .or_else(|| integer(&self.record["instances"]).filter(|&n| n != 0))
            .unwrap_or(1);
        if !(1..=10).contains(&count) {
            return Err(self.fail(Code::BAD_REQUEST, "api.instance_must_between_1"));
        }
        let route_info = route.map(|id| self.check_route(id, count)).transpose()?;
        let mut keys = route.map_or_else(
            || (1..=count).map(|n| n.to_string()).collect::<Vec<_>>(),
            |r| vec![format!("p{r}")],
        );
        if self.body.replace_existing
            && self.body.expected_containers.is_none()
            && self.body.rename_devices
            && !renames.is_empty()
        {
            keys.extend(copies::keys(
                &list(&self.f["proxied_copies"])
                    .iter()
                    .filter(|c| {
                        c["worker_id"] == self.id
                            && c["slug"] == self.slug
                            && c["proxy_id"].as_i64() != route
                    })
                    .collect::<Vec<_>>(),
            ));
        }
        self.confirm(keys, true)?;
        if count > 1 {
            self.scale()?
        }
        let grant = &self.d["gpu"];
        if grant.is_object() {
            if !image.is_empty() {
                return Err(self.fail(Code::BAD_REQUEST, "api.uses_gpu_runs_only_catalog"));
            }
            let expected = json!({"vendor":grant["vendor"],"count":grant.get("count").cloned().unwrap_or(json!(1)),"rocm":grant["rocm"]==true});
            if self.w["system_info"]["gpu_grants"][self.slug] != expected {
                return Err(self.fail(Code::CONFLICT, "api.worker_did_not_report_catalog"));
            }
        }
        let mut next = self.fields(renames)?;
        self.shared_identity()?;
        self.step_up(!image.is_empty())?;
        if route.is_none() && route_of(self.record).is_some() {
            let box_name = self.w["name"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("worker {}", self.id));
            return Err(error(
                Code::FORBIDDEN,
                json!({"error":"step_up_required","message":self.m.t("api.runs_through_proxy_running_s",&json!({"name":name(self.svc),"box":box_name,"value":""}))}),
            ));
        }
        if self.w.is_null() {
            return Err(self.fail(Code::NOT_FOUND, "api.worker_not_found"));
        }
        if !present(&self.w["url"]) {
            return Err(self.fail(
                Code::SERVICE_UNAVAILABLE,
                "api.device_only_reports_cashpilot_server",
            ));
        }
        if self.w["status"] != "online" {
            return Err(self.fail(Code::SERVICE_UNAVAILABLE, "api.worker_offline"));
        }
        next["instances"] = count.into();
        next["route"] = json!(route_info);
        next["custom_image"] = image.into();
        Ok((next, self.divergence()))
    }
}
fn valid(var: &Value, value: &str) -> bool {
    !(var["port_range"] == true && !port_range(value)
        || var["pattern"].as_str().is_some_and(|pattern| {
            Regex::new(&format!("^(?:{pattern})$")).is_ok_and(|r| !r.is_match(value))
        }))
}
