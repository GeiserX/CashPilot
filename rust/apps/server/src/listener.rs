//! Real production HTTP (8080) and Fleet TLS 1.3 (8443) listeners for `cashpilot-server`.
use std::{
    future::Future,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
};

use cashpilot_config::{
    Env, ServerSettings,
    secrets::{PLACEHOLDERS, Secret, read_key_file},
};
use cashpilot_fleet_tls::listener::FleetListener;
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use ring::rand::{SecureRandom, SystemRandom};
use tokio::net::TcpListener;

use crate::router::{ServerRouterConfig, build_routers};

pub const DEFAULT_UI_PORT: u16 = 8080;

/// Read a secret from `<NAME>_FILE` (trimmed) or `<NAME>` (nonblank).
fn read_env_secret(env: &Env, name: &str) -> Option<Secret> {
    let file_key = format!("{name}_FILE");
    if let Some(path_str) = env.raw(&file_key) {
        let trimmed_path = path_str.trim();
        if !trimmed_path.is_empty()
            && let Ok(content) = read_key_file(std::path::Path::new(trimmed_path))
        {
            let v = content.trim();
            if !v.is_empty() {
                return Some(Secret::new(v.to_owned()));
            }
        }
    }
    env.raw(name)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| Secret::new(v.to_owned()))
}

/// Resolve or generate the session signing key (`_FILE` > env > `<data_dir>/.secret_key` > generate).
fn resolve_or_create_secret_key(env: &Env, data_dir: &std::path::Path) -> Secret {
    if let Some(secret) = read_env_secret(env, "CASHPILOT_SECRET_KEY")
        && !PLACEHOLDERS.contains(&secret.expose())
    {
        return secret;
    }
    let key_path = data_dir.join(".secret_key");
    if let Ok(content) = read_key_file(&key_path) {
        let v = content.trim();
        if !v.is_empty() && !PLACEHOLDERS.contains(&v) {
            return Secret::new(v.to_owned());
        }
    }
    let mut bytes = [0u8; 48];
    SystemRandom::new().fill(&mut bytes).expect("CSPRNG failed");
    let generated = hex::encode(bytes);
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(&key_path, &generated);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
    }
    Secret::new(generated)
}

/// Resolve or generate the shared fleet key (`_FILE` > env > `<fleet_dir>/.fleet_key` > generate).
fn resolve_or_create_fleet_key(env: &Env, fleet_dir: &std::path::Path) -> Option<Secret> {
    if let Some(secret) = read_env_secret(env, "CASHPILOT_API_KEY") {
        return Some(secret);
    }
    let key_path = fleet_dir.join(".fleet_key");
    if let Ok(content) = read_key_file(&key_path) {
        let v = content.trim();
        if !v.is_empty() {
            return Some(Secret::new(v.to_owned()));
        }
    }
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).expect("CSPRNG failed");
    let generated = hex::encode(bytes);
    let _ = std::fs::create_dir_all(fleet_dir);
    let _ = std::fs::write(&key_path, &generated);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
    }
    Some(Secret::new(generated))
}

/// Resolve all server Bearer keys from environment/secret files.
pub fn resolve_bearer_keys(env: &Env, fleet_dir: &std::path::Path) -> BearerKeys {
    BearerKeys {
        readonly: read_env_secret(env, "CASHPILOT_READONLY_API_KEY"),
        admin: read_env_secret(env, "CASHPILOT_ADMIN_API_KEY"),
        fleet: resolve_or_create_fleet_key(env, fleet_dir),
        metrics: read_env_secret(env, "CASHPILOT_METRICS_TOKEN"),
    }
}

/// Bound HTTP UI (8080) and Fleet TLS 1.3 (8443) listeners ready to serve requests.
pub struct PreparedServer {
    tcp: TcpListener,
    ui: axum::Router,
    fleet_listener: FleetListener,
    local_addr: SocketAddr,
}

