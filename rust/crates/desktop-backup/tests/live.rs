//! The import and the income export on the running app: the real catalog and a real database.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cashpilot_catalog::Catalog;
use cashpilot_desktop_app::{BoxFuture, DesktopApp};
use cashpilot_desktop_backup::compose::export_compose;
use cashpilot_desktop_backup::host::{AppContext, Dialogs, OpenDialog, SaveDialog};
use cashpilot_desktop_backup::importers::{
    ImportApplyRequest, ImportFile, ImportHost, ImportRequest, apply_import, preview_import,
};
use cashpilot_desktop_backup::income::export_income_csv;
use cashpilot_desktop_backup::live::Live;
use cashpilot_desktop_backup::store;
use cashpilot_desktop_earnings::testing::started;
use cashpilot_desktop_earnings::{
    EarningsApp, EarningsDeps, Exchange, FakeCollectorRegistry, LiveEarningsCatalog, RateSource,
    SystemClock,
};

/// Answers every request with one body, and keeps the addresses.
#[derive(Default)]
struct Rates {
    body: String,
    asked: Mutex<Vec<String>>,
}

impl RateSource for Rates {
    fn get(&self, url: String) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
        self.asked.lock().unwrap().push(url);
        Box::pin(async { Ok((200, self.body.clone().into_bytes())) })
    }
}

struct Case {
    live: Arc<Live>,
    desktop: Arc<DesktopApp>,
    rates: Arc<Rates>,
    dir: tempfile::TempDir,
}

impl Case {
    fn new(rates: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let desktop = started(dir.path(), Vec::new(), 0, &[], &[]).desktop;
        let services = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
        let shared = Arc::new(Catalog::load(services).unwrap());
        let catalog = Arc::new(LiveEarningsCatalog::new(shared, None));
        let rates = Arc::new(Rates {
            body: rates.to_owned(),
            ..Default::default()
        });
        let clock = Arc::new(SystemClock);
        let exchange = Exchange::new(Arc::clone(&rates) as Arc<_>, Arc::clone(&clock) as Arc<_>)
            .with_base_urls("http://cg", "http://fr");
        let earnings = EarningsApp::new(
            Arc::clone(&desktop),
            EarningsDeps {
                catalog: Arc::clone(&catalog) as Arc<_>,
                exchange: Arc::new(exchange),
                collectors: Arc::new(FakeCollectorRegistry::default()),
                checker: None,
                clock,
            },
        );
        Self {
            live: Arc::new(Live::new(earnings, catalog)),
            desktop,
            rates,
            dir,
        }
    }

    fn sql(&self, sql: &str) {
        self.desktop
            .write(|tx| tx.execute_batch(sql))
            .unwrap_or_else(|e| panic!("{e}: {sql}"));
    }

    /// The rows of an export through 2025-11-20, without the header.
    async fn export(&self, start: &str, currency: &str) -> Result<Vec<String>, String> {
        self.export_range(start, "2025-11-20", currency).await
    }

    async fn export_range(
        &self,
        start: &str,
        end: &str,
        currency: &str,
    ) -> Result<Vec<String>, String> {
        let path = self.dir.path().join("income.csv");
        let (live, desktop) = (Arc::clone(&self.live), Arc::clone(&self.desktop));
        let (start, end, currency) = (start.to_owned(), end.to_owned(), currency.to_owned());
        let saved = tokio::task::spawn_blocking(move || {
            let dialogs = SaveTo(path.to_string_lossy().into_owned());
            export_income_csv(&*desktop, &*live, &dialogs, &start, &end, &currency)
        });
        let path = saved.await.unwrap().map_err(|e| e.message)?;
        let csv = std::fs::read_to_string(path).unwrap();
        Ok(csv.lines().skip(1).map(str::to_owned).collect())
    }
}

struct SaveTo(String);

impl Dialogs for SaveTo {
    fn save(&self, _: &SaveDialog) -> Result<String, String> {
        Ok(self.0.clone())
    }
    fn open(&self, _: &OpenDialog) -> Result<String, String> {
        Ok(String::new())
    }
}

fn invented(tag: &str) -> String {
    ["invented", "test", tag].join("-")
}

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    let owned = |(k, v): &(&str, &str)| ((*k).to_owned(), (*v).to_owned());
    pairs.iter().map(owned).collect()
}

fn reading(
    slug: &str,
    day: &str,
    balance: f64,
    unit: &str,
    rate: &str,
    pool: &str,
    account: &str,
) -> String {
    format!(
        "INSERT INTO earnings(platform, balance, currency, fx_rate_usd, created_at, \
         pool_address_hash, account_id) VALUES('{slug}', {balance}, '{unit}', {rate}, \
         '{day}T10:00:00Z', '{pool}', '{account}');"
    )
}

