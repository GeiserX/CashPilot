//! The Hyper-V object names and data folder of one Secure VM
//! (`internal/winvm/names.go`), keyed by instance.

use cashpilot_securevm_core::InstanceId;
use cashpilot_securevm_core::goflag::go_quote;
use serde::{Deserialize, Serialize};

/// names.go `productName`.
pub const PRODUCT_NAME: &str = "CashPilot-VM";
/// names.go `guardTask`.
pub const GUARD_TASK: &str = r"\CashPilot\VMGuard";
/// names.go `dataDir`.
pub const DATA_DIR: &str = r"C:\ProgramData\CashPilot";
/// names.go `MaxLabInstance`.
pub const MAX_LAB_INSTANCE: u32 = 9;
/// A non-default instance's data folder is `C:\ProgramData\CashPilot-SecureVM-<slug>`:
/// beside the product's `DATA_DIR`, never inside it, so nothing that deletes
/// the default's folder can reach another instance's.
pub const INSTANCE_DIR_PREFIX: &str = r"C:\ProgramData\CashPilot-SecureVM-";

/// names.go `Names`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Names {
    pub vm: String,
    pub switch: String,
    pub nat: String,
    pub firewall_group: String,
    pub guard_task: String,
    pub data_dir: String,
}

/// names.go `ProductNames`.
pub fn product_names() -> Names {
    Names {
        vm: PRODUCT_NAME.into(),
        switch: PRODUCT_NAME.into(),
        nat: PRODUCT_NAME.into(),
        firewall_group: "CashPilotVM".into(),
        guard_task: GUARD_TASK.into(),
        data_dir: DATA_DIR.into(),
    }
}

/// names.go `LabNames`.
pub fn lab_names(n: u32) -> Result<Names, String> {
    if !(1..=MAX_LAB_INSTANCE).contains(&n) {
        return Err(format!("lab instance {n} is outside 1..{MAX_LAB_INSTANCE}"));
    }
    let s = format!("cpd-svm-{n}");
    Ok(Names {
        vm: s.clone(),
        switch: s.clone(),
        nat: s.clone(),
        firewall_group: s.clone(),
        guard_task: format!("{GUARD_TASK}-{s}"),
        data_dir: format!(r"{DATA_DIR}\lab\{s}"),
    })
}

/// The names of one instance: the default is [`product_names`] exactly;
/// another is `CashPilot-VM-<slug>` for every Hyper-V object (at most 32
/// characters, as `objectName` allows), `CashPilotVM-<slug>` for the
/// firewall group, `\CashPilot\VMGuard-<slug>` for the task and
/// `C:\ProgramData\CashPilot-SecureVM-<slug>` for the data folder.
pub fn instance_names(id: &InstanceId) -> Names {
    let Some(slug) = id.slug() else {
        return product_names();
    };
    let vm = format!("{PRODUCT_NAME}-{slug}");
    Names {
        vm: vm.clone(),
        switch: vm.clone(),
        nat: vm,
        firewall_group: format!("CashPilotVM-{slug}"),
        guard_task: format!("{GUARD_TASK}-{slug}"),
        data_dir: format!("{INSTANCE_DIR_PREFIX}{slug}"),
    }
}

/// names.go `objectName`: `^[A-Za-z0-9-]{1,32}$`.
fn object_name(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl Names {
    /// names.go `GuardExe`: `<data_dir>\guard\CashPilot-guard.exe`.
    pub fn guard_exe(&self) -> String {
        format!(r"{}\guard\CashPilot-guard.exe", self.data_dir)
    }

    /// names.go `Validate`, which also accepts an instance set.
    pub fn validate(&self) -> Result<(), String> {
        for s in [&self.vm, &self.switch, &self.nat, &self.firewall_group] {
            if !object_name(s) {
                return Err(format!("host object name {} is not allowed", go_quote(s)));
            }
        }
        if *self == product_names() {
            return Ok(());
        }
        for i in 1..=MAX_LAB_INSTANCE {
            if lab_names(i).is_ok_and(|l| l == *self) {
                return Ok(());
            }
        }
        if let Some(slug) = self.vm.strip_prefix(&format!("{PRODUCT_NAME}-"))
            && let Ok(id) = InstanceId::parse(slug)
            && instance_names(&id) == *self
        {
            return Ok(());
        }
        Err(format!(
            "names {} are neither the product set nor a lab set",
            go_quote(&self.vm)
        ))
    }
}

/// Go's `filepath.Clean` on Windows for the paths the guard takes.
pub fn win_clean(p: &str) -> String {
    let p = p.replace('/', "\\");
    let (vol, rest) = if p.len() >= 2 && p.as_bytes()[1] == b':' {
        (&p[..2], &p[2..])
    } else {
        ("", p.as_str())
    };
    let rooted = rest.starts_with('\\');
    let mut parts: Vec<&str> = Vec::new();
    for s in rest.split('\\') {
        match s {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") {
                    parts.pop();
                } else if !rooted {
                    parts.push("..");
                }
            }
            s => parts.push(s),
        }
    }
    let body = parts.join("\\");
    let out = format!("{vol}{}{body}", if rooted { "\\" } else { "" });
    if out.is_empty() { ".".into() } else { out }
}

