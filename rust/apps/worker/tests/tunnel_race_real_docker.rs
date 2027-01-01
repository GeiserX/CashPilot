//! On a real Docker daemon: no earner starts into a run of its tunnel that has not proved
//! its exit (docs/proxies.md). Set `CASHPILOT_REAL_DOCKER=1` to run it: it needs a daemon
//! and the network. It removes only what carries its own label.
//!
//! The tunnel is a stand-in that keeps what matters of cp-tunnel. Docker gives it an
//! interface and a route before its first command, so it is open for half a second (the
//! moment before the table of cp-tunnel, made long enough to hit). Then a table lets nothing
//! out but loopback, and only then is /run/ready written. The earner sends a datagram to a
//! sink every 20 ms: each one that arrives left through a tunnel with no firewall.
//!
//! The worker reaches Docker through a go-between that can stop the tunnel between the
//! worker's check and the start of the earner, or refuse an answer.
#![cfg(target_os = "linux")]

use std::{
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use cashpilot_worker::{
    WorkerAuthConfig, WorkerState,
    proxy_tunnel::{sidecar, status},
};
use cashpilot_worker_runtime::DockerClient;
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream, UnixStream},
};

const ALPINE: &str =
    "alpine:3.22@sha256:2e0b81d60597f449baa56dc25d355367869d2dca4cd57e866f1e2b52af3eb55f";
const SOCAT: &str =
    "alpine/socat:1.8.0.3@sha256:beb4a68d9e4fe6b0f21ea774a0fde6c31f580dde6368939ed70100c5385b015e";
/// Alpine keeps only the newest build of a branch: when apk cannot find this one, set the
/// version that its v3.22 main index lists now.
const NFTABLES: &str = "nftables=1.1.3-r0";
const TUNNEL: &str = r#"
rm -f /run/ready /run/die
sleep 0.5
nft -f - <<'EOF'
table inet race {
    chain out { type filter hook output priority 0; policy drop; oifname "lo" accept; }
}
EOF
echo '{"ip":"8.8.4.4","country":"ZZ"}' > /run/ready
while [ ! -f /run/die ]; do sleep 0.05; done
exit 1
"#;
const EARNER: &str = r#"
trap 'exit 0' TERM
while :; do
    echo "leak-$ARM." | nc -u -w 1 "$SINK" 9999 2>/dev/null &
    sleep 0.02
done
"#;

fn docker(args: &[&str]) -> Result<String, String> {
    let out = Command::new("docker").args(args).output().expect("docker");
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    if out.status.success() {
        Ok(text(&out.stdout))
    } else {
        Err(format!("docker {args:?}: {}", text(&out.stderr)))
    }
}

/// Docker Hub and the mirror of Alpine are down for a moment now and then.
fn with_retries(args: &[&str]) {
    for wait in [10, 30, 0] {
        match docker(args) {
            Ok(_) => return,
            Err(why) if wait == 0 => panic!("{why}"),
            Err(why) => eprintln!("{why}; again in {wait} s"),
        }
        std::thread::sleep(Duration::from_secs(wait));
    }
}

/// What the go-between does to the calls of the worker.
#[derive(Default)]
struct Meddling {
    earner: String,
    tunnel: String,
    /// Kill the tunnel inside the start, and wait this long for a new run of it.
    kill_in_start: Option<Duration>,
    /// After the start of the earner, Docker refuses to inspect the tunnel.
    fail_inspect_after_start: bool,
    fail_stop: bool,
    /// Starts of the earner that reached Docker.
    starts: usize,
}

