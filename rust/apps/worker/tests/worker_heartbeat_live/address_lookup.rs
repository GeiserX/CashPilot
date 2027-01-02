//! How the worker learns its own public address, and what it does not take for one.
use super::*;

/// The public address this worker finds when its lookup service gives `answer`, and how often
/// that service was asked.
async fn looked_up_address(
    answer: (StatusCode, String),
    tune: impl FnOnce(&mut WorkerState),
) -> (Option<String>, usize) {
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let service = Router::new().route(
        "/",
        get(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            let answer = answer.clone();
            async move { answer }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, service).await });

    let dir = tempfile::tempdir().unwrap();
    let mut state = make_worker_state(dir.path(), addr, "", None, None);
    let inner = Arc::get_mut(&mut state).unwrap();
    inner.egress_detect_off = false;
    inner.egress_ip_url = Some(format!("http://{addr}/"));
    tune(inner);
    let found = heartbeat::detect_egress_ip(&state).await;
    server.abort();
    (found, asked.load(Ordering::SeqCst))
}

/// A wrong public address groups unrelated machines together, so only a clear answer counts.
/// With an own lookup service set, no other service is ever asked, or a bad answer here would
/// be replaced by a real address.
#[tokio::test]
async fn only_a_clear_answer_from_the_chosen_service_is_an_address() {
    let ok = StatusCode::OK;
    for (status, body, wanted) in [
        (ok, "81.61.1.9\n".to_owned(), Some("81.61.1.9")),
        (ok, "not-an-ip".to_owned(), None),
        (ok, "<html>error page</html>".to_owned(), None),
        (ok, "192.168.1.5".to_owned(), None),
        (ok, "100.64.0.9".to_owned(), None),
        (ok, String::new(), None),
        (ok, "8".repeat(64 * 1024), None),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "81.61.1.9".to_owned(),
            None,
        ),
        (StatusCode::CREATED, "81.61.1.9".to_owned(), None),
    ] {
        let shown: String = body.chars().take(30).collect();
        let (found, asked) = looked_up_address((status, body), |_| {}).await;
        assert_eq!(found.as_deref(), wanted, "{status} {shown:?}");
        assert_eq!(asked, 1, "{status} {shown:?}");
    }
}

#[tokio::test]
async fn a_stated_public_address_or_the_off_switch_asks_nobody() {
    let answer = || (StatusCode::OK, "81.61.1.9".to_owned());
    let stated = looked_up_address(answer(), |state| {
        state.egress_ip_override = Some(" 9.9.9.9 ".to_owned());
    });
    assert_eq!(stated.await, (Some("9.9.9.9".to_owned()), 0));

    // What most people call "my IP" is no public address: look it up instead.
    for private in ["192.168.1.5", "100.100.1.1", "my-home"] {
        let found = looked_up_address(answer(), |state| {
            state.egress_ip_override = Some(private.to_owned());
        });
        let wanted = (Some("81.61.1.9".to_owned()), 1);
        assert_eq!(found.await, wanted, "{private}");
    }

    let off = looked_up_address(answer(), |state| {
        state.egress_detect_off = true;
        state.egress_ip_override = Some("9.9.9.9".to_owned());
    });
    assert_eq!(off.await, (None, 0));
}
