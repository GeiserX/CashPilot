//! Run one offline upgrade on the differential driver's private SQLite backup.
#![forbid(unsafe_code)]

use rusqlite::{Connection, OpenFlags};
use std::{env, path::Path};

fn main() -> Result<(), &'static str> {
    let work = env::current_dir().map_err(|_| "missing working directory")?;
    let root = work.parent().ok_or("missing fixture root")?;
    if env::args_os().len() != 1
        || root.parent() != Some(Path::new("/tmp"))
        || !root
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("cashpilot-account-upgrade-"))
        || work != root.join("rust")
    {
        return Err("expected a private account upgrade fixture");
    }

    let path = work.join("cashpilot.db");
    if path.is_symlink() || !path.is_file() {
        return Err("missing synthetic backup");
    }
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|_| "cannot open synthetic backup")?;
    cashpilot_account_schema::upgrade(&mut db).map_err(|_| "account upgrade failed")?;
    db.close().map_err(|_| "cannot close synthetic backup")
}
