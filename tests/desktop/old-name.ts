// The places where the Desktop may still say "CashPilot", each with its reason.
import type { Texts } from './repo';

type Exception = { in?: string; text: RegExp; why: string };

// What a text may hold. Each one is cut out before the text is searched.
export const ALLOWED: Exception[] = [
  { text: /(github\.com\/(repos\/)?GeiserX|geiserx\.github\.io|githubusercontent\.com\/GeiserX)\/CashPilot\b(?!-)/g, why: 'address of the project' },
  { text: /CashPilot-Desktop-(?=$|[a-z$])/g, why: 'download file names' },
  { text: /(?<![\w-])CashPilot-Desktop-SHA256SUMS(?![\w-])/g, why: 'file with the checksums of the downloads' },
  { text: /\bGeiserX\.CashPilotDesktop\b|(?<=ProductCode: )CashPilotDesktop|(?<=NAME ")CashPilotDesktop/g, why: 'package id and its key in the Apps list' },
  { text: /CashPilot Desktop(?=\.exe|\.lnk)|(?<=mainBinaryName": ")CashPilot Desktop|(?<=755 ")CashPilot Desktop|(?<=\.app\/Contents\/MacOS\/)CashPilot Desktop(?="$)/g, why: 'program file, and the shortcuts that setup replaces' },
  { text: /(?<=INFO_PRODUCTNAME ")CashPilot Desktop/g, why: 'folder of the program in setup' },
  { text: /(?<=\$\\")CashPilot Desktop:(?=\$\\")/g, why: 'entries in the Windows Credential Manager, as setup names them' },
  { text: /C:(\\\\?)ProgramData\1CashPilot(-SecureVM-)?(?=$|[^A-Za-z-])/g, why: 'folder of the Secure VM on Windows' },
  { text: /\/Library\/(Application Support|Caches)\/CashPilot(?=\/)|Library\/Caches\/CashPilot(?="|$)/g, why: 'folders on macOS' },
  { text: /\\?CashPilot(\\\\?)(Helper|VMGuard)\b|(?<=GetFolder\(')\\CashPilot(?=')/g, why: 'tasks in Task Scheduler' },
  { text: /\bCashPilot-(VM|guard\.exe)/g, why: 'virtual machine and its guard program' },
  { text: /^CashPilotVM(-\{slug\})?$/g, why: 'firewall group of the Secure VM' },
  { text: /^CashPilot\.Desktop\.ServerCommands$|^Global\\\\CashPilotServerCommandsFirewall$|^CashPilot server commands; folder $/g, why: 'id, lock and owner mark of the firewall rule' },
  { text: /^CashPilot: (server commands \(TCP|block \{slug\} from private networks)/g, why: 'firewall rules, as Windows Firewall lists them' },
  { text: /The CashPilot server commands (firewall )?rule/g, why: 'the message names that firewall rule' },
  { text: /!?CashPilotResumeSetup|\$?CashPilotUserSid/g, why: 'RunOnce value and variable of the Windows setup' },
  { text: /^CashPilot: \{\} payout|^CashPilot: \{slug\} \{what\}/g, why: 'Koinly export, the same bytes as from the server' },
  { text: /^# CashPilot Desktop metrics/g, why: 'answer for a monitoring program' },
  // The rest may stand only in the named file. Anywhere else they are a title or a label.
  { in: 'rust/crates/desktop-app/src/traits/keychain.rs', text: /^CashPilot Desktop$/g, why: 'folder of the keychain lock' },
  { in: 'rust/crates/desktop-app/src/links.rs', text: /^https:\/\/github\.com\/GeiserX\/CashPilot-Club\/?$/g, why: 'address of the project after a rename' },
  { in: 'rust/crates/desktop-app/src/links.rs', text: /^https:\/\/geiserx\.github\.io\/CashPilot-Club\/$/g, why: 'address of the documentation after a rename' },
  { in: 'rust/crates/desktop-fleet/src/hub.rs', text: /^CashPilot Desktop$/g, why: 'mark that a server knows the Desktop by' },
  { in: 'rust/crates/desktop-runtime/src/handover/texts.rs', text: /^https:\/\/github\.com\/GeiserX\/CashPilot-Desktop\/releases\/latest$/g, why: 'page of the earlier releases' },
  { in: 'rust/crates/desktop-runtime/src/keychain.rs', text: /^CashPilot Desktop$/g, why: 'keychain service' },
  { in: 'rust/crates/desktop-runtime/src/paths.rs', text: /^CashPilot Desktop$/g, why: 'data folder on Windows' },
  { in: 'rust/crates/desktop-shell/src/release.rs', text: /^https:\/\/github\.com\/GeiserX\/CashPilot-Club\/releases\/$/g, why: 'address of the releases after a rename' },
  { in: 'rust/crates/desktop-shell/src/release.rs', text: /^GeiserX\/CashPilot(-Club)?$/g, why: 'repository in the answer of GitHub, before and after a rename' },
  { in: 'rust/crates/securevm-windows/src/passwords.rs', text: /^CashPilot Desktop$/g, why: 'keychain service' },
  { in: 'rust/crates/collectors-live/src/transport.rs', text: / CashPilot\/4\.0$/g, why: 'User-Agent for the providers' },
  { in: 'services/bandwidth/proxyrack.yml', text: /CashPilotClub\|CashPilot/g, why: 'finds the lines of old containers too' },
];

// Messages that name a thing the user finds under the old name. Each language may hold the name
// once, in these words, and nowhere else.
const FIREWALL_RULE: Texts = {
  ar: 'قاعدة CashPilot',
  de: 'CashPilot-Regel',
  en: 'The CashPilot rule',
  es: 'La regla de CashPilot',
  fil: 'ang rule ng CashPilot',
  fr: 'La règle CashPilot',
  hi: 'CashPilot नियम',
  id: 'Aturan CashPilot',
  it: 'La regola di CashPilot',
  ja: 'CashPilot のルール',
  ko: 'CashPilot 규칙',
  nl: 'CashPilot-regel',
  pl: 'Reguła CashPilot',
  'pt-BR': 'A regra do CashPilot',
  ru: 'Правило CashPilot',
  th: 'กฎของ CashPilot',
  tr: 'CashPilot kuralı',
  uk: 'Правило CashPilot',
  vi: 'Quy tắc của CashPilot',
  'zh-Hans': 'CashPilot 规则',
};

const TASK_FOLDER: Texts = {
  ar: 'جدولة المهام»، ثم CashPilot',
  de: 'Aufgabenplanungsbibliothek, CashPilot',
  en: 'Task Scheduler Library, CashPilot',
  es: 'Programador de tareas, CashPilot',
  fil: 'Task Scheduler Library, CashPilot',
  fr: 'Planificateur de tâches, CashPilot',
  hi: '(Task Scheduler Library), CashPilot',
  id: 'Pustaka Penjadwal Tugas, CashPilot',
  it: 'Utilità di pianificazione, CashPilot',
  ja: '「タスク スケジューラ ライブラリ」、CashPilot',
  ko: '작업 스케줄러 라이브러리, CashPilot',
  nl: 'Taakplannerbibliotheek, CashPilot',
  pl: 'Harmonogramu zadań, CashPilot',
  'pt-BR': 'Agendador de Tarefas, CashPilot',
  ru: 'планировщика заданий», CashPilot',
  th: 'Task Scheduler Library, CashPilot',
  tr: 'Görev Zamanlayıcı Kitaplığı, CashPilot',
  uk: 'планувальника завдань», CashPilot',
  vi: '(Task Scheduler Library), CashPilot',
  'zh-Hans': '“任务计划程序库”、CashPilot',
};

const everywhere = (words: string): Texts => Object.fromEntries(Object.keys(FIREWALL_RULE).map((language) => [language, words]));

export const ALLOWED_KEYS: Record<string, Texts> = {
  'go.app.firewall.cleanupPending': FIREWALL_RULE,
  // The keys in the Windows Credential Manager are listed as "CashPilot Desktop:...".
  'installer.options.deleteDataHelp': everywhere('"CashPilot Desktop:"'),
  'go.winvm.engine.failed': everywhere('C:\\ProgramData\\CashPilot'),
  end_the_helper_windows: TASK_FOLDER,
  registration_unreadable_windows: TASK_FOLDER,
  turn_earning_off_windows: TASK_FOLDER,
};

// "joinCashPilot" and "notCashPilot" are names in the code, so a letter before it is no text.
export const OLD_NAME = /(?<![A-Za-z])Cash ?Pilot(?! ?Club)/;

/** The exceptions that a text needed. One that no text needs has to go. */
export const used = new Set<Exception>();

/** If a text says the old name. `place` is its file. */
export function oldName(text: string, place = ''): boolean {
  for (const exception of ALLOWED) {
    if (exception.in && exception.in !== place) continue;
    const rest = text.replace(exception.text, '');
    if (rest !== text) used.add(exception);
    text = rest;
  }
  return OLD_NAME.test(text);
}

export function oldNameInMessage(language: string, key: string, text: string): boolean {
  return OLD_NAME.test(text.replace(ALLOWED_KEYS[key]?.[language] ?? '', ''));
}
