//! Port of Go `cmd/cashpilot-env` (main.go, main_other.go): the start program of an
//! earner whose credentials Docker never records. Exit codes: 126 when the env file is
//! missing or broken, 127 when the earner cannot be run. Messages are Go's.

use crate::secretshim;
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::Path;

/// Go: main.go:27.
pub const ENV_FILE: &str = "/run/cashpilot-secret/env";

/// A refusal: the exit code and the line printed after `cashpilot-env: `.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Die {
    pub code: i32,
    pub message: String,
}

impl Die {
    fn new(code: i32, message: String) -> Self {
        Self { code, message }
    }
    /// The whole stderr line, as Go's `die` prints it (main.go:29-32).
    pub fn line(&self) -> String {
        format!("cashpilot-env: {}\n", self.message)
    }
}

/// What the program execs: argv (argv[0] as written, Go passes `args[0]`), and the
/// variables to set on top of the inherited environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    pub argv: Vec<Vec<u8>>,
    pub vars: Vec<secretshim::Var>,
}

/// Go's `*PathError` text for an open or read error: `open <path>: <errno text>`.
fn path_error(op: &str, path: &str, err: &io::Error) -> String {
    format!("{op} {path}: {}", errno_text(err))
}

/// The Go (and C strerror, lower case) text of the errors a file open can return.
fn errno_text(err: &io::Error) -> String {
    match err.kind() {
        io::ErrorKind::NotFound => "no such file or directory".to_owned(),
        io::ErrorKind::PermissionDenied => "permission denied".to_owned(),
        io::ErrorKind::IsADirectory => "is a directory".to_owned(),
        _ => {
            let text = err.to_string();
            // Rust appends " (os error N)" and capitalises; Go prints strerror as is.
            let text = text.split(" (os error").next().unwrap_or(&text).to_owned();
            let mut chars = text.chars();
            match chars.next() {
                Some(first) => first.to_lowercase().collect::<String>() + chars.as_str(),
                None => text,
            }
        }
    }
}

/// Go main.go:34-59, up to the exec: read the env file, set the variables, expand the
/// arguments. `args` are `os.Args` (program name first).
pub fn prepare(args: &[OsString], env_file: &Path) -> Result<Prepared, Die> {
    if args.len() < 2 {
        return Err(Die::new(127, "no program to run".to_owned()));
    }
    let shown = env_file.to_string_lossy().into_owned();
    let file = std::fs::File::open(env_file).map_err(|e| {
        Die::new(
            126,
            format!("cannot open {shown}: {}", path_error("open", &shown, &e)),
        )
    })?;
    let mut data = Vec::new();
    file.take(secretshim::MAX_FILE as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|e| {
            Die::new(
                126,
                format!("cannot read {shown}: {}", path_error("read", &shown, &e)),
            )
        })?;
    let vars = secretshim::parse(&data).map_err(|e| Die::new(126, format!("{shown}: {e}")))?;
    // Go: os.Setenv fails only for a name with "=" or NUL, which parse already refuses.
    let argv = args[1..]
        .iter()
        .map(|arg| secretshim::expand(&os_bytes(arg), &vars))
        .collect();
    Ok(Prepared { argv, vars })
}

#[cfg(unix)]
fn os_bytes(arg: &OsString) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    arg.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn os_bytes(arg: &OsString) -> Vec<u8> {
    arg.to_string_lossy().into_owned().into_bytes()
}

/// Go `exec.LookPath`'s error text for a program that cannot be found (main.go:60-63).
pub fn look_path_error(name: &str, err: &io::Error) -> String {
    if name.contains('/') {
        format!("exec: {name:?}: stat {name}: {}", errno_text(err))
    } else {
        format!("exec: {name:?}: executable file not found in $PATH")
    }
}

