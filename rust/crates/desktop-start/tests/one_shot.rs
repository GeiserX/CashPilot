//! The container that writes the filter of the LAN fence runs alone, and never stays behind.

mod support;

use cashpilot_desktop_app::ContainerError;
use cashpilot_docker_engine::fence::OneShot;
use cashpilot_docker_engine::{DockerEngine, ResolveEnv};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use support::docker::{AFTER, FakeDocker, LONG};
use support::*;
use tokio_util::sync::CancellationToken;

const NAME: &str = "cashpilot-fence";

fn helper() -> OneShot {
    OneShot {
        name: NAME,
        label: ("cashpilot.probe", "fence"),
        body: json!({"Image": "example/helper:1", "Labels": {"cashpilot.probe": "fence"}}),
        limit: LONG,
        patience: LONG,
        in_use: |c: &Value| c["State"]["Running"] == true,
        started: Arc::default(),
    }
}

async fn engine(docker: &FakeDocker) -> (DockerEngine, String) {
    let engine = parts(docker.port, Arc::new(keychain())).engine;
    let (on, _) = engine.engine_now(&CancellationToken::new()).await.unwrap();
    (engine, on)
}

#[tokio::test]
async fn a_helper_is_removed_after_each_end() {
    let docker = FakeDocker::new("ENGINE-1");
    let (engine, on) = engine(&docker).await;
    let printed = engine.run_one_shot(helper(), &on, ()).await.unwrap();
    assert!(printed.contains("nftables"), "{printed}");
    assert_eq!(docker.id(NAME), None);

    for refused in ["/start", "/wait", "/logs"] {
        docker.refuse(refused);
        assert!(engine.run_one_shot(helper(), &on, ()).await.is_err());
        docker.refuse_nothing();
        assert_eq!(docker.id(NAME), None, "after {refused}");
    }
}

/// Who asked for it gave up. The work it was for counts until it is gone.
#[tokio::test]
async fn a_helper_that_nobody_waits_for_is_removed() {
    let docker = FakeDocker::new("ENGINE-1");
    let (engine, on) = engine(&docker).await;
    docker.hold("/wait");
    docker.hold("DELETE");
    let work = Arc::new(());
    let asked = {
        let (engine, on, work) = (engine.clone(), on.clone(), Arc::clone(&work));
        tokio::spawn(async move { engine.run_one_shot(helper(), &on, work).await })
    };
    docker.arrived("/wait").await;
    asked.abort();
    docker.arrived("DELETE").await;
    assert_eq!(Arc::strong_count(&work), 2);
    docker.let_go("DELETE");
    until("the end of the work", || Arc::strong_count(&work) == 1).await;
    assert_eq!(docker.id(NAME), None);
}

/// Who asked for it gave up while Docker made it. It never runs, and it is gone before the work
/// ends.
#[tokio::test]
async fn a_helper_that_was_being_made_is_removed_too() {
    let docker = FakeDocker::new("ENGINE-1");
    let (engine, on) = engine(&docker).await;
    let create = format!("{AFTER}/containers/create");
    docker.hold(&create);
    let work = Arc::new(());
    let asked = {
        let (engine, on, work) = (engine.clone(), on.clone(), Arc::clone(&work));
        tokio::spawn(async move { engine.run_one_shot(helper(), &on, work).await })
    };
    docker.arrived(&create).await;
    asked.abort();
    assert!(asked.await.is_err());
    // Time in which it could end without its helper.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        Arc::strong_count(&work),
        2,
        "it did not wait for its helper"
    );
    docker.let_go(&create);
    until("the end of the work", || Arc::strong_count(&work) == 1).await;
    assert_eq!(docker.id(NAME), None);
    assert!(!docker.asked("/start"));
}

/// Its time begins with the request that starts it: it can run before Docker answers that.
#[tokio::test]
async fn the_start_of_a_helper_takes_from_its_time() {
    let docker = FakeDocker::new("ENGINE-1");
    let (engine, on) = engine(&docker).await;
    let short = |seconds| OneShot {
        limit: Duration::from_secs(seconds),
        ..helper()
    };
    let start = format!("{AFTER}/start");
    docker.hold(&start);
    docker.hold("/wait");
    let began = std::time::Instant::now();
    let late = async {
        docker.arrived(&start).await;
        tokio::time::sleep(Duration::from_secs(4)).await;
        docker.let_go(&start);
    };
    let (ran, ()) = tokio::join!(engine.run_one_shot(short(5), &on, ()), late);
    assert!(ran.is_err());
    let took = began.elapsed();
    assert!(took < Duration::from_secs(8), "{took:?}");
    assert_eq!(docker.id(NAME), None);

    docker.hold("/start");
    let began = std::time::Instant::now();
    assert!(engine.run_one_shot(short(1), &on, ()).await.is_err());
    let took = began.elapsed();
    assert!(took < Duration::from_secs(8), "{took:?}");
}

