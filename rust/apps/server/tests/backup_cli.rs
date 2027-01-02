//! Integration tests for `cashpilot-server backup <keygen|decrypt>` (3.x `python -m app.state_backup`).

use cashpilot_backup::{MAX_HEADER_BYTES, SealTarget, generate_recipient_keypair, seal};
use serde_json::{Map, Value, json};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn server_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cashpilot-server")
}

/// Build a minimal valid USTAR tar archive containing one file `node/identity.key`.
fn make_tar(entry_name: &str, content: &[u8]) -> Vec<u8> {
    let mut header = [0u8; 512];
    let name_bytes = entry_name.as_bytes();
    header[..name_bytes.len()].copy_from_slice(name_bytes);
    header[100..108].copy_from_slice(b"0000600\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    let size_oct = format!("{:011o}\0", content.len());
    header[124..136].copy_from_slice(size_oct.as_bytes());
    header[136..148].copy_from_slice(b"14524312340\0");
    header[148..156].copy_from_slice(b"        ");
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    let cksum_str = format!("{checksum:06o}\0 ");
    header[148..156].copy_from_slice(cksum_str.as_bytes());

    let mut out = Vec::new();
    out.extend_from_slice(&header);
    out.extend_from_slice(content);
    let rem = content.len() % 512;
    if rem != 0 {
        out.resize(out.len() + (512 - rem), 0);
    }
    out.resize(out.len() + 1024, 0);
    out
}

fn run_backup(args: &[&str], stdin_data: Option<&str>) -> (i32, String, String) {
    let mut cmd = Command::new(server_bin());
    cmd.arg("backup").args(args);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd.spawn().expect("spawn cashpilot-server backup");
    if let Some(input) = stdin_data
        && let Err(err) = child.stdin.as_mut().unwrap().write_all(input.as_bytes())
        && err.kind() != std::io::ErrorKind::BrokenPipe
    {
        panic!("write stdin: {err}");
    }
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn keygen_outputs_valid_x25519_pair_and_roundtrips_decrypt() {
    let (code, stdout, stderr) = run_backup(&["keygen"], None);
    assert_eq!(code, 0, "stderr: {stderr}");
    let priv_hex = stdout
        .lines()
        .find_map(|l| l.strip_prefix("private key (keep this, offline; it opens your backups): "))
        .expect("private key line")
        .trim();
    let pub_hex = stdout
        .lines()
        .find_map(|l| l.strip_prefix("public key (paste this into CashPilotClub): "))
        .expect("public key line")
        .trim();
    assert_eq!(priv_hex.len(), 64);
    assert_eq!(pub_hex.len(), 64);

    let tmp = tempfile::tempdir().unwrap();
    let tar = make_tar("mysterium-node/keystore.json", b"fixture-keystore-content");
    let mut meta = Map::new();
    meta.insert("slug".into(), json!("mysterium"));
    meta.insert("worker".into(), json!("box-a"));
    meta.insert("targets".into(), json!(["/var/lib/mysterium-node"]));
    let bundle = seal(&tar, SealTarget::RecipientPublicKeyHex(pub_hex), meta).unwrap();
    let bundle_path = tmp.path().join("mysterium.cpbackup");
    fs::write(&bundle_path, &bundle).unwrap();
    let out_dir = tmp.path().join("restored");

    let (dcode, dstdout, dstderr) = run_backup(
        &[
            "decrypt",
            bundle_path.to_str().unwrap(),
            "--out",
            out_dir.to_str().unwrap(),
        ],
        Some(&format!("{priv_hex}\n")),
    );
    assert_eq!(dcode, 0, "stderr: {dstderr}");
    assert!(dstdout.contains("mysterium from box-a, checksum verified."));
    assert!(dstdout.contains("restores /var/lib/mysterium-node"));
    let written = out_dir.join("mysterium-node.tar");
    assert!(written.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = fs::metadata(&out_dir).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(&written).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "output directory must be 0700");
        assert_eq!(file_mode, 0o600, "output tar file must be 0600");
    }
    let tar_bytes = fs::read(&written).unwrap();
    assert!(
        tar_bytes
            .windows(24)
            .any(|w| w == b"fixture-keystore-content")
    );

    // Existing output file must be refused without overwriting.
    let sentinel = b"existing-sentinel-data";
    fs::write(&written, sentinel).unwrap();
    let (ecode, _, estderr) = run_backup(
        &[
            "decrypt",
            bundle_path.to_str().unwrap(),
            "--out",
            out_dir.to_str().unwrap(),
        ],
        Some(&format!("{priv_hex}\n")),
    );
    assert_eq!(ecode, 1);
    assert!(estderr.contains("already exists"), "stderr: {estderr}");
    assert_eq!(fs::read(&written).unwrap(), sentinel);
}

#[test]
fn passphrase_decrypt_and_compat_python_script() {
    let tmp = tempfile::tempdir().unwrap();
    let pass_var = "fixture-passphrase-alpha-99";
    let tar = make_tar("node/id.txt", b"fixture-node-id");
    let mut meta = Map::new();
    meta.insert("slug".into(), Value::String("earnapp".into()));
    meta.insert("worker".into(), Value::String("box-b".into()));
    let bundle = seal(&tar, SealTarget::Passphrase(pass_var), meta).unwrap();
    let bundle_path = tmp.path().join("earnapp.cpbackup");
    fs::write(&bundle_path, &bundle).unwrap();

    // Run through compat-python.sh (`python -m app.state_backup decrypt ...`).
    let script_src =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/docker/compat-python.sh");
    let shim_copy = tmp.path().join("compat-python.sh");
    let shim_text = fs::read_to_string(&script_src)
        .unwrap()
        .replace("/app/cashpilot-server", server_bin());
    fs::write(&shim_copy, shim_text).unwrap();
    let out_dir = tmp.path().join("out");
    let mut child = Command::new("sh")
        .arg(&shim_copy)
        .args([
            "-m",
            "app.state_backup",
            "decrypt",
            bundle_path.to_str().unwrap(),
            "--out",
            out_dir.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn compat-python.sh");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{pass_var}\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("earnapp from box-b, checksum verified."));
    assert!(out_dir.join("node.tar").is_file());
}

#[test]
fn damaged_truncated_and_oversized_headers_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let (priv_key, pub_hex) = generate_recipient_keypair().unwrap();
    let tar = make_tar("node/file.txt", b"fixture");
    let valid = seal(
        &tar,
        SealTarget::RecipientPublicKeyHex(&pub_hex),
        Map::new(),
    )
    .unwrap();

    // 1. Damaged ciphertext (flip last byte).
    let mut damaged = valid.clone();
    *damaged.last_mut().unwrap() ^= 0xff;
    let damaged_path = tmp.path().join("damaged.cpbackup");
    fs::write(&damaged_path, &damaged).unwrap();
    let (c1, _, e1) = run_backup(
        &[
            "decrypt",
            damaged_path.to_str().unwrap(),
            "--out",
            tmp.path().join("o1").to_str().unwrap(),
        ],
        Some(&format!("{}\n", priv_key.to_hex())),
    );
    assert_eq!(c1, 1);
    assert!(e1.contains("Could not decrypt"), "e1: {e1}");

    // 2. Truncated bundle (cut in the middle of header).
    let trunc_path = tmp.path().join("trunc.cpbackup");
    fs::write(&trunc_path, &valid[..12]).unwrap();
    let (c2, _, e2) = run_backup(
        &[
            "decrypt",
            trunc_path.to_str().unwrap(),
            "--out",
            tmp.path().join("o2").to_str().unwrap(),
        ],
        Some("unused\n"),
    );
    assert_eq!(c2, 1);
    assert!(e2.contains("Not a CashPilotClub backup bundle"), "e2: {e2}");

    // 3. Huge header length prefix (0x7FFFFFFF).
    let huge_prefix_path = tmp.path().join("huge_prefix.cpbackup");
    let mut huge_prefix = vec![0x7f, 0xff, 0xff, 0xff];
    huge_prefix.extend_from_slice(b"{}");
    fs::write(&huge_prefix_path, &huge_prefix).unwrap();
    let (c3, _, e3) = run_backup(
        &[
            "decrypt",
            huge_prefix_path.to_str().unwrap(),
            "--out",
            tmp.path().join("o3").to_str().unwrap(),
        ],
        Some("unused\n"),
    );
    assert_eq!(c3, 1);
    assert!(e3.contains("Not a CashPilotClub backup bundle"), "e3: {e3}");

    // 4. Real, cryptographically valid `.cpbackup` whose header exceeds MAX_HEADER_BYTES (1 MiB).
    // Without the MAX_HEADER_BYTES guard, this bundle would decrypt with exit 0.
    let mut big_meta = Map::new();
    big_meta.insert("pad".into(), json!("a".repeat(MAX_HEADER_BYTES + 64)));
    let oversized = seal(&tar, SealTarget::RecipientPublicKeyHex(&pub_hex), big_meta).unwrap();
    let over_path = tmp.path().join("oversized.cpbackup");
    fs::write(&over_path, &oversized).unwrap();
    let (c4, _, e4) = run_backup(
        &[
            "decrypt",
            over_path.to_str().unwrap(),
            "--out",
            tmp.path().join("o4").to_str().unwrap(),
        ],
        Some(&format!("{}\n", priv_key.to_hex())),
    );
    assert_eq!(c4, 1);
    assert!(e4.contains("Not a CashPilotClub backup bundle"), "e4: {e4}");

    // 5. Bundle file larger than MAX_ARCHIVE_BYTES + MAX_HEADER_BYTES + 64 KiB (sparse file).
    let huge_file_path = tmp.path().join("too_big.cpbackup");
    let f = fs::File::create(&huge_file_path).unwrap();
    let over_cap =
        (cashpilot_backup::MAX_ARCHIVE_BYTES as u64) + (MAX_HEADER_BYTES as u64) + 128 * 1024;
    f.set_len(over_cap).unwrap();
    drop(f);
    let (c5, _, e5) = run_backup(
        &[
            "decrypt",
            huge_file_path.to_str().unwrap(),
            "--out",
            tmp.path().join("o5").to_str().unwrap(),
        ],
        Some("unused\n"),
    );
    assert_eq!(c5, 1);
    assert!(
        e5.contains("larger than the 256 MB backup limit"),
        "e5: {e5}"
    );
}

#[cfg(unix)]
#[test]
fn failed_second_write_cleans_up_first_output_file() {
    let tmp = tempfile::tempdir().unwrap();
    let (priv_key, pub_hex) = generate_recipient_keypair().unwrap();

    // Build a 2-folder tar: `a/small.txt` (16 bytes) and `b/big.txt` (32 KiB).
    let mut tar_a = make_tar("a/small.txt", b"small-file-data!");
    // Strip the 1024-byte EOF trailer from tar_a and append tar_b.
    tar_a.truncate(tar_a.len() - 1024);
    let tar_b = make_tar("b/big.txt", &vec![b'x'; 32 * 1024]);
    tar_a.extend_from_slice(&tar_b);

    let bundle = seal(
        &tar_a,
        SealTarget::RecipientPublicKeyHex(&pub_hex),
        Map::new(),
    )
    .unwrap();
    let bundle_path = tmp.path().join("two.cpbackup");
    fs::write(&bundle_path, &bundle).unwrap();
    let out_dir = tmp.path().join("out");

    // Enforce a 4 KiB file size limit (ulimit -f 8 blocks of 512B) with SIGXFSZ ignored
    // so the kernel returns EFBIG instead of killing the process: `a.tar` (2 KiB) fits,
    // `b.tar` (33.5 KiB) fails with EFBIG, and `a.tar` must be cleaned up.
    let mut child = Command::new("sh")
        .args([
            "-c",
            "trap '' XFSZ && ulimit -f 8 && exec \"$1\" backup decrypt \"$2\" --out \"$3\"",
            "sh",
            server_bin(),
            bundle_path.to_str().unwrap(),
            out_dir.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn limited decrypt");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{}\n", priv_key.to_hex()).as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "expected clean exit 1 on EFBIG, got {:?}; stderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out_dir.join("a.tar").exists(),
        "first tar file must be removed after second write fails"
    );
    assert!(
        !out_dir.join("b.tar").exists(),
        "partial second tar file must be removed after write fails"
    );
}

#[cfg(unix)]
#[test]
fn ctrl_c_at_secret_prompt_exits_promptly_restores_echo_and_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let pass_var = "fixture-pty-passphrase-123";
    let tar = make_tar("node/id.txt", b"fixture-pty-data");
    let bundle = seal(&tar, SealTarget::Passphrase(pass_var), Map::new()).unwrap();
    let bundle_path = tmp.path().join("pty.cpbackup");
    fs::write(&bundle_path, &bundle).unwrap();
    let out_dir = tmp.path().join("restored");

    terminal::drive(tmp.path(), None);
    assert!(
        !out_dir.exists(),
        "nothing may be written when aborted with Ctrl-C"
    );
}

#[cfg(unix)]
#[test]
fn two_line_paste_at_secret_prompt_discards_trailing_line() {
    if terminal::paste_leader() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let pass_var = "fixture-pty-paste-pass-456";
    let tar = make_tar("node/id.txt", b"fixture-pty-paste-data");
    let bundle = seal(&tar, SealTarget::Passphrase(pass_var), Map::new()).unwrap();
    let bundle_path = tmp.path().join("paste.cpbackup");
    fs::write(&bundle_path, &bundle).unwrap();
    let out_dir = tmp.path().join("restored");

    terminal::drive(tmp.path(), Some(pass_var));
    assert!(out_dir.join("node.tar").is_file());
}

#[cfg(unix)]
mod terminal {
    use super::server_bin;
    use std::{
        fs::File,
        io::{self, Read, Write},
        mem::MaybeUninit,
        os::{
            fd::{AsRawFd, FromRawFd, RawFd},
            unix::process::{CommandExt, ExitStatusExt},
        },
        path::Path,
        process::{Child, Command},
        ptr,
        time::{Duration, Instant},
    };

    fn pair() -> (File, File) {
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: openpty initializes two distinct descriptors on success.
        unsafe {
            assert_eq!(
                libc::openpty(
                    &mut master,
                    &mut slave,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut()
                ),
                0
            );
            let pair = (File::from_raw_fd(master), File::from_raw_fd(slave));
            for fd in [master, slave] {
                assert_eq!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC), 0);
            }
            pair
        }
    }

    fn ready(fd: RawFd) -> bool {
        let mut descriptor = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll receives a single live descriptor structure.
        while unsafe { libc::poll(&mut descriptor, 1, 100) } < 0 {
            assert_eq!(
                io::Error::last_os_error().kind(),
                io::ErrorKind::Interrupted
            );
        }
        descriptor.revents & libc::POLLIN != 0
    }

    fn check_queue(fd: RawFd) {
        assert!(!ready(fd), "trailing input remained");
    }

    #[test]
    #[should_panic(expected = "trailing input remained")]
    fn rejects_unflushed_paste() {
        let (mut master, slave) = pair();
        master.write_all(b"SECOND-LINE-MUST-NOT-REMAIN\n").unwrap();
        check_queue(slave.as_raw_fd());
    }

    #[test]
    #[should_panic(expected = "terminal echo remained off")]
    fn rejects_unrestored_echo() {
        let (_master, slave) = pair();
        let fd = slave.as_raw_fd();
        let mut attrs = attributes(fd);
        attrs.c_lflag &= !libc::ECHO;
        // SAFETY: fd is the live slave and attrs came from tcgetattr on it.
        assert_eq!(unsafe { libc::tcsetattr(fd, libc::TCSANOW, &attrs) }, 0);
        check_echo(fd);
    }

    fn attributes(fd: RawFd) -> libc::termios {
        let mut settings = MaybeUninit::<libc::termios>::uninit();
        // SAFETY: a successful tcgetattr initializes the output.
        unsafe {
            assert_eq!(libc::tcgetattr(fd, settings.as_mut_ptr()), 0);
            settings.assume_init()
        }
    }

    fn check_echo(fd: RawFd) {
        assert_ne!(
            attributes(fd).c_lflag & libc::ECHO,
            0,
            "terminal echo remained off"
        );
    }

    struct Session(Child);
    impl Drop for Session {
        fn drop(&mut self) {
            if self.0.try_wait().ok().flatten().is_none() {
                // SAFETY: setsid made the unreaped child the leader of its own group.
                unsafe {
                    libc::kill(-(self.0.id() as libc::pid_t), libc::SIGKILL);
                }
                let _ = self.0.wait();
            }
        }
    }

    const LEADER: &str = "CASHPILOT_TEST_PASTE_LEADER";

    // Stay attached while the decryptor exits. Closing the controlling session
    // before checking the input queue would silently discard the second line.
    pub fn paste_leader() -> bool {
        if std::env::var_os(LEADER).is_none() {
            return false;
        }
        let status = Command::new(server_bin())
            .args(["backup", "decrypt", "paste.cpbackup", "--out", "restored"])
            .status()
            .unwrap();
        assert!(status.success());
        check_echo(libc::STDIN_FILENO);
        check_queue(libc::STDIN_FILENO);
        true
    }

    pub fn drive(root: &Path, paste: Option<&str>) {
        let (mut master, slave) = pair();
        let mut command = if paste.is_some() {
            let mut c = Command::new(std::env::current_exe().unwrap());
            c.args([
                "--exact",
                "two_line_paste_at_secret_prompt_discards_trailing_line",
                "--nocapture",
            ])
            .env(LEADER, "1");
            c
        } else {
            let mut c = Command::new(server_bin());
            c.args(["backup", "decrypt", "pty.cpbackup", "--out", "restored"]);
            c
        };
        command
            .current_dir(root)
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave);
        // macOS has a smaller type for this constant than `ioctl` takes, Linux has the same one.
        #[allow(clippy::useless_conversion)]
        let take_terminal: libc::c_ulong = libc::TIOCSCTTY.into();
        // SAFETY: perform only terminal and signal setup before exec. Command
        // has already duplicated the slave onto descriptors 0, 1 and 2.
        unsafe {
            command.pre_exec(move || {
                if libc::signal(libc::SIGINT, libc::SIG_DFL) == libc::SIG_ERR
                    || libc::setsid() < 0
                    || libc::ioctl(0, take_terminal, 0) < 0
                    || libc::tcsetpgrp(0, libc::getpid()) < 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut session = Session(command.spawn().unwrap());
        drop(command);
        let mut output = Vec::new();
        let mut chunk = [0; 1024];
        let mut deadline = Instant::now() + Duration::from_secs(30);
        let mut sent = false;
        let status = loop {
            assert!(
                Instant::now() < deadline,
                "terminal timeout, input sent={sent}"
            );
            if let Some(status) = session.0.try_wait().unwrap() {
                break status;
            }
            if ready(master.as_raw_fd()) {
                match master.read(&mut chunk) {
                    Ok(n) if !sent => output.extend_from_slice(&chunk[..n]),
                    Ok(_) => {}
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => continue,
                    Err(e) => panic!("terminal read failed {e}"),
                }
                if !sent
                    && output
                        .windows(b"Passphrase:".len())
                        .any(|s| s == b"Passphrase:")
                {
                    if let Some(pass) = paste {
                        master
                            .write_all(format!("{pass}\nSECOND-LINE-MUST-NOT-REMAIN\n").as_bytes())
                            .unwrap();
                    } else {
                        master.write_all(&[3]).unwrap();
                    }
                    sent = true;
                    deadline = Instant::now() + Duration::from_secs(30);
                }
            }
        };
        assert!(sent, "passphrase prompt never appeared");
        if paste.is_some() {
            assert!(status.success(), "paste session failed");
        } else {
            assert_eq!(status.signal(), Some(libc::SIGINT));
            check_echo(master.as_raw_fd());
        }
    }
}