/// vm_guard.go `guardDir`: only the product's data folder, a lab
/// instance's, or a Secure VM instance's, so the task's argument cannot point
/// the SYSTEM guard at a folder a user controls.
pub fn guard_dir(dir: &str) -> Result<String, String> {
    let clean = win_clean(dir);
    let mut known = vec![product_names()];
    for i in 1..=MAX_LAB_INSTANCE {
        known.extend(lab_names(i));
    }
    for n in &known {
        if clean.eq_ignore_ascii_case(&n.data_dir) {
            return Ok(n.data_dir.clone());
        }
    }
    let prefix = INSTANCE_DIR_PREFIX;
    if clean.len() > prefix.len()
        && clean.is_char_boundary(prefix.len())
        && clean[..prefix.len()].eq_ignore_ascii_case(prefix)
        && let Ok(id) = InstanceId::parse(&clean[prefix.len()..].to_ascii_lowercase())
        && !id.is_default()
    {
        return Ok(instance_names(&id).data_dir);
    }
    Err(format!(
        "{} is not the Secure VM's data folder",
        go_quote(dir)
    ))
}

/// vm_setup.go:221 `namesForDir`: resolves a data folder to its `Names`
/// (product, lab 1..9, or a non-default Secure VM instance).
pub fn names_for_dir(dir: &str) -> Result<Names, String> {
    let d = guard_dir(dir)?;
    let prod = product_names();
    if d == prod.data_dir {
        return Ok(prod);
    }
    for i in 1..=MAX_LAB_INSTANCE {
        if let Ok(n) = lab_names(i)
            && n.data_dir == d
        {
            return Ok(n);
        }
    }
    if let Some(slug) = d.strip_prefix(INSTANCE_DIR_PREFIX)
        && let Ok(id) = InstanceId::parse(slug)
        && !id.is_default()
    {
        return Ok(instance_names(&id));
    }
    Err(format!(
        "{} is not the Secure VM's data folder",
        go_quote(dir)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_go_product_set() {
        let n = instance_names(&InstanceId::DEFAULT);
        assert_eq!(n, product_names());
        assert_eq!(
            serde_json::to_string(&n).unwrap(),
            r#"{"vm":"CashPilot-VM","switch":"CashPilot-VM","nat":"CashPilot-VM","firewallGroup":"CashPilotVM","guardTask":"\\CashPilot\\VMGuard","dataDir":"C:\\ProgramData\\CashPilot"}"#
        );
        assert_eq!(n.validate(), Ok(()));
        let l = lab_names(3).unwrap();
        assert_eq!(l.guard_task, r"\CashPilot\VMGuard-cpd-svm-3");
        assert_eq!(l.data_dir, r"C:\ProgramData\CashPilot\lab\cpd-svm-3");
        assert_eq!(
            lab_names(10).unwrap_err(),
            "lab instance 10 is outside 1..9"
        );
    }

    #[test]
    fn second_instance_is_disjoint_and_valid() {
        let id = InstanceId::parse("work-2").unwrap();
        let a = product_names();
        let b = instance_names(&id);
        assert_eq!(b.vm, "CashPilot-VM-work-2");
        assert_eq!(b.firewall_group, "CashPilotVM-work-2");
        assert_eq!(b.guard_task, r"\CashPilot\VMGuard-work-2");
        assert_eq!(b.data_dir, r"C:\ProgramData\CashPilot-SecureVM-work-2");
        // Beside the default's folder, not under it: a recursive delete of
        // C:\ProgramData\CashPilot (or anything under it) never reaches it.
        let under = format!(r"{}\", a.data_dir.to_ascii_lowercase());
        assert!(!b.data_dir.to_ascii_lowercase().starts_with(&under));
        for i in 1..=MAX_LAB_INSTANCE {
            let lab = format!(r"{}\", lab_names(i).unwrap().data_dir.to_ascii_lowercase());
            assert!(!b.data_dir.to_ascii_lowercase().starts_with(&lab));
        }
        for (x, y) in [
            (&a.vm, &b.vm),
            (&a.switch, &b.switch),
            (&a.nat, &b.nat),
            (&a.firewall_group, &b.firewall_group),
            (&a.guard_task, &b.guard_task),
            (&a.data_dir, &b.data_dir),
        ] {
            assert_ne!(x, y);
        }
        assert_eq!(b.validate(), Ok(()));
        let longest = InstanceId::parse("abcdefghij123456789").unwrap();
        assert_eq!(instance_names(&longest).vm.len(), 32);
        assert_eq!(instance_names(&longest).validate(), Ok(()));
        let mut bad = b.clone();
        bad.data_dir = r"C:\Users\x".into();
        assert_eq!(
            bad.validate().unwrap_err(),
            "names \"CashPilot-VM-work-2\" are neither the product set nor a lab set"
        );
    }

    #[test]
    fn guard_dir_like_go() {
        assert_eq!(guard_dir(r"c:\programdata\cashpilot\").unwrap(), DATA_DIR);
        assert_eq!(
            guard_dir("C:/ProgramData/CashPilot/lab/CPD-SVM-2").unwrap(),
            r"C:\ProgramData\CashPilot\lab\cpd-svm-2"
        );
        assert_eq!(
            guard_dir(r"C:\ProgramData\cashpilot-securevm-Work-2").unwrap(),
            r"C:\ProgramData\CashPilot-SecureVM-work-2"
        );
        assert_eq!(
            guard_dir(r"C:\Users\me").unwrap_err(),
            r#""C:\\Users\\me" is not the Secure VM's data folder"#
        );
        assert!(guard_dir(r"C:\ProgramData\CashPilot-SecureVM-default").is_err());
        // The old nested place is no data folder.
        assert!(guard_dir(r"C:\ProgramData\CashPilot\SecureVM-work-2").is_err());
        assert!(guard_dir(r"C:\ProgramData\CashPilot\lab\cpd-svm-10").is_err());
        assert_eq!(win_clean(r"C:\a\.\b\..\c\"), r"C:\a\c");
    }
}