/// The first balance of an account or of a payout address is a holding, never income.
#[tokio::test]
async fn each_account_and_each_address_is_counted_by_itself() {
    let case = Case::new("");
    let usd =
        |day, balance, account| reading("honeygain", day, balance, "USD", "NULL", "", account);
    let btc = |day, balance, pool| reading("ocean", day, balance, "BTC", "50000", pool, "");
    case.sql(
        &[
            usd("2025-11-10", 1.0, "a"),
            // Two reads on one day: the last one counts.
            usd("2025-11-11", 9.0, "a"),
            usd("2025-11-11", 1.5, "a"),
            usd("2025-11-12", 40.0, "b"),
            usd("2025-11-13", 2.0, "a"),
            usd("2025-11-13", 41.0, "b"),
            // Paid out, then it grows again.
            usd("2025-11-14", 0.0, "a"),
            usd("2025-11-15", 0.25, "a"),
            // After the end.
            usd("2025-11-21", 90.0, "a"),
            btc("2025-11-10", 0.5, "one"),
            btc("2025-11-11", 0.75, "one"),
            btc("2025-11-11", 7.0, "two"),
            btc("2025-11-12", 7.25, "two"),
            "INSERT INTO earnings(platform, balance, currency, error, account_id, created_at) \
             VALUES('honeygain', 0, 'USD', 'refused', 'a', '2025-11-12T11:00:00Z');"
                .to_owned(),
        ]
        .concat(),
    );
    let rows = case.export("", "").await.unwrap();
    assert_eq!(
        rows,
        [
            "2025-11-11,2025-11-10,earned,honeygain,USD,0.5,1,0.5,USD,1,0.5,",
            "2025-11-11,2025-11-10,accrued,ocean,BTC,0.25,50000,12500,USD,1,12500,",
            "2025-11-12,2025-11-11,accrued,ocean,BTC,0.25,50000,12500,USD,1,12500,",
            "2025-11-13,2025-11-11,earned,honeygain,USD,0.5,1,0.5,USD,1,0.5,",
            "2025-11-13,2025-11-12,earned,honeygain,USD,1,1,1,USD,1,1,",
            "2025-11-15,2025-11-14,earned,honeygain,USD,0.25,1,0.25,USD,1,0.25,",
        ]
    );
    // A later start still measures from the balance before it.
    let rows = case.export("2025-11-14", "").await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
}

/// A new currency starts over, also when the old one comes back.
#[tokio::test]
async fn a_change_of_currency_is_not_income() {
    let case = Case::new("");
    let row = |day, balance, unit| reading("honeygain", day, balance, unit, "2", "", "");
    case.sql(
        &[
            row("2025-11-10", 1.0, "USD"),
            row("2025-11-11", 50.0, "JMPT"),
            row("2025-11-12", 60.0, "jmpt"),
            row("2025-11-13", 5.0, "USD"),
            row("2025-11-14", 6.0, ""),
            row("2025-11-15", 900.0, "GRASS"),
            row("2025-11-16", 950.0, "GRASS"),
        ]
        .concat(),
    );
    assert_eq!(
        case.export("", "").await.unwrap(),
        [
            "2025-11-12,2025-11-11,earned,honeygain,JMPT,10,2,20,USD,1,20,",
            "2025-11-14,2025-11-13,earned,honeygain,USD,1,1,1,USD,1,1,",
        ]
    );
}

#[tokio::test]
async fn payouts_and_daily_rates_are_in_the_export() {
    let case = Case::new(
        r#"[{"date":"2025-11-12","base":"USD","quote":"EUR","rate":0.5},{"date":"2025-11-17","base":"USD","quote":"EUR","rate":0.25}]"#,
    );
    let paid = |day: &str, method: &str| {
        format!(
            "INSERT INTO payouts(platform, amount, currency, method, paid_on, created_at) \
             VALUES('honeygain', 20, 'USD', '{method}', '{day}', '{day}T10:00:00Z');"
        )
    };
    case.sql(
        &[
            paid("2025-11-17", "bank;=1+1"),
            paid("2025-11-12", "card"),
            paid("2025-11-11", "before the start"),
            paid("2025-11-21", "after the end"),
        ]
        .concat(),
    );
    let rows = case.export("2025-11-12", "eur").await.unwrap();
    assert_eq!(
        rows,
        [
            "2025-11-12,,payout,honeygain,USD,20,1,20,EUR,0.5,10,card",
            "2025-11-17,,payout,honeygain,USD,20,1,20,EUR,0.25,5,bank;'=1+1",
        ]
    );
    let asked = case.rates.asked.lock().unwrap().clone();
    assert_eq!(
        asked,
        ["http://fr/v2/rates?base=USD&quotes=EUR&from=2025-11-12&to=2025-11-20&providers=ECB"]
    );
}

