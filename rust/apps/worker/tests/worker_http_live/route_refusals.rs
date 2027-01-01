//! A service that must run through a proxy never starts from the box's own address.
use super::*;

const DEPLOY_HONEYGAIN: Option<&str> = Some(r#"{"image":"honeygain/honeygain:latest"}"#);

/// A deploy from the box's own IP asks the route gate before it touches Docker: a worker that
/// runs services only through a proxy refuses it, and so does a route record it cannot read,
/// because that record may say the service belongs behind a proxy.
#[tokio::test]
async fn a_direct_deploy_is_refused_when_the_route_gate_says_no_or_cannot_tell() {
    let uri = "/api/containers/honeygain/deploy";

    let h = harness(FakeDockerState::default(), |ws| ws.proxied_only = true).await;
    let (st, body) = send(&h.app, Method::POST, uri, TOK, DEPLOY_HONEYGAIN).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["detail"]["error"], "proxied_only");
    assert_docker_untouched(&h.fake);

    for broken in ["not json", "[1, 2]", r#"{"honeygain": null}"#] {
        let h = harness(FakeDockerState::default(), |_| {}).await;
        std::fs::write(h.state.data_dir.join(".routed"), broken).unwrap();
        let (st, body) = send(&h.app, Method::POST, uri, TOK, DEPLOY_HONEYGAIN).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{broken}: {body}");
        assert_eq!(body["detail"]["error"], "route_unknown", "{broken}");
        assert_docker_untouched(&h.fake);
    }

    // The public route never lets a caller pick another container's network, a tunnel's neither.
    let mut fake = FakeDockerState::default();
    let role = json!({"cashpilot.role": "tunnel"});
    let tunnel = managed("honeygain", "tunnel", "id-tunnel", role, json!({}));
    fake.containers.insert("tunnel".into(), tunnel);
    let h = harness(fake, |_| {}).await;
    let joined = r#"{"image":"honeygain/honeygain:latest","network_mode":"container:tunnel"}"#;
    let (st, body) = send(&h.app, Method::POST, uri, TOK, Some(joined)).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert_docker_untouched(&h.fake);
}

/// Sharing a container's network counts as a proxied route only when that container is one of
/// this worker's own tunnels. Another managed container, a tunnel look-alike or a tunnel that
/// is gone would put the earner on an exit nobody chose.
#[tokio::test]
async fn only_this_workers_own_tunnel_counts_as_a_route() {
    let tunnel = json!({"cashpilot.role": "tunnel"});
    let mut fake = FakeDockerState::default();
    for (id, labels) in [
        ("good", tunnel.clone()),
        ("plain", json!({})),
        (
            "versioned",
            json!({"cashpilot.role": "tunnel", "cashpilot.version": "4.0.7"}),
        ),
        (
            "foreign",
            json!({"cashpilot.role": "tunnel", "cashpilot.managed": "false"}),
        ),
    ] {
        fake.containers
            .insert(id.into(), managed("honeygain", id, id, labels, json!({})));
    }
    for target in ["good", "plain", "gone"] {
        let name = format!("cashpilot-on{target}");
        fake.containers.insert(
            name.clone(),
            managed(
                &format!("on{target}"),
                &name,
                &format!("id-on{target}"),
                json!({}),
                json!({"NetworkMode": format!("container:{target}")}),
            ),
        );
    }
    // The tunnel is accepted even where nothing may run from the box's own IP.
    let h = harness(fake, |ws| ws.proxied_only = true).await;
    let check = async |target: &str| {
        cashpilot_worker::guards::route_check(
            &h.state,
            "honeygain",
            &format!("container:{target}"),
            false,
        )
        .await
    };
    assert!(check("good").await.is_ok());
    for target in ["plain", "versioned", "foreign", "gone"] {
        let refused = check(target).await.expect_err(target);
        assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{target}");
        let bytes = to_bytes(refused.into_body(), 64 * 1024).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["detail"]["error"], "route_not_tunnel", "{target}");
    }

    for slug in ["onplain", "ongone"] {
        for action in ["start", "restart"] {
            let uri = format!("/api/containers/{slug}/{action}");
            let (st, body) = send(&h.app, Method::POST, &uri, TOK, None).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{action} {slug}: {body}");
            assert_eq!(body["detail"]["error"], "route_not_tunnel");
        }
    }
    assert_docker_untouched(&h.fake);
}
