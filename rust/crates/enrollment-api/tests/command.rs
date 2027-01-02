use cashpilot_enrollment_api::{
    cleartext::{bearer_allowed, cleartext_allowed, host_of},
    command::{
        CommandSpec, TOKEN_PREFIX, build_command, check_bind_ip, check_name, check_ui_url,
        check_worker_host, client_id_ok, compose_ref, looks_like_token, new_token, token_hash,
    },
};

#[test]
fn cleartext_policy_matches_python_3x() {
    for allowed in [
        "localhost",
        "127.0.0.1",
        "10.0.0.5",
        "172.16.1.2",
        "192.168.1.10",
        "169.254.1.2",
        "100.64.0.1",
        "100.127.255.254",
        "::1",
        "fd00::1",
        "fe80::1",
        "::ffff:192.168.1.1",
        "cashpilot-ui",
        "box.local",
        "box.lan",
        "box.home.arpa",
        "box.internal",
        "box.ts.net",
    ] {
        assert!(cleartext_allowed(allowed), "expected allowed: {allowed}");
    }
    for denied in [
        "",
        "8.8.8.8",
        "1.1.1.1",
        "100.63.255.255",
        "100.128.0.1",
        "example.com",
        "134744072",
        "0x08080808",
        ".local",
        "box%2elocal",
    ] {
        assert!(!cleartext_allowed(denied), "expected denied: {denied}");
    }
    assert!(bearer_allowed("https://example.com"));
    assert!(bearer_allowed("http://192.168.1.10:8080"));
    assert!(!bearer_allowed("http://example.com:8080"));
    let userinfo = format!("acct:{}", &token_hash("url-userinfo-fixture")[..8]);
    let url_with_userinfo = format!("http://{userinfo}@192.168.1.10:8080/x");
    assert_eq!(host_of(&url_with_userinfo), "192.168.1.10");
}

