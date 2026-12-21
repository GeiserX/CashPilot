//! Decode persisted documents without exposing their contents in errors.
//! An unreadable row cannot establish that a worker or credential is absent.
use cashpilot_store_server::ServerStore;
use serde_json::{Map, Value};

pub fn object(text: &str) -> rusqlite::Result<Value> {
    serde_json::from_str::<Map<String, Value>>(text)
        .map(Value::Object)
        .map_err(|_| rusqlite::Error::InvalidQuery)
}

pub fn array(text: &str) -> rusqlite::Result<Value> {
    serde_json::from_str::<Vec<Value>>(text)
        .map(Value::Array)
        .map_err(|_| rusqlite::Error::InvalidQuery)
}

pub fn encrypted_object(store: &ServerStore, text: &str) -> rusqlite::Result<Value> {
    let plain = store
        .fernet()
        .decrypt_value(text)
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    object(&plain)
}
