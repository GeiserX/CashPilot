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

    let py_script = r#"
import fcntl, os, pty, select, signal, subprocess, sys, termios, time

bin_path, bundle_path, out_dir = sys.argv[1], sys.argv[2], sys.argv[3]
m, s = pty.openpty()

def make_ctty():
    signal.signal(signal.SIGINT, signal.SIG_DFL)
    os.setsid()
    fcntl.ioctl(s, termios.TIOCSCTTY, 0)
    os.tcsetpgrp(s, os.getpid())

p = subprocess.Popen(
    [bin_path, "backup", "decrypt", bundle_path, "--out", out_dir],
    stdin=s, stdout=s, stderr=s, preexec_fn=make_ctty, close_fds=True,
)
os.close(s)
buf = b""
t0 = time.time()
while b"Passphrase:" not in buf and time.time() - t0 < 30:
    r, _, _ = select.select([m], [], [], 0.1)
    if r:
        buf += os.read(m, 1024)
if b"Passphrase:" not in buf:
    p.kill()
    os.close(m)
    sys.exit(f"prompt never appeared: {buf!r}")

# Send Ctrl-C WITHOUT Enter.
os.write(m, b"\x03")
t1 = time.time()
while p.poll() is None and time.time() - t1 < 30:
    r, _, _ = select.select([m], [], [], 0.1)
    if r:
        try:
            buf += os.read(m, 1024)
        except OSError:
            break
# Linux ends the read as soon as the terminal closes, just before the exit.
try:
    rc = p.wait(timeout=max(0.1, 30 - (time.time() - t1)))
except subprocess.TimeoutExpired:
    rc = None
if rc is None:
    p.kill()
    p.wait()
    os.close(m)
    sys.exit("process did not exit within 30s after Ctrl-C without Enter")

attrs = termios.tcgetattr(m)
echo_on = bool(attrs[3] & termios.ECHO)
os.close(m)
if not echo_on:
    sys.exit(f"terminal ECHO remained off after Ctrl-C (rc={rc})")
if rc != -signal.SIGINT:
    sys.exit(f"expected exit by SIGINT (-2, matching 3.x), got rc={rc}")
"#;

    let out = Command::new("python3")
        .args([
            "-c",
            py_script,
            server_bin(),
            bundle_path.to_str().unwrap(),
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run python3 pty driver");
    assert!(
        out.status.success(),
        "pty ctrl-c check failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out_dir.exists(),
        "nothing may be written when aborted with Ctrl-C"
    );
}

#[cfg(unix)]
#[test]
fn two_line_paste_at_secret_prompt_discards_trailing_line() {
    let tmp = tempfile::tempdir().unwrap();
    let pass_var = "fixture-pty-paste-pass-456";
    let tar = make_tar("node/id.txt", b"fixture-pty-paste-data");
    let bundle = seal(&tar, SealTarget::Passphrase(pass_var), Map::new()).unwrap();
    let bundle_path = tmp.path().join("paste.cpbackup");
    fs::write(&bundle_path, &bundle).unwrap();
    let out_dir = tmp.path().join("restored");

    let py_script = r#"
import fcntl, os, pty, select, signal, subprocess, sys, termios, time

bin_path, bundle_path, out_dir, passphrase = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
m, s = pty.openpty()
r_pipe, w_pipe = os.pipe()

# Fork a session leader (like an interactive shell) that stays alive after the
# child exits so the kernel does not tear down the PTY slave and discard unread
# bytes before we inspect them.
pid = os.fork()
if pid == 0:
    os.close(m)
    os.close(r_pipe)
    try:
        signal.signal(signal.SIGINT, signal.SIG_DFL)
        os.setsid()
        fcntl.ioctl(s, termios.TIOCSCTTY, 0)
        p = subprocess.Popen(
            [bin_path, "backup", "decrypt", bundle_path, "--out", out_dir],
            stdin=s, stdout=s, stderr=s, close_fds=True,
        )
        rc = p.wait(timeout=30)
        r, _, _ = select.select([s], [], [], 0.1)
        remaining = os.read(s, 1024) if r else b""
        attrs = termios.tcgetattr(s)
        echo_on = 1 if (attrs[3] & termios.ECHO) else 0
        os.write(w_pipe, f"{rc}|{echo_on}|{remaining.hex()}".encode())
    except Exception as exc:
        os.write(w_pipe, f"ERR|{exc}".encode())
    finally:
        os.close(s)
        os.close(w_pipe)
        os._exit(0)

os.close(s)
os.close(w_pipe)
buf = b""
t0 = time.time()
while b"Passphrase:" not in buf and time.time() - t0 < 30:
    r, _, _ = select.select([m], [], [], 0.1)
    if r:
        buf += os.read(m, 1024)
if b"Passphrase:" not in buf:
    os.kill(pid, signal.SIGKILL)
    os.waitpid(pid, 0)
    os.close(m)
    os.close(r_pipe)
    sys.exit(f"prompt never appeared: {buf!r}")

# Paste two lines at once; TCSAFLUSH on restore must discard the second line.
os.write(m, (passphrase + "\nSECOND-LINE-MUST-NOT-REMAIN\n").encode())
t1 = time.time()
report = b""
while time.time() - t1 < 30:
    r, _, _ = select.select([m, r_pipe], [], [], 0.1)
    if m in r:
        try:
            buf += os.read(m, 1024)
        except OSError:
            pass
    if r_pipe in r:
        chunk = os.read(r_pipe, 4096)
        if not chunk:
            break
        report += chunk
        if b"|" in report:
            break
os.waitpid(pid, 0)
os.close(m)
os.close(r_pipe)

text = report.decode(errors="replace")
if text.startswith("ERR|") or text.count("|") < 2:
    sys.exit(f"session leader failed: {text!r}; buf={buf!r}")
rc_s, echo_s, rem_hex = text.split("|", 2)
rc = int(rc_s)
echo_on = bool(int(echo_s))
remaining = bytes.fromhex(rem_hex)
if rc != 0:
    sys.exit(f"expected exit 0, got {rc}; buf={buf!r}")
if not echo_on:
    sys.exit("terminal ECHO remained off after paste")
if remaining:
    sys.exit(f"trailing line was not flushed from TTY input queue: {remaining!r}")
"#;

    let out = Command::new("python3")
        .args([
            "-c",
            py_script,
            server_bin(),
            bundle_path.to_str().unwrap(),
            out_dir.to_str().unwrap(),
            pass_var,
        ])
        .output()
        .expect("run python3 two-line paste driver");
    assert!(
        out.status.success(),
        "pty two-line paste check failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out_dir.join("node.tar").is_file());
}