#[test]
fn enrollment_field_validation_and_command_output() {
    let tok = new_token().unwrap();
    assert!(tok.starts_with(TOKEN_PREFIX));
    assert!(looks_like_token(&tok));
    assert_eq!(token_hash(&tok).len(), 64);

    assert!(client_id_ok(&"a".repeat(32)));
    assert!(!client_id_ok("server"));
    assert!(!client_id_ok(&"A".repeat(32)));

    assert_eq!(check_name(" box-1.lan ").unwrap(), "box-1.lan");
    assert_eq!(check_name("bad name").unwrap_err().field, "name");

    assert_eq!(
        check_ui_url("http://192.168.1.10:8080/").unwrap(),
        "http://192.168.1.10:8080"
    );
    assert_eq!(
        check_ui_url("https://cp.example.com/").unwrap(),
        "https://cp.example.com"
    );
    let bad_userinfo_url = format!(
        "https://acct:{}@cp.example.com",
        &token_hash("url-userinfo-fixture")[..8]
    );
    for bad_url in [
        "",
        "http://127.0.0.1:8080",
        "http://localhost:8080",
        "http://example.com",
        bad_userinfo_url.as_str(),
        "https://cp.example.com/path",
        "https://cp.example.com?a=1",
        "https://cp.example.com#frag",
        "https://cp.example.com$(id)",
        "http://192.168.1.10:99999",
        "http://192.168.1.10 :8080",
        "https://exa'mple.com",
        "https://cp.example.com\x7f",
        // The new server itself, spelled so that it does not look like loopback.
        "https://0.0.0.0",
        "https://[::]",
        "https://[::ffff:127.0.0.1]",
        "https://[::ffff:0.0.0.0]",
        "https://0",
        "https://127.1",
        "https://2130706433",
        "https://0x7f.1",
        "https://0.1.2.3",
        // An IPv6 zone names an interface of the host that reads it, and is free text.
        "https://[fd00::1%eth0]",
        "https://[fd00::1%25eth0;id]",
    ] {
        assert_eq!(
            check_ui_url(bad_url).unwrap_err().field,
            "ui_url",
            "should reject {bad_url}"
        );
    }

    assert_eq!(check_bind_ip("10.0.0.5").unwrap(), "10.0.0.5");
    assert_eq!(check_bind_ip("100.64.1.2").unwrap(), "100.64.1.2");
    for bad_ip in [
        "127.0.0.1",
        "0.0.0.0",
        "8.8.8.8",
        "169.254.1.1",
        "::1",
        "box",
        "",
        "224.0.0.1",
        "192.168.1.20:8081",
        // Reserved for tests, and refused over plain http like any public address.
        "198.18.0.5",
        "192.0.2.10",
        "198.51.100.7",
        "203.0.113.4",
        "0.0.0.1",
    ] {
        assert_eq!(
            check_bind_ip(bad_ip).unwrap_err().field,
            "address",
            "should reject {bad_ip}"
        );
    }

    assert_eq!(check_worker_host("", "10.0.0.5").unwrap(), "10.0.0.5");
    assert_eq!(
        check_worker_host("worker.ts.net.", "10.0.0.5").unwrap(),
        "worker.ts.net"
    );
    assert_eq!(check_worker_host("  ", "10.0.0.5").unwrap(), "10.0.0.5");
    for bad_host in [
        "example.com",
        ".",
        "...",
        "box.lan..",
        "box..lan",
        "8.8.8.8",
    ] {
        assert_eq!(
            check_worker_host(bad_host, "10.0.0.5").unwrap_err().field,
            "hostname",
            "should reject {bad_host}"
        );
    }

    assert_eq!(compose_ref(Some("4.0.0")), "v4.0.0");
    assert_eq!(compose_ref(Some("dev")), "main");

    let cmd = build_command(&CommandSpec {
        token: &tok,
        name: "box-1",
        ui_url: "http://192.168.1.10:8080",
        bind_ip: "192.168.1.20",
        worker_host: "192.168.1.20",
        managed: true,
        git_ref: "v4.0.0",
    })
    .unwrap();
    assert!(cmd.contains("cat > .env <<'EOF'\n"));
    assert!(cmd.contains("CASHPILOT_UI_URL=http://192.168.1.10:8080\n"));
    assert!(cmd.contains(&format!("CASHPILOT_ENROLL_TOKEN={tok}\n")));
    assert!(cmd.contains("CASHPILOT_WORKER_NAME=box-1\n"));
    assert!(cmd.contains("CASHPILOT_WORKER_URL=http://192.168.1.20:8081\n"));
    assert!(cmd.contains("CASHPILOT_WORKER_BIND_ADDR=192.168.1.20\n"));
    assert!(cmd.contains("CASHPILOT_COMPOSE_DIR="));
    assert!(cmd.contains("/v4.0.0/docker-compose.worker.yml"));
}

