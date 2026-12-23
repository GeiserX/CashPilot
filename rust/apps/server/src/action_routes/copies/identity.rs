use super::*;

impl Target<'_> {
    // Membership spans the active ledger and pre-ledger deploy records on
    // workers that still exist. Never compare ciphertext or include this box.
    pub(super) fn others(&self, key: &str, value: &str) -> Result<Vec<String>, ApiError> {
        let workers = try_workers(self.store()).map_err(internal)?;
        let mut names = vec![];
        self.store().with_connection(|c|->rusqlite::Result<()>{
            let mut s=c.prepare("SELECT value_encrypted FROM device_identities WHERE slug=? AND worker_id=? AND kind='env' AND status='active' AND name=?")?;
            for w in workers.into_iter().filter(|w|w.id!=self.wid){
                let t=Target{wid:w.id,..*self};
                let mut found=t.record_on(c)?.is_some_and(|r|text(&r["env"][key]).trim().eq_ignore_ascii_case(value));
                for row in s.query_map(params![self.slug,w.id,key],|r|r.get::<_,String>(0))?{
                    if self.store().fernet().decrypt_value(&row?).is_ok_and(|v|v.eq_ignore_ascii_case(value)){found=true}
                }
                if found{names.push(if w.name.is_empty(){format!("worker {}",w.id)}else{w.name})}
            }
            Ok(())
        }).map_err(internal)?;
        Ok(names)
    }
}
pub(in crate::action_routes) async fn change(
    ip: Extension<ClientIp>,
    state: State<ActionState>,
    raw: Path<String>,
    headers: HeaderMap,
    actor: Extension<Principal>,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    crate::detached::spawn(change_inner(ip, state, raw, headers, actor, bytes))
        .await
        .unwrap_or_else(|_| Err(internal("task panicked")))
}

async fn change_inner(
    Extension(ClientIp(ip)): Extension<ClientIp>,
    State(state): State<ActionState>,
    Path(raw): Path<String>,
    headers: HeaderMap,
    Extension(actor): Extension<Principal>,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let lang = resolve_locale(&headers);
    let id = integer(&raw, "path", "identity_id")?;
    let fail = |status, key| ApiError::new(status, tr(lang, key, Value::Null));
    if actor.method != AuthMethod::Session || actor.uid <= 0 || actor.role != Role::Owner {
        return Err(fail(
            StatusCode::FORBIDDEN,
            "api.sign_dashboard_owner_see_device",
        ));
    }
    let body = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
    let store = &state.store;
    let read = || {
        store.with_connection(|c|c.query_row("SELECT slug,name,worker_id,value_encrypted,kind='env' AND source='deploy' AND status='active' AND instance='1' FROM device_identities WHERE id=?",[id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,String>(3)?,r.get::<_,bool>(4)?))).optional()).map_err(internal)?.ok_or_else(||fail(StatusCode::NOT_FOUND,"api.no_such_device_id"))
    };
    let _claim = state.claim(&read()?.0).await;
    let (slug, key, wid, encrypted, active) = read()?;
    crate::worker_proxy::validate_slug(&slug, lang)?;
    let unavailable = || fail(StatusCode::CONFLICT, "api.only_id_deploy_set_box");
    let svc = load_catalog().get(&slug).ok_or_else(unavailable)?.data();
    let fields = rows(&svc["docker"]["env"]);
    let var = fields
        .iter()
        .find(|f| f["key"] == key && (f["identifier"] == true || f["per_device"] == true))
        .ok_or_else(unavailable)?;
    if !active
        || is_undeployable(svc["status"].as_str())
        || fields
            .iter()
            .any(|f| f["key"] == key && f["secret"] == true)
    {
        return Err(unavailable());
    }
    let t = Target {
        state: &state,
        slug: &slug,
        wid,
        lang,
        svc,
    };
    let label = var["label"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or(&key);
    let value = text(&body["value"]).trim();
    let bad = |k| ApiError::new(StatusCode::BAD_REQUEST, tr(lang, k, json!({"label":label})));
    if !Regex::new(r"^[A-Za-z0-9][A-Za-z0-9 _.:-]{0,63}$")
        .unwrap()
        .is_match(&key)
        || !Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.:@+=/-]{0,255}$")
            .unwrap()
            .is_match(value)
        || !spec::matches_pattern(var, value)
        || value == text(&var["default"]).trim()
    {
        return Err(bad("api.invalid_value_2"));
    }
    if store
        .fernet()
        .decrypt_value(&encrypted)
        .is_ok_and(|old| old == value)
    {
        return Err(bad("api.box_already_runs"));
    }
    let record = t
        .record()?
        .filter(|r| r != &json!({}))
        .ok_or_else(|| t.conflict("api.not_deployed_box_any_more"))?;
    let allow = body["allow_shared_identity"] == true;
    if !allow {
        let names = t.others(&key, value)?;
        if let Some((last, first)) = names.split_last() {
            let names = if first.is_empty() {
                last.clone()
            } else {
                format!("{} and {last}", first.join(", "))
            };
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                json!({"error":"identity_in_use","message":tr(lang,"api.already_runs_two_boxes_one_2",json!({"label":label,"name":t.name(),"value":names}))}),
            ));
        }
    }
    let expected = &body["expected_containers"];
    let expected_containers = serde_json::from_value::<Option<HashMap<String, String>>>(
        expected.clone(),
    )
    .map_err(|_| {
        fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "api.expected_container_ids_indexed_instance",
        )
    })?;
    let replace_existing = body["replace_existing"] == true;
    if replace_existing && expected_containers.is_none() {
        t.confirm(&record, false).await?
    }
    let password = text(&body["step_up_password"]);
    let deploy = DeployRequest {
        env: HashMap::from([(key.clone(), value.into())]),
        replace_existing,
        expected_containers,
        allow_shared_identity: allow,
        step_up_password: Some(password.into()),
        ..Default::default()
    };
    let response = deploy_locked(
        Extension(ClientIp(ip)),
        State(state.clone()),
        Path(slug.clone()),
        Query(DeployQuery {
            worker_id: Some(wid),
        }),
        headers,
        Some(Extension(actor.clone())),
        Json(deploy),
    )
    .await;
    if !response.status().is_success() {
        return Ok(response);
    }
    audit(
        store,
        Some(&actor),
        "identity_change",
        &format!("{slug}|{key}|copy 1"),
        "changed",
        Some(wid),
        "",
    )?;
    let mut out: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .map_err(internal)?,
    )
    .map_err(internal)?;
    let approve = !password.is_empty()
        && rows(&svc["docker"]["critical_volumes"])
            .iter()
            .any(|v| !text(&v["target"]).is_empty());
    let notes=match t.record(){
        Ok(Some(record))=>{
            if let Some(step)=t.link(&record["env"],true).await{out["device_link"]=step}
            t.refresh(&record,false,expected,approve).await
        }
        Ok(None)=>vec![],
        Err(_)=>vec!["proxied copies on this box: could not be rebuilt, so some may keep their old device name or id".into()]
    };
    if !notes.is_empty() {
        let mut kept = rows(&out["kept_from_previous_deployment"]).to_vec();
        kept.extend(notes.into_iter().map(Value::String));
        out["kept_from_previous_deployment"] = Value::Array(kept);
    }
    Ok(Json(out).into_response())
}
