//! Table tests verifying exact 3.x login, expired-credential, and pool-address help texts
//! in `cashpilot-collectors`.

use cashpilot_collectors::{Context, ErrorKind, Input, Response, State, parse};
use serde_json::{Value, json};

fn resp(method: &str, path: &str, status: u16, json: Value) -> Response {
    Response {
        method: method.to_owned(),
        path_suffix: path.to_owned(),
        status,
        json,
        text: None,
        final_path: None,
    }
}

fn html_resp(path: &str, status: u16, final_path: Option<&str>, text: &str) -> Response {
    Response {
        method: "GET".to_owned(),
        path_suffix: path.to_owned(),
        status,
        json: Value::Null,
        text: Some(text.to_owned()),
        final_path: final_path.map(str::to_owned),
    }
}

#[test]
fn bytelixir_login_and_session_texts() {
    let cases = [
        (
            "redirect to /login",
            vec![html_resp("/", 200, Some("/login"), "<html>login</html>")],
        ),
        (
            "api 401",
            vec![
                html_resp("/", 200, Some("/en"), "<html>no balance</html>"),
                resp("GET", "/api/v1/user", 401, json!({})),
            ],
        ),
    ];
    for (label, responses) in cases {
        let out = parse(
            "bytelixir",
            Input::new(json!({}), None, Context::default(), responses),
        )
        .unwrap();
        assert_eq!(out.state, State::Error, "{label}");
        assert_eq!(out.error_kind, Some(ErrorKind::Auth), "{label}");
        assert_eq!(
            out.error, "Session expired — refresh bytelixir_session cookie in Settings",
            "{label}"
        );
    }
}

#[test]
fn earnapp_auth_texts() {
    for status in [401, 403] {
        let out = parse(
            "earnapp",
            Input::new(
                json!({}),
                None,
                Context::default(),
                vec![
                    resp("GET", "/dashboard/api/sec/rotate_xsrf", 200, json!({})),
                    resp("GET", "/dashboard/api/money", status, json!({})),
                ],
            ),
        )
        .unwrap();
        assert_eq!(out.state, State::Error);
        assert_eq!(out.error_kind, Some(ErrorKind::Auth));
        assert_eq!(
            out.error,
            "Authentication failed — check OAuth token and session cookie"
        );
    }
}

#[test]
fn earnfm_balance_auth_texts() {
    for status in [401, 403] {
        let out = parse(
            "earnfm",
            Input::new(
                json!({}),
                None,
                Context::default(),
                vec![resp("GET", "/v2/harvester/view_balance", status, json!({}))],
            ),
        )
        .unwrap();
        assert_eq!(out.state, State::Error);
        assert_eq!(out.error_kind, Some(ErrorKind::Auth));
        assert_eq!(
            out.error,
            "Auth token rejected — check Earn.fm email/password in Settings"
        );
    }
}

#[test]
fn grass_auth_and_rate_limit_texts() {
    for status in [401, 403] {
        let out = parse(
            "grass",
            Input::new(
                json!({}),
                None,
                Context::default(),
                vec![resp("GET", "/retrieveUser", status, json!({}))],
            ),
        )
        .unwrap();
        assert_eq!(out.state, State::Error);
        assert_eq!(out.error_kind, Some(ErrorKind::Auth));
        assert_eq!(
            out.error,
            "Token expired — get a new accessToken from app.grass.io Local Storage"
        );
    }

    let rate = parse(
        "grass",
        Input::new(
            json!({}),
            None,
            Context::default(),
            vec![
                resp("GET", "/retrieveUser", 429, json!({})),
                resp("GET", "/retrieveUser", 429, json!({})),
                resp("GET", "/retrieveUser", 429, json!({})),
                resp("GET", "/retrieveUser", 429, json!({})),
            ],
        ),
    )
    .unwrap();
    assert_eq!(rate.error_kind, Some(ErrorKind::Transient));
    assert_eq!(
        rate.error,
        "Cloudflare rate limit — will retry next collection cycle"
    );
}

