use std::ffi::OsStr;
use std::path::PathBuf;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Launch {
    pub resume_setup: bool,
    pub data_dir: Option<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Window(Launch),
    #[cfg(feature = "headless")]
    Disposable,
    Daemon {
        data_dir: Option<PathBuf>,
    },
    Check {
        /// Only whether an earlier version has to stay. The setup asks this before it replaces it.
        upgrade: bool,
        /// The file for the text of that answer, UTF-16 with a mark, as the Windows setup reads it.
        answer: Option<PathBuf>,
        json: bool,
        data_dir: Option<PathBuf>,
    },
    UninstallHelp,
    UninstallCleanup {
        remove_earners: bool,
        delete_data: bool,
        delete_shared_keychain: bool,
        /// Daemon-wide: every CashPilot Desktop container on the caller's Docker daemon.
        remove_all_desktop_containers: bool,
        /// Account-wide: the background helper even when it may serve another data folder.
        remove_account_helper: bool,
        /// The file for the text of a refusal, as with `Check`.
        answer: Option<PathBuf>,
        data_dir: Option<PathBuf>,
    },
    MacVm {
        role: String,
        args: Vec<String>,
    },
    VmGuard {
        dir: String,
        once: Option<String>,
    },
    /// `--vm-earner-password`: `bad_args` is Go's `parseErr != nil ||
    /// fs.NArg() != 0`, here an operand beside the flag.
    VmEarnerPassword {
        bad_args: bool,
    },
}

impl Command {
    /// Return the parsed `--data-dir` / `-data-dir` override for any command that
    /// accepts one, so startup process registration and command dispatch always
    /// resolve the exact same data folder.
    pub fn data_dir(&self) -> Option<&std::path::Path> {
        match self {
            Self::Window(launch) => launch.data_dir.as_deref(),
            Self::Daemon { data_dir }
            | Self::Check { data_dir, .. }
            | Self::UninstallCleanup { data_dir, .. } => data_dir.as_deref(),
            #[cfg(feature = "headless")]
            Self::Disposable => None,
            Self::UninstallHelp
            | Self::MacVm { .. }
            | Self::VmGuard { .. }
            | Self::VmEarnerPassword { .. } => None,
        }
    }
}

// Service roles not yet implemented in Desktop 3.0. Only fixed names ever
// reach diagnostics: no paths, role arguments or unrecognized launcher
// arguments are returned to the caller.
const UNSUPPORTED: &[&str] = &["vm-inspect", "vm-setup", "vm-remove", "disposable"];

/// The commands of the Windows Secure VM. No other switch reaches it.
pub const VM_COMMANDS: &[&str] = &[
    "vm-setup",
    "vm-remove",
    "vm-inspect",
    "vm-guard",
    "vm-earner-password",
];

/// The flags Go's `cashpilot-desktop` FlagSet defines (Go main.go:51-73). Any
/// other flag is a Go `parseErr`, which `--vm-earner-password` turns into its
/// usage refusal (Go main.go:85-87, vm_setup.go:287-291).
const GO_FLAGS: &[&str] = &[
    "daemon",
    "resume-setup",
    "vm-inspect",
    "vm-guard",
    "once",
    "vm-setup",
    "vm-remove",
    "vm-earner-password",
    "uninstall-cleanup",
    "remove-earners",
    "delete-data",
];

// Single-instance callback flags that must never fall through to a GUI window.
#[cfg(any(feature = "gui", test))]
const NON_WINDOW_FLAGS: &[&str] = &[
    "macvm",
    "vm-inspect",
    "vm-guard",
    "vm-setup",
    "vm-remove",
    "vm-earner-password",
    "uninstall-cleanup",
    "daemon",
    "check",
    "once",
    "remove-earners",
    "delete-data",
    "delete-shared-keychain",
    "remove-all-desktop-containers",
    "remove-account-helper",
    "disposable",
];