#[tokio::test]
async fn routes_v4_builds_command_from_base_url_and_never_exposes_token_on_list() {
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};

    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use cashpilot_enrollment_api::{Caller, EnrollmentConfig, routes, routes_v4};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    let audit_events: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let audit_capture = Arc::clone(&audit_events);
    let config = EnrollmentConfig {
        base_url: Some("https://cp.example.com".into()),
        running_version: Some("4.0.0".into()),
        fleet_key_configured: true,
        audit: Some(Arc::new(move |action, subject| {
            audit_capture
                .lock()
                .unwrap()
                .push((action.to_owned(), subject.to_owned()));
            Ok(())
        })),
    };

    // Merging routes() and routes_v4() must NOT panic (no path clash).
    let app = Router::new().merge(routes()).merge(routes_v4(config));

    // Omit ui_url: server fills it from CASHPILOT_BASE_URL.
    let req = Request::post("/api/v4/fleet/enrollment-tokens")
        .header("content-type", "application/json")
        .extension(Caller {
            uid: 1,
            role: "owner".into(),
        })
        .body(Body::from(
            json!({"name": "remote-1", "address": "10.0.0.42", "upgrade_mode": "managed"})
                .to_string(),
        ))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = to_bytes(resp.into_body(), 65536).await.unwrap();
    let created: Value = serde_json::from_slice(&bytes).unwrap();
    let token_id = created["id"].as_i64().unwrap();
    let token = created["token"].as_str().unwrap();
    let cmd = created["command"].as_str().unwrap();
    assert!(token.starts_with(TOKEN_PREFIX));
    assert!(cmd.contains("CASHPILOT_UI_URL=https://cp.example.com\n"));
    assert!(cmd.contains(&format!("CASHPILOT_ENROLL_TOKEN={token}\n")));
    assert!(cmd.contains("CASHPILOT_WORKER_URL=http://10.0.0.42:8081\n"));
    assert!(cmd.contains("CASHPILOT_WORKER_BIND_ADDR=10.0.0.42\n"));
    assert!(cmd.contains("CASHPILOT_COMPOSE_DIR="));

    // GET list: check EVERY key against an explicit allowlist (kills M3b token_hash leak).
    let list_req = Request::get("/api/v4/fleet/enrollment-tokens")
        .extension(Caller {
            uid: 1,
            role: "owner".into(),
        })
        .body(Body::empty())
        .unwrap();
    let list_resp = app.clone().oneshot(list_req).await.unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_bytes = to_bytes(list_resp.into_body(), 65536).await.unwrap();
    let rows: Value = serde_json::from_slice(&list_bytes).unwrap();
    let arr = rows.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    let allowed_keys: BTreeSet<&str> = [
        "id",
        "name",
        "upgrade_mode",
        "created_at",
        "expires_at",
        "used_at",
        "revoked",
        "client_id",
        "state",
    ]
    .into_iter()
    .collect();
    for row in arr {
        let obj = row.as_object().unwrap();
        for key in obj.keys() {
            assert!(
                allowed_keys.contains(key.as_str()),
                "unexpected key {key:?} in enrollment token list row"
            );
        }
    }

    // Revoke writes an audit row too.
    let del_req = Request::delete(format!("/api/v4/fleet/enrollment-tokens/{token_id}"))
        .extension(Caller {
            uid: 1,
            role: "owner".into(),
        })
        .body(Body::empty())
        .unwrap();
    let del_resp = app.oneshot(del_req).await.unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    assert_eq!(
        *audit_events.lock().unwrap(),
        vec![
            ("enrollment_token_created".to_owned(), "remote-1".to_owned()),
            ("enrollment_token_revoked".to_owned(), "remote-1".to_owned()),
        ]
    );

    // Fail-closed audit on create: failing audit revokes token and leaves 0 live rows.
    let failing_app = routes_v4(EnrollmentConfig {
        base_url: Some("https://cp.example.com".into()),
        running_version: Some("4.0.0".into()),
        fleet_key_configured: true,
        audit: Some(Arc::new(|_, _| Err("disk full".into()))),
    });
    let fail_req = Request::post("/api/v4/fleet/enrollment-tokens")
        .header("content-type", "application/json")
        .extension(Caller {
            uid: 1,
            role: "owner".into(),
        })
        .body(Body::from(
            json!({"name": "remote-2", "address": "10.0.0.43"}).to_string(),
        ))
        .unwrap();
    let fail_resp = failing_app.clone().oneshot(fail_req).await.unwrap();
    assert_eq!(fail_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let list_after = failing_app
        .oneshot(
            Request::get("/api/v4/fleet/enrollment-tokens")
                .extension(Caller {
                    uid: 1,
                    role: "owner".into(),
                })
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let rows_after: Value =
        serde_json::from_slice(&to_bytes(list_after.into_body(), 65536).await.unwrap()).unwrap();
    assert!(rows_after.as_array().unwrap().is_empty());

    // Bad CASHPILOT_BASE_URL produces a clear CASHPILOT_BASE_URL error, not a ui_url field error.
    let bad_base_app = routes_v4(EnrollmentConfig {
        base_url: Some("http://localhost:8080".into()),
        running_version: Some("4.0.0".into()),
        fleet_key_configured: true,
        audit: None,
    });
    let bad_req = Request::post("/api/v4/fleet/enrollment-tokens")
        .header("content-type", "application/json")
        .extension(Caller {
            uid: 1,
            role: "owner".into(),
        })
        .body(Body::from(
            json!({"name": "remote-3", "address": "10.0.0.44"}).to_string(),
        ))
        .unwrap();
    let bad_resp = bad_base_app.oneshot(bad_req).await.unwrap();
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);
    let bad_body: Value =
        serde_json::from_slice(&to_bytes(bad_resp.into_body(), 65536).await.unwrap()).unwrap();
    assert!(
        bad_body["detail"]
            .as_str()
            .unwrap()
            .contains("CASHPILOT_BASE_URL"),
        "expected CASHPILOT_BASE_URL error, got {bad_body}"
    );
}