#[test]
fn idlepay_balance_refusal_texts() {
    for status in [401, 403] {
        let out = parse(
            "idlepay",
            Input::new(
                json!({}),
                None,
                Context::default(),
                vec![resp("GET", "/api/overview", status, json!({}))],
            ),
        )
        .unwrap();
        assert_eq!(out.state, State::Error);
        assert_eq!(out.error_kind, Some(ErrorKind::Shape));
        assert_eq!(
            out.error,
            format!("IdlePay refused the balance request (HTTP {status})")
        );
    }

    // Non-JSON /api/overview response
    let non_json = parse(
        "idlepay",
        Input::new(
            json!({}),
            None,
            Context::default(),
            vec![html_resp("/api/overview", 200, None, "<html>oops</html>")],
        ),
    )
    .unwrap();
    assert_eq!(non_json.error_kind, Some(ErrorKind::Shape));
    assert_eq!(
        non_json.error,
        "/api/overview did not answer JSON — the API shape may have changed"
    );

    // Missing numeric balance.{available,estimated}
    let bad_shape = parse(
        "idlepay",
        Input::new(
            json!({}),
            None,
            Context::default(),
            vec![resp(
                "GET",
                "/api/overview",
                200,
                json!({"balance": {"available": "not-a-number"}}),
            )],
        ),
    )
    .unwrap();
    assert_eq!(bad_shape.error_kind, Some(ErrorKind::Shape));
    assert_eq!(
        bad_shape.error,
        "balance.available missing from /api/overview — the API shape may have changed"
    );
}

#[test]
fn shape_field_invalid_and_grass_saw_texts() {
    // Grass /activeDevices missing result.data includes sorted top-level keys (matching 3.x)
    let grass_shape = parse(
        "grass",
        Input::new(
            json!({}),
            None,
            Context::default(),
            vec![
                resp("GET", "/retrieveUser", 200, json!({"result": {"data": {}}})),
                resp(
                    "GET",
                    "/activeDevices",
                    200,
                    json!({"error": "x", "success": false}),
                ),
            ],
        ),
    )
    .unwrap();
    assert_eq!(grass_shape.error_kind, Some(ErrorKind::Shape));
    assert_eq!(
        grass_shape.error,
        "Grass /activeDevices has no result.data (saw: ['error', 'success']) — the API shape may have changed"
    );

    // EarnApp invalid balance field
    let ea = parse(
        "earnapp",
        Input::new(
            json!({}),
            None,
            Context::default(),
            vec![
                resp("GET", "/dashboard/api/sec/rotate_xsrf", 200, json!({})),
                resp(
                    "GET",
                    "/dashboard/api/money",
                    200,
                    json!({"balance": "bad"}),
                ),
            ],
        ),
    )
    .unwrap();
    assert_eq!(ea.error_kind, Some(ErrorKind::Shape));
    assert_eq!(
        ea.error,
        "balance field invalid — API shape may have changed"
    );

    // EarnFM invalid totalBalance field
    let ef = parse(
        "earnfm",
        Input::new(
            json!({}),
            None,
            Context::default(),
            vec![resp(
                "GET",
                "/v2/harvester/view_balance",
                200,
                json!({"data": {"totalBalance": "bad"}}),
            )],
        ),
    )
    .unwrap();
    assert_eq!(ef.error_kind, Some(ErrorKind::Shape));
    assert_eq!(
        ef.error,
        "totalBalance field invalid — API shape may have changed"
    );

    // IPRoyal invalid balance field
    let ipr = parse(
        "iproyal",
        Input::new(
            json!({}),
            None,
            Context::default(),
            vec![resp(
                "GET",
                "/api/v1/users/me/balance-dashboard",
                200,
                json!({"balance": "bad"}),
            )],
        ),
    )
    .unwrap();
    assert_eq!(ipr.error_kind, Some(ErrorKind::Shape));
    assert_eq!(
        ipr.error,
        "balance field invalid — API shape may have changed"
    );

    // ProxyRack invalid balance field
    let pr = parse(
        "proxyrack",
        Input::new(
            json!({}),
            None,
            Context::default(),
            vec![resp(
                "POST",
                "/api/balance",
                200,
                json!({"data": {"balance": "bad"}}),
            )],
        ),
    )
    .unwrap();
    assert_eq!(pr.error_kind, Some(ErrorKind::Shape));
    assert_eq!(
        pr.error,
        "balance field invalid — API shape may have changed"
    );

    // Repocket invalid centsCredited field
    let rp = parse(
        "repocket",
        Input::new(
            json!({}),
            None,
            Context::default(),
            vec![resp(
                "GET",
                "/api/reports/current",
                200,
                json!({"centsCredited": "bad"}),
            )],
        ),
    )
    .unwrap();
    assert_eq!(rp.error_kind, Some(ErrorKind::Shape));
    assert_eq!(
        rp.error,
        "centsCredited field invalid — API shape may have changed"
    );

    // Traffmonetizer invalid balance field
    let tm = parse(
        "traffmonetizer",
        Input::new(
            json!({}),
            None,
            Context::default(),
            vec![resp(
                "GET",
                "/api/app_user/get_balance",
                200,
                json!({"data": {"balance": "bad"}}),
            )],
        ),
    )
    .unwrap();
    assert_eq!(tm.error_kind, Some(ErrorKind::Shape));
    assert_eq!(
        tm.error,
        "balance field invalid — API shape may have changed"
    );

    // Bitping invalid usdEarnings field
    let bp = parse(
        "bitping",
        Input::new(
            json!({}),
            None,
            Context::default(),
            vec![resp(
                "GET",
                "/api/v2/payouts/earnings",
                200,
                json!({"usdEarnings": "bad"}),
            )],
        ),
    )
    .unwrap();
    assert_eq!(bp.error_kind, Some(ErrorKind::Shape));
    assert_eq!(
        bp.error,
        "usdEarnings field invalid — API shape may have changed"
    );
}

