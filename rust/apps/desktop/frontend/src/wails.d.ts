// The shapes of the answers Rust sends the window.

/** What desktop_info says about this program. */
export interface DesktopInfo {
  name: string;
  version: string;
  setupAvailable: boolean;
}

/** The saved values Rust copies to the clipboard on a click (CopySecret in bridge/app.ts). */
export type SecretName = "fleet-key" | "fleet-worker-snippet" | "fleet-mobile-snippet";

/** "copied-not-marked": this system cannot keep the copy out of a clipboard history. */
export type Copied = "copied" | "copied-not-marked";

export interface ImageUpdateSettings {
  mode: string;
  hour: number;
  services?: Record<string, string> | null;
  // The one-click offer to turn updates on, on an upgraded install.
  offer?: boolean;
  // YYYY-MM-DD of the last daily run.
  lastRun?: string;
}

export interface ImageUpdateRow {
  id: number;
  at: string;
  slug: string;
  name: string;
  result: string;
  oldImage: string;
  newImage: string;
  oldDigest: string;
  newDigest: string;
  detail: string;
  cleared: boolean;
}

export interface ImageUpdatesView {
  settings: ImageUpdateSettings;
  settleSeconds: number;
  apps: { slug: string; name: string }[] | null;
  history: ImageUpdateRow[] | null;
  running: boolean;
}

export interface ProxyCapView {
  enabled: boolean;
  capBytes: number;
  thresholdPct: number;
  // 0 when the cap is reset by hand.
  resetDay: number;
  usedBytes: number;
  periodStart: string;
  cappedAt: string;
  capReason: string;
}

export interface ProxyCopyView {
  slug: string;
  name: string;
  status: string;
  tunnelStatus: string;
  exitIp: string;
  exitCountry: string;
  stoppedByCap: boolean;
  // Its tunnel's watchdog stopped it; only the owner's Start runs it again.
  tripped?: boolean;
  // The ticks it was added with that lower its isolation, for the badge.
  reduced?: string[] | null;
  // The local lists' verdict on exitIp (internal/ipquality); null when unknown.
  exitScore?: IPScore | null;
}

// internal/ipscore Score: one egress address's IP checks score, the server's
// ip_score object in camelCase. A null flag is "not checked".
export interface IPScore {
  ip: string;
  verdict: "good" | "fair" | "poor" | "unknown" | string;
  score: number | null;
  ipType: "residential" | "hosting" | "unknown" | string;
  flags: { hosting: boolean | null; vpn: boolean | null; proxy: boolean | null; tor: boolean | null; abuse: boolean | null };
  asn: { number: number; name: string; country: string } | null;
  reasons: string[];
  mode: "off" | "local" | string;
  state: "local_only" | "off" | "not_public" | string;
}

// Settings > IP checks (IPChecksView).
export interface IPChecksView {
  mode: "off" | "local" | string;
  lists: { id: string; source: string; present: boolean; rows: number | null; ageSeconds: number | null }[];
  networks: { present: boolean; ageSeconds: number | null; rows: number | null };
}

export interface ProxyView {
  id: number;
  name: string;
  kind: string;
  host: string;
  port: number;
  exitNode: string;
  loginServer: string;
  rotating: boolean;
  // Which secrets are stored; their values never reach the frontend.
  secrets: Record<string, boolean>;
  cap: ProxyCapView;
  lastExitIp: string;
  lastCountry: string;
  lastCheckedAt: string;
  lastTest: { ok: boolean; at: string; error: string; started?: string } | null;
  copies: ProxyCopyView[];
  // The local lists' verdict on lastExitIp (internal/ipquality); null when unknown.
  lastExitScore?: IPScore | null;
}

export interface ProxyCandidate {
  slug: string;
  name: string;
  // Why it cannot run behind a proxy, "" when it can.
  refusal: string;
  // The ticks a copy needs (proxies.Acknowledgements), one checkbox each.
  needs?: string[] | null;
  // It needs UDP, so only a Tailscale exit node can carry it.
  udp?: boolean;
}

export interface ProxiesState {
  proxies: ProxyView[];
  candidates: ProxyCandidate[];
  tunnelImage: string;
  tunnelImageError: string;
}

// One pasted line as the preview shows it. A user or a password never comes back,
// only whether each is there.
export interface ProxyImportLine {
  line: number;
  ok: boolean;
  kind: string;
  host: string;
  port: number;
  hasUser: boolean;
  hasPassword: boolean;
  // Why the line is refused, "" when it is not.
  error: string;
  // The earlier line, or the stored proxy, with the same exit; 0 for none.
  duplicateOfLine: number;
  duplicateOfProxy: number;
}

export interface ProxyImportResult {
  lines: ProxyImportLine[];
  added: { line: number; id: number }[];
  counts: { ok: number; duplicate: number; error: number; added: number };
}

export interface ProxiedResult {
  exitIp: string;
  country: string;
  warning: string;
}

export interface ProxyTestResult {
  exitIp: string;
  country: string;
  ms: number;
}

// FenceStatus mirrors runtime.FenceStatus: whether container earners are fenced off
// the LAN, this computer, a tailnet and cloud metadata.
export interface FenceStatus {
  // off, on, legacy or unsupported (Podman); "" while Docker cannot be reached.
  mode: string;
  // What Settings ask for: auto, on or off.
  setting: string;
  // applied, reduced (masquerade only), failed, unsupported or n/a.
  state: string;
  backend: string;
  error: string;
  // Running earners that can reach the LAN; a redeploy moves them.
  outside: string[] | null;
  // Running earners behind the fence: on the fenced network and no other. Set only
  // while the mode is on.
  inside: string[] | null;
  // Stopped earners outside the fence, left alone until their next deploy.
  outsideStopped: string[] | null;
  // Fence-gated earners that are down and that CashPilot starts itself once the
  // fence is confirmed. One the user stopped is not listed.
  waiting: string[] | null;
}

