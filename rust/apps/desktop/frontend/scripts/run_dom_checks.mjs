// Builds the screens with every command ready and runs the checks that need a browser,
// one file after the other:
//   CHROME_BIN=/path/to/chrome node scripts/run_dom_checks.mjs [check...]
import { spawnSync } from "node:child_process";
import { mkdtempSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "vite";
import { ALL_READY } from "./fake_tauri.mjs";

const folder = fileURLToPath(new URL(".", import.meta.url));
const wanted = process.argv.slice(2);
const names = readdirSync(folder)
  .filter((name) => name.endsWith("_dom_check.mjs") && (wanted.length === 0 || wanted.includes(name.replace("_dom_check.mjs", ""))))
  .sort();
const dist = mkdtempSync(join(tmpdir(), "cashpilot-screens-"));
let failed = [];
let pages = 0;
try {
  // Not minified, so a check can name the code it breaks.
  await build({ logLevel: "error", define: ALL_READY, build: { outDir: dist, emptyOutDir: true, minify: false } });
  failed = names.filter((name) => {
    // The fourth channel has one sign for each page that ran and gave a result. A check
    // that opens none has checked nothing.
    const { status, output } = spawnSync(process.execPath, [folder + name, dist], { stdio: ["inherit", "inherit", "inherit", "pipe"] });
    const ran = output?.[3]?.length ?? 0;
    pages += ran;
    if (ran === 0) console.error(`${name}: no page ran`);
    return status !== 0 || ran === 0;
  });
} finally {
  rmSync(dist, { recursive: true, force: true });
}
if (names.length === 0) failed.push("no check was found");
console.log(failed.length === 0 ? `${names.length} browser checks passed, ${pages} pages ran` : `failed: ${failed.join(", ")}`);
process.exitCode = failed.length === 0 ? 0 : 1;
