//! K08: the Windows Secure VM's two guest passwords in the OS keychain
//! (`internal/config/securevm_passwords.go`), one entry per instance.

use cashpilot_desktop_app::traits::keychain::{Keychain, KeychainError};
use cashpilot_desktop_runtime::keychain::Secret;
use cashpilot_securevm_core::{InstanceId, gojson};
use serde::{Deserialize, Serialize};

/// config.go `keyringService`.
pub const KEYRING_SERVICE: &str = "CashPilot Desktop";
/// securevm_passwords.go `keyringUserSecureVM`.
pub const KEYRING_USER: &str = "securevm-guest-passwords";

/// The keychain account of an instance: Go's for the default, and
/// `securevm-guest-passwords-<slug>` for another.
pub fn keyring_user(id: &InstanceId) -> String {
    id.suffixed(KEYRING_USER, "-")
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    admin: String,
    #[serde(default)]
    earner: String,
}

/// securevm_passwords.go `SecureVMPasswords`.
pub struct SecureVmPasswords<'a> {
    kc: &'a dyn Keychain,
    account: String,
}

impl<'a> SecureVmPasswords<'a> {
    pub fn new(kc: &'a dyn Keychain, id: &InstanceId) -> Self {
        Self {
            kc,
            account: keyring_user(id),
        }
    }

    /// `Get`: the kept passwords, or two empty strings when none are kept.
    pub fn get(&self) -> Result<(String, String), String> {
        let raw = match self.kc.get(KEYRING_SERVICE, &self.account) {
            Ok(s) => s,
            Err(KeychainError::NotFound) => return Ok((String::new(), String::new())),
            Err(e) => {
                return Err(format!(
                    "could not read the Secure VM's guest passwords from the keychain: {e}"
                ));
            }
        };
        let p: Stored = serde_json::from_str(raw.expose()).map_err(|e| {
            format!("the Secure VM's guest passwords in the keychain are unreadable: {e}")
        })?;
        Ok((p.admin, p.earner))
    }

    /// `Set`.
    pub fn set(&self, admin: &str, earner: &str) -> Result<(), String> {
        let raw = gojson::marshal(&Stored {
            admin: admin.into(),
            earner: earner.into(),
        })
        .map_err(|e| e.to_string())?;
        self.kc
            .set(KEYRING_SERVICE, &self.account, &Secret::new(raw))
            .map_err(|e| {
                format!("could not keep the Secure VM's guest passwords in the keychain: {e}")
            })
    }

    /// `Delete`: none kept is not an error.
    pub fn delete(&self) -> Result<(), String> {
        match self.kc.delete(KEYRING_SERVICE, &self.account) {
            Ok(()) | Err(KeychainError::NotFound) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_desktop_app::traits::FakeKeychain;

    fn pw(n: u8) -> String {
        // Built at run time so no password-shaped literal sits in the source.
        format!("{}-{n}", "guest".repeat(2))
    }

    #[test]
    fn round_trip_with_go_bytes() {
        let kc = FakeKeychain::default();
        let p = SecureVmPasswords::new(&kc, &InstanceId::DEFAULT);
        assert_eq!(p.get().unwrap(), (String::new(), String::new()));
        p.set(&pw(1), &format!("{}<&>", pw(2))).unwrap();
        let raw = kc.get(KEYRING_SERVICE, "securevm-guest-passwords").unwrap();
        assert_eq!(
            raw.expose(),
            format!(
                r#"{{"admin":"{}","earner":"{}\u003c\u0026\u003e"}}"#,
                pw(1),
                pw(2)
            )
        );
        assert_eq!(p.get().unwrap(), (pw(1), format!("{}<&>", pw(2))));
        p.delete().unwrap();
        p.delete().unwrap();
        assert_eq!(p.get().unwrap(), (String::new(), String::new()));
    }

    #[test]
    fn instances_have_their_own_entry() {
        let kc = FakeKeychain::default();
        let id = InstanceId::parse("work-2").unwrap();
        assert_eq!(keyring_user(&id), "securevm-guest-passwords-work-2");
        SecureVmPasswords::new(&kc, &id)
            .set(&pw(3), &pw(4))
            .unwrap();
        assert_eq!(
            SecureVmPasswords::new(&kc, &InstanceId::DEFAULT)
                .get()
                .unwrap(),
            (String::new(), String::new())
        );
        assert_eq!(
            SecureVmPasswords::new(&kc, &id).get().unwrap(),
            (pw(3), pw(4))
        );
    }

    #[test]
    fn errors_carry_go_frames() {
        let kc = FakeKeychain::default();
        kc.set(KEYRING_SERVICE, KEYRING_USER, &Secret::new("not json"))
            .unwrap();
        let e = SecureVmPasswords::new(&kc, &InstanceId::DEFAULT)
            .get()
            .unwrap_err();
        assert!(
            e.starts_with("the Secure VM's guest passwords in the keychain are unreadable: "),
            "{e}"
        );
        kc.set_get_error(Some(KeychainError::Unavailable("down".into())));
        let e = SecureVmPasswords::new(&kc, &InstanceId::DEFAULT)
            .get()
            .unwrap_err();
        assert!(
            e.starts_with("could not read the Secure VM's guest passwords from the keychain: "),
            "{e}"
        );
    }
}