#[test]
fn url_validation_matches_python_3x_urlsplit_parity_table() {
    // Reviewer's exact 3.x Python parity table (sara Finding 4 + mateo Finding 5):
    for rejected in [
        "http://10.1",
        "https://10.1:8080",
        "http:10.0.0.5",
        "https://evil\u{3002}com",
        "https://b\u{00fc}cher.de",
        "https://box\u{200b}.local",
        "http://10.0.0.5/.",
        "http://0xa.0.0.1",
    ] {
        assert!(
            check_ui_url(rejected).is_err(),
            "check_ui_url must refuse {rejected:?} as 3.x Python does"
        );
    }

    // Explicit :80 is preserved verbatim, matching Python urlsplit.
    assert_eq!(
        check_ui_url("http://10.0.0.5:80").unwrap(),
        "http://10.0.0.5:80"
    );

    // bearer_allowed must refuse non-canonical / percent-encoded / shorthand / hex / unicode hosts.
    for rejected in [
        "http://0xa.0.0.1/",
        "http://0x0a000001/",
        "http://10.1/",
        "http://127.1/",
        "http://box%2elocal/",
        "http://box\u{3002}local/",
        "http://%31%30.0.0.1/",
        "http:10.0.0.5",
    ] {
        assert!(
            !bearer_allowed(rejected),
            "bearer_allowed must return false for {rejected:?} as 3.x Python does"
        );
    }
}

#[test]
fn scheme_prefix_with_multibyte_char_is_refused_without_panicking() {
    for raw in [
        "Http:/é",
        "HTTPS:/é",
        "http:/é",
        "httpé",
        "é",
        "Http://box.lan",
    ] {
        let _ = bearer_allowed(raw);
        let _ = host_of(raw);
    }
    assert!(!bearer_allowed("Http:/é"));
    assert!(!bearer_allowed("HTTPS:/é"));
    assert_eq!(host_of("HTTPS:/é"), "(unparseable)");
    // Valid mixed-case schemes still work.
    assert!(bearer_allowed("HTTPS://example.com"));
    assert!(bearer_allowed("Http://box.lan"));
    assert_eq!(host_of("HtTp://Box.LAN:8080/"), "box.lan");
}

#[test]
fn brackets_hold_only_an_ipv6_literal() {
    for rejected in [
        "https://[box.lan]",
        "http://[10.0.0.5]",
        "http://[10.0.0.5]:8080",
        "https://[example.com]",
    ] {
        assert!(!bearer_allowed(rejected), "{rejected}");
        assert_eq!(host_of(rejected), "(unparseable)", "{rejected}");
        assert!(check_ui_url(rejected).is_err(), "{rejected}");
    }
    assert!(bearer_allowed("https://[fd00::1]"));
    assert!(bearer_allowed("http://[fd00::1]:8080"));
    assert!(check_ui_url("https://[fd00::1]").is_ok());
    assert!(check_ui_url("https://box.lan").is_ok());
    assert!(check_ui_url("http://10.0.0.5:8080").is_ok());
}

#[test]
fn compose_ref_matches_the_reference_release_check() {
    assert_eq!(compose_ref(Some("4.0.0")), "v4.0.0");
    assert_eq!(compose_ref(Some("v4.0.0")), "v4.0.0");
    assert_eq!(compose_ref(Some(" 4.1 ")), "v4.1");
    // A single numeric part is a release, as in app/version.py:release_tuple.
    assert_eq!(compose_ref(Some("4")), "v4");
    // A part past nine digits is not.
    assert_eq!(compose_ref(Some("4.1234567890.0")), "main");
    assert_eq!(compose_ref(Some("4.123456789.0")), "v4.123456789.0");
    for other in [
        "",
        "dev",
        "latest",
        "vv4.0.0",
        "4..0",
        "4.0.0-rc1",
        "4.².0",
        "٣.0",
    ] {
        assert_eq!(compose_ref(Some(other)), "main", "{other:?}");
    }
    assert_eq!(compose_ref(None), "main");
}