#[test]
fn packetstream_auth_texts() {
    let cases = [
        html_resp("/dashboard", 200, Some("/login"), "<html>login</html>"),
        html_resp("/dashboard", 401, None, ""),
        html_resp("/dashboard", 403, None, ""),
    ];
    for r in cases {
        let out = parse(
            "packetstream",
            Input::new(json!({}), None, Context::default(), vec![r]),
        )
        .unwrap();
        assert_eq!(out.error_kind, Some(ErrorKind::Auth));
        assert_eq!(out.error, "Authentication failed — check auth JWT cookie");
    }
}

#[test]
fn proxyrack_auth_texts() {
    for status in [401, 403] {
        let out = parse(
            "proxyrack",
            Input::new(
                json!({}),
                None,
                Context::default(),
                vec![resp("POST", "/api/balance", status, json!({}))],
            ),
        )
        .unwrap();
        assert_eq!(out.error_kind, Some(ErrorKind::Auth));
        assert_eq!(out.error, "Authentication failed — check API key");
    }
}

#[test]
fn salad_auth_texts() {
    for status in [401, 403] {
        let out = parse(
            "salad",
            Input::new(
                json!({}),
                None,
                Context::default(),
                vec![resp("GET", "/api/v1/profile/balance", status, json!({}))],
            ),
        )
        .unwrap();
        assert_eq!(out.error_kind, Some(ErrorKind::Auth));
        assert_eq!(
            out.error,
            "Auth cookie expired — get a new 'auth' cookie from salad.com"
        );
    }
}

#[test]
fn traffmonetizer_auth_texts() {
    for status in [401, 403] {
        let out = parse(
            "traffmonetizer",
            Input::new(
                json!({}),
                None,
                Context::default(),
                vec![resp("GET", "/api/app_user/get_balance", status, json!({}))],
            ),
        )
        .unwrap();
        assert_eq!(out.error_kind, Some(ErrorKind::Auth));
        assert_eq!(
            out.error,
            "Token rejected, so it has expired or was revoked — copy a fresh authToken from browser Local Storage"
        );
    }
}

