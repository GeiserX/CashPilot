use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_pages_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let app = routes();
    let output = std::path::PathBuf::from(std::env::var_os("RUNNER_TEMP").unwrap()).join("views");
    std::fs::create_dir_all(&output).unwrap();
    let styles = include_str!("../../../../app/static/css/style.css");
    for (path, data, lang) in [
        (
            "catalog",
            include_str!("../../catalog-ui/fixtures/catalog.json"),
            "en",
        ),
        (
            "setup",
            include_str!("../../catalog-ui/fixtures/catalog.json"),
            "es",
        ),
        (
            "fleet",
            include_str!("../../fleet-ui/fixtures/screens.json"),
            "en",
        ),
        (
            "activity",
            include_str!("../../fleet-ui/fixtures/screens.json"),
            "ar",
        ),
        (
            "settings",
            include_str!("../../preferences-ui/fixtures/screens.json"),
            "es",
        ),
        (
            "payouts",
            include_str!("../../preferences-ui/fixtures/screens.json"),
            "en",
        ),
    ] {
        let screen: Value = serde_json::from_str(data).unwrap();
        let req = Request::get(format!("/{path}"))
            .extension(Caller {
                uid: 1,
                role: "owner".to_owned(),
            })
            .extension(Fixture(
                json!({"screen":screen,"preferences":{"language":lang}}),
            ))
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), 200);
        let source = String::from_utf8(
            to_bytes(res.into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(source.contains("class=\"cp-"));
        let page = source.replace(
            "<link rel=\"stylesheet\" href=\"/static/css/style.css\"",
            &format!("<style>{styles}</style><meta name=\"example\""),
        );
        std::fs::write(output.join(format!("{path}.html")), page).unwrap();
    }
}
