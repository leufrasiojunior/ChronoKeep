import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const repoRoot = path.resolve(__dirname, "..");
const uiDir = path.join(repoRoot, "crates", "cr-gui", "ui");

function loadSources() {
  return {
    i18nSource: fs.readFileSync(path.join(uiDir, "i18n.js"), "utf8"),
    catalogStoreSource: fs.readFileSync(path.join(uiDir, "games-catalog-store.js"), "utf8"),
    appSource: fs.readFileSync(path.join(uiDir, "app.js"), "utf8"),
  };
}

function createFakeElement(id = "") {
  const classes = new Set();
  const listeners = new Map();
  const attrs = new Map();
  return {
    id,
    textContent: "",
    innerHTML: "",
    value: "",
    checked: false,
    title: "",
    style: {},
    dataset: {},
    className: "",
    classList: {
      add: (...cls) => cls.forEach((c) => classes.add(c)),
      remove: (...cls) => cls.forEach((c) => classes.delete(c)),
      contains: (c) => classes.has(c),
      toggle: (c, force) => {
        if (force === undefined) {
          if (classes.has(c)) classes.delete(c);
          else classes.add(c);
        } else if (force) {
          classes.add(c);
        } else {
          classes.delete(c);
        }
      },
    },
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    removeEventListener() {},
    setAttribute(k, v) {
      attrs.set(k, String(v));
    },
    getAttribute(k) {
      return attrs.has(k) ? attrs.get(k) : null;
    },
    removeAttribute(k) {
      attrs.delete(k);
    },
    querySelector: () => null,
    querySelectorAll: () => [],
    closest: () => null,
    focus() {},
    click() {},
    appendChild() {},
    remove() {},
  };
}

