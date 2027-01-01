// The calls the screens make, and the only place that knows how Tauri carries them.
//
// One line per call: the name the screens use, its types, the name of the Rust command
// and the names of its arguments in order. A call carries its answer as it is: no field,
// number or date changes here, nothing is filled in, repeated or logged. An answer with
// another shape is corrected in Rust, where a test can compare it.
//
// A command that is not in permissions/local.toml is not ready. Its call is refused here,
// before anything is sent, so no screen can take it for an empty answer.
// tests/test_desktop_screens.py compares the names and arguments with the Rust commands.
import { fleetWithoutKey, settingsWithoutSecrets } from "../render/no_secrets";
import { t } from "../render/i18n";
import type * as T from "../wails";

/** A call that this version cannot carry out yet. Every screen shows its text as it is. */
export class NotReady extends Error {}

/** After this long without an answer a screen says so. Rust waits up to 30 s for a busy
 * database and then answers with an error: that answer comes first. */
export const NO_ANSWER_MS = 45_000;

/** A read without an answer in time. */
export class NoAnswer extends Error {
  toString() {
    return this.message;
  }
}

// The reads. A page, a row or a button often waits for one while it is locked, so each of
// them ends: after NO_ANSWER_MS with NoAnswer. An answer that comes later is dropped. Not
// here: a file dialog, which waits for the user, and what only the start reads.
const READS = [
  "background_helper_status", "check_proxy_list", "container_cli", "deploy_admin_step",
  "docker_desktop_engine_ready", "get_activity", "get_activity_detail", "get_app_state", "get_copy_logs",
  "get_credentials", "get_earnings_summary", "get_fleet_state", "get_image_updates", "get_logs",
  "get_mode_state", "get_proxies_state", "get_settings_state", "get_usage", "host_check",
  "list_custom_services", "list_payouts", "plan_service_removal", "preflight_service", "preview_import",
  "refresh_deployments", "secure_vm_status", "secure_vm_undo_plan", "setup_resume",
  "test_service_credentials", "unfinished_restores",
];

let patient = false;

/** One read without that limit, for the start: it has its own (render/boot.ts). */
export function patiently<T>(read: () => Promise<T>): Promise<T> {
  patient = true;
  try {
    return read();
  } finally {
    patient = false;
  }
}

function inTime<T>(answer: Promise<T>): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const end = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new NoAnswer(`${t("runtime_state.attention.tag.unknown")}. ${t("runtimepage.checkAgain")}.`)), NO_ANSWER_MS);
  });
  return Promise.race([answer, end]).finally(() => clearTimeout(timer));
}

/**
 * The end of a read that a screen can do without: `await Read().catch(orWithout(null))`.
 * An error gives the fallback. A call that is not ready, or that got no answer, stays an
 * error, because its text must reach the user: an empty place would look like an answer.
 */
export const orWithout = <V>(fallback: V) => (error: unknown): V => {
  if (error instanceof NotReady || error instanceof NoAnswer) throw error;
  return fallback;
};

// The dashboards three services have on this computer, letter by letter.
const LOCAL_DASHBOARDS = new Set(["http://localhost:9980", "http://localhost:14002", "http://localhost:1633"]);

/** Whether open_link may get this address. The user's own server has OpenMyServer. */
function mayOpen(url: unknown): boolean {
  if (typeof url !== "string") return false;
  if (LOCAL_DASHBOARDS.has(url)) return true;
  // The parser drops spaces and control characters, so the text is looked at first.
  if (!/^https:\/\/[^\s\\\p{Cc}]+$/u.test(url) || !URL.canParse(url)) return false;
  const { username, password } = new URL(url);
  return username === "" && password === "";
}

// Rust answers this where the command is there and this system has nothing for it.
const NOT_READY_HERE = "not_ready";

const ready = new Set(__READY_COMMANDS__);
const missing = new Set<unknown>();

/** Why this version cannot carry out a call, or "": for a form, before the user types in it. */
export const lacks = (call: unknown): string => (missing.has(call) ? t("bridge.notReady") : "");

