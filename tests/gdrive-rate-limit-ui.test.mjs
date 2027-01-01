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

function makeMockElement(id = "", tagName = "div") {
  const classes = new Set();
  const attrs = new Map();
  const listeners = new Map();
  const children = [];

  const el = {
    id,
    tagName: tagName.toUpperCase(),
    innerHTML: "",
    textContent: "",
    value: "",
    src: "",
    alt: "",
    disabled: false,
    title: "",
    naturalWidth: 100,
    style: {
      setProperty(k, v) {
        this[k] = v;
      },
    },
    dataset: {},
    parentElement: null,
    children,
    get className() {
      return Array.from(classes).join(" ");
    },
    set className(val) {
      classes.clear();
      for (const cls of String(val || "").split(/\s+/).filter(Boolean)) {
        classes.add(cls);
      }
    },
    classList: {
      add(...cls) {
        for (const c of cls) if (c) classes.add(c);
      },
      remove(...cls) {
        for (const c of cls) classes.delete(c);
      },
      toggle(c, force) {
        if (force === undefined) {
          if (classes.has(c)) {
            classes.delete(c);
            return false;
          }
          classes.add(c);
          return true;
        }
        if (force) classes.add(c);
        else classes.delete(c);
        return Boolean(force);
      },
      contains(c) {
        return classes.has(c);
      },
    },
    setAttribute(k, v) {
      attrs.set(String(k), String(v));
    },
    getAttribute(k) {
      return attrs.has(String(k)) ? attrs.get(String(k)) : null;
    },
    removeAttribute(k) {
      attrs.delete(String(k));
    },
    appendChild(child) {
      child.parentElement = el;
      children.push(child);
      return child;
    },
    querySelector(sel) {
      if (sel === "span[data-i18n]" || sel === "span") {
        return children.find((c) => c.tagName === "SPAN") || null;
      }
      if (sel === "h3") {
        return children.find((c) => c.tagName === "H3") || null;
      }
      return null;
    },
    querySelectorAll() {
      return [];
    },
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    removeEventListener(type, fn) {
      if (!listeners.has(type)) return;
      listeners.set(
        type,
        listeners.get(type).filter((f) => f !== fn)
      );
    },
    dispatchEvent(evt) {
      const list = listeners.get(evt.type) || [];
      for (const fn of list) fn(evt);
    },
    click() {
      if (el.disabled) return;
      if (typeof el.onclick === "function") el.onclick({ target: el });
      el.dispatchEvent({ type: "click", target: el });
    },
  };
  return el;
}

