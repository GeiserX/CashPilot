// The pinned Desktop daemon exits successfully on either signal, and with
// status 1 if the store cannot open. Keep the Rust messages byte-exact too.
import { strict as assert } from "node:assert";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtempSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import { test } from "node:test";

const ready = "desktop ready\n";
const stopped = "desktop stopped\n";
const startupFailure = "CashPilotClub Desktop: could not start desktop core\n";

function check(signal, status, stdout, stderr) {
  assert.equal(status, signal ? 0 : 1);
  assert.equal(stdout, signal ? ready + stopped : "");
  assert.equal(stderr, signal ? "" : startupFailure);
}

for (const signal of ["SIGINT", "SIGTERM", null]) {
  test(signal ?? "blocked temp directory", async () => {
    assert(process.env.CASHPILOT_REPLAY_BIN, "set CASHPILOT_REPLAY_BIN to the desktop binary directory");
    const program = join(process.env.CASHPILOT_REPLAY_BIN, "cashpilot-desktop");
    const cwd = mkdtempSync(join(tmpdir(), "desktop-lifecycle-"));
    const temp = signal ? cwd : join(cwd, "blocked");
    if (!signal) writeFileSync(temp, "");
    const child = spawn(program, ["--daemon", "--disposable"], {
      cwd, env: { HOME:cwd, TMPDIR:temp }, stdio:["ignore","pipe","pipe"],
    });
    const closed = once(child, "close");
    const stop = () => child.kill("SIGKILL");
    const deadline = setTimeout(stop, 20000);
    process.once("exit", stop);
    let stdout = "", stderr = "", sent = false;
    try {
      child.stderr.setEncoding("utf8");
      child.stderr.on("data", chunk => {
        stderr += chunk;
        if (stderr.length > 1024) stop();
      });
      child.stdout.setEncoding("utf8");
      for await (const chunk of child.stdout) {
        stdout += chunk;
        assert(stdout.length < 1024);
        if (signal && !sent && stdout.includes("\n")) {
          assert.equal(stdout, ready);
          const stores = readdirSync(cwd, {recursive:true})
            .filter(file => basename(file) === "cashpilot-desktop.db");
          assert.equal(stores.length, 1);
          const db = statSync(join(cwd, stores[0]));
          assert(db.isFile() && db.size > 0);
          assert.equal(child.exitCode, null);
          sent = child.kill(signal);
          assert(sent);
        }
      }
      const [status, killedBy] = await closed;
      assert.equal(killedBy, null);
      assert.equal(sent, Boolean(signal));
      check(signal, status, stdout, stderr);
      if (!signal) {
        assert.equal(statSync(temp).size, 0);
        rmSync(temp);
      }
      assert.deepEqual(readdirSync(cwd), []);
    } finally {
      clearTimeout(deadline);
      process.off("exit", stop);
      stop();
      await closed.catch(() => {});
      rmSync(cwd, {recursive:true, force:true});
    }
  });
}

test("reject a failed shutdown, an extra line or a silent startup failure", () => {
  assert.throws(() => check("SIGINT", 1, ready + stopped, ""));
  assert.throws(() => check("SIGTERM", 0, ready + stopped + "\n", ""));
  assert.throws(() => check(null, 1, "", ""));
});
