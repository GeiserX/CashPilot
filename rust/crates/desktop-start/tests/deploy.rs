//! A deploy that the user asks for in the window.

mod support;

use cashpilot_desktop_services::catalog_ops::save_custom_definition;
use cashpilot_desktop_services::{CustomDefinition, CustomEnv, DesktopCatalogProvider};
use cashpilot_desktop_start::deploy::{Choice, Deploys, NewWallet, WalletChoice, WalletDeploy};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;
use support::docker::{AFTER, FakeDocker};
use support::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::runtime::Handle;

type Values = BTreeMap<String, String>;

const RACK: &str = "cashpilot-proxyrack";
/// The deploy itself, not what is made for the filter of the fence.
const CREATE: &str = "/containers/create?name=cashpilot-proxyrack";
/// The container that puts the filter of the fence in place.
const FENCE: &str = "/containers/create?name=cashpilot-fence";
const RACK_YML: &str = r#"
name: Rack
slug: proxyrack
category: bandwidth
status: active
description: Shares bandwidth
short_description: Shares bandwidth
docker:
  image: example/rack:1
  volumes: ["rack-data:/data"]
  volume_per_copy: true
  env:
    - key: UUID
      per_device: true
      label: Device UUID
      required: true
      secret: false
    - key: API_KEY
      label: API Key
      required: false
      secret: true
device_link:
  id_env: UUID
  url: "https://example.com/devices"
  id_shape: "[0-9a-f]{64}"
  steps: "Add it there."
"#;
/// It keeps the words of its wallet in a file.
const WALLET_YML: &str = r#"
name: Rack
slug: proxyrack
category: storage
status: active
description: Keeps files
short_description: Keeps files
docker:
  image: example/rack:1
  volumes: ["rack-data:/data"]
  env:
    - key: SEED
      label: Seed phrase
      required: false
      secret: true
      seed_file:
        path: /data/node.yml
        key: recoveryPhrase
        words: 12
        generate: ["seed"]
        phrase_pattern: '(?m)^Phrase: ([a-z]+(?: [a-z]+){11})$'
        address_pattern: '(?m)^Address ([0-9a-f]{76})$'
payout:
  chain: sia
"#;
/// Built here, so that no text of this file looks like a key.
fn key(n: u8) -> String {
    format!("k{n}-{}", "x9".repeat(12))
}

/// The ID of a device, as the provider wants it.
fn id(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

fn login(uuid: &str, api_key: &str) -> Values {
    let pairs = [("UUID", uuid), ("API_KEY", api_key)];
    pairs.map(|(k, v)| (k.to_owned(), v.to_owned())).into()
}

/// A provider that gives each question about a device the same answer, and notes the questions.
#[derive(Clone)]
struct Provider {
    base: String,
    asked: Arc<Mutex<Vec<String>>>,
    says: Arc<Mutex<(u16, Value)>>,
}

impl Provider {
    async fn new(status: u16, body: Value) -> Self {
        let port = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let this = Self {
            base: format!("http://{}", port.local_addr().unwrap()),
            asked: Arc::default(),
            says: Arc::new(Mutex::new((status, body))),
        };
        let all = this.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = port.accept().await {
                let this = all.clone();
                tokio::spawn(async move {
                    let Some(request) = whole(&mut stream).await else {
                        return;
                    };
                    this.asked.lock().unwrap().push(request);
                    let (status, body) = this.says.lock().unwrap().clone();
                    let body = body.to_string();
                    let answer = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(answer.as_bytes()).await;
                });
            }
        });
        this
    }

    async fn agrees() -> Self {
        Self::new(200, json!({"status": "success"})).await
    }

    fn now_says(&self, status: u16, body: Value) {
        *self.says.lock().unwrap() = (status, body);
    }

    fn additions(&self) -> usize {
        let asked = self.asked.lock().unwrap();
        asked.iter().filter(|r| r.contains("/device/add")).count()
    }
}

/// The whole request with its body.
async fn whole(stream: &mut tokio::net::TcpStream) -> Option<String> {
    let (mut request, mut part) = (Vec::new(), [0; 1024]);
    loop {
        let text = String::from_utf8_lossy(&request).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let head = head.to_ascii_lowercase();
            let long = head.split("content-length: ").nth(1);
            let long = long.and_then(|l| l.lines().next()?.parse().ok());
            if body.len() >= long.unwrap_or(0) {
                return Some(text);
            }
        }
        match stream.read(&mut part).await {
            Ok(n) if n > 0 => request.extend_from_slice(&part[..n]),
            _ => return None,
        }
    }
}

/// The provider does not tell the devices apart, so more than one copy may run.
fn rack_with_copies() -> &'static str {
    RACK_YML.split("device_link:").next().unwrap()
}

async fn open(docker: &FakeDocker, dir: &Path, provider: &Provider) -> Started {
    open_with(docker, dir, provider, RACK_YML).await
}

async fn open_with(docker: &FakeDocker, dir: &Path, provider: &Provider, yml: &str) -> Started {
    let app = just_started(docker, dir, provider, yml);
    app.in_order().await;
    app.events.0.lock().unwrap().clear();
    app
}

