//! The host chooses the services tree. The library reads no environment.
use cashpilot_deployment_api::{routes, use_catalog};
use std::io::ErrorKind;

#[test]
fn the_host_chooses_the_catalog_and_the_environment_cannot() {
    // B16 read this variable inside routes() and panicked on a relative path.
    // SAFETY: this test binary has a single test, so no other thread reads the environment.
    unsafe { std::env::set_var("CASHPILOT_REPLAY_SERVICES", "relative/services") };
    assert_eq!(
        use_catalog("relative/services").unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    let _ = routes();
    let services = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    assert_eq!(
        use_catalog(services.canonicalize().unwrap())
            .unwrap_err()
            .kind(),
        ErrorKind::AlreadyExists
    );
}
