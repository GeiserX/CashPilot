use std::ffi::OsStr;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Launch {
    pub resume_setup: bool,
}

// main.go dispatches in this order, independent of the order of flags.
// Only fixed names ever reach diagnostics. No paths, role arguments or
// unrecognized launcher arguments are returned to the caller.
const UNSUPPORTED: &[&str] = &[
    "macvm",
    "vm-inspect",
    "vm-guard",
    "vm-setup",
    "vm-remove",
    "vm-earner-password",
    "uninstall-cleanup",
    "daemon",
    "once",
    "remove-earners",
    "delete-data",
];

pub fn route(args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Result<Launch, &'static str> {
    let mut launch = Launch::default();
    let mut requested = [false; UNSUPPORTED.len()];
    for arg in args {
        let arg = arg.as_ref().to_string_lossy();
        if arg == "--" {
            break;
        }
        let Some(flag) = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-')) else {
            continue;
        };
        let (name, value) = match flag.split_once('=') {
            Some((key, value)) => (key, Some(value)),
            None => (flag, None),
        };
        let enabled = !matches!(value, Some("0" | "f" | "F" | "false" | "False" | "FALSE"));
        if name == "resume-setup" {
            if enabled
                && !matches!(
                    value,
                    None | Some("1" | "t" | "T" | "true" | "True" | "TRUE")
                )
            {
                return Err("resume-setup");
            }
            launch.resume_setup = enabled;
        } else if let Some(index) = UNSUPPORTED.iter().position(|&mode| mode == name) {
            // A missing operand or malformed request must still stay headless.
            requested[index] = match name {
                "daemon" | "uninstall-cleanup" | "vm-earner-password" | "remove-earners"
                | "delete-data" => enabled,
                _ => true,
            };
        }
        // Finder and other launchers supply unrelated arguments such as -psn_….
    }
    if let Some(index) = requested.iter().position(|&active| active) {
        return Err(UNSUPPORTED[index]);
    }
    Ok(launch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_arguments_and_setup_requests() {
        assert_eq!(route(Vec::<String>::new()), Ok(Launch::default()));
        for args in [
            vec!["-psn_0_1234", "--other"],
            vec!["-daemon=false", "--resume-setup=0"],
            vec!["--", "--resume-setup"],
            vec!["--resume-setup", "-resume-setup=False"],
        ] {
            assert_eq!(route(args), Ok(Launch::default()));
        }
        for flag in ["-resume-setup", "--resume-setup", "--resume-setup=true"] {
            assert_eq!(route(["-psn_1", flag]), Ok(Launch { resume_setup: true }));
        }
        assert_eq!(route(["--resume-setup=bad"]), Err("resume-setup"));
    }

    #[test]
    fn service_roles_and_modifiers_never_fall_through_to_a_window() {
        for (args, mode) in [
            (vec!["--macvm", "daemon"], "macvm"),
            (vec!["--macvm", "install", "--daemon"], "macvm"),
            (vec!["--macvm", "remove"], "macvm"),
            (vec!["--vm-inspect=desired.json"], "vm-inspect"),
            (vec!["-vm-guard", "folder", "--once", "boot"], "vm-guard"),
            (vec!["--vm-setup", "params.json"], "vm-setup"),
            (vec!["--vm-remove", "folder"], "vm-remove"),
            (vec!["--vm-earner-password"], "vm-earner-password"),
            (
                vec!["-uninstall-cleanup", "--remove-earners", "--delete-data"],
                "uninstall-cleanup",
            ),
            (vec!["--daemon"], "daemon"),
            (vec!["-daemon"], "daemon"),
            (vec!["--once", "pass"], "once"),
            (vec!["--remove-earners"], "remove-earners"),
            (vec!["--delete-data"], "delete-data"),
            (
                vec!["--resume-setup", "--daemon", "--vm-inspect"],
                "vm-inspect",
            ),
            (vec!["-psn_1", "--vm-guard="], "vm-guard"),
        ] {
            assert_eq!(route(args), Err(mode));
        }
    }
}