/// The app before the end of its first round, and of its first look at the fence.
fn just_started(docker: &FakeDocker, dir: &Path, provider: &Provider, yml: &str) -> Started {
    let mut parts = parts(docker.port, Arc::new(keychain()));
    let files = [("rack.yml".into(), yml.as_bytes())];
    let catalog = cashpilot_catalog::Catalog::load_entries(files, None).unwrap();
    assert!(
        catalog.diagnostics().is_empty(),
        "{:?}",
        catalog.diagnostics()
    );
    parts.catalog = Arc::new(DesktopCatalogProvider::new(Arc::new(catalog)));
    parts.providers = asked_at(&provider.base);
    parts.fleet = fleet_at(&provider.base);
    let app = with_parts(parts);
    app.desktop
        .start(options(dir, false), &Handle::current(), &a_turn())
        .unwrap();
    app
}

impl Started {
    fn deploys(&self) -> &Arc<Deploys> {
        &self.desktop.deploys
    }

    async fn deploy(&self, values: &Values) -> Result<(), String> {
        let done = self
            .deploys()
            .deploy("proxyrack", values, Choice::default());
        done.await.map(drop)
    }

    fn saved(&self) -> Values {
        self.get_credentials("proxyrack").unwrap()
    }

    /// Which device needs no manual step, as the window shows it.
    async fn added(&self) -> Option<String> {
        let mut state = self.get_app_state().await.unwrap();
        self.desktop.fleet.fill(&mut state).unwrap();
        state.added_devices.get("proxyrack").cloned()
    }
}

/// Another process adds a service of the user, and this one did not read the store since.
fn add_own(app: &Started, name: &str, secret: &str) -> String {
    let mine = CustomDefinition {
        name: name.to_owned(),
        image: "example/mine:1".to_owned(),
        env: vec![CustomEnv {
            key: "LOGIN".to_owned(),
            value: secret.to_owned(),
            secret: true,
        }],
        ..CustomDefinition::default()
    };
    save_custom_definition(app, "", &mine).unwrap().0
}

/// Begin `work` as far as it goes without waiting for anything.
async fn begun<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    let mut work = Box::pin(work);
    let waits = std::future::poll_fn(|cx| Poll::Ready(work.as_mut().poll(cx).is_pending()));
    assert!(waits.await, "it did not wait");
    tokio::spawn(work)
}

fn last_env(docker: &FakeDocker) -> Vec<String> {
    docker.envs(RACK).pop().expect("a container was made")
}

/// The pending devices of the provider, with the seconds until the next try.
fn pending(dir: &Path) -> Vec<(String, i64)> {
    let db = db(dir);
    let mut all = db
        .prepare("SELECT device_id, next_at - first_at FROM pending_device_links ORDER BY 1")
        .unwrap();
    let rows = all.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    rows.map(Result::unwrap).collect()
}

fn balances(dir: &Path) -> i64 {
    let count = "SELECT COUNT(*) FROM earnings WHERE platform = 'proxyrack'";
    db(dir).query_row(count, [], |r| r.get(0)).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_saves_the_login_adds_the_device_and_reads_the_balance() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let provider = Provider::agrees().await;
    let app = open(&docker, dir.path(), &provider).await;
    assert_eq!(balances(dir.path()), 0);
    let typed = login(&id(1), &key(1));
    app.deploy(&typed).await.unwrap();

    assert_eq!(docker.status(RACK).as_deref(), Some("running"));
    assert!(last_env(&docker).contains(&format!("API_KEY={}", key(1))));
    assert_eq!(app.saved(), typed);
    assert_eq!(provider.additions(), 1);
    assert_eq!(app.added().await, Some(id(1)));
    assert!(app.events.changed(), "the window did not hear of it");
    until("a balance", || balances(dir.path()) > 0).await;
    assert_eq!(app.events.errors(), [""; 0]);
    assert!(!app.events.said().contains(&key(1)));
    app.close().await;
}

/// The window never has the saved secret, so an empty box means "as it was".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_secret_keeps_the_saved_one() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path(), &Provider::agrees().await).await;
    let earnings = &app.desktop.earnings;
    let before = login(&id(1), &key(1));
    earnings.save_credentials("proxyrack", &before).unwrap();

    app.deploy(&login(&id(2), " ")).await.unwrap();
    let env = last_env(&docker);
    assert!(env.contains(&format!("API_KEY={}", key(1))));
    assert!(env.contains(&format!("UUID={}", id(2))));
    assert_eq!(app.saved(), login(&id(2), &key(1)));

    // Nothing typed at all, as for "deploy again".
    app.deploy(&Values::new()).await.unwrap();
    assert!(last_env(&docker).contains(&format!("UUID={}", id(2))));
    assert_eq!(app.saved(), login(&id(2), &key(1)));
    app.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_docker_nothing_is_saved_and_the_user_reads_why() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path(), &Provider::agrees().await).await;
    docker.set_down(true);
    let refused = app.deploy(&login(&id(1), &key(1))).await.unwrap_err();
    assert!(refused.starts_with("Docker is not ready"), "{refused}");
    assert!(refused.ends_with("Nothing was deployed."), "{refused}");
    assert_eq!(app.events.errors(), [refused]);
    assert_eq!(app.saved(), Values::new());
    app.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wrong_form_is_refused_before_docker_is_asked() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path(), &Provider::agrees().await).await;
    let no_id = app.deploy(&login("", &key(1))).await.unwrap_err();
    let choice = Choice {
        image: Some("not an image".to_owned()),
        ..Choice::default()
    };
    let typed = login(&id(1), &key(1));
    let image = app.deploys().deploy("proxyrack", &typed, choice);
    let image = image.await.unwrap_err();
    assert_eq!(app.events.errors(), [no_id, image]);
    assert!(!docker.asked(CREATE));
    assert_eq!(app.saved(), Values::new());
    let nobody = app.deploys().deploy("nobody", &typed, Choice::default());
    assert!(nobody.await.is_err());
    app.close().await;
}

