import { readFileSync } from "node:fs";
import { defineConfig } from "vite";

// The window may call the commands in this list and no other. src/bridge/app.ts
// refuses the rest.
const permissions = readFileSync(new URL("../permissions/local.toml", import.meta.url), "utf-8");
const allowed = permissions.match(/^commands\.allow = \[([^\]]*)\]/m);
// The Settings page comes in a later part. Its two commands are switched on with it.
const later = ["get_settings_state", "save_settings"];
const ready = [...(allowed?.[1] ?? "").matchAll(/"(\w+)"/g)].map((match) => match[1]).filter((name) => !later.includes(name));
if (ready.length === 0) throw new Error("permissions/local.toml names no command");

export default defineConfig({
  define: { __READY_COMMANDS__: JSON.stringify(ready) },
  // A font or an image put into a data: address would break the content security policy.
  build: { assetsInlineLimit: 0 },
});
