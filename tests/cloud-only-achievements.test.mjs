import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const repoRoot = path.resolve(__dirname, "..");
const uiDir = path.join(repoRoot, "crates", "cr-gui", "ui");

const {
  GAME_ORIGIN_FILTERS,
  WORKSPACE_TABS,
  isCloudOnlyGame,
  filterCatalogGamesForAchievements,
  createAchievementsManagerController,
} = require(path.join(uiDir, "achievements-manager.js"));

const { createGameCatalogStore } = require(path.join(uiDir, "games-catalog-store.js"));

// ---------------------------------------------------------------------------
// S-10: games-catalog-store preserves cloud_has_stats & local/installed classification
// ---------------------------------------------------------------------------
test("S-10: games-catalog-store propagates cloud_has_stats without overriding installed/local classification", () => {
  const store = createGameCatalogStore();

  // Seed 1 installed local game (232090) and 1 cloud-only game (555100 with has_stats=true)
  // and 1 cloud-only saves-only game (555200 with has_stats=false)
  store.upsertGames(
    [
      {
        app_id: 232090,
        account_id: 1001,
        name: "Killing Floor 2",
        origin: "tools",
        is_installed: true,
        file_count: 2,
        total_bytes: 4096,
      },
    ],
    { source: "local_scan" }
  );

  store.upsertGames(
    [
      {
        app_id: 232090,
        account_id: 1001,
        folder_id: "f_232090",
        name: "Killing Floor 2",
        has_stats: true,
        details_state: "ready",
        file_count: 2,
        total_bytes: 4096,
      },
      {
        app_id: 555100,
        account_id: 1001,
        folder_id: "f_555100",
        name: "Cloud RPG",
        has_stats: true,
        details_state: "ready",
        file_count: 4,
        total_bytes: 8192,
      },
      {
        app_id: 555200,
        account_id: 1001,
        folder_id: "f_555200",
        name: "Saves Only Adventure",
        has_stats: false,
        details_state: "ready",
        file_count: 1,
        total_bytes: 1024,
      },
    ],
    { source: "gdrive_cloud" }
  );

  const all = store.getAllGames();
  const localAndCloud = all.find((g) => g.app_id === 232090);
  const cloudWithStats = all.find((g) => g.app_id === 555100);
  const cloudSavesOnly = all.find((g) => g.app_id === 555200);

  assert.ok(localAndCloud, "installed game must exist");
  assert.equal(localAndCloud.is_installed, true);
  assert.equal(localAndCloud.origin, "tools");
  assert.equal(localAndCloud.cloud_has_stats, true);
  assert.equal(
    isCloudOnlyGame(localAndCloud),
    false,
    "Installed game with cloud backup must NEVER be classified as cloud-only"
  );

  assert.ok(cloudWithStats, "cloud RPG must exist");
  assert.equal(cloudWithStats.is_installed, false);
  assert.equal(cloudWithStats.cloud_has_stats, true);
  assert.equal(isCloudOnlyGame(cloudWithStats), true);

  assert.ok(cloudSavesOnly, "saves-only cloud game must exist");
  assert.equal(cloudSavesOnly.cloud_has_stats, false);
  assert.equal(isCloudOnlyGame(cloudSavesOnly), true);

  // Edge Case: Reinstalling a previously cloud-only game locally transitions it out of cloud_only
  store.upsertGames(
    [
      {
        app_id: 555100,
        account_id: 1001,
        name: "Cloud RPG",
        origin: "tools",
        is_installed: true,
        file_count: 4,
        total_bytes: 8192,
      },
    ],
    { source: "local_scan" }
  );

  const reinstalled = store.getAllGames().find((g) => g.app_id === 555100);
  assert.equal(reinstalled.is_installed, true);
  assert.equal(reinstalled.origin, "tools");
  assert.equal(isCloudOnlyGame(reinstalled), false);
});