/// The logins that work stay, and what Docker repeats of the new ones is not shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_that_fails_leaves_the_saved_login() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let provider = Provider::agrees().await;
    let app = open(&docker, dir.path(), &provider).await;
    let works = login(&id(1), &key(1));
    app.deploy(&works).await.unwrap();
    docker.refuse(CREATE);
    docker.refuse_with(&format!("invalid variable API_KEY={}", key(2)));
    let failed = app.deploy(&login(&id(2), &key(2))).await.unwrap_err();
    assert!(failed.contains("invalid variable API_KEY="), "{failed}");
    assert!(!failed.contains(&key(2)), "{failed}");
    assert_eq!(app.saved(), works);
    assert_eq!(provider.additions(), 1);
    assert_eq!(app.added().await, Some(id(1)));
    app.close().await;
}

/// A login without anything typed is the saved one, and the user can save another while the deploy
/// waits. The device of the one that runs is added, and no other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_device_that_runs_is_the_one_that_is_added() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let provider = Provider::agrees().await;
    let app = open(&docker, dir.path(), &provider).await;
    let save = |n| {
        let earnings = &app.desktop.earnings;
        earnings.save_credentials("proxyrack", &login(&id(n), &key(n)))
    };
    save(1).unwrap();
    // From here on only the deploy asks for it.
    app.filtered().await;
    docker.hold("GET /version");
    let nothing = Values::new();
    let saves = async {
        docker.arrived("GET /version").await;
        save(2).unwrap();
        docker.let_go("GET /version");
    };
    let (done, ()) = tokio::join!(app.deploy(&nothing), saves);
    done.unwrap();
    assert!(last_env(&docker).contains(&format!("UUID={}", id(2))));
    assert_eq!(app.added().await, Some(id(2)));
    assert_eq!(provider.additions(), 1);
    app.close().await;
}

/// The user saves another login while a deploy with a typed one waits. The saved one stays, and the
/// device that is added is the one that runs, with the API key that its container got: the typed
/// one, or the one saved meanwhile where there was none before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_newer_login_is_kept_and_the_device_that_runs_is_added() {
    let whole = login(&id(3), &key(3));
    let mut without_key = whole.clone();
    without_key.remove("API_KEY");
    for (typed, runs_with) in [(whole, 3), (without_key, 2)] {
        let dir = tempfile::tempdir().unwrap();
        let docker = FakeDocker::new("ENGINE-1");
        let provider = Provider::agrees().await;
        let app = open(&docker, dir.path(), &provider).await;
        let save = |n| {
            let earnings = &app.desktop.earnings;
            earnings.save_credentials("proxyrack", &login(&id(n), &key(n)))
        };
        // From here on only the deploy asks for it.
        app.filtered().await;
        docker.hold("GET /version");
        let saves = async {
            docker.arrived("GET /version").await;
            save(2).unwrap();
            docker.let_go("GET /version");
        };
        let (done, ()) = tokio::join!(app.deploy(&typed), saves);
        done.unwrap();
        assert_eq!(app.saved(), login(&id(2), &key(2)));
        let env = last_env(&docker);
        assert!(env.contains(&format!("UUID={}", id(3))));
        assert!(env.contains(&format!("API_KEY={}", key(runs_with))));
        assert_eq!(provider.additions(), 1);
        // The window shows it for the account that it was added to, and not for another one.
        let shown = (runs_with == 2).then(|| id(3));
        assert_eq!(app.added().await, shown, "with key {runs_with}");
        save(runs_with).unwrap();
        assert_eq!(app.added().await, Some(id(3)), "with key {runs_with}");
        app.close().await;
    }
}

/// The second copy fails, and the first one runs with the new login.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_login_that_runs_in_the_first_copy_is_kept_for_the_next_try() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let provider = Provider::agrees().await;
    let app = open_with(&docker, dir.path(), &provider, rack_with_copies()).await;
    docker.refuse(&format!("{CREATE}-2"));
    let typed = login(&id(1), &key(1));
    let two = Choice {
        instances: Some(2),
        ..Choice::default()
    };
    let failed = app.deploys().deploy("proxyrack", &typed, two);
    let failed = failed.await.unwrap_err();
    assert!(
        failed.starts_with("[deploy_credentials_saved] "),
        "{failed}"
    );
    assert!(failed.ends_with("will use them on retry."), "{failed}");
    // The mark is for the page alone. The note on the screen says only what went wrong.
    let [told] = &app.events.errors()[..] else {
        panic!("told more than once: {}", app.events.said());
    };
    assert!(failed.contains(told.as_str()) && !told.contains("deploy_credentials_saved"));
    assert_eq!(app.saved(), typed);
    assert_eq!(provider.additions(), 0);
    assert!(app.events.changed(), "the window did not hear of it");
    // It finds the copy that runs, and the number that the next try asks for.
    let state = app.get_app_state().await.unwrap();
    let shown = state.deployments.iter().map(|d| (&*d.slug, d.instances));
    assert_eq!(shown.collect::<Vec<_>>(), [("proxyrack", 2)]);
    app.close().await;
}