function createRateLimitSandbox({ invokeImpl, initialNow = 1_798_800_000_000 } = {}) {
  let fakeNow = initialNow;
  const scheduledTimeouts = new Map();
  const scheduledIntervals = new Map();
  let nextTimerId = 1;

  const elements = new Map([
    ["page-games", makeMockElement("page-games")],
    ["games-cloud-status-banner", makeMockElement("games-cloud-status-banner")],
    ["home-gdrive-discovery-banner", makeMockElement("home-gdrive-discovery-banner")],
    ["provider-gdrive-discovery-banner", makeMockElement("provider-gdrive-discovery-banner")],
    ["games-refresh-indicator", makeMockElement("games-refresh-indicator")],
    ["games-refresh-indicator-text", makeMockElement("games-refresh-indicator-text")],
    ["btn-refresh-games", makeMockElement("btn-refresh-games", "button")],
    ["btn-refresh-games-metadata", makeMockElement("btn-refresh-games-metadata", "button")],
    ["games-grid", makeMockElement("games-grid")],
    ["games-list-view", makeMockElement("games-list-view")],
    ["games-table-tbody", makeMockElement("games-table-tbody")],
    ["games-loading-state", makeMockElement("games-loading-state")],
    ["games-empty-state", makeMockElement("games-empty-state")],
    ["games-empty-desc", makeMockElement("games-empty-desc")],
    ["games-empty-actions", makeMockElement("games-empty-actions")],
    ["games-cloud-account-filter-wrap", makeMockElement("games-cloud-account-filter-wrap")],
    ["games-cloud-account-select", makeMockElement("games-cloud-account-select")],
    ["games-count-tools", makeMockElement("games-count-tools")],
    ["games-count-official", makeMockElement("games-count-official")],
    ["games-count-cloud", makeMockElement("games-count-cloud")],
    ["games-count-all", makeMockElement("games-count-all")],
    ["btn-view-grid", makeMockElement("btn-view-grid", "button")],
    ["btn-view-list", makeMockElement("btn-view-list", "button")],
  ]);

  const refreshBtnSpan = makeMockElement("btn-refresh-games-label", "span");
  refreshBtnSpan.setAttribute("data-i18n", "games.btn_refresh_cloud");
  refreshBtnSpan.textContent = "Refresh Cloud";
  elements.get("btn-refresh-games").appendChild(refreshBtnSpan);

  const emptyH3 = makeMockElement("games-empty-h3", "h3");
  elements.get("games-empty-state").appendChild(emptyH3);
  elements.get("page-games").classList.add("active");

  const retryButton = makeMockElement("mock-retry-cloud-btn", "button");
  retryButton.setAttribute("data-games-cloud-action", "retry");
  retryButton.textContent = "Try Again";

  const detailRetryButton = makeMockElement("mock-detail-retry-btn", "button");
  detailRetryButton.setAttribute("data-detail-saves-action", "retry");
  detailRetryButton.textContent = "Try Again";

  const detailStatusEl = makeMockElement("detail-saves-status");
  detailStatusEl.querySelector = (sel) => {
    if (sel === '[data-detail-saves-action="retry"]') {
      return detailStatusEl.innerHTML.includes('data-detail-saves-action="retry"')
        ? detailRetryButton
        : null;
    }
    return null;
  };
  elements.set("detail-saves-status", detailStatusEl);
  elements.set("modal-game-detail", makeMockElement("modal-game-detail"));
  elements.set("detail-saves-list-wrap", makeMockElement("detail-saves-list-wrap"));
  elements.set("detail-saves-tbody", makeMockElement("detail-saves-tbody"));
  elements.set("detail-saves-cloud-pill", makeMockElement("detail-saves-cloud-pill"));
  elements.set("detail-saves-local-pill", makeMockElement("detail-saves-local-pill"));
  elements.set("btn-detail-refresh-saves", makeMockElement("btn-detail-refresh-saves", "button"));
  elements.set("btn-detail-download-cloud", makeMockElement("btn-detail-download-cloud", "button"));
  elements.set("btn-detail-download-cloud-label", makeMockElement("btn-detail-download-cloud-label", "span"));
  elements.set("detail-sync-banner", makeMockElement("detail-sync-banner"));
  elements.set("modal-detail-title", makeMockElement("modal-detail-title"));
  elements.set("detail-badge-appid", makeMockElement("detail-badge-appid"));
  elements.set("detail-badge-origin", makeMockElement("detail-badge-origin"));
  elements.set("detail-badge-account", makeMockElement("detail-badge-account"));
  elements.set("detail-cloud-status", makeMockElement("detail-cloud-status"));
  elements.set("detail-cloud-last-sync", makeMockElement("detail-cloud-last-sync"));
  elements.set("detail-cloud-icon-box", makeMockElement("detail-cloud-icon-box"));
  elements.set("detail-saves-count", makeMockElement("detail-saves-count"));
  elements.set("detail-saves-size", makeMockElement("detail-saves-size"));
  elements.set("detail-playtime-val", makeMockElement("detail-playtime-val"));
  elements.set("detail-last-played", makeMockElement("detail-last-played"));
  elements.set("detail-hero-banner", makeMockElement("detail-hero-banner"));
  elements.set("detail-hero-img", makeMockElement("detail-hero-img"));
  elements.get("modal-game-detail").style.display = "none";

  const invokeCalls = [];
  const storage = new Map();

  const documentMock = {
    visibilityState: "visible",
    documentElement: { setAttribute() {} },
    title: "",
    getElementById(id) {
      return elements.get(id) || null;
    },
    createElement(tag) {
      return makeMockElement("", tag);
    },
    querySelector(sel) {
      if (sel === '[data-games-cloud-action="retry"]') return retryButton;
      if (sel === '[data-detail-saves-action="retry"]') return detailRetryButton;
      return null;
    },
    querySelectorAll(sel) {
      if (sel === '[data-games-cloud-action="retry"]') return [retryButton];
      if (sel === '[data-detail-saves-action="retry"]') {
        return detailStatusEl.innerHTML.includes('data-detail-saves-action="retry"')
          ? [detailRetryButton]
          : [];
      }
      return [];
    },
    addEventListener() {},
    removeEventListener() {},
  };

  const FakeDate = class extends Date {
    constructor(...args) {
      if (args.length === 0) super(fakeNow);
      else super(...args);
    }
    static now() {
      return fakeNow;
    }
  };

  const sandbox = {
    console: {
      log() {},
      debug() {},
      info() {},
      error() {},
      warn() {},
    },
    navigator: { language: "en-US" },
    document: documentMock,
    CSS: { escape: (v) => String(v) },
    localStorage: {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
      removeItem: (k) => storage.delete(k),
    },
    setTimeout(fn, ms) {
      const id = nextTimerId++;
      scheduledTimeouts.set(id, { fn, runAt: fakeNow + Math.max(0, Number(ms) || 0) });
      return id;
    },
    clearTimeout(id) {
      scheduledTimeouts.delete(id);
    },
    setInterval(fn, ms) {
      const id = nextTimerId++;
      scheduledIntervals.set(id, { fn, every: Math.max(1, Number(ms) || 1), nextAt: fakeNow + Math.max(1, Number(ms) || 1) });
      return id;
    },
    clearInterval(id) {
      scheduledIntervals.delete(id);
    },
    Date: FakeDate,
    Intl,
    Promise,
    URL,
    URLSearchParams,
    encodeURIComponent,
    decodeURIComponent,
    JSON,
    Math,
    Number,
    String,
    Boolean,
    Array,
    Object,
    Map,
    Set,
    RegExp,
    Error,
  };

  sandbox.window = sandbox;
  sandbox.globalThis = sandbox;
  sandbox.window.addEventListener = () => {};
  sandbox.window.removeEventListener = () => {};
  sandbox.window.__TAURI__ = {
    core: {
      invoke: async (cmd, args) => {
        invokeCalls.push({ cmd, args });
        if (typeof invokeImpl === "function") {
          return await invokeImpl(cmd, args);
        }
        return null;
      },
    },
  };

  vm.createContext(sandbox);

  for (const fname of ["i18n.js", "games-catalog-store.js", "cloud-rate-limit.js", "app.js"]) {
    const src = fs.readFileSync(path.join(uiDir, fname), "utf8");
    vm.runInContext(src, sandbox, { filename: fname });
  }

  vm.runInContext(
    `
    appConfig.gdrive_connected = true;
    appConfig.steam_dir = "C:\\\\Steam";
    appConfig.vault_dir = "C:\\\\Vault";
    activeGameFilter = "cloud";
    setupGamesToolbarAndModals();
    `,
    sandbox
  );

  function advanceTime(ms) {
    fakeNow += ms;
    for (const [id, entry] of Array.from(scheduledTimeouts.entries())) {
      if (entry.runAt <= fakeNow) {
        scheduledTimeouts.delete(id);
        entry.fn();
      }
    }
    for (const [id, entry] of Array.from(scheduledIntervals.entries())) {
      if (!scheduledIntervals.has(id)) continue;
      if (entry.nextAt <= fakeNow) {
        entry.nextAt = fakeNow + entry.every;
        entry.fn();
      }
    }
  }

  return {
    sandbox,
    elements,
    refreshBtnSpan,
    retryButton,
    detailRetryButton,
    invokeCalls,
    advanceTime,
    getNow: () => fakeNow,
  };
}

