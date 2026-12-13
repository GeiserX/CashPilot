//! Deployment and service validation errors never echo rejected input or context.
use super::{Error, error, integer};
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::collections::HashMap;

const INT_PARSING: &str = "Input should be a valid integer, unable to parse string as an integer";

#[derive(Default)]
pub(super) struct Validation(Vec<Value>);

impl Validation {
    fn push(&mut self, location: Value, kind: &str, message: &str) {
        self.0
            .push(json!({"type":kind,"loc":location,"msg":message}));
    }

    pub(super) fn invalid(location: Value, kind: &str, message: &str) -> Error {
        let mut errors = Self::default();
        errors.push(location, kind, message);
        error(StatusCode::UNPROCESSABLE_ENTITY, errors.0)
    }

    pub(super) fn finish(self) -> Result<(), Error> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(error(StatusCode::UNPROCESSABLE_ENTITY, self.0))
        }
    }

    pub(super) fn number(&mut self, query: &HashMap<String, String>, key: &str) -> Option<i64> {
        match query.get(key)?.trim().parse() {
            Ok(number) => Some(number),
            Err(_) => {
                self.push(json!(["query", key]), "int_parsing", INT_PARSING);
                None
            }
        }
    }

    fn string(&mut self, location: Value) {
        self.push(location, "string_type", "Input should be a valid string");
    }

    fn mapping(&mut self, field: &str, value: &Value) {
        let Some(entries) = value.as_object() else {
            self.push(
                json!(["body", field]),
                "dict_type",
                "Input should be a valid dictionary",
            );
            return;
        };
        for (key, item) in entries {
            if !item.is_string() {
                // Environment keys are private. Container target names remain visible.
                let label = if field == "env" {
                    "<environment key>"
                } else {
                    key.as_str()
                };
                self.string(json!(["body", field, label]));
            }
        }
    }

    fn acknowledgements(&mut self, value: &Value) {
        let Some(items) = value.as_array() else {
            self.push(
                json!(["body", "route_acknowledged"]),
                "list_type",
                "Input should be a valid list",
            );
            return;
        };
        for (index, item) in items.iter().enumerate() {
            if !item.is_string() {
                self.string(json!(["body", "route_acknowledged", index]));
            }
        }
    }

    pub(super) fn deploy(&mut self, raw: &mut Value) {
        if raw.is_null() {
            self.push(json!(["body"]), "missing", "Field required");
            return;
        }
        if !raw.is_object() {
            self.push(
                json!(["body"]),
                "model_attributes_type",
                "Input should be a valid dictionary or object to extract fields from",
            );
            return;
        }

        // Report all failures in DeployRequest declaration order, independent of JSON order.
        for field in [
            "env",
            "replace_existing",
            "expected_containers",
            "hostname",
            "instances",
            "image",
            "rename_devices",
            "route",
            "route_acknowledged",
            "allow_shared_identity",
        ] {
            let Some(value) = raw.get_mut(field) else {
                continue;
            };
            match field {
                "replace_existing" | "rename_devices" | "allow_shared_identity"
                    if !value.is_boolean() =>
                {
                    self.push(
                        json!(["body", field]),
                        "bool_type",
                        "Input should be a valid boolean",
                    );
                }
                _ if field != "env" && value.is_null() => (),
                "env" | "expected_containers" => self.mapping(field, value),
                "hostname" | "image" if !value.is_string() => self.string(json!(["body", field])),
                "instances" | "route" => {
                    // Pydantic's lax int takes an integral float (1.0 -> 1).
                    let float = value.as_f64().filter(|_| value.is_f64());
                    if let Some(n) = integer(value) {
                        *value = n.into();
                    } else if let Some(f) = float.filter(|f| f.fract() == 0.0) {
                        *value = (f as i64).into();
                    } else if float.is_some() {
                        self.push(
                            json!(["body", field]),
                            "int_from_float",
                            "Input should be a valid integer, got a number with a fractional part",
                        );
                    } else if value.is_string() {
                        self.push(json!(["body", field]), "int_parsing", INT_PARSING);
                    } else {
                        self.push(
                            json!(["body", field]),
                            "int_type",
                            "Input should be a valid integer",
                        );
                    }
                }
                "route_acknowledged" => self.acknowledgements(value),
                _ => (),
            }
        }
    }
}