#[test]
fn pool_address_and_unseen_texts() {
    // 2Miners
    let bad_2m = parse(
        "2miners-etc",
        Input::new(json!({"address": "bad"}), None, Context::default(), vec![]),
    )
    .unwrap();
    assert_eq!(bad_2m.error_kind, Some(ErrorKind::Auth));
    assert_eq!(
        bad_2m.error,
        "Enter the ETC payout address your miner uses on 2Miners."
    );
    let addr_2m = "0x1234567890abcdef1234567890abcdef12345678";
    let unseen_2m = parse(
        "2miners-etc",
        Input::new(
            json!({"address": addr_2m}),
            None,
            Context::default(),
            vec![resp(
                "GET",
                &format!("/api/accounts/{addr_2m}"),
                404,
                json!({}),
            )],
        ),
    )
    .unwrap();
    assert_eq!(unseen_2m.state, State::Unknown);
    assert_eq!(
        unseen_2m.error,
        "2Miners has no record of this address yet. Check your payout address and wait for your first shares."
    );

    // HeroMiners
    let addr_hm = format!("kaspa:{}", "q".repeat(61));
    let unseen_hm = parse(
        "herominers-kas",
        Input::new(
            json!({"address": addr_hm}),
            None,
            Context::default(),
            vec![resp(
                "GET",
                "/api/stats_address",
                200,
                json!({"error": "Not found"}),
            )],
        ),
    )
    .unwrap();
    assert_eq!(unseen_hm.state, State::Unknown);
    assert_eq!(
        unseen_hm.error,
        "HeroMiners has no record of this address yet. Check your payout address and wait for your first shares."
    );

    // SupportXMR
    let bad_xmr = parse(
        "supportxmr",
        Input::new(json!({"address": "bad"}), None, Context::default(), vec![]),
    )
    .unwrap();
    assert_eq!(bad_xmr.error_kind, Some(ErrorKind::Auth));
    assert_eq!(
        bad_xmr.error,
        "This is not a Monero address, so it was not sent to SupportXMR. Paste the address your miner uses as its username, without any .workername or +difficulty part."
    );
    let addr_xmr = format!("4{}", "A".repeat(94));
    let unseen_xmr = parse(
        "supportxmr",
        Input::new(
            json!({"address": addr_xmr}),
            None,
            Context::default(),
            vec![resp(
                "GET",
                &format!("/api/miner/{addr_xmr}/stats"),
                200,
                json!({"amtDue": 0, "amtPaid": 0, "lastHash": 0, "totalHashes": 0}),
            )],
        ),
    )
    .unwrap();
    assert_eq!(unseen_xmr.state, State::Unknown);
    assert_eq!(
        unseen_xmr.error,
        "SupportXMR has no record of this address yet. Check that it is exactly the username your miner uses; a miner that has not sent shares yet also shows this."
    );

    // unMineable
    let bad_coin = parse(
        "unmineable",
        Input::new(
            json!({"address": "A".repeat(32), "coin": "!"}),
            None,
            Context::default(),
            vec![],
        ),
    )
    .unwrap();
    assert_eq!(bad_coin.error_kind, Some(ErrorKind::Auth));
    assert_eq!(
        bad_coin.error,
        "Enter the ticker of the coin unMineable pays you, such as XMR, SHIB or DOGE."
    );
    let bad_um_addr = parse(
        "unmineable",
        Input::new(
            json!({"address": "bad", "coin": "DOGE"}),
            None,
            Context::default(),
            vec![],
        ),
    )
    .unwrap();
    assert_eq!(bad_um_addr.error_kind, Some(ErrorKind::Auth));
    assert_eq!(
        bad_um_addr.error,
        "Enter the DOGE payout address your miner uses on unMineable, without the coin, worker name or referral code."
    );
    let addr_um = "A".repeat(32);
    let rej_um = parse(
        "unmineable",
        Input::new(
            json!({"address": addr_um, "coin": "DOGE"}),
            None,
            Context::default(),
            vec![resp(
                "GET",
                &format!("/v4/address/{addr_um}"),
                404,
                json!({"success": false, "msg": "Invalid address format"}),
            )],
        ),
    )
    .unwrap();
    assert_eq!(rej_um.error_kind, Some(ErrorKind::Auth));
    assert_eq!(
        rej_um.error,
        "unMineable does not accept this address for DOGE. Check the address and the coin, and that the address is on a network unMineable pays for this coin."
    );
    let fresh_um = parse(
        "unmineable",
        Input::new(
            json!({"address": addr_um, "coin": "DOGE"}),
            None,
            Context::default(),
            vec![resp(
                "GET",
                &format!("/v4/address/{addr_um}"),
                200,
                json!({"success": true, "data": {"fresh": true}}),
            )],
        ),
    )
    .unwrap();
    assert_eq!(fresh_um.state, State::Unknown);
    assert_eq!(
        fresh_um.error,
        "unMineable has no record of this DOGE address yet. Check that it is exactly the address your miner uses; a miner that has not sent shares yet also shows this."
    );
}