// SecureVMStatus mirrors securevm.Status, the shape both Secure VM engines report.
export type SecureVMTri = "yes" | "no" | "unknown";
export interface SecureVMProofStep {
  id: string;
  kind: "red" | "green" | "check" | string;
  outcome: string;
  detail: string;
}
export interface SecureVMProof {
  at: string;
  green: boolean;
  steps: SecureVMProofStep[] | null;
  why: string;
}
export interface SecureVMApp {
  slug: string;
  name: string;
  placement: "host" | "vm" | "";
  canVm: boolean;
  locked: string;
  installed: SecureVMTri;
  running: SecureVMTri;
  signedIn: SecureVMTri;
  detail: string;
  note: string;
  layers: string[] | null;
  // Linux: Desktop's record of a placement: "deploying", "placed",
  // "removing", or "" when there is none.
  record?: string;
}
// Linux: an earner whose terms do not mention virtual machines, with the
// clause that covers our setup and the page it is on.
export interface SecureVMTerms {
  slug: string;
  quote: string;
  url: string;
}
// Linux: what Undo will delete and keep, read before it runs.
export interface SecureVMUndoPlan {
  earners: string[] | null;
  earnersUnread: boolean;
  kept: string[] | null;
}
export interface SecureVMStatus {
  platform: string;
  available: boolean;
  unavailable: string;
  installed: boolean;
  updateNeeded: boolean;
  unfinished: boolean;
  leftovers?: boolean;
  // Windows, before a first install: the ISO, edition and key are still to pick.
  mediaEditable?: boolean;
  needsMedia?: boolean;
  network: "connected" | "disconnected" | "off" | "absent" | "unknown" | string;
  fence: "held" | "cut" | "reprove-needed" | "unproven" | string;
  reason: string;
  changes: string[] | null;
  provedAt: string;
  proving: boolean;
  // Packets the fence dropped since blockedSince; null is unknown.
  blocked: number | null;
  blockedSince: string;
  busy: string;
  step: string;
  fraction: number;
  lastError: string;
  startError: string;
  guestLimit: boolean;
  freeDisk: number;
  lowDisk: boolean;
  cost: { memoryGb: number; cores: number; diskGb: number; downloadGb: number };
  proof: SecureVMProof | null;
  apps: SecureVMApp[] | null;
  terms?: SecureVMTerms[];
  // Linux: the VM has no screen, so no "Show its screen", no Sign in and no
  // signed-in state. macOS and Windows leave it false.
  noScreen: boolean;
  // A command the user runs as administrator, shown with Copy: the first
  // install on Linux, or the sudo line when no password prompt could open.
  adminCommand: string;
  // Linux, before the first install: Install found copies CashPilot made of
  // the earners the VM runs, and the page offers to remove them.
  removeHostCopies?: boolean;
  // One more line under reason, in Desktop's own words.
  hint?: string;
  // Linux: the guard's own English text behind reason, shown as written and
  // marked as its words. Empty when reason is Desktop's own.
  guardWords?: string;
  // Linux: when the guard last checked, in Desktop's words.
  checked?: string;
  // Linux: the guard's last cuts, newest first; each reason is its words.
  cuts?: { at: string; reason: string }[] | null;
  // Linux: Network's three facts, each on its own line.
  netChecks?: { id: string; state: SecureVMTri; detail: string }[] | null;
  // What an Undo removed, kept and left when its result came after Undo
  // returned (Linux: the user ran the printed sudo line); null when none.
  removal?: SecureVMRemoveResult | null;
}
export interface SecureVMRemoveResult {
  removed: string[] | null;
  kept: string[] | null;
  left: string[] | null;
}

export interface IsolationResult {
  status: FenceStatus;
  moved: string[] | null;
  failed: Record<string, string> | null;
}

export interface ImportFile {
  name: string;
  content: string;
}

export interface ImportRequest {
  source: string;
  files: ImportFile[];
}

export interface ImportApplyRequest extends ImportRequest {
  slugs: string[];
  extra: Record<string, Record<string, string>>;
}

export type ImportFieldState = "imported" | "missing" | "retype" | "placeholder" | "invalid";
export type ImportRowState = "ready" | "missing_fields" | "invalid" | "unusable" | "not_deployable";

export interface ImportField {
  key: string;
  label: string;
  secret: boolean;
  required: boolean;
  state: ImportFieldState;
  pattern: string;
  // Never set for a secret field.
  value?: string;
}

export interface ImportRow {
  slug: string;
  name: string;
  app: string;
  selected: boolean;
  offInSource: boolean;
  state: ImportRowState;
  reason: string;
  fields: ImportField[];
  existing: { configured: boolean; deployed: boolean };
}

export interface ImportPreview {
  source: string;
  sourceName: string;
  rows: ImportRow[];
  notImported: { key: string; reason: string }[];
  notices: string[];
}

export interface ImportResult {
  saved: string[];
  kept: Record<string, string[]>;
}

export interface CustomEnv {
  key: string;
  value: string;
  secret: boolean;
}

export interface CustomDefinition {
  name: string;
  image: string;
  env: CustomEnv[];
  command: string;
  dataPath: string;
  memLimit: string;
}

export interface CustomEnvView extends CustomEnv {
  // Whether a value is stored; a secret's value is always "" here.
  isSet: boolean;
}

export interface CustomServiceView {
  slug: string;
  name: string;
  image: string;
  env: CustomEnvView[];
  command: string;
  dataPath: string;
  memLimit: string;
  // The named volume the data path is kept in, "" with no data path.
  volume: string;
  warnings: string[];
}

