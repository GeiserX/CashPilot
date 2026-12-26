//! Ignored real Docker trial. Only a scratch cp-trial Colima VM or a fresh GitHub-hosted
//! Linux runner. Run this binary directly with a new HOME, explicit CASHPILOT_TRIAL_DOCKER
//! and no Docker environment overrides. All workers check the empty engine before setup.
#![cfg(any(target_os = "macos", target_os = "linux"))]

mod support;

use cashpilot_desktop_runtime::turn::{HelperLock, WorkTurn};
use cashpilot_desktop_services::{CustomDefinition, CustomEnv};
use cashpilot_desktop_services::{
    DesktopCatalogProvider,
    lifecycle::{DeployOptions, RemovalRequest},
};
use cashpilot_desktop_start::deploy::Choice;
use cashpilot_docker_engine::{DockerEngine, ResolveEnv};
use serde_json::Value;
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use support::{Started, keychain, options, parts, with_parts};
use tokio::runtime::Handle;

const IMAGE: &str = "alpine:3.21.3";
const HOST: &str = "CASHPILOT_TRIAL_DOCKER";
const NET: &str = "cashpilot-isolated";
const SERVICE: &str = "cashpilot-trial";
const COPY: &str = "cashpilot-trial-2";
type Check = Result<(), String>;

fn check(ok: bool, reason: impl Into<String>) -> Check {
    if ok { Ok(()) } else { Err(reason.into()) }
}

// These are also the assertions used on the unmodified app below.
fn red(case: u8, check: Check) -> Check {
    match check {
        Err(why) => {
            println!("CONTROL {case} RED: {why}");
            Ok(())
        }
        Ok(()) => Err(format!("control {case} missed a broken condition")),
    }
}

const LINUX: bool = cfg!(target_os = "linux");
const DOCKER: &str = if LINUX {
    "/usr/bin/docker"
} else {
    "/opt/homebrew/bin/docker"
};

fn hosted() -> bool {
    LINUX
        && env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
        && env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted")
}