// ---------------------------------------------------------------------------
// S-11 (AC-01, AC-02, AC-12): Sidebar filter rules, multi-account, hidden, Valve system AppIDs
// ---------------------------------------------------------------------------
test("S-11 (AC-01, AC-02, AC-12): filterCatalogGamesForAchievements handles cloud filter, showAllGames, multi-account, hidden, and Valve system AppIDs", () => {
  const catalog = [
    { app_id: 232090, account_id: 1001, name: "Killing Floor 2", origin: "tools", is_installed: true, cloud_status: "synced" },
    { app_id: 730, account_id: 1001, name: "Counter-Strike 2", origin: "official", is_installed: true, cloud_status: "local_only" },
    { app_id: 555100, account_id: 1001, cloud_account_id: 1001, name: "Hollow Cloud", origin: "cloud", is_installed: false, cloud_status: "cloud_only" },
    { app_id: 555101, account_id: 1001, cloud_account_id: 1001, name: "Hidden Cloud", origin: "cloud", is_installed: false, cloud_status: "cloud_only" },
    { app_id: 555200, account_id: 2002, cloud_account_id: 2002, name: "Alt Account Cloud", origin: "cloud", is_installed: false, cloud_status: "cloud_only" },
    // Valve system AppIDs (R02 / AC-12) must always be excluded
    { app_id: 0, account_id: 1001, cloud_account_id: 1001, name: "Zero", origin: "cloud", is_installed: false, cloud_status: "cloud_only" },
    { app_id: 7, account_id: 1001, cloud_account_id: 1001, name: "Steam Shared", origin: "cloud", is_installed: false, cloud_status: "cloud_only" },
    { app_id: 760, account_id: 1001, cloud_account_id: 1001, name: "Screenshots", origin: "cloud", is_installed: false, cloud_status: "cloud_only" },
    { app_id: 241100, account_id: 1001, cloud_account_id: 1001, name: "Steam Controller", origin: "cloud", is_installed: false, cloud_status: "cloud_only" },
    { app_id: 241300, account_id: 1001, cloud_account_id: 1001, name: "Steam Input", origin: "cloud", is_installed: false, cloud_status: "cloud_only" },
  ];

  const hidden = new Set([555101]);

  // 1) Dedicated "cloud" filter shows only active account's cloud-only games even with showAllGames: false
  const cloudAcct1 = filterCatalogGamesForAchievements(catalog, {
    originFilter: GAME_ORIGIN_FILTERS.cloud,
    showAllGames: false,
    hiddenAppIds: hidden,
    activeAccountId: 1001,
  });
  assert.deepEqual(
    cloudAcct1.map((g) => g.app_id),
    [555100]
  );

  // 2) Switching cloudAccountFilter to account 2002 isolates strictly to 2002
  const cloudAcct2 = filterCatalogGamesForAchievements(catalog, {
    originFilter: GAME_ORIGIN_FILTERS.cloud,
    showAllGames: false,
    hiddenAppIds: hidden,
    cloudAccountFilter: "2002",
    activeAccountId: 1001,
  });
  assert.deepEqual(
    cloudAcct2.map((g) => g.app_id),
    [555200]
  );

  // 3) cloudAccountFilter: "all" shows non-hidden cloud-only games across accounts (still excluding Valve system AppIDs & installed)
  const cloudAllAccts = filterCatalogGamesForAchievements(catalog, {
    originFilter: GAME_ORIGIN_FILTERS.cloud,
    showAllGames: false,
    hiddenAppIds: hidden,
    cloudAccountFilter: "all",
    activeAccountId: 1001,
  });
  assert.deepEqual(
    cloudAllAccts.map((g) => g.app_id),
    [555100, 555200]
  );

  // 4) Returning to tools with showAllGames: false hides cloud-only again (AC-02 preservation)
  const backToToolsOff = filterCatalogGamesForAchievements(catalog, {
    originFilter: GAME_ORIGIN_FILTERS.tools,
    showAllGames: false,
    hiddenAppIds: hidden,
    activeAccountId: 1001,
  });
  assert.deepEqual(
    backToToolsOff.map((g) => g.app_id),
    [232090]
  );

  // 5) showAllGames: true in tools includes active account's cloud-only games
  const toolsOn = filterCatalogGamesForAchievements(catalog, {
    originFilter: GAME_ORIGIN_FILTERS.tools,
    showAllGames: true,
    hiddenAppIds: hidden,
    activeAccountId: 1001,
  });
  assert.deepEqual(
    toolsOn.map((g) => g.app_id),
    [232090, 555100]
  );

  // 6) Official NEVER includes cloud-only games even with showAllGames: true (R02)
  const officialOn = filterCatalogGamesForAchievements(catalog, {
    originFilter: GAME_ORIGIN_FILTERS.official,
    showAllGames: true,
    hiddenAppIds: hidden,
    activeAccountId: 1001,
  });
  assert.deepEqual(
    officialOn.map((g) => g.app_id),
    [730]
  );

  // 7) Search query combined with cloud filter
  const searchCloud = filterCatalogGamesForAchievements(catalog, {
    originFilter: GAME_ORIGIN_FILTERS.cloud,
    searchQuery: "hollow",
    hiddenAppIds: hidden,
    cloudAccountFilter: "all",
  });
  assert.deepEqual(
    searchCloud.map((g) => g.app_id),
    [555100]
  );
});

