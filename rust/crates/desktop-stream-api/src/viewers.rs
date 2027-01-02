use cashpilot_desktop_instances::InstanceId;
use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::watch;

pub(crate) const TICKET_LIFE: Duration = Duration::from_secs(30);
/// Unused tickets one person can hold. The oldest goes first.
const MAX_TICKETS: usize = 8;

type Hash = [u8; 32];

fn hash(text: &str) -> Hash {
    let mut out = [0; 32];
    out.copy_from_slice(digest(&SHA256, text.as_bytes()).as_ref());
    out
}

/// Who watches what. A ticket and an open viewer hold the same facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Grant {
    pub uid: i64,
    session: Hash,
    pub worker_id: i64,
    pub id: InstanceId,
}

impl Grant {
    pub fn new(uid: i64, session_token: &str, worker_id: i64, id: InstanceId) -> Self {
        Self {
            uid,
            session: hash(session_token),
            worker_id,
            id,
        }
    }
}

#[derive(Default)]
struct Inner {
    /// By the ticket's hash, so the memory holds no ticket that still works.
    tickets: HashMap<Hash, (Grant, Instant)>,
    open: HashMap<u64, (Grant, watch::Sender<bool>)>,
    next: u64,
}

/// Every ticket and every open viewer of this server.
#[derive(Clone, Default)]
pub struct Viewers(Arc<Mutex<Inner>>);

impl Viewers {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Call on logout, with the session cookie's value.
    pub fn close_session(&self, session_token: &str) {
        let session = hash(session_token);
        self.close(|grant| grant.session == session);
    }

    /// Call when someone's role or password changes, or their account goes.
    pub fn close_user(&self, uid: i64) {
        self.close(|grant| grant.uid == uid);
    }

    /// Call when a worker is removed or its key changes.
    pub fn close_worker(&self, worker_id: i64) {
        self.close(|grant| grant.worker_id == worker_id);
    }

    /// Call before a browser is stopped, updated or deleted.
    pub fn close_desktop(&self, worker_id: i64, id: &InstanceId) {
        self.close(|grant| grant.worker_id == worker_id && grant.id == *id);
    }

    /// Ends the viewers and burns the tickets that match.
    fn close(&self, matches: impl Fn(&Grant) -> bool) {
        let mut inner = self.lock();
        inner.tickets.retain(|_, (grant, _)| !matches(grant));
        for (grant, closed) in inner.open.values() {
            if matches(grant) {
                closed.send_replace(true);
            }
        }
    }

    pub(crate) fn mint(&self, grant: Grant, now: Instant) -> Option<String> {
        let mut raw = [0; 32];
        SystemRandom::new().fill(&mut raw).ok()?;
        let ticket = hex::encode(raw);
        let mut inner = self.lock();
        inner.tickets.retain(|_, (_, until)| *until > now);
        let mut mine: Vec<_> = inner
            .tickets
            .iter()
            .filter(|(_, (held, _))| held.uid == grant.uid)
            .map(|(key, (_, until))| (*until, *key))
            .collect();
        if mine.len() >= MAX_TICKETS {
            mine.sort_unstable();
            inner.tickets.remove(&mine[0].1);
        }
        inner
            .tickets
            .insert(hash(&ticket), (grant, now + TICKET_LIFE));
        Some(ticket)
    }

    /// Uses the ticket up, also when it does not fit. The viewer is open from the same moment,
    /// so a logout finds either the ticket or the viewer.
    pub(crate) fn redeem(&self, ticket: &str, grant: &Grant, now: Instant) -> Option<Viewer> {
        let mut inner = self.lock();
        let (held, until) = inner.tickets.remove(&hash(ticket))?;
        if held != *grant || until <= now {
            return None;
        }
        let (sender, closed) = watch::channel(false);
        let key = inner.next;
        inner.next += 1;
        inner.open.insert(key, (held, sender));
        Some(Viewer {
            viewers: self.clone(),
            key,
            closed,
        })
    }
}

/// An open viewer. Dropping it takes it off the list.
pub(crate) struct Viewer {
    viewers: Viewers,
    key: u64,
    closed: watch::Receiver<bool>,
}

impl Viewer {
    pub async fn closed(&mut self) {
        // An error means the list is gone, which ends the viewer as well.
        let _ = self.closed.wait_for(|closed| *closed).await;
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.viewers.lock().open.remove(&self.key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(uid: i64, session: &str, worker: i64, id: &str) -> Grant {
        Grant::new(uid, session, worker, InstanceId::new(id).unwrap())
    }

    #[test]
    fn a_ticket_works_once_for_the_same_person_session_worker_and_desktop() {
        let now = Instant::now();
        let mine = grant(1, "cookie", 7, "default");
        let viewers = Viewers::default();
        let mint = || viewers.mint(mine.clone(), now).unwrap();

        let ticket = mint();
        assert!(viewers.redeem(&ticket, &mine, now).is_some());
        assert!(viewers.redeem(&ticket, &mine, now).is_none(), "used twice");

        for other in [
            grant(2, "cookie", 7, "default"),
            grant(1, "another", 7, "default"),
            grant(1, "cookie", 8, "default"),
            grant(1, "cookie", 7, "second"),
        ] {
            let ticket = mint();
            assert!(viewers.redeem(&ticket, &other, now).is_none(), "{other:?}");
            assert!(
                viewers.redeem(&ticket, &mine, now).is_none(),
                "a wrong try burns it"
            );
        }
        assert!(
            viewers.redeem(&mint(), &mine, now + TICKET_LIFE).is_none(),
            "too old"
        );
        assert!(viewers.redeem("", &mine, now).is_none());
    }

    #[tokio::test]
    async fn closing_ends_the_viewer_and_burns_the_ticket() {
        type Close = fn(&Viewers);
        let closers: [(&str, Close); 4] = [
            ("session", |v| v.close_session("cookie")),
            ("user", |v| v.close_user(1)),
            ("worker", |v| v.close_worker(7)),
            ("desktop", |v| {
                v.close_desktop(7, &InstanceId::new("default").unwrap())
            }),
        ];
        let now = Instant::now();
        let mine = grant(1, "cookie", 7, "default");
        let other = grant(2, "another", 8, "second");
        for (name, close) in closers {
            let viewers = Viewers::default();
            let open = |g: &Grant| {
                let ticket = viewers.mint(g.clone(), now).unwrap();
                viewers.redeem(&ticket, g, now).unwrap()
            };
            let (mut watching, stays) = (open(&mine), open(&other));
            let ticket = viewers.mint(mine.clone(), now).unwrap();
            close(&viewers);
            tokio::time::timeout(Duration::from_secs(1), watching.closed())
                .await
                .unwrap_or_else(|_| panic!("{name} left the viewer open"));
            assert!(viewers.redeem(&ticket, &mine, now).is_none(), "{name}");
            assert!(!*stays.closed.borrow(), "{name} closed somebody else");
            drop((watching, stays));
            assert!(viewers.lock().open.is_empty());
        }
    }

    #[test]
    fn unused_tickets_do_not_pile_up() {
        let now = Instant::now();
        let viewers = Viewers::default();
        for n in 0..50 {
            viewers.mint(grant(1, "cookie", n, "default"), now).unwrap();
        }
        assert_eq!(viewers.lock().tickets.len(), MAX_TICKETS);
        viewers
            .mint(grant(2, "c", 1, "default"), now + TICKET_LIFE)
            .unwrap();
        assert_eq!(viewers.lock().tickets.len(), 1);
    }
}
