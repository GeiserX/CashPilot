//! CI filter for a closed, synthetic Desktop database. Never opens a caller's path.
use cashpilot_store_desktop::{DATABASE_NAME, migrate};
use std::io::{self, Read, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(DATABASE_NAME);
    let mut bytes = Vec::new();
    io::stdin().read_to_end(&mut bytes)?;
    if !bytes.starts_with(b"SQLite format 3\0") {
        return Err("expected a closed SQLite fixture on stdin".into());
    }
    std::fs::write(&path, bytes)?;
    eprintln!("Rust SQLite {}", rusqlite::version());
    migrate(&path)?;
    for suffix in ["-wal", "-journal"] {
        if dir
            .path()
            .join(format!("{DATABASE_NAME}{suffix}"))
            .try_exists()?
        {
            return Err("unexpected journal after Rust migration closed".into());
        }
    }
    io::stdout().lock().write_all(&std::fs::read(path)?)?;
    Ok(())
}
