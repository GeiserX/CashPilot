//! Engine traits, unavailable production stubs, and feature-gated in-memory fakes
//! for the Desktop rewrite (B19a Wave 0).
//!
//! Each Wave 1 sub-batch (B19b–B19j) builds against these five traits:
//! - [`ContainerRuntime`] (async, cancellable)
//! - [`LanFence`] (async, cancellable; split out of `Firewall`, implemented by Docker)
//! - [`Firewall`] (async, cancellable; Windows inbound rule for server commands)
//! - [`ServiceRegistrar`] (async, cancellable; user helper + system root services)
//! - [`Keychain`] (sync, local)
//!
//! In-memory fakes are gated behind `#[cfg(any(test, feature = "fakes"))]` so the
//! shipped GUI never reports fake Docker readiness or a fake active LAN fence.

pub mod container;
pub mod firewall;
pub mod keychain;
pub mod lan_fence;
pub mod pairing;
pub mod providers;
pub mod registrar;
pub mod removal;

use std::future::Future;
use std::pin::Pin;

/// Object-safe boxed future used by async engine traits.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub use container::{
    BoundContainerSession, ContainerDetails, ContainerError, ContainerEvent, ContainerInfo,
    ContainerRuntime, ContainerShape, ContainerStats, DeploySpec, DirectHold, DirectServices,
    DirectSettled, DirectStart, FenceNetwork, HeldSlug, HoldStep, LocalImage, MarkStopped,
    MountSpec, NOT_ON_NETWORK, PortMapping, RemoveOptions, RouteError, RuntimeStatus,
    STAND_IN_REASON, SlugLocker, SlugReleaseGuard, StartGate, StartPrograms, StopNote,
    UnavailableContainerRuntime, WalletFile, WalletReport, WalletWords, add_stats, stopped_by_user,
    wait_for_lock,
};
#[cfg(any(test, feature = "fakes"))]
pub use container::{FakeContainerRuntime, FakeDirectStart, open_gate};
pub use removal::{DataMount, RemovalPlan, RemovalResult, TakenContainer, TakenMount, TakenRole};

#[cfg(any(test, feature = "fakes"))]
pub use firewall::FakeFirewall;
pub use firewall::{
    Firewall, FirewallError, FirewallRuleGuard, FirewallRuleSpec, FirewallRuleState,
    UnavailableFirewall,
};

#[cfg(any(test, feature = "fakes"))]
pub use keychain::FakeKeychain;
pub use keychain::{
    Keychain, KeychainBackendAdapter, KeychainError, OsKeychainEngine, account_keychain_lock_path,
    account_keychain_lock_path_in,
};

#[cfg(any(test, feature = "fakes"))]
pub use lan_fence::FakeLanFence;
pub use lan_fence::{FenceStatus, FilteredNetwork, LanFence, UnavailableLanFence};

#[cfg(any(test, feature = "fakes"))]
pub use pairing::FakePairingEnroller;
pub use pairing::{
    JoinRequest, JoinResult, PairingEnroller, PairingError, UnavailablePairingEnroller,
};

pub use providers::{
    CatalogProvider, EmptyCatalogProvider, NoopSchedulerProvider, NoopUpstreamProvider,
    SchedulerProvider, UpstreamProvider,
};
#[cfg(any(test, feature = "fakes"))]
pub use providers::{FakeCatalogProvider, FakeSchedulerProvider, FakeUpstreamProvider};

#[cfg(any(test, feature = "fakes"))]
pub use registrar::FakeServiceRegistrar;
pub use registrar::{
    RegistrarError, ServiceDefinition, ServiceRegistrar, ServiceScope, ServiceStatus,
    ServiceTrigger, UnavailableServiceRegistrar,
};
