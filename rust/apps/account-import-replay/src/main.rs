//! Apply one already confirmed worker's request to a disposable v22 copy.
#![forbid(unsafe_code)]

use cashpilot_account_transfer::receive;
use rusqlite::{Connection, OpenFlags};
use std::io::{self, Write};
use std::{env, error::Error};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let source = args.next().ok_or("expected confirmed worker")?;
    let now = args.next().ok_or("expected UTC Unix seconds")?.parse()?;
    let body = args.next().ok_or("expected JSON body")?;
    if !matches!(source.as_str(), "desktop" | "second") || args.next().is_some() {
        return Err("unexpected fixture arguments".into());
    }

    let mut db =
        Connection::open_with_flags("import-fixture.sqlite", OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let reply = receive(&mut db, &source, &["grass"], now, body.as_bytes())?;
    db.close().map_err(|(_, error)| error)?;
    io::stdout().lock().write_all(&reply)?;
    Ok(())
}
