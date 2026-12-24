// Builds the screens with every command ready and runs the checks that need a browser,
// one file after the other:
//   CHROME_BIN=/path/to/chrome node scripts/run_dom_checks.mjs [check...]
import { spawnSync } from "node:child_process";
import { mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { build, parseSync } from "vite";
import { ALL_READY } from "./fake_tauri.mjs";

const folder = fileURLToPath(new URL(".", import.meta.url));
const wanted = process.argv.slice(2);
const names = readdirSync(folder)
  .filter((name) => name.endsWith("_dom_check.mjs") && (wanted.length === 0 || wanted.includes(name.replace("_dom_check.mjs", ""))))
  .sort();
const dist = mkdtempSync(join(tmpdir(), "cashpilot-screens-"));
let failed = [];
let compared = 0;
/** The names that one object in the code has twice: the first of the two cases never runs. */
function doubled(node, found = []) {
  if (node?.type === "ObjectExpression") {
    const keys = node.properties.filter((part) => part.type === "Property" && !part.computed).map(({ key }) => String(key.name ?? key.value));
    found.push(...keys.filter((key, i) => keys.indexOf(key) !== i));
  }
  if (node && typeof node === "object") for (const part of Object.values(node)) doubled(part, found);
  return found;
}
try {
  // Not minified, so a check can name the code it breaks.
  await build({ logLevel: "error", define: ALL_READY, build: { outDir: dist, emptyOutDir: true, minify: false } });
  failed = names.filter((name) => {
    const twice = doubled(parseSync(name, readFileSync(folder + name, "utf8")).program);
    if (twice.length > 0) {
      console.error(`${name}: twice in one table: ${twice.join(", ")}`);
      return true;
    }
    // On the fourth channel a check that came to its end says how much it compared, and in
    // how many cases.
    const { status, output } = spawnSync(process.execPath, [folder + name, dist], { stdio: ["inherit", "inherit", "inherit", "pipe"] });
    const [mine = 0, cases = 0] = (output?.[3]?.toString() ?? "").split(" ").map(Number);
    compared += mine;
    if (!(cases > 0)) console.error(`${name}: no case opened a page and compared it to the end`);
    return status !== 0 || !(cases > 0);
  });
} finally {
  rmSync(dist, { recursive: true, force: true });
}
if (names.length === 0) failed.push("no check was found");
console.log(failed.length === 0 ? `${names.length} browser checks passed, ${compared} comparisons` : `failed: ${failed.join(", ")}`);
process.exitCode = failed.length === 0 ? 0 : 1;