// S-20 (AC-10): Localized banner with countdown, estimated resume time, and queued pending items
test("S-20: banner displays localized pause notice, countdown, resume time and pending count in pt-BR and en-US", async () => {
  const baseNow = 1_798_800_000_000;
  const resumeAtUnix = Math.floor((baseNow + 45_000) / 1000);
  const { sandbox, elements } = createRateLimitSandbox({
    initialNow: baseNow,
    invokeImpl: async (cmd) => {
      if (cmd === "get_gdrive_rate_limit_status") {
        return {
          paused: true,
          resume_at_unix: resumeAtUnix,
          remaining_secs: 45,
          remaining_ms: 45_000,
          streak: 2,
          reason: "rateLimitExceeded",
          source: "daemon",
          pending_count: 3,
          daemon_online: true,
        };
      }
      return null;
    },
  });

  sandbox.window.applyLanguage("pt-BR", true);
  await sandbox.window.syncCloudRateLimitFromBackend();

  const banner = elements.get("games-cloud-status-banner");
  assert.ok(banner.className.includes("is-rate-limited"));
  assert.equal(banner.style.display, "flex");
  assert.ok(banner.innerHTML.includes("Limite temporário do Google Drive"));
  assert.ok(banner.innerHTML.includes("45s"));
  assert.ok(banner.innerHTML.includes("3 item(ns) na fila"));

  // Verify English formatting as well
  sandbox.window.applyLanguage("en-US", true);
  assert.ok(banner.innerHTML.includes("Temporary Google Drive rate limit"));
  assert.ok(banner.innerHTML.includes("45s"));
  assert.ok(banner.innerHTML.includes("3 item(s) queued"));
});

