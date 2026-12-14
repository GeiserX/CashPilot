//! Engine traits and in-memory fakes for the Desktop rewrite (B19a Wave 0).
//!
//! Each Wave 1 sub-batch (B19b–B19j) builds against these four traits and their
//! fakes without waiting for another sub-batch's real OS or daemon engine.

pub mod container;
pub mod firewall;
pub mod keychain;
pub mod registrar;

pub use container::{
    ContainerError, ContainerInfo, ContainerRuntime, DeploySpec, FakeContainerRuntime, RemovalPlan,
    RemoveOptions, RuntimeStatus,
};
pub use firewall::{
    FakeFirewall, FenceState, Firewall, FirewallError, FirewallRuleSpec, FirewallRuleState,
};
pub use keychain::{FakeKeychain, Keychain, KeychainBackendAdapter};
pub use registrar::{FakeServiceRegistrar, RegistrarError, ServiceRegistrar, ServiceStatus};