fn disk() {
    if LINUX {
        return;
    }
    let out = Command::new("df")
        .args(["-m", "/System/Volumes/Data"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let free: u64 = text
        .lines()
        .nth(1)
        .unwrap()
        .split_whitespace()
        .nth(3)
        .unwrap()
        .parse()
        .unwrap();
    assert!(free >= 10240, "STOP: internal disk has {free} MiB free");
}

struct Trial {
    host: String,
    machine: PathBuf,
    id: String,
    data: PathBuf,
}

fn run(cmd: &mut Command) -> Result<String, String> {
    let out = cmd.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "{cmd:?}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8(out.stdout).unwrap().trim().to_owned())
}

fn helper_volumes(c: &Value) -> Vec<String> {
    c["Mounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["Name"].as_str().map(str::to_owned))
        .collect()
}

struct Window(Started, WorkTurn);
impl std::ops::Deref for Window {
    type Target = Started;
    fn deref(&self) -> &Started {
        &self.0
    }
}
impl Window {
    async fn close(self) {
        self.0.close().await;
        drop(self.1);
    }
}
impl Trial {
    fn new() -> Self {
        let host = env::var(HOST).expect("CASHPILOT_TRIAL_DOCKER is required");
        assert!(env::var_os("DOCKER_HOST").is_none() && env::var_os("DOCKER_CONTEXT").is_none());
        let path = host.strip_prefix("unix://").expect("only a local socket");
        let machine = if LINUX {
            assert!(hosted(), "REFUSED: requires GitHub-hosted Linux runner");
            assert_eq!(path, "/var/run/docker.sock");
            assert_eq!(
                fs::canonicalize(path).unwrap(),
                Path::new("/run/docker.sock")
            );
            PathBuf::new()
        } else {
            let dir = PathBuf::from(
                path.strip_suffix("/.colima/cp-trial/docker.sock")
                    .expect("only cp-trial"),
            );
            assert_eq!(dir.parent(), Some(Path::new("/Volumes/Data/scratch")));
            assert!(
                dir.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("cpt.")
            );
            assert_eq!(
                fs::canonicalize(path).unwrap(),
                Path::new(path),
                "no socket aliases"
            );
            dir
        };
        let home = PathBuf::from(env::var_os("HOME").unwrap());
        let root = if LINUX {
            PathBuf::from(env::var_os("RUNNER_TEMP").unwrap())
        } else {
            PathBuf::from("/Volumes/Data/scratch")
        };
        assert_eq!(home.parent(), Some(root.as_path()));
        assert!(
            home.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("cpapp.")
        );
        assert_eq!(home.canonicalize().unwrap(), home);
        if env::var_os("CASHPILOT_TRIAL_WORKER").is_none() {
            assert!(
                fs::read_dir(&home).unwrap().next().is_none(),
                "HOME must be empty"
            );
        }
        let mut t = Self {
            host,
            machine,
            id: String::new(),
            data: home.join("trial-data"),
        };
        disk();
        t.id = t.identity().unwrap();
        let all = t.d(&["ps", "-aq", "--no-trunc"]).unwrap();
        assert!(all.is_empty(), "REFUSED: engine already has containers");
        println!("Checked empty trial engine {}", t.id);
        t
    }

    fn d(&self, args: &[&str]) -> Result<String, String> {
        run(Command::new(DOCKER)
            .env("PATH", "/usr/bin:/bin")
            .env("DOCKER_CONFIG", self.data.parent().unwrap().join(".docker"))
            .args(["--host", &self.host])
            .args(args))
    }

    fn identity(&self) -> Result<String, String> {
        let info = self.d(&["info", "--format", "{{.Name}} {{.ID}}"])?;
        let (name, id) = info.split_once(' ').ok_or("invalid Docker info")?;
        check(
            (hosted() || (!LINUX && name == "colima-cp-trial")) && !id.is_empty(),
            format!("REFUSED: wrong engine {name}"),
        )?;
        Ok(id.to_owned())
    }

    fn vm(&self, args: &[&str]) -> Result<String, String> {
        disk();
        if LINUX {
            check(hosted(), "lost runner guard")?;
            return run(Command::new(args[0]).args(&args[1..]));
        }
        run(Command::new("/opt/homebrew/bin/colima")
            .env_clear()
            .env("PATH", "/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin")
            .env("USER", env::var_os("USER").unwrap())
            .env("HOME", &self.machine)
            .env("DOCKER_CONFIG", self.machine.join(".docker"))
            .args(["ssh", "--profile", "cp-trial", "--"])
            .args(args))
    }

    fn pid(&self) -> Result<String, String> {
        self.vm(&[
            "systemctl",
            "show",
            "-p",
            "MainPID",
            "--value",
            "docker.service",
        ])
    }

    fn down(&self) -> Result<String, String> {
        check(self.identity()? == self.id, "engine changed")?;
        let before = self.pid()?;
        self.vm(&[
            "sudo",
            "-n",
            "systemctl",
            "stop",
            "docker.socket",
            "docker.service",
        ])?;
        check(
            self.pid()? == "0" && self.identity().is_err(),
            "daemon still reachable",
        )?;
        Ok(before)
    }

    fn up(&self, before: &str) -> Check {
        self.vm(&["sudo", "-n", "systemctl", "restart", "docker"])?;
        self.verify_restart(before)
    }

    fn restart(&self) -> Check {
        check(self.identity()? == self.id, "engine changed")?;
        let before = self.pid()?;
        self.vm(&["sudo", "-n", "systemctl", "restart", "docker"])?;
        self.verify_restart(&before)
    }

    fn verify_restart(&self, before: &str) -> Check {
        let after = self.pid()?;
        println!("Docker daemon {before} -> {after}");
        check(
            before != after && after != "0" && self.identity()? == self.id,
            "daemon did not restart on same engine",
        )
    }

    fn start(&self) -> Result<(Window, DockerEngine), String> {
        // Reuse only the fixture catalog plumbing, fake keychain, registrar and offline providers.
        // Neither constructor opens a socket. Install the trial engine before Desktop::new.
        let mut p = parts(0, Arc::new(keychain()));
        // The explicit host in this private resolver snapshot disables fallback candidates.
        p.engine = DockerEngine::found_in(ResolveEnv {
            vars: [("DOCKER_HOST".to_owned(), self.host.clone())].into(),
            ..Default::default()
        });
        let engine = p.engine.clone();
        check(
            engine.endpoint().map_err(|e| e.to_string())?.target.key() == self.host,
            "wrong resolved address",
        )?;
        p.round = Duration::from_secs(2);
        // The exact shipped log rule, including its exclusion, count and window.
        // The image and the traffic remain synthetic.
        let proxybase = include_str!("../../../../services/bandwidth/proxybase.yml");
        let section = proxybase
            .split_once("  health_signals:\n")
            .unwrap()
            .1
            .split_once("\nrequirements:")
            .unwrap()
            .0;
        let gated = format!("  fence_gated: true\n  health_signals:\n{section}\n");
        let files = ["trial", "guard", "replace", "direct", "probe", "solo", "occupied", "stuck", "unfiltered", "retry"].map(|slug| {
            let extra = match slug {
                "occupied" => "  entrypoint: [sleep, '3600']\n  ports: ['127.0.0.1:18097:18097']\n",
                "stuck" | "unfiltered" => gated.as_str(),
                "retry" | "guard" => "  fence_gated: true\n",
                "trial" => "  entrypoint: [sleep]\n  health_signals:\n    - pattern: 'trial idle'\n      means: 'Trial idle.'\n      state: idle\n",
                _ => "  entrypoint: [sleep, '3600']\n",
            };
            (PathBuf::from(format!("{slug}.yml")), format!(
                "name: {slug}\nslug: {slug}\ncategory: bandwidth\nstatus: active\ndescription: Trial\nshort_description: Trial\ndocker:\n  image: {IMAGE}\n{extra}"))
        });
        let files = files
            .iter()
            .map(|(path, text)| (path.clone(), text.as_bytes()));
        let cat = cashpilot_catalog::Catalog::load_entries(files, None).unwrap();
        assert!(cat.diagnostics().is_empty(), "{:?}", cat.diagnostics());
        p.catalog = Arc::new(DesktopCatalogProvider::new(Arc::new(cat)));
        fs::create_dir_all(&self.data).map_err(|e| e.to_string())?;
        let turn = WorkTurn::for_window(&self.data, Duration::ZERO, &|| false)
            .map_err(|e| format!("turn {e:?}"))?;
        let app = with_parts(p);
        app.desktop
            .start(options(&self.data, false), &Handle::current(), &turn)?;
        Ok((Window(app, turn), engine))
    }

    async fn ready(&self, app: &Started, engine: &DockerEngine) -> Check {
        let until = Instant::now() + Duration::from_secs(45);
        loop {
            if matches!(engine.engine_now().await, Ok((_, false)))
                && app.desktop.services.container_cli().await == "docker"
            {
                return Ok(());
            }
            check(
                Instant::now() < until,
                format!("no first pass: {:?}", app.events.errors()),
            )?;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn open(&self) -> Result<Window, String> {
        check(self.identity()? == self.id, "engine changed")?;
        let (app, engine) = self.start()?;
        if let Err(e) = self.ready(&app, &engine).await {
            app.close().await;
            return Err(e);
        }
        Ok(app)
    }

    async fn address(&self) -> Check {
        let app = self.open().await?;
        println!("live address resolved and first pass finished");
        app.close().await;
        let pid = self.down()?;
        let (app, engine) = match self.start() {
            Ok(pair) => pair,
            Err(e) => {
                self.up(&pid)?;
                return Err(e);
            }
        };
        let offline = app.desktop.services.container_cli().await;
        let absent = engine.engine_now().await.is_err();
        self.up(&pid)?;
        check(
            offline.is_empty() && absent,
            "offline engine reported available",
        )?;
        let ready = self.ready(&app, &engine).await;
        app.close().await;
        ready
    }

    fn inspect(&self, name: &str) -> Result<Value, String> {
        let raw = self.d(&["container", "inspect", "--format", "{{json .}}", name])?;
        serde_json::from_str(&raw).map_err(|e| e.to_string())
    }

    fn status(&self, name: &str, expected: &str) -> Check {
        let c = self.inspect(name)?;
        check(
            c["State"]["Status"] == expected,
            format!("{name}: expected {expected}, got {}", c["State"]["Status"]),
        )
    }

    fn managed(&self, slug: &str, instance: u32, extra: &[&str]) -> Result<String, String> {
        let suffix = if instance > 1 {
            format!("-{instance}")
        } else {
            String::new()
        };
        let name = format!("cashpilot-{slug}{suffix}");
        let service = format!("cashpilot.service={slug}");
        let copy = format!("cashpilot.instance={instance}");
        let mut args = vec![
            "run",
            "-d",
            "--name",
            &name,
            "--init",
            "--stop-timeout",
            "3",
            "--label",
            "cashpilot.managed=true",
            "--label",
            "cashpilot.runtime=existing-docker",
            "--label",
            &service,
            "--label",
            &copy,
        ];
        args.extend_from_slice(extra);
        if matches!(slug, "stuck" | "unfiltered") {
            args.extend([IMAGE, "sh", "-c", "i=0; while [ $i -lt 120 ]; do echo retrying in 5 seconds; i=$((i+1)); done; exec sleep 3600"]);
        } else if slug == "trial" && instance == 1 {
            args.extend([IMAGE, "sh", "-c", "echo trial idle && exec sleep 3600"]);
        } else {
            args.extend([IMAGE, "sleep", "3600"]);
        }
        self.d(&args)
    }

    async fn board(&self, app: &Started, expected: &str, copy: &str, stopped: bool) -> Check {
        self.status(SERVICE, expected)?;
        self.status(COPY, copy)?;
        app.desktop.refresh_deployments().await?;
        let mut s = app.desktop.earnings.get_app_state().await?;
        app.desktop.fill_dashboard(&mut s).await?;
        let main = s
            .deployments
            .iter()
            .find(|d| d.slug == "trial")
            .ok_or("missing main")?;
        let copies = s.copies.get("trial").ok_or("missing copies")?;
        let inspected = self.inspect(SERVICE)?;
        let drift = s.drift.get("trial");
        let health = s.health.get("trial");
        println!(
            "dashboard {} copies={} status={} health={health:?} producer={:?} drift={drift:?}",
            main.status,
            copies.len(),
            copies.first().map(|c| c.status.as_str()).unwrap_or("none"),
            s.producer_states.get("trial")
        );
        check(
            main.status == expected
                && !main.container_id.is_empty()
                && inspected["Id"]
                    .as_str()
                    .unwrap()
                    .starts_with(&main.container_id),
            "wrong deployment state or id",
        )?;
        check(
            copies.len() == 1 && copies[0].instance == 2 && copies[0].status == copy,
            "wrong copy",
        )?;
        check(
            inspected["Config"]["Entrypoint"].is_null()
                && drift.is_some_and(|v| v.iter().any(|d| d == "entrypoint differs from catalog")),
            "missing entrypoint drift",
        )?;
        check(
            self.d(&["logs", SERVICE])?.contains("trial idle")
                && s.producer_states.get("trial").is_some_and(|v| {
                    v["slug"] == "trial"
                        && v["state"]
                            == if expected == "running" {
                                "idle"
                            } else {
                                "not-checked"
                            }
                }),
            "producer health disagrees with container state or log signal",
        )?;
        if stopped {
            check(
                health.is_some_and(|h| h["stops"] == 1),
                "stop absent from health",
            )?;
        }
        Ok(())
    }

    async fn lifecycle(&self) -> Check {
        self.managed(
            "trial",
            1,
            &["--restart", "unless-stopped", "-v", "trial-data:/data"],
        )?;
        self.managed("trial", 2, &["--restart", "unless-stopped"])?;
        let app = self.open().await?;
        let done = async {
            self.board(&app, "running", "running", false).await?;
            red(2, self.status(SERVICE, "exited"))?;
            app.desktop.stop_service("trial").await?;
            self.board(&app, "exited", "running", true).await?;
            app.desktop.stop_service_copy("trial", 2).await?;
            self.board(&app, "exited", "exited", false).await?;
            app.desktop.start_service("trial").await?;
            self.board(&app, "running", "exited", false).await?;
            app.desktop.start_service_copy("trial", 2).await?;
            let before = self.inspect(SERVICE)?;
            app.desktop.restart_service("trial").await?;
            let after = self.inspect(SERVICE)?;
            check(
                before["Id"] == after["Id"]
                    && before["State"]["StartedAt"] != after["State"]["StartedAt"],
                "restart did not change start time in place",
            )?;
            self.board(&app, "running", "running", false).await?;
            app.desktop.stop_service("trial").await
        }
        .await;
        app.close().await;
        done?;
        let app = self.open().await?;
        let done = self.board(&app, "exited", "running", false).await;
        app.close().await;
        done
    }

    fn volumes(&self) -> Result<Vec<String>, String> {
        let all = self.d(&["volume", "ls", "-q"])?;
        let mut names: Vec<_> = all.lines().map(str::to_owned).collect();
        names.sort();
        Ok(names)
    }

    fn volumes_are(&self, want: &[&str]) -> Check {
        let until = Instant::now() + Duration::from_secs(8);
        let mut logged = false;
        loop {
            let got = self.volumes()?;
            if got == want {
                return Ok(());
            }
            let unexpected_named = got.iter().any(|s| {
                !want.contains(&s.as_str())
                    && (s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
            });
            if unexpected_named
                || !want.iter().all(|s| got.iter().any(|v| v == s))
                || Instant::now() >= until
            {
                return Err(format!("volumes {got:?}, expected {want:?}"));
            }
            // A concurrent fence pass can create a short-lived anonymous mount.
            // Only pass on exact equality. A leaked volume times out red.
            if !logged {
                println!(
                    "transient volume check {got:?}, helper mounts {:?}",
                    self.inspect("cashpilot-fence").map(|c| helper_volumes(&c))
                );
                logged = true;
            }
            std::thread::sleep(Duration::from_millis(120));
        }
    }

    fn foreign(&self, id: &str) -> Check {
        let c = self.inspect("outsider")?;
        check(
            c["Id"] == id
                && c["HostConfig"]["RestartPolicy"]["Name"] == "always"
                && c["State"]["Running"] == true
                && c["Mounts"][0]["Name"] == "foreign"
                && self.d(&["exec", "outsider", "cat", "/data/marker"])? == "untouched",
            "foreign container or data changed",
        )
    }

    async fn removal(&self, app: &Started, id: &str) -> Check {
        let d = &app.desktop;
        let plan = d.plan_service_removal("trial").await?;
        check(
            !plan.fingerprint.is_empty() && plan.volumes.iter().any(|m| m.source == "trial-data"),
            "missing volume in preview",
        )?;
        let mut ask = RemovalRequest {
            confirmed: plan.fingerprint,
            check_volumes: Some(vec!["trial-data".into()]),
            ..Default::default()
        };
        let third = self.managed("trial", 3, &[])?;
        let listed = || {
            self.d(&[
                "ps",
                "-a",
                "--filter",
                "label=cashpilot.service=trial",
                "--format",
                "{{.ID}} {{.State}} {{.Names}}",
            ])
        };
        let before = listed()?;
        let stale = d.remove_service_report("trial", &ask).await;
        check(stale.is_err(), "accepted plan without copy 3")?;
        println!("stale plan refused: {:?}", stale.err());
        check(before == listed()?, "stale confirmation changed containers")?;
        self.volumes_are(&["foreign", "trial-data"])?;
        let plan = d.plan_service_removal("trial").await?;
        let mut taken: Vec<_> = plan.taken.iter().map(|c| c.id.clone()).collect();
        taken.sort();
        let mut expected = vec![
            self.inspect(SERVICE)?["Id"].as_str().unwrap().to_owned(),
            self.inspect(COPY)?["Id"].as_str().unwrap().to_owned(),
            third,
        ];
        expected.sort();
        check(
            taken == expected,
            "preview did not include exactly the three ids",
        )?;
        ask.confirmed = plan.fingerprint;
        let kept = d.remove_service_report("trial", &ask).await?;
        check(
            kept.checked && kept.volumes_present == ["trial-data"],
            "kept volume report",
        )?;
        self.volumes_are(&["foreign", "trial-data"])?;
        check(
            self.d(&[
                "ps",
                "-aq",
                "--no-trunc",
                "--filter",
                "label=cashpilot.service=trial",
            ])?
            .is_empty(),
            "copy remained",
        )?;
        self.foreign(id)?;
        self.managed("trial", 1, &["-v", "trial-data:/data"])?;
        let plan = d.plan_service_removal("trial").await?;
        check(
            plan.volumes.len() == 1
                && plan.volumes[0].source == "trial-data"
                && plan.left_when_kept == ["trial-data"]
                && plan.left_when_deleted.is_empty()
                && !plan.keeps_data,
            "wrong deletion preview",
        )?;
        ask.confirmed = plan.fingerprint;
        ask.delete_data = true;
        red(3, self.volumes_are(&["foreign"]))?;
        let deleted = d.remove_service_report("trial", &ask).await?;
        check(
            deleted.checked && deleted.volumes_present.is_empty(),
            "deleted volume report",
        )?;
        self.volumes_are(&["foreign"])?;
        check(
            self.d(&["ps", "-aq", "--filter", "label=cashpilot.service=trial"])?
                .is_empty(),
            "main remained",
        )?;
        self.foreign(id)
    }

    async fn reconcile(&self, app: &Started, expected: &str) -> Check {
        let fence = &app.engines().lan_fence;
        let status = fence
            .reconcile(app.cancellation_token())
            .await
            .map_err(|e| e.to_string())?;
        println!("fence {status:?}");
        check(
            status.state == expected,
            format!("fence expected {expected}, got {status:?}"),
        )?;
        if expected == "applied" {
            let network = self.d(&["network", "inspect", "-f", "{{.Id}}", NET])?;
            check(status.network_id == network, "wrong filtered network")?;
        }
        Ok(())
    }

    fn lan(&self, from: &str, url: &str) -> Result<bool, String> {
        let out = Command::new(DOCKER)
            .env("PATH", "/usr/bin:/bin")
            .env("DOCKER_CONFIG", self.data.parent().unwrap().join(".docker"))
            .args([
                "--host", &self.host, "exec", from, "wget", "-T", "3", "-O", "-", url,
            ])
            .output()
            .map_err(|e| e.to_string())?;
        let error = String::from_utf8_lossy(&out.stderr);
        if out.status.success() {
            check(out.stdout == b"trial-lan\n", "unexpected LAN response")?;
            return Ok(true);
        }
        check(
            error.contains("timed out"),
            format!("invalid LAN probe: {error}"),
        )?;
        Ok(false)
    }

    fn blocked(&self, source: &str, url: &str) -> Check {
        check(
            self.lan("outsider", url)?,
            "LAN listener unreachable by control",
        )?;
        check(
            !self.lan(source, url)?,
            "fenced container reached the LAN listener",
        )?;
        let reply = self.d(&[
            "exec",
            source,
            "wget",
            "-T",
            "8",
            "-qO-",
            "http://example.com/",
        ])?;
        check(
            reply.contains("Example Domain"),
            "internet response missing",
        )?;
        println!("outsider reached {url}, {source} timed out, example.com returned Example Domain");
        Ok(())
    }

    async fn fence(&self, app: &Started) -> Check {
        self.reconcile(app, "applied").await?;
        let url = self.listener()?;
        self.fence_probes(app, url).await
    }
    fn listener(&self) -> Result<String, String> {
        let ip = self.d(&[
            "network",
            "inspect",
            "-f",
            "{{(index .IPAM.Config 0).Gateway}}",
            "bridge",
        ])?;
        let addr: std::net::Ipv4Addr = ip.parse().map_err(|_| "invalid bridge")?;
        check(addr.is_private(), "need private guest bridge")?;
        let url = format!("http://{ip}:18083/");
        self.d(&[
            "run",
            "-d",
            "--restart",
            "always",
            "--name",
            "listener",
            "--network",
            "host",
            IMAGE,
            "sh",
            "-c",
            // The Alpine base image includes nc, but no HTTP server. Bind only the VM's
            // bridge gateway and return one fixed HTTP response, ignoring all input.
            &format!(r"while :; do printf 'HTTP/1.0 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\ntrial-lan\n' | nc -l -s {ip} -p 18083 >/dev/null || exit 1; done"),
        ])?;
        Ok(url)
    }
    async fn fence_probes(&self, app: &Started, url: String) -> Check {
        // Use the very same source, network and destination without the filter first.
        app.save_settings(&[("isolation".into(), "off".into())].into())
            .await?;
        self.reconcile(app, "reduced").await?;
        // A gated service would be stopped while filtering is off.
        let off = (|| -> Check {
            self.managed("probe", 1, &["--network", NET, "--dns", "1.1.1.1"])?;
            check(
                self.lan("cashpilot-probe", &url)?,
                "positive LAN control failed",
            )?;
            red(4, self.blocked("cashpilot-probe", &url))
        })();
        app.save_settings(&[("isolation".into(), "on".into())].into())
            .await?;
        self.reconcile(app, "applied").await?;
        off?;
        self.blocked("cashpilot-probe", &url)?;
        self.managed("guard", 1, &["--network", NET, "--dns", "1.1.1.1"])?;
        self.blocked("cashpilot-guard", &url)?;
        self.restart()?;
        // No manual reconcile here. Wait for the app's guard round to restart the gated earner.
        let limit = Instant::now() + Duration::from_secs(110);
        loop {
            if self.status("cashpilot-guard", "running").is_ok()
                && self.status("listener", "running").is_ok()
            {
                break;
            }
            check(
                Instant::now() < limit,
                format!("no automatic gated restart: {:?}", app.events.errors()),
            )?;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        self.blocked("cashpilot-guard", &url)?;
        app.desktop.stop_service("guard").await?;
        self.status("cashpilot-guard", "exited")
    }

    fn held(&self, name: &str) -> Check {
        let c = self.inspect(name)?;
        let state = &c["State"]["Status"];
        let policy = &c["HostConfig"]["RestartPolicy"]["Name"];
        check(
            state == "exited" && policy == "no",
            format!("{name}: {state} policy {policy}"),
        )
    }

    async fn proxy(&self, app: &Started, id: &str) -> Check {
        self.managed("direct", 1, &["--restart", "always"])?;
        self.managed("direct", 2, &["--restart", "unless-stopped"])?;
        self.foreign(id)?;
        red(5, self.held("cashpilot-direct"))?;
        app.save_settings(&[("proxiedOnly".into(), "true".into())].into())
            .await?;
        let limit = Instant::now() + Duration::from_secs(45);
        while self.held("cashpilot-direct").is_err() || self.held("cashpilot-direct-2").is_err() {
            if Instant::now() >= limit {
                self.held("cashpilot-direct")?;
                self.held("cashpilot-direct-2")?;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        self.foreign(id)?;
        println!("direct pair exited with policy no; outsider running with always");
        Ok(())
    }

    async fn after_proxy(&self, id: &str) -> Check {
        // Keep the app closed so it cannot repair a broken policy before our inspection.
        self.restart()?;
        self.held("cashpilot-direct")?;
        self.held("cashpilot-direct-2")?;
        self.foreign(id)?;
        let app = self.open().await?;
        let done = async {
            self.held("cashpilot-direct")?;
            self.held("cashpilot-direct-2")?;
            self.foreign(id)?;
            app.save_settings(&[("proxiedOnly".into(), "false".into())].into())
                .await
                .map(drop)
        }
        .await;
        app.close().await;
        done
    }

    // Capture the cache without running a reconcile (which would change the result).
    async fn snapshot(&self, app: &Started, stage: &str) {
        let status = app
            .engines()
            .lan_fence
            .status(app.cancellation_token())
            .await;
        println!(
            "{stage} pid={} fence={status:?} events={}",
            std::process::id(),
            app.events.said()
        );
    }

    async fn diagnose(&self, app: &Started, stage: &str) {
        self.snapshot(app, stage).await;
        println!("{stage} app notifications {}", app.bell().await);
        if let Ok(files) = fs::read_dir(self.data.join("logs")) {
            for file in files.flatten() {
                if file.file_type().is_ok_and(|kind| kind.is_file())
                    && let Ok(lines) = cashpilot_desktop_app::read_log_tail(&file.path(), 20, 4096)
                {
                    for line in lines.lines().filter(|l| !l.contains("trial form text")) {
                        println!("{stage} app log {line}");
                    }
                }
            }
        }
        println!(
            "{stage} network {:?}",
            self.d(&[
                "network",
                "inspect",
                NET,
                "-f",
                "{{.Id}} {{.Driver}} {{json .IPAM.Config}} {{json .Containers}}"
            ])
        );
        println!(
            "{stage} helper {:?}",
            self.d(&[
                "ps",
                "-a",
                "--filter",
                "name=^/cashpilot-fence$",
                "--format",
                "{{.ID}} {{.Status}} {{.Mounts}}"
            ])
        );
        for table in ["ip", "ip6"] {
            match self.vm(&["sudo", "-n", "nft", "list", "table", table, "cashpilot"]) {
                Ok(out) => println!("{stage} {out}"),
                Err(e) => println!("{stage} nft {table}: {e}"),
            }
        }
    }

    // Docker records the network connect before the first container start.
    // Also check the original HostConfig so a later move cannot hide a bad start.
    fn first_network(&self, id: &str, since: &str) -> Check {
        let c = self.inspect(id)?;
        let net = self.d(&["network", "inspect", "-f", "{{.Id}}", NET])?;
        let mode = c["HostConfig"]["NetworkMode"].as_str().unwrap_or_default();
        check(
            (mode == NET || mode == net)
                && c["NetworkSettings"]["Networks"][NET]["NetworkID"] == net,
            format!("wrong original network {mode}"),
        )?;
        let until = (chrono::Utc::now().timestamp() + 1).to_string();
        let trace = self.d(&[
            "events",
            "--since",
            since,
            "--until",
            &until,
            "--format",
            "{{.Type}} {{.Action}} {{.Actor.ID}} {{index .Actor.Attributes \"container\"}}",
        ])?;
        let mut attached = false;
        for line in trace.lines() {
            if line.ends_with(id) && line.starts_with("network connect ") {
                check(
                    line.split_whitespace().nth(2) == Some(&net),
                    "connected to a different network",
                )?;
                attached = true;
            }
            if line.starts_with(&format!("container start {id}")) {
                println!("first start {id} on original network {mode}, connect seen={attached}");
                return check(attached, "first start before network connection");
            }
        }
        Err(format!("missing start event {id}"))
    }

    async fn variants(&self, n: u8, workers: &mut [Worker]) -> Check {
        let mut failures = vec![];
        for (i, setting) in ["on", "auto"].into_iter().enumerate() {
            let trial = async {
                let setup = self.open().await?;
                let saved = setup
                    .save_settings(&[("isolation".into(), setting.into())].into())
                    .await;
                setup.close().await;
                saved?;
                println!("case {n} isolation={setting}, new app, one attempt");
                if n == 6 {
                    self.crash(&mut workers[if i == 0 { 0 } else { 5 }]).await?;
                    if i == 0 {
                        let old = self.inspect("cashpilot-replace")?;
                        self.d(&["rm", "-f", old["Id"].as_str().ok_or("old id")?])?;
                    }
                } else {
                    self.window_crash(&mut workers[if i == 0 { 2 } else { 6 }], i == 0)
                        .await?;
                    // The interrupt happened during stop, before create. On a fresh
                    // launch also complete one deploy and prove the first start.
                    let since = chrono::Utc::now().timestamp().to_string();
                    let cold = self.open().await?;
                    let row = cold
                        .desktop
                        .deploys
                        .deploy("custom-interrupt", &Default::default(), Choice::default())
                        .await;
                    cold.close().await;
                    row?;
                    let c = self.inspect("cashpilot-custom-interrupt")?;
                    let id = c["Id"].as_str().ok_or("new id")?;
                    self.first_network(id, &since)?;
                    if i == 0 {
                        self.d(&["rm", "-f", id])?;
                    }
                }
                Ok::<_, String>(())
            }
            .await;
            println!("case {n} {setting} result={trial:?}");
            if let Err(e) = trial {
                failures.push(format!("{setting}: {e}"))
            }
        }
        check(failures.is_empty(), failures.join(", "))
    }

    async fn try_deploy(&self, app: &Started, mode: &str) -> Check {
        let stage = mode;
        self.snapshot(app, stage).await;
        let result = if mode == "replace" {
            let opts = DeployOptions {
                settle_seconds: 120,
                ..Default::default()
            };
            app.desktop
                .services
                .deploy("replace", &Default::default(), opts)
                .await
                .map(drop)
                .map_err(|e| e.message)
        } else {
            let slug = if mode == "solo" {
                "solo"
            } else {
                "custom-interrupt"
            };
            app.desktop
                .deploys
                .deploy(slug, &Default::default(), Choice::default())
                .await
                .map(drop)
        };
        println!("{stage} deploy answer {result:?}");
        self.diagnose(app, &stage).await;
        result?;
        check(mode == "solo", "deploy finished before SIGKILL")
    }

    async fn solo(&self, worker: &mut Worker) -> Check {
        check(
            self.d(&["ps", "-aq"])?.is_empty(),
            "solo requires empty engine",
        )?;
        writeln!(worker.0.stdin.as_mut().unwrap(), "solo").map_err(|e| e.to_string())?;
        let limit = Instant::now() + Duration::from_secs(150);
        while worker.0.try_wait().map_err(|e| e.to_string())?.is_none() {
            check(Instant::now() < limit, "solo worker timed out")?;
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        let passed = worker.0.wait().unwrap().success();
        if let Ok(c) = self.inspect("cashpilot-solo") {
            check(
                c["Config"]["Labels"]["cashpilot.service"] == "solo",
                "wrong solo service",
            )?;
            let id = c["Id"].as_str().ok_or("missing solo id")?;
            println!("solo cleanup {id} {}", c["State"]["Status"]);
            self.d(&["rm", "-f", id])?;
        }
        check(
            passed && self.d(&["ps", "-aq"])?.is_empty(),
            "solo startup deploy failed or left containers",
        )
    }

    // Run after the cases that create persistent volumes and after all Desktop instances close.
    // Compare the entire volume set each time. Never whitelist random-looking names.
    async fn helper_cleanup(&self, worker: &mut Worker) -> Check {
        use cashpilot_desktop_fence::lanfence::{
            FENCE_HELPER_IMAGE, FENCE_HELPER_NAME as NAME, FENCE_HELPER_SCRIPT, FENCE_PROBE_LABEL,
        };
        use cashpilot_docker_engine::fence::OneShot;
        use tokio::io::AsyncBufReadExt;
        let before = self.volumes()?;
        println!(
            "helper baseline volumes {before:?}, image declares {}",
            self.d(&[
                "image",
                "inspect",
                FENCE_HELPER_IMAGE,
                "-f",
                "{{json .Config.Volumes}}"
            ])?
        );
        let clean = |stage: &str| -> Check {
            let after = self.volumes()?;
            let helper = self.d(&["ps", "-aq", "--filter", "name=^/cashpilot-fence$"])?;
            println!("{stage}: helper={helper:?}, volumes={after:?}");
            check(
                after == before && helper.is_empty(),
                format!("{stage}: helper or volume left"),
            )
        };
        let since = chrono::Utc::now().timestamp().to_string();
        let events = |phase: &str| -> Check {
            let until = (chrono::Utc::now().timestamp() + 1).to_string();
            let trace = self.d(&[
                "events",
                "--since",
                &since,
                "--until",
                &until,
                "--filter",
                "type=volume",
                "--format",
                "{{.TimeNano}} {{.Action}} {{.Actor.ID}} {{index .Actor.Attributes \"container\"}}",
            ])?;
            println!("{phase} volume events since {since}:\n{trace}");
            Ok(())
        };
        let app = self.open().await?;
        let normal = self.reconcile(&app, "applied").await;
        app.close().await;
        normal?;
        clean("normal helper")?;
        let engine = DockerEngine::found_in(ResolveEnv {
            vars: [("DOCKER_HOST".into(), self.host.clone())].into(),
            ..Default::default()
        });
        let on = engine.engine_now().await.map_err(|e| e.to_string())?.0;
        // The pinned helper, intentionally missing its required action, with no network or
        // capabilities. Delay the entrypoint just long enough to inspect the real mount.
        let one = OneShot {
            name: NAME,
            label: (FENCE_PROBE_LABEL, "fence"),
            body: serde_json::json!({
                "Image":FENCE_HELPER_IMAGE,
                "Entrypoint":["python","-c",format!("import time; time.sleep(3); {FENCE_HELPER_SCRIPT}")],
                "Cmd":[],"Labels":{(FENCE_PROBE_LABEL):"fence"},
                "Healthcheck":{"Test":["NONE"]},
                "HostConfig":{"NetworkMode":"none","ReadonlyRootfs":true,"CapDrop":["ALL"]}
            }),
            limit: Duration::from_secs(20),
            patience: Duration::from_secs(5),
            in_use: |_| true,
        };
        let task = tokio::spawn(async move { engine.run_one_shot(one, &on, ()).await });
        let mut mounted = false;
        while !task.is_finished() {
            if let Ok(c) = self.inspect(NAME) {
                let names = helper_volumes(&c);
                println!("failure fixture helper={} volumes={names:?}", c["Id"]);
                mounted = !names.is_empty();
                break;
            }
            tokio::time::sleep(Duration::from_millis(75)).await;
        }
        let failure = task
            .await
            .map_err(|e| e.to_string())?
            .err()
            .ok_or("missing helper action succeeded")?
            .to_string();
        println!("intentional helper failure: {failure}");
        clean("failed helper")?;
        check(
            mounted && failure.contains("exited with status"),
            "failure did not exercise helper volume",
        )?;
        // Subscribe before opening a fresh Desktop. Kill only our child upon Docker's
        // start event for that app's actual fence helper, without pausing the daemon.
        let mut monitor = tokio::process::Command::new(DOCKER)
            .env("PATH", "/usr/bin:/bin")
            .env("DOCKER_CONFIG", self.data.parent().unwrap().join(".docker"))
            .args([
                "--host",
                &self.host,
                "events",
                "--filter",
                "type=container",
                "--filter",
                "event=start",
                "--filter",
                "label=cashpilot.probe=fence",
                "--format",
                "{{.Actor.ID}}",
            ])
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| e.to_string())?;
        let mut lines = tokio::io::BufReader::new(monitor.stdout.take().unwrap()).lines();
        tokio::time::sleep(Duration::from_millis(700)).await;
        writeln!(worker.0.stdin.as_mut().unwrap(), "helper").map_err(|e| e.to_string())?;
        let id = tokio::time::timeout(Duration::from_secs(45), lines.next_line())
            .await
            .map_err(|_| "helper event timeout")?
            .map_err(|e| e.to_string())?
            .ok_or("helper monitor stopped")?;
        worker.kill_confirmed()?;
        let _ = monitor.kill().await;
        let c = self.inspect(&id)?;
        let mounts = helper_volumes(&c);
        println!(
            "after app SIGKILL helper={id} status={} volumes={mounts:?}",
            c["State"]["Status"]
        );
        check(
            c["Name"] == "/cashpilot-fence" && !mounts.is_empty(),
            "no helper volume at SIGKILL",
        )?;
        tokio::time::sleep(Duration::from_secs(3)).await;
        println!(
            "before relaunch helper={:?}, volumes={:?}",
            self.inspect(&id).map(|c| c["State"]["Status"].clone()),
            self.volumes()?
        );
        let app = self.open().await?;
        let recovered = self.reconcile(&app, "applied").await;
        app.close().await;
        recovered?;
        events("normal, failed, interrupted, recovered")?;
        clean("after app relaunch")
    }

    // Started at preflight, while the engine is still empty. No child bypass of the safety checks.
    async fn worker(&self) -> Check {
        println!("TRIAL waiting");
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        let mode = line.trim();
        if mode == "solo" {
            let solo = Trial {
                host: self.host.clone(),
                machine: self.machine.clone(),
                id: self.id.clone(),
                data: self.data.with_file_name("solo-data"),
            };
            let setup = solo.open().await?;
            setup
                .save_settings(&[("isolation".into(), "on".into())].into())
                .await?;
            setup.close().await;
            check(
                solo.d(&["ps", "-aq"])?.is_empty(),
                "solo setup left containers",
            )?;
            println!(
                "solo: empty daemon, parent has no Desktop, only this child has started the app"
            );
            let app = solo.open().await?;
            let result = solo.try_deploy(&app, mode).await;
            app.close().await;
            return result;
        }
        if mode == "replace" || mode == "window" {
            let app = self.open().await?;
            let result = self.try_deploy(&app, mode).await;
            app.close().await;
            return result;
        }
        if mode == "helper" {
            let app = self.open().await?;
            self.reconcile(&app, "applied").await?;
            app.close().await;
            return Err("app finished before helper interruption".into());
        }
        check(line.trim() == "lock", "missing parent command")?;
        let helper = HelperLock::try_take(&self.data)
            .map_err(|e| e.to_string())?
            .ok_or("helper already exists")?;
        let busy = WorkTurn::for_helper(&self.data, &helper)
            .map_err(|e| e.to_string())?
            .is_none();
        println!("TRIAL busy {busy}");
        line.clear();
        std::io::stdin().read_line(&mut line).unwrap();
        check(line.trim() == "release", "missing release")?;
        let acquired = WorkTurn::for_helper(&self.data, &helper)
            .map_err(|e| e.to_string())?
            .is_some();
        println!("TRIAL acquired {acquired}");
        Ok(())
    }

    async fn crash(&self, worker: &mut Worker) -> Check {
        let old = self.managed("replace", 1, &["--network", NET, "-v", "identity:/data"])?;
        self.d(&["exec", &old, "sh", "-c", "echo original >/data/marker"])?;
        let since = chrono::Utc::now().timestamp().to_string();
        writeln!(worker.0.stdin.as_mut().unwrap(), "replace").map_err(|e| e.to_string())?;
        let until = Instant::now() + Duration::from_secs(110);
        let next = loop {
            if let Some(exit) = worker.0.try_wait().unwrap() {
                return Err(format!("worker exited {exit}"));
            }
            let now = self.inspect("cashpilot-replace");
            if let Ok(c) = now
                && c["Id"] != old
                && c["State"]["Running"] == true
            {
                break c["Id"].as_str().unwrap().to_owned();
            }
            check(Instant::now() < until, "replacement never ran")?;
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        self.first_network(&next, &since)?;
        check(
            self.inspect("cashpilot-replace-replaced")?["Id"] == old,
            "old missing during change",
        )?;
        println!(
            "SIGKILL PID {} while new {next} running and old {old} set aside",
            worker.0.id()
        );
        worker.0.kill().map_err(|e| e.to_string())?;
        use std::os::unix::process::ExitStatusExt;
        check(worker.0.wait().unwrap().signal() == Some(9), "no SIGKILL")?;
        for pass in 1..=2 {
            let app = self.open().await?;
            let done = || -> Check {
                let all = self.d(&[
                    "ps",
                    "-aq",
                    "--no-trunc",
                    "--filter",
                    "label=cashpilot.service=replace",
                ])?;
                check(all == old, format!("recovery {pass} ids: {all}"))?;
                self.status("cashpilot-replace", "running")?;
                check(
                    self.d(&["exec", &old, "cat", "/data/marker"])? == "original",
                    "volume marker lost",
                )?;
                println!("recovery {pass}: original id alone and running, marker survived");
                Ok(())
            };
            let result = done();
            app.close().await;
            result?;
        }
        Ok(())
    }

    // Case 6 leaves its original sleeper in place. Watch another real replacement.
    // While deploy owns the service, let the automatic restart's child token expire.
    // Only this wait is shortened. The app stays open until the restart has answered.
    async fn close_during_deploy(&self) -> Check {
        use cashpilot_desktop_health::{DockerHealthAdapter, Restarter};
        let name = "cashpilot-replace";
        let old = self.inspect(name)?["Id"]
            .as_str()
            .ok_or("no original")?
            .to_owned();
        let (app, engine) = self.start()?;
        if let Err(why) = self.ready(&app, &engine).await {
            app.close().await;
            return Err(why);
        }
        let services = Arc::clone(&app.desktop.services);
        let deploy = tokio::spawn(async move {
            let opts = DeployOptions {
                settle_seconds: 120,
                ..Default::default()
            };
            services
                .deploy("replace", &Default::default(), opts)
                .await
                .map(drop)
                .map_err(|e| e.message)
        });
        let pending = async {
            let until = Instant::now() + Duration::from_secs(110);
            let replacement = loop {
                if let Ok(c) = self.inspect(name)
                    && c["Id"] != old
                    && c["State"]["Running"] == true
                {
                    break c;
                }
                check(
                    !deploy.is_finished() && Instant::now() < until,
                    "deploy did not reach settling",
                )?;
                tokio::time::sleep(Duration::from_millis(200)).await;
            };
            check(
                self.inspect("cashpilot-replace-replaced")?["Id"] == old,
                "old not set aside",
            )?;
            let adapter = DockerHealthAdapter::new(
                Arc::new(engine),
                Arc::new(app.slug_locker().clone()),
                None,
                Some(Arc::clone(&app.desktop.app)),
            );
            let cancel = app.cancellation_token().child_token();
            let mut restart = adapter.restart_stuck(
                "replace",
                std::time::SystemTime::now(),
                "trial",
                cancel.clone(),
            );
            check(
                tokio::time::timeout(Duration::from_millis(200), &mut restart)
                    .await
                    .is_err(),
                "restart did not wait for deploy",
            )?;
            cancel.cancel();
            let outcome = tokio::time::timeout(Duration::from_secs(5), restart)
                .await
                .map_err(|_| "restart ignored deadline")?;
            let now = self.inspect(name)?;
            println!(
                "DIAG shortened restart deadline {outcome:?}, replacement {}",
                now["Id"]
            );
            check(
                outcome
                    .as_ref()
                    .is_err_and(|e| !e.asked && e.why == "the restart took longer than 5 minutes")
                    && !app.cancellation_token().is_cancelled()
                    && !deploy.is_finished()
                    && now["Id"] == replacement["Id"]
                    && now["State"]["Running"] == true
                    && now["State"]["StartedAt"] == replacement["State"]["StartedAt"],
                "wrong restart result or replacement changed",
            )
        }
        .await;
        app.close().await;
        // Check before another launch could repair the state.
        let ids = self.d(&[
            "ps",
            "-aq",
            "--no-trunc",
            "--filter",
            "label=cashpilot.service=replace",
        ])?;
        let rolled_back = ids == old
            && self.inspect(name)?["Id"] == old
            && self.status(name, "running").is_ok()
            && self.d(&["exec", &old, "cat", "/data/marker"])? == "original";
        let answer = deploy.await.map_err(|e| e.to_string())?;
        println!(
            "DIAG close during deploy cancelled={} rollback={rolled_back} original={old} remaining={ids}",
            answer.is_err()
        );
        pending?;
        check(
            answer.is_err() && rolled_back,
            "shutdown did not undo the pending deploy",
        )
    }

    async fn custom(&self, app: &Started) -> Check {
        let d = &app.desktop;
        // A unique piece of text, not a real login. Never print the value or the raw inspect body.
        let marker = format!("trial form text {}", std::process::id());
        let test = async {
            app.save_settings(&[("isolation".into(),"on".into()),("proxiedOnly".into(),"false".into())].into()).await?;
            self.reconcile(app,"applied").await?;
            let net=self.d(&["network","inspect","-f","{{.Id}}",NET])?;
            let definition=CustomDefinition{
                name:"Sleeper".into(),image:IMAGE.into(),command:"sleep 3600".into(),
                env:vec![CustomEnv{key:"LOGIN".into(),value:marker.clone(),secret:true}],
                ..Default::default()
            };
            let saved=d.services.save_custom_service("",&definition)?;
            check(!format!("{saved:?}").contains(&marker),"login in editor response")?;
            let slug=saved.slug;
            let name=format!("cashpilot-{slug}");
            let mut previous=String::new();
            for generation in 1..=2 {
                let row=d.deploys.deploy(&slug,&Default::default(),Choice::default()).await?;
                let c=self.inspect(&name)?;
                let id=c["Id"].as_str().ok_or("missing id")?;
                let labels=&c["Config"]["Labels"];
                let networks=&c["NetworkSettings"]["Networks"];
                check(c["State"]["Running"]==true && id!=previous && !row.container_id.is_empty()
                    && id.starts_with(&row.container_id),"wrong id or state on deploy")?;
                check(networks.as_object().is_some_and(|n|n.len()==1) && networks[NET]["NetworkID"]==net,
                    "custom service outside filtered network")?;
                check(labels["cashpilot.managed"]=="true" && labels["cashpilot.runtime"]=="existing-docker"
                    && labels["cashpilot.service"]==slug,"custom labels wrong")?;
                check(c["Config"]["Env"].as_array().is_some_and(|all|all.iter().any(|v|v.as_str()==Some(format!("LOGIN={marker}").as_str()))),
                    "form value did not reach Docker")?;
                let listed=self.d(&["ps","-aq","--no-trunc","--filter",&format!("label=cashpilot.service={slug}")])?;
                check(listed==id,"duplicate or set-aside container after deploy")?;
                let texts=[format!("{row:?}"),d.services.get_logs(&slug,50).await?,self.d(&["logs",&name])?,
                    format!("{:?}",d.services.list_custom_services()?),app.bell().await,app.events.said()];
                check(texts.iter().all(|s|!s.contains(&marker)),"form text escaped into output")?;
                println!("custom generation {generation}: id={id}, filtered network {net}, labels and redaction verified");
                previous=id.to_owned();
            }
            // The custom editor does not expose ports. Model an earlier generation
            // before a catalog update added this loopback-only port.
            let old=self.managed("occupied",1,&["--network",NET,"-v","port-data:/data"])?;
            self.d(&["exec",&old,"sh","-c","echo original >/data/marker"])?;
            let blocker=self.d(&["run","-d","--name","port-owner","--publish","127.0.0.1:18097:18097",IMAGE,"sleep","3600"])?;
            let since=now_seconds()?;
            let failure=d.deploys.deploy("occupied",&Default::default(),Choice::default()).await.err().ok_or("occupied port unexpectedly started")?;
            println!("Docker port failure: {failure}");
            let trace=self.d(&["events","--since",&since,"--until",&(chrono::Utc::now().timestamp()+1).to_string(),
                "--filter","type=container","--filter","label=cashpilot.service=occupied","--format","{{.Action}} {{.Actor.ID}}"])?;
            println!("rollback {old} events: {trace}");
            let lower=failure.to_ascii_lowercase();
            check(lower.contains("port") && (lower.contains("allocated") || lower.contains("already in use") || lower.contains("bind")),"wrong start error")?;
            self.status(&old,"running")?;
            self.status(&blocker,"running")?;
            let restored=self.d(&["exec",&old,"cat","/data/marker"])?;
            check(self.d(&["ps","-aq","--no-trunc","--filter","label=cashpilot.service=occupied"])?==old
                && self.inspect("cashpilot-occupied")?["Id"]==old && restored=="original","lost original identity or data")?;
            println!("rollback verified original ID {old}, running, /data/marker={restored}");
            let candidate=rollback_events(&trace,&old)?;
            red(9,rollback_events(&format!("{trace}\nstart {candidate}"),&old).map(|_|()))?;
            self.d(&["rm","-f",&blocker])?;
            check(!app.bell().await.contains(&marker) && !app.events.said().contains(&marker),"login in notifications")?;
            self.status(&previous,"running")
        }.await;
        let leaked = test.as_ref().err().is_some_and(|e| e.contains(&marker))
            || app.events.said().contains(&marker);
        app.events.0.lock().unwrap().clear();
        check(!leaked, "form text in error or event")?;
        test
    }

    async fn window_crash(&self, worker: &mut Worker, first: bool) -> Check {
        if first {
            let app = self.open().await?;
            let definition = CustomDefinition {
                name: "Interrupt".into(),
                image: IMAGE.into(),
                command: "sleep 3600".into(),
                ..Default::default()
            };
            let slug = app
                .desktop
                .services
                .save_custom_service("", &definition)
                .map(|v| v.slug);
            app.close().await;
            check(slug? == "custom-interrupt", "wrong custom slug")?;
        }
        let name = "cashpilot-custom-interrupt";
        // The old sleeper acknowledges TERM in its own log before it exits. This gives the
        // parent an observable point inside the real Docker stop, after the durable note.
        let old = self.d(&[
            "run",
            "-d",
            "--name",
            name,
            "--init",
            "--network",
            NET,
            "--label",
            "cashpilot.managed=true",
            "--label",
            "cashpilot.runtime=existing-docker",
            "--label",
            "cashpilot.service=custom-interrupt",
            "-v",
            "window-data:/data",
            IMAGE,
            "sh",
            "-c",
            "trap 'echo stopping; sleep 6; exit 0' TERM; while :; do sleep 1; done",
        ])?;
        self.d(&["exec", &old, "sh", "-c", "echo original >/data/marker"])?;
        writeln!(worker.0.stdin.as_mut().unwrap(), "window").map_err(|e| e.to_string())?;
        let until = Instant::now() + Duration::from_secs(90);
        while !self.d(&["logs", &old])?.contains("stopping") {
            check(
                worker.0.try_wait().unwrap().is_none(),
                "window process ended before stop",
            )?;
            check(Instant::now() < until, "old sleeper received no TERM")?;
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        self.status(&old, "running")?;
        println!(
            "SIGKILL window PID {} during Docker stop of {old}",
            worker.0.id()
        );
        worker.0.kill().map_err(|e| e.to_string())?;
        use std::os::unix::process::ExitStatusExt;
        check(worker.0.wait().unwrap().signal() == Some(9), "no SIGKILL")?;
        let until = Instant::now() + Duration::from_secs(45);
        while self.status(&old, "exited").is_err() {
            check(Instant::now() < until, "old sleeper never exited")?;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let app = self.open().await?;
        let result = (|| {
            self.status(&old, "running")?;
            check(
                self.d(&[
                    "ps",
                    "-aq",
                    "--no-trunc",
                    "--filter",
                    "label=cashpilot.service=custom-interrupt",
                ])? == old
                    && self.inspect(name)?["Id"] == old
                    && self.d(&["exec", &old, "cat", "/data/marker"])? == "original",
                "old instance or volume lost, or two copies",
            )?;
            Ok(())
        })();
        app.close().await;
        result
    }

    fn inventory(&self) -> Check {
        for args in [
            &[
                "ps",
                "-a",
                "--no-trunc",
                "--format",
                "{{.ID}} {{.Names}} {{.Image}} {{.State}}",
            ][..],
            &["volume", "ls"],
            &["network", "ls"],
            &["image", "ls", "--digests", "--no-trunc"],
        ] {
            println!("{}\n{}", args[0], self.d(args)?)
        }
        Ok(())
    }
}

struct Worker(Child, std::sync::mpsc::Receiver<String>);
impl Worker {
    fn new() -> Self {
        let mut child = Command::new(env::current_exe().unwrap())
            .args(["--ignored", "--exact", "trial", "--nocapture"])
            .env("CASHPILOT_TRIAL_WORKER", "yes")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        while !line.contains("TRIAL waiting") {
            line.clear();
            assert_ne!(
                out.read_line(&mut line).unwrap(),
                0,
                "child preflight failed"
            );
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in out.lines().map_while(Result::ok) {
                println!("child: {line}");
                if line.starts_with("TRIAL ") {
                    let _ = tx.send(line);
                }
            }
        });
        Self(child, rx)
    }
    fn kill_confirmed(&mut self) -> Check {
        use std::os::unix::process::ExitStatusExt;
        let pid = self.0.id();
        self.0.kill().map_err(|e| e.to_string())?;
        check(
            self.0.wait().unwrap().signal() == Some(9),
            format!("no SIGKILL for pid {pid}"),
        )?;
        println!("SIGKILL confirmed pid={pid}");
        Ok(())
    }
    async fn lock(&mut self, app: Window) -> Check {
        let mut ask = |command: &str| -> Result<String, String> {
            writeln!(self.0.stdin.as_mut().unwrap(), "{command}").map_err(|e| e.to_string())?;
            self.1
                .recv_timeout(Duration::from_secs(70))
                .map_err(|e| e.to_string())
        };
        let busy = ask("lock");
        app.close().await;
        let busy = busy?;
        let acquired = ask("release")?;
        check(
            busy == "TRIAL busy true" && acquired == "TRIAL acquired true",
            format!("{busy} {acquired}"),
        )
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn result(case: u8, out: Check, failed: &mut Vec<u8>) {
    disk();
    match out {
        Ok(()) => println!("CASE {case} GREEN"),
        Err(reason) => {
            println!("CASE {case} RED: {reason}");
            failed.push(case);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "only an empty disposable Colima or GitHub-hosted engine"]
async fn trial() -> Check {
    let t = Trial::new();
    if env::var_os("CASHPILOT_TRIAL_WORKER").is_some() {
        return t.worker().await;
    }
    check(!t.data.exists(), "reuse of data directory")?;
    let mut workers: Vec<_> = (0..if LINUX { 7 } else { 0 })
        .map(|_| Worker::new())
        .collect();
    let mut failed = vec![];
    result(1, t.address().await, &mut failed);
    if LINUX {
        let solo = t.solo(&mut workers[3]).await;
        println!("DIAG solo {solo:?}");
        if solo.is_err() {
            failed.push(61);
        }
    }
    // Shared fixtures are read-only to the app. A failure here is recorded on every case
    // that needs them, without skipping the remaining commands or the final inventory.
    let outsider = (|| -> Result<String, String> {
        println!("{}", t.d(&["pull", IMAGE])?);
        let id = t.d(&[
            "run",
            "-d",
            "--name",
            "outsider",
            "--restart",
            "always",
            "-v",
            "foreign:/data",
            IMAGE,
            "sleep",
            "3600",
        ])?;
        t.d(&[
            "exec",
            "outsider",
            "sh",
            "-c",
            "echo untouched >/data/marker",
        ])?;
        Ok(id)
    })();
    result(2, t.lifecycle().await, &mut failed);
    let remove = async {
        let app = t.open().await?;
        let done = match &outsider {
            Ok(id) => t.removal(&app, id).await,
            Err(e) => Err(e.clone()),
        };
        app.close().await;
        done
    }
    .await;
    result(3, remove, &mut failed);
    let fence = async {
        let app = t.open().await?;
        let checked = t.fence(&app).await;
        app.close().await;
        checked?;
        let app = t.open().await?;
        let done = async {
            t.reconcile(&app, "applied").await?;
            t.status("cashpilot-guard", "exited")?;
            println!("gated stop persisted after app restart and successful guard pass");
            Ok(())
        }
        .await;
        app.close().await;
        done
    }
    .await;
    result(4, fence, &mut failed);
    let proxy = async {
        let id = outsider.as_ref().map_err(Clone::clone)?;
        let app = t.open().await?;
        let done = t.proxy(&app, id).await;
        app.close().await;
        done?;
        t.after_proxy(id).await
    }
    .await;
    result(5, proxy, &mut failed);
    if LINUX {
        let six = async {
            let id = outsider.as_ref().map_err(Clone::clone)?;
            red(6, t.first_network(id, "0"))?;
            t.variants(6, &mut workers).await
        }
        .await;
        result(6, six, &mut failed);
        let shutdown = t.close_during_deploy().await;
        println!("DIAG shutdown and restart {shutdown:?}");
        if shutdown.is_err() {
            failed.push(62);
        }
        let lock = async {
            let app = t.open().await?;
            workers[1].lock(app).await
        }
        .await;
        result(7, lock, &mut failed);
    }
    let custom = async {
        let app = t.open().await?;
        let done = t.custom(&app).await;
        app.close().await;
        done
    }
    .await;
    result(9, custom, &mut failed);
    if LINUX {
        result(10, t.variants(10, &mut workers).await, &mut failed);
    }
    if LINUX {
        let helper = t.helper_cleanup(&mut workers[4]).await;
        println!("DIAG helper {helper:?}");
        if helper.is_err() {
            failed.push(31);
        }
    }
    if LINUX {
        result(11, t.automatic().await, &mut failed);
    }
    drop(workers);
    result(8, t.inventory(), &mut failed);
    check(failed.is_empty(), format!("failed cases {failed:?}"))
}

fn now_seconds() -> Result<String, String> {
    let nanos = chrono::Utc::now()
        .timestamp_nanos_opt()
        .ok_or("clock out of range")?;
    Ok(format!(
        "{}.{:09}",
        nanos / 1_000_000_000,
        nanos % 1_000_000_000
    ))
}
fn rollback_events<'a>(trace: &'a str, old: &str) -> Result<&'a str, String> {
    let creates = trace
        .lines()
        .filter_map(|line| line.strip_prefix("create "))
        .filter(|id| *id != old)
        .collect::<Vec<_>>();
    let [new] = creates.as_slice() else {
        return Err(format!("expected one replacement, got {creates:?}"));
    };
    let events = trace.lines().collect::<Vec<_>>();
    let at = |action: &str, id: &str| {
        events
            .iter()
            .position(|line| *line == format!("{action} {id}"))
    };
    let created = at("create", new).ok_or("missing create")?;
    let destroyed = at("destroy", new).ok_or("replacement not destroyed")?;
    check(at("start", new).is_none(), "rejected candidate started")?;
    check(
        created < destroyed
            && events[destroyed + 1..]
                .iter()
                .any(|line| *line == format!("start {old}")),
        "old generation did not restart after replacement removal",
    )?;
    Ok(new)
}
#[test]
#[ignore = "offline same-second rollback event regression"]
fn same_second() -> Check {
    let trace = "create old\nstart old\nstop old\nrename old\ncreate new\ndestroy new\nrename old\nstart old";
    check(
        rollback_events(trace, "old")? == "new",
        "selected old create",
    )?;
    red(
        9,
        rollback_events(&format!("{trace}\nstart new"), "old").map(|_| ()),
    )?;
    check(
        rollback_events(trace.strip_suffix("start old").unwrap(), "old").is_err(),
        "matched earlier start",
    )
}

impl Trial {
    // The network and Docker stay up. Remove only the two tables owned by this
    // disposable app after checking that the same live probe was blocked.
    fn forget_rules(&self, from: &str, url: &str) -> Check {
        check(
            hosted() && self.identity()? == self.id,
            "need disposable hosted runner",
        )?;
        let net = self.d(&["network", "inspect", "-f", "{{.Id}}", NET])?;
        check(!self.lan(from, url)?, "unfiltered before fault injection")?;
        for family in ["ip", "ip6"] {
            let rules = self.vm(&["sudo", "-n", "nft", "list", "table", family, "cashpilot"])?;
            check(rules.contains("cp-isolated"), "wrong table")?;
            self.vm(&["sudo", "-n", "nft", "delete", "table", family, "cashpilot"])?;
        }
        check(
            self.d(&["network", "inspect", "-f", "{{.Id}}", NET])? == net && self.lan(from, url)?,
            "missing positive LAN probe after rules removed",
        )?;
        println!("11a removed only CashPilot tables on unchanged {net}, LAN reachable");
        Ok(())
    }
    fn rule_trace(&self, since: &str, id: &str) -> Result<(bool, bool), String> {
        let trace = self.d(&[
            "events",
            "--since",
            since,
            "--until",
            &(chrono::Utc::now().timestamp() + 1).to_string(),
            "--filter",
            "type=container",
            "--format",
            r#"{{.Action}} {{.Actor.ID}} {{index .Actor.Attributes "name"}}"#,
        ])?;
        let mut installed = false;
        let mut started = false;
        let mut protected = false;
        for line in trace.lines() {
            if line.ends_with(" cashpilot-fence") || line.contains(id) {
                println!("11 event {line}");
            }
            if line.starts_with("die ") && line.ends_with(" cashpilot-fence") {
                installed = true;
            }
            if line.starts_with(&format!("start {id} ")) {
                check(!started, "two automatic starts")?;
                started = true;
                protected = installed;
            }
        }
        Ok((started, protected))
    }
    async fn health_restart(&self, app: &Started, slug: &str, url: &str) -> Check {
        let off = slug == "unfiltered";
        let id = self.managed(
            slug,
            1,
            &[
                "--network",
                NET,
                "--dns",
                "1.1.1.1",
                "--label",
                "cashpilot.fence-gated=true",
            ],
        )?;
        app.desktop.refresh_deployments().await?;
        let mut state = app.desktop.earnings.get_app_state().await?;
        check(
            state
                .deployments
                .iter()
                .any(|r| r.slug == slug && r.status == "running"),
            "no running row to check",
        )?;
        check(
            self.d(&["logs", &id])?
                .matches("retrying in 5 seconds")
                .count()
                == 120,
            "no window signal",
        )?;
        let before = self.inspect(&id)?["State"]["StartedAt"].clone();
        if !off {
            self.forget_rules(&id, url)?;
        }
        let since = now_seconds()?;
        if off {
            app.save_settings(&[("isolation".into(), "off".into())].into())
                .await?;
        }
        app.desktop.fill_dashboard(&mut state).await?;
        app.desktop.wait_for_checks().await;
        let (started, protected) = self.rule_trace(&since, &id)?;
        let after = self.inspect(&id)?;
        let errors = support::recorded(&self.data, slug, "restart_error");
        let successes = support::recorded(&self.data, slug, "auto_restarted");
        println!(
            "11 {slug} start={started} filter_before_start={protected} errors={errors:?} successes={successes:?} started_at={before} -> {}",
            after["State"]["StartedAt"]
        );
        if started {
            check(!off, "automatic restart with isolation off")?;
            let reachable = self.lan(&id, url)?;
            println!("11a after automatic restart LAN reachable={reachable}");
            check(!reachable, "automatic restart exposed LAN")?;
            check(
                protected
                    && after["State"]["StartedAt"] != before
                    && successes.len() == 1
                    && errors.is_empty(),
                "no new filter before restart or wrong runtime event",
            )?;
            self.blocked(&id, url)?;
        } else {
            check(
                before == after["State"]["StartedAt"]
                    && successes.is_empty()
                    && errors.len() == 1
                    && !errors[0].trim().is_empty(),
                "no recorded refusal or missed restart",
            )?;
        }
        Ok(())
    }
    // Use a previously running container so the failed start leaves an exited
    // row, not a never-started "created" row. The real guard retries every 30s.
    async fn retry_after_off(&self, app: &Started) -> Check {
        self.reconcile(app, "reduced").await?;
        let binding = "127.0.0.1:18096:18096";
        let id = self.managed(
            "retry",
            1,
            &[
                "--network",
                NET,
                "--label",
                "cashpilot.fence-gated=true",
                "--restart",
                "unless-stopped",
                "--publish",
                binding,
            ],
        )?;
        self.d(&["stop", &id])?;
        let owner = self.d(&[
            "run",
            "-d",
            "--name",
            "retry-owner",
            "--publish",
            binding,
            IMAGE,
            "sleep",
            "3600",
        ])?;
        let fault = self
            .d(&["start", &id])
            .err()
            .ok_or("Docker started through occupied port")?;
        self.d(&["rm", "-f", &owner])?;
        let row = self.inspect(&id)?;
        println!(
            "11c retry fixture status={} policy={} error={}",
            row["State"]["Status"],
            row["HostConfig"]["RestartPolicy"]["Name"],
            row["State"]["Error"]
        );
        check(
            fault.contains("18096")
                && row["State"]["Status"] == "exited"
                && row["State"]["Error"]
                    .as_str()
                    .is_some_and(|s| s.contains("18096"))
                && row["HostConfig"]["RestartPolicy"]["Name"] == "unless-stopped",
            "Docker did not produce a retriable failure",
        )?;
        let since = now_seconds()?;
        let end = Instant::now() + Duration::from_secs(42);
        loop {
            let errors = support::recorded(&self.data, "retry", "start_error");
            let retries = support::recorded(&self.data, "retry", "start_retried");
            if !errors.is_empty() || !retries.is_empty() || Instant::now() >= end {
                let (started, _) = self.rule_trace(&since, &id)?;
                println!("11c retry start={started}, errors={errors:?} successes={retries:?}");
                check(
                    !started && retries.is_empty(),
                    "automatic retry with isolation off",
                )?;
                self.status(&id, "exited")?;
                return check(
                    errors.len() == 1 && !errors[0].is_empty(),
                    "no recorded retry refusal",
                );
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    async fn automatic(&self) -> Check {
        let app = self.open().await?;
        let done = async {
            app.save_settings(
                &[
                    ("isolation".into(), "on".into()),
                    ("proxiedOnly".into(), "false".into()),
                ]
                .into(),
            )
            .await?;
            self.reconcile(&app, "applied").await?;
            let ip = self.d(&[
                "network",
                "inspect",
                "-f",
                "{{(index .IPAM.Config 0).Gateway}}",
                "bridge",
            ])?;
            check(
                ip.parse::<std::net::Ipv4Addr>()
                    .is_ok_and(|a| a.is_private()),
                "invalid guest LAN",
            )?;
            let url = format!("http://{ip}:18083/");
            let a = self.health_restart(&app, "stuck", &url).await;
            println!("11a lost rules result={a:?}");
            self.reconcile(&app, "applied").await?;
            let b = self.health_restart(&app, "unfiltered", &url).await;
            println!("11b switched off result={b:?}");
            let retry = self.retry_after_off(&app).await;
            println!("11c failed start retry result={retry:?}");
            a.and(b).and(retry)
        }
        .await;
        app.close().await;
        done
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "only the separate disposable control job"]
async fn previous_fence() -> Check {
    check(hosted(), "only hosted control")?;
    let t = Trial::new();
    t.d(&["pull", IMAGE])?;
    t.d(&["run", "-d", "--name", "outsider", IMAGE, "sleep", "3600"])?;
    t.listener()?;
    let outcome = t.automatic().await;
    t.inventory()?;
    check(
        matches!(
            outcome.as_ref().map_err(String::as_str),
            Err("automatic restart exposed LAN") | Err("automatic restart with isolation off")
        ),
        format!("old guard failed to expose the expected defect: {outcome:?}"),
    )?;
    red(11, outcome)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "offline fixture validation on a private, non-Docker socket"]
async fn catalog_and_start() -> Check {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let home = PathBuf::from(env::var_os("HOME").unwrap());
    check(
        home.file_name()
            .is_some_and(|s| s.to_string_lossy().starts_with("cpapp."))
            && fs::read_dir(&home).unwrap().next().is_none()
            && env::var_os("DOCKER_HOST").is_none()
            && env::var_os("DOCKER_CONTEXT").is_none(),
        "only fresh rehearsal HOME",
    )?;
    let path = home.join("offline.sock");
    let listener = tokio::net::UnixListener::bind(&path).map_err(|e| e.to_string())?;
    let trial = Trial {
        host: format!("unix://{}", path.display()),
        machine: PathBuf::new(),
        id: String::new(),
        data: home.join("data-root"),
    };
    let (app, _) = trial.start()?;
    let result = tokio::time::timeout(Duration::from_secs(15), async {
        let (socket, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let mut socket = tokio::io::BufReader::new(socket);
        let mut first = String::new();
        socket
            .read_line(&mut first)
            .await
            .map_err(|e| e.to_string())?;
        println!(
            "Catalog accepted all ten services, Desktop started, first Docker call {}",
            first.trim()
        );
        check(
            first.contains("HTTP/1.") && (first.starts_with("GET ") || first.starts_with("HEAD ")),
            "unexpected Docker request",
        )?;
        let _ = socket
            .get_mut()
            .write_all(b"HTTP/1.1 503 Offline\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        Ok::<_, String>(())
    })
    .await;
    drop(listener);
    app.close().await;
    result.map_err(|e| e.to_string())?
}