export interface AppState {
  config: AppConfig;
  runtime: RuntimeStatus;
  services: Service[];
  deployments: Deployment[] | null;
  // Slugs of deployed services whose running image no longer matches the catalog
  // (provider changed/re-pinned it): deployed but likely earning nothing.
  outdatedServices: string[] | null;
  health: Record<string, HealthScore> | null;
  // The separate "is it actually earning?" verdict per deployed slug. `health`
  // above is the container's reputation, which scores a service that has earned
  // nothing for a month at full marks. A slug missing from this map has no
  // verdict -- which is not the same claim as a verdict of "fine".
  producerStates: Record<string, ProducerReport> | null;
  // The services this computer uses (Rust servicesInUse), the one decision every
  // renderer reads: a referral provider shows its signup only before use and its
  // account links only after. Missing (no read) is unknown: no provider link.
  inUse?: string[] | null;
  inUseUnknown?: string[] | null;
  inUseAllUnknown?: boolean | null;
  // Services that are here and that the catalog does not offer any more. They are not in
  // `services`. discontinued: the provider ended it (render/not_offered.ts).
  notOffered?: { slug: string; name: string; status: string; discontinued: boolean }[] | null;
  earnings: EarningsRecord[] | null;
  guides: InstallGuide[];
  notifications: NotificationItem[];
  currencies: string[];
  summary: EarningsSummary;
  serviceDetails: Record<string, string> | null;
  // The paired server's ACCOUNT-LEVEL figures for the platforms this machine
  // runs. null means show the local numbers alone: not paired, or paired but the
  // server has not reported yet -- and it is what a machine returns to after
  // unlinking, because its own rows were copied upstream, never moved.
  fleet: FleetView | null;
  // The link to the CashPilot server while this computer is joined; null when it
  // runs everything here.
  pairing?: PairingStatus | null;
  // While joined: whether that server can start and stop services here (Rust
  // ServerCommandsState); null when this computer runs everything here.
  serverCommands?: ServerCommandsState | null;
  // This machine's hostname, so a {hostname}-defaulted deploy field renders the real
  // value the deploy path will substitute rather than the literal "{hostname}".
  hostname: string;
  // Per slug, the credential inputs the earnings collector needs that the container's
  // docker.env does not already ask for. The backend owns this list (internal/collectors)
  // so a web-catalog rename of a service's env keys cannot leave the wizard with no
  // field for the credentials its collector reads.
  collectorFields: Record<string, CollectorField[]> | null;
  // Per slug, how many copies this machine may run and why not more (the deploy
  // form's Instances box). A slug missing here gets no box.
  scaling: Record<string, ScalingLimit> | null;
  // Per slug, copies 2..N of a service that runs more than once. Copy 1 is its
  // entry in deployments.
  copies: Record<string, ServiceCopy[]> | null;
  // Per slug, the device id the last deploy added to the user's account itself.
  addedDevices: Record<string, string> | null;
  // Per slug, the device id the provider did not know yet at deploy time; the app
  // keeps trying to add it to the account for a day.
  retryingDevices: Record<string, string> | null;
  // Deployed services whose catalog marks state irreplaceable, and whether the
  // user has a backup of it (the amber card under Needs attention).
  stateBackups: StateBackupRow[] | null;
  // Per slug, how its running container differs from what a redeploy would build
  // from the current catalog, in plain words. Missing: matches, ignored, or the
  // warnings are off.
  drift: Record<string, string[]> | null;
  // The LAN fence's status; null before the first check.
  isolation: FenceStatus | null;
  route: RouteState | null;
  // The Money waiting panel; null from a backend that predates it.
  reminders?: RemindersView | null;
  // Running copies that carry almost no traffic while the other copies of their
  // service here are busy.
  stalls: StallAlert[] | null;
  // The CashPilot server that raises the stall alerts of this computer's own
  // copies while joined to it; "" while this computer raises them.
  stallsServer?: string;
  // The Docker workers the deploy form's Where box offers; null when this computer
  // sends workers no commands (joined, or not accepting workers).
  workerTargets?: WorkerTarget[] | null;
  // A newer CashPilotClub Desktop release is out; null when there is none to show.
  releaseNotice?: ReleaseNotice | null;
  // The services whose deploy form has a Test login button.
  credentialChecks?: string[] | null;
  // The services whose balance the backend can read, and so may offer Collect; empty
  // while joined (the server reads them), null from an older backend.
  balanceReaders?: string[] | null;
  // The parts of this answer, and of the app, that this version does not fill
  // (render/not_ready.ts). Their values here are empty and mean nothing.
  notReady?: string[] | null;
}

// ReleaseNotice mirrors Rust's ReleaseNotice.
export interface ReleaseNotice {
  version: string;
  url: string;
}

// CredentialCheckResult mirrors Rust's CheckResult.
export interface CredentialCheckResult {
  outcome: string;
  retryAfter?: number;
}

// WorkerTarget mirrors Rust's WorkerTarget.
export interface WorkerTarget {
  id: number;
  name: string;
  online: boolean;
  // Why this worker cannot take commands now; "" when it can.
  reason: string;
  services: string[] | null;
}

// WorkerDeployRequest mirrors Rust's WorkerDeployRequest.
export interface WorkerDeployRequest {
  workerId: number;
  values: Record<string, string>;
  image: string;
  confirmed: boolean;
  allowSharedIdentity: boolean;
  replaceExisting: boolean;
  // The container a replaceExisting yes was for (WorkerDeployResult.expectedContainer).
  expectedContainer: string;
  // The worker the yes answers (WorkerDeployResult.workerIdentity); a yes counts
  // only for that worker.
  workerIdentity: string;
}

// WorkerDeployResult mirrors Rust's WorkerDeployResult. With ask set nothing was
// deployed: the owner answers message, and a yes sends the deploy again.
export interface CredentialView {
  values: Record<string, string>;
  savedSecrets: Record<string, boolean>;
}

export interface WorkerDeployResult {
  credentialWarning?: string;
  ask: string;
  message: string;
  worker: string;
  containerId: string;
  notes: string[] | null;
  // With ask replace_existing: the container the question is about, "none" or a
  // full Docker ID; absent when the worker cannot name it.
  expectedContainer?: string;
  // The worker the question is about: its client ID and address. With ask
  // worker_changed, another worker now reports under the selected worker's name.
  workerIdentity?: string;
}

// WorkerCopy mirrors store.FleetContainer: one copy a worker's heartbeat listed.
export interface WorkerCopy {
  slug: string;
  status: string;
  instance: number;
  managed: boolean;
}

// WorkerCommandsView mirrors Rust's WorkerCommandsView.
export interface WorkerCommandsView {
  reason: string;
  copies: WorkerCopy[] | null;
}

// RemindersView mirrors Rust's RemindersView.
export interface RemindersView {
  // Joined to a CashPilot server, which owns the reminders: items is empty.
  joined: boolean;
  serverUrl: string;
  // The check failed. Never shown as an all-clear.
  unknown: boolean;
  items: ReminderItem[] | null;
  muted: ReminderMuted[] | null;
}

