//! The API reference lists every request field the account handlers read, and the role names
//! they accept. `compat/http/openapi.json` is a file, so nothing else keeps it in step.

use std::collections::BTreeSet;

use serde_json::Value;

const HANDLERS: &str = include_str!("../src/users_routes.rs");
const REFERENCE: &str = include_str!("../../../compat/http/openapi.json");

/// The source of one function, up to the brace that closes it.
fn body_of(name: &str) -> &'static str {
    let start = HANDLERS
        .find(&format!("async fn {name}("))
        .unwrap_or_else(|| panic!("{name} is gone"));
    // Windows checks this file out with CRLF line ends, so the brace is the whole mark.
    let rest = &HANDLERS[start..];
    let end = rest.find("\n}").expect("the function ends");
    &rest[..end]
}

/// Every string literal that follows `before`.
fn literals_after(source: &str, before: &str) -> BTreeSet<String> {
    source
        .split(before)
        .skip(1)
        .map(|rest| rest.split('"').next().unwrap().to_owned())
        .collect()
}

fn fields_read(handler: &str) -> BTreeSet<String> {
    let body = body_of(handler);
    let mut fields = literals_after(body, ".str(\"");
    if body.contains("confirm_owner(") {
        fields.extend(literals_after(body_of("confirm_owner"), "name == \""));
    }
    fields
}

#[test]
fn the_reference_lists_every_field_the_account_calls_read() {
    let reference: Value = serde_json::from_str(REFERENCE).unwrap();
    let cases = [
        ("update_user_role", "/api/users/{user_id}", "patch", 2),
        (
            "admin_set_password",
            "/api/users/{user_id}/password",
            "post",
            2,
        ),
        ("change_own_password", "/api/users/me/password", "post", 2),
    ];
    for (handler, path, method, count) in cases {
        let read = fields_read(handler);
        assert_eq!(read.len(), count, "{handler} reads {read:?}");
        let schema = &reference["paths"][path][method]["requestBody"]["content"]["application/json"]
            ["schema"]["$ref"];
        let pointer = schema.as_str().unwrap().trim_start_matches('#');
        let properties = reference.pointer(pointer).unwrap()["properties"]
            .as_object()
            .unwrap();
        let listed: BTreeSet<String> = properties.keys().cloned().collect();
        assert_eq!(read, listed, "{method} {path}");
    }
}

#[test]
fn the_reference_lists_the_role_names_the_server_accepts() {
    let reference: Value = serde_json::from_str(REFERENCE).unwrap();
    let accepted = body_of("update_user_role")
        .split_once("matches!(role.as_str(), ")
        .unwrap()
        .1
        .split(')')
        .next()
        .unwrap();
    let accepted: Vec<&str> = accepted.split(" | ").map(|r| r.trim_matches('"')).collect();
    let listed =
        &reference["components"]["schemas"]["UserRoleUpdate"]["properties"]["role"]["enum"];
    assert_eq!(*listed, serde_json::json!(accepted));
}
