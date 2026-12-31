//! Logins as a file in the container (`CASHPILOT_EARNER_SECRETS=file`).
use super::*;
use cashpilot_desktop_native::{secretenv, secretshim, tar};

const KEY: &str = "SIA_PASSWORD";
const PROGRAMS: StartPrograms = StartPrograms {
    amd64: Some(b"the program for amd64"),
    arm64: Some(b"the program for arm64"),
};

/// Made at run time, so that no text here looks like a login.
fn login(n: u32) -> String {
    ["log", "in ", "with a space ", &n.to_string()].concat()
}

/// An update of `sia-hostd` with its login in a file and in its command.
fn spec(value: &str) -> DeploySpec {
    let mut spec = update_spec();
    spec.settle_seconds = 0;
    spec.env.insert(KEY.to_owned(), value.to_owned());
    spec.env.insert("NAME".to_owned(), "box".to_owned());
    spec.command = vec!["-pass".to_owned(), value.to_owned()];
    spec.keys_in_file = vec![KEY.to_owned()];
    spec
}

/// The arguments and the variables that the service gets in the end, as the start program makes
/// them of what Docker holds and of what was copied in.
fn started(state: &Arc<Mutex<MockDaemonState>>, name: &str) -> (Vec<String>, Vec<String>) {
    let g = state.lock().unwrap();
    let made = &g.containers[name];
    assert_eq!(made["Entrypoint"], json!([secretenv::SECRET_SHIM_PATH]));
    let id = made["Id"].as_str().unwrap();
    let (_, handed) = g.handed.iter().find(|(to, _)| to == id).expect("copied");
    let files = tar::read_all(handed).unwrap();
    let vars = secretshim::parse(&files[2].data).unwrap();
    let texts = |v: &Value| -> Vec<String> { serde_json::from_value(v.clone()).unwrap() };
    let args = texts(&made["Cmd"]);
    let args = args.iter().map(|a| secretshim::expand_str(a, &vars));
    let mut env = texts(&made["Env"]);
    env.extend(
        vars.iter()
            .map(|v| format!("{}={}", v.name, String::from_utf8_lossy(&v.value))),
    );
    (args.collect(), env)
}

/// Everything of what the engine did that Docker or a user can read later.
fn readable(state: &Arc<Mutex<MockDaemonState>>, notes: &std::path::Path) -> String {
    let g = state.lock().unwrap();
    let mut all = format!("{:?} {:?}", g.containers, g.requests);
    let mut folders = vec![notes.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            match path.is_dir() {
                true => folders.push(path),
                false => all.push_str(&String::from_utf8_lossy(&std::fs::read(path).unwrap())),
            }
        }
    }
    all
}