// ReminderItem mirrors internal/obligations.Item.
export interface ReminderItem {
  slug: string;
  name: string;
  rule: string;
  // "rule" for a catalog rule, "cash-out" for the built-in nudge.
  kind: string;
  // claim, withdraw or keep-active.
  action: string;
  title: string;
  loss: string;
  occurrence: string;
  // d<N>, overdue, recheck, ready or still-ready.
  stage: string;
  // YYYY-MM-DD, "" for a cash-out item.
  due: string;
  daysLeft?: number | null;
  censored: boolean;
  // A fixed-date rule's own date, YYYY-MM-DD; due is the day before it. "" otherwise.
  closes?: string;
  how: string;
  url: string;
  source: string;
  checked: string;
  canDone: boolean;
  canSnooze: boolean;
  balance?: number | null;
  currency?: string;
  balanceUsd?: number | null;
}

export interface ReminderMuted {
  slug: string;
  rule: string;
  name: string;
  title: string;
}

// StallAlert mirrors Rust's StallAlert: one copy that runs but gets almost no work.
// since is the start of its first low hour (Unix seconds); message is the whole
// alert in plain words.
export interface StallAlert {
  slug: string;
  service: string;
  container: string;
  // 0 for a proxied copy, which has proxyId instead.
  copy: number;
  proxyId?: number;
  since: number;
  hours: number;
  message: string;
}

// ScalingLimit mirrors services.ScalingLimit. reason is "" when max is above 1.
export interface RouteProxy {
  id: number;
  name: string;
  exitIp: string;
  country: string;
}

export interface RouteState {
  proxies: RouteProxy[] | null;
  refusals: Record<string, string> | null;
  // Per service that needs any, the ticks a route needs, one checkbox each.
  needs?: Record<string, string[]> | null;
  // Per service that needs UDP: only a Tailscale exit node can carry it.
  udp?: Record<string, boolean> | null;
  recorded: Record<string, number> | null;
  running: Record<string, number> | null;
  // Every service with a proxied copy record on this machine, running or not.
  proxied?: Record<string, boolean> | null;
  proxiedOnly: boolean;
}

export interface ScalingLimit {
  max: number;
  reason: string;
}

// ServiceCopy mirrors runtime.ContainerInfo for one extra copy.
export interface ServiceCopy {
  slug: string;
  containerId: string;
  name: string;
  image: string;
  status: string;
  // What it uses now, null when that is not known.
  cpuPercent: number | null;
  memoryMb: number | null;
  instance: number;
}

// FleetView mirrors Rust's FleetView: what the paired CashPilot server reports
// about the platforms this machine runs.
//
// Every money field is `number | null` because null means UNKNOWN, not zero. A
// platform with no reading has never been collected for -- usually a missing
// collector or credentials nobody entered -- and rendering it as 0.00 reports a
// loss that did not happen.
export interface FleetView {
  serverUrl: string;
  // RFC3339. Shown rather than implying the figure is live: the heartbeat is on
  // a timer, so the number may be an hour old.
  reportedAt: string;
  windowDays: number;
  currency: string;
  platforms: FleetViewPlatform[] | null;
  // null when NOTHING is known. The server sums only what it has readings for.
  totalUsd: number | null;
  // Platforms this machine runs that the server has no figure for at all. These
  // are the reason a total is lower than the user expects, so they are shown.
  withoutReadings: string[] | null;
}

export interface FleetViewPlatform {
  slug: string;
  usd: number | null;
  // More than one worker on the fleet runs this platform, which is exactly when
  // "this machine earned it" stops being true.
  shared: boolean;
}

// MystNode mirrors Rust's mystNode struct: one Mysterium node's per-node
// earnings, flattened from the MystNodes cloud API. The backend marshals an
// array of these to JSON and stashes it in serviceDetails under the "mysterium"
// slug, alongside the flat total-earnings balance. A null amount is not known.
export interface MystNode {
  identity: string;
  name: string;
  localIp: string;
  country: string;
  version: string;
  online: boolean;
  earnings30dMyst: number | null;
  lifetimeMyst: number | null;
  lifetimeSettledMyst: number | null;
  lifetimeUnsettledMyst: number | null;
}

/**
 * One service's earning verdict, from internal/health. `state` is "failing",
 * "idle" or "not-checked"; there is deliberately no "earning" state, because
 * nothing Desktop can see from a container proves that money moved. `reasons` is
 * what the user is shown, and it is filled in for "not-checked" too -- "why don't
 * you know?" is the first question a bare "not checked" provokes.
 */
export interface ProducerReport {
  slug: string;
  state: string;
  reasons: string[] | null;
  /** The runtime keeps starting its first copy again (internal/health Looping). */
  looping?: boolean;
}

export interface HealthScore {
  score: number;
  uptimePercent: number;
  samples: number;
  restarts: number;
  crashes: number;
  stops: number;
}

export interface AccountBalance {
  platform: string;
  accountId: string;
  day: string;
  balance: number;
  currency: string;
  /** A mining pool reading, shown with the pool's precision. */
  pool?: boolean;
}

export interface EarningsSummary {
  accounts?: AccountBalance[];
  displayCurrency: string;
  total: number;
  /**
   * False when `total` is 0 only because nothing could be priced. A total of 0
   * is a real measurement for a user who has earned nothing and a fabrication
   * for a user whose display currency has no rate -- branch on this, never on
   * the number. See render/total.ts.
   */
  totalKnown: boolean;
  today: number;
  month: number;
  todayChange: number;
  monthChange: number;
  breakdown: ServiceEarning[];
  points: PointsBalance[];
  daily: DailyPoint[];
  ratesStale: boolean;
  ratesUpdated: string;
  fiatCurrencies?: string[];
  /**
   * Recorded cash-outs in the display currency, and the balance total plus them.
   * null when unknown (ledger unreadable, no rate, or total unknown), never 0.
   * See allTimeNote in render/total.ts.
   */
  paidOut: number | null;
  earnedAllTime: number | null;
  unpricedPayouts: number;
}

/** A cash-out from the payout ledger. fxRateUsd null: no rate for that day. */
export interface Payout {
  id: number;
  platform: string;
  amount: number;
  currency: string;
  fxRateUsd: number | null;
  method: string;
  paidOn: string;
  createdAt: string;
}

export interface ServiceEarning {
  platform: string;
  name: string;
  balance: number;
  currency: string;
  balanceDisplay: number;
  convertible: boolean;
  error: string;
  cashout: CashoutProgress;
}

export interface CashoutProgress {
  minAmount: number;
  minExclusive?: boolean;
  currency: string;
  percent: number;
  eligible: boolean;
  comparable: boolean;
  method: string;
  dashboardUrl: string;
  notes: string;
}

