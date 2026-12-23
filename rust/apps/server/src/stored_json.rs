//! Decode one persisted document. Callers read SQL columns with `?` first:
//! an absent document can be tolerated where a failed query cannot.
use cashpilot_store_server::ServerStore;
use serde_json::{Map, Value};

pub fn object(text: &str) -> Option<Value> {
    serde_json::from_str::<Map<String, Value>>(text)
        .ok()
        .map(Value::Object)
}

pub fn array(text: &str) -> Option<Value> {
    serde_json::from_str::<Vec<Value>>(text)
        .ok()
        .map(Value::Array)
}

pub fn encrypted_object(store: &ServerStore, text: &str) -> Option<Value> {
    object(&store.fernet().decrypt_value(text).ok()?)
}