impl PreparedServer {
    /// The actual local socket address bound by the UI TCP listener.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Drive the UI listener until `shutdown` resolves, then stop the Fleet TLS listener.
    pub async fn run<F>(mut self, shutdown: F) -> Result<(), String>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let server_res = axum::serve(
            self.tcp,
            self.ui.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown)
        .await
        .map_err(|e| format!("server error: {e}"));

        self.fleet_listener.stop().await;
        server_res
    }
}

/// Build routers on an already-opened shared `ServerStore`, start the 8443 Fleet TLS 1.3
/// listener, and bind the UI TCP socket without starting the accept loop yet.
pub async fn prepare_with_store(
    env: &Env,
    settings: &ServerSettings,
    store: Arc<ServerStore>,
    bind_ip: IpAddr,
    ui_port: u16,
    scheduler_running: bool,
) -> Result<PreparedServer, String> {
    let data_dir: PathBuf = settings.common.data_dir.clone();
    let fleet_dir: PathBuf = settings.common.fleet_dir.clone();
    std::fs::create_dir_all(&data_dir).map_err(|e| format!("create data_dir: {e}"))?;

    let secret_key = resolve_or_create_secret_key(env, &data_dir);
    let bearer = resolve_bearer_keys(env, &fleet_dir);
    let fleet_port = settings.fleet_port.clone().ok().flatten();

    let secure_cookie = match settings.secure_cookie {
        Some(true) => SecureCookiePolicy::Always,
        Some(false) => SecureCookiePolicy::Never,
        None => SecureCookiePolicy::Auto {
            base_url_https: settings
                .base_url
                .as_deref()
                .is_some_and(|u| u.starts_with("https")),
            trusted_proxy: settings.trusted_proxy,
        },
    };

    let routers = build_routers(ServerRouterConfig {
        store,
        secret_key,
        bearer,
        session_epoch: settings.session_epoch,
        secure_cookie,
        base_path_proxies: settings.base_path_proxies.clone(),
        metrics_enabled: settings.metrics_enabled,
        fleet_tls_enabled: fleet_port.is_some(),
        collect_interval_minutes: settings.collect_interval_minutes.clamp(1, u32::MAX as i64)
            as u32,
        trusted_proxy: settings.trusted_proxy,
        scheduler_running,
        fixed_now: None,
    })?;

    // Start the 8443 Fleet TLS 1.3 listener beside the UI listener.
    // Never takes down the dashboard if the fleet port fails (app/fleet_tls.py contract).
    let mut fleet_listener =
        FleetListener::start(&data_dir, bind_ip, fleet_port, Some(ui_port), routers.fleet).await;

    let addr = SocketAddr::new(bind_ip, ui_port);
    let tcp = match TcpListener::bind(addr).await {
        Ok(tcp) => tcp,
        Err(e) => {
            fleet_listener.stop().await;
            return Err(format!("bind {addr}: {e}"));
        }
    };
    let local_addr = tcp.local_addr().unwrap_or(addr);

    Ok(PreparedServer {
        tcp,
        ui: routers.ui,
        fleet_listener,
        local_addr,
    })
}

/// Start the real authenticated 8080 UI listener and 8443 Fleet TLS 1.3 listener.
pub async fn serve(
    env: &Env,
    settings: ServerSettings,
    bind_ip: IpAddr,
    ui_port: u16,
) -> Result<(), String> {
    let data_dir: PathBuf = settings.common.data_dir.clone();
    std::fs::create_dir_all(&data_dir).map_err(|e| format!("create data_dir: {e}"))?;

    let open_opts = OpenOptions {
        allow_ephemeral_key: settings.allow_ephemeral_key,
        accept_unreadable_credentials: settings.accept_unreadable_credentials,
        ..OpenOptions::default()
    };
    let (store, _report) =
        ServerStore::open(&data_dir, open_opts).map_err(|e| format!("open server store: {e}"))?;
    let prepared =
        prepare_with_store(env, &settings, Arc::new(store), bind_ip, ui_port, false).await?;
    prepared.run(shutdown_signal()).await
}

pub fn default_bind_ip() -> IpAddr {
    IpAddr::V4(Ipv4Addr::UNSPECIFIED)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