#[test]
fn shape_error_texts_match_3x() {
    type ShapeCase<'a> = (&'a str, Vec<Response>, &'a str);
    let cases: Vec<ShapeCase<'_>> = vec![
        (
            "bitping",
            vec![resp("GET", "/api/v2/payouts/earnings", 200, json!({}))],
            "usdEarnings field missing — API shape may have changed",
        ),
        (
            "earnapp",
            vec![
                resp("GET", "/dashboard/api/sec/rotate_xsrf", 200, json!({})),
                resp("GET", "/dashboard/api/money", 200, json!([1, 2, 3])),
            ],
            "EarnApp response is not a JSON object — API shape may have changed",
        ),
        (
            "earnapp",
            vec![
                resp("GET", "/dashboard/api/sec/rotate_xsrf", 200, json!({})),
                resp("GET", "/dashboard/api/money", 200, json!({})),
            ],
            "balance field missing — API shape may have changed",
        ),
        (
            "earnfm",
            vec![resp(
                "GET",
                "/v2/harvester/view_balance",
                200,
                json!({"data": {}}),
            )],
            "totalBalance field missing — API shape may have changed",
        ),
        (
            "honeygain",
            vec![resp(
                "GET",
                "/api/v1/users/balances",
                200,
                json!({"data": {"payout": {}}}),
            )],
            "usd_cents field missing — API shape may have changed",
        ),
        (
            "iproyal",
            vec![resp(
                "GET",
                "/api/v1/users/me/balance-dashboard",
                200,
                json!({}),
            )],
            "balance field missing — API shape may have changed",
        ),
        (
            "proxyrack",
            vec![resp("POST", "/api/balance", 200, json!({"data": {}}))],
            "balance field missing — API shape may have changed",
        ),
        (
            "repocket",
            vec![resp("GET", "/api/reports/current", 200, json!({}))],
            "centsCredited field missing — API shape may have changed",
        ),
        (
            "salad",
            vec![resp("GET", "/api/v1/profile/balance", 200, json!({}))],
            "currentBalance field missing — API shape may have changed",
        ),
        (
            "traffmonetizer",
            vec![resp(
                "GET",
                "/api/app_user/get_balance",
                200,
                json!({"data": {}}),
            )],
            "balance field missing — API shape may have changed",
        ),
        (
            "packetstream",
            vec![html_resp(
                "/dashboard",
                200,
                Some("/dashboard"),
                "<html>empty</html>",
            )],
            "Could not parse balance from dashboard — page structure may have changed",
        ),
    ];

    for (slug, responses, expected) in cases {
        let out = parse(
            slug,
            Input::new(json!({}), None, Context::default(), responses),
        )
        .unwrap();
        assert_eq!(out.state, State::Error, "{slug}");
        assert_eq!(out.error_kind, Some(ErrorKind::Shape), "{slug}");
        assert_eq!(out.error, expected, "{slug}");
    }
}

#[test]
fn herominers_pools_ask_only_for_their_own_addresses() {
    let pearl = "prl1ppcpm8s8f78yt90tupdfhmtmefncaru4sl07qp8d5c5wwehe82yjqg9v5gu";
    let pearl_v2 = "prl1zpcpm8s8f78yt90tupdfhmtmefncaru4sl07qp8d5c5wwehe82yjqqc4mxh";
    let quantus = "qzjmcQVrYPcP4dUSCJuB7ASpoMbTqnphm2a9VwTbi45v1A3i6";
    let cases = [
        (
            "herominers-prl",
            "PRL",
            vec![pearl.to_owned(), pearl_v2.to_owned()],
            vec![
                pearl.replace("prl1p", "prl1q"), // witness version 0
                pearl.replace("prl1p", "tprl1p"),
                pearl.to_uppercase(),
                format!("{pearl}q"),
                format!("{}b", &pearl[..pearl.len() - 1]), // not in the bech32 alphabet
                format!("kaspa:{}", "q".repeat(61)),
                quantus.to_owned(),
            ],
        ),
        (
            "herominers-quantus",
            "QTC",
            vec![quantus.to_owned()],
            vec![
                quantus[..quantus.len() - 1].to_owned(),
                format!("{quantus}1"),
                quantus.to_uppercase(),
                format!("{}0", &quantus[..quantus.len() - 1]), // not in the base58 alphabet
                "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY".to_owned(), // another SS58 network
                format!("{quantus}.rig"),
                pearl.to_owned(),
            ],
        ),
    ];
    for (slug, currency, accepted, refused) in cases {
        let read = |address: &str, responses| {
            let arguments = json!({"address": address});
            parse(
                slug,
                Input::new(arguments, None, Context::default(), responses),
            )
            .unwrap()
        };
        for address in accepted {
            let body = json!({"stats": {"balance": "0"}});
            let answer = resp("GET", "/api/stats_address", 200, body);
            assert_eq!(
                read(&address, vec![answer]).state,
                State::Reading,
                "{address}"
            );
        }
        for address in refused {
            // No recorded response: a request would fail the parse.
            let output = read(&address, vec![]);
            assert_eq!(output.error_kind, Some(ErrorKind::Auth), "{address}");
            assert_eq!(
                output.error,
                format!("Enter the full {currency} payout address your miner uses on HeroMiners.")
            );
        }
    }
}