#[tokio::test]
async fn monthly_exports_do_not_count_one_payout_twice() {
    // Review Finding 6 on Desktop export:
    // Account A: 20 -> 1 on Nov 10..Nov 11; Account B: 20 -> 0.50 on Nov 10..Nov 14.
    // One payout of 20 on Nov 11 belongs to B (deeper drop -19.50 over full history).
    // Exporting through Nov 11 must NOT credit A (+1.00), and exporting Nov 12..Nov 20 credits B (+0.50).
    let case = Case::new("");
    let usd =
        |day, balance, account| reading("honeygain", day, balance, "USD", "NULL", "", account);
    case.sql(
        &[
            usd("2025-11-10", 20.0, "acct-a"),
            usd("2025-11-11", 1.0, "acct-a"),
            usd("2025-11-10", 20.0, "acct-b"),
            usd("2025-11-14", 0.50, "acct-b"),
            "INSERT INTO payouts(platform, amount, currency, method, paid_on, created_at) \
             VALUES('honeygain', 20, 'USD', 'paypal', '2025-11-11', '2025-11-11T10:00:00Z');"
                .to_owned(),
        ]
        .concat(),
    );
    let first_rows = case
        .export_range("2025-11-10", "2025-11-11", "")
        .await
        .unwrap();
    let earned_first: Vec<&String> = first_rows
        .iter()
        .filter(|r| r.contains(",earned,"))
        .collect();
    assert!(
        earned_first.is_empty(),
        "first export through Nov 11 must not credit Account A with B's payout: {first_rows:?}"
    );
    let second_rows = case
        .export_range("2025-11-12", "2025-11-20", "")
        .await
        .unwrap();
    assert_eq!(
        second_rows,
        ["2025-11-14,2025-11-10,earned,honeygain,USD,0.5,1,0.5,USD,1,0.5,"]
    );
}

fn files() -> (Vec<ImportFile>, String, String) {
    let (email, word) = ("pilot@example.com".to_owned(), invented("word"));
    let content = format!("HONEYGAIN_EMAIL={email}\nHONEYGAIN_PASSWORD={word}\n");
    let file = ImportFile {
        name: ".env".to_owned(),
        content,
    };
    (vec![file], email, word)
}

fn apply() -> ImportApplyRequest {
    ImportApplyRequest {
        files: files().0,
        source: "money4band".to_owned(),
        slugs: vec!["honeygain".to_owned()],
        extra: BTreeMap::new(),
    }
}

#[test]
fn an_import_is_shown_without_its_secrets_and_then_saved() {
    let case = Case::new("");
    let (files, email, word) = files();
    let request = ImportRequest {
        files,
        source: "money4band".to_owned(),
    };
    case.sql(
        "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, \
         updated_at) VALUES('honeygain', 'c', 'n', 'i', 'running', 'existing-docker', \
         '2025-11-10', '2025-11-10'); \
         INSERT INTO removed_services(slug, removed_at) VALUES('honeygain', '2025-11-10');",
    );
    let shown = preview_import(&*case.desktop, &*case.live, &request).unwrap();
    let row = shown.rows.iter().find(|r| r.slug == "honeygain").unwrap();
    assert!(row.existing.deployed && !row.existing.configured);
    let answer = serde_json::to_string(&shown).unwrap();
    assert!(answer.contains(&email) && !answer.contains(&word));
    assert!(
        case.desktop
            .get_credentials("honeygain")
            .unwrap()
            .is_empty()
    );

    let done = apply_import(&*case.desktop, &*case.live, &apply()).unwrap();
    assert_eq!(done.saved, ["honeygain"]);
    let saved = case.desktop.get_credentials("honeygain").unwrap();
    assert_eq!(saved["HONEYGAIN_EMAIL"], email);
    assert_eq!(saved["HONEYGAIN_PASSWORD"], word);
    let marks = case.desktop.with_conn(|c| {
        c.query_row("SELECT count(*) FROM removed_services", [], |r| {
            r.get::<_, i64>(0)
        })
    });
    assert_eq!(marks, Ok(Ok(0)), "the service is in use again");
}