// S-21 (AC-11 + Edge Case 2): Preserves cached cloud games and local tabs; first-open during pause hides empty state
test("S-21: preserves cached cloud games and local controls; first-open under pause shows clean pause state without empty error", async () => {
  const baseNow = 1_798_800_000_000;
  const { sandbox, elements, invokeCalls } = createRateLimitSandbox({
    initialNow: baseNow,
    invokeImpl: async (cmd) => {
      if (cmd === "get_gdrive_rate_limit_status") {
        return {
          paused: true,
          resume_at_unix: Math.floor((baseNow + 60_000) / 1000),
          remaining_secs: 60,
          remaining_ms: 60_000,
          streak: 1,
          reason: "rateLimitExceeded",
          source: "daemon",
          pending_count: 1,
          daemon_online: true,
        };
      }
      if (cmd === "discover_games_fast") {
        return {
          account_id: 182447275,
          games: [
            {
              app_id: 457140,
              name: "Oxygen Not Included",
              origin: "tools",
              is_installed: true,
              has_local_saves: true,
            },
          ],
        };
      }
      return null;
    },
  });

  sandbox.window.applyLanguage("en-US", true);

  // (b) First open of Cloud tab already during active pause (0 cached cloud games)
  await sandbox.window.syncCloudRateLimitFromBackend();
  const banner = elements.get("games-cloud-status-banner");
  const emptyEl = elements.get("games-empty-state");
  assert.equal(emptyEl.style.display, "none", "empty state must be hidden during active rate-limit pause");
  assert.ok(banner.className.includes("is-rate-limited"));
  assert.ok(
    banner.innerHTML.includes("Cloud data will load automatically as soon as the pause ends"),
    "first-open pause must display empty hint"
  );

  // (a) Seed cached cloud game + local game: both remain accessible while paused
  vm.runInContext(
    `
    gameCatalogStore.upsertGames([
      {
        account_id: 182447275,
        app_id: 570940,
        name: "Dark Souls",
        name_resolved: true,
        has_cloud_backup: true,
        cloud_details_state: "ready",
        cloud_file_count: 3,
      }
    ], { source: "cloud" });
    renderGamesCloudBanner();
    renderGamesCatalog();
    `,
    sandbox
  );
  const cloudGame = sandbox.window.gameCatalogStore.getGame("570940");
  assert.ok(cloudGame, "cached cloud game must remain preserved in store during pause");

  // Local tab refresh works without triggering discover_cloud_game_folders
  vm.runInContext(`activeGameFilter = "tools"; updateCloudRateLimitActionControls();`, sandbox);
  const refreshBtn = elements.get("btn-refresh-games");
  const metaBtn = elements.get("btn-refresh-games-metadata");
  assert.equal(refreshBtn.disabled, false, "Refresh button stays enabled on local tabs");
  assert.equal(metaBtn.disabled, false, "Refresh Metadata button stays 100% operable during pause");

  await sandbox.window.loadGamesCatalog({ force: true, silent: true });
  assert.equal(
    invokeCalls.filter((c) => c.cmd === "discover_cloud_game_folders").length,
    0,
    "loadGamesCatalog during pause must NOT hit discover_cloud_game_folders"
  );
});

