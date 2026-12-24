// The service files of this repository in the shape the screens get, for the checks that
// must hold for every real provider. The Rust record has its own test against the screens'
// types (crates/desktop-services/tests/catalog_view.rs).
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

export const servicesDir = fileURLToPath(new URL("../../../../../services", import.meta.url));

/** A YAML scalar as written on one line: quotes removed, a trailing comment dropped. */
function scalar(raw) {
  let value = raw.trim();
  if (value.startsWith('"') || value.startsWith("'")) {
    const quote = value[0];
    const end = value.indexOf(quote, 1);
    return end > 0 ? value.slice(1, end) : value.slice(1);
  }
  const comment = value.search(/\s#/);
  if (comment >= 0) value = value.slice(0, comment);
  return value.trim();
}

/**
 * The fields this check needs from one service file: top-level scalars and the
 * scalars one level under referral:, cashout:, docker:, daily_reward:, device_link:
 * mining: and requirements:. Lists, folded text and deeper keys are not read.
 */
export function readService(text) {
  const top = {};
  const nested = { referral: {}, cashout: {}, docker: {}, daily_reward: {}, device_link: {}, mining: {}, requirements: {} };
  let block = "";
  for (const line of text.split("\n")) {
    if (/^\s*(#|$)/.test(line)) continue;
    const topKey = line.match(/^([a-z_]+):(.*)$/);
    if (topKey) {
      block = topKey[1];
      top[block] = scalar(topKey[2]);
      continue;
    }
    const sub = line.match(/^ {2}([a-z_]+):(.*)$/);
    if (sub && nested[block]) nested[block][sub[1]] = scalar(sub[2]);
  }
  return { top, ...nested };
}

/**
 * The env fields of one service file (docker.env), with their real label and
 * description: quoted, plain, or folded (">", "|") over the lines under it.
 */
function readEnv(text) {
  const lines = text.split("\n");
  const out = [];
  let inDocker = false;
  let inEnv = false;
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (/^[a-z_]+:/.test(line)) { inDocker = line.startsWith("docker:"); inEnv = false; continue; }
    if (!inDocker) continue;
    if (/^ {2}[a-z_]+:/.test(line)) { inEnv = /^ {2}env:\s*$/.test(line); continue; }
    if (!inEnv) continue;
    const item = line.match(/^ {4}- ([a-z_]+):(.*)$/);
    const field = item || line.match(/^ {6}([a-z_]+):(.*)$/);
    if (!field) continue;
    if (item) out.push({ key: "", label: "", required: false, secret: false, description: "" });
    const entry = out[out.length - 1];
    if (!entry) continue;
    let value = field[2].trim();
    if (value === ">" || value === "|" || value === ">-" || value === "|-") {
      const body = [];
      while (i + 1 < lines.length && (/^ {8,}\S/.test(lines[i + 1]) || lines[i + 1].trim() === "")) body.push(lines[++i].trim());
      value = body.join(value.startsWith(">") ? " " : "\n").trim();
    } else {
      value = scalar(value);
    }
    if (field[1] === "secret" || field[1] === "required") entry[field[1]] = value === "true";
    else entry[field[1]] = value;
  }
  return out.filter((entry) => entry.key);
}

export function yamlFiles(dir) {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return name.startsWith("_") ? [] : yamlFiles(path);
    return name.endsWith(".yml") && !name.startsWith("_") ? [path] : [];
  });
}

/** A catalog entry in the shape ListServices() returns, from one service file. */
export function toService(file, registrableDomain) {
  const text = readFileSync(file, "utf8");
  const { top, referral, cashout, docker, daily_reward: reward, device_link: device, mining, requirements } = readService(text);
  const account = referral.account === "false" ? false : null;
  return {
    name: top.name || "",
    slug: top.slug || "",
    category: top.category || "other",
    status: top.status || "active",
    website: top.website || "",
    supportUrl: top.support_url || "",
    description: "",
    shortDescription: "",
    referral: {
      signupUrl: referral.signup_url || "",
      code: referral.code || "",
      codeEntry: referral.code_entry || "",
      program: null,
      bonus: { referrer: "", referee: "" },
      account,
    },
    // The real fields, so their help text is drawn as the card draws it.
    docker: { image: docker.image || "", env: readEnv(text), ports: [], volumes: [] },
    requirements: { residentialIp: true, gpu: requirements.gpu === "true" },
    cashout: { method: "redirect", dashboardUrl: cashout.dashboard_url || "", minAmount: 0, currency: "USD", notes: "" },
    dailyReward: reward.exists === "true"
      ? { exists: true, what: reward.what || "A reward", window: reward.window || "day", claim: reward.claim || "dashboard", url: reward.url || "", site: reward.site || registrableDomain(reward.url || "") }
      : undefined,
    deviceLink: device.url ? { idEnv: device.id_env || "DEVICE_ID", url: device.url, steps: "Add it." } : undefined,
    // The miner fee card on the setup card links mining.dev_fee_source.
    mining: "mining" in top
      ? { devFeePercent: mining.dev_fee_percent ? Number(mining.dev_fee_percent) : null, devFeeSource: (mining.dev_fee_source || "").startsWith("https://") ? mining.dev_fee_source : "", poolFeeNote: "" }
      : null,
    manualOnly: !docker.image && !("native" in top),
    _file: file,
  };
}