export interface PointsBalance {
  platform: string;
  name: string;
  balance: number;
  currency: string;
}

export interface DailyPoint {
  day: string;
  amount: number;
}

// One container in the usage graphs' picker: one with a reading in the window.
// noCounters: its traffic is unknown (host network or a native program).
export interface UsageContainer {
  name: string;
  slug: string;
  service: string;
  noCounters: boolean;
}

// The usage graphs (internal/usage.View). hours is the start of every point,
// Unix seconds, oldest first; every series has one value per point, and null is
// "no reading", drawn as a gap, never as 0. A *Partial flag marks a point whose
// total leaves out a container it could not read: a minimum.
export interface UsageView {
  days: number;
  step: number;
  hours: number[];
  containers: UsageContainer[] | null;
  container: string;
  cpuPercent: (number | null)[];
  memoryMb: (number | null)[];
  rxRate: (number | null)[];
  txRate: (number | null)[];
  rxBytes: (number | null)[];
  txBytes: (number | null)[];
  trafficPartial: boolean[];
  cpuPartial: boolean[];
  memoryPartial: boolean[];
}

export interface AppConfig {
  firstRunComplete: boolean;
  displayCurrency: string;
  runtimeProvider: string;
  autoUpdate: boolean;
  hostnamePrefix: string;
  collectIntervalMinutes: number;
  timezone: string;
  fleetBindAddress: string;
  fleetPort: number;
  // Per service slug, the desktop-app risk disclosure the user accepted. Absent: none.
  sessionConsent?: Record<string, SessionConsent> | null;
  // "lead" (Run everything here), "follower" (Join my CashPilot), or absent before
  // the first run chose.
  mode?: string;
}

// The link to the CashPilot server, as the last heartbeat left it (Rust PairingStatus).
export interface PairingStatus {
  serverUrl: string;
  // The join that wrote this pairing; none for one of 1.x, or before the next read.
  revision?: string;
  // RFC3339 of the last accepted heartbeat; "" never.
  lastHeartbeat: string;
  lastAttempt: string;
  // Why the last try failed, in plain words; "" when it worked.
  lastError: string;
  errorCode: string;
}

// What the Settings card "How this computer runs" shows (Rust ModeState).
export interface ModeState {
  // "lead", "follower", or "" before the first run chose.
  mode: string;
  name: string;
  pairing?: PairingStatus | null;
  hubOn: boolean;
  hubDevices: string[] | null;
  firewallCleanup?: string;
}

// The answer to one join (Rust JoinResult). A failed connection has ok false.
export interface JoinRequest {
  block: string;
  url: string;
  key: string;
}

export interface JoinResult {
  ok: boolean;
  code: string;
  message: string;
  serverUrl: string;
  serverHost: string;
  name: string;
  workerId: number;
  hubWasOn: boolean;
  hubDevices: string[] | null;
  serverCommandsOn: boolean;
}

// What to do on the server after leaving it (Rust LeaveResult).
export interface LeaveResult {
  serverUrl: string;
  name: string;
  // Why the firewall rule made for the server's commands is still there; "" when gone.
  firewallError?: string;
}

// The last command the CashPilot server sent this computer (Rust ServerCommand).
export interface ServerCommand {
  at: string;
  action: string;
  slug: string;
  ok: boolean;
  detail: string;
}

// The dashboard card while joined (Rust ServerCommandsState).
export interface ServerCommandsState {
  server: string;
  on: boolean;
  listening: boolean;
  url: string;
  problem: string;
  firewallNeeded: boolean;
  firewallRule: boolean;
  firewallStatus?: string;
  opens: string;
  last: ServerCommand | null;
  // The server's last heartbeat answer did not list the command feature, so the
  // heartbeat reports no URL and the server only sees what runs here.
  serverTooOld?: boolean;
}

export interface SessionConsent {
  textVersion: string;
  // RFC3339, UTC.
  acceptedAt: string;
}

export interface NotificationItem {
  runtime?: boolean;
  level: string;
  title: string;
  message: string;
  // The fixed-date reminder this entry shows (deadlineNotifications).
  reminder?: ReminderItem | null;
}

export interface EnvSetting {
  key: string;
  label: string;
  value: string;
  source: string;
  // A secret has an empty value, and saved says whether one is stored. Without saved,
  // Rust could not find out.
  secret: boolean;
  saved?: boolean;
  readOnly: boolean;
  help: string;
}

export interface CollectorSetting {
  slug: string;
  name: string;
  configured: boolean;
  collector: string;
}

// LanguageState mirrors Rust's LanguageState.
export interface LanguageState {
  /** The saved choice, or "" to follow the system. */
  preference: string;
  /** The locale in use now. */
  active: string;
  /** What the OS (or the webview) asks for, or "" when we ship none of its languages. */
  system: string;
  languages: { code: string; name: string }[];
  /** Active's translations; English fills the rest. Absent for English. */
  messages?: Record<string, string> | null;
}

export interface SettingsState {
  environment: EnvSetting[];
  collectors: CollectorSetting[];
  config: AppConfig;
  ipChecks?: IPChecksView;
}

// BackgroundStatus mirrors Rust's Status returned by
// BackgroundHelperStatus: whether the OS login agent is registered
// (installed) and whether the service manager reports the helper alive
// (running). label is the agent's service identifier. version is the running
// helper's, "" when it is not known; sameVersion is never true for an unknown one.
export interface BackgroundStatus {
  installed: boolean;
  running: boolean;
  label: string;
  /** "" when it is not known, null where it is not read. */
  version: string | null;
  sameVersion: boolean;
}

export interface FleetDevice {
  id: number;
  name: string;
  kind: string;
  endpoint: string;
  os: string;
  arch: string;
  status: string;
  services: string[];
  lastSeen: string;
  createdAt: string;
}

// FleetReach mirrors FleetReach: whether another machine can
// report to this Desktop's fleet API now, and why not.
export interface FleetReach {
  open: boolean;
  // Accept workers (hub mode) is off, so heartbeats are refused.
  hubOff: boolean;
  // The API listens on a loopback address, which only this PC reaches.
  thisPcOnly: boolean;
  // The API did not start (its port was taken, for instance).
  notListening: boolean;
  // The address the API listens on now, "" when it does not.
  listen: string;
  // A saved bind address or port waits for a restart.
  restartPending: boolean;
}

