use std::ffi::OsStr;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Launch {
    pub resume_setup: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Window(Launch),
    #[cfg(feature = "headless")]
    Disposable,
}

// Only a new process may opt in. The single-instance callback uses route()
// directly and must reject the pair even when both features are enabled.
pub fn command(args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Result<Command, &'static str> {
    #[cfg(feature = "headless")]
    let args: Vec<_> = args.into_iter().collect();
    #[cfg(feature = "headless")]
    if let [first, second] = args.as_slice()
        && matches!(
            (first.as_ref().to_str(), second.as_ref().to_str()),
            (Some("--daemon"), Some("--disposable")) | (Some("--disposable"), Some("--daemon"))
        )
    {
        return Ok(Command::Disposable);
    }
    route(args).map(Command::Window)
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
    "disposable",
];

pub fn route(args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Result<Launch, &'static str> {
    let mut launch = Launch::default();
    let mut requested = [false; UNSUPPORTED.len()];
    let mut positional = false;
    for arg in args {
        let arg = arg.as_ref().to_string_lossy();
        if arg == "--" {
            positional = true;
            continue;
        }
        let Some(flag) = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-')) else {
            continue;
        };
        let (name, value) = match flag.split_once('=') {
            Some((key, value)) => (key, Some(value)),
            None => (flag, None),
        };
        // A separator is an extra argument too. Never let it turn a
        // malformed disposable invocation into an ordinary GUI launch.
        if positional && name != "disposable" {
            continue;
        }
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
    fn only_the_exact_pair_can_start_a_disposable_process() {
        for args in [["--daemon", "--disposable"], ["--disposable", "--daemon"]] {
            #[cfg(feature = "headless")]
            assert_eq!(command(args), Ok(Command::Disposable));
            #[cfg(not(feature = "headless"))]
            assert_eq!(command(args), Err("daemon"));
            assert_eq!(route(args), Err("daemon"));
        }
        for args in [
            "--disposable",
            "-daemon --disposable",
            "--daemon -disposable",
            "--daemon=true --disposable",
            "--daemon=false --disposable",
            "--daemon --disposable=true",
            "--daemon --disposable --daemon=false",
            "--daemon --disposable --disposable",
            "--daemon --daemon --disposable",
            "--disposable --resume-setup --daemon",
            "-psn_1 --daemon --disposable",
            "--daemon --disposable private-input",
            "--daemon --disposable --",
            "-- --daemon --disposable",
        ] {
            assert!(command(args.split_whitespace()).is_err(), "{args}");
        }
        for mode in UNSUPPORTED {
            let flag = format!("--{mode}");
            assert!(command(["--daemon", "--disposable", &flag]).is_err());
        }
    }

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
            assert_eq!(
                command(["-psn_1", flag]),
                Ok(Command::Window(Launch { resume_setup: true }))
            );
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
            assert_eq!(command(&args), Err(mode));
            assert_eq!(route(args), Err(mode));
        }
    }
}
