// Runs every check in this folder that needs no browser, so a new check cannot be
// forgotten in a list. One at a time: some of them measure how long a text takes.
// The *_dom_check.mjs files need the built app and Chrome.
import { spawnSync } from "node:child_process";
import { readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";

const folder = fileURLToPath(new URL(".", import.meta.url));
const frontend = fileURLToPath(new URL("..", import.meta.url));
const names = readdirSync(folder)
  .filter((name) => name.endsWith("_check.mjs") && !name.endsWith("_dom_check.mjs"))
  .sort();
const failed = names.filter((name) => {
  const { status, stdout, stderr, error } = spawnSync(process.execPath, [folder + name], {
    cwd: frontend,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  console.log(`${status === 0 ? "ok    " : "FAILED"} ${name}`);
  if (status !== 0) console.log(stdout + stderr + (error ?? ""));
  return status !== 0;
});
if (names.length === 0) failed.push("no check was found");
console.log(failed.length === 0 ? `${names.length} checks passed` : `failed: ${failed.join(", ")}`);
process.exitCode = failed.length === 0 ? 0 : 1;