/// Strict Go `flag.Bool` grammar (Minor 7): accepts only a bare flag or
/// `1/0/t/f/T/F/true/false/True/False/TRUE/FALSE`.
fn parse_bool_flag(value: Option<&str>, flag_name: &'static str) -> Result<bool, &'static str> {
    match value {
        None | Some("1" | "t" | "T" | "true" | "True" | "TRUE") => Ok(true),
        Some("0" | "f" | "F" | "false" | "False" | "FALSE") => Ok(false),
        Some(_) => Err(flag_name),
    }
}

/// Arguments as Unicode strings. A non-Unicode argument (a data folder path, say) is
/// refused rather than rewritten with replacement characters, which would select a
/// different folder.
fn unicode_args(
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Result<Vec<String>, &'static str> {
    args.into_iter()
        .map(|a| {
            a.as_ref()
                .to_str()
                .map(str::to_owned)
                .ok_or("non-unicode-argument")
        })
        .collect()
}

/// The operand of `--data-dir <dir>` or `--answer <file>` written as a separate argument. An
/// argument that looks like an option (`--json`, `-x`, the `--` separator) is a missing operand,
/// not a name; one with such a name is passed as `--data-dir=--json` or `--data-dir ./--json`.
fn separated_operand(next: Option<&String>) -> Option<String> {
    next.filter(|arg| !arg.starts_with('-')).cloned()
}

/// Parse process arguments into a Desktop CLI command.
/// Only a new process may opt into headless/service roles; the single-instance
/// callback uses `route()` directly and rejects them.
pub fn command(args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Result<Command, &'static str> {
    let raw = unicode_args(args)?;

    if let [first, second] = raw.as_slice()
        && matches!(
            (first.as_str(), second.as_str()),
            ("--uninstall-cleanup", "--help") | ("--help", "--uninstall-cleanup")
        )
    {
        return Ok(Command::UninstallHelp);
    }

    // Exact disposable pair (existing headless CI contract).
    #[cfg(feature = "headless")]
    if let [first, second] = raw.as_slice()
        && matches!(
            (first.as_str(), second.as_str()),
            ("--daemon", "--disposable") | ("--disposable", "--daemon")
        )
    {
        return Ok(Command::Disposable);
    }

    // `--macvm <role> [role flags...]` is parsed before app flags (Go main.go:48-50).
    if let Some(first) = raw.first()
        && (first == "--macvm" || first == "-macvm")
    {
        let Some(role) = raw.get(1) else {
            return Err("macvm");
        };
        return Ok(Command::MacVm {
            role: role.clone(),
            args: raw[2..].to_vec(),
        });
    }

    let mut launch = Launch::default();
    let mut daemon = false;
    let mut check = false;
    let mut upgrade = false;
    let mut answer = None;
    let mut json = false;
    let mut uninstall = false;
    let mut remove_earners = false;
    let mut delete_data = false;
    let mut delete_shared_keychain = false;
    let mut remove_all_desktop_containers = false;
    let mut remove_account_helper = false;
    let mut vm_guard: Option<String> = None;
    let mut once: Option<String> = None;
    let mut unsupported_hit: Option<&'static str> = None;
    let mut positional = false;
    let mut earner_password_role = false;
    let mut operands = false;
    // A flag Go's FlagSet does not define, or a flag Go fails to parse: Go's
    // `parseErr != nil`.
    let mut go_parse_err = false;
    // A flag that this build knows neither as its own nor as an unsupported one.
    let mut unknown_flag = false;

    let mut scan = || -> Result<(), &'static str> {
        let mut i = 0;
        while i < raw.len() {
            // Go's flag.Parse stops at the first bad flag or operand, so a password
            // role read by then is final and is refused for its bad arguments. No
            // later argument may clear it or select another role. Without that role
            // the scan goes on, because a launcher may add arguments of its own.
            if earner_password_role
                && (operands || go_parse_err)
                && vm_guard.is_none()
                && unsupported_hit.is_none_or(|m| m == "disposable")
            {
                break;
            }
            let arg = &raw[i];
            // Go's flag.Parse stops at the first `--`; a later `--` is an operand.
            if !positional && arg == "--" {
                positional = true;
                i += 1;
                continue;
            }
            let Some(flag) = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-')) else {
                operands = true;
                i += 1;
                continue;
            };
            let (name, value) = match flag.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (flag, None),
            };
            if positional && name != "disposable" {
                operands = true;
                i += 1;
                continue;
            }
            if !GO_FLAGS.contains(&name) {
                go_parse_err = true;
            }

            match name {
                "resume-setup" => {
                    launch.resume_setup = parse_bool_flag(value, "resume-setup")?;
                }
                "data-dir" => {
                    let dir = if let Some(v) = value {
                        v.to_owned()
                    } else {
                        i += 1;
                        separated_operand(raw.get(i)).ok_or("data-dir")?
                    };
                    if dir.trim().is_empty() {
                        return Err("data-dir");
                    }
                    launch.data_dir = Some(PathBuf::from(dir));
                }
                "daemon" => {
                    daemon = parse_bool_flag(value, "daemon")?;
                }
                "check" => {
                    check = parse_bool_flag(value, "check")?;
                }
                "upgrade" => {
                    upgrade = parse_bool_flag(value, "upgrade")?;
                }
                "json" => {
                    json = parse_bool_flag(value, "json")?;
                }
                "answer" => {
                    let file = if let Some(v) = value {
                        v.to_owned()
                    } else {
                        i += 1;
                        separated_operand(raw.get(i)).ok_or("answer")?
                    };
                    if file.is_empty() {
                        return Err("answer");
                    }
                    answer = Some(PathBuf::from(file));
                }
                "uninstall-cleanup" => {
                    uninstall = parse_bool_flag(value, "uninstall-cleanup")?;
                }
                "remove-earners" => {
                    remove_earners = parse_bool_flag(value, "remove-earners")?;
                }
                "delete-data" => {
                    delete_data = parse_bool_flag(value, "delete-data")?;
                }
                "delete-shared-keychain" => {
                    delete_shared_keychain = parse_bool_flag(value, "delete-shared-keychain")?;
                }
                "remove-all-desktop-containers" => {
                    remove_all_desktop_containers =
                        parse_bool_flag(value, "remove-all-desktop-containers")?;
                }
                "remove-account-helper" => {
                    remove_account_helper = parse_bool_flag(value, "remove-account-helper")?;
                }
                "vm-guard" => {
                    let dir = if let Some(v) = value {
                        v.to_owned()
                    } else {
                        i += 1;
                        let Some(next) = raw.get(i) else {
                            return Err("vm-guard");
                        };
                        next.clone()
                    };
                    vm_guard = Some(dir);
                }
                "once" => {
                    let val = if let Some(v) = value {
                        v.to_owned()
                    } else {
                        i += 1;
                        let Some(next) = raw.get(i) else {
                            return Err("once");
                        };
                        next.clone()
                    };
                    once = Some(val);
                }
                "vm-earner-password" => {
                    earner_password_role = parse_bool_flag(value, "vm-earner-password")?;
                }
                "macvm" => {
                    return Err("macvm");
                }
                other => {
                    if let Some(&mode) = UNSUPPORTED.iter().find(|&&m| m == other) {
                        unsupported_hit.get_or_insert(mode);
                    } else {
                        unknown_flag = true;
                    }
                }
            }
            i += 1;
        }
        Ok(())
    };
    if let Err(err) = scan() {
        // Go parses the flags before the error and dispatches with `parseErr`
        // set: a `--vm-earner-password` already read refuses with its usage text
        // (Go main.go:85-87), never this build's "unsupported" message.
        if earner_password_role
            && vm_guard.is_none()
            && unsupported_hit.is_none_or(|m| m == "disposable")
        {
            return Ok(Command::VmEarnerPassword { bad_args: true });
        }
        // It is still a command of the Secure VM, and all of them get one answer.
        return Err(match unsupported_hit {
            _ if vm_guard.is_some() => "vm-guard",
            Some(mode) if VM_COMMANDS.contains(&mode) => mode,
            _ => err,
        });
    }

    if let Some(mode) = unsupported_hit
        // `--disposable` is no Go flag: beside `--vm-earner-password` it is a
        // parse error that the role reports itself.
        && !(mode == "disposable" && earner_password_role)
    {
        return Err(mode);
    }

    // Dispatch order matches Go main.go:78-101.
    if let Some(dir) = vm_guard {
        if dir.trim().is_empty() {
            return Err("vm-guard");
        }
        return Ok(Command::VmGuard { dir, once });
    }
    if earner_password_role {
        // Go: `parseErr != nil || fs.NArg() != 0` (main.go:85-87). An unknown
        // flag must refuse before the password is ever read.
        return Ok(Command::VmEarnerPassword {
            bad_args: operands || go_parse_err,
        });
    }
    if once.is_some() {
        return Err("once");
    }
    if uninstall {
        // A cleanup can delete data, so an argument it does not know, a mistyped
        // flag for one, refuses it before anything runs.
        if unknown_flag || operands {
            return Err("uninstall-cleanup with an unknown argument");
        }
        // `--check` asks for a read-only report. Combined with cleanup it must not
        // quietly become an erase, so the pair is refused before anything runs.
        if check {
            return Err("check --uninstall-cleanup");
        }
        // The account-wide erase only extends a data erase; alone it would delete the
        // master key while the folder's ciphertext stays behind.
        if delete_shared_keychain && !delete_data {
            return Err("delete-shared-keychain");
        }
        return Ok(Command::UninstallCleanup {
            remove_earners,
            delete_data,
            delete_shared_keychain,
            remove_all_desktop_containers,
            remove_account_helper,
            answer,
            data_dir: launch.data_dir,
        });
    }
    if remove_all_desktop_containers {
        return Err("remove-all-desktop-containers");
    }
    if remove_account_helper {
        return Err("remove-account-helper");
    }
    if remove_earners {
        return Err("remove-earners");
    }
    if delete_data {
        return Err("delete-data");
    }
    if delete_shared_keychain {
        return Err("delete-shared-keychain");
    }
    if answer.is_some() && !(check && upgrade) {
        return Err("answer");
    }
    if check {
        return Ok(Command::Check {
            upgrade,
            answer,
            json,
            data_dir: launch.data_dir,
        });
    }
    if daemon {
        return Ok(Command::Daemon {
            data_dir: launch.data_dir,
        });
    }

    Ok(Command::Window(launch))
}