// ---------------------------------------------------------------------------
// S-12 (AC-04, AC-07, Edge Case spoilers): Controller readOnly guards & spoiler interaction
// ---------------------------------------------------------------------------
test("S-12 (AC-04, AC-07): controller in readOnly mode blocks all mutations while preserving spoilers, search, and tab navigation", () => {
  const ctrl = createAchievementsManagerController();

  const gameMeta = {
    app_id: 555100,
    cloud_account_id: 1001,
    name: "Cloud RPG",
    origin: "cloud",
    is_installed: false,
    cloud_status: "cloud_only",
  };

  const payload = {
    app_id: 555100,
    account_id: 1001,
    is_official: false,
    origin: "cloud",
    read_only: true,
    cloud_only: true,
    cloud_backup_kind: "complete",
    from_cache: true,
    rate_limited: false,
    retry_after_ms: null,
    stats_updated_at: 1710000999,
    schema_status: "ok",
    data_source: "cloud_stats_json",
    achievements: [
      {
        name: "ACH_OPEN",
        display_name: "Collector",
        description: "Find 50 gems",
        icon: "https://example/open.jpg",
        icon_gray: "https://example/open_gray.jpg",
        unlocked: false,
        unlock_time: null,
        hidden: false,
        protected: false,
        permission: 0,
        stat_id: 80,
        bit: 0,
        progress: { stat_name: "STAT_GEMS", min: 0, max: 50, current_value: 25 },
      },
      {
        name: "ACH_SECRET",
        display_name: "Secret Ending",
        description: "Unlock the true ending",
        icon: "https://example/sec.jpg",
        icon_gray: "https://example/sec_gray.jpg",
        unlocked: false,
        unlock_time: null,
        hidden: true,
        protected: false,
        permission: 0,
        stat_id: 80,
        bit: 1,
        progress: null,
      },
    ],
    stats: [
      {
        stat_id: 1,
        api_name: "STAT_GEMS",
        display_name: "Gems",
        stat_type: "integer",
        current_value: 25,
        min_val: 0,
        max_val: 50,
        default_val: 0,
        increment_only: false,
        protected: false,
        permission: 0,
      },
    ],
  };

  const st = ctrl.loadGame(gameMeta, payload);
  assert.equal(st.readOnly, true);
  assert.equal(st.cloudOnly, true);
  assert.equal(st.cloudBackupKind, "complete");
  assert.equal(st.fromCache, true);
  assert.equal(st.statsUpdatedAt, 1710000999);
  assert.equal(st.visibleStats[0].isReadOnly, true);

  // All mutations must be strictly blocked with cloud_only_read_only
  assert.deepEqual(ctrl.toggleAchievement("ACH_OPEN"), {
    changed: false,
    blockedReason: "cloud_only_read_only",
  });
  assert.equal(ctrl.selectAllVisible().blockedReason, "cloud_only_read_only");
  assert.equal(ctrl.deselectAllVisible().blockedReason, "cloud_only_read_only");
  assert.equal(ctrl.setStatValue("STAT_GEMS", "50").blockedReason, "cloud_only_read_only");
  assert.equal(ctrl.prepareFillTargetForAchievement("ACH_OPEN").reason, "cloud_only_read_only");
  assert.equal(ctrl.evaluateSavePreconditions({ pendingCount: 1 }).reason, "cloud_only_read_only");
  assert.equal(ctrl.evaluateStatsSavePreconditions().reason, "cloud_only_read_only");
  assert.equal(ctrl.evaluateResetPreconditions({ confirmed: true }).reason, "cloud_only_read_only");
  assert.equal(ctrl.hasUnsavedChanges(), false);

  // Spoilers must still reveal & hide individually and globally in readOnly mode (Edge Case)
  let secretItem = ctrl.getState().visibleItems.find((a) => a.name === "ACH_SECRET");
  assert.equal(secretItem.spoilerMasked, true);

  ctrl.toggleAchievementSpoiler("ACH_SECRET");
  secretItem = ctrl.getState().visibleItems.find((a) => a.name === "ACH_SECRET");
  assert.equal(secretItem.spoilerMasked, false);

  ctrl.toggleAchievementSpoiler("ACH_SECRET");
  secretItem = ctrl.getState().visibleItems.find((a) => a.name === "ACH_SECRET");
  assert.equal(secretItem.spoilerMasked, true);

  ctrl.toggleGlobalRevealHidden();
  secretItem = ctrl.getState().visibleItems.find((a) => a.name === "ACH_SECRET");
  assert.equal(secretItem.spoilerMasked, false);
  assert.equal(ctrl.hasUnsavedChanges(), false);

  // Read-only navigation to stats tab works
  ctrl.focusStatInStatsTab("STAT_GEMS");
  assert.equal(ctrl.getState().activeTab, WORKSPACE_TABS.stats);
  assert.equal(ctrl.getState().focusedStatName, "STAT_GEMS");
});