export interface FleetState {
  workers: number;
  mobiles: number;
  online: number;
  services: number;
  devices: FleetDevice[];
  uiUrl: string;
  localApiUrl: string;
  reach: FleetReach;
  // Whether a fleet key is saved. The key itself never comes here.
  apiKeySaved: boolean;
  apiListening: boolean;
  // With KEY_MASK (render/no_secrets.ts) in place of the key.
  workerSnippet: string;
  mobileSnippet: string;
  // Per worker id, its copies and why it takes no commands now.
  workerCommands?: Record<string, WorkerCommandsView> | null;
  // Per device id ("0" is this computer), the LAN miners it reads. Absent for a
  // device that reads none.
  miners?: Record<string, MinerSnapshot> | null;
  // This computer's public address with its IP checks score; null until the
  // fence's egress lookup has found the address.
  thisLine?: IPScore | null;
}

// internal/miners Snapshot and Device, in the heartbeat's own snake_case. A null
// figure is unknown and is drawn blank.
export interface MinerSnapshot {
  read_at: string | null;
  errors: string[] | null;
  devices: MinerDevice[] | null;
}

export interface MinerDevice {
  target: string;
  protocol: string;
  ok: boolean;
  error: string | null;
  read_at: string;
  hashrate_ghs: number | null;
  hashrate_avg_ghs: number | null;
  watts: number | null;
  temp_c: number | null;
  vr_temp_c: number | null;
  best_diff: number | null;
  best_session_diff: number | null;
  uptime_s: number | null;
  model: string | null;
  firmware: string | null;
  pool_url: string | null;
  pool_user: string | null;
}

export interface RuntimeStatus {
  available: boolean;
  // The native runtime is registered AND can run at least one catalog app here.
  nativeAvailable: boolean;
  // The catalog apps the native runtime can run on this machine.
  nativeServices: string[] | null;
  setupTask?: string;
  kind: string;
  // Why Docker is or is not ready: running, not-installed, not-running, unreachable,
  // windows-containers, access-denied, wsl-missing, wsl-outdated,
  // virtualization-off or first-start-pending. message says it in plain words.
  reason: string;
  message: string;
  version: string;
  context: string;
  tools: Record<string, string> | null;
}

// "yes", "no" or "unknown": a probe that failed or timed out leaves "unknown".
export type Tri = "yes" | "no" | "unknown";

// One reading of this Windows PC (internal/winvm). Nothing here is localized text.
export interface HostFacts {
  os: string;
  supported: boolean;
  build: number;
  ubr: number;
  editionId: string;
  arch: string;
  hypervisorPresent: Tri;
  virtualizationFirmware: Tri;
  slat: Tri;
  wslFeature: Tri;
  vmPlatformFeature: Tri;
  wslInstalled: Tri;
  wslVersion: string;
  dockerDesktopInstalled: Tri;
  dockerDesktopRunning: Tri;
  dockerDesktopStarted: Tri;
  dockerService: string;
  userSid: string;
  dockerUsersGroup: Tri;
  dockerUsersListed: Tri;
  dockerUsersToken: Tri;
  restartPending: Tri;
  restartReasons: string[] | null;
  problems: Record<string, string> | null;
  virtualization: Tri;
  hyperVEdition: Tri;
  wsl: "ready" | "missing" | "outdated" | "unknown";
  secureVmHost: { eligible: Tri; reason: string };
  // Server service start type: auto, manual, disabled, absent or unknown.
  lanmanServer: string;
  otherHypervisors: Tri;
  otherHypervisorNames: string[] | null;
  manufacturer: string;
  model: string;
  // LastBootUpTime, RFC 3339 UTC; "" unknown.
  lastBoot: string;
  dockerBackend: "wsl" | "hyperv" | "unknown";
  isVm: Tri;
}

// One row of the Docker checklist.
export type GuideStepState = "done" | "needs-you" | "blocked" | "unknown" | "note";
export interface GuideStepAction {
  // "" none, url, windows-update, start-docker, show-docker, firmware,
  // elevated (an admin change, after its confirm screen) or run (a change made
  // as the user, after its confirm screen). url is also the download page of
  // the Docker install.
  kind: string;
  label: string;
  url?: string;
  op?: string;
  manual?: string;
}
export interface GuideStep {
  id: string;
  title: string;
  state: GuideStepState;
  text: string;
  blockedBy?: string;
  action: GuideStepAction;
  help?: string;
  helpUrl?: string;
}

export interface HostCheckResult {
  facts: HostFacts;
  runtime: RuntimeStatus;
  runtimeNotice: NotificationItem | null;
  // The Docker checklist; null outside Windows.
  steps: GuideStep[] | null;
  // This reading ended the guided setup: this PC's own Docker Desktop runs
  // Linux containers.
  setupFinished: boolean;
}

export interface FirmwareRestart {
  started: boolean;
  reopens: boolean;
}

// The start of the program. detail is a text for the user, in their language or in English.
export interface TakeoverStatus {
  state: "pending" | "done" | "refused" | "failed";
  reason: string;
  detail: string;
}

// Whether the app opens on the checklist after a restart (internal/setupresume).
export interface SetupResumeView {
  active: boolean;
  flow: string;
  step: string;
  restarted: "yes" | "no" | "unknown" | "";
  exeMoved: boolean;
  attempts: number;
  fromRunOnce: boolean;
  // What the step waits for: a restart, or a sign-out and back in.
  finish?: "restart" | "signout" | "";
  // The sign-out a step waited for happened: RunOnce opened the app, or this
  // session's token already carries docker-users.
  signedIn?: boolean;
}

// A change the user needs to approve before deployment.
export interface AdminStep {
  needed: boolean;
  // "firewall-rule", "mystnodes-volume" or "mystnodes-offline" when needed.
  kind?: string;
  volumeId?: string;
  ruleName?: string;
  replaceRule?: boolean;
  program?: string;
  networks?: string[];
  removeRuleName?: string;
}

// How a change of the checklist ended.
export interface SetupStepResult {
  step: string;
  op: string;
  state: "done" | "restart" | "signout" | "failed" | "timeout" | "cancelled" | "policy" | "fallback" | "note";
  text: string;
  code?: string;
  // "web-download": a WSL change may work through a direct download.
  retry?: string;
  url?: string;
  reopens: boolean;
}

