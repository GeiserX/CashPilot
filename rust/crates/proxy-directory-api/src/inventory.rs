use super::model::*;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

impl Proxy {
    pub(crate) fn view(&self) -> Value {
        let d = &self.settings;
        let copies: Vec<_> = self
            .copies
            .values()
            .map(|c| {
                json!({
                    "worker_id":c.worker_id,"slug":c.slug,"stopped_by_cap":c.stopped_by_cap,
                    "removing":c.removing,"acknowledged":c.acknowledged
                })
            })
            .collect();
        json!({
            "id":self.id,"name":d.name,"kind":d.kind,"rotating":d.rotating,
            "host":d.label.as_deref().unwrap_or_default(),"port":0,"exit_node":"","login_server":"",
            "wg":if d.kind=="wireguard"{json!({})}else{Value::Null},
            "secrets":{"username":false,"password":false,"auth_key":false,"wg_config":false},
            "cap":{"enabled":d.cap_bytes.is_some(),"cap_bytes":d.cap_bytes,"threshold_pct":d.threshold_pct,
                "reset_day":d.reset_day,"used_bytes":self.used_bytes,"period_start":self.period_start,
                "capped_at":self.capped_at,"cap_reason":self.cap_reason()},
            "last_exit_ip":self.last_exit,"last_country":self.last_country,
            "last_checked_at":self.last_checked_at,"last_test":self.last_test,"copies":copies
        })
    }
}

impl Observations {
    fn lines(&self, exit: &Label) -> Vec<Value> {
        self.workers
            .iter()
            .filter(|w| w.line.as_ref() == Some(exit))
            .map(|w| json!({"worker_id":w.id,"worker_name":w.name}))
            .collect()
    }

    pub(crate) fn sources(
        &self,
        slug: &Label,
        exit: &Label,
        exclude: Option<(i64, i64)>,
    ) -> Vec<Value> {
        let mut sources = Vec::new();
        for w in &self.workers {
            if w.line.as_ref() == Some(exit) && w.direct.contains(slug) {
                sources.push(json!({"worker_id":w.id,"worker_name":w.name,"proxy_id":null}));
            }
            for e in &w.entries {
                if e.running
                    && &e.slug == slug
                    && e.exit.as_ref() == Some(exit)
                    && exclude != Some((w.id, e.proxy_id))
                {
                    sources
                        .push(json!({"worker_id":w.id,"worker_name":w.name,"proxy_id":e.proxy_id}));
                }
            }
        }
        sources
    }
}

impl Directory {
    pub fn inventory(&self, obs: &Observations) -> Value {
        let mut proxies = Vec::with_capacity(self.rows.len());
        for row in self.rows.values() {
            let mut view = row.view();
            let same = row
                .last_exit
                .as_ref()
                .filter(|_| !row.settings.rotating)
                .map(|exit| obs.lines(exit))
                .unwrap_or_default();
            view["same_as_lines"] = json!(same);
            view["ip_score"] = Value::Null;
            view["ip_quality"] = json!({
                "ip_type":"unknown","quality":"caution","is_residential":null,
                "is_hosting":false,"is_proxy":false,"source":"fallback","checked":false
            });
            proxies.push(view);
        }
        let mut boxes = json!({});
        let mut groups: BTreeMap<&Label, Vec<(&Worker, &Entry)>> = BTreeMap::new();
        let mut rotating = Vec::new();
        let mut unknown = Vec::new();
        let member = |w: &Worker, e: &Entry| json!({"worker_id":w.id,"worker_name":w.name,"slug":e.slug,"proxy_id":e.proxy_id});
        for w in &obs.workers {
            boxes[w.id.to_string()] = json!(w.line);
            for e in w.entries.iter().filter(|e| e.running) {
                if self
                    .rows
                    .get(&e.proxy_id)
                    .is_some_and(|r| r.settings.rotating)
                {
                    rotating.push(member(w, e));
                } else if let Some(exit) = &e.exit {
                    groups.entry(exit).or_default().push((w, e));
                } else {
                    unknown.push(member(w, e));
                }
            }
        }
        let mut groups: Vec<_> = groups.into_iter().collect();
        groups.sort_by_key(|(_, rows)| std::cmp::Reverse(rows.len()));
        let mut exits = Vec::new();
        for (exit, rows) in groups {
            let members: Vec<_> = rows.iter().map(|(w, e)| member(w, e)).collect();
            let mut clashes = Vec::new();
            for slug in rows.iter().map(|(_, e)| &e.slug).collect::<BTreeSet<_>>() {
                let sources = obs.sources(slug, exit, None);
                if sources.len() > 1 {
                    clashes.push(json!({"slug":slug,"sources":sources}));
                }
            }
            exits.push(
                json!({"exit_ip":exit,"known":true,"members":members,"shared":members.len()>1,
                "lines":obs.lines(exit),"clashes":clashes}),
            );
        }
        if !rotating.is_empty() {
            exits.push(json!({"exit_ip":null,"known":false,"rotating":true,"shared":false,"members":rotating}));
        }
        if !unknown.is_empty() {
            exits.push(json!({"exit_ip":null,"known":false,"shared":false,"members":unknown}));
        }
        json!({"proxies":proxies,"exits":exits,"box_ips":boxes})
    }
}