#[test]
fn a_token_or_ref_out_of_shape_makes_no_command() {
    let token = new_token().unwrap();
    for (token, git_ref) in [
        ("cpe_a;b", "main"),
        (&token, "main;id"),
        (&token, "v1.2;id"),
    ] {
        assert!(build_command(&spec(token, git_ref, false)).is_err());
    }
    assert!(build_command(&spec(&token, "main", false)).is_ok());
}

fn spec<'a>(token: &'a str, git_ref: &'a str, managed: bool) -> CommandSpec<'a> {
    CommandSpec {
        token,
        name: "server-b",
        ui_url: "http://192.168.1.10:8080",
        bind_ip: "192.168.1.20",
        worker_host: "192.168.1.20",
        managed,
        git_ref,
    }
}

/// The pasted command in a real shell, with a `docker` and a `curl` that only note their calls.
#[cfg(unix)]
mod on_a_shell {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command};

    const CURL: &str = r#"#!/bin/sh
if [ -e "$ROOT/curl-fails" ]; then exit 22; fi
while [ $# -gt 0 ]; do case "$1" in -o) out=$2; shift;; esac; shift; done
echo 'services: {}' > "${out:-docker-compose.worker.yml}"
"#;
    const DOCKER: &str = r#"#!/bin/sh
if [ "$1 $2" = "container inspect" ]; then [ -e "$ROOT/worker-runs" ]; exit; fi
echo "$*" >> "$ROOT/calls"
"#;

    struct Server(PathBuf);

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Server {
        /// A folder whose whole path is plain, wherever the system keeps its temporary files.
        fn new(name: &str) -> Self {
            let root = fs::canonicalize("/tmp")
                .unwrap()
                .join(format!("cp-enroll-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("bin")).unwrap();
            for (program, text) in [("curl", CURL), ("docker", DOCKER)] {
                let path = root.join("bin").join(program);
                fs::write(&path, text).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            Self(root)
        }

        /// (it worked, its new folder, the docker calls)
        fn paste(&self, folder: &str, managed: bool) -> (bool, PathBuf, String) {
            let at = self.0.join(folder);
            fs::create_dir_all(&at).unwrap();
            let token = new_token().unwrap();
            let done = Command::new("sh")
                .arg("-c")
                .arg(build_command(&spec(&token, "main", managed)).unwrap())
                .current_dir(&at)
                .env(
                    "PATH",
                    format!(
                        "{}:{}",
                        self.0.join("bin").display(),
                        std::env::var("PATH").unwrap()
                    ),
                )
                .env("ROOT", &self.0)
                .output()
                .unwrap();
            (
                done.status.success(),
                at.join("cashpilot-worker"),
                fs::read_to_string(self.0.join("calls")).unwrap_or_default(),
            )
        }
    }

    #[test]
    fn it_installs_in_a_plain_folder_with_a_private_env_file() {
        let server = Server::new("plain");
        let (ok, made, calls) = server.paste("srv", true);
        assert!(ok);
        assert_eq!(
            calls,
            "ps -aq --filter label=cashpilot.managed=true\n\
             compose -f docker-compose.worker.yml up -d\n"
        );
        assert!(made.join("docker-compose.worker.yml").exists());
        let env = made.join(".env");
        assert!(
            fs::read_to_string(&env)
                .unwrap()
                .ends_with(&format!("\nCASHPILOT_COMPOSE_DIR={}\n", made.display()))
        );
        // It holds the token until the worker claims it.
        assert_eq!(
            fs::metadata(env).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    /// Compose names the project after the folder, so a second cashpilot-worker folder
    /// would recreate the running worker with this new .env.
    #[test]
    fn it_stops_when_a_worker_already_runs() {
        let server = Server::new("runs");
        fs::write(server.0.join("worker-runs"), "").unwrap();
        let (ok, made, calls) = server.paste("srv", false);
        assert!(!ok && !made.exists() && calls.is_empty());
    }

    #[test]
    fn managed_stops_in_a_folder_the_env_file_would_misread() {
        for folder in ["box$HOME", "my #2", "a b", "x,y", "q'uote"] {
            let server = Server::new("odd");
            let (ok, made, calls) = server.paste(folder, true);
            assert!(!ok && !made.exists() && calls.is_empty(), "{folder}");
            // Without managed updates the folder is not written down, so any name works.
            let (ok, _, calls) = server.paste(folder, false);
            assert!(ok && calls.contains("up -d"), "{folder}");
        }
    }

    #[test]
    fn a_failed_download_leaves_nothing_so_the_same_command_runs_again() {
        let server = Server::new("download");
        let fails = server.0.join("curl-fails");
        fs::write(&fails, "").unwrap();
        let (ok, made, calls) = server.paste("srv", false);
        assert!(!ok && !made.exists() && calls.is_empty());
        fs::remove_file(fails).unwrap();
        let (ok, _, calls) = server.paste("srv", false);
        assert!(ok && calls.contains("up -d"));
    }
}

/// Runs the pasted block in a real shell with stub `docker` and `curl`, and returns its `.env`.
/// `earners` is what `docker ps` lists: the containers a worker manages on that server.
#[cfg(unix)]
fn env_file_the_command_writes(case: &str, managed: bool, earners: &str) -> String {
    use std::{fs, os::unix::fs::PermissionsExt, process::Command};

    let root = std::env::temp_dir().join(format!("cp-enroll-{}-{case}", std::process::id()));
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    for (name, body) in [
        (
            "docker",
            "#!/bin/sh\nif [ \"$1 $2\" = 'container inspect' ]; then exit 1; fi\n\
             if [ \"$*\" = 'ps -aq --filter label=cashpilot.managed=true' ]; then printf '%s' \"$EARNERS\"; fi\n",
        ),
        (
            "curl",
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do case \"$1\" in -o) out=$2; shift;; esac; shift; done\n\
             echo 'services: {}' > \"$out\"\n",
        ),
    ] {
        fs::write(bin.join(name), body).unwrap();
        fs::set_permissions(bin.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let command = build_command(&CommandSpec {
        token: &new_token().unwrap(),
        name: "box-1",
        ui_url: "http://192.168.1.10:8080",
        bind_ip: "192.168.1.20",
        worker_host: "192.168.1.20",
        managed,
        git_ref: "v4.0.0",
    })
    .unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = Command::new("sh")
        .args(["-c", &command])
        .current_dir(&root)
        .env("PATH", path)
        .env("EARNERS", earners)
        .output()
        .unwrap();
    let written = fs::read_to_string(root.join("cashpilot-worker/.env"));
    fs::remove_dir_all(&root).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    written.unwrap()
}

#[cfg(unix)]
#[test]
fn a_new_server_keeps_earner_passwords_out_of_docker() {
    for (case, managed) in [("new-managed", true), ("new-announce", false)] {
        let env = env_file_the_command_writes(case, managed, "");
        let lines: Vec<&str> = env.lines().collect();
        assert_eq!(
            lines
                .iter()
                .filter(|line| **line == "CASHPILOT_EARNER_SECRETS=file")
                .count(),
            1,
            "{case}: {lines:?}"
        );
        assert_eq!(
            lines
                .iter()
                .any(|line| line.starts_with("CASHPILOT_COMPOSE_DIR=/")),
            managed,
            "{case}: {lines:?}"
        );
    }
}

/// Its worker was removed and is added again: nothing changes for its earners silently.
#[cfg(unix)]
#[test]
fn a_server_that_already_has_earners_keeps_its_mode() {
    let env = env_file_the_command_writes("has-earners", false, "0123456789ab\n");
    assert!(env.contains("CASHPILOT_WORKER_NAME=box-1\n"));
    assert!(!env.contains("CASHPILOT_EARNER_SECRETS"));
}
