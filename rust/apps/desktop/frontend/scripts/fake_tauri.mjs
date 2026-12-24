// A stand-in for Tauri in the checks: it answers the commands of src/bridge/app.ts.
//
// The answers are written under the names the screens use, with the values in order:
//   fakeTauri({ StartService: async (slug) => {} })
// The names of the commands and their arguments come from the table in the adapter, so
// a check runs the same translation the window runs.
import { readFileSync } from "node:fs";

const source = readFileSync(new URL("../src/bridge/app.ts", import.meta.url), "utf8");
/** The adapter's table: the screens' name -> { rust, args }. */
export const TABLE = new Map([...source.matchAll(/^export const (\w+) = command<.*>\(([^()]*)\);$/gm)].map(([, name, list]) => {
  const [rust, ...args] = [...list.matchAll(/"(\w+)"/g)].map((m) => m[1]);
  return [name, { rust, args }];
}));
const byRust = new Map([...TABLE].map(([name, { rust, args }]) => [rust, { name, args }]));

/** The commands that change nothing. Every other one is a case in late_answers_dom_check. */
export const READS = `BackgroundHelperStatus CheckProxyList ChooseRestoreFile ContainerCLI DeployAdminStep DockerDesktopEngineReady
  GetActivity GetActivityDetail GetAppState GetCopyLogs GetCredentials GetDesktopInfo GetEarningsSummary GetFleetState
  GetImageUpdates GetLanguageState GetLogs GetModeState GetProxiesState GetSettingsState GetUsage HostCheck
  ListCustomServices ListPayouts PlanServiceRemoval PreflightService PreviewImport RefreshDeployments SecureVMStatus
  SecureVMUndoPlan SetupResume TakeoverStatus TakeSetupResume TestServiceCredentials UnfinishedRestores`.trim().split(/\s+/);

/** What vite's define needs, so that every command counts as ready in a check. */
export const ALL_READY = { __READY_COMMANDS__: JSON.stringify([...byRust.keys()]) };

/**
 * window.__TAURI_INTERNALS__ for a check. events is a Map: the check sends one with
 * events.get("release:changed")(payload). A command without an answer is refused, as
 * Tauri refuses a command it does not know.
 */
export function fakeTauri(answers, events = new Map()) {
  const callbacks = [];
  const all = { GetDesktopInfo: async () => ({ name: "CashPilotClub Desktop", version: "0.0.0", setupAvailable: false }),
    TakeoverStatus: async () => ({ state: "done", reason: "ok", detail: "" }), TakeSetupResume: async () => false, ...answers };
  return {
    transformCallback: (callback) => callbacks.push(callback) - 1,
    async invoke(command, args = {}) {
      if (command === "plugin:event|listen") {
        // A check can refuse a listener: { listen: async (event) => { throw "no"; } }
        await answers.listen?.(args.event);
        const others = events.get(args.event); // a second listener does not replace the first
        events.set(args.event, (payload) => {
          others?.(payload);
          callbacks[args.handler]({ event: args.event, id: args.handler, payload });
        });
        return args.handler;
      }
      const known = byRust.get(command);
      const answer = known && all[known.name];
      if (!answer) throw `command ${command} not found`;
      return answer(...known.args.map((name) => args[name]));
    },
  };
}
