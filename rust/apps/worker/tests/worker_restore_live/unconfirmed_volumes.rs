//! Remove after a restore that did not finish, when a volume cannot be confirmed.
use super::*;

const PB_DELETE: &str =
    "/api/containers/proxybase-xyz?delete_volumes=true&only_if_restore_unfinished=true";

/// A volume on the record of an unfinished restore, as another client or an older worker may
/// leave it: without the nonce that would prove this restore made it.
fn plain_volume() -> Value {
    json!({"Name": PB_VOL, "Labels": {}, "CreatedAt": "2026-04-01T12:00:00Z"})
}

/// Remove after a restore that did not finish names every volume it could not confirm, so the
/// owner hears that the data is still there, and the hold stays until the volume is gone.
#[tokio::test]
async fn remove_names_the_volumes_of_an_unfinished_restore_it_could_not_confirm() {
    let docker = FakeDocker::default();
    docker
        .inner
        .lock()
        .unwrap()
        .volumes
        .insert(PB_VOL.into(), plain_volume());
    let host = start_fake_docker(docker.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let (state, app) = make_worker(&host, dir.path()).await;
    // The helper is gone and the record has no nonce: nothing proves whose volume it is.
    assert!(guards::mark_restore_unfinished(
        &state,
        "proxybase-xyz",
        true,
        &[PB_VOL.to_owned()]
    ));
    let held = || {
        guards::restore_marks_set(&state)
            .unwrap()
            .contains("proxybase-xyz")
    };

    for round in ["first Remove", "second Remove"] {
        let (st, got) = req(&app, Method::DELETE, PB_DELETE, None, &[]).await;
        assert_eq!(st, StatusCode::OK, "{round}: {got}");
        assert_eq!(got["deleted_volumes"], json!([]), "{round}");
        assert_eq!(got["failed_volumes"], json!([PB_VOL]), "{round}");
        assert_eq!(got["unverified_volumes"], json!([PB_VOL]), "{round}");
        assert_eq!(got["unread_volumes"], json!([]), "{round}");
        assert!(held(), "{round} must keep the hold");
    }

    // Docker cannot say whether the volume is there: reported apart, and still held.
    docker
        .inner
        .lock()
        .unwrap()
        .fail_inspect_volume_names
        .insert(PB_VOL.into());
    let (st, got) = req(&app, Method::DELETE, PB_DELETE, None, &[]).await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert_eq!(got["failed_volumes"], json!([PB_VOL]));
    assert_eq!(got["unverified_volumes"], json!([]));
    assert_eq!(got["unread_volumes"], json!([PB_VOL]));
    assert!(held(), "an unread volume must keep the hold");

    // Nothing was deleted behind the owner's back, and once they removed it the hold ends.
    {
        let mut st = docker.inner.lock().unwrap();
        st.fail_inspect_volume_names.clear();
        assert!(st.volumes.remove(PB_VOL).is_some());
    }
    let (st, got) = req(&app, Method::DELETE, PB_DELETE, None, &[]).await;
    assert_eq!(st, StatusCode::OK, "{got}");
    assert_eq!(got["failed_volumes"], json!([]));
    assert_eq!(got["unverified_volumes"], json!([]));
    assert_eq!(got["unread_volumes"], json!([]));
    assert!(!held(), "the hold ends with the volume");
}

/// The helper holds the volume, its delete fails and the helper cannot be put back: only the
/// record is left, and it cannot prove the volume, so Remove must say so.
#[tokio::test]
async fn a_volume_that_stayed_without_its_helper_is_reported_as_unverified() {
    for helper_comes_back in [true, false] {
        let docker = FakeDocker::default();
        {
            let mut st = docker.inner.lock().unwrap();
            st.volumes.insert(PB_VOL.into(), plain_volume());
            st.containers.insert(
                "helper-1".into(),
                json!({
                    "Id": "helper-1",
                    "Name": "/cashpilot-proxybase-xyz.restore",
                    "Image": "sha256:img123",
                    "State": {"Status": "created", "Running": false},
                    "Config": {"Labels": {"cashpilot.restore": "helper"}},
                    "HostConfig": {"NetworkMode": "none"},
                    "NetworkSettings": {"Networks": {}},
                    "Mounts": [{"Type": "volume", "Name": PB_VOL, "Destination": "/restore"}],
                }),
            );
            st.fail_delete_volume_names.insert(PB_VOL.into());
            st.fail_create_helper = !helper_comes_back;
        }
        let host = start_fake_docker(docker.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let (state, app) = make_worker(&host, dir.path()).await;

        let (st, got) = req(&app, Method::DELETE, PB_DELETE, None, &[]).await;
        assert_eq!(st, StatusCode::CONFLICT, "{got}");
        let cset = got["detail"]["critical_set"].as_str().unwrap().to_owned();
        let target = step_up::delete_target("proxybase-xyz", &state.client_id, Some(&cset));
        let token = step_up::sign(
            WORKER_KEY,
            step_up::ACTION_DELETE_CRITICAL,
            &target,
            300,
            None,
            &uuid::Uuid::new_v4().to_string(),
        )
        .unwrap();
        let qs: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("allow_delete_critical", "true")
            .append_pair("critical_set", &cset)
            .finish();
        let (st, got) = req(
            &app,
            Method::DELETE,
            &format!("{PB_DELETE}&{qs}"),
            None,
            &[(step_up::APPROVAL_HEADER, &token)],
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{got}");
        assert_eq!(got["deleted_volumes"], json!([]));
        assert_eq!(got["failed_volumes"], json!([PB_VOL]));
        let unverified = if helper_comes_back {
            json!([])
        } else {
            json!([PB_VOL])
        };
        assert_eq!(got["unverified_volumes"], unverified);
        assert_eq!(got["unread_volumes"], json!([]));
        assert!(
            guards::restore_marks_set(&state)
                .unwrap()
                .contains("proxybase-xyz"),
            "the hold stays while the volume does"
        );
    }
}