#[tokio::test]
async fn a_login_reaches_the_service_and_never_docker() {
    for (machine, user, owner) in [
        ("x86_64", "", (0, 0o400)),
        ("aarch64", "1000:7", (1000, 0o400)),
    ] {
        let (engine, state, _handle, dir) = update_mock().await;
        let engine = engine.with_start_programs(PROGRAMS);
        {
            let mut g = state.lock().unwrap();
            g.architecture = Some(machine.to_owned());
            g.image_user = user.to_owned();
        }
        let said = Mutex::new(String::new());
        let locker = SlugLocker::new();
        let (held, _g) = locker.try_lock("sia-hostd").unwrap();
        let progress = |text: &str| said.lock().unwrap().push_str(text);
        let gate = open_gate();
        let value = login(1);
        let deployed = engine
            .deploy(
                &held,
                &spec(&value),
                gate,
                &progress,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let (args, env) = started(&state, SIA);
        assert_eq!(args, ["/app/run", "-pass", &value]);
        let no_gpu = "NVIDIA_VISIBLE_DEVICES=void".to_owned();
        assert_eq!(
            env,
            ["NAME=box".to_owned(), no_gpu, format!("{KEY}={value}")]
        );
        for text in [readable(&state, dir.path()), said.into_inner().unwrap()] {
            assert!(!text.contains(&value), "{text}");
        }
        assert!(!format!("{deployed:?}").contains(&value));

        let g = state.lock().unwrap();
        assert_eq!(
            g.containers[SIA]["Labels"][secretenv::LABEL_SECRET_KEYS],
            KEY
        );
        assert_eq!(
            g.containers[SIA]["Labels"][secretenv::LABEL_SECRET_ENTRYPOINT],
            "1"
        );
        let files = tar::read_all(&g.handed[0].1).unwrap();
        let program = PROGRAMS.of(normalize_arch_family(machine)).unwrap();
        assert_eq!(files[1].data, program, "{machine}");
        assert_eq!((files[2].uid, files[2].mode), owner);
        let at = |what: &str| g.requests.iter().position(|r| r.contains(what)).unwrap();
        let id = deployed.container_id;
        assert!(at("/containers/create") < at(&format!("{id}/archive")));
        assert!(at(&format!("{id}/archive")) < at(&format!("{id}/start")));
    }
}

/// Nothing is stopped and nothing is made when the login cannot go into a file.
#[tokio::test]
async fn a_refused_deploy_leaves_the_old_container_running() {
    let value = login(1);
    let same = |spec: &mut DeploySpec| {
        spec.env.insert("NAME".to_owned(), value.clone());
    };
    let written = |spec: &mut DeploySpec| spec.command.push(format!("${{{KEY}}}"));
    let null = |spec: &mut DeploySpec| {
        spec.env.insert(KEY.to_owned(), "a\0b".to_owned());
    };
    let entry = |spec: &mut DeploySpec| {
        let hint = json!(["/app/run", value]).to_string();
        spec.labels.insert(LABEL_ENTRYPOINT_HINT.to_owned(), hint);
    };
    type Change<'a> = &'a dyn Fn(&mut DeploySpec);
    let cases: [(Change<'_>, StartPrograms, &str, &str); 7] = [
        (&same, PROGRAMS, "x86_64", "also in NAME"),
        (&written, PROGRAMS, "x86_64", "already holds"),
        (&null, PROGRAMS, "x86_64", "NUL"),
        (&entry, PROGRAMS, "x86_64", "entrypoint"),
        (&|_| {}, StartPrograms::default(), "x86_64", "Not available"),
        (&|_| {}, PROGRAMS, "riscv64", "Not available"),
        (&|_| {}, PROGRAMS, "", "Not available"),
    ];
    for (change, programs, machine, why) in cases {
        let (engine, state, _handle, _dir) = update_mock().await;
        let engine = engine.with_start_programs(programs);
        state.lock().unwrap().architecture = Some(machine.to_owned());
        let mut spec = spec(&value);
        change(&mut spec);
        let asked = engine.prepare_image(&spec, CancellationToken::new()).await;
        for refused in [
            asked.unwrap_err(),
            deploy_gated(&engine, &spec, open_gate()).await.unwrap_err(),
        ] {
            let text = refused.to_string();
            assert!(
                text.contains(why) && !text.contains(&value),
                "{why}: {text}"
            );
        }
        assert_only_the_old_one(&state, "running");
        for never in ["/stop", "/start", "/rename", "/containers/create"] {
            assert_eq!(requests_with(&state, never), 0, "{why}: {never}");
        }
        assert!(!engine.settling.pending(SIA));
    }
}

/// The new container never starts without its file, and the old one comes back.
#[tokio::test]
async fn a_file_that_cannot_be_copied_undoes_the_deploy() {
    let (engine, state, _handle, dir) = update_mock().await;
    let engine = engine.with_start_programs(PROGRAMS);
    state.lock().unwrap().fail_archive_put = true;
    let value = login(1);
    let err = deploy_gated(&engine, &spec(&value), open_gate()).await;
    let text = err.unwrap_err().to_string();
    assert!(
        text.contains("copy logins to") && !text.contains(&value),
        "{text}"
    );
    assert_only_the_old_one(&state, "running");
    assert_eq!(requests_with(&state, "/cid-0001/start"), 0);
    assert!(!readable(&state, dir.path()).contains(&value));
}

/// A container of an earlier Desktop version with its login in a file, as Docker shows it.
fn earlier(program: &str) -> Value {
    let mut old = desktop_container("old-1", SIA, "sha256:old", "running");
    old["Entrypoint"] = json!([program]);
    old["Cmd"] = json!(["/app/run", "-pass", format!("${{{KEY}}}")]);
    old["Env"] = json!(["NAME=box"]);
    old["Labels"][secretenv::LABEL_SECRET_KEYS] = json!(KEY);
    old["Labels"][secretenv::LABEL_SECRET_ENTRYPOINT] = json!("1");
    old
}

#[tokio::test]
async fn one_of_an_earlier_version_is_seen_as_the_service_that_it_starts() {
    let (engine, state, _handle, _dir) = update_mock().await;
    for (program, keys, entrypoint) in [
        (secretenv::SECRET_SHIM_PATH, &["NAME", KEY][..], "/app/run"),
        // Labels alone do not make it one.
        ("/another", &["NAME"], "/another"),
    ] {
        let old = earlier(program);
        state.lock().unwrap().containers.insert(SIA.to_owned(), old);
        let cancel = CancellationToken::new();
        let shapes = engine.container_shapes(cancel.clone()).await.unwrap();
        assert_eq!(shapes[0].env_keys, keys);
        assert_eq!(shapes[0].entrypoint, [entrypoint]);
        let seen = engine.inspect("sia-hostd", 1, cancel).await.unwrap();
        assert_eq!(seen.env_keys, keys);
        let catalog = CatalogDockerSpec {
            entrypoint: vec!["/app/run".to_owned()],
            env: serde_json::from_value(json!([{"key": KEY, "default": "x"}])).unwrap(),
            ..CatalogDockerSpec::default()
        };
        let drift = shape_drift(&catalog, &shapes[0], "");
        assert_eq!(
            drift.is_empty(),
            program == secretenv::SECRET_SHIM_PATH,
            "{drift:?}"
        );
    }
}

/// An image update makes a new container with the login of now. One that ends in its check goes,
/// and the old one runs again as it was.
#[tokio::test]
async fn an_update_keeps_the_login_and_its_undo_brings_the_old_one_back() {
    for ends in [false, true] {
        let (engine, state, _handle, dir) = update_mock().await;
        let engine = engine.with_start_programs(PROGRAMS);
        let old = earlier(secretenv::SECRET_SHIM_PATH);
        {
            let mut g = state.lock().unwrap();
            g.containers.insert(SIA.to_owned(), old.clone());
            g.exits_image = ends.then(|| "sha256:new".to_owned());
        }
        let value = login(2);
        let mut spec = spec(&value);
        spec.settle_seconds = 1;
        spec.expect_image = Some("sha256:new".to_owned());
        let done = deploy_gated(&engine, &spec, open_gate()).await;
        if ends {
            assert!(is_image_update_undone(&done.unwrap_err()));
            assert_only_the_old_one(&state, "running");
            let g = state.lock().unwrap();
            for same in ["Entrypoint", "Cmd", "Env", "Labels"] {
                assert_eq!(g.containers[SIA][same], old[same], "{same}");
            }
        } else {
            done.unwrap();
            assert_eq!(started(&state, SIA).0, ["/app/run", "-pass", &value]);
            assert_eq!(state.lock().unwrap().containers.len(), 1);
        }
        assert!(!readable(&state, dir.path()).contains(&value));
    }
}

/// The app ends between the create and the copy. The next start of the app removes what was made.
#[tokio::test]
async fn one_without_its_file_is_removed_after_a_hard_end() {
    let (engine, state, _handle, dir) = update_mock().await;
    let engine = engine.with_start_programs(PROGRAMS);
    let hold = Some(("/archive".into(), std::time::Duration::from_secs(60)));
    state.lock().unwrap().hold = hold;
    let value = login(3);
    let spec = spec(&value);
    // The deploy is dropped as soon as the copy is asked for, however slow this machine is.
    let copying = async {
        while requests_with(&state, "/archive") == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        done = deploy_gated(&engine, &spec, open_gate()) => {
            panic!("the copy was not waited for: {done:?}")
        }
        () = copying => {}
    }
    state.lock().unwrap().hold = None;
    assert_eq!(state.lock().unwrap().containers[SIA]["Status"], "created");
    assert!(!readable(&state, dir.path()).contains(&value));

    let next = engine.clone();
    next.set_settling_dir(dir.path().to_path_buf());
    recover(&next, open_gate()).await.unwrap();
    assert_only_the_old_one(&state, "running");
    assert_eq!(requests_with(&state, "/cid-0001/start"), 0);
}
