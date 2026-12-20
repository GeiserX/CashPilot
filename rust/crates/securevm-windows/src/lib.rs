//! The Windows Secure VM pieces of B19f: the instance-keyed Hyper-V names
//! (`internal/winvm/names.go`), the guest passwords in the keychain (K08),
//! `--vm-earner-password` and the front of the SYSTEM guard `--vm-guard`.
#![deny(unsafe_code)]

pub mod cli;
pub mod names;
pub mod passwords;

pub use cli::{
    Guard, GuardStatus, run_vm_guard, run_vm_guard_main, vm_earner_password_main, vm_guard_main,
};
pub use names::{Names, guard_dir, instance_names, product_names};
pub use passwords::{SecureVmPasswords, keyring_user};

/// The product entry for `--vm-earner-password`: Go's `vmEarnerPasswordMain`
/// with the OS keychain and the default instance.
pub fn vm_earner_password_product(bad_args: bool) -> i32 {
    let kc = cashpilot_desktop_app::traits::keychain::OsKeychainEngine;
    let id = cashpilot_securevm_core::InstanceId::DEFAULT;
    vm_earner_password_main(
        bad_args,
        cfg!(windows),
        || SecureVmPasswords::new(&kc, &id).get(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
}