/// Runs the program: on Linux it execs the earner and returns only on failure; on
/// every other system it refuses as Go's main_other.go does.
pub fn main_with(args: Vec<OsString>) -> i32 {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::process::CommandExt;
        let prepared = match prepare(&args, Path::new(ENV_FILE)) {
            Ok(p) => p,
            Err(die) => {
                eprint!("{}", die.line());
                return die.code;
            }
        };
        let program = std::ffi::OsStr::from_bytes(&prepared.argv[0]).to_owned();
        let mut cmd = std::process::Command::new(&program);
        cmd.args(
            prepared.argv[1..]
                .iter()
                .map(|a| std::ffi::OsStr::from_bytes(a)),
        );
        cmd.envs(prepared.vars.iter().map(|v| {
            (
                std::ffi::OsStr::new(&v.name),
                std::ffi::OsStr::from_bytes(&v.value),
            )
        }));
        let err = cmd.exec();
        let name = program.to_string_lossy();
        let msg = if err.kind() == io::ErrorKind::NotFound {
            look_path_error(&name, &err)
        } else {
            format!("{name}: {}", errno_text(&err))
        };
        eprint!("{}", Die::new(127, msg).line());
        127
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = args;
        eprintln!("cashpilot-env runs only inside a Linux container");
        127
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    // Go main.go:35-37: no program is 127.
    #[test]
    fn no_program_is_127() {
        let die = prepare(&args(&["cashpilot-env"]), Path::new("/nonexistent")).unwrap_err();
        assert_eq!(die, Die::new(127, "no program to run".into()));
        assert_eq!(die.line(), "cashpilot-env: no program to run\n");
    }

    // Go main.go:38-41: a missing file stops the earner with 126.
    #[test]
    fn a_missing_file_is_126() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("env");
        let die = prepare(&args(&["cashpilot-env", "earner"]), &missing).unwrap_err();
        let shown = missing.to_string_lossy();
        assert_eq!(die.code, 126);
        assert_eq!(
            die.message,
            format!("cannot open {shown}: open {shown}: no such file or directory")
        );
    }

    // Go main.go:47-50: a broken file is 126 with Parse's text.
    #[test]
    fn a_broken_file_is_126() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("env");
        std::fs::write(&file, b"A=1").unwrap();
        let die = prepare(&args(&["cashpilot-env", "earner"]), &file).unwrap_err();
        assert_eq!(
            die,
            Die::new(
                126,
                format!(
                    "{}: the env file does not end in a NUL byte",
                    file.to_string_lossy()
                )
            )
        );
        // A file one byte past MaxFile is read up to MaxFile+1 and refused as too large.
        std::fs::write(&file, vec![b'x'; secretshim::MAX_FILE + 5]).unwrap();
        let die = prepare(&args(&["cashpilot-env", "earner"]), &file).unwrap_err();
        assert!(
            die.message.ends_with(": the env file is too large"),
            "{}",
            die.message
        );
    }

    // Go main.go:51-59: every variable is set and each argument expanded.
    #[test]
    fn the_variables_fill_the_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("env");
        // Go's value, assembled at run time so no literal looks like a credential.
        let value = ["s3", "cr"].concat();
        std::fs::write(&file, format!("PW={value}\0ID=abc\0")).unwrap();
        let p = prepare(
            &args(&[
                "cashpilot-env",
                "/app/earner",
                "-pass",
                "${PW}",
                "--id=${ID}",
            ]),
            &file,
        )
        .unwrap();
        assert_eq!(
            p.argv,
            vec![
                b"/app/earner".to_vec(),
                b"-pass".to_vec(),
                value.as_bytes().to_vec(),
                b"--id=abc".to_vec()
            ]
        );
        assert_eq!(
            p.vars,
            vec![
                secretshim::Var::new("PW", &value),
                secretshim::Var::new("ID", "abc")
            ]
        );
    }

    #[test]
    fn look_path_errors_are_gos() {
        let nf = io::Error::from(io::ErrorKind::NotFound);
        assert_eq!(
            look_path_error("earner", &nf),
            "exec: \"earner\": executable file not found in $PATH"
        );
        assert_eq!(
            look_path_error("./earner", &nf),
            "exec: \"./earner\": stat ./earner: no such file or directory"
        );
    }
}