function createAppSandbox({ initialLang = "en-US", initialSysInfo = null } = {}) {
  const { i18nSource, catalogStoreSource, appSource } = loadSources();

  const eventTimeline = [];
  const tauriListeners = new Map();
  const docListeners = new Map();
  const winListeners = new Map();
  const scheduledTimeouts = [];
  const elements = new Map();

  const toastEl = createFakeElement("toast");
  elements.set("toast", toastEl);

  const storage = new Map();
  storage.set("chronokeep_lang_pref", initialLang);

  const sysInfo = initialSysInfo || {
    steam_dir: "C:\\Program Files (x86)\\Steam",
    vault_dir: "C:\\Users\\Test\\Saved Games\\ChronoKeepVault",
    opensteamtool_active: false,
    is_installed: false,
    version: "v1.0.5",
    gui_version: "v1.0.5",
    dll_version: "not installed",
    daemon_version: "not installed",
    os_locale: initialLang,
    legacy_bridge_detected: false,
    bridge_status: "missing",
    update_channel: "stable",
    installed_is_beta: false,
    onboarding_completed: false,
    started_minimized: true,
    window_revealed: false,
  };

  let onboardingOpenCalls = [];

  const documentMock = {
    visibilityState: "hidden",
    title: "",
    documentElement: createFakeElement("html"),
    body: createFakeElement("body"),
    getElementById(id) {
      if (!elements.has(id)) {
        elements.set(id, createFakeElement(id));
      }
      return elements.get(id);
    },
    querySelector: () => null,
    querySelectorAll: () => [],
    createElement: (tag) => createFakeElement(tag),
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
  };

  const windowMock = {
    __TAURI__: {
      core: {
        invoke: async (cmd) => {
          eventTimeline.push(`invoke:${cmd}`);
          if (cmd === "get_system_info") return { ...sysInfo };
          if (cmd === "get_config") {
            return {
              steam_dir: sysInfo.steam_dir,
              vault_dir: sysInfo.vault_dir,
              port: 39771,
              gdrive_connected: false,
              max_upload_mb: 512,
              theme: "dark",
              language: initialLang,
              backup_provider: "gdrive",
              debug_mode: false,
              notifications: true,
              guardian: true,
              autostart: false,
              update_channel: "stable",
            };
          }
          if (cmd === "get_launch_mode") return "normal";
          if (cmd === "get_service_status") return { online: false, port: 39771 };
          return null;
        },
      },
      event: {
        listen: (eventName, handler) => {
          eventTimeline.push(`listen:${eventName}`);
          tauriListeners.set(eventName, handler);
          return Promise.resolve(() => {
            tauriListeners.delete(eventName);
          });
        },
      },
    },
    matchMedia: () => ({
      matches: true,
      addEventListener() {},
      addListener() {},
    }),
    addEventListener(type, fn) {
      if (!winListeners.has(type)) winListeners.set(type, []);
      winListeners.get(type).push(fn);
    },
    evaluateOnboardingAutoStart(ctx) {
      if (ctx.startedMinimized && !ctx.windowRevealed) {
        return { action: "defer_minimized", reason: "minimized" };
      }
      if (!ctx.onboardingCompleted && !ctx.isInstalled && !ctx.gdriveConnected) {
        return { action: "open", reason: "first_run" };
      }
      return { action: "skip", reason: "done" };
    },
    createOnboardingWizardController() {
      let state = { isOpen: false, step: "idle" };
      return {
        subscribe() {},
        getState: () => state,
        open: async (opts) => {
          onboardingOpenCalls.push(opts);
          state = { isOpen: true, step: "welcome", mode: opts?.mode || "auto" };
        },
      };
    },
  };

  const sandbox = {
    window: windowMock,
    self: windowMock,
    document: documentMock,
    navigator: {
      language: initialLang,
      languages: [initialLang],
      clipboard: { writeText: async () => {} },
    },
    localStorage: {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
      removeItem: (k) => storage.delete(k),
    },
    console,
    setTimeout: (fn, ms) => {
      const id = scheduledTimeouts.length + 1;
      scheduledTimeouts.push({ id, fn, ms, cleared: false });
      return id;
    },
    clearTimeout: (id) => {
      const entry = scheduledTimeouts.find((t) => t.id === id);
      if (entry) entry.cleared = true;
    },
    setInterval: () => 0,
    clearInterval: () => {},
    Promise,
    Map,
    Set,
    Date,
    Math,
    JSON,
    URL,
    Error,
    RegExp,
    Array,
    Object,
    String,
    Number,
    Boolean,
  };

  vm.createContext(sandbox);
  vm.runInContext(i18nSource, sandbox, { filename: "i18n.js" });
  vm.runInContext(catalogStoreSource, sandbox, { filename: "games-catalog-store.js" });
  vm.runInContext(appSource, sandbox, { filename: "app.js" });

  return {
    sandbox,
    toastEl,
    tauriListeners,
    docListeners,
    eventTimeline,
    scheduledTimeouts,
    sysInfo,
    getOnboardingOpenCalls: () => onboardingOpenCalls,
  };
}

test("app.js and i18n.js parse with valid JavaScript syntax", () => {
  const { i18nSource, appSource } = loadSources();
  assert.doesNotThrow(() => new vm.Script(i18nSource, { filename: "i18n.js" }));
  assert.doesNotThrow(() => new vm.Script(appSource, { filename: "app.js" }));
});