async fn answer_500(mut worker: TcpStream) {
    let body = r#"{"message":"timed out"}"#;
    let head = "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json";
    let text = format!(
        "{head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = worker.write_all(text.as_bytes()).await;
}

fn run_of(tunnel: &str) -> String {
    let form = "{{.State.Status}} {{.State.StartedAt}}";
    docker(&["inspect", "-f", form, tunnel]).unwrap_or_default()
}

fn kill(tunnel: &str) {
    let _ = docker(&["exec", tunnel, "touch", "/run/die"]);
}

/// The worker opens one connection for each call, so the first line of it is the call.
async fn pass_on(mut worker: TcpStream, meddling: Arc<Mutex<Meddling>>) {
    let (mut head, mut part) = (Vec::new(), [0_u8; 4096]);
    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
        match worker.read(&mut part).await {
            Ok(0) | Err(_) => return,
            Ok(n) => head.extend_from_slice(&part[..n]),
        }
    }
    let line = String::from_utf8_lossy(&head);
    let call = line.lines().next().unwrap_or_default().to_owned();
    let (kill_for, refuse, tunnel) = {
        let mut m = meddling.lock().unwrap();
        let is = |method: &str, id: &str, what: &str| {
            !id.is_empty() && call.starts_with(method) && call.contains(&format!("/{id}/{what}"))
        };
        let start = is("POST", &m.earner, "start");
        let refuse = (m.fail_inspect_after_start && m.starts > 0 && is("GET", &m.tunnel, "json"))
            || (m.fail_stop && is("POST", &m.earner, "stop"));
        m.starts += usize::from(start);
        let kill_for = if start { m.kill_in_start } else { None };
        (kill_for, refuse, m.tunnel.clone())
    };
    if refuse {
        return answer_500(worker).await;
    }
    if let Some(wait) = kill_for {
        tokio::task::spawn_blocking(move || {
            let before = run_of(&tunnel);
            kill(&tunnel);
            let end = Instant::now() + wait;
            while Instant::now() < end {
                let now = run_of(&tunnel);
                if now.starts_with("running") && now != before {
                    break; // a new run, which has no table yet
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
        .await
        .unwrap();
    }
    let Ok(mut daemon) = UnixStream::connect("/var/run/docker.sock").await else {
        return;
    };
    if daemon.write_all(&head).await.is_ok() {
        let _ = copy_bidirectional(&mut worker, &mut daemon).await;
    }
}

struct Lab {
    /// The prefix of every name and the value of the label `race.lab`.
    id: String,
    sink_ip: String,
    state: Arc<WorkerState>,
    meddling: Arc<Mutex<Meddling>>,
    _data: tempfile::TempDir,
}

impl Drop for Lab {
    fn drop(&mut self) {
        let mine = format!("label=race.lab={}", self.id);
        let made = docker(&["ps", "-aq", "--filter", &mine]).unwrap_or_default();
        for container in made.lines() {
            let _ = docker(&["rm", "-fv", container]);
        }
        let _ = docker(&["network", "rm", &self.id]);
        let _ = docker(&["image", "rm", "-f", &self.id]);
    }
}

impl Lab {
    async fn new(id: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("tcp://{}", listener.local_addr().unwrap());
        let meddling = Arc::new(Mutex::new(Meddling::default()));
        let shared = meddling.clone();
        tokio::spawn(async move {
            while let Ok((worker, _)) = listener.accept().await {
                tokio::spawn(pass_on(worker, shared.clone()));
            }
        });
        let auth = WorkerAuthConfig {
            worker_key: None,
            fleet_key: None,
            key_pending: false,
            worker_name: "race".to_owned(),
            worker_url: String::new(),
        };
        let data = tempfile::tempdir().unwrap();
        let mut state = WorkerState::new(auth, DockerClient::from_host(&host).unwrap());
        state.data_dir = data.path().to_path_buf();
        state.isolation_env = "off".to_owned();
        // Made before its contents, so a failure below still removes them.
        let mut lab = Self {
            id,
            sink_ip: String::new(),
            state: Arc::new(state),
            meddling,
            _data: data,
        };
        for image in [ALPINE, SOCAT] {
            with_retries(&["pull", "-q", image]);
        }
        let recipe = lab._data.path().join("Dockerfile");
        let text = format!("FROM {ALPINE}\nRUN apk add --no-cache {NFTABLES}\n");
        std::fs::write(&recipe, text).unwrap();
        let folder = lab._data.path().to_str().unwrap();
        with_retries(&["build", "-q", "-t", &lab.id, folder]);
        let label = lab.label();
        docker(&["network", "create", "--label", &label, &lab.id]).unwrap();
        let sink = format!("{}-sink", lab.id);
        docker(&[
            "run",
            "-d",
            "--name",
            &sink,
            "--network",
            &lab.id,
            "--label",
            &label,
            SOCAT,
            "-u",
            "UDP-RECV:9999",
            "-",
        ])
        .unwrap();
        let form = "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}";
        lab.sink_ip = docker(&["inspect", "-f", form, &sink]).unwrap();
        lab
    }

    fn label(&self) -> String {
        format!("race.lab={}", self.id)
    }

    fn leaks(&self, arm: &str) -> usize {
        let logs = docker(&["logs", &format!("{}-sink", self.id)]).unwrap();
        logs.matches(&format!("leak-{arm}.")).count()
    }

    fn tunnel(&self, arm: &str, policy: &str) -> String {
        docker(&[
            "run",
            "-d",
            "--name",
            &format!("{}-{arm}-tunnel", self.id),
            "--network",
            &self.id,
            "--cap-add",
            "NET_ADMIN",
            "--tmpfs",
            "/run:size=1m",
            "--restart",
            policy,
            "--label",
            &self.label(),
            &self.id,
            "sh",
            "-c",
            TUNNEL,
        ])
        .unwrap()
    }

    /// The id of an earner that was made and not started.
    fn earner(&self, arm: &str, network: &str) -> String {
        docker(&[
            "create",
            "--name",
            &format!("{}-{arm}-earner", self.id),
            "--network",
            network,
            "--env",
            &format!("SINK={}", self.sink_ip),
            "--env",
            &format!("ARM={arm}"),
            "--label",
            &self.label(),
            &self.id,
            "sh",
            "-c",
            EARNER,
        ])
        .unwrap()
    }

    async fn inspect(&self, id: &str) -> Value {
        sidecar::get_container(&self.state, id)
            .await
            .unwrap()
            .expect("the container")
    }

    /// Whether the tunnel wrote /run/ready within `seconds`.
    async fn ready(&self, tunnel: &str, seconds: u64) -> bool {
        let end = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < end {
            if docker(&["exec", tunnel, "cat", "/run/ready"]).is_ok_and(|text| !text.is_empty()) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    /// The worker's own start of an earner.
    async fn start(&self, earner: &str, tunnel: &str) -> Result<bool, String> {
        let (earner, tunnel) = (self.inspect(earner).await, self.inspect(tunnel).await);
        sidecar::start_in_ready_run(&self.state, &earner, &tunnel, "x", false)
            .await
            .map_err(|_| "Docker refused".to_owned())
    }

    /// A tunnel that is ready and an earner in it, which the go-between watches.
    async fn pair(&self, arm: &str, policy: &str) -> (String, String) {
        let tunnel = self.tunnel(arm, policy);
        let earner = self.earner(arm, &format!("container:{tunnel}"));
        assert!(self.ready(&tunnel, 20).await, "{arm}: never ready");
        *self.meddling.lock().unwrap() = Meddling {
            earner: earner.clone(),
            tunnel: tunnel.clone(),
            ..Meddling::default()
        };
        (tunnel, earner)
    }
}

async fn pause(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_earner_joins_a_run_that_has_not_proved_its_exit() {
    if std::env::var("CASHPILOT_REAL_DOCKER").as_deref() != Ok("1") {
        eprintln!("SKIPPED: set CASHPILOT_REAL_DOCKER=1 to run this on the local Docker daemon");
        return;
    }
    let now = chrono::Utc::now().timestamp_millis();
    let lab = Lab::new(format!("cprace-{}-{now}", std::process::id())).await;
    the_sink_sees_an_earner_with_no_tunnel(&lab).await;
    an_unguarded_start_leaks_in_a_tunnel_that_docker_restarts(&lab).await;
    the_worker_starts_nothing_in_a_tunnel_that_docker_restarts(&lab).await;
    a_failed_answer_after_the_start_is_no_start(&lab).await;
    the_guarded_start_never_leaks(&lab).await;
}

async fn the_sink_sees_an_earner_with_no_tunnel(lab: &Lab) {
    let earner = lab.earner("open", &lab.id);
    docker(&["start", &earner]).unwrap();
    pause(1500).await;
    docker(&["stop", "-t", "1", &earner]).unwrap();
    pause(1000).await;
    assert!(lab.leaks("open") > 10, "{}", lab.leaks("open"));
}

/// The race is real: without the worker's checks, the earner sends from the box.
async fn an_unguarded_start_leaks_in_a_tunnel_that_docker_restarts(lab: &Lab) {
    let (tunnel, earner) = lab.pair("unguarded", "unless-stopped").await;
    for _ in 0..4 {
        let before = run_of(&tunnel);
        kill(&tunnel);
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            let now = run_of(&tunnel);
            if now.starts_with("running") && now != before {
                break;
            }
            pause(20).await;
        }
        let _ = docker(&["start", &earner]);
        pause(1000).await;
        let _ = docker(&["stop", "-t", "1", &earner]);
        if lab.leaks("unguarded") > 0 {
            return;
        }
        assert!(lab.ready(&tunnel, 20).await);
    }
    panic!("the sink saw nothing, so this lab cannot see a leak");
}

async fn the_worker_starts_nothing_in_a_tunnel_that_docker_restarts(lab: &Lab) {
    let (tunnel, earner) = lab.pair("policy", "unless-stopped").await;
    for _ in 0..3 {
        assert_eq!(lab.start(&earner, &tunnel).await, Ok(false));
    }
    assert_eq!(lab.meddling.lock().unwrap().starts, 0);
    assert_eq!(lab.leaks("policy"), 0);
}

/// Docker does not say which run the earner joined, and then does not stop it either.
async fn a_failed_answer_after_the_start_is_no_start(lab: &Lab) {
    for (arm, fail_stop) in [("inspect", false), ("stop", true)] {
        let (tunnel, earner) = lab.pair(arm, "no").await;
        let run = run_of(&tunnel);
        {
            let mut meddling = lab.meddling.lock().unwrap();
            meddling.fail_inspect_after_start = true;
            meddling.fail_stop = fail_stop;
        }
        let started = lab.start(&earner, &tunnel).await;
        assert_ne!(started, Ok(true), "{arm}");
        assert_eq!(lab.meddling.lock().unwrap().starts, 1, "{arm}");
        if !fail_stop {
            assert!(run_of(&earner).starts_with("exited"), "{arm}");
        }
        pause(1500).await;
        // An earner that did not stop is still in the run that proved its exit.
        assert_eq!(run_of(&tunnel), run, "{arm}");
        let _ = docker(&["stop", "-t", "1", &earner]);
        pause(1000).await;
        assert_eq!(lab.leaks(arm), 0, "{arm}");
    }
}

/// The tunnel dies inside every other start and at other moments too, while the heartbeat
/// starts it again. Nothing leaves the box, and the copies do start.
async fn the_guarded_start_never_leaks(lab: &Lab) {
    let (tunnel, earner) = lab.pair("guarded", "no").await;
    let proxy = i64::from(std::process::id()) + 100_000_000;
    let (state, id) = (lab.state.clone(), tunnel.clone());
    let heartbeat = tokio::spawn(async move {
        loop {
            if let Ok(Some(down)) = sidecar::get_container(&state, &id).await {
                status::start_down_tunnel(&state, &down, proxy, "race", None).await;
            }
            pause(50).await;
        }
    });
    let id = tunnel.clone();
    let killer = tokio::spawn(async move {
        for wait in [1100, 2300, 1700, 1300, 1900].into_iter().cycle() {
            pause(wait).await;
            let id = id.clone();
            let _ = tokio::task::spawn_blocking(move || kill(&id)).await;
        }
    });
    let (mut started, mut refused, mut raced) = (0, 0, 0);
    for round in 0..30 {
        let _ = docker(&["stop", "-t", "1", &earner]);
        lab.ready(&tunnel, 5).await;
        let race = round % 2 == 0;
        let lock = lab.state.proxied.proxy_lock(proxy);
        let held = lock.lock().await;
        let before = {
            let mut meddling = lab.meddling.lock().unwrap();
            meddling.kill_in_start = race.then(|| Duration::from_secs(1));
            meddling.starts
        };
        match lab.start(&earner, &tunnel).await {
            Ok(true) => started += 1,
            _ => refused += 1,
        }
        raced += usize::from(race && lab.meddling.lock().unwrap().starts > before);
        drop(held);
        pause(200 + 50 * (round % 7)).await; // the earner sends from where it is
    }
    heartbeat.abort();
    killer.abort();
    let _ = docker(&["stop", "-t", "1", &earner]);
    pause(1500).await; // datagrams that are still under way
    let did = format!("started {started}, refused {refused}, raced {raced}");
    eprintln!("{did}");
    assert!(raced >= 8 && started >= 5, "{did}");
    assert_eq!(lab.leaks("guarded"), 0, "{did}");
}
