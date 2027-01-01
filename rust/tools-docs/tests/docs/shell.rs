//! Runs a shell block of a page in an own folder, with stand-ins for the tools that it calls.
use cashpilot_tools_docs::{re, read, skip};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

/// The ```bash blocks of a page that hold `mark`, word for word. There must be one.
pub fn block(page: &str, mark: &str) -> String {
    let text = read(page);
    let mut found = blocks(&text);
    found.retain(|block| block.contains(mark));
    assert_eq!(found.len(), 1, "{page}: one block with {mark}");
    found.remove(0)
}

pub fn blocks(text: &str) -> Vec<String> {
    re(r"(?s)```(?:bash|sh)\n(.*?)```")
        .captures_iter(text)
        .map(|found| found[1].to_owned())
        .collect()
}

/// Those of `wanted` that this machine has.
pub fn shells(wanted: &[&'static str]) -> Vec<&'static str> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    wanted
        .iter()
        .copied()
        .filter(|shell| {
            let found = std::env::split_paths(&path).any(|folder| folder.join(shell).is_file());
            if !found {
                skip(&format!("no {shell}"));
            }
            found
        })
        .collect()
}

pub struct Ran {
    pub code: Option<i32>,
    pub out: String,
    pub err: String,
}

impl Ran {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }
}

/// A process that goes when the test ends, also when the test fails.
pub struct Running(pub Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// An empty folder with a `bin` that comes first on PATH.
pub struct Lab(TempDir);

impl Lab {
    pub fn new() -> Self {
        let lab = Self(tempfile::tempdir().expect("a folder"));
        fs::create_dir(lab.at("bin")).expect("bin");
        lab
    }

    pub fn at(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    pub fn text(&self, name: &str) -> String {
        self.at(name).to_str().expect("UTF-8").to_owned()
    }

    /// Writes a file and the folders above it.
    pub fn file(&self, name: &str, text: &str) -> PathBuf {
        let path = self.at(name);
        fs::create_dir_all(path.parent().expect("a folder")).expect("folders");
        fs::write(&path, text).expect("a file");
        path
    }

    pub fn folder(&self, name: &str) -> PathBuf {
        let path = self.at(name);
        fs::create_dir_all(&path).expect("folders");
        path
    }

    pub fn tool(&self, name: &str, script: &str) {
        let path = self.file(&format!("bin/{name}"), script);
        mode(&path, 0o755);
    }

    pub fn lines(&self, name: &str) -> Vec<String> {
        fs::read_to_string(self.at(name))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// `shell -c script` in `folder`, with its output in the files out and err.
    pub fn start(&self, shell: &str, script: &str, folder: &str, env: &[(&str, &str)]) -> Running {
        let mut command = Command::new(shell);
        if shell == "zsh" {
            // Without its start files: they could put the real docker first on PATH.
            command.arg("-f");
        }
        command.args(["-c", script]);
        self.launch(command, folder, env)
    }

    fn launch(&self, mut command: Command, folder: &str, env: &[(&str, &str)]) -> Running {
        let output = |name: &str| fs::File::create(self.at(name)).expect("an output file");
        let path = std::env::var("PATH").expect("PATH");
        command
            .current_dir(self.at(folder))
            .env("PATH", format!("{}:{path}", self.text("bin")))
            .envs(env.iter().copied())
            .stdout(output("out"))
            .stderr(output("err"));
        if env.iter().all(|(name, _)| *name != "STDIN") {
            command.stdin(Stdio::null());
        } else {
            command.stdin(fs::File::open(self.at("stdin")).expect("stdin"));
        }
        Running(command.spawn().expect("the shell starts"))
    }

    pub fn finish(&self, running: &mut Running) -> Ran {
        let end = Instant::now() + Duration::from_secs(60);
        let status = loop {
            if let Some(status) = running.0.try_wait().expect("its state") {
                break status;
            }
            assert!(
                Instant::now() < end,
                "the block hangs: {:?}",
                self.lines("err")
            );
            thread::sleep(Duration::from_millis(10));
        };
        Ran {
            code: status.code(),
            out: self.lines("out").join("\n"),
            err: self.lines("err").join("\n"),
        }
    }

    pub fn run(&self, shell: &str, script: &str, folder: &str, env: &[(&str, &str)]) -> Ran {
        self.finish(&mut self.start(shell, script, folder, env))
    }

    /// What a plain interactive zsh makes of a paste. It reads no comments, as on macOS.
    pub fn paste_into_zsh(&self, script: &str, env: &[(&str, &str)]) -> Ran {
        self.file(
            "stdin",
            &format!("setopt no_interactive_comments\n{script}"),
        );
        let mut command = Command::new("zsh");
        command.args(["-f", "-i"]);
        let env = [env, &[("STDIN", "file")]].concat();
        self.finish(&mut self.launch(command, "", &env))
    }
}

pub fn mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("the mode");
}

pub fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).expect("the file").permissions().mode() & 0o777
}

/// The names in a folder, in order.
pub fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(folder)
        .expect("a folder")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .collect();
    names.sort();
    names
}

/// Everything below a folder, with the text of each file.
pub fn contents(folder: &Path) -> BTreeMap<String, Option<String>> {
    let mut found = BTreeMap::new();
    for name in names(folder) {
        let path = folder.join(&name);
        let kind = fs::symlink_metadata(&path).expect("an entry").file_type();
        if kind.is_dir() {
            for (below, text) in contents(&path) {
                found.insert(format!("{name}/{below}"), text);
            }
        }
        let text = kind
            .is_file()
            .then(|| fs::read_to_string(&path).expect("a text"));
        found.insert(name, text);
    }
    found
}

pub fn text(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

pub fn root_user() -> bool {
    let id = Command::new("id").arg("-u").output().expect("id -u");
    id.stdout == b"0\n"
}