// ---------------------------------------------------------------------------
// S-13 (AC-13): i18n.js full parity between en-US and pt-BR for all N9 keys
// ---------------------------------------------------------------------------
test("S-13 (AC-13): i18n.js has complete en-US and pt-BR parity for all N9 cloud-only keys", () => {
  const i18nSource = fs.readFileSync(path.join(uiDir, "i18n.js"), "utf8");
  const ctx = { window: {}, globalThis: {}, localStorage: { getItem: () => null, setItem: () => {} } };
  vm.createContext(ctx);
  vm.runInContext(i18nSource, ctx);

  const locales = ctx.window.ChronoI18n.LOCALES;
  const en = locales["en-US"];
  const pt = locales["pt-BR"];
  assert.ok(en && pt, "Both en-US and pt-BR locales must exist");

  const n9Keys = [
    "achievements.toggle_cloud",
    "achievements.badge_cloud",
    "achievements.badge_cloud_readonly",
    "achievements.cloud_readonly_banner_title",
    "achievements.cloud_readonly_banner_desc",
    "achievements.cloud_partial_banner_title",
    "achievements.cloud_partial_banner_desc",
    "achievements.cloud_saves_only_title",
    "achievements.cloud_saves_only_desc",
    "achievements.cloud_loading",
    "achievements.cloud_rate_limit_title",
    "achievements.cloud_rate_limit_desc",
    "achievements.cloud_empty_not_connected",
    "achievements.cloud_empty_no_games",
    "achievements.cloud_retry_btn",
    "achievements.cloud_error_title",
    "achievements.cloud_account_filter_label",
    "achievements.status_unlocked",
    "achievements.status_locked",
    "achievements.btn_view_cloud_achievements",
  ];

  const extractPlaceholders = (s) => (String(s).match(/\{[a-zA-Z0-9_]+\}/g) || []).sort();

  for (const key of n9Keys) {
    assert.equal(typeof en[key], "string", `en-US missing key ${key}`);
    assert.equal(typeof pt[key], "string", `pt-BR missing key ${key}`);
    assert.ok(en[key].trim().length > 0, `en-US key ${key} must be non-empty`);
    assert.ok(pt[key].trim().length > 0, `pt-BR key ${key} must be non-empty`);
    assert.deepEqual(
      extractPlaceholders(en[key]),
      extractPlaceholders(pt[key]),
      `Placeholder mismatch for ${key}`
    );
  }
});

// ---------------------------------------------------------------------------
// S-14 (AC-02, AC-12): index.html DOM contracts for N9 sidebar controls
// ---------------------------------------------------------------------------
test("S-14 (AC-02, AC-12): index.html exposes cloud origin toggle and Steam profile selector", () => {
  const html = fs.readFileSync(path.join(uiDir, "index.html"), "utf8");
  assert.ok(
    html.includes('data-origin="cloud"') && html.includes('data-i18n="achievements.toggle_cloud"'),
    "Dedicated cloud origin toggle button missing in index.html"
  );
  assert.ok(
    html.includes('id="ach-page-cloud-account-wrap"'),
    "#ach-page-cloud-account-wrap missing in index.html"
  );
  assert.ok(
    html.includes('id="ach-page-cloud-account-select"'),
    "#ach-page-cloud-account-select missing in index.html"
  );
  assert.ok(
    html.includes('data-i18n="achievements.cloud_account_filter_label"'),
    "Steam profile filter label i18n attribute missing"
  );
});

