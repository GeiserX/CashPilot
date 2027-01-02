// Run it with: node scripts/run_dom_checks.mjs wizard_deploy
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { checkPages, openPage } from "./app_page.mjs";

function checkWizard({ scenario, own }) {
  const wallet = scenario === "wallet";
  const slug = wallet ? "sia-hostd" : "plain";
  const fieldKey = wallet ? "SIA_STORAGE_DIR" : "DEVICE_NAME";
  const secretKey = wallet ? "HOSTD_API_PASSWORD" : "TOKEN";
  const env = [{ key: fieldKey, label: wallet ? "Storage directory" : "Token", required: true }];
  if (wallet) env.push(
    { key: "HOSTD_API_PASSWORD", label: "Dashboard password", required: true, secret: true },
    { key: "HOSTD_WALLET_SEED", required: true, seedFile: { path: "/wallet/seed" } },
  );
  if (!wallet) env.push({ key: secretKey, label: "Token", required: true, secret: true });
  const state = {
    config: { firstRunComplete: true },
    services: [{ slug, name: "Fixture", category: "storage", status: "active", docker: { image: "fixture/node:1", env } }],
    deployments: [],
    runtime: { available: true },
    currencies: ["USD", "EUR"],
    scaling: { [slug]: { max: 3 } },
    workerTargets: wallet ? [] : [{ id: 23, name: "garage", online: true, services: [] }],
  };
  let collections = 0;
  if (scenario === "retry" || scenario === "credentials") {
    state.earnings = [{ platform: slug, error: "Login rejected", errorKind: "auth" }];
    state.balanceReaders = [slug];
    state.collectorFields = { [slug]: [{ key: "EMAIL", label: "Email", required: true }] };
  }
  const box = { slug: "custom-box", name: "Box", image: "fixture/box:1", env: [], dataPath: "/data" };
  let kept = [];
  if (scenario === "custom") state.workerTargets = [];
  const events = {};
  let finishAdminCheck;
  let finishHydration;
  let finishDeploy;
  let finishRefresh;
  let savedSettings = { [fieldKey]: "saved" };
  let savedPassword = "previous password";
  let redrawHydration;
  let workerDeploys = 0;
  let localAdminChecks = 0;
  let passwordSends = 0;
  let settings;
  let sentChoice;
  let sentValues;
  let workerFailure;
  let workerReplacement = false;
  let allowReplacement = false;
  let testLocal = scenario === "custom";
  let localFailure;
  let localToken;
  const workerRequests = [];
  const localRequests = [];
  const questions = [];
  // A worker that names its container (CashPilotClub #831): "" for an older one. A
  // question can find another container in place once the owner answers it.
  let namedContainer = "";
  let swapOnQuestion = "";
  const workerExpected = [];
  window.onQuestion = (message) => {
    questions.push(message);
    if (swapOnQuestion) [namedContainer, swapOnQuestion] = [swapOnQuestion, ""];
    return allowReplacement;
  };
  const opened = [];
  window.onOpen = (url) => { opened.push(url); };
  window.onListen = (name, send) => { events[name] = send; };
  window.answers = new Proxy({
    async CollectService(platform) {
      if (platform !== slug) throw Error("Unexpected service");
      collections++;
      if (scenario === "retry" && collections === 1) return { platform, error: "temporary network error", errorKind: "transient" };
      return { platform, balance: 12.5, currency: "USD" };
    },
    async SaveSettings() { return { environment: [] }; },
    async ListCustomServices() { return structuredClone(kept); },
    // From here on GetAppState has it too, as Rust sends it.
    async SaveCustomService(slug, definition) {
      if (slug || definition.name !== box.name || definition.image !== box.image) throw Error("Unexpected definition");
      kept = [box];
      state.services.push(own);
      state.scaling[box.slug] = { max: 1 };
      return structuredClone(box);
    },
    async DeleteCustomService(slug) {
      kept = kept.filter((service) => service.slug !== slug);
      state.services = state.services.filter((service) => service.slug !== slug);
    },
    async GetAppState() {
      if (wallet && settings && !finishRefresh) {
        return new Promise(resolve => { finishRefresh = () => resolve(structuredClone(state)); });
      }
      return structuredClone(state);
    },
    async GetCredentials() {
      const view = { values: { ...savedSettings }, savedSecrets: savedPassword ? { [secretKey]: true } : {} };
      if (wallet && !finishHydration) return new Promise(resolve => { finishHydration = () => resolve(view); });
      if (wallet && settings) redrawHydration = view;
      return view;
    },
    async SaveCredentials(slug, values) {
      savedSettings = { [fieldKey]: values[fieldKey] };
      if (values.HOSTD_API_PASSWORD?.trim()) savedPassword = values.HOSTD_API_PASSWORD;
    },
    async DeployAdminStep() {
      if (!wallet) {
        localAdminChecks++;
        if (!testLocal) throw Error("Unexpected local deploy");
        return { needed: false };
      }
      return new Promise(resolve => { finishAdminCheck = resolve; });
    },
    async DeployServiceWallet(slug, values, image, instances, choice) {
      sentChoice = choice;
      sentValues = values;
      savedSettings = { [fieldKey]: values[fieldKey] };
      if (values.HOSTD_API_PASSWORD?.trim()) savedPassword = values.HOSTD_API_PASSWORD;
      settings = {
        storage: values.SIA_STORAGE_DIR, image, instances, mode: choice.mode,
        passwordSent: values.HOSTD_API_PASSWORD === "test password", phraseSent: choice.phrase === "test phrase",
      };
      return new Promise(resolve => { finishDeploy = () => resolve({ deployment: { slug }, wallet: null, error: "" }); });
    },
    async DeployToWorker(_slug, request) {
      workerDeploys++;
      workerRequests.push(request.values[secretKey] || savedPassword);
      workerExpected.push(request.expectedContainer);
      if (namedContainer && !(request.replaceExisting && request.expectedContainer === namedContainer)) {
        return { ask: "replace_existing", expectedContainer: namedContainer, message: `Replace container ${namedContainer.slice(0, 12)}?` };
      }
      if (workerReplacement && !request.replaceExisting) {
        return { ask: "replace_existing", message: "The existing container will be replaced." };
      }
      if (workerFailure) throw Error(workerFailure);
      if (request.values[secretKey]) savedPassword = request.values[secretKey];
      return { worker: "garage", containerId: "fixture" };
    },
    async DeployService(_slug, values, _image, instances) {
      if (_slug === box.slug) {
        const deployment = { slug: _slug, image: box.image, status: "running", instances: 1 };
        state.deployments = [deployment];
        return deployment;
      }
      const token = values[secretKey] || savedPassword;
      localRequests.push(token);
      if (localRequests.length === 1 || localFailure === "first") throw Error("Container could not be created.");
      const count = instances ?? state.deployments.find((deployment) => deployment.slug === slug)?.instances ?? 1;
      const deployment = { slug, image: "fixture/node:1", status: "running", instances: count };
      if (localFailure === "second") {
        if (instances !== 2) throw Error("Expected a request for two copies.");
        localToken = savedPassword = token;
        state.deployments = [deployment];
        events["deployment:changed"]();
        throw Error("[deploy_credentials_saved] copy 2 of Fixture failed to start. CashPilot Club saved your new credentials and will use them on retry.");
      }
      localToken = savedPassword = token;
      state.deployments = [deployment];
      return deployment;
    },
  }, { get: (app, name) => async (...args) => {
    if (args.some(arg => arg?.HOSTD_API_PASSWORD === "test password")) passwordSends++;
    return app[name]?.(...args) ?? null;
  } });

  const q = selector => document.querySelector(selector);
  const click = selector => q(selector).click();
  const pause = () => new Promise(resolve => setTimeout(resolve, 10));
  const status = () => q("[data-deploy-notice]")?.dataset.deployNotice;
  const deploy = '[data-wizard-action="deploy"]';
  async function until(predicate, description) {
    for (let i = 0; i < 80; i++) {
      if (predicate()) return;
      await pause();
    }
    throw Error("Waiting for " + description);
  }
  async function exercise() {
    await until(() => q('[data-view="catalog"]'), "dashboard");
    if (scenario === "retry") {
      const retry = '.attn-row [data-row-action="collect"]';
      const first = q(retry);
      first.click();
      const pending = q('.attn-row [role="status"]')?.textContent;
      await until(() => collections === 1 && q(retry) !== first, "retry");
      const failed = q("#toast-stack .error small")?.textContent;
      const second = q(retry);
      second.click();
      await until(() => collections === 2 && q(retry) !== second, "second retry");
      return { collections, pending, failed, success: q("#toast-stack .warning small")?.textContent };
    }
    if (scenario === "credentials") {
      const visible = node => {
        const rect = node.getBoundingClientRect();
        return rect.height > 0 && rect.top >= 0 && rect.bottom <= window.innerHeight;
      };
      click(".attn-row [data-open-service]");
      const email = q('[data-wizard-env="EMAIL"]');
      await new Promise(resolve => requestAnimationFrame(resolve));
      const login = document.activeElement === email && visible(email);
      const collect = q('[data-wizard-action="collect"]');
      collect.scrollIntoView({ block: "end" });
      collect.click();
      const output = q('[data-output-slug="plain"]');
      await until(() => output.textContent.includes("Collected"), "collection result");
      return { collections, login, result: visible(output) };
    }
    if (scenario === "custom") {
      click('[data-url*="choose-an-accounting-basis"]');
      const noGuideToast = !q("#toast-stack .notification-item");
      click('[data-view="catalog"]');
      const button = '.custom-services [data-service="custom-box"]';
      await until(() => q("[data-custom-new]"), "the button for an own service");
      const before = q(button) !== null;
      click("[data-custom-new]");
      for (const field of ["name", "image", "dataPath"]) q(`[data-custom-field="${field}"]`).value = box[field];
      click("[data-custom-save]");
      await until(() => q(button), "custom catalog entry");
      click(button);
      await until(() => q(deploy), "custom setup");
      const locked = q("[data-wizard-instances]").disabled;
      click(deploy);
      await until(() => status() === "ok", "custom deploy success");
      const attached = q("[data-deploy-notice]").textContent.includes("cashpilot-custom-box-data");
      click('[data-view="catalog"]');
      const remove = () => q('[data-custom-delete="custom-box"]');
      await until(remove, "the button to delete it");
      const heldWhileDeployed = remove().disabled;
      // It is removed on the dashboard, as Rust then tells.
      click('[data-view="dashboard"]');
      await until(() => document.body.textContent.includes(box.name), "its row on the dashboard");
      state.deployments = [];
      events["deployment:changed"]();
      await until(() => !q("main").textContent.includes(box.name), "the dashboard without it");
      click('[data-view="catalog"]');
      await until(() => remove()?.disabled === false, "the button after the service was removed");
      allowReplacement = true;
      click('[data-custom-delete="custom-box"]');
      await until(() => !document.querySelector('[data-service="custom-box"]'), "the page without it");
      return { opened, noGuideToast, before, locked, attached, heldWhileDeployed, asked: questions.length };
    }
    click('[data-view="wizard"]');
    const category = () => q('[data-category="storage"]');
    if (category().ariaPressed !== "true") throw Error("Default category has no pressed state");
    category().click();
    if (category().ariaPressed !== "false") throw Error("Cannot deselect the last category");
    category().click();
    click("#wizard-next");
    q("[data-wizard-service]").click();
    if (q("[data-wizard-service]").ariaPressed !== "true") throw Error("Service selection did not persist");
    q("[data-wizard-service]").click();
    click('[data-view="catalog"]');
    click("[data-service]");
    const field = `[data-wizard-env="${fieldKey}"]`;
    const notice = () => q("[data-deploy-notice]")?.textContent;
    if (wallet) {
      await until(() => q(deploy) && finishHydration, "setup card while credentials are loading");
      click('[data-wallet-mode][value="import"]');
      const phrase = q("[data-wallet-phrase]");
      const passwordField = '[data-wizard-env="HOSTD_API_PASSWORD"][type="password"]';
      const password = q(passwordField);
      q(field).value = "";
      phrase.value = "test phrase";
      password.value = "test password";
      click(deploy);
      await until(() => status() === "missing", "missing storage directory");
      const rejectedBeforeAdminCheck = !finishAdminCheck && Boolean(q('[data-missing-field="SIA_STORAGE_DIR"]'));
      const rejectionSentNothing = passwordSends === 0 && !settings;
      const passwordKeptForRetry = password.value === "test password" && notice().includes("Your secret changes were not saved.");
      const phraseClearedAfterRejection = phrase.value === "";
      finishHydration();
      await until(() => q(field).value === "saved", "delayed credentials response");
      const hydrationLeavesEdit = password.value === "test password";

      phrase.value = "test phrase";
      password.value = "test password";
      q("[data-wizard-image]").value = "fixture/node:2";
      q("[data-wizard-instances]").value = "2";
      q(field).value = "/fixture/storage";
      click(deploy);
      await until(() => finishAdminCheck, "admin check");
      const passwordClearedAtClick = password.value === "";
      const phraseClearedAtClick = phrase.value === "";
      finishAdminCheck({ needed: false });
      await until(() => finishDeploy, "wallet deploy request");
      click("#wizard-next");
      const secretsClearedWhileDeployIsPending = !sentValues.HOSTD_API_PASSWORD && sentChoice.phrase === "";
      finishDeploy();
      click("#wizard-prev");
      await until(() => status() === "ok" && finishRefresh && q(field).value === "/fixture/storage",
        "wallet result and redrawn credentials during refresh");
      const secretsClearedWhileRefreshIsPending = !sentValues.HOSTD_API_PASSWORD && sentChoice.phrase === "";
      const redrawReportsOnlyPresence = redrawHydration.savedSecrets.HOSTD_API_PASSWORD === true &&
        !JSON.stringify(redrawHydration).includes(savedPassword);
      const passwordEmptyAfterRedraw = q(passwordField).value === "";
      const phraseEmptyAfterRedraw = q("[data-wallet-phrase]").value === "";
      const savedPasswordLabel = q(passwordField).placeholder === "Saved" &&
        q(passwordField).closest("label").textContent.includes("Leave blank to keep a saved value");
      finishRefresh();

      q(field).value = "/fixture/edited";
      click('[data-wizard-action="save"]');
      await until(() => q(`[data-output-slug="${slug}"]`).textContent === "Credentials saved.", "directory-only save");
      const directoryOnlySave = savedSettings[fieldKey] === "/fixture/edited" && savedPassword === "test password";
      const importedSettings = settings;
      finishAdminCheck = undefined;
      finishDeploy = undefined;
      click(deploy);
      await until(() => finishAdminCheck, "admin check with a blank saved password");
      finishAdminCheck({ needed: false });
      await until(() => finishDeploy, "redeploy with a blank saved password");
      finishDeploy();
      await until(() => status() === "ok", "redeploy result");
      const blankPasswordDeploy = settings.storage === "/fixture/edited" && !settings.passwordSent && savedPassword === "test password";
      return {
        settings: importedSettings, rejectedBeforeAdminCheck, rejectionSentNothing,
        passwordKeptForRetry, phraseClearedAfterRejection, hydrationLeavesEdit,
        passwordClearedAtClick, phraseClearedAtClick, phraseClearedAtEnd: sentChoice.phrase === "",
        passwordEmptyAfterRedraw, phraseEmptyAfterRedraw, savedPasswordLabel, directoryOnlySave, blankPasswordDeploy,
        secretsClearedWhileDeployIsPending, secretsClearedWhileRefreshIsPending, redrawReportsOnlyPresence,
        passwordSends,
      };
    }
    await until(() => q(deploy) && q(field).value === "saved", "setup card");
    const where = q("[data-wizard-where]");
    where.value = "23";
    where.dispatchEvent(new Event("change", { bubbles: true }));
    click(deploy);
    await until(() => status() === "ok", "first worker deploy");
    await pause();
    state.workerTargets = [];
    events["earnings:changed"]();
    await pause();
    click(deploy);
    await until(() => status() === "failed", "unavailable worker refusal");
    const beforeRedraw = {
      status: status(),
      workerRefused: notice().includes("The selected worker is no longer available. Choose a target and try again."),
    };
    click("#wizard-next");
    click("#wizard-prev");
    const unavailable = { ...beforeRedraw, statusAfterRedraw: status(), workerDeploys, localAdminChecks };
    const token = () => q(`[data-wizard-env="${secretKey}"]`);
    const retryNotice = () => notice().includes("Your secret changes were not saved.") &&
      notice().includes("CashPilot Club will use them if you retry in this card.");
    const selectWorker = async () => {
      state.workerTargets = [{ id: 23, name: "garage", online: true, services: [] }];
      events["earnings:changed"]();
      await pause();
      click("#wizard-next");
      click("#wizard-prev");
      await until(() => q(field).value === "saved", "redrawn worker card");
    };
    await selectWorker();
    const retryWorker = [];
    let keptOnRedraw = false;
    for (const failure of ["The worker is busy. Try again.",
      "The connection to the worker dropped before it answered. The deploy outcome is unknown."]) {
      const replacement = "fixture replacement " + retryWorker.length;
      const storedBefore = savedPassword;
      token().value = replacement;
      workerFailure = failure;
      click(deploy);
      await until(() => status() === "failed", "worker refusal or disconnect");
      const kept = token().value === replacement && retryNotice() && notice().includes(failure);
      const stillSaved = savedPassword === storedBefore;
      if (retryWorker.length === 0) {
        const edited = token();
        const currency = q("#currency-select");
        currency.value = "EUR";
        currency.dispatchEvent(new Event("change", { bubbles: true }));
        await until(() => q("#currency-select") !== currency, "currency redraw within Setup");
        // The card is a form in use: the same field stays.
        keptOnRedraw = token() === edited && token().value === replacement && retryNotice();
      }
      workerFailure = undefined;
      click(deploy);
      await until(() => status() === "ok", "worker retry");
      retryWorker.push({ kept, stillSaved, resent: workerRequests.slice(-2).every(value => value === replacement),
        cleared: token().value === "" && !retryNotice() && savedPassword === replacement });
    }

    workerReplacement = true;
    token().value = "replacement requiring approval";
    click(deploy);
    await until(() => status() === "cancelled", "declined worker replacement");
    const declined = questions.length === 1 && token().value === "replacement requiring approval" && retryNotice();
    allowReplacement = true;
    click(deploy);
    await until(() => status() === "ok", "approved worker replacement retry");
    const approved = questions.length === 2 && workerRequests.slice(-3).every(value => value === "replacement requiring approval")
      && token().value === "";

    // The container changes while its question is open: the old yes is void, and
    // only a yes to the new container sends the deploy that replaces it.
    workerReplacement = false;
    const [seen, swapped] = ["a".repeat(64), "b".repeat(64)];
    namedContainer = seen;
    swapOnQuestion = swapped;
    const askedBefore = questions.length;
    token().value = "named replacement";
    click(deploy);
    await until(() => status() === "ok", "replacement after the container changed");
    const targetChanged = questions.length === askedBefore + 2
      && questions[askedBefore].includes(seen.slice(0, 12)) && questions[askedBefore + 1].includes(swapped.slice(0, 12))
      && JSON.stringify(workerExpected.slice(-3)) === JSON.stringify(["", seen, swapped]);
    namedContainer = "";

    // A retry edit belongs to this Setup card, even if the same service is reopened.
    workerReplacement = false;
    workerFailure = "Worker unavailable.";
    token().value = "discard when setup closes";
    click(deploy);
    await until(() => status() === "failed", "worker failure before leaving Setup");
    click("#wizard-next");
    click("#wizard-prev");
    await until(() => q(field).value === "saved", "reopened setup");
    const clearedOnClose = token().value === "" && !retryNotice();

    // A first local failure keeps the typed token available without a saved flag or redraw.
    testLocal = true;
    savedPassword = "";
    click("#wizard-next");
    click("#wizard-prev");
    await until(() => q(field).value === "saved", "first local setup");
    const target = q("[data-wizard-where]");
    target.value = "";
    target.dispatchEvent(new Event("change", { bubbles: true }));
    token().value = "first local token";
    click(deploy);
    await until(() => status() === "failed" && notice().includes("Container could not be created."), "first local deploy failure");
    const localKept = token().value === "first local token" && !savedPassword && retryNotice();
    click(deploy);
    await until(() => status() === "ok" || status() === "missing", "local retry without a redraw");
    const localRetried = status() === "ok" && localRequests.length === 2 && localRequests.every(value => value === "first local token")
      && token().value === "" && token().placeholder === "Saved";

    localFailure = "first";
    q("[data-wizard-instances]").value = "2";
    const replacement = "new local token";
    token().value = replacement;
    click(deploy);
    await until(() => status() === "failed" && notice().includes("Container could not be created."), "no local copies started");
    const totalFailure = token().value === replacement && savedPassword === "first local token" && retryNotice();

    localFailure = "second";
    click(deploy);
    await until(() => localRequests.length === 4 && (status() === "partial" || status() === "failed"), "second local copy failed");
    const partialFailure = localToken === replacement && savedPassword === replacement &&
      token().value === "" && token().placeholder === "Saved" && !retryNotice() &&
      notice().includes("copy 2 of Fixture failed to start") && notice().includes("will use them on retry") &&
      !notice().includes("[deploy_credentials_saved]");
    click("#wizard-next");
    click("#wizard-prev");
    await until(() => token().placeholder === "Saved", "saved token after reopening Setup");
    const reopenedUsingSaved = token().value === "" && q("[data-wizard-instances]").value === "2";
    localFailure = undefined;
    allowReplacement = true;
    click(deploy);
    await until(() => status() === "ok", "retry after reopening Setup");
    const partialRetried = localRequests.at(-1) === replacement && localToken === replacement;
    return { unavailable, retryWorker, keptOnRedraw, declined, approved, targetChanged, clearedOnClose, localKept, localRetried,
      totalFailure, partialFailure, reopenedUsingSaved, partialRetried };
  }
  document.addEventListener("DOMContentLoaded", async () => {
    try {
      q("#result").textContent = JSON.stringify(await exercise());
    } catch (error) {
      q("#result").textContent = JSON.stringify({ error: String(error) });
    }
  });
}