/// The copy that is one too many is gone and its volume is not. The service runs, so everything
/// after a deploy happens, and the user reads what is left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_volume_that_is_left_does_not_undo_the_deploy() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let provider = Provider::agrees().await;
    let app = open_with(&docker, dir.path(), &provider, rack_with_copies()).await;
    let copies = |n| Choice {
        instances: Some(n),
        ..Choice::default()
    };
    let first = login(&id(1), &key(1));
    let done = app.deploys().deploy("proxyrack", &first, copies(2));
    done.await.unwrap();
    app.close().await;

    // The catalog changed since: each device has an ID, so one copy is all that may run.
    let app = open(&docker, dir.path(), &provider).await;
    let second = login(&id(2), &key(2));
    let refused = app.deploys().deploy("proxyrack", &second, copies(2));
    let refused = refused.await.unwrap_err();
    assert_eq!(
        refused,
        "Rack knows each device by its Device UUID, which two copies would share."
    );
    assert_eq!(app.saved(), first);
    app.events.0.lock().unwrap().clear();
    docker.refuse("DELETE /volumes/");
    let left = app.deploy(&second).await.unwrap_err();
    assert!(!left.contains("deploy_credentials_saved"), "{left}");
    assert_eq!(app.events.errors(), [left]);
    assert_eq!(docker.status("cashpilot-proxyrack-2"), None);
    assert_eq!(app.saved(), second);
    assert_eq!(app.added().await, Some(id(2)));
    app.close().await;
}

/// A copy runs with the new login and the store did not take it. What asks the provider reads the
/// saved one, which is of another account, so nobody is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_login_that_is_not_saved_adds_no_device_and_reads_no_balance() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let provider = Provider::agrees().await;
    let app = open(&docker, dir.path(), &provider).await;
    let before = login(&id(1), &key(1));
    let earnings = &app.desktop.earnings;
    // The app reads all balances once at its start. On a slow computer that would come after the
    // line below and ask with this login. This test is about what the deploy asks.
    earnings.stop_scheduler().await;
    earnings.save_credentials("proxyrack", &before).unwrap();
    app.events.0.lock().unwrap().clear();
    let trigger = "CREATE TRIGGER broken BEFORE INSERT ON credentials
                   BEGIN SELECT RAISE(ABORT, 'the disk is broken'); END";
    db(dir.path()).execute_batch(trigger).unwrap();
    let failed = app.deploy(&login(&id(2), &key(2))).await.unwrap_err();
    assert!(failed.contains("the disk is broken"), "{failed}");
    assert!(!failed.contains(&key(2)), "{failed}");
    assert_eq!(docker.status(RACK).as_deref(), Some("running"));
    assert_eq!(app.events.errors(), [failed]);
    assert!(app.events.changed(), "the window did not hear of it");
    assert_eq!(app.saved(), before);

    // The next one asks for both, so a question of this one would be there by then.
    let repair = "DROP TRIGGER broken";
    db(dir.path()).execute_batch(repair).unwrap();
    app.deploy(&login(&id(3), &key(3))).await.unwrap();
    let asked = |n: u8, what: &dyn Fn(&str) -> bool| {
        let asked = provider.asked.lock().unwrap();
        asked.iter().any(|r| what(r) && r.contains(&key(n)))
    };
    let balance = |r: &str| !r.contains("/device/add");
    until("a balance", || asked(3, &balance)).await;
    for old in [1, 2] {
        assert!(!asked(old, &|_| true), "asked with login {old}");
    }
    app.close().await;
}

/// Docker repeats a variable of a service that the user made, and no catalog says which are secret.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_secret_of_a_service_of_the_user_is_in_no_error() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path(), &Provider::agrees().await).await;
    let slug = add_own(&app, "Mine", &key(4));
    docker.refuse("/containers/create?name=cashpilot-custom-mine");
    docker.refuse_with(&format!("invalid variable LOGIN={}", key(4)));
    let deploys = app.deploys();
    let nothing = Values::new();
    let failed = deploys.deploy(&slug, &nothing, Choice::default());
    let failed = failed.await.unwrap_err();
    assert!(failed.contains("invalid variable LOGIN="), "{failed}");
    assert!(!failed.contains(&key(4)), "{failed}");
    assert_eq!(app.events.errors().len(), 1);
    assert!(!app.events.said().contains(&key(4)));
    app.close().await;
}

/// The public example of the word list, which nobody uses.
fn words() -> String {
    format!("{}about", "abandon ".repeat(11))
}

fn wallet(mode: &str, phrase: &str) -> Choice {
    Choice {
        wallet: WalletChoice::new(mode, phrase.to_owned()),
        ..Choice::default()
    }
}

async fn deploy_wallet(app: &Started, choice: Choice) -> Result<WalletDeploy, String> {
    let deploys = app.deploys();
    deploys
        .deploy_wallet("proxyrack", &Values::new(), choice)
        .await
}

/// Everything that this app wrote or told, but for the answer to the owner.
fn everything(app: &Started, dir: &Path) -> String {
    let mut all = app.events.said();
    for file in walk(dir) {
        all.push_str(&String::from_utf8_lossy(&std::fs::read(file).unwrap()));
    }
    all
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        match path.is_dir() {
            true => all.extend(walk(&path)),
            false => all.push(path),
        }
    }
    all
}