// ---------------------------------------------------------------------------
// S-15 (AC-13): styles.css N9 section uses 2x2 grid, exposed classes, theme vars, ZERO hardcoded hex
// ---------------------------------------------------------------------------
test("S-15 (AC-13): styles.css N9 block defines 2x2 origin toggle, all N9 classes, and zero hardcoded hex colors", () => {
  const css = fs.readFileSync(path.join(uiDir, "styles.css"), "utf8");

  assert.ok(
    /\.ach-page-origin-toggle\s*\{[^}]*grid-template-columns:\s*repeat\(2,\s*minmax\(0,\s*1fr\)\)\s*;/s.test(
      css
    ),
    ".ach-page-origin-toggle must use 2x2 grid layout repeat(2, minmax(0, 1fr))"
  );

  const startIdx = css.indexOf("N9: Cloud-Only Achievements");
  const endIdx = css.indexOf("/* === End N9 === */");
  assert.ok(startIdx !== -1 && endIdx > startIdx, "N9 CSS block markers must exist");

  const n9Block = css.slice(startIdx, endIdx);
  const hexMatches = n9Block.match(/#[0-9a-fA-F]{3,8}\b/g);
  assert.equal(
    hexMatches,
    null,
    `N9 CSS block must contain ZERO hardcoded hex colors, found: ${JSON.stringify(hexMatches)}`
  );

  const requiredClasses = [
    ".ach-badge-origin.cloud",
    ".ach-mode-badge.readonly-cloud",
    ".ach-page-cloud-account-row",
    ".ach-page-cloud-account-select",
    ".ach-item-readonly",
    ".ach-readonly-status-pill",
    ".stat-readonly-value-box",
    ".ach-cloud-saves-only-state",
    ".ach-cloud-partial-banner",
    ".ach-cloud-rate-limit-state",
  ];
  for (const cls of requiredClasses) {
    assert.ok(n9Block.includes(cls), `Missing N9 CSS selector: ${cls}`);
  }
});

// ---------------------------------------------------------------------------
// S-16 (AC-01..AC-11, Edge Cases): app.js integration sandbox tests
// ---------------------------------------------------------------------------
function createMockEl(id = "") {
  const classes = new Set();
  const attrs = new Map();
  const listeners = new Map();
  return {
    id,
    innerHTML: "",
    textContent: "",
    value: "",
    checked: false,
    title: "",
    style: { display: "" },
    dataset: {},
    className: "",
    classList: {
      add: (...c) => c.forEach((x) => classes.add(x)),
      remove: (...c) => c.forEach((x) => classes.delete(x)),
      contains: (c) => classes.has(c),
      toggle: (c, f) => {
        if (f === undefined) {
          if (classes.has(c)) classes.delete(c);
          else classes.add(c);
        } else if (f) {
          classes.add(c);
        } else {
          classes.delete(c);
        }
      },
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
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    removeEventListener() {},
    querySelector: () => null,
    querySelectorAll: () => [],
    contains: () => false,
    closest: () => null,
    focus() {},
    click() {},
    appendChild() {},
    remove() {},
  };
}

function buildAppIntegrationSandbox(invokeHandler) {
  const i18nSource = fs.readFileSync(path.join(uiDir, "i18n.js"), "utf8");
  const storeSource = fs.readFileSync(path.join(uiDir, "games-catalog-store.js"), "utf8");
  const achMgrSource = fs.readFileSync(path.join(uiDir, "achievements-manager.js"), "utf8");
  const rateLimitSource = fs.readFileSync(path.join(uiDir, "cloud-rate-limit.js"), "utf8");
  const appSource = fs.readFileSync(path.join(uiDir, "app.js"), "utf8");

  const elements = new Map();
  const getEl = (id) => {
    if (!elements.has(id)) elements.set(id, createMockEl(id));
    return elements.get(id);
  };

  const invokeCalls = [];
  const storage = new Map([["chronokeep_lang_pref", "pt-BR"]]);

  const docMock = {
    visibilityState: "visible",
    activeElement: null,
    documentElement: createMockEl("html"),
    body: createMockEl("body"),
    getElementById: getEl,
    querySelector: () => null,
    querySelectorAll: () => [],
    addEventListener() {},
    removeEventListener() {},
    createElement: (tag) => createMockEl(tag),
  };

  const sandbox = {
    console,
    Math,
    Date,
    JSON,
    Number,
    String,
    Boolean,
    Array,
    Object,
    Map,
    Set,
    Promise,
    Error,
    RegExp,
    Intl,
    parseInt,
    parseFloat,
    isNaN,
    isFinite,
    encodeURIComponent,
    decodeURIComponent,
    setTimeout: (fn) => {
      return 1;
    },
    clearTimeout() {},
    setInterval: () => 1,
    clearInterval() {},
    requestAnimationFrame: (fn) => fn(),
    CSS: { escape: (s) => String(s) },
    navigator: { language: "pt-BR", clipboard: { writeText: async () => {} } },
    localStorage: {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
      removeItem: (k) => storage.delete(k),
    },
    document: docMock,
    __TAURI__: {
      core: {
        invoke: async (cmd, args) => {
          invokeCalls.push({ cmd, args });
          if (typeof invokeHandler === "function") {
            return invokeHandler(cmd, args);
          }
          return null;
        },
      },
      event: {
        listen: async () => () => {},
      },
    },
  };
  sandbox.window = sandbox;
  sandbox.globalThis = sandbox;
  sandbox.self = sandbox;

  vm.createContext(sandbox);
  vm.runInContext(i18nSource, sandbox, { filename: "i18n.js" });
  vm.runInContext(storeSource, sandbox, { filename: "games-catalog-store.js" });
  vm.runInContext(achMgrSource, sandbox, { filename: "achievements-manager.js" });
  vm.runInContext(rateLimitSource, sandbox, { filename: "cloud-rate-limit.js" });
  vm.runInContext(appSource, sandbox, { filename: "app.js" });

  return { sandbox, elements, getEl, invokeCalls };
}

test("S-16 (AC-01..AC-11, Edge Cases): app.js routes cloud-only modal -> page, guards race conditions via loadSeq, renders all read-only states without mutation controls, and makes 0 list HTTP calls", async () => {
  let resolveGameA;
  const gameAPromise = new Promise((r) => {
    resolveGameA = r;
  });

  const { sandbox, getEl, invokeCalls } = buildAppIntegrationSandbox(async (cmd, args) => {
    if (cmd === "get_cloud_only_achievements") {
      if (args.appId === 555100) {
        return gameAPromise;
      }
      if (args.appId === 555200) {
        return {
          app_id: 555200,
          account_id: 1001,
          is_official: false,
          origin: "cloud",
          read_only: true,
          cloud_only: true,
          cloud_backup_kind: "complete",
          from_cache: true,
          schema_status: "ok",
          data_source: "cloud_stats_json",
          total: 1,
          unlocked: 1,
          achievements: [
            {
              name: "ACH_B",
              display_name: "Conquista B",
              description: "Desc B",
              icon: "",
              icon_gray: "",
              unlocked: true,
              unlock_time: 1710000100,
              hidden: false,
              protected: false,
              permission: 0,
              stat_id: 80,
              bit: 0,
              progress: { stat_name: "STAT_B", min: 0, max: 10, current_value: 10 },
            },
          ],
          stats: [
            {
              stat_id: 1,
              api_name: "STAT_B",
              display_name: "Stat B",
              stat_type: "integer",
              current_value: 10,
              min_val: 0,
              max_val: 10,
              default_val: 0,
              increment_only: false,
              protected: false,
              permission: 0,
            },
          ],
          error: null,
        };
      }
      if (args.appId === 555300) {
        return {
          app_id: 555300,
          account_id: 1001,
          is_official: false,
          origin: "cloud",
          read_only: true,
          cloud_only: true,
          cloud_backup_kind: "partial",
          schema_status: "cloud_partial",
          data_source: "cloud_stats_json",
          total: 1,
          unlocked: 1,
          achievements: [
            {
              name: "RAW_1",
              display_name: "RAW_1",
              description: "",
              icon: "",
              icon_gray: "",
              unlocked: true,
              unlock_time: 1710000200,
              hidden: false,
              protected: false,
              permission: 0,
              stat_id: 1,
              bit: 0,
              progress: null,
            },
          ],
          stats: [],
          error: null,
        };
      }
      if (args.appId === 555400) {
        return {
          app_id: 555400,
          account_id: 1001,
          is_official: false,
          origin: "cloud",
          read_only: true,
          cloud_only: true,
          cloud_backup_kind: "saves_only",
          schema_status: "cloud_saves_only",
          data_source: "cloud_stats_json",
          total: 0,
          unlocked: 0,
          achievements: [],
          stats: [],
          error: null,
        };
      }
      if (args.appId === 555500) {
        return {
          app_id: 555500,
          account_id: 1001,
          is_official: false,
          origin: "cloud",
          read_only: true,
          cloud_only: true,
          cloud_backup_kind: null,
          schema_status: "rate_limited",
          rate_limited: true,
          retry_after_ms: 20000,
          data_source: "cloud_stats_json",
          total: 0,
          unlocked: 0,
          achievements: [],
          stats: [],
          error: "Pausa temporária por limite de taxa (20s).",
        };
      }
    }
    return null;
  });

  // Preload catalog in store so hasLoadedOnce() is true -> 0 discovery calls on entering Achievements page
  vm.runInContext(
    `
    gameCatalogStore.upsertGames([
      { app_id: 555100, account_id: 1001, folder_id: "f1", name: "Game A", has_stats: true, details_state: "ready", file_count: 1 },
      { app_id: 555200, account_id: 1001, folder_id: "f2", name: "Game B", has_stats: true, details_state: "ready", file_count: 1 },
      { app_id: 555300, account_id: 1001, folder_id: "f3", name: "Partial Game", has_stats: true, details_state: "ready", file_count: 1 },
      { app_id: 555400, account_id: 1001, folder_id: "f4", name: "Saves Only Game", has_stats: false, details_state: "ready", file_count: 1 },
      { app_id: 555500, account_id: 1001, folder_id: "f5", name: "Rate Limited Game", has_stats: true, details_state: "ready", file_count: 1 },
    ], { source: "gdrive_cloud" });
    gameCatalogStore.markLoadedOnce();
    appConfig.gdrive_connected = true;
    activeLocalSteamAccount = 1001;
    `,
    sandbox
  );

  // 1) AC-09: Entering Achievements page, toggling showAllGames, switching filter & searching make 0 Drive list calls
  vm.runInContext(
    `
    onEnterAchievementsPage();
    achPageShowAllGames = true;
    renderAchievementsPageGamesList();
    achPageShowAllGames = false;
    achPageOriginFilter = "cloud";
    achPageGameSearch = "Game";
    renderAchievementsPageGamesList();
    `,
    sandbox
  );
  const discoveryCalls = invokeCalls.filter(
    (c) => c.cmd === "discover_cloud_game_folders" || c.cmd === "discover_cloud_games"
  );
  assert.equal(discoveryCalls.length, 0, "Listing/filtering/searching must trigger 0 Drive discovery calls");

  // 2) AC-03 + Edge Case Anti-Race: open Game A (slow), then immediately open Game B (fast), then resolve A late
  vm.runInContext(
    `
    achPageShowAllGames = false;
    achPageGameSearch = "";
    const gA = gameCatalogStore.getAllGames().find((g) => g.app_id === 555100);
    const gB = gameCatalogStore.getAllGames().find((g) => g.app_id === 555200);
    openCloudOnlyGameInAchievementsPage(gA);
    openCloudOnlyGameInAchievementsPage(gB);
    `,
    sandbox
  );

  // Wait for Game B promise to settle
  await new Promise((r) => setImmediate(r));

  // Now resolve delayed Game A response — MUST be discarded by achPageLoadSeq!
  resolveGameA({
    app_id: 555100,
    account_id: 1001,
    is_official: false,
    origin: "cloud",
    read_only: true,
    cloud_only: true,
    cloud_backup_kind: "complete",
    schema_status: "ok",
    total: 1,
    unlocked: 0,
    achievements: [
      {
        name: "ACH_A_STALE",
        display_name: "STALE_GAME_A",
        description: "",
        icon: "",
        icon_gray: "",
        unlocked: false,
        unlock_time: null,
        hidden: false,
        protected: false,
        permission: 0,
        stat_id: 1,
        bit: 0,
        progress: null,
      },
    ],
    stats: [],
    error: null,
  });
  await new Promise((r) => setImmediate(r));

  // Verify Game B is displayed (NOT stale Game A), achPageShowAllGames preserved as false, and ZERO mutation controls
  const wsHtml = getEl("ach-page-workspace").innerHTML;
  assert.ok(wsHtml.includes("Conquista B"), "Workspace must show Game B");
  assert.ok(!wsHtml.includes("STALE_GAME_A"), "Delayed Game A response must be discarded by loadSeq");
  assert.equal(vm.runInContext("achPageShowAllGames", sandbox), false, "achPageShowAllGames must remain untouched");
  assert.equal(vm.runInContext("achPageOriginFilter", sandbox), "cloud");
  assert.ok(wsHtml.includes("ach-cloud-readonly-banner"), "Read-only cloud banner must be rendered");
  assert.ok(wsHtml.includes("ach-mode-badge readonly-cloud"), "Read-only cloud badge must be rendered");
  assert.ok(wsHtml.includes("ach-readonly-status-pill"), "Read-only status pill must replace checkbox");
  assert.ok(!wsHtml.includes("ach-item-checkbox"), "Checkbox MUST NOT be rendered in readOnly mode");
  assert.ok(!wsHtml.includes("ach-pending-bar"), "Pending bar MUST NOT be rendered in readOnly mode");
  assert.ok(!wsHtml.includes("ach-act-select-visible"), "Batch select button MUST NOT be rendered");
  assert.ok(!wsHtml.includes("ach-act-deselect-visible"), "Batch deselect button MUST NOT be rendered");
  assert.ok(!wsHtml.includes("ach-act-reset-stats"), "Reset stats button MUST NOT be rendered");
  assert.ok(!wsHtml.includes("ach-act-fill-target"), "Fill target button MUST NOT be rendered");

  // Switch to Stats tab in readOnly mode -> stat-readonly-value-box present, NO stat-value-input or stats-pending-bar
  vm.runInContext(
    `
    pageAchievementsController.setActiveTab("stats");
    renderAchievementsWorkspace(document.getElementById("ach-page-workspace"), pageAchievementsController, { mode: "page", isCloudOnly: true });
    `,
    sandbox
  );
  const statsHtml = getEl("ach-page-workspace").innerHTML;
  assert.ok(statsHtml.includes("stat-readonly-value-box"), "Read-only stat value box must be rendered");
  assert.ok(!statsHtml.includes("stat-value-input"), "Editable stat input MUST NOT be rendered");
  assert.ok(!statsHtml.includes("stats-pending-bar"), "Stats pending bar MUST NOT be rendered");

  // 3) AC-05: Partial backup renders .ach-cloud-partial-banner + read-only banner
  vm.runInContext(
    `
    const gPartial = gameCatalogStore.getAllGames().find((g) => g.app_id === 555300);
    openCloudOnlyGameInAchievementsPage(gPartial);
    `,
    sandbox
  );
  await new Promise((r) => setImmediate(r));
  const partialHtml = getEl("ach-page-workspace").innerHTML;
  assert.ok(partialHtml.includes("ach-cloud-partial-banner"), "Partial backup banner must be rendered");
  assert.ok(partialHtml.includes("ach-cloud-readonly-banner"), "Read-only banner must accompany partial backup");

  // 4) AC-06: Saves-only backup renders .ach-cloud-saves-only-state WITHOUT .error styling
  vm.runInContext(
    `
    const gSaves = gameCatalogStore.getAllGames().find((g) => g.app_id === 555400);
    openCloudOnlyGameInAchievementsPage(gSaves);
    `,
    sandbox
  );
  await new Promise((r) => setImmediate(r));
  const savesOnlyHtml = getEl("ach-page-workspace").innerHTML;
  assert.ok(savesOnlyHtml.includes("ach-cloud-saves-only-state"), "Saves-only empty state must be rendered");
  assert.ok(!savesOnlyHtml.includes("ach-workspace-callout error"), "Saves-only must NOT render error callout");

  // 5) AC-11: Rate-limited cloud game renders .ach-cloud-rate-limit-state and updates cloudRateLimitController
  vm.runInContext(
    `
    const gRl = gameCatalogStore.getAllGames().find((g) => g.app_id === 555500);
    openCloudOnlyGameInAchievementsPage(gRl);
    `,
    sandbox
  );
  await new Promise((r) => setImmediate(r));
  const rlHtml = getEl("ach-page-workspace").innerHTML;
  assert.ok(rlHtml.includes("ach-cloud-rate-limit-state"), "Rate-limit friendly state must be rendered");
  assert.equal(
    vm.runInContext("isCloudRateLimitActive()", sandbox),
    true,
    "cloudRateLimitController must be synchronized on rate_limited response"
  );

  // 6) AC-03: Modal detail #btn-detail-open-achievements routes cloud-only -> openCloudOnlyGameInAchievementsPage
  //    and local installed -> openAchievementsModal
  vm.runInContext(
    `
    gameCatalogStore.upsertGames([
      { app_id: 232090, account_id: 1001, name: "Local Installed", origin: "tools", is_installed: true, file_count: 1 }
    ], { source: "local_scan" });
    let _calledCloudPage = [];
    let _calledLocalModal = [];
    const _origCloudPage = openCloudOnlyGameInAchievementsPage;
    const _origLocalModal = openAchievementsModal;
    openCloudOnlyGameInAchievementsPage = (g) => { _calledCloudPage.push(g.app_id); };
    openAchievementsModal = (g) => { _calledLocalModal.push(g.app_id); };

    const gCloudDetail = gameCatalogStore.getAllGames().find((g) => g.app_id === 555200);
    openGameDetailModal(gCloudDetail);
    document.getElementById("btn-detail-open-achievements").onclick();

    const gLocalDetail = gameCatalogStore.getAllGames().find((g) => g.app_id === 232090);
    openGameDetailModal(gLocalDetail);
    document.getElementById("btn-detail-open-achievements").onclick();

    openCloudOnlyGameInAchievementsPage = _origCloudPage;
    openAchievementsModal = _origLocalModal;
    globalThis.__n9ModalRouting = { cloud: _calledCloudPage, local: _calledLocalModal };
    `,
    sandbox
  );
  await new Promise((r) => setImmediate(r));
  assert.deepEqual(JSON.parse(JSON.stringify(sandbox.__n9ModalRouting)), {
    cloud: [555200],
    local: [232090],
  });

  // 7) Pre-PR #1: When rate-limit cooldown expires, Achievements workspace refresh/retry buttons re-enable
  assert.ok(
    rlHtml.includes('class="btn btn-secondary btn-sm ach-act-refresh" disabled'),
    "Retry/refresh button must start disabled during rate-limit pause"
  );
  vm.runInContext("handleCloudRateLimitExpired();", sandbox);
  const afterExpireHtml = getEl("ach-page-workspace").innerHTML;
  assert.equal(vm.runInContext("isCloudRateLimitActive()", sandbox), false);
  assert.ok(
    afterExpireHtml.includes('class="btn btn-secondary btn-sm ach-act-refresh" >') ||
      afterExpireHtml.includes('class="btn btn-secondary btn-sm ach-act-refresh">'),
    "Refresh/retry buttons must be re-enabled immediately after cooldown expires"
  );

  // 8) Pre-PR #4: openCloudOnlyGameInAchievementsPage clears non-matching sidebar search so target game is visible
  vm.runInContext(
    `
    achPageGameSearch = "NonMatchingTermXYZ";
    document.getElementById("ach-page-game-search").value = "NonMatchingTermXYZ";
    const gTarget = gameCatalogStore.getAllGames().find((g) => g.app_id === 555200);
    openCloudOnlyGameInAchievementsPage(gTarget);
    `,
    sandbox
  );
  await new Promise((r) => setImmediate(r));
  assert.equal(vm.runInContext("achPageGameSearch", sandbox), "");
  assert.equal(getEl("ach-page-game-search").value, "");

  // 9) Pre-PR #2: Language change while on Settings (#page-achievements inactive) flags pending reload and re-parses cache on re-enter
  const beforeLangCalls = invokeCalls.filter((c) => c.cmd === "get_cloud_only_achievements").length;
  vm.runInContext(
    `
    document.getElementById("page-achievements").classList.remove("active");
    setLocale("en-US");
    refreshAchievementsManagerLanguageUI();
    `,
    sandbox
  );
  assert.equal(
    vm.runInContext("achPagePendingLangReload", sandbox),
    true,
    "achPagePendingLangReload must be set when language changes outside Achievements page"
  );
  vm.runInContext("onEnterAchievementsPage();", sandbox);
  await new Promise((r) => setImmediate(r));
  const afterLangCalls = invokeCalls.filter((c) => c.cmd === "get_cloud_only_achievements");
  assert.equal(
    afterLangCalls.length,
    beforeLangCalls + 1,
    "Returning to Achievements page must re-invoke get_cloud_only_achievements to re-parse cached schema in new language"
  );
  const lastLangCall = afterLangCalls[afterLangCalls.length - 1];
  assert.equal(lastLangCall.args.lang, "en-US");
  assert.equal(lastLangCall.args.forceRefresh, false);
  assert.equal(vm.runInContext("achPagePendingLangReload", sandbox), false);
});
