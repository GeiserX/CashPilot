//! Which hosts get the commands of a Secure VM, and for which address of this dashboard.
use super::live_helpers::call;
use super::*;

/// The answer to "show me the Secure VM commands of the first of these workers".
async fn vm_commands(workers: &[(&str, Value)], ui_url: &str) -> (StatusCode, Value) {
    let env = setup_server();
    for (n, (name, info)) in workers.iter().enumerate() {
        let id = insert_worker(&env.store, &format!("c{n}"), name, "", "online", None, "[]");
        env.store.with_connection(|c| {
            c.execute(
                "UPDATE workers SET system_info=? WHERE id=?",
                rusqlite::params![info.to_string(), id],
            )
            .unwrap()
        });
    }
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("ui_url", ui_url)
        .finish();
    let path = format!("/api/workers/1/secure-vm/commands?{query}");
    call(&env, Method::GET, &path, Value::Null).await
}

fn linux() -> Value {
    json!({"os": "Linux 6.12"})
}

fn vm_of(host: &str) -> Value {
    json!({"os": "Linux 6.12", "features": ["secure_vm"],
           "secure_vm": {"host": host, "fence": {"state": "ok", "checked_at": 1}}})
}

const UI: &str = "https://ui.example:8443";

#[tokio::test]
async fn only_a_host_with_a_name_of_its_own_gets_secure_vm_commands() {
    for (kind, info) in [
        (
            "a phone",
            json!({"os": "Android", "device_type": "android"}),
        ),
        (
            "a Desktop",
            json!({"os": "Linux 6.12", "device_type": "desktop"}),
        ),
        ("a Secure VM", vm_of("nas")),
    ] {
        assert_eq!(
            vm_commands(&[("box", info)], UI).await,
            (
                StatusCode::BAD_REQUEST,
                json!({"detail": "This worker cannot host a Secure VM."})
            ),
            "{kind}"
        );
    }

    let twins = [("box", linux()), ("box", linux()), ("vm", vm_of("box"))];
    let (status, body) = vm_commands(&twins, UI).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["detail"]
            .as_str()
            .unwrap()
            .contains("Two workers are called box"),
        "{body}"
    );

    let long = "b".repeat(65);
    for name in ["box$(id)", long.as_str(), "café"] {
        let (status, body) = vm_commands(&[(name, linux())], UI).await;
        assert_eq!(status, 200, "{name}");
        assert!(body["install"].is_null(), "{name}: {body}");
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("Rename the worker"),
            "{name}: {body}"
        );
    }
}

#[tokio::test]
async fn an_address_a_secure_vm_cannot_use_gets_no_install_command() {
    let long = format!("http://{}", "a".repeat(300));
    let plain = "The UI address must be a plain";
    for (address, reason) in [
        ("", plain),
        ("ftp://ui.example", plain),
        ("javascript:alert(1)", plain),
        ("http://", plain),
        ("http://user:pw@ui.example", plain),
        ("http://ui.example/ x", plain),
        ("http://[::1", plain),
        ("http://[", plain),
        ("http://ui.lan:port", plain),
        ("http://ui.lan:70000", plain),
        ("http://ui.lan:0", plain),
        ("http://ui.lan:", plain),
        (long.as_str(), plain),
        ("https://[2001:db8::1]:8080", "not an IPv6 address"),
        ("http://203.0.113.9:8080", "Open the UI over https"),
    ] {
        let (status, body) = vm_commands(&[("box", linux())], address).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{address}: {body}");
        assert!(
            body["detail"].as_str().unwrap().contains(reason),
            "{address}: {body}"
        );
        // Status, verify and remove need no address, so a host that has its VM gets them.
        let with_vm = [("box", linux()), ("box-secure-vm", vm_of("box"))];
        assert_eq!(vm_commands(&with_vm, address).await.0, 200, "{address}");
        // The Secure VM of another host is no reason to show them here.
        let other = [("box", linux()), ("nas-secure-vm", vm_of("nas"))];
        assert_eq!(vm_commands(&other, address).await.0, 400, "{address}");
    }
    for address in [UI, "http://192.168.1.5:8080"] {
        let (status, body) = vm_commands(&[("box", linux())], address).await;
        assert_eq!(status, 200, "{address}: {body}");
    }
}