test("i18n.js defines toast.already_running with full en-US and pt-BR parity", () => {
  const { i18nSource } = loadSources();
  const sandbox = {
    window: {},
    navigator: { language: "en-US" },
    document: {
      documentElement: { setAttribute() {} },
      querySelectorAll: () => [],
      title: "",
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(i18nSource, sandbox, { filename: "i18n.js" });

  const locales = sandbox.window.ChronoI18n.LOCALES;
  assert.equal(locales["en-US"]["toast.already_running"], "ChronoKeep is already running.");
  assert.equal(locales["pt-BR"]["toast.already_running"], "O ChronoKeep já está em execução.");

  const enKeys = Object.keys(locales["en-US"]).sort();
  const ptKeys = Object.keys(locales["pt-BR"]).sort();
  assert.deepEqual(enKeys, ptKeys, "en-US and pt-BR locales must stay in 100% key parity");
});

test("registerWindowRevealListeners registers already-running before loadInitialData and displays localized toast (en-US and pt-BR)", async () => {
  const { sandbox, toastEl, tauriListeners, docListeners, eventTimeline, scheduledTimeouts } =
    createAppSandbox({ initialLang: "en-US" });

  const domReadyHandlers = docListeners.get("DOMContentLoaded") || [];
  assert.ok(domReadyHandlers.length >= 1, "DOMContentLoaded handler must be registered");

  // Trigger startup lifecycle
  domReadyHandlers.forEach((fn) => fn());

  // Both Tauri event listeners must be registered BEFORE any invokeBackend call from loadInitialData()
  const listenRevealIdx = eventTimeline.indexOf("listen:chronokeep://window-revealed");
  const listenAlreadyIdx = eventTimeline.indexOf("listen:chronokeep://already-running");
  const firstInvokeIdx = eventTimeline.findIndex((e) => e.startsWith("invoke:"));

  assert.ok(listenRevealIdx !== -1, "chronokeep://window-revealed listener must be registered");
  assert.ok(listenAlreadyIdx !== -1, "chronokeep://already-running listener must be registered");
  assert.ok(firstInvokeIdx !== -1, "loadInitialData must invoke backend commands");
  assert.ok(
    listenRevealIdx < firstInvokeIdx && listenAlreadyIdx < firstInvokeIdx,
    `Expected both Tauri listeners before first invoke, got timeline: ${JSON.stringify(eventTimeline)}`
  );

  // Fire chronokeep://already-running in en-US
  const alreadyHandler = tauriListeners.get("chronokeep://already-running");
  assert.equal(typeof alreadyHandler, "function");
  alreadyHandler();

  assert.equal(toastEl.classList.contains("show"), true);
  assert.equal(toastEl.textContent, "ChronoKeep is already running.");
  assert.equal(scheduledTimeouts[scheduledTimeouts.length - 1].ms, 3500);

  // Switch active locale to pt-BR and fire again
  sandbox.window.ChronoI18n.setLocale("pt-BR");
  alreadyHandler();

  assert.equal(toastEl.classList.contains("show"), true);
  assert.equal(toastEl.textContent, "O ChronoKeep já está em execução.");

  // Firing the timeout dismisses the toast cleanly
  const lastTimer = scheduledTimeouts[scheduledTimeouts.length - 1];
  lastTimer.fn();
  assert.equal(toastEl.classList.contains("show"), false);
});

test("chronokeep://window-revealed remains wired and unlocks deferred minimized onboarding", async () => {
  const { tauriListeners, docListeners, sysInfo, getOnboardingOpenCalls } = createAppSandbox({
    initialLang: "pt-BR",
  });

  const domReadyHandlers = docListeners.get("DOMContentLoaded") || [];
  domReadyHandlers.forEach((fn) => fn());

  // Wait for initial Promise.all([loadInitialData(), get_launch_mode]) microtasks to settle
  await new Promise((resolve) => setImmediate(resolve));
  await new Promise((resolve) => setImmediate(resolve));

  // Started minimized and not revealed -> wizard must be deferred, not opened yet
  assert.equal(getOnboardingOpenCalls().length, 0);

  // Primary instance receives tray/single-instance reveal event
  sysInfo.window_revealed = true;
  const revealHandler = tauriListeners.get("chronokeep://window-revealed");
  assert.equal(typeof revealHandler, "function");
  revealHandler();

  await new Promise((resolve) => setImmediate(resolve));
  await new Promise((resolve) => setImmediate(resolve));

  assert.equal(
    getOnboardingOpenCalls().length,
    1,
    "chronokeep://window-revealed must unlock deferred minimized onboarding"
  );
  assert.equal(getOnboardingOpenCalls()[0].mode, "auto");
});