export interface InstallGuide {
  id: string;
  name: string;
  description: string;
  platforms: string[];
  url: string;
  commands: string[] | null;
  notes: string[] | null;
}

// One service of the catalog, as Rust sends it (desktop-services/src/catalog_view.rs). A test
// there compares the fields: Rust sends every field below, and nothing else.
export interface Service {
  // Not sent yet: the settings of a service that runs without Docker.
  native?: { env?: EnvVar[] };
  name: string;
  slug: string;
  category: string;
  status: string;
  website: string;
  // The provider's support page, offered when it has disabled the account. "" when none.
  supportUrl: string;
  description: string;
  shortDescription: string;
  referral: {
    signupUrl: string;
    code: string;
    // The code to type by hand where the signup does not read it from the link
    // (Dawn's extension). "" or absent when the link carries it.
    codeEntry?: string;
    bonus: { referee: string };
    // false: the provider has no account to sign up for, so the link is labelled
    // Visit. null or absent: an account is needed.
    account?: boolean | null;
  };
  docker: DockerConfig;
  requirements: {
    residentialIp: boolean;
    vpsIp: boolean;
    // null means nobody has documented a per-IP limit, which is not the same as 0
    // ("the provider imposes none"). Rendering null as 0 would tell the user a second
    // instance is allowed when nobody has checked.
    devicesPerIp: number | null;
    containerProhibited: boolean;
    gpu: boolean;
  };
  payment: {
    methods: string[];
    minimumPayout: string;
    currency: string;
    frequency: string;
  };
  cashout: {
    dashboardUrl: string;
    // null: no minimum is documented. That is not 0, "no minimum".
    minAmount: number | null;
    minAfterFirst?: number;
    minExclusive?: boolean;
    currency: string;
    preferPayoutCurrency?: boolean;
    notes: string;
  };
  platforms: string[];
  collector: { type: string; credentialHint: string; accrual?: string };
  payout: { model: string };
  disclosure: {
    sells: string;
    thirdPartyTraffic: string;
    dataCollected: string;
    ispRisk: string;
    accountRules: string;
  };
  // A miner's own fee (services/_schema.yml mining:), shown before deploy. Null for
  // anything that is not a miner. devFeePercent null means the catalog states no
  // usable fee, which is never 0%. devFeeSource is "" unless it is https://.
  mining?: { devFeePercent: number | null; devFeeSource: string; poolFeeNote: string } | null;
  // Set for providers that pay a device only once its id is added to the account.
  deviceLink: { idEnv: string; url: string; steps: string } | null;
  // A recurring reward the user must act to collect (services/_schema.yml
  // daily_reward:), checked in Rust. Absent or null when nobody checked or the block
  // was refused; exists false when the provider has none. The terms verdict for
  // auto-claim never comes here: Desktop never claims.
  dailyReward?: DailyReward | null;
  // The provider's grade, computed in Rust from services/_ratings.yml. Null for a
  // service the user added, which nobody has reviewed.
  ratingResult?: RatingResult | null;
  manualOnly: boolean;
  // Whether the service can run on this computer. "unknown" is never shown as "yes".
  // builds are processors (amd64, arm64 or arm), and for a manualOnly service the systems
  // of its own app (windows, macos, linux, android or ios). arch is "" when not known.
  thisComputer: { build: "yes" | "no" | "unknown"; arch: string; builds: string[] };
  // A service the user added from an image reference, not a reviewed catalog entry. Only
  // such a service has it.
  custom?: boolean;
}

// DailyReward, without its auto_claim verdict.
export interface DailyReward {
  exists: boolean;
  what?: string;
  how?: string;
  // day and month start at 00:00 UTC; rolling comes back `hours` after the last claim.
  window?: "day" | "month" | "rolling";
  hours?: number;
  claim?: "dashboard" | "app" | "extension";
  // https on the provider's own domain; absent when claimed in an app or extension.
  url?: string;
  // The registrable domain url shares with the provider's own links (Rust reads
  // the public-suffix list). The claim button is offered only under it.
  site?: string;
}

export interface RatingItem {
  text: string;
  source: string;
  checkedOn: string;
}

// RatingResult. rated false means "Not rated yet": no
// grade, and nothing else below is meaningful.
export interface RatingResult {
  rated: boolean;
  grade: string;
  score: number;
  max: number;
  caps: { reason: string }[] | null;
  unknownCount: number;
  thinEvidence: boolean;
  pros: RatingItem[] | null;
  topCons: RatingItem[] | null;
}

export interface DockerConfig {
  image: string;
  /** false when a third party maintains the image; absent means official. */
  official?: boolean;
  env: EnvVar[];
  volumes: string[] | null;
}

// CollectorField is one credential input the earnings collector needs that the
// container's docker.env does not already ask for. Mirrors collectors.Field.
export interface CollectorField {
  key: string;
  label: string;
  description: string;
  secret?: boolean;
  required?: boolean;
  /** A regular expression the whole value must match (catalog docker.env pattern). */
  pattern?: string;
}

export interface EnvVar {
  key: string;
  label: string;
  required: boolean;
  secret: boolean;
  description: string;
  default: string;
  pattern?: string;
  /**
   * Set when the value is a wallet seed phrase that lives in a file in the service's
   * own volume (catalog.SeedFile): never a form field, never stored, never sent.
   */
  seedFile?: SeedFile;
}

export interface SeedFile {
  path: string;
  key: string;
  words: number;
  generate: string[];
  phrasePattern: string;
  addressPattern: string;
}

// The deploy form's wallet choice (WalletChoice).
export interface WalletChoice {
  mode: "generate" | "import" | "keep";
  phrase: string;
}

// What the deploy did with the wallet. newWallet: "made" says that nobody has its words
// yet, "unknown" that it may be so. The words are in no answer but RevealWalletSeed.
export interface WalletOutcome {
  created: boolean;
  migrated: boolean;
  address: string;
  newWallet: "no" | "made" | "unknown";
}

export interface WalletDeployResult {
  /** Null when the deploy failed: see error. */
  deployment: Deployment | null;
  wallet: WalletOutcome | null;
  /** A deploy can fail and still leave another wallet. "" when everything worked. */
  error: string;
}

// PreflightFinding is one thing that could stop a service earning on this machine,
// in the words the user reads. Mirrors preflight.Finding.
export interface PreflightFinding {
  verdict: string;
  message: string;
}

