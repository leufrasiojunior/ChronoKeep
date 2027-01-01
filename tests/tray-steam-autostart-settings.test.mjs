import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const repoRoot = path.resolve(__dirname, "..");
const crGuiDir = path.join(repoRoot, "crates", "cr-gui");
const uiDir = path.join(crGuiDir, "ui");

function loadSources() {
  return {
    tauriConfSource: fs.readFileSync(path.join(crGuiDir, "tauri.conf.json"), "utf8"),
    cargoTomlSource: fs.readFileSync(path.join(crGuiDir, "Cargo.toml"), "utf8"),
    htmlSource: fs.readFileSync(path.join(uiDir, "index.html"), "utf8"),
    cssSource: fs.readFileSync(path.join(uiDir, "styles.css"), "utf8"),
    i18nSource: fs.readFileSync(path.join(uiDir, "i18n.js"), "utf8"),
    catalogStoreSource: fs.readFileSync(path.join(uiDir, "games-catalog-store.js"), "utf8"),
    appSource: fs.readFileSync(path.join(uiDir, "app.js"), "utf8"),
  };
}

function createFakeElement(id = "") {
  const classes = new Set();
  const listeners = new Map();
  const attrs = new Map();
  const el = {
    id,
    textContent: "",
    innerHTML: "",
    value: "",
    checked: false,
    disabled: false,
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
    dispatchEvent(type, extra = {}) {
      const handlers = listeners.get(type) || [];
      const evt = { type, target: el, preventDefault() {}, ...extra };
      for (const fn of handlers) {
        fn(evt);
      }
    },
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
    scrollIntoView() {},
    focus() {},
    click() {},
    appendChild() {},
    remove() {},
  };
  return el;
}