/// Go `Manager.ValidateCredentials`, on services of the real catalog.
#[test]
fn values_that_the_service_would_refuse_are_not_saved() {
    let case = Case::new("");
    let catalog =
        Catalog::load(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services")).unwrap();
    let ended = catalog.services().iter().find(|s| {
        let image = s.data().pointer("/docker/image").and_then(|i| i.as_str());
        s.status() == "dead" && image.is_some_and(|i| !i.is_empty())
    });
    let manual = catalog.services().iter().find(|s| {
        let image = s.data().pointer("/docker/image").and_then(|i| i.as_str());
        s.status() == "active" && image.is_none_or(str::is_empty)
    });
    let says = |slug: &str, values: &[(&str, &str)], word: &str| {
        let err = case
            .live
            .validate_credentials(slug, &map(values))
            .unwrap_err();
        assert!(err.contains(word), "{slug}: {err}");
        assert!(!err.starts_with("go."), "{err}");
    };
    says("not-a-service", &[], "not-a-service");
    says(
        "honeygain",
        &[("HONEYGAIN_EMAIL", "a")],
        "missing required field",
    );
    says(manual.expect("a manual service").slug(), &[], "manually");
    if let Some(ended) = ended {
        says(ended.slug(), &[], "\"dead\"");
    }
    says("mysterium", &[("UDP_PORTS", "10000:20000")], "UDP_PORTS");
    says("mysterium", &[("UI_ADDRESS", "nowhere")], "WebUI address");
    case.live
        .validate_credentials("mysterium", &map(&[("UDP_PORTS", "10000:10100")]))
        .unwrap();
}

#[test]
fn a_wallet_seed_is_no_field_of_an_import() {
    let case = Case::new("");
    let service = case.live.get_service("sia-hostd").unwrap();
    assert!(service.env.iter().all(|field| !field.key.contains("SEED")));
    let seed = invented("seed");
    let typed = map(&[("HOSTD_WALLET_SEED", &seed)]);
    case.live.save_credentials("sia-hostd", &typed).unwrap();
    assert!(
        case.desktop
            .get_credentials("sia-hostd")
            .unwrap()
            .is_empty()
    );
    assert!(case.live.save_credentials("not-a-service", &typed).is_err());
}

/// The database is busy for longer than one attempt waits. The store's writer tries again.
#[test]
fn a_confirmation_waits_for_another_writer() {
    let case = Case::new("");
    let file = case
        .desktop
        .with_conn(|c| c.path().unwrap().to_owned())
        .unwrap();
    let (locked, ready) = std::sync::mpsc::channel();
    let other = std::thread::spawn(move || {
        let mut db = rusqlite::Connection::open(file).unwrap();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate);
        let tx = tx.unwrap();
        locked.send(()).unwrap();
        std::thread::sleep(Duration::from_secs(2));
        drop(tx);
    });
    ready.recv().unwrap();
    let runs = RefCell::new(0);
    let saved = case.desktop.write(|tx| {
        *runs.borrow_mut() += 1;
        store::confirm_state_backup(tx, "keeper", "fp", "manual", 1_773_144_000)
    });
    other.join().unwrap();
    assert_eq!(saved, Ok(()));
    assert_eq!(runs.into_inner(), 1);
    let found = case.desktop.with_conn(|c| store::state_backup(c, "keeper"));
    assert_eq!(found.unwrap().unwrap().unwrap().state_id, "fp");
}

/// The user quits while the dialog is open, and then chooses a file all the same.
struct Quits(Arc<DesktopApp>, String, RefCell<Option<Duration>>);

impl Dialogs for Quits {
    fn save(&self, _: &SaveDialog) -> Result<String, String> {
        let began = std::time::Instant::now();
        self.0.shutdown()?;
        *self.2.borrow_mut() = Some(began.elapsed());
        Ok(self.1.clone())
    }
    fn open(&self, _: &OpenDialog) -> Result<String, String> {
        Ok(String::new())
    }
}

#[test]
fn an_open_dialog_does_not_hold_up_the_end_and_nothing_is_written_after_it() {
    let case = Case::new("");
    let path = case.dir.path().join("income.csv");
    let to = path.to_string_lossy().into_owned();
    let quits = Quits(Arc::clone(&case.desktop), to, RefCell::default());
    let done = export_income_csv(&*case.desktop, &*case.live, &quits, "", "", "USD");
    let closed_in = quits.2.borrow().expect("the dialog was open");
    assert!(closed_in < cashpilot_desktop_app::SHUTDOWN_WAIT / 2);
    let closing = "CashPilotClub Desktop is closing, so this was not done";
    assert_eq!(done.unwrap_err().message, closing);
    assert!(!path.exists());

    let case = Case::new("");
    let quits = Quits(Arc::clone(&case.desktop), quits.1, RefCell::default());
    let done = export_compose(&*case.desktop, &quits, "services:\n");
    assert_eq!(done.unwrap_err(), closing);
    assert!(!path.exists());
}