// PreflightReport is what CashPilot knows before a deploy runs. blocking is false
// unless the service cannot run here at all (a Docker app with no Docker engine);
// otherwise the report informs the decision, it never takes it. notChecked names what
// nobody looked at, so a clean report is not mistaken for a guarantee. Mirrors
// preflight.Report.
export interface PreflightReport {
  slug: string;
  name: string;
  verdict: string;
  summary: string;
  findings: PreflightFinding[] | null;
  notChecked: string[] | null;
  machineArch: string;
  blocking: boolean;
}

export interface Deployment {
  slug: string;
  containerId: string;
  name: string;
  image: string;
  status: string;
  runtime: string;
  // What it uses now, null when that is not known.
  cpuPercent: number | null;
  memoryMb: number | null;
  // The image the user chose instead of the catalog's; "" when it follows the catalog.
  customImage: string;
  // How many copies of the service this machine runs; this entry is the first.
  instances: number;
  // The public address of the wallet a seed-file service keeps (Sia), "" when none.
  walletAddress?: string;
}

export interface EarningsRecord {
  platform: string;
  balance: number;
  currency: string;
  error?: string;
  // "auth": the credentials or address were rejected.
  // "unread": the login worked but no node could be read, so the credentials are fine.
  // "earlier_version": an earlier version could not read it, and this one has not tried yet.
  // "shape": the provider refused or changed in a way new credentials cannot fix.
  errorKind?: string;
  createdAt: string;
}

export interface ManagedRuntimePlan {
  summary: string;
  phases: string[];
  risks: string[];
  providers: string[];
}

// DataMount is one place a deployed service keeps data on this machine.
export interface DataMount {
  target: string;
  source: string;
  // Named Docker volumes are the only kind removal can delete; a bind mount is a
  // folder the user owns and is always left alone.
  volume: boolean;
  critical: boolean;
  holds: string;
  // Has the name of an unnamed volume: deleting the data may delete it or may leave
  // it (another container may still use it), so it is never named as deleted.
  uncertain?: boolean;
}

// StateBackupRow is one deployed service with irreplaceable state. state is "none",
// "confirmed", "changed" (the volume was recreated or moved since), "recheck"
// (confirmed before the app could tell) or "expired" (over six months old).
export interface StateBackupRow {
  slug: string;
  name: string;
  volumes: { target: string; holds: string }[] | null;
  state: "none" | "confirmed" | "changed" | "recheck" | "expired";
  confirmedAt: string;
  method: string;
  tracksChanges: boolean;
}

// RestorePreview is what restoring the chosen backup file would do on this machine.
// ok is false when this machine refuses it now, and why says why. known is true when
// this app exported this exact file; needsName says whether the restore needs the
// name typed.
export interface RestorePreview {
  token: string;
  file: string;
  slug: string;
  service: string;
  bytes: number;
  sha256: string;
  known: boolean;
  // The machine the file's header names. Not proof of anything.
  madeOn: string;
  container: string;
  creates: { target: string; volume: string }[] | null;
  ok: boolean;
  why: string;
  // Fleet machines that report this service now. Any of them may run the identity
  // in the file, known or not.
  runsOn: string[] | null;
  // The restore needs the service name typed: the file is not known, or a fleet
  // machine runs the service now.
  needsName: boolean;
}

// RestoreResult is what a restore made. started is false while a fence-gated node
// waits for the LAN fence.
export interface RestoreResult {
  containerId: string;
  name: string;
  image: string;
  targets: string[] | null;
  files: number;
  started: boolean;
  waiting?: string;
  left?: string[] | null;
}

// UnfinishedRestore is a restore that is running or did not finish: Deploy and
// Start refuse its service until the partial restore is deleted.
export interface UnfinishedRestore {
  slug: string;
  service: string;
  volumes: string[] | null;
  startedAt: string;
}

// RemovalPlan is what removing a service would delete, read off the live container so
// the question the user answers names the real data.
export interface RemovalPlan {
  slug: string;
  name: string;
  volumes: DataMount[] | null;
  binds: DataMount[] | null;
  catalogKnown: boolean;
  // Every volume still on this computer after the removal, when the data is kept and
  // when it is deleted, as the backend read it off every container the removal takes.
  leftWhenKept?: string[] | null;
  leftWhenDeleted?: string[] | null;
  // Runs only as its copy through a proxy: removing it keeps its volumes whatever
  // is answered, so there is nothing to ask about.
  routed?: boolean;
  // Names every container the removal takes; RemoveService is given it back.
  fingerprint?: string;
}

export interface RemovalResult {
  volumesPresent: string[] | null;
  checked: boolean;
  cli: string;
  engine: string;
}

export interface ActivityTop {
  value: string;
  sightings: number;
}

export interface ActivityPoint {
  t: number;
  opens: number | null;
  attemptFails: number | null;
  estMax: number | null;
}

export interface ActivityRow {
  container: string;
  status: string;
  reason: string;
  members: string[];
  networkMode: string;
  listenPorts: number[];
  lastWindow: number;
  estMax: number | null;
  remotesTotal: number | null;
  truncated: boolean;
  opensLast: number | null;
  attemptFailsLast: number | null;
  series: ActivityPoint[];
  topPorts: ActivityTop[];
  topAsn: ActivityTop[];
  topCc: ActivityTop[];
  classes: Record<string, number>;
  dirs: Record<string, number>;
  alerts: number;
}

export interface ActivityAlert {
  kind: string;
  subject: string;
  message: string;
  createdAt: number;
}

export interface ActivityView {
  enabled: boolean;
  days: number;
  rawHours: number;
  lastWindow: number;
  round: { at: number; workerStatus: string; leftoverProbes: string[] };
  networks: { present: boolean; ageSeconds: number | null; rows: number | null };
  networksEnabled: boolean;
  containers: ActivityRow[];
  alerts: ActivityAlert[];
}

export interface ActivityRawRow {
  windowEnd: number;
  dir: string;
  proto: string;
  ip: string;
  port: number;
  class: string;
  asn: string;
  cc: string;
  seen: number;
}

export interface ActivityDetail {
  container: string;
  ports: ActivityTop[];
  asn: ActivityTop[];
  cc: ActivityTop[];
  classes: ActivityTop[];
  raw: ActivityRawRow[];
  rawHours: number;
}