fn history(dir: &Path) -> Vec<String> {
    let db = db(dir);
    let all = "SELECT event FROM runtime_events WHERE event LIKE 'wallet_reveal%' ORDER BY id";
    let mut all = db.prepare(all).unwrap();
    let rows = all.query_map([], |r| r.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

/// The answer to the deploy says that there is a new wallet. Its words go to nobody but the owner
/// who asks for them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_wallet_is_told_and_only_its_owner_gets_the_words() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open_with(&docker, dir.path(), &Provider::agrees().await, WALLET_YML).await;
    docker.prints(&format!("Phrase: {}\n", words()));
    let made = deploy_wallet(&app, wallet("generate", "")).await.unwrap();
    assert_eq!(made.error, "");
    assert!(made.deployment.is_some());
    let its = made.wallet.clone().unwrap();
    assert_eq!((its.created, its.new_wallet), (true, NewWallet::Made));
    assert_eq!(its.address.len(), 76);
    assert_eq!(docker.status(RACK).as_deref(), Some("running"));
    let told = format!("{made:?}{}", serde_json::to_string(&made).unwrap());
    assert!(!told.contains("abandon"));

    // The next deploy leaves it, whatever it asks for, and it is no new one.
    let again = deploy_wallet(&app, wallet("generate", "")).await.unwrap();
    let again = again.wallet.unwrap();
    assert_eq!((again.created, again.new_wallet), (false, NewWallet::No));
    assert_eq!(again.address, its.address);
    // A deploy that does not know wallets keeps it too.
    app.deploy(&Values::new()).await.unwrap();

    let reveal = |typed| app.deploys().reveal_wallet("proxyrack", typed);
    let wrong = reveal("Other").await.unwrap_err();
    assert!(!wrong.contains("abandon"), "{wrong}");
    for name in [" rack ", "PROXYRACK"] {
        assert_eq!(reveal(name).await.unwrap().reveal(), words());
    }
    let late = reveal("Rack").await.unwrap_err();
    assert!(late.contains('3') && late.contains("10"), "{late}");
    let refused = "wallet_reveal_refused";
    let shown = "wallet_revealed";
    assert_eq!(history(dir.path()), [refused, shown, shown, refused]);

    assert!(
        app.deploys()
            .reveal_wallet("nobody", "nobody")
            .await
            .is_err()
    );
    for env in docker.envs(RACK) {
        assert!(!env.concat().contains("abandon"));
    }
    app.close().await;
    assert!(!everything(&app, dir.path()).contains("abandon"));
}

/// Nobody has the words of a new wallet yet, so nothing may keep them from its owner: no earlier
/// question and no name. That ends when the owner wrote them down.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_look_at_a_new_wallet_is_always_possible() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open_with(&docker, dir.path(), &Provider::agrees().await, WALLET_YML).await;
    let look = |typed| app.deploys().reveal_wallet("proxyrack", typed);
    // The three questions of these ten minutes. One without a name counts too.
    for typed in ["", "Other", "Rack"] {
        assert!(look(typed).await.is_err());
    }
    docker.prints(&format!("Phrase: {}\n", words()));
    deploy_wallet(&app, wallet("generate", "")).await.unwrap();
    // A name is a question like any other.
    assert!(look("Rack").await.unwrap_err().contains("10"));
    for _ in 0..5 {
        assert_eq!(look("").await.unwrap().reveal(), words());
    }
    // It is still the same wallet.
    deploy_wallet(&app, wallet("keep", "")).await.unwrap();
    assert_eq!(look("").await.unwrap().reveal(), words());
    app.deploys().words_written("proxyrack");
    assert!(look("").await.unwrap_err().contains("10"));
    app.close().await;
}

/// The data of the service is gone, and the user brings a wallet of their own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wallet_of_the_user_ends_the_first_look_at_a_new_one() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open_with(&docker, dir.path(), &Provider::agrees().await, WALLET_YML).await;
    docker.prints(&format!("Phrase: {}\n", words()));
    deploy_wallet(&app, wallet("generate", "")).await.unwrap();
    let look = || app.deploys().reveal_wallet("proxyrack", "");
    assert!(look().await.is_ok());
    docker.loses_the_wallet();
    let its = deploy_wallet(&app, wallet("import", &words())).await;
    let its = its.unwrap().wallet.unwrap();
    assert_eq!((its.created, its.new_wallet), (true, NewWallet::No));
    assert!(look().await.is_err());
    app.close().await;
}

/// The owner has the words already.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wallet_of_the_user_is_no_new_one() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open_with(&docker, dir.path(), &Provider::agrees().await, WALLET_YML).await;
    let short = deploy_wallet(&app, wallet("import", "abandon about")).await;
    assert!(!short.unwrap_err().contains("abandon"));
    let typed = format!(" {} ", words().to_uppercase());
    let done = deploy_wallet(&app, wallet("import", &typed)).await.unwrap();
    let its = done.wallet.unwrap();
    assert_eq!((its.created, its.new_wallet), (true, NewWallet::No));
    let nameless = app.deploys().reveal_wallet("proxyrack", "").await;
    assert!(nameless.is_err(), "the words of the user without a name");
    let words_of = app.deploys().reveal_wallet("proxyrack", "Rack").await;
    assert_eq!(words_of.unwrap().reveal(), words());
    app.close().await;
    assert!(
        !everything(&app, dir.path())
            .to_lowercase()
            .contains("abandon")
    );
}

/// Docker goes away after the wallet is written and before anybody knows whether a copy runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_that_nobody_can_end_says_that_a_wallet_may_be_there() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open_with(&docker, dir.path(), &Provider::agrees().await, WALLET_YML).await;
    docker.prints(&format!("Phrase: {}\n", words()));
    let created = format!("{AFTER}{CREATE}");
    docker.hold(&created);
    let goes = async {
        docker.arrived(&created).await;
        docker.set_down(true);
        docker.let_go(&created);
    };
    let (done, ()) = tokio::join!(deploy_wallet(&app, wallet("generate", "")), goes);
    let done = done.unwrap();
    assert!(!done.error.is_empty() && done.deployment.is_none());
    assert_ne!(done.wallet.unwrap().new_wallet, NewWallet::No);
    assert!(!done.error.contains("abandon"), "{}", done.error);
    docker.set_down(false);
    app.close().await;
}