// S-22 (AC-12 + Edge Case 4): Buttons disabled during pause, clicks blocked, auto-reenabled on expiry
test("S-22: cloud refresh and retry buttons lock during pause and re-enable automatically when pause expires", async () => {
  const baseNow = 1_798_800_000_000;
  const { sandbox, elements, retryButton, invokeCalls, advanceTime } = createRateLimitSandbox({
    initialNow: baseNow,
    invokeImpl: async (cmd) => {
      if (cmd === "get_gdrive_rate_limit_status") {
        return {
          paused: true,
          resume_at_unix: Math.floor((baseNow + 20_000) / 1000),
          remaining_secs: 20,
          remaining_ms: 20_000,
          streak: 1,
          reason: "rateLimitExceeded",
          source: "daemon",
          pending_count: 2,
          daemon_online: true,
        };
      }
      return { status: "empty", games: [] };
    },
  });

  // Pre-seed 1 cached cloud game so expiry doesn't immediately trigger auto-discovery
  vm.runInContext(
    `
    gameCatalogStore.upsertGames([
      { account_id: 111, app_id: 457140, name: "ONI", has_cloud_backup: true, cloud_details_state: "ready" }
    ], { source: "cloud" });
    `,
    sandbox
  );

  await sandbox.window.syncCloudRateLimitFromBackend();

  const refreshBtn = elements.get("btn-refresh-games");
  const banner = elements.get("games-cloud-status-banner");
  assert.equal(refreshBtn.disabled, true);
  assert.equal(refreshBtn.getAttribute("aria-disabled"), "true");
  assert.equal(retryButton.disabled, true);

  // Attempting to click refresh while paused must not call discover_cloud_game_folders
  refreshBtn.dispatchEvent({ type: "click", target: refreshBtn });
  assert.equal(
    invokeCalls.filter((c) => c.cmd === "discover_cloud_game_folders").length,
    0
  );

  // Advance clock past resume_at_unix -> auto re-enable without app restart
  advanceTime(21_000);

  assert.equal(refreshBtn.disabled, false, "Refresh button must auto re-enable when pause expires");
  assert.equal(refreshBtn.getAttribute("aria-disabled"), null);
  assert.equal(retryButton.disabled, false, "Retry button must auto re-enable when pause expires");
  assert.ok(!banner.className.includes("is-rate-limited"), "Pause banner must clear automatically");
});

