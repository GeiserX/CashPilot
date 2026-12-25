//! How the fleet code uses the app's database.
//!
//! The hub, the commands and the background jobs run beside the window and beside the
//! retention purge. So nobody here keeps a connection: each step takes the database for one
//! closure, never across a network call, and every change goes through the store's own write
//! path, which waits for a purge and for another process.

use cashpilot_desktop_app::DesktopApp;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::sync::Mutex;

/// One step on the connection. A write step can run more than once, so it has no effect
/// outside the database.
pub type DbStep<'a> = &'a mut dyn FnMut(&Connection) -> Result<(), String>;

/// The database of the fleet code. The app is [`DesktopApp`]; a plain connection serves
/// tests.
pub trait FleetDb {
    /// Run `step` for reading.
    fn read_step(&self, step: DbStep<'_>) -> Result<(), String>;
    /// Run `step` in one write transaction. An error undoes everything it wrote.
    fn write_step(&self, step: DbStep<'_>) -> Result<(), String>;
}

impl FleetDb for DesktopApp {
    fn read_step(&self, step: DbStep<'_>) -> Result<(), String> {
        self.with_store(|store| step(store.connection()))?
    }

    fn write_step(&self, step: DbStep<'_>) -> Result<(), String> {
        let mut failed = None;
        let written = self.with_store_mut(|store| {
            store.write(|tx| {
                failed = step(tx).err();
                match &failed {
                    // Only undoes the transaction. The caller gets the step's own text.
                    Some(why) => Err(cashpilot_store_desktop::Error::Unsupported(why.clone())),
                    None => Ok(()),
                }
            })
        })?;
        match failed {
            Some(why) => Err(why),
            None => written.map_err(|e| e.to_string()),
        }
    }
}

impl FleetDb for Connection {
    fn read_step(&self, step: DbStep<'_>) -> Result<(), String> {
        step(self)
    }

    fn write_step(&self, step: DbStep<'_>) -> Result<(), String> {
        in_transaction(self, |c| step(c))
    }
}

impl FleetDb for Mutex<Connection> {
    fn read_step(&self, step: DbStep<'_>) -> Result<(), String> {
        self.lock()
            .unwrap_or_else(|e| e.into_inner())
            .read_step(step)
    }

    fn write_step(&self, step: DbStep<'_>) -> Result<(), String> {
        self.lock()
            .unwrap_or_else(|e| e.into_inner())
            .write_step(step)
    }
}

/// [`FleetDb::read_step`] with a result.
pub fn read<T>(
    db: &(impl FleetDb + ?Sized),
    mut op: impl FnMut(&Connection) -> Result<T, String>,
) -> Result<T, String> {
    let mut out = None;
    db.read_step(&mut |c| {
        out = Some(op(c)?);
        Ok(())
    })?;
    out.ok_or_else(|| "the database step did not run".to_owned())
}

/// [`FleetDb::write_step`] with a result.
pub fn write<T>(
    db: &(impl FleetDb + ?Sized),
    mut op: impl FnMut(&Connection) -> Result<T, String>,
) -> Result<T, String> {
    let mut out = None;
    db.write_step(&mut |c| {
        out = Some(op(c)?);
        Ok(())
    })?;
    out.ok_or_else(|| "the database step did not run".to_owned())
}

/// Run `op` in the transaction that `conn` is in, else in one of its own.
pub(crate) fn in_transaction<T>(
    conn: &Connection,
    op: impl FnOnce(&Connection) -> Result<T, String>,
) -> Result<T, String> {
    if !conn.is_autocommit() {
        return op(conn);
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|e| format!("begin: {e}"))?;
    let out = op(&tx)?;
    tx.commit().map_err(|e| format!("commit: {e}"))?;
    Ok(out)
}