/// The service runs with its new wallet, and only the note about it failed. The owner still has to
/// write the words down.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_wallet_that_runs_is_told_also_when_the_deploy_failed() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open_with(&docker, dir.path(), &Provider::agrees().await, WALLET_YML).await;
    docker.prints(&format!("Phrase: {}\n", words()));
    let trigger = "CREATE TRIGGER broken BEFORE INSERT ON deployments
                   BEGIN SELECT RAISE(ABORT, 'the disk is broken'); END";
    db(dir.path()).execute_batch(trigger).unwrap();
    let done = deploy_wallet(&app, wallet("generate", "")).await.unwrap();
    assert!(done.error.contains("the disk is broken"), "{}", done.error);
    assert_eq!(docker.status(RACK).as_deref(), Some("running"));
    let its = done.wallet.unwrap();
    assert_eq!((its.new_wallet, its.address.len()), (NewWallet::Made, 76));
    for typed in ["Rack", ""] {
        let shown = app.deploys().reveal_wallet("proxyrack", typed).await;
        assert_eq!(shown.unwrap().reveal(), words());
    }
    app.close().await;
}

/// The same for a wallet of the user, in the place of a new one that nobody has written down: the
/// words of the user are not to be had without the name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wallet_of_the_user_ends_the_first_look_also_when_the_deploy_failed() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open_with(&docker, dir.path(), &Provider::agrees().await, WALLET_YML).await;
    docker.prints(&format!("Phrase: {}\n", words()));
    deploy_wallet(&app, wallet("generate", "")).await.unwrap();
    let look = |typed| app.deploys().reveal_wallet("proxyrack", typed);
    // A deploy that is refused changes nothing about it.
    docker.refuse(CREATE);
    let refused = deploy_wallet(&app, wallet("keep", "")).await;
    assert!(refused.is_err());
    docker.refuse_nothing();
    assert!(look("").await.is_ok());

    docker.loses_the_wallet();
    let trigger = "CREATE TRIGGER broken BEFORE INSERT ON deployments
                   BEGIN SELECT RAISE(ABORT, 'the disk is broken'); END";
    db(dir.path()).execute_batch(trigger).unwrap();
    let done = deploy_wallet(&app, wallet("import", &words())).await;
    assert!(look("").await.is_err(), "the words of the user");
    assert_eq!(look("Rack").await.unwrap().reveal(), words());
    // The page has to forget the new one.
    let done = done.unwrap();
    assert!(done.error.contains("the disk is broken"), "{}", done.error);
    let its = done.wallet.unwrap();
    assert_eq!((its.created, its.new_wallet), (true, NewWallet::No));
    app.close().await;
}

/// The wallet is written, no copy can be made, and Docker does not let the file be put back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_wallet_that_cannot_be_taken_back_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open_with(&docker, dir.path(), &Provider::agrees().await, WALLET_YML).await;
    docker.prints(&format!("Phrase: {}\n", words()));
    let written = format!("{AFTER}PUT /containers/");
    docker.hold(&written);
    let breaks = async {
        docker.arrived(&written).await;
        docker.refuse(CREATE);
        docker.let_go(&written);
    };
    let (done, ()) = tokio::join!(deploy_wallet(&app, wallet("generate", "")), breaks);
    let done = done.unwrap();
    assert_eq!(done.wallet.unwrap().new_wallet, NewWallet::Unknown);
    assert!(
        done.error.contains("stays in /data/node.yml"),
        "{}",
        done.error
    );
    // As that text says: another deploy keeps it, and then its words can be read.
    docker.refuse_nothing();
    let kept = deploy_wallet(&app, wallet("keep", "")).await.unwrap();
    assert_eq!(kept.wallet.unwrap().new_wallet, NewWallet::No);
    let look = app.deploys().reveal_wallet("proxyrack", "").await;
    assert_eq!(look.unwrap().reveal(), words());
    app.close().await;
}

/// It has no wallet, whatever is asked for and whatever became of its deploy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_that_keeps_no_wallet_never_tells_of_one() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path(), &Provider::agrees().await).await;
    let created = format!("{AFTER}{CREATE}");
    docker.hold(&created);
    let goes = async {
        docker.arrived(&created).await;
        docker.set_down(true);
        docker.let_go(&created);
    };
    let (typed, choice) = (login(&id(1), &key(1)), wallet("generate", ""));
    let deploy = app.deploys().deploy_wallet("proxyrack", &typed, choice);
    let (done, ()) = tokio::join!(deploy, goes);
    let failed = done.unwrap_err();
    assert!(failed.contains("may run"), "{failed}");
    docker.set_down(false);
    app.close().await;
}

/// The money would go to an address that these words do not open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_wallet_with_the_address_of_another_is_not_used() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open_with(&docker, dir.path(), &Provider::agrees().await, WALLET_YML).await;
    let other = "0a".repeat(38);
    docker.prints(&format!("Phrase: {}\nAddress {other}\n", words()));
    let refused = deploy_wallet(&app, wallet("generate", ""))
        .await
        .unwrap_err();
    assert!(!refused.contains("abandon"), "{refused}");
    assert_eq!(docker.status(RACK), None);
    assert!(!docker.asked("PUT /containers/"), "the wallet was written");
    app.close().await;
}