// Every answer with settings or with the fleet is checked here, so no screen can forget
// it: an answer with a saved key in it is refused (render/no_secrets.ts).
const CHECKS: Record<string, (answer: any) => unknown> = {
  get_settings_state: settingsWithoutSecrets,
  save_settings: settingsWithoutSecrets,
  get_fleet_state: fleetWithoutKey,
  add_fleet_device: fleetWithoutKey,
  remove_fleet_device: fleetWithoutKey,
};

type Call = (...args: never[]) => Promise<unknown>;
// One name per parameter: a missing or an extra name does not compile.
type Names<P extends unknown[]> = { [K in keyof P]: string };

function command<F extends Call>(rust: string, ...names: Names<Parameters<F>>): F {
  const call = async (...args: unknown[]) => {
    const limited = READS.includes(rust) && !patient;
    if (args.length !== names.length) throw new Error(`${rust} takes ${names.length} values, not ${args.length}`);
    if (!ready.has(rust)) throw new NotReady(t("bridge.notReady"));
    if (rust === "open_link" && !mayOpen(args[0])) throw new Error(t("bridge.linkRefused"));
    // A missing value is sent as null: Tauri would drop the name, and Rust would refuse the call.
    const named = Object.fromEntries((names as string[]).map((name, i) => [name, args[i] ?? null]));
    let answer: unknown;
    try {
      const sent = window.__TAURI_INTERNALS__.invoke(rust, named);
      answer = await (limited ? inTime(sent) : sent);
    } catch (error) {
      if (error === NOT_READY_HERE) throw new NotReady(t("bridge.notReady"));
      // Rust sends the plain text of its error. The text stays exactly as it is, because
      // render/boot.ts and render/deploy_consent.ts compare it.
      throw error instanceof Error ? error : new Error(String(error));
    }
    const check = CHECKS[rust];
    return check ? check(answer) : answer;
  };
  if (!ready.has(rust)) missing.add(call);
  return call as unknown as F;
}