/// Docker does not say which container has the name, so nothing is removed by that name.
#[tokio::test]
async fn a_helper_without_an_id_is_not_removed_by_its_name() {
    let docker = FakeDocker::new("ENGINE-1");
    let (engine, on) = engine(&docker).await;
    let theirs = json!({"Labels": {"cashpilot.probe": "fence"}, "Id": ""});
    docker.add(NAME, "", "exited", theirs);
    let refused = engine.run_one_shot(helper(), &on, ()).await.unwrap_err();
    assert!(refused.to_string().contains("no ID"), "{refused}");
    assert_eq!(docker.changes(0), Vec::<String>::new());
}

#[tokio::test]
async fn a_helper_waits_for_the_one_of_another_process() {
    let docker = FakeDocker::new("ENGINE-1");
    let (engine, on) = engine(&docker).await;
    let theirs = json!({"Labels": {"cashpilot.probe": "fence"}});
    docker.add(NAME, "", "running", theirs);
    let ours = tokio::spawn(async move { engine.run_one_shot(helper(), &on, ()).await });
    let looks = || {
        let all = docker.requests();
        let look = format!("GET /containers/{NAME}/json");
        all.iter().filter(|r| **r == look).count()
    };
    until("a second look", || looks() > 1).await;
    assert_eq!(docker.changes(0), Vec::<String>::new());
    docker.set_status(NAME, "exited");
    ours.await.unwrap().unwrap();
    assert_eq!(docker.id(NAME), None);
}

/// A container of somebody else with the name stays as it is.
#[tokio::test]
async fn a_container_of_somebody_else_is_not_touched() {
    let docker = FakeDocker::new("ENGINE-1");
    let (engine, on) = engine(&docker).await;
    docker.add(NAME, "", "exited", json!({}));
    let ran = engine.run_one_shot(helper(), &on, ()).await;
    assert!(matches!(ran, Err(ContainerError::Conflict(_))), "{ran:?}");
    assert_eq!(docker.status(NAME).unwrap(), "exited");
    let all = docker.changes(0);
    assert!(
        all.iter().all(|r| r.contains("/containers/create")),
        "{all:#?}"
    );
}

/// The filter is for the network of one Docker, and it is not written on another one.
#[tokio::test]
async fn a_helper_does_not_run_on_another_docker() {
    let docker = FakeDocker::new("ENGINE-1");
    let (engine, on) = engine(&docker).await;
    docker.set_id("ENGINE-2");
    let ran = tokio::time::timeout(
        Duration::from_secs(60),
        engine.run_one_shot(helper(), &on, ()),
    );
    assert!(ran.await.unwrap().is_err());
    assert_eq!(docker.changes(0), Vec::<String>::new());
}

/// The user installs Docker, or chooses another one, while the app runs.
#[tokio::test]
async fn a_docker_that_is_chosen_later_is_found() {
    let home = tempfile::tempdir().unwrap();
    let engine = DockerEngine::found_in(ResolveEnv {
        home: Some(home.path().to_owned()),
        default_socket: home.path().join("no-docker"),
        ..ResolveEnv::default()
    });
    assert!(engine.engine_now(&CancellationToken::new()).await.is_err());
    let docker = FakeDocker::new("ENGINE-1");
    let config = home.path().join(".docker");
    // Docker names the folder of a context by the SHA-256 of its name.
    let of = "79891e980747ffbd21e690297394efe764fa56d7e37750f800879fbb2d34571a";
    let context = config.join("contexts/meta").join(of);
    std::fs::create_dir_all(&context).unwrap();
    let host = format!("tcp://127.0.0.1:{}", docker.port);
    let meta = json!({"Name": "trial", "Endpoints": {"docker": {"Host": host}}});
    std::fs::write(context.join("meta.json"), meta.to_string()).unwrap();
    let chosen = json!({"currentContext": "trial"});
    std::fs::write(config.join("config.json"), chosen.to_string()).unwrap();
    engine.engine_now(&CancellationToken::new()).await.unwrap();
}
