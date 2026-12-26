//! The stored proxies and their copies. All read/modify/write sequences run under
//! SQLite's writer lock, including duplicate detection for bulk adds.
use crate::{
    bindings::{LastCount, Logins, ProxyBindings, Values, uncapped},
    import::{Paste, ProxyImportAdded, ProxyImportResult},
    ledger::*,
};
use cashpilot_desktop_app::{HeldSlug, decrypt_field, encrypt_field};
use cashpilot_desktop_native::i18n::ts;
use cashpilot_desktop_runtime::crypto::{EncryptedColumn, MasterKey};
use cashpilot_store_desktop::{Error, Result};
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};

pub(crate) const MISSING: &str = "no such proxy";
pub(crate) type Row = (i64, Definition, State);
pub(crate) struct CopyRecord {
    pub id: i64,
    pub slug: String,
    pub capped: bool,
    pub owner: bool,
    pub tripped: bool,
    pub acknowledged: Vec<String>,
}

pub(crate) fn err(e: impl ToString) -> Error {
    Error::Io(std::io::Error::other(e.to_string()))
}
fn json<T: serde::Serialize>(data: &T) -> Result<String> {
    serde_json::to_string(data).map_err(err)
}

pub(crate) struct Db<'a> {
    conn: &'a Connection,
    key: &'a MasterKey,
}
impl Db<'_> {
    fn definition(&self, id: i64, value: &str) -> Result<Definition> {
        let raw = decrypt_field(self.key, EncryptedColumn::ProxiesValue, value).map_err(err)?;
        // Never format serde's offending value into a binding error.
        serde_json::from_slice(&raw).map_err(|_| err(format!("proxy {id}: unreadable definition")))
    }
    fn decode(&self, id: i64, value: String, state: String) -> Result<Row> {
        let def = self.definition(id, &value)?;
        let state = if state.is_empty() {
            State::default()
        } else {
            serde_json::from_str(&state)
                .map_err(|_| err(format!("proxy {id}: unreadable state")))?
        };
        Ok((id, def, state))
    }
    fn encrypt(&self, d: &Definition) -> Result<String> {
        if d.cap_gb.is_some_and(|n| n.is_nan()) {
            return Err(err("json: unsupported value: NaN"));
        }
        encrypt_field(self.key, EncryptedColumn::ProxiesValue, json(d)?.as_bytes()).map_err(err)
    }
    pub fn ids(&self) -> Result<Vec<i64>> {
        let mut stmt = self.conn.prepare("SELECT id FROM proxies ORDER BY id")?;
        Ok(stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn all(&self) -> Result<Vec<Row>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id,value,state FROM proxies ORDER BY id")?;
        let mut rows = stmt.query([])?;
        let mut out = vec![];
        while let Some(r) = rows.next()? {
            out.push(self.decode(r.get(0)?, r.get(1)?, r.get(2)?)?)
        }
        Ok(out)
    }
    /// Every proxy that can be read. One that cannot says nothing about the others.
    pub fn readable(&self) -> Result<Vec<Row>> {
        let row = |id| self.load(id).ok().map(|(d, s)| (id, d, s));
        Ok(self.ids()?.into_iter().filter_map(row).collect())
    }
    /// The connection of every proxy with its ID and revision, whose logins a text must not
    /// show. Or why that is not every login that can be in it: one cannot be read, or a copy
    /// can still run with the connection from before an edit.
    pub fn connections(&self) -> Result<Logins> {
        let records = self.records(0)?;
        let mut stmt = self
            .conn
            .prepare("SELECT id,value,state FROM proxies ORDER BY id")?;
        let mut rows = stmt.query([])?;
        let mut out = vec![];
        while let Some(r) = rows.next()? {
            let id = r.get(0)?;
            let value = r.get::<_, String>(1).ok();
            let Some(d) = value.and_then(|v| self.definition(id, &v).ok()) else {
                return Ok(Err(format!("proxy {id} cannot be read")));
            };
            // Its login is known without its state, but not what its copies run with.
            let state = r.get::<_, String>(2).unwrap_or_default();
            let s = serde_json::from_str::<State>(&state).unwrap_or_default();
            let copies = records.iter().filter(|c| c.id == id).map(|c| &c.slug);
            let current = |slug: &String| {
                let given = s.tunnels.get(slug).map(|t| t.revision);
                given == Some(s.revision)
            };
            if let Some(slug) = copies.chain(s.tunnels.keys()).find(|c| !current(c)) {
                return Ok(Err(format!(
                    "{slug} is not known to have been started since the last edit of proxy {id}"
                )));
            }
            out.push((id, s.revision, d));
        }
        Ok(Ok(out))
    }
    pub fn load(&self, id: i64) -> Result<(Definition, State)> {
        let (v, s) = self
            .conn
            .query_row("SELECT value,state FROM proxies WHERE id=?", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?
            .ok_or_else(|| err(MISSING))?;
        self.decode(id, v, s).map(|(_, d, s)| (d, s))
    }
    fn insert(&self, d: &Definition, today: Date) -> Result<i64> {
        let state = if d.reset_day.unwrap_or(0) > 0 {
            json(&reset_state(&State::default(), today))?
        } else {
            "{}".into()
        };
        self.conn.execute(
            "INSERT INTO proxies(value,state,created_at,updated_at) VALUES(?,?,datetime('now'),datetime('now'))",
            params![self.encrypt(d)?,state],
        )?;
        Ok(self.conn.last_insert_rowid())
    }
    pub fn save(&self, id: i64, values: &Values, today: Date) -> Result<(i64, bool)> {
        if id == 0 {
            let d = clean(values, None).map_err(err)?;
            return Ok((self.insert(&d, today)?, false));
        }
        let (old, s) = self.load(id)?;
        let d = clean(values, Some(&old)).map_err(err)?;
        let (mut next, release) = cap_change(&old, &d, &s, today);
        if threshold_bytes(&d).is_none() {
            next.no_counters.clear()
        }
        if !d.same_connection(&old) {
            forget_connection(&mut next);
        }
        self.conn.execute(
            "UPDATE proxies SET value=?,state=?,updated_at=datetime('now') WHERE id=?",
            params![self.encrypt(&d)?, json(&next)?, id],
        )?;
        Ok((id, release))
    }
    pub fn save_state(&self, id: i64, s: &State) -> Result<()> {
        if self.conn.execute(
            "UPDATE proxies SET state=?,updated_at=datetime('now') WHERE id=?",
            params![json(s)?, id],
        )? == 0
        {
            return Err(err(MISSING));
        }
        Ok(())
    }
    /// Fold in what a tunnel had moved, and say whether that reached the limit.
    pub fn count(&self, id: i64, last: &LastCount, now: i64) -> Result<bool> {
        let (d, mut s) = self.load(id)?;
        // No pass can have begun the new period yet, and the reset would drop this use.
        let today = Date::from_unix(now);
        if reset_due(&d, &s, today) {
            s = reset_state(&s, today)
        }
        let reading = std::slice::from_ref(&last.reading);
        let (next, crossed) = account(&s, &d, reading, &last.before, now);
        self.save_state(id, &next)?;
        Ok(crossed)
    }
    pub fn import(&self, paste: &Paste, today: Date, apply: bool) -> Result<ProxyImportResult> {
        let stored = self
            .all()?
            .into_iter()
            .map(|(id, d, _)| (id, d))
            .collect::<Vec<_>>();
        let (mut out, ready) = paste.prepare(&stored);
        if apply {
            for (line, d) in ready {
                out.added.push(ProxyImportAdded {
                    line,
                    id: self.insert(&d, today)?,
                });
            }
            out.counts.added = out.added.len();
        }
        Ok(out)
    }
    pub fn delete(&self, id: i64) -> Result<()> {
        // One that cannot be read can be deleted too.
        if !self.ids()?.contains(&id) {
            return Err(err(MISSING));
        }
        let deleted=self.conn.execute(
            "DELETE FROM proxies WHERE id=?1 AND NOT EXISTS (SELECT 1 FROM proxied_copies WHERE proxy_id=?1)",
            [id],
        )?;
        if deleted == 0 {
            return Err(err(ts("go.services.proxy.removeCopiesFirst", &[])));
        }
        Ok(())
    }
    pub fn records(&self, id: i64) -> Result<Vec<CopyRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT proxy_id,slug,stopped_by_cap,stopped_by_owner,tripped,acknowledged \
             FROM proxied_copies WHERE ?1=0 OR proxy_id=?1 ORDER BY proxy_id,slug",
        )?;
        Ok(stmt
            .query_map([id], |r| {
                Ok(CopyRecord {
                    id: r.get(0)?,
                    slug: r.get(1)?,
                    capped: r.get(2)?,
                    owner: r.get(3)?,
                    tripped: r.get(4)?,
                    // Unreadable is not agreed to, and keeps no other copy from its turn.
                    acknowledged: r
                        .get::<_, String>(5)
                        .unwrap_or_default()
                        .split(',')
                        .filter(|x| !x.is_empty())
                        .map(str::to_owned)
                        .collect(),
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
    /// Record a copy before it exists, and say whether it was recorded already. A record
    /// that is there stays as it is until `deployed`: the deploy can still fail.
    pub fn reserve(&self, h: &HeldSlug, id: i64, needs: &[String]) -> Result<bool> {
        h.verify(h.slug()).map_err(err)?;
        let had = self.records(id)?.iter().any(|c| c.slug == h.slug());
        let added = self.conn.execute(
            "INSERT INTO proxied_copies(proxy_id,slug,created_at,acknowledged) \
             SELECT ?1,?2,datetime('now'),?3 WHERE EXISTS (SELECT 1 FROM proxies WHERE id=?1) \
             ON CONFLICT(proxy_id,slug) DO NOTHING",
            params![id, h.slug(), needs.join(",")],
        )?;
        if added == 0 && !had {
            return Err(err(MISSING));
        }
        Ok(had)
    }
    /// A deploy or a start of the copy begins: until `installed`, nothing says which tunnel
    /// it has. The connection to give it, and its revision. A copy that is `new` has never
    /// been given another one. This always writes the state: where the use of a proxy cannot
    /// be saved, nothing of it starts.
    pub fn starting(&self, h: &HeldSlug, id: i64, new: bool) -> Result<(Definition, u64)> {
        h.verify(h.slug()).map_err(err)?;
        let (d, mut s) = self.load(id)?;
        uncapped(&s).map_err(err)?;
        s.forget_tunnel(h.slug());
        if new {
            let given = Tunnel {
                id: String::new(),
                revision: s.revision,
            };
            s.tunnels.insert(h.slug().into(), given);
        }
        self.save_state(id, &s)?;
        Ok((d, s.revision))
    }
    /// The copy is about to be removed, or is `gone`: nothing is an exit of its tunnel any
    /// more. A state that cannot be read shows none anyway, and does not keep the copy.
    pub fn forget(&self, h: &HeldSlug, id: i64, gone: bool) -> Result<()> {
        self.edit_state(h, id, |s, slug| {
            if gone {
                s.tunnels.remove(slug).is_some()
                    | s.stops_until.remove(slug).is_some()
                    | s.no_counters.remove(slug)
            } else {
                s.forget_tunnel(slug)
            }
        })
    }
    /// Change a state if it can be read, and save it if `f` says so.
    fn edit_state(
        &self,
        h: &HeldSlug,
        id: i64,
        f: impl FnOnce(&mut State, &str) -> bool,
    ) -> Result<()> {
        h.verify(h.slug()).map_err(err)?;
        let sql = "SELECT state FROM proxies WHERE id=?";
        let state = self
            .conn
            .query_row(sql, [id], |r| Ok(r.get::<_, String>(0).ok()))
            .optional()?
            .flatten();
        let Some(mut s) = state.and_then(|s| serde_json::from_str::<State>(&s).ok()) else {
            return Ok(());
        };
        if f(&mut s, h.slug()) {
            self.save_state(id, &s)?
        }
        Ok(())
    }
    pub fn installed(&self, h: &HeldSlug, id: i64, tunnel: Tunnel) -> Result<()> {
        h.verify(h.slug()).map_err(err)?;
        let mut s = self.load(id)?.1;
        s.tunnels.insert(h.slug().into(), tunnel);
        self.save_state(id, &s)
    }
    /// A copy of a capped proxy is about to be stopped, and the stop can take effect until
    /// `until`. One that is `live` comes back when the cap is lifted, unless its owner or
    /// its watchdog stopped it. None when the cap is lifted already, or whether the copy was
    /// marked now, and until when an earlier stop can take effect.
    pub fn ask_stop(
        &self,
        h: &HeldSlug,
        id: i64,
        live: bool,
        until: i64,
    ) -> Result<Option<(bool, Option<i64>)>> {
        h.verify(h.slug()).map_err(err)?;
        let mut s = self.load(id)?.1;
        if s.capped_at.is_empty() {
            return Ok(None);
        }
        let earlier = s.stops_until.get(h.slug()).copied();
        let until = earlier.map_or(until, |t| until.max(t));
        s.stops_until.insert(h.slug().into(), until);
        self.save_state(id, &s)?;
        let marked = live
            && self.conn.execute(
                "UPDATE proxied_copies SET stopped_by_cap=1 WHERE proxy_id=? AND slug=? \
                 AND stopped_by_cap=0 AND stopped_by_owner=0 AND tripped=0",
                params![id, h.slug()],
            )? == 1;
        Ok(Some((marked, earlier)))
    }
    /// What `ask_stop` would have written for a pair that was live, had it been possible.
    /// Without `until` that stop has its answer.
    pub fn owe_start(&self, h: &HeldSlug, id: i64, until: Option<i64>) -> Result<()> {
        self.mark(h, id, Mark::Cap)?;
        let Some(until) = until else { return Ok(()) };
        let mut s = self.load(id)?.1;
        let end = s.stops_until.entry(h.slug().into()).or_default();
        *end = until.max(*end);
        self.save_state(id, &s)
    }
    /// The stop has its answer. Only an earlier one without can still take effect.
    pub fn stop_answered(&self, h: &HeldSlug, id: i64, earlier: Option<i64>) -> Result<()> {
        h.verify(h.slug()).map_err(err)?;
        let mut s = self.load(id)?.1;
        s.stops_until.remove(h.slug());
        s.stops_until.extend(earlier.map(|t| (h.slug().into(), t)));
        self.save_state(id, &s)
    }
    /// The pair runs, as seen or started at `now`: when that was asked for, since the answer
    /// can come after a stop that ended the pair again. While an earlier stop can still end it,
    /// it stays marked, so that a later pass brings it back.
    pub fn released(&self, h: &HeldSlug, id: i64, change: Mark, now: i64) -> Result<()> {
        self.mark(h, id, change)?;
        let mut s = self.load(id)?.1;
        match s.stops_until.get(h.slug()) {
            Some(until) if *until > now => self.mark(h, id, Mark::Cap),
            Some(_) => {
                s.stops_until.remove(h.slug());
                self.save_state(id, &s)
            }
            None => Ok(()),
        }
    }
    /// The new copy runs: what stopped the one before it no longer holds.
    pub fn deployed(&self, h: &HeldSlug, id: i64, needs: &[String]) -> Result<()> {
        self.mark(h, id, Mark::Clear)?;
        // They were asked for the pair before.
        self.stop_answered(h, id, None)?;
        self.conn.execute(
            "UPDATE proxied_copies SET acknowledged=? WHERE proxy_id=? AND slug=?",
            params![needs.join(","), id, h.slug()],
        )?;
        Ok(())
    }
    pub fn mark(&self, h: &HeldSlug, id: i64, change: Mark) -> Result<()> {
        h.verify(h.slug()).map_err(err)?;
        if matches!(change, Mark::Owner | Mark::Trip | Mark::Clear) {
            // Its new reason, or none. A state that cannot be read keeps nobody from stopping
            // a copy, but what is started again must not be stopped for the old reason.
            let gone = self.edit_state(h, id, |s, slug| s.no_counters.remove(slug));
            if matches!(change, Mark::Clear) {
                gone?
            }
        }
        // The owner and the watchdog win over the cap, whichever comes first.
        let sql = match change {
            Mark::Owner => "UPDATE proxied_copies SET stopped_by_owner=1,stopped_by_cap=0",
            Mark::Cap => {
                "UPDATE proxied_copies SET stopped_by_cap=(stopped_by_owner=0 AND tripped=0)"
            }
            Mark::Uncap => "UPDATE proxied_copies SET stopped_by_cap=0",
            Mark::Trip => "UPDATE proxied_copies SET tripped=1,stopped_by_cap=0",
            Mark::Clear => {
                "UPDATE proxied_copies SET stopped_by_owner=0,stopped_by_cap=0,tripped=0"
            }
            Mark::Remove => {
                self.forget(h, id, true)?;
                "DELETE FROM proxied_copies"
            }
        };
        self.conn.execute(
            &format!("{sql} WHERE proxy_id=? AND slug=?"),
            params![id, h.slug()],
        )?;
        Ok(())
    }
    pub fn clear_removed(&self, slug: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM removed_services WHERE slug=?", [slug])?;
        Ok(())
    }
}

/// The store itself waits for one that is busy and tries again, so that has had its tries.
pub(crate) fn was_busy(e: &Error) -> bool {
    matches!(e, Error::Sqlite(e) if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy))
}

#[derive(Clone, Copy)]
pub(crate) enum Mark {
    Owner,
    Cap,
    Uncap,
    Trip,
    Clear,
    Remove,
}

impl ProxyBindings {
    pub(crate) fn read<T>(
        &self,
        f: impl FnOnce(Db<'_>) -> Result<T>,
    ) -> std::result::Result<T, String> {
        self.app
            .with_store_and_key(|store, key| {
                f(Db {
                    conn: store.connection(),
                    key,
                })
            })?
            .map_err(|e| e.to_string())
    }
    pub(crate) fn write<T>(
        &self,
        mut f: impl FnMut(Db<'_>) -> Result<T>,
    ) -> std::result::Result<T, String> {
        self.app
            .with_store_and_key_mut(|store, key| store.write(|tx| f(Db { conn: tx, key })))?
            .map_err(|e| e.to_string())
    }
    /// [`Self::write`] with one second try at once, so that one short failure is none.
    pub(crate) fn write_twice<T>(
        &self,
        mut f: impl FnMut(Db<'_>) -> Result<T>,
    ) -> std::result::Result<T, String> {
        let mut once = || {
            #[cfg(test)]
            self.seam("write");
            self.app
                .with_store_and_key_mut(|store, key| store.write(|tx| f(Db { conn: tx, key })))
        };
        match once()? {
            Err(e) if !was_busy(&e) => once()?,
            done => done,
        }
        .map_err(|e| e.to_string())
    }
    pub(crate) fn mark(
        &self,
        h: &HeldSlug,
        id: i64,
        mark: Mark,
    ) -> std::result::Result<(), String> {
        self.write(|db| db.mark(h, id, mark))
    }
}