/// A deploy without a choice never makes a wallet: its answer could not tell of one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_without_a_wallet_is_refused_and_gets_none() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open_with(&docker, dir.path(), &Provider::agrees().await, WALLET_YML).await;
    let refused = app.deploy(&Values::new()).await.unwrap_err();
    assert!(refused.contains(" has no wallet yet."), "{refused}");
    assert!(refused.ends_with("Nothing was deployed."), "{refused}");
    assert_eq!(app.events.errors(), [refused]);
    assert_eq!(docker.status(RACK), None);
    assert!(!docker.asked("-wallet-new"), "a wallet was made");
    assert!(!docker.asked("PUT /containers/"), "a wallet was written");
    app.close().await;
}

/// A deploy that waits for another one ends with the app, and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_that_waits_ends_when_the_app_closes() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path(), &Provider::agrees().await).await;
    docker.hold(CREATE);
    let deploy = || {
        let deploys = Arc::clone(app.deploys());
        async move {
            let typed = login(&id(1), &key(1));
            let done = deploys.deploy("proxyrack", &typed, Choice::default());
            done.await.map(drop)
        }
    };
    let first = tokio::spawn(deploy());
    docker.arrived(CREATE).await;
    let second = begun(deploy()).await;
    let release = async {
        app.cancellation_token().cancelled().await;
        let closing = cashpilot_desktop_app::i18n::say("go.runtime.lock.closing", &[]);
        assert_eq!(second.await.unwrap(), Err(closing));
        docker.let_go(CREATE);
    };
    tokio::join!(app.close(), release);
    assert!(first.await.unwrap().is_err());
}

/// Wherever a deploy waits when the app closes, the user reads that it closes: nothing is wrong
/// with Docker, and the fence refused nothing. Nothing is made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_that_waits_for_docker_ends_when_the_app_closes() {
    // The question whether Docker runs, and the filter of the fence.
    for what in ["GET /version", FENCE] {
        let dir = tempfile::tempdir().unwrap();
        let docker = FakeDocker::new("ENGINE-1");
        let app = open(&docker, dir.path(), &Provider::agrees().await).await;
        // From here on only the deploy asks for it.
        app.filtered().await;
        docker.hold(what);
        let deploys = Arc::clone(app.deploys());
        let deploy = tokio::spawn(async move {
            let typed = login(&id(1), &key(1));
            let done = deploys.deploy("proxyrack", &typed, Choice::default());
            done.await.map(drop)
        });
        let said = app.closes_during(&docker, what, deploy).await;
        assert_eq!(said, Err(closing()), "{what}");
        assert!(!docker.asked(CREATE), "{what}");
    }
}

/// The user changes a service of their own while a deploy of it waits. The new one is judged, as it
/// is the one that runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_that_changes_while_a_deploy_waits_is_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path(), &Provider::agrees().await).await;
    let mut mine = CustomDefinition {
        name: "Mine".to_owned(),
        image: "example/mine:1".to_owned(),
        data_path: "/data".to_owned(),
        ..CustomDefinition::default()
    };
    let (slug, _) = save_custom_definition(&app, "", &mine).unwrap();
    let deploy = |instances| {
        let (deploys, slug) = (Arc::clone(app.deploys()), slug.clone());
        let choice = Choice {
            instances,
            ..Choice::default()
        };
        async move { deploys.deploy(&slug, &Values::new(), choice).await }
    };
    // Two copies would share its data.
    let refused = deploy(Some(2)).await.unwrap_err();
    assert!(refused.contains("two copies would share"), "{refused}");
    let create = "/containers/create?name=cashpilot-custom-mine";
    docker.hold(create);
    let first = tokio::spawn(deploy(None));
    docker.arrived(create).await;
    let second = begun(deploy(Some(2))).await;
    mine.data_path = String::new();
    save_custom_definition(&app, &slug, &mine).unwrap();
    docker.let_go(create);
    first.await.unwrap().unwrap();
    assert_eq!(second.await.unwrap().unwrap().instances, 2);
    app.close().await;
}

/// The user saves a login while a deploy waits for another one. The form of that deploy is older.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_login_saved_while_a_deploy_waits_stays() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path(), &Provider::agrees().await).await;
    docker.hold(CREATE);
    let deploy = |n: u8| {
        let deploys = Arc::clone(app.deploys());
        let typed = login(&id(n), &key(n));
        async move {
            let done = deploys.deploy("proxyrack", &typed, Choice::default());
            done.await.map(drop)
        }
    };
    let first = tokio::spawn(deploy(1));
    docker.arrived(CREATE).await;
    let second = begun(deploy(2)).await;
    let newest = login(&id(3), &key(3));
    let earnings = Arc::clone(&app.desktop.earnings);
    earnings.save_credentials("proxyrack", &newest).unwrap();
    docker.let_go(CREATE);
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    assert!(last_env(&docker).contains(&format!("UUID={}", id(2))));
    assert_eq!(app.saved(), newest);
    app.close().await;
}