/// Route arguments delivered to an already-running GUI window via single-instance.
/// Rejects every headless/service role so it can never fall through to a GUI window.
#[cfg(any(feature = "gui", test))]
pub fn route(args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Result<Launch, &'static str> {
    let raw = unicode_args(args)?;
    let mut launch = Launch::default();
    let mut requested = [false; NON_WINDOW_FLAGS.len()];
    let mut positional = false;
    let mut i = 0;
    while i < raw.len() {
        let arg = &raw[i];
        if arg == "--" {
            positional = true;
            i += 1;
            continue;
        }
        let Some(flag) = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-')) else {
            i += 1;
            continue;
        };
        let (name, value) = match flag.split_once('=') {
            Some((key, value)) => (key, Some(value)),
            None => (flag, None),
        };
        if positional && name != "disposable" {
            i += 1;
            continue;
        }
        if name == "resume-setup" {
            launch.resume_setup = parse_bool_flag(value, "resume-setup")?;
        } else if name == "data-dir" {
            let dir = if let Some(v) = value {
                v.to_owned()
            } else {
                i += 1;
                separated_operand(raw.get(i)).ok_or("data-dir")?
            };
            if dir.trim().is_empty() {
                return Err("data-dir");
            }
            launch.data_dir = Some(PathBuf::from(dir));
        } else if let Some(index) = NON_WINDOW_FLAGS.iter().position(|&mode| mode == name) {
            requested[index] = match name {
                "daemon"
                | "uninstall-cleanup"
                | "vm-earner-password"
                | "remove-earners"
                | "delete-data"
                | "delete-shared-keychain"
                | "remove-all-desktop-containers"
                | "remove-account-helper"
                | "check" => parse_bool_flag(value, NON_WINDOW_FLAGS[index])?,
                _ => true,
            };
        }
        i += 1;
    }
    if let Some(index) = requested.iter().position(|&active| active) {
        return Err(NON_WINDOW_FLAGS[index]);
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
            assert_eq!(command(args), Err("disposable"));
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
            assert_eq!(
                route(["-psn_1", flag]),
                Ok(Launch {
                    resume_setup: true,
                    data_dir: None,
                })
            );
            assert_eq!(
                command(["-psn_1", flag]),
                Ok(Command::Window(Launch {
                    resume_setup: true,
                    data_dir: None,
                }))
            );
        }
        assert_eq!(route(["--resume-setup=bad"]), Err("resume-setup"));
    }

    #[test]
    #[cfg(unix)]
    fn r8_non_unicode_data_dir_is_refused_not_rewritten() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let args = [
            OsString::from("--check"),
            OsString::from("--data-dir"),
            OsString::from_vec(b"/tmp/caf\xe9".to_vec()),
        ];
        assert_eq!(command(args.clone()), Err("non-unicode-argument"));
        assert_eq!(route(args), Err("non-unicode-argument"));
    }

    #[test]
    fn bool_flags_reject_invalid_values() {
        assert_eq!(
            command(["--uninstall-cleanup", "--delete-data=bogus"]),
            Err("delete-data")
        );
        assert_eq!(
            command(["--uninstall-cleanup", "--remove-earners=maybe"]),
            Err("remove-earners")
        );
        assert_eq!(command(["--check=nope"]), Err("check"));
    }

    /// CodeRabbit #1434 cli.rs:290: `--check` with `--uninstall-cleanup` is refused
    /// instead of running the cleanup; each flag alone still parses.
    #[test]
    fn r16_check_with_uninstall_cleanup_is_refused() {
        for args in [
            vec!["--check", "--uninstall-cleanup", "--delete-data"],
            vec!["--uninstall-cleanup", "--delete-data", "--check"],
            vec!["--check=true", "--uninstall-cleanup"],
        ] {
            assert_eq!(command(&args), Err("check --uninstall-cleanup"), "{args:?}");
        }
        assert!(matches!(
            command(["--check", "--uninstall-cleanup=false"]),
            Ok(Command::Check { .. })
        ));
        assert!(matches!(
            command(["--check=false", "--uninstall-cleanup"]),
            Ok(Command::UninstallCleanup { .. })
        ));
        assert!(matches!(command(["--check"]), Ok(Command::Check { .. })));
    }

    /// The setup's question. An answer file that nobody would write is an error, not silence.
    #[test]
    fn the_answer_file_belongs_to_the_question_of_the_setup() {
        let asked = Command::Check {
            upgrade: true,
            answer: Some(PathBuf::from(r"C:\Temp\ns 1\answer.txt")),
            json: false,
            data_dir: None,
        };
        let file = r"C:\Temp\ns 1\answer.txt";
        assert_eq!(
            command(["--check", "--upgrade", "--answer", file]),
            Ok(asked)
        );
        assert!(matches!(
            command(["--uninstall-cleanup", "--delete-data", "--answer", file]),
            Ok(Command::UninstallCleanup { answer: Some(to), .. }) if to == std::path::Path::new(file)
        ));
        for wrong in [
            &["--check", "--answer", file][..],
            &["--answer", file],
            &["--check", "--upgrade", "--answer"],
            &["--check", "--upgrade", "--answer="],
        ] {
            assert_eq!(command(wrong), Err("answer"), "{wrong:?}");
        }
    }

    /// A cleanup that swallows `--check` as the name of the file would delete, although the user
    /// only wants to look.
    #[test]
    fn the_answer_file_is_never_the_next_option() {
        let cleanup = ["--uninstall-cleanup", "--delete-data"];
        for next in ["--check", "-check", "--check=true", "--"] {
            for flag in ["--answer", "-answer"] {
                let args = [&cleanup[..], &[flag, next]].concat();
                assert_eq!(command(&args), Err("answer"), "{args:?}");
            }
        }
        for (answer, name) in [
            (&["--answer=--check"][..], "--check"),
            (&["--answer", "./--check"], "./--check"),
        ] {
            let args = [&cleanup[..], answer].concat();
            assert!(
                matches!(
                    command(&args),
                    Ok(Command::UninstallCleanup { delete_data: true, answer: Some(to), .. })
                        if to == std::path::Path::new(name)
                ),
                "{args:?}"
            );
            // The question beside such a file still refuses the cleanup.
            let args = [&args[..], &["--check"]].concat();
            assert_eq!(command(&args), Err("check --uninstall-cleanup"), "{args:?}");
        }
    }

    #[test]
    fn b17c_supported_flags_and_windows_paths_with_spaces() {
        let win_path = r"C:\Users\Jane Doe\My CashPilot Data";
        assert_eq!(
            command(["--daemon", "--data-dir", win_path]),
            Ok(Command::Daemon {
                data_dir: Some(PathBuf::from(win_path)),
            })
        );
        assert_eq!(
            command([
                "--uninstall-cleanup",
                "--remove-earners",
                "--delete-data",
                "--data-dir",
                win_path,
            ]),
            Ok(Command::UninstallCleanup {
                remove_earners: true,
                delete_data: true,
                delete_shared_keychain: false,
                remove_all_desktop_containers: false,
                remove_account_helper: false,
                answer: None,
                data_dir: Some(PathBuf::from(win_path)),
            })
        );
        assert_eq!(
            command([
                "--uninstall-cleanup",
                "--remove-earners",
                "--remove-all-desktop-containers"
            ]),
            Ok(Command::UninstallCleanup {
                remove_earners: true,
                delete_data: false,
                delete_shared_keychain: false,
                remove_all_desktop_containers: true,
                remove_account_helper: false,
                answer: None,
                data_dir: None,
            })
        );
        assert_eq!(
            command(["--uninstall-cleanup", "--remove-account-helper"]),
            Ok(Command::UninstallCleanup {
                remove_earners: false,
                delete_data: false,
                delete_shared_keychain: false,
                remove_all_desktop_containers: false,
                remove_account_helper: true,
                answer: None,
                data_dir: None,
            })
        );
        assert_eq!(
            command(["--macvm", "daemon"]),
            Ok(Command::MacVm {
                role: "daemon".to_owned(),
                args: vec![],
            })
        );
        assert_eq!(
            command(["--vm-guard", r"C:\ProgramData\CashPilot", "--once", "boot",]),
            Ok(Command::VmGuard {
                dir: r"C:\ProgramData\CashPilot".to_owned(),
                once: Some("boot".to_owned()),
            })
        );
        assert_eq!(
            command(["--check", "--upgrade", "--json", "--data-dir", win_path]),
            Ok(Command::Check {
                upgrade: true,
                answer: None,
                json: true,
                data_dir: Some(PathBuf::from(win_path)),
            })
        );
        assert_eq!(
            command(["--vm-earner-password"]),
            Ok(Command::VmEarnerPassword { bad_args: false })
        );
        assert_eq!(
            command(["--vm-earner-password", "extra"]),
            Ok(Command::VmEarnerPassword { bad_args: true })
        );
        for args in [
            vec!["--vm-earner-password"],
            vec!["--daemon"],
            vec!["--uninstall-cleanup"],
            vec!["--macvm", "daemon"],
            vec!["--vm-guard", "folder"],
            vec!["--check"],
        ] {
            assert!(route(args).is_err());
        }
    }

    /// Go's FlagSet turns any flag it does
    /// not define into `parseErr`, and `--vm-earner-password` then refuses with
    /// its usage text and exit 2 (Go main.go:72-87, vm_setup.go:287-291). The
    /// saved password must never be read for such a command line.
    #[test]
    fn vm_earner_password_refuses_any_flag_go_does_not_parse() {
        for args in [
            vec!["--vm-earner-password", "--bogus"],
            vec!["--vm-earner-password", "--", "--"],
            vec!["--vm-earner-password", "-psn_0_12345"],
            vec!["--vm-earner-password", "--data-dir", "x"],
            vec!["--vm-earner-password", "--data-dir=x"],
            vec!["--vm-earner-password", "--check"],
            vec!["--vm-earner-password", "--json"],
            vec!["--vm-earner-password", "--disposable"],
            vec!["--vm-earner-password", "-h"],
            vec!["--vm-earner-password", "-"],
            vec!["--vm-earner-password", "--", "x"],
            // Go stops at the first error with the flag already set.
            vec!["--vm-earner-password", "--daemon=maybe"],
            vec!["--vm-earner-password", "--once"],
            vec!["--vm-earner-password", "--macvm", "daemon"],
            vec!["--vm-earner-password", "--data-dir"],
        ] {
            assert_eq!(
                command(&args),
                Ok(Command::VmEarnerPassword { bad_args: true }),
                "{args:?}"
            );
        }
        // Flags Go defines parse cleanly, so Go prints the password.
        for args in [
            vec!["--vm-earner-password", "--daemon"],
            vec!["-vm-earner-password", "--resume-setup=false"],
            vec!["--vm-earner-password", "--"],
            vec!["--vm-earner-password=true"],
        ] {
            assert_eq!(
                command(&args),
                Ok(Command::VmEarnerPassword { bad_args: false }),
                "{args:?}"
            );
        }
    }

    /// Go's parser stops at the first bad flag or operand. A password role read by then
    /// is refused with the usage text: nothing after the stop may clear it or select
    /// another role, least of all a cleanup that deletes data.
    #[test]
    fn a_password_role_is_final_once_the_parser_would_have_stopped() {
        let cleanup = ["--uninstall-cleanup", "--delete-data"];
        for prefix in [
            vec![
                "--vm-earner-password",
                "--bogus",
                "--vm-earner-password=false",
            ],
            vec!["-vm-earner-password", "-bogus=1", "-vm-earner-password=0"],
            vec![
                "--vm-earner-password",
                "--data-dir=x",
                "--vm-earner-password=false",
            ],
            vec![
                "--vm-earner-password",
                "--data-dir",
                "x",
                "--vm-earner-password=F",
            ],
            vec![
                "--vm-earner-password",
                "--check",
                "--vm-earner-password=false",
            ],
            vec![
                "--vm-earner-password",
                "-psn_0_1",
                "--vm-earner-password=false",
            ],
            vec![
                "--vm-earner-password",
                "--disposable",
                "--vm-earner-password=false",
            ],
            // An operand stops the parser too.
            vec![
                "--vm-earner-password",
                "extra",
                "--vm-earner-password=false",
            ],
            vec!["--vm-earner-password", "-", "--vm-earner-password=false"],
            // `--` ends the flags: what follows is an operand.
            vec!["--vm-earner-password", "--", "--vm-earner-password=false"],
            vec![
                "--vm-earner-password",
                "--bogus",
                "--",
                "--vm-earner-password=false",
            ],
            vec![
                "--vm-earner-password",
                "--bogus",
                "--vm-earner-password=false",
                "--",
            ],
            // The bad flag first: the role asked for later is still never dropped.
            vec![
                "--bogus",
                "--vm-earner-password",
                "--vm-earner-password=false",
            ],
            vec![
                "extra",
                "--vm-earner-password",
                "--vm-earner-password=false",
            ],
            // Another role after the stop does not take over.
            vec!["--vm-earner-password", "--bogus", "--vm-guard", "folder"],
            vec![
                "--vm-earner-password",
                "--bogus",
                "--vm-setup",
                "params.json",
            ],
            vec!["--vm-earner-password", "--bogus", "--daemon=maybe"],
            vec!["--vm-earner-password", "--bogus"],
            vec!["--bogus", "--vm-earner-password"],
        ] {
            let args: Vec<&str> = prefix.iter().chain(&cleanup).copied().collect();
            assert_eq!(
                command(&args),
                Ok(Command::VmEarnerPassword { bad_args: true }),
                "{args:?}"
            );
        }
        // Before any stop a later value wins, as in Go.
        assert_eq!(
            command([
                "--vm-earner-password",
                "--vm-earner-password=false",
                "--daemon"
            ]),
            Ok(Command::Daemon { data_dir: None })
        );
        // Without the role, arguments a launcher adds stop nothing.
        assert_eq!(
            command(["-psn_0_1", "extra", "--vm-guard", "folder"]),
            Ok(Command::VmGuard {
                dir: "folder".to_owned(),
                once: None,
            })
        );
        assert_eq!(
            command(["-psn_0_1", "extra", "--resume-setup"]),
            Ok(Command::Window(Launch {
                resume_setup: true,
                data_dir: None,
            }))
        );
    }

    /// A mistyped option must not leave a cleanup that deletes more than was asked.
    #[test]
    fn a_cleanup_with_an_unknown_argument_is_refused() {
        for args in [
            &["--uninstall-cleanup", "--delete-data", "--dry-run"][..],
            &["--bogus", "--uninstall-cleanup", "--delete-data"],
            &["--uninstall-cleanup", "--bogus=1"],
            &["--uninstall-cleanup", "extra", "--delete-data"],
            &["--uninstall-cleanup", "--delete-data", "--", "--bogus"],
        ] {
            assert_eq!(
                command(args),
                Err("uninstall-cleanup with an unknown argument"),
                "{args:?}"
            );
        }
        assert!(matches!(
            command([
                "--uninstall-cleanup",
                "--remove-earners",
                "--delete-data",
                "--data-dir",
                "folder"
            ]),
            Ok(Command::UninstallCleanup {
                remove_earners: true,
                delete_data: true,
                ..
            })
        ));
    }

    #[test]
    fn unsupported_roles_and_bare_modifiers_never_fall_through() {
        for (args, mode) in [
            (vec!["--vm-inspect=desired.json"], "vm-inspect"),
            (vec!["--vm-setup", "params.json"], "vm-setup"),
            (vec!["--vm-remove", "folder"], "vm-remove"),
            (vec!["--once", "pass"], "once"),
            (vec!["--remove-earners"], "remove-earners"),
            (vec!["--delete-data"], "delete-data"),
            (
                vec!["--remove-all-desktop-containers"],
                "remove-all-desktop-containers",
            ),
            (vec!["--remove-account-helper"], "remove-account-helper"),
            (vec!["-psn_1", "--vm-guard="], "vm-guard"),
        ] {
            assert_eq!(command(&args), Err(mode));
            assert_eq!(route(args), Err(mode));
        }
    }

    /// CodeRabbit #1434 cli.rs:194: a separated `--data-dir` operand that looks like an
    /// option is a missing folder, in both parsers; the `=` form and a `./` path keep
    /// such a folder name.
    #[test]
    fn r15_data_dir_operand_is_not_an_option() {
        for args in [
            vec!["--check", "--data-dir", "--json"],
            vec!["--check", "--data-dir", "--"],
            vec!["--check", "-data-dir", "-x"],
        ] {
            assert_eq!(command(&args), Err("data-dir"), "{args:?}");
            assert_eq!(route(&args[1..]), Err("data-dir"), "{args:?}");
        }
        for (args, dir) in [
            (vec!["--check", "--data-dir=--json"], "--json"),
            (vec!["--check", "--data-dir", "./--json"], "./--json"),
        ] {
            assert_eq!(
                command(&args),
                Ok(Command::Check {
                    upgrade: false,
                    answer: None,
                    json: false,
                    data_dir: Some(PathBuf::from(dir)),
                }),
                "{args:?}"
            );
            assert_eq!(
                route(&args[1..]),
                Ok(Launch {
                    resume_setup: false,
                    data_dir: Some(PathBuf::from(dir)),
                })
            );
        }
    }
}