// S-23 (Edge Case 3): Live language switch pt-BR <-> en-US updates banner, pending count, and button immediately
test("S-23: live language switch updates pause banner, pending count and waiting button immediately", async () => {
  const baseNow = 1_798_800_000_000;
  const { sandbox, elements, refreshBtnSpan } = createRateLimitSandbox({
    initialNow: baseNow,
    invokeImpl: async (cmd) => {
      if (cmd === "get_gdrive_rate_limit_status") {
        return {
          paused: true,
          resume_at_unix: Math.floor((baseNow + 30_000) / 1000),
          remaining_secs: 30,
          remaining_ms: 30_000,
          streak: 1,
          reason: "rateLimitExceeded",
          source: "gui",
          pending_count: 4,
          daemon_online: false,
        };
      }
      return null;
    },
  });

  sandbox.window.applyLanguage("en-US", true);
  await sandbox.window.syncCloudRateLimitFromBackend();

  const banner = elements.get("games-cloud-status-banner");
  const refreshBtn = elements.get("btn-refresh-games");
  assert.ok(banner.innerHTML.includes("Temporary Google Drive rate limit"));
  assert.ok(banner.innerHTML.includes("4 item(s) queued"));
  assert.ok(refreshBtnSpan.textContent.includes("Waiting cooldown (30s)"));
  assert.ok(refreshBtn.title.includes("Waiting cooldown (30s)"));

  // Switch live to pt-BR
  sandbox.window.applyLanguage("pt-BR", true);
  assert.ok(banner.innerHTML.includes("Limite temporário do Google Drive"));
  assert.ok(banner.innerHTML.includes("4 item(ns) na fila"));
  assert.ok(refreshBtnSpan.textContent.includes("Aguardando pausa (30s)"));
  assert.ok(refreshBtn.title.includes("Aguardando pausa (30s)"));
});

// S-24 (Edge Case 6 & 7): Network error stays distinct from rate limit; disconnected Drive never triggers pause/polling
test("S-24: network error does not trigger rate-limit banner and disconnected Drive never polls or shows pause", async () => {
  const { sandbox, elements, invokeCalls } = createRateLimitSandbox({
    invokeImpl: async (cmd) => {
      if (cmd === "discover_cloud_game_folders") {
        return {
          status: "error",
          account_mode: "none",
          active_local_account: 182447275,
          accounts_found: [],
          multiple_accounts: false,
          games_count: 0,
          ready_count: 0,
          pending_count: 0,
          saves_count: 0,
          total_bytes: 0,
          total_size_formatted: "0 B",
          from_cache: false,
          rate_limited: false,
          retry_after_ms: null,
          games: [],
          message: "Network offline",
          error: "network_error",
        };
      }
      return null;
    },
  });

  // 1) Network error (rate_limited=false) -> shows .is-error banner, NOT .is-rate-limited
  await sandbox.window.discoverCloudGamesAfterConnect({ force: true, silent: true });
  const banner = elements.get("games-cloud-status-banner");
  assert.ok(banner.className.includes("is-error"));
  assert.ok(!banner.className.includes("is-rate-limited"));
  assert.equal(elements.get("btn-refresh-games").disabled, false);

  // 2) Disconnected Google Drive -> syncCloudRateLimitFromBackend does NOT invoke backend and shows disconnected banner
  const callsBefore = invokeCalls.length;
  vm.runInContext(`appConfig.gdrive_connected = false;`, sandbox);
  const snap = await sandbox.window.syncCloudRateLimitFromBackend();
  assert.equal(snap, null);
  assert.equal(
    invokeCalls.length,
    callsBefore,
    "disconnected Drive must not poll get_gdrive_rate_limit_status"
  );
  vm.runInContext(`renderGamesCloudBanner();`, sandbox);
  assert.ok(!banner.className.includes("is-rate-limited"));
});