// The start: whether the data of an earlier version is in place (render/boot.ts).
export const TakeoverStatus = command<() => Promise<T.TakeoverStatus>>("takeover_status");
// The note of the start is on the screen, so it need not come again.
export const StartNoteShown = command<() => Promise<void>>("start_note_shown");
export const GetAppState = command<() => Promise<T.AppState>>("get_app_state");
export const GetSettingsState = command<() => Promise<T.SettingsState>>("get_settings_state");
export const SaveSettings = command<(values: Record<string, string>) => Promise<T.SettingsState>>("save_settings", "values");
export const GetFleetState = command<() => Promise<T.FleetState>>("get_fleet_state");
export const AddFleetDevice = command<(values: Record<string, string>) => Promise<T.FleetState>>("add_fleet_device", "values");
export const RemoveFleetDevice = command<(id: number) => Promise<T.FleetState>>("remove_fleet_device", "id");
// A lead's commands to the CashPilot Docker workers that report to it.
export const DeployToWorker = command<(slug: string, req: T.WorkerDeployRequest) => Promise<T.WorkerDeployResult>>("deploy_to_worker", "slug", "req");
export const CommandWorkerCopy = command<(workerId: number, slug: string, command: string, instance: number, named: number[]) => Promise<string>>("command_worker_copy", "workerId", "slug", "command", "instance", "named");
export const CompleteOnboarding = command<() => Promise<void>>("complete_onboarding");
export const InstallBackgroundHelper = command<() => Promise<void>>("install_background_helper");
export const RemoveBackgroundHelper = command<() => Promise<void>>("remove_background_helper");
export const BackgroundHelperStatus = command<() => Promise<T.BackgroundStatus>>("background_helper_status");
// The Secure VM. Install and Undo show macOS's
// administrator prompt; progress arrives as "securevm:progress" events.
export const SecureVMStatus = command<() => Promise<T.SecureVMStatus>>("secure_vm_status");
export const SecureVMInstall = command<() => Promise<void>>("secure_vm_install");
// Windows: the open-file dialog for the Windows ISO ("" when cancelled), then
// the ISO, edition and product key a first install uses.
export const SecureVMPickISO = command<() => Promise<string>>("secure_vm_pick_iso");
export const SecureVMSetMedia = command<(iso: string, edition: "home" | "pro", key: string) => Promise<void>>("secure_vm_set_media", "iso", "edition", "key");
export const SecureVMVerify = command<() => Promise<T.SecureVMProof>>("secure_vm_verify");
export const SecureVMUndo = command<() => Promise<T.SecureVMRemoveResult>>("secure_vm_undo");
export const SecureVMPlace = command<(slug: string, where: "host" | "vm") => Promise<void>>("secure_vm_place", "slug", "where");
// Linux: the earners Undo deletes and what it keeps, before it runs.
export const SecureVMUndoPlan = command<() => Promise<T.SecureVMUndoPlan>>("secure_vm_undo_plan");
export const SecureVMOpenScreen = command<(slug: string) => Promise<void>>("secure_vm_open_screen", "slug");
export const SecureVMStart = command<() => Promise<void>>("secure_vm_start");
export const SecureVMStop = command<() => Promise<void>>("secure_vm_stop");
// Reads this PC afresh (Windows only; elsewhere facts.supported is false).
export const HostCheck = command<() => Promise<T.HostCheckResult>>("host_check");
// Checks the local Docker Desktop pipes without reading the full checklist.
export const DockerDesktopEngineReady = command<() => Promise<boolean>>("docker_desktop_engine_ready");
// The Docker checklist's actions (Windows only; elsewhere they fail).
export const StartDockerDesktop = command<() => Promise<void>>("start_docker_desktop");
export const OpenWindowsUpdate = command<() => Promise<void>>("open_windows_update");
// Only from the confirm screen: restarts the PC now, into its BIOS.
export const RestartToFirmware = command<(step: string) => Promise<T.FirmwareRestart>>("restart_to_firmware", "step");
export const SetupResume = command<() => Promise<T.SetupResumeView>>("setup_resume");
// Whether the program was started to go on with the setup. Asking clears it.
export const TakeSetupResume = command<() => Promise<boolean>>("take_setup_resume");
export const CancelSetup = command<() => Promise<void>>("cancel_setup");
// Only from a change's confirm screen: makes the change.
export const RunSetupStep = command<(op: string, webDownload: boolean) => Promise<T.SetupStepResult>>("run_setup_step", "op", "webDownload");
// Only from the restart or sign-out screen, while a setup step waits for it.
export const RestartNow = command<() => Promise<void>>("restart_now");
export const SignOutNow = command<() => Promise<void>>("sign_out_now");
export const SaveCredentials = command<(slug: string, values: Record<string, string>) => Promise<void>>("save_credentials", "slug", "values");
export const GetCredentials = command<(slug: string) => Promise<T.CredentialView>>("get_credentials", "slug");
export const PreflightService = command<(slug: string) => Promise<T.PreflightReport>>("preflight_service", "slug");
// image: null keeps the image the deployment already uses, "" goes back to the
// catalog's, anything else runs that image instead. instances: null keeps the number
// of copies the deployment already runs (1 for a new one).
export const DeployService = command<(slug: string, values: Record<string, string>, image: string | null, instances: number | null) => Promise<T.Deployment>>("deploy_service", "slug", "values", "image", "instances");
// A service routed through a proxy from its first start, and the owner's confirmed
// switch of a routed service back to this machine's own IP.
export const DeployServiceRouted = command<(slug: string, values: Record<string, string>, proxyId: number, acknowledged: string[]) => Promise<T.ProxiedResult>>("deploy_service_routed", "slug", "values", "proxyId", "acknowledged");
// proxyId is the proxy the question named: Rust refuses when the service got another one since.
export const DeployServiceLeavingRoute = command<(slug: string, values: Record<string, string>, image: string | null, instances: number | null, proxyId: number) => Promise<T.Deployment>>("deploy_service_leaving_route", "slug", "values", "image", "instances", "proxyId");
// Whether a deploy of slug makes Windows show its admin prompt, and what for. Reads only.
export const DeployAdminStep = command<(slug: string) => Promise<T.AdminStep>>("deploy_admin_step", "slug");
export const DeployServiceWithAdminApproval = command<(slug: string, values: Record<string, string>, image: string | null, instances: number | null, proxyId: number | null, approval: T.AdminStep) => Promise<T.Deployment>>("deploy_service_with_admin_approval", "slug", "values", "image", "instances", "proxyId", "approval");
// DeployService for a service that keeps its wallet seed in a file (Sia's hostd),
// with the owner's wallet choice.
export const DeployServiceWallet = command<(slug: string, values: Record<string, string>, image: string | null, instances: number | null, choice: T.WalletChoice) => Promise<T.WalletDeployResult>>("deploy_service_wallet", "slug", "values", "image", "instances", "choice");
// Reads the wallet seed phrase back from the node's data volume. Rust checks the
// typed name and limits the tries; every reveal goes into the service's history.
// Not for a wallet that a deploy just made: "" reads it, until WalletWordsWritten.
export const RevealWalletSeed = command<(slug: string, typedName: string) => Promise<string>>("reveal_wallet_seed", "slug", "typedName");
export const WalletWordsWritten = command<(slug: string) => Promise<void>>("wallet_words_written", "slug");
export const StartService = command<(slug: string) => Promise<void>>("start_service", "slug");
export const StopService = command<(slug: string) => Promise<void>>("stop_service", "slug");
// docker or podman: the command line of the runtime slug runs on, for the commands
// the removal texts give. "" when the daemon does not say which.
export const ContainerCLI = command<(slug: string) => Promise<string>>("container_cli", "slug");
export const PlanServiceRemoval = command<(slug: string) => Promise<T.RemovalPlan>>("plan_service_removal", "slug");
export const GetLogs = command<(slug: string, lines: number) => Promise<string>>("get_logs", "slug", "lines");
// Copy n (2 and up) of a service that runs more than once; copy 1 is the service.
export const StopServiceCopy = command<(slug: string, n: number) => Promise<void>>("stop_service_copy", "slug", "n");
export const StartServiceCopy = command<(slug: string, n: number) => Promise<void>>("start_service_copy", "slug", "n");
export const GetCopyLogs = command<(slug: string, n: number, lines: number) => Promise<string>>("get_copy_logs", "slug", "n", "lines");
export const RefreshDeployments = command<() => Promise<T.Deployment[]>>("refresh_deployments");
export const CollectService = command<(slug: string) => Promise<T.EarningsRecord>>("collect_service", "slug");
export const GetEarningsSummary = command<() => Promise<T.EarningsSummary>>("get_earnings_summary");
// Backups of irreplaceable state. ExportStateBackup takes either a passphrase (typed
// twice) or an X25519 public key, and returns the path saved, or "" when dismissed.
export const ConfirmStateBackup = command<(slug: string) => Promise<void>>("confirm_state_backup", "slug");
export const UndoStateBackup = command<(slug: string) => Promise<void>>("undo_state_backup", "slug");
export const ExportStateBackup = command<(slug: string, passphrase: string, passphraseRepeat: string, recipientPublicKey: string) => Promise<string>>("export_state_backup", "slug", "passphrase", "passphraseRepeat", "recipientPublicKey");
// Restore from a backup. ChooseRestoreFile opens the file
// dialog and returns null when it was dismissed. RestoreStateBackup takes the
// preview's token, the passphrase and, for a file this app did not make, the
// service's name typed.
export const ChooseRestoreFile = command<() => Promise<T.RestorePreview | null>>("choose_restore_file");
export const RestoreStateBackup = command<(token: string, passphrase: string, typedName: string) => Promise<T.RestoreResult>>("restore_state_backup", "token", "passphrase", "typedName");
export const UnfinishedRestores = command<() => Promise<T.UnfinishedRestore[] | null>>("unfinished_restores");
export const DiscardPartialRestore = command<(slug: string) => Promise<void>>("discard_partial_restore", "slug");
// container "" is every container (the machine total).
export const GetUsage = command<(days: number, container: string) => Promise<T.UsageView>>("get_usage", "days", "container");
// Activity: what each earner talks to (internal/activity). Off by default.
export const GetActivity = command<(days: number) => Promise<T.ActivityView>>("get_activity", "days");
export const GetActivityDetail = command<(container: string, days: number) => Promise<T.ActivityDetail>>("get_activity_detail", "container", "days");
export const SetActivityEnabled = command<(on: boolean) => Promise<T.ActivityView>>("set_activity_enabled", "on");
export const DeleteActivityData = command<() => Promise<T.ActivityView>>("delete_activity_data");
export const RefreshActivityNetworks = command<() => Promise<T.ActivityView>>("refresh_activity_networks");
// Mutes the "needs fixing" warning of slug until the catalog changes a field the
// check judges.
export const IgnoreDrift = command<(slug: string) => Promise<void>>("ignore_drift", "slug");
// The desktop-app risk disclosure: accept records the
// text version and the date for one manual-only app, revoke deletes it. Both return
// every consent now recorded.
export const AcceptSessionRisk = command<(slug: string, textVersion: string) => Promise<Record<string, T.SessionConsent>>>("accept_session_risk", "slug", "textVersion");
export const RevokeSessionRisk = command<(slug: string) => Promise<Record<string, T.SessionConsent>>>("revoke_session_risk", "slug");
// The payout ledger: cash-outs the user records by hand. currency "" is the
// service's balance unit; date "" is today, otherwise YYYY-MM-DD.
export const ListPayouts = command<(slug: string) => Promise<T.Payout[]>>("list_payouts", "slug");
export const RecordPayout = command<(slug: string, amount: number, currency: string, method: string, date: string) => Promise<T.Payout>>("record_payout", "slug", "amount", "currency", "method", "date");
export const RemovePayout = command<(id: number) => Promise<void>>("remove_payout", "id");
export const ExportIncomeCSV = command<(start: string, end: string, currency: string) => Promise<string>>("export_income_csv", "start", "end", "currency");
// Services the user adds from an image reference. slug "" creates one. A secret's
// value never comes back: a blank secret on save keeps the stored one.
export const ListCustomServices = command<() => Promise<T.CustomServiceView[]>>("list_custom_services");
export const SaveCustomService = command<(slug: string, definition: T.CustomDefinition) => Promise<T.CustomServiceView>>("save_custom_service", "slug", "definition");
export const DeleteCustomService = command<(slug: string) => Promise<void>>("delete_custom_service", "slug");
// Proxies and the copies that run through them (docs/proxies.md). id 0 creates a
// proxy. A secret never comes back; a blank one on save keeps the stored value and
// clear_<field> = "true" drops it.
export const GetProxiesState = command<() => Promise<T.ProxiesState>>("get_proxies_state");
export const SaveProxy = command<(id: number, values: Record<string, string>) => Promise<T.ProxyView>>("save_proxy", "id", "values");
export const DeleteProxy = command<(id: number) => Promise<void>>("delete_proxy", "id");
// A pasted list of proxies. Check adds nothing; Add
// reads the same text again and adds every ready line, or none. values carry
// default_kind, name_prefix, cap_gb, cap_threshold_pct, reset_day and rotating.
export const CheckProxyList = command<(text: string, values: Record<string, string>) => Promise<T.ProxyImportResult>>("check_proxy_list", "text", "values");
export const AddProxyList = command<(text: string, values: Record<string, string>) => Promise<T.ProxyImportResult>>("add_proxy_list", "text", "values");
export const TestProxy = command<(id: number) => Promise<T.ProxyTestResult>>("test_proxy", "id");
export const DeployProxiedCopy = command<(slug: string, id: number, acknowledged: string[]) => Promise<T.ProxiedResult>>("deploy_proxied_copy", "slug", "id", "acknowledged");
export const StopProxiedCopy = command<(slug: string, id: number) => Promise<void>>("stop_proxied_copy", "slug", "id");
export const StartProxiedCopy = command<(slug: string, id: number) => Promise<void>>("start_proxied_copy", "slug", "id");
export const RemoveProxiedCopy = command<(slug: string, id: number) => Promise<void>>("remove_proxied_copy", "slug", "id");
export const ResetProxyUsage = command<(id: number) => Promise<string[]>>("reset_proxy_usage", "id");
// Turns LAN isolation on for an upgraded install: applies the fence, then
// redeploys each running earner onto the fenced network.
export const EnableIsolation = command<() => Promise<T.IsolationResult>>("enable_isolation");
// Bring logins over from money4band, CashFactory or InternetIncome. Preview is the
// dry run (a secret is only ever "set"); Apply parses the same files again and
// saves the ticked, ready services, never over a value already set here.
export const PreviewImport = command<(req: T.ImportRequest) => Promise<T.ImportPreview>>("preview_import", "req");
export const ApplyImport = command<(req: T.ImportApplyRequest) => Promise<T.ImportResult>>("apply_import", "req");
export const ReminderAction = command<(slug: string, rule: string, action: string, occurrence: string, days: number) => Promise<T.RemindersView>>("reminder_action", "slug", "rule", "action", "occurrence", "days");
// App image updates. apps maps a slug to its own
// choice; "" follows the choice for every app.
export const GetImageUpdates = command<() => Promise<T.ImageUpdatesView>>("get_image_updates");
export const SaveImageUpdates = command<(mode: string, hour: number, apps: Record<string, string>) => Promise<T.ImageUpdateSettings>>("save_image_updates", "mode", "hour", "apps");
export const RunImageUpdates = command<() => Promise<void>>("run_image_updates");
// Closes the newer-release note until the next release.
export const DismissReleaseNotice = command<(version: string) => Promise<void>>("dismiss_release_notice", "version");
// Test login: asks the provider once, saves nothing.
export const TestServiceCredentials = command<(slug: string, values: Record<string, string>) => Promise<T.CredentialCheckResult>>("test_service_credentials", "slug", "values");
// The removal, and the volumes that are still on this computer after it.
export const RemoveServiceReport = command<(slug: string, deleteData: boolean, allowCritical: boolean, confirmed: string, checkVolumes: string[], hasPlan: boolean) => Promise<T.RemovalResult>>("remove_service_report", "slug", "deleteData", "allowCritical", "confirmed", "checkVolumes", "hasPlan");
export const ExportCompose = command<(slugs: string[], arch: string) => Promise<string>>("export_compose", "slugs", "arch");
// The language: webview is the window's own list, used when neither a saved choice nor the OS decides.
export const GetLanguageState = command<(webview: string[]) => Promise<T.LanguageState>>("get_language_state", "webview");
export const SetLanguage = command<(code: string, webview: string[]) => Promise<T.LanguageState>>("set_language", "code", "webview");
// How this computer runs: alone, or joined to a CashPilot server.
export const GetModeState = command<() => Promise<T.ModeState>>("get_mode_state");
export const StartAsLead = command<() => Promise<void>>("start_as_lead");
export const SwitchToLead = command<() => Promise<T.LeaveResult>>("switch_to_lead");
export const JoinCashPilot = command<(req: T.JoinRequest) => Promise<T.JoinResult>>("join_cash_pilot", "req");
export const SetServerCommands = command<(on: boolean) => Promise<T.ServerCommandsState>>("set_server_commands", "on");
export const AllowServerCommandsThroughFirewall = command<() => Promise<T.ServerCommandsState>>("allow_server_commands_through_firewall");
export const RetryServerCommandsFirewallRemoval = command<() => Promise<void>>("retry_server_commands_firewall_removal");
export const SecureVMRemoveHostCopies = command<() => Promise<string[]>>("secure_vm_remove_host_copies");

// What the window cannot do itself: read the version, open a page, copy a saved key.
export const GetDesktopInfo = command<() => Promise<T.DesktopInfo>>("desktop_info");
// Rust opens the address, and only one it knows. mayOpen above refuses the rest first.
export const OpenLink = command<(url: string) => Promise<void>>("open_link", "url");
// The CashPilot server this computer reports to. Rust reads the saved address itself, so
// the window cannot send it another one.
export const OpenMyServer = command<() => Promise<void>>("open_my_server");
// Rust copies the saved value. The window never gets it.
export const CopySecret = command<(name: T.SecretName) => Promise<T.Copied>>("copy_secret", "name");