/// The provider does not know a new device at once. It is asked again later, but not for a device
/// that this deploy replaced. A device that is not added needs the manual step again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_is_not_known_yet_is_added_later() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let provider = Provider::agrees().await;
    let app = open(&docker, dir.path(), &provider).await;
    app.deploy(&login(&id(1), &key(1))).await.unwrap();
    assert_eq!(app.added().await, Some(id(1)));

    provider.now_says(400, json!({"details": "Unknown device, try again later"}));
    for n in [2, 3] {
        app.deploy(&login(&id(n), &key(1))).await.unwrap();
        assert_eq!(app.added().await, None);
        assert_eq!(pending(dir.path()), [(id(n), 6 * 60)]);
    }

    provider.now_says(200, json!({"status": "success"}));
    app.deploy(&Values::new()).await.unwrap();
    assert_eq!(app.added().await, Some(id(3)));
    assert_eq!(pending(dir.path()), []);

    provider.now_says(403, json!({"status": "error"}));
    app.deploy(&Values::new()).await.unwrap();
    assert_eq!(app.added().await, None);
    assert_eq!(pending(dir.path()), []);
    app.close().await;
}

/// The user saves another account for the same device, and then the first one again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_added_device_needs_the_manual_step_in_another_account() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let provider = Provider::agrees().await;
    let app = open(&docker, dir.path(), &provider).await;
    app.deploy(&login(&id(1), &key(1))).await.unwrap();
    assert_eq!(app.added().await, Some(id(1)));

    let save = |n| {
        app.save_credentials("proxyrack", &login(&id(1), &key(n)))
            .unwrap();
    };
    save(2);
    assert_eq!(app.added().await, None, "added to the old account");
    save(1);
    assert_eq!(app.added().await, Some(id(1)), "the old account again");

    save(2);
    app.deploy(&Values::new()).await.unwrap();
    assert_eq!(app.added().await, Some(id(1)), "added to the new one too");
    provider.now_says(403, json!({"status": "error"}));
    app.deploy(&Values::new()).await.unwrap();
    assert_eq!(app.added().await, None, "the last try did not add it");

    save(1);
    assert_eq!(app.added().await, Some(id(1)));
    app.delete_credentials("proxyrack").unwrap();
    assert_eq!(app.added().await, None, "no login is left");
    app.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_questions_before_a_deploy_change_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path(), &Provider::agrees().await).await;
    let step = app.deploys().admin_step("proxyrack").await.unwrap();
    assert_eq!(
        serde_json::to_value(step).unwrap(),
        json!({"needed": false})
    );
    assert!(app.deploys().admin_step("nobody").await.is_err());
    let report = app.deploys().preflight("proxyrack").await.unwrap();
    assert!(!report.not_checked.is_empty(), "the line is not measured");
    assert!(app.deploys().preflight("nobody").await.is_err());
    let (one, two) = (add_own(&app, "One", "a"), add_own(&app, "Two", "b"));
    app.deploys().admin_step(&one).await.unwrap();
    let three = add_own(&app, "Three", "c");
    app.deploys().preflight(&three).await.unwrap();
    assert_ne!(two, three);
    // It keeps no wallet in a file, so that is no try to see one.
    let none = app.deploys().reveal_wallet("proxyrack", "Rack").await;
    assert!(none.unwrap_err().contains("Rack"));
    assert_eq!(history(dir.path()), [""; 0]);
    assert!(!docker.asked(CREATE));
    app.close().await;
}

/// Right after the start the fence was never checked. A deploy waits for that check: it is not
/// refused, and it never runs outside the fence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_right_after_the_start_waits_for_the_fence() {
    for isolation in ["auto", "on"] {
        let dir = tempfile::tempdir().unwrap();
        let provider = Provider::agrees().await;
        isolate(dir.path(), &provider, isolation).await;
        let docker = FakeDocker::new("ENGINE-1");
        docker.hold(FENCE);
        let app = just_started(&docker, dir.path(), &provider, RACK_YML);
        docker.arrived(FENCE).await;
        let deploys = Arc::clone(app.deploys());
        let mut deploy = tokio::spawn(async move {
            let typed = login(&id(1), &key(1));
            let done = deploys.deploy("proxyrack", &typed, Choice::default());
            done.await.map(drop)
        });
        let early = tokio::time::timeout(Duration::from_secs(1), &mut deploy).await;
        assert!(early.is_err(), "{isolation}: it did not wait: {early:?}");
        assert!(!docker.asked(CREATE), "{isolation}");
        docker.let_go(FENCE);
        assert_eq!(deploy.await.unwrap(), Ok(()), "{isolation}");
        assert_eq!(docker.networks(RACK), ["cashpilot-isolated"], "{isolation}");
        app.close().await;
    }
}

/// The user reads what stops the fence, once, and nothing was touched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_without_a_fence_says_what_stops_it() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path(), &Provider::agrees().await).await;
    app.deploy(&login(&id(1), &key(1))).await.unwrap();
    let before = docker.id(RACK);
    docker.refuse_with("the kernel has no table");
    docker.refuse(FENCE);
    let said = app.deploy(&login(&id(1), &key(2))).await.unwrap_err();
    assert_eq!(said.matches("the kernel has no table").count(), 1, "{said}");
    assert_eq!(said.matches("could not be applied").count(), 1, "{said}");
    assert!(said.contains("was not touched"), "{said}");
    assert!(!said.contains(&key(2)), "a login is in the error");
    assert_eq!(docker.id(RACK), before);
    assert_eq!(docker.status(RACK).as_deref(), Some("running"));
    docker.refuse_nothing();
    app.close().await;
}

/// Save the setting in one life of the app, so that the next one starts with it.
async fn isolate(dir: &Path, provider: &Provider, isolation: &str) {
    let app = open(&FakeDocker::new("ENGINE-1"), dir, provider).await;
    let setting = [("isolation".to_owned(), isolation.to_owned())];
    app.save_settings(&setting.into()).await.unwrap();
    app.close().await;
}