// S-25 (R10): 100% i18n key & placeholder parity, valid syntax, and script ordering in index.html
test("S-25: i18n parity with exact placeholders, valid JS syntax, and cloud-rate-limit.js loaded before app.js", () => {
  const i18nSrc = fs.readFileSync(path.join(uiDir, "i18n.js"), "utf8");
  const rlSrc = fs.readFileSync(path.join(uiDir, "cloud-rate-limit.js"), "utf8");
  const appSrc = fs.readFileSync(path.join(uiDir, "app.js"), "utf8");
  const htmlSrc = fs.readFileSync(path.join(uiDir, "index.html"), "utf8");

  assert.doesNotThrow(() => new vm.Script(i18nSrc, { filename: "i18n.js" }));
  assert.doesNotThrow(() => new vm.Script(rlSrc, { filename: "cloud-rate-limit.js" }));
  assert.doesNotThrow(() => new vm.Script(appSrc, { filename: "app.js" }));

  const rlTagIdx = htmlSrc.indexOf('<script src="cloud-rate-limit.js"></script>');
  const appTagIdx = htmlSrc.indexOf('<script src="app.js"></script>');
  assert.ok(rlTagIdx !== -1, "index.html must load cloud-rate-limit.js");
  assert.ok(appTagIdx !== -1 && rlTagIdx < appTagIdx, "cloud-rate-limit.js must load before app.js");

  const ctx = { window: {}, globalThis: {} };
  vm.createContext(ctx);
  vm.runInContext(i18nSrc, ctx, { filename: "i18n.js" });
  const locales = vm.runInContext("CHRONO_LOCALES", ctx);

  const requiredWithPlaceholders = {
    "games.cloud_rate_limit_desc_time": ["{seconds}", "{time}"],
    "games.cloud_rate_limit_pending_suffix": ["{count}"],
    "games.cloud_rate_limit_empty_hint": [],
    "games.btn_refresh_cloud_waiting": ["{seconds}"],
    "games.btn_retry_waiting": ["{seconds}"],
  };

  for (const [key, placeholders] of Object.entries(requiredWithPlaceholders)) {
    const enVal = locales["en-US"]?.[key];
    const ptVal = locales["pt-BR"]?.[key];
    assert.ok(typeof enVal === "string" && enVal.length > 0, `Missing en-US key: ${key}`);
    assert.ok(typeof ptVal === "string" && ptVal.length > 0, `Missing pt-BR key: ${key}`);
    for (const ph of placeholders) {
      assert.ok(enVal.includes(ph), `en-US key ${key} missing placeholder ${ph}`);
      assert.ok(ptVal.includes(ph), `pt-BR key ${key} missing placeholder ${ph}`);
    }
  }
});

