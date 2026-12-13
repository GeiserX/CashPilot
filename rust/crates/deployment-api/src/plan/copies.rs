use super::*;

pub(super) fn keys(copies: &[&Value]) -> Vec<String> {
    copies
        .iter()
        .filter(|c| !present(&c["removing_since"]) && !present(&c["stopped_by_cap"]))
        .map(|c| format!("p{}", c["proxy_id"]))
        .collect()
}
/// The sender's `_DEPLOY_TARGET_ID`: `none` or 12 to 64 lowercase hex digits.
fn target_id(id: &str) -> bool {
    id == "none"
        || (12..=64).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
impl<'a> Target<'a> {
    pub(super) fn copies(
        &self,
        plans: &Plans,
        route: Option<i64>,
        pending_only: bool,
    ) -> Vec<&'a Value> {
        list(&self.f["proxied_copies"])
            .iter()
            .filter(|c| {
                let Some(pid) = c["proxy_id"].as_i64() else {
                    return false;
                };
                c["slug"] == self.slug
                    && c["worker_id"] == self.id
                    && Some(pid) != route
                    && (!pending_only
                        || plans
                            .pending
                            .get(&(self.slug.to_owned(), self.id, pid))
                            .copied()
                            .unwrap_or_else(|| present(&c["rename_pending"])))
            })
            .collect()
    }
    fn observed_target(&self, key: &str) -> Option<&str> {
        self.w["observations"][self.slug]["targets"][key].as_str()
    }
    fn expected(&self, key: &str) -> &str {
        self.body
            .expected_containers
            .as_ref()
            .and_then(|map| map.get(key))
            .map_or("none", String::as_str)
    }
    pub(super) fn confirm(&self, keys: Vec<String>, check_direct: bool) -> Result<(), Error> {
        let review = self.body.replace_existing && self.body.expected_containers.is_none();
        if !review && !check_direct {
            return Ok(());
        }
        let mut targets = json!({});
        let mut lines = Vec::new();
        let mut mismatch = false;
        for key in keys {
            if targets.get(&key).is_some() {
                continue;
            }
            if !review && !target_id(self.expected(&key)) {
                return Err(self.fail(Code::UNPROCESSABLE_ENTITY, "api.expected_container_id_none"));
            }
            let Some(target) = self.observed_target(&key) else {
                targets[&key] = json!("none");
                continue;
            };
            if !review && self.expected(&key) == target {
                continue;
            }
            targets[&key] = json!(target);
            if target == "none" {
                mismatch = true;
                continue;
            }
            let label = if key.starts_with('p') {
                "api.confirm_targets.proxied"
            } else {
                "api.confirm_targets.instance"
            };
            lines.push(self.m.t(
                label,
                &json!({"key":key,"id":target.chars().take(12).collect::<String>()}),
            ));
        }
        if lines.is_empty() {
            if mismatch && !review {
                return Err(self.fail(
                    Code::CONFLICT,
                    "api.container_changed_needs_approval_review",
                ));
            }
            return Ok(());
        }
        let worker = self.w["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                self.m
                    .t("api.confirm_targets.worker", &json!({"id":self.id}))
            });
        let question = self.m.t(
            "api.confirm_targets.question",
            &json!({"slug":self.slug,"name":worker}),
        );
        Err(error(
            Code::CONFLICT,
            json!({"error":"confirm_deploy_targets","message":format!("{question}\n\n{}",lines.join("\n")),"expected_containers":targets}),
        ))
    }
    pub(super) fn refresh(&self, plans: &mut Plans, copies: &[&Value]) -> Vec<String> {
        let mut notes = Vec::new();
        let info = &self.w["system_info"];
        let visible = self.w["status"] == "online"
            && info["docker_available"] == true
            && info["device_type"] != "android"
            && self.has("proxy_tunnel")
            && info["proxied_listed"] != false;
        for &copy in copies {
            let Some(pid) = copy["proxy_id"].as_i64() else {
                continue;
            };
            let key = format!("p{pid}");
            let label = format!("proxied copy {key}");
            let entry = list(&info["proxied"])
                .iter()
                .find(|e| visible && e["proxy_id"] == pid && slug_of(e) == self.slug)
                .unwrap_or(&Value::Null);
            let held = &entry["held"];
            let note = if present(&copy["removing_since"])
                || present(&copy["stopped_by_cap"])
                || held == true
                || held == false && !matches!(text(&entry["status"]), "running" | "restarting")
            {
                Some(format!(
                    "{label}: stopped, so it keeps its old device name or id; add it again to change it"
                ))
            } else if held != false {
                Some(format!(
                    "{label}: its box did not report it, so it keeps its old device name or id; add it again"
                ))
            } else {
                let missing = self
                    .acknowledgements()
                    .into_iter()
                    .filter(|&k| !list(&copy["acknowledged"]).iter().any(|v| v == k))
                    .collect::<Vec<_>>();
                let reason = if let Some(reason) = self.refusal(false) {
                    Some(reason)
                } else if !missing.is_empty() {
                    Some(format!(
                        "it now needs an acknowledgement it does not have ({}); add it again",
                        missing.join(", ")
                    ))
                } else if !self.has("proxied_if_running") {
                    Some(self.m.t("api.worker_too_old_rebuild_without", &Value::Null))
                } else if self.expected(&key) == "none" {
                    Some(self.m.t(
                        "api.current_container_needs_replacement_approval",
                        &Value::Null,
                    ))
                } else if self
                    .observed_target(&key)
                    .is_some_and(|actual| actual != self.expected(&key))
                {
                    Some(
                        self.m
                            .t("api.container_changed_needs_approval_review", &Value::Null),
                    )
                } else if copy["rebuild_failed"] == true {
                    Some("simulated rebuild failed".to_owned())
                } else {
                    None
                };
                reason.map(|r| format!("{label}: keeps its old device name or id ({r})"))
            };
            plans
                .pending
                .insert((self.slug.to_owned(), self.id, pid), note.is_some());
            if let Some(n) = note {
                notes.push(n)
            }
        }
        notes
    }
}