function createBehaviorSandbox({
  initialConfig = {},
  windowsAutostartResponses = [true],
  saveConfigSuccess = true,
} = {}) {
  const { i18nSource, catalogStoreSource, appSource } = loadSources();

  const elements = new Map();
  const docListeners = new Map();
  const winListeners = new Map();
  const tauriListeners = new Map();
  const saveConfigCalls = [];
  let autostartQueryCount = 0;

  const ensureEl = (id) => {
    if (!elements.has(id)) {
      elements.set(id, createFakeElement(id));
    }
    return elements.get(id);
  };

  // Pre-seed pages for querySelectorAll(".page")
  const pageHome = ensureEl("page-home");
  const pageSettings = ensureEl("page-settings");
  const pageLogs = ensureEl("page-logs");
  pageHome.classList.add("active");

  const configResponse = {
    steam_dir: "C:\\Program Files (x86)\\Steam",
    vault_dir: "C:\\Users\\Test\\Saved Games\\ChronoKeepVault",
    port: 39771,
    gdrive_connected: false,
    max_upload_mb: 512,
    theme: "dark",
    language: "pt-BR",
    backup_provider: "gdrive",
    debug_mode: false,
    notifications: true,
    guardian: true,
    minimize_to_tray: true,
    notify_close_to_tray: true,
    launch_gui_with_steam: true,
    autostart: false,
    update_channel: "stable",
    ...initialConfig,
  };

  const storage = new Map();
  storage.set("chronokeep_lang_pref", configResponse.language);

  const documentMock = {
    visibilityState: "visible",
    title: "",
    documentElement: createFakeElement("html"),
    body: createFakeElement("body"),
    getElementById: (id) => ensureEl(id),
    querySelector: () => null,
    querySelectorAll: (sel) => {
      if (sel === ".page") return [pageHome, pageSettings, pageLogs];
      return [];
    },
    createElement: (tag) => createFakeElement(tag),
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
  };

  const windowMock = {
    __TAURI__: {
      core: {
        invoke: async (cmd, args) => {
          if (cmd === "get_system_info") {
            return {
              steam_dir: configResponse.steam_dir,
              vault_dir: configResponse.vault_dir,
              opensteamtool_active: true,
              is_installed: true,
              version: "v1.1.0",
              gui_version: "v1.1.0",
              dll_version: "v1.1.0",
              daemon_version: "v1.1.0",
              os_locale: "pt-BR",
              legacy_bridge_detected: false,
              bridge_status: "valid",
              update_channel: "stable",
              installed_is_beta: false,
              onboarding_completed: true,
              started_minimized: false,
              window_revealed: true,
            };
          }
          if (cmd === "get_config") return { ...configResponse };
          if (cmd === "get_launch_mode") return "normal";
          if (cmd === "get_service_status") return { online: true, port: 39771 };
          if (cmd === "get_steam_api_key") return "";
          if (cmd === "set_steam_api_key") return { success: true, message: "OK" };
          if (cmd === "get_hidden_games") return [];
          if (cmd === "get_windows_autostart_state") {
            const idx = Math.min(autostartQueryCount, windowsAutostartResponses.length - 1);
            autostartQueryCount += 1;
            return windowsAutostartResponses[idx];
          }
          if (cmd === "save_config") {
            saveConfigCalls.push(structuredClone(args.cfg));
            return {
              success: saveConfigSuccess,
              message: saveConfigSuccess ? "Saved!" : "Registry write denied",
            };
          }
          return null;
        },
      },
      event: {
        listen: (eventName, handler) => {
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
  };

  const sandbox = {
    window: windowMock,
    self: windowMock,
    document: documentMock,
    navigator: {
      language: "pt-BR",
      languages: ["pt-BR"],
      clipboard: { writeText: async () => {} },
    },
    localStorage: {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
      removeItem: (k) => storage.delete(k),
    },
    console,
    setTimeout: () => 0,
    clearTimeout: () => {},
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
    ensureEl,
    docListeners,
    winListeners,
    tauriListeners,
    saveConfigCalls,
    getAutostartQueryCount: () => autostartQueryCount,
  };
}

async function flushMicrotasks(ticks = 6) {
  for (let i = 0; i < ticks; i += 1) {
    await new Promise((resolve) => setImmediate(resolve));
  }
}

test("app.js and i18n.js parse with valid JavaScript syntax", () => {
  const { i18nSource, appSource } = loadSources();
  assert.doesNotThrow(() => new vm.Script(i18nSource, { filename: "i18n.js" }));
  assert.doesNotThrow(() => new vm.Script(appSource, { filename: "app.js" }));
});

// S-18: tauri.conf.json sets main window visible: false and matches cr-gui Cargo.toml version
test("S-18: tauri.conf.json defines visible:false on main window and preserves version", () => {
  const { tauriConfSource, cargoTomlSource } = loadSources();
  const parsed = JSON.parse(tauriConfSource);
  const cargoVersionMatch = cargoTomlSource.match(/^version\s*=\s*"([^"]+)"/m);
  assert.ok(cargoVersionMatch, "crates/cr-gui/Cargo.toml must declare a package version");
  assert.equal(parsed.version, cargoVersionMatch[1]);
  assert.ok(Array.isArray(parsed.app?.windows) && parsed.app.windows.length >= 1);
  assert.equal(parsed.app.windows[0].title, "ChronoKeep");
  assert.equal(parsed.app.windows[0].visible, false);
});

// S-19: index.html DOM contracts for #settings-behavior-group and slider fix
test("S-19: index.html defines #settings-behavior-group in order with .slider switches and preserves onboarding reopen button", () => {
  const { htmlSource } = loadSources();

  assert.equal(
    htmlSource.includes("toggle-slider"),
    false,
    "index.html must not contain any legacy <span class=\"toggle-slider\">"
  );

  const settingsStart = htmlSource.indexOf('id="page-settings"');
  const settingsEnd = htmlSource.indexOf("</section>", settingsStart);
  assert.ok(settingsStart !== -1 && settingsEnd !== -1, "#page-settings section must exist");

  const settingsHtml = htmlSource.slice(settingsStart, settingsEnd);
  const behaviorGroupIdx = settingsHtml.indexOf('id="settings-behavior-group"');
  assert.ok(behaviorGroupIdx !== -1, "#settings-behavior-group must be inside #page-settings");

  const orderedIds = [
    'id="check-minimize-to-tray"',
    'id="row-notify-close-to-tray"',
    'id="check-notify-close-to-tray"',
    'id="check-launch-gui-with-steam"',
    'id="check-autostart"',
    'id="check-guardian"',
  ];

  let prevIdx = behaviorGroupIdx;
  for (const marker of orderedIds) {
    const idx = settingsHtml.indexOf(marker, prevIdx);
    assert.ok(idx > prevIdx, `Expected ${marker} inside #settings-behavior-group in order`);
    prevIdx = idx;
  }

  const reopenIdx = settingsHtml.indexOf('id="btn-reopen-onboarding-wizard"');
  assert.ok(reopenIdx !== -1, "#btn-reopen-onboarding-wizard must remain inside #page-settings");

  // Verify every toggle-switch inside #page-settings uses <span class="slider"></span>
  const switchBlocks = settingsHtml.match(/<label class="toggle-switch">[\s\S]*?<\/label>/g) || [];
  assert.ok(switchBlocks.length >= 6, `Expected at least 6 switches in #page-settings, got ${switchBlocks.length}`);
  for (const block of switchBlocks) {
    assert.ok(
      block.includes('<span class="slider"></span>'),
      `Every toggle-switch in #page-settings must use <span class="slider"></span>: ${block}`
    );
  }
});

// S-20: styles.css theme-safe rules for compound settings card, sub-row, and disabled switch
test("S-20: styles.css includes theme-safe compound settings & disabled switch rules without hardcoded hex backgrounds", () => {
  const { cssSource } = loadSources();

  const sectionMarker = "/* Compound Settings Card & Sub-row (Behavior & Startup) */";
  const sectionIdx = cssSource.indexOf(sectionMarker);
  assert.ok(sectionIdx !== -1, "Compound Settings Card CSS section must exist");

  const nextMajorIdx = cssSource.indexOf("/* ==========================================================================", sectionIdx);
  const behaviorCss = cssSource.slice(sectionIdx, nextMajorIdx === -1 ? undefined : nextMajorIdx);

  assert.ok(cssSource.includes(".toggle-switch input:disabled + .slider"));
  assert.ok(behaviorCss.includes(".settings-card-compound"));
  assert.ok(behaviorCss.includes(".settings-card-compound-main"));
  assert.ok(behaviorCss.includes(".settings-subrow"));
  assert.ok(behaviorCss.includes(".settings-subrow.is-disabled"));
  assert.ok(behaviorCss.includes("var(--card-bg)"));
  assert.ok(behaviorCss.includes("var(--bg-subtle)"));
  assert.ok(
    !behaviorCss.match(/background(?:-color)?:\s*#[0-9a-fA-F]{3,6}\b/),
    "Behavior & Startup CSS must not hardcode hex colors in background/background-color"
  );
});

// S-21: i18n.js 100% parity and decoupled Guardian copy
test("S-21: i18n.js has 100% en-US/pt-BR parity, covers all #settings-behavior-group keys, and decouples Guardian copy from tray", () => {
  const { htmlSource, i18nSource } = loadSources();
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
  const enKeys = Object.keys(locales["en-US"]).sort();
  const ptKeys = Object.keys(locales["pt-BR"]).sort();
  assert.deepEqual(enKeys, ptKeys, "en-US and pt-BR must have 100% key parity");

  // Extract every data-i18n attribute inside #settings-behavior-group
  const groupStart = htmlSource.indexOf('id="settings-behavior-group"');
  const groupEnd = htmlSource.indexOf("<!-- Settings Group: Assistente de Primeiro Uso -->", groupStart);
  assert.ok(groupStart !== -1 && groupEnd !== -1);
  const groupHtml = htmlSource.slice(groupStart, groupEnd);
  const keyMatches = [...groupHtml.matchAll(/data-i18n="([^"]+)"/g)].map((m) => m[1]);
  assert.ok(keyMatches.length >= 11, `Expected all behavior group i18n keys, found ${keyMatches.length}`);

  for (const key of keyMatches) {
    assert.equal(typeof locales["en-US"][key], "string", `Missing en-US key ${key}`);
    assert.equal(typeof locales["pt-BR"][key], "string", `Missing pt-BR key ${key}`);
    assert.ok(locales["en-US"][key].trim().length > 0, `Empty en-US value for ${key}`);
    assert.ok(locales["pt-BR"][key].trim().length > 0, `Empty pt-BR value for ${key}`);
  }

  // Guardian title & description must reflect Auto-Heal decoupled from tray minimization
  assert.equal(
    locales["en-US"]["settings.guardian_title"].toLowerCase().includes("tray"),
    false
  );
  assert.equal(
    locales["pt-BR"]["settings.guardian_title"].toLowerCase().includes("bandeja"),
    false
  );
  assert.equal(
    locales["en-US"]["settings.guardian_desc"].toLowerCase().includes("minimizes to tray"),
    false
  );
  assert.equal(
    locales["pt-BR"]["settings.guardian_desc"].toLowerCase().includes("minimiza para a bandeja"),
    false
  );
});

// S-22: Runtime app.js behavior for defaults, decoupling, Edge Case 4 preservation, and Edge Case 2 autostart refresh
test("S-22: app.js manages independent behavior toggles, preserves notify_close_to_tray across tray off/on, and refreshes Windows autostart state", async () => {
  const { sandbox, ensureEl, docListeners, winListeners, saveConfigCalls, getAutostartQueryCount } =
    createBehaviorSandbox({
      windowsAutostartResponses: [true, false],
    });

  // Boot app.js
  for (const fn of docListeners.get("DOMContentLoaded") || []) {
    fn();
  }
  await flushMicrotasks();

  const checkTray = ensureEl("check-minimize-to-tray");
  const rowNotify = ensureEl("row-notify-close-to-tray");
  const checkNotify = ensureEl("check-notify-close-to-tray");
  const checkSteamLaunch = ensureEl("check-launch-gui-with-steam");
  const checkGuardian = ensureEl("check-guardian");
  const checkAutostart = ensureEl("check-autostart");
  const pageSettings = ensureEl("page-settings");

  // 1. Defaults loaded cleanly
  assert.equal(checkTray.checked, true);
  assert.equal(checkNotify.checked, true);
  assert.equal(checkNotify.disabled, false);
  assert.equal(rowNotify.classList.contains("is-disabled"), false);
  assert.equal(checkSteamLaunch.checked, true);
  assert.equal(checkGuardian.checked, true);
  assert.equal(checkAutostart.checked, false);

  // 2. Edge Case 4: Silence close-to-tray notification, turn off tray, then turn tray back on
  checkNotify.checked = false;
  checkNotify.dispatchEvent("change");
  await flushMicrotasks();
  assert.equal(saveConfigCalls.at(-1).notify_close_to_tray, false);
  assert.equal(saveConfigCalls.at(-1).minimize_to_tray, true);

  // Turn off minimize_to_tray -> sub-row disabled & dimmed, guardian untouched, notify_close_to_tray preserved as false
  checkTray.checked = false;
  checkTray.dispatchEvent("change");
  await flushMicrotasks();
  assert.equal(checkNotify.disabled, true);
  assert.equal(rowNotify.classList.contains("is-disabled"), true);
  assert.equal(checkNotify.checked, false, "notify_close_to_tray checkbox value must be preserved when tray is turned off");
  assert.equal(checkGuardian.checked, true, "toggling tray must not alter guardian");
  assert.equal(saveConfigCalls.at(-1).minimize_to_tray, false);
  assert.equal(saveConfigCalls.at(-1).notify_close_to_tray, false);
  assert.equal(saveConfigCalls.at(-1).guardian, true);

  // Turn minimize_to_tray back on -> sub-row re-enabled and still unchecked (false)
  checkTray.checked = true;
  checkTray.dispatchEvent("change");
  await flushMicrotasks();
  assert.equal(checkNotify.disabled, false);
  assert.equal(rowNotify.classList.contains("is-disabled"), false);
  assert.equal(checkNotify.checked, false, "notify_close_to_tray=false must remain preserved after re-enabling tray");
  assert.equal(saveConfigCalls.at(-1).minimize_to_tray, true);
  assert.equal(saveConfigCalls.at(-1).notify_close_to_tray, false);

  // 3. Decoupling: toggling guardian off does not affect minimize_to_tray
  checkGuardian.checked = false;
  checkGuardian.dispatchEvent("change");
  await flushMicrotasks();
  assert.equal(checkTray.checked, true);
  assert.equal(saveConfigCalls.at(-1).guardian, false);
  assert.equal(saveConfigCalls.at(-1).minimize_to_tray, true);

  // 4. Steam auto-launch toggle persists independently
  checkSteamLaunch.checked = false;
  checkSteamLaunch.dispatchEvent("change");
  await flushMicrotasks();
  assert.equal(saveConfigCalls.at(-1).launch_gui_with_steam, false);

  // 5. Edge Case 2: Opening Settings queries get_windows_autostart_state -> updates #check-autostart to true
  assert.equal(getAutostartQueryCount(), 0);
  vm.runInContext('navigateToPage("settings");', sandbox);
  await flushMicrotasks();
  assert.equal(pageSettings.classList.contains("active"), true);
  assert.equal(getAutostartQueryCount(), 1);
  assert.equal(checkAutostart.checked, true);

  // Focus event while on Settings queries again -> reflects external disable in Task Manager (false)
  for (const fn of winListeners.get("focus") || []) {
    fn();
  }
  await flushMicrotasks();
  assert.equal(getAutostartQueryCount(), 2);
  assert.equal(checkAutostart.checked, false);

  // Navigating away to Home and firing focus does NOT redundantly query Windows autostart
  vm.runInContext('navigateToPage("home");', sandbox);
  await flushMicrotasks();
  for (const fn of winListeners.get("focus") || []) {
    fn();
  }
  await flushMicrotasks();
  assert.equal(getAutostartQueryCount(), 2);
});

test("chronokeep://tray-notice-consumed syncs appConfig.notify_close_to_tray and #check-notify-close-to-tray immediately", async () => {
  const { sandbox, ensureEl, docListeners, tauriListeners, saveConfigCalls } =
    createBehaviorSandbox();

  for (const fn of docListeners.get("DOMContentLoaded") || []) {
    fn();
  }
  await flushMicrotasks();

  const checkNotify = ensureEl("check-notify-close-to-tray");
  const checkGuardian = ensureEl("check-guardian");
  assert.equal(checkNotify.checked, true);

  const consumedHandler = tauriListeners.get("chronokeep://tray-notice-consumed");
  assert.equal(
    typeof consumedHandler,
    "function",
    "chronokeep://tray-notice-consumed listener must be registered on startup"
  );

  // Simulate backend consuming the one-time close-to-tray notification
  consumedHandler();
  assert.equal(checkNotify.checked, false);
  assert.equal(vm.runInContext("appConfig.notify_close_to_tray", sandbox), false);

  // Subsequent save of another setting must keep notify_close_to_tray=false
  checkGuardian.checked = false;
  checkGuardian.dispatchEvent("change");
  await flushMicrotasks();
  assert.equal(saveConfigCalls.at(-1).notify_close_to_tray, false);
});