// S-26 (R10 / S-20): New rate-limit CSS blocks contain ZERO hardcoded hex colors
test("S-26: new rate-limit styles in styles.css use CSS variables / rgba only with zero hardcoded hex colors", () => {
  const cssSrc = fs.readFileSync(path.join(uiDir, "styles.css"), "utf8");
  const startIdx = cssSrc.indexOf(".games-cloud-banner-meta");
  const endIdx = cssSrc.indexOf(".games-cloud-banner-actions", startIdx);
  assert.ok(startIdx !== -1 && endIdx !== -1, "new rate-limit CSS block must exist in styles.css");

  const block = cssSrc.slice(startIdx, endIdx);
  const hexMatches = block.match(/#[0-9a-fA-F]{3,8}\b/g) || [];
  assert.deepEqual(
    hexMatches,
    [],
    `Hardcoded hex colors are forbidden in new Fluent CSS blocks (R10 / S-20): found ${hexMatches.join(", ")}`
  );
  assert.ok(block.includes("var(--"), "new CSS blocks should rely on Fluent CSS custom properties");
});

// S-27: Opening game detail modal during active rate-limit pause avoids Drive calls, shows friendly localized notice, locks/re-enables modal controls, and passes skipCloudLookup for local-only games
test("S-27: detail modal under active pause blocks inspect/refresh, displays friendly localized notice, auto-reenables on expiry, and skips cloud lookup for local-only games", async () => {
  const baseNow = 1_798_800_000_000;
  const { sandbox, elements, detailRetryButton, invokeCalls, advanceTime } = createRateLimitSandbox({
    initialNow: baseNow,
    invokeImpl: async (cmd) => {
      if (cmd === "get_gdrive_rate_limit_status") {
        return {
          paused: true,
          resume_at_unix: Math.floor((baseNow + 25_000) / 1000),
          remaining_secs: 25,
          remaining_ms: 25_000,
          streak: 2,
          reason: "rateLimitExceeded",
          source: "gui",
          pending_count: 1,
          daemon_online: true,
        };
      }
      if (cmd === "get_game_save_details") {
        return {
          account_id: 182447275,
          app_id: 999999,
          cloud_fetch_status: "no_cloud_backup",
          cloud_error: null,
          cloud_change_number: 0,
          cloud_last_sync_ts: null,
          cloud_file_count: 0,
          cloud_total_bytes: 0,
          cloud_total_size_formatted: "0 B",
          cloud_files: [],
          local_change_number: 1,
          local_last_modified_ts: 1730000000,
          local_file_count: 1,
          local_total_bytes: 512,
          local_total_size_formatted: "512 B",
          local_files: [
            {
              filename: "local.sav",
              root_token: "",
              size: 512,
              size_formatted: "512 B",
              timestamp: 1730000000,
              sha1_hex: null,
            },
          ],
          restore_eligibility: "no_cloud_files",
        };
      }
      return null;
    },
  });

  sandbox.window.applyLanguage("pt-BR", true);

  // Seed cloud game 457140 (pending) + local-only game 999999
  vm.runInContext(
    `
    gameCatalogStore.upsertGames([
      {
        account_id: 182447275,
        app_id: 457140,
        name: "Oxygen Not Included",
        name_resolved: true,
        has_cloud_backup: true,
        details_state: "pending",
        saves_loaded: true,
        hero_loaded: true,
      }
    ], { source: "gdrive_cloud" });
    gameCatalogStore.upsertGames([
      {
        account_id: 182447275,
        app_id: 999999,
        name: "Local Only Game",
        name_resolved: true,
        origin: "tools",
        is_installed: true,
        has_local_saves: true,
        saves_loaded: true,
        hero_loaded: true,
      }
    ], { source: "local_fast" });
    `,
    sandbox
  );

  // Activate pause from backend
  await sandbox.window.syncCloudRateLimitFromBackend();

  // (a) Open modal for pending cloud game 457140 during active pause
  const callsBeforeModal = invokeCalls.length;
  sandbox.window.openGameDetailModal("457140");

  assert.equal(
    invokeCalls.slice(callsBeforeModal).filter((c) => c.cmd === "inspect_cloud_game_item").length,
    0,
    "opening pending cloud game modal during pause must NOT fire inspect_cloud_game_item"
  );
  assert.equal(
    invokeCalls.slice(callsBeforeModal).filter((c) => c.cmd === "get_game_save_details").length,
    0,
    "opening pending cloud game modal during pause must NOT fire get_game_save_details"
  );

  // (b) Friendly localized rate-limit notice (zero raw error code) + controls disabled
  const detailStatus = elements.get("detail-saves-status");
  const detailRefreshBtn = elements.get("btn-detail-refresh-saves");
  assert.ok(detailStatus.className.includes("is-rate-limited"));
  assert.ok(
    detailStatus.innerHTML.includes("O Google Drive limitou temporariamente"),
    `expected friendly pt-BR rate limit message, got: ${detailStatus.innerHTML}`
  );
  assert.ok(!detailStatus.innerHTML.includes("rate_limit_cooldown"));
  assert.equal(detailRefreshBtn.disabled, true, "#btn-detail-refresh-saves must be disabled during pause");
  assert.equal(detailRetryButton.disabled, true, "[data-detail-saves-action='retry'] must be disabled during pause");

  // (c) Advance clock past pause expiry -> controls re-enable automatically
  advanceTime(26_000);
  assert.equal(detailRefreshBtn.disabled, false, "#btn-detail-refresh-saves must auto re-enable after pause");
  assert.equal(detailRetryButton.disabled, false, "[data-detail-saves-action='retry'] must auto re-enable after pause");

  // (d) Opening local-only game modal when cloud catalog is already known passes skipCloudLookup: true
  const beforeLocalModal = invokeCalls.length;
  sandbox.window.openGameDetailModal("999999");
  await new Promise((r) => setImmediate(r));
  const detailCalls = invokeCalls
    .slice(beforeLocalModal)
    .filter((c) => c.cmd === "get_game_save_details");
  assert.equal(detailCalls.length, 1);
  assert.equal(
    detailCalls[0].args.skipCloudLookup,
    true,
    "local-only game modal must pass skipCloudLookup: true when cloud catalog is already known"
  );
});