const expected = {
  retry: {
    collections: 2, pending: "Checking…",
    failed: "Could not read the Fixture balance. Try again shortly.", success: "Collected $12.50",
  },
  credentials: { collections: 1, login: true, result: true },
  custom: {
    opened: ["https://geiserx.github.io/CashPilot/income-export/#choose-an-accounting-basis"],
    noGuideToast: true, before: false, locked: true, attached: true, heldWhileDeployed: true, asked: 1,
  },
  wallet: {
    settings: {
      storage: "/fixture/storage", image: "fixture/node:2", instances: 2,
      mode: "import", passwordSent: true, phraseSent: true,
    },
    rejectedBeforeAdminCheck: true,
    rejectionSentNothing: true,
    passwordKeptForRetry: true,
    phraseClearedAfterRejection: true,
    hydrationLeavesEdit: true,
    passwordClearedAtClick: true,
    phraseClearedAtClick: true,
    phraseClearedAtEnd: true,
    passwordEmptyAfterRedraw: true,
    phraseEmptyAfterRedraw: true,
    savedPasswordLabel: true,
    directoryOnlySave: true,
    blankPasswordDeploy: true,
    secretsClearedWhileDeployIsPending: true,
    secretsClearedWhileRefreshIsPending: true,
    redrawReportsOnlyPresence: true,
    passwordSends: 1,
  },
  worker: {
    unavailable: { status: "failed", workerRefused: true, statusAfterRedraw: "failed", workerDeploys: 1, localAdminChecks: 0 },
    retryWorker: [
      { kept: true, stillSaved: true, resent: true, cleared: true },
      { kept: true, stillSaved: true, resent: true, cleared: true },
    ],
    keptOnRedraw: true, declined: true, approved: true, targetChanged: true, clearedOnClose: true, localKept: true, localRetried: true,
    totalFailure: true, partialFailure: true, reopenedUsingSaved: true, partialRetried: true,
  },
};
// What Rust sends for an own service: desktop-start's tests/own.rs compares with it.
const own = JSON.parse(readFileSync(new URL("own_service.json", import.meta.url), "utf8"));
await checkPages("wizard deploy DOM", expected, async (scenario, wanted) => {
  assert.deepEqual(await openPage(checkWizard, { scenario, own }, scenario === "credentials" ? { size: "1040,560" } : {}), wanted);
});
