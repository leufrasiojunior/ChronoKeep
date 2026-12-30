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

function makeMockElement(id = "") {
  const classes = new Set();
  const children = [];
  const listeners = new Map();
  let _innerHTML = "";
  const el = {
    id,
    get innerHTML() {
      return _innerHTML;
    },
    set innerHTML(val) {
      _innerHTML = String(val ?? "");
      if (_innerHTML === "") {
        children.length = 0;
      }
    },
    textContent: "",
    value: "",
    checked: false,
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
    _attrs: {},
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
    appendChild(child) {
      child.parentElement = el;
      children.push(child);
      return child;
    },
    insertBefore(newChild, refChild) {
      newChild.parentElement = el;
      const idx = refChild ? children.indexOf(refChild) : -1;
      if (idx >= 0) {
        children.splice(idx, 0, newChild);
      } else {
        children.push(newChild);
      }
      return newChild;
    },
    contains(target) {
      if (target === el) return true;
      return children.some(
        (c) => c === target || (typeof c.contains === "function" && c.contains(target))
      );
    },
    setAttribute(name, val) {
      el._attrs[name] = String(val);
    },
    getAttribute(name) {
      return Object.prototype.hasOwnProperty.call(el._attrs, name) ? el._attrs[name] : null;
    },
    getBoundingClientRect() {
      return { width: 220, height: 220, left: 0, top: 0, right: 220, bottom: 220 };
    },
    querySelector(sel) {
      if (sel === "h3") {
        if (!el._h3) el._h3 = makeMockElement("h3");
        return el._h3;
      }
      if (sel && sel.startsWith(".")) {
        const cls = sel.slice(1);
        return children.find((c) => c.classList && c.classList.contains(cls)) || null;
      }
      return null;
    },
    querySelectorAll() {
      return [];
    },
    closest() {
      return null;
    },
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    removeEventListener(type, fn) {
      const arr = listeners.get(type);
      if (!arr) return;
      const idx = arr.indexOf(fn);
      if (idx !== -1) arr.splice(idx, 1);
    },
    dispatchEvent(evt) {
      const arr = listeners.get(evt?.type) || [];
      for (const fn of arr) fn(evt);
    },
  };
  return el;
}

function createAppSandbox({ invokeImpl, initialFilter = "tools", initialLang = "pt-BR" } = {}) {
  const ids = [
    "page-cloud-saves",
    "tbody-saves",
    "btn-scan-saves",
    "btn-sync-selected",
    "selected-count",
    "check-all-orphans",
    "tab-btn-all",
    "tab-btn-uninstalled",
    "tab-btn-tools",
    "tab-btn-official",
    "count-all",
    "count-uninstalled",
    "count-tools",
    "count-official",
    "input-search-saves",
    "sync-progress-card",
    "progress-status-title",
    "progress-status-detail",
    "progress-percent-text",
    "fluent-progress-bar",
    "sync-spinner",
    "page-games",
    "games-grid",
    "games-list-view",
    "games-table-tbody",
    "games-loading-state",
    "games-empty-state",
    "games-empty-desc",
    "games-empty-actions",
    "games-cloud-status-banner",
    "home-gdrive-discovery-banner",
    "provider-gdrive-discovery-banner",
    "games-refresh-indicator",
    "games-refresh-indicator-text",
    "btn-refresh-games",
    "btn-refresh-games-metadata",
    "btn-view-grid",
    "btn-view-list",
    "games-search-input",
    "btn-clear-games-search",
    "games-cloud-account-filter-wrap",
    "games-cloud-account-select",
    "games-show-all-wrap",
    "check-games-show-all",
    "btn-manage-hidden-games",
    "games-hidden-count-badge",
    "games-count-tools",
    "games-count-official",
    "games-count-cloud",
    "games-count-all",
    "modal-game-detail",
    "detail-hero-banner",
    "detail-hero-img",
    "modal-detail-title",
    "detail-badge-appid",
    "detail-badge-origin",
    "detail-badge-account",
    "detail-cloud-status",
    "detail-cloud-last-sync",
    "detail-cloud-icon-box",
    "detail-saves-count",
    "detail-saves-size",
    "detail-playtime-val",
    "detail-last-played",
    "detail-saves-cloud-pill",
    "detail-saves-local-pill",
    "detail-saves-status",
    "detail-saves-list-wrap",
    "detail-saves-tbody",
    "detail-sync-banner",
    "btn-detail-open-original-save",
    "btn-detail-open-vault",
    "btn-detail-open-steam",
    "btn-detail-open-steamdb",
    "btn-detail-hide-game",
    "btn-detail-open-achievements",
    "btn-detail-refresh-saves",
    "btn-detail-download-cloud",
    "btn-detail-download-cloud-label",
    "btn-detail-sync-stats",
    "menu-detail-sync",
    "opt-detail-sync-achievements",
    "opt-detail-sync-saves",
    "opt-detail-sync-all",
    "modal-hidden-games",
    "hidden-games-empty",
    "hidden-games-list",
    "btn-restore-all-hidden-games",
    "game-context-menu",
    "toast",
  ];
  const elements = new Map(ids.map((id) => [id, makeMockElement(id)]));
  elements.get("page-games").classList.add("active");
  elements.get("tab-btn-all").classList.add("active");
  elements.get("modal-game-detail").style.display = "none";
  elements.get("modal-hidden-games").style.display = "none";
  elements.get("game-context-menu").style.display = "none";
  elements.get("games-empty-state").style.display = "none";
  elements.get("games-hidden-count-badge").style.display = "none";

  const invokeCalls = [];
  const storage = new Map([["chronokeep_disclaimer_accepted", "true"]]);
  const docListeners = new Map();
  const winListeners = new Map();
  let customQuerySelectorAll = null;

  const documentMock = {
    documentElement: { setAttribute() {} },
    title: "",
    getElementById(id) {
      return elements.get(id) || null;
    },
    createElement(tag) {
      return makeMockElement(tag);
    },
    querySelector() {
      return null;
    },
    querySelectorAll(sel) {
      if (typeof customQuerySelectorAll === "function") {
        const res = customQuerySelectorAll(sel);
        if (res != null) return res;
      }
      return [];
    },
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, []);
      docListeners.get(type).push(fn);
    },
    removeEventListener(type, fn) {
      const arr = docListeners.get(type);
      if (!arr) return;
      const idx = arr.indexOf(fn);
      if (idx !== -1) arr.splice(idx, 1);
    },
    dispatchEvent(evt) {
      const arr = docListeners.get(evt?.type) || [];
      for (const fn of arr) fn(evt);
    },
  };

  const sandbox = {
    console: { log() {}, debug() {}, info() {}, warn() {}, error() {} },
    innerWidth: 1024,
    innerHeight: 768,
    navigator: {
      language: initialLang,
      clipboard: { writeText: async () => {} },
    },
    document: documentMock,
    CSS: { escape: (v) => String(v) },
    localStorage: {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
      removeItem: (k) => storage.delete(k),
    },
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    Date,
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
  sandbox.window.addEventListener = (type, fn) => {
    if (!winListeners.has(type)) winListeners.set(type, []);
    winListeners.get(type).push(fn);
  };
  sandbox.window.removeEventListener = (type, fn) => {
    const arr = winListeners.get(type);
    if (!arr) return;
    const idx = arr.indexOf(fn);
    if (idx !== -1) arr.splice(idx, 1);
  };
  sandbox.window.__TAURI__ = {
    core: {
      invoke: async (cmd, args) => {
        invokeCalls.push({ cmd, args });
        if (typeof invokeImpl === "function") {
          return await invokeImpl(cmd, args, invokeCalls.length);
        }
        return null;
      },
    },
  };

  vm.createContext(sandbox);

  const i18nSrc = fs.readFileSync(path.join(uiDir, "i18n.js"), "utf8");
  const storeSrc = fs.readFileSync(path.join(uiDir, "games-catalog-store.js"), "utf8");
  const appSrc = fs.readFileSync(path.join(uiDir, "app.js"), "utf8");

  vm.runInContext(i18nSrc, sandbox, { filename: "i18n.js" });
  vm.runInContext(storeSrc, sandbox, { filename: "games-catalog-store.js" });
  vm.runInContext(appSrc, sandbox, { filename: "app.js" });

  vm.runInContext(
    `
    applyLanguage(${JSON.stringify(initialLang)}, true);
    appConfig.gdrive_connected = true;
    appConfig.steam_dir = "C:\\\\Steam";
    appConfig.vault_dir = "C:\\\\Vault";
    activeGameFilter = ${JSON.stringify(initialFilter)};
    `,
    sandbox
  );

  return {
    sandbox,
    elements,
    invokeCalls,
    setQuerySelectorAll: (fn) => {
      customQuerySelectorAll = fn;
    },
  };
}

function makeLocalGameDto(overrides) {
  const id = overrides.app_id;
  return {
    account_id: 111111,
    app_id: id,
    name: overrides.name ?? `Game ${id}`,
    origin: overrides.origin ?? "official",
    origin_label: overrides.origin === "tools" ? "SteamTools" : "Official Steam",
    in_cloud: false,
    cloud_status: "loading",
    last_sync_ts: null,
    file_count: 0,
    total_bytes: 0,
    total_size_formatted: "0 B",
    playtime_minutes: 0,
    last_played_ts: 0,
    cover_url: `https://cdn.cloudflare.steamstatic.com/steam/apps/${id}/library_600x900.jpg`,
    hero_url: `https://cdn.cloudflare.steamstatic.com/steam/apps/${id}/library_hero.jpg`,
    header_url: `https://cdn.cloudflare.steamstatic.com/steam/apps/${id}/header.jpg`,
    name_resolved: true,
    saves_loaded: true,
    has_save_hint: true,
    sources: ["local"],
    is_installed: true,
    ...overrides,
  };
}

// ==========================================================================
// S-14 (AC-06): Store normalizes, merges, and patches original_save_* fields
// ==========================================================================
test("S-14: games-catalog-store normalizes, merges cloud+local, and applies enrichment patch for original_save_* without altering is_installed or cloud_status", () => {
  const { sandbox } = createAppSandbox();
  const store = sandbox.window.createGameCatalogStore();

  store.upsertGames(
    [
      makeLocalGameDto({
        app_id: 1245620,
        name: "ELDEN RING",
        origin: "tools",
        is_installed: true,
        in_cloud: true,
        file_count: 1,
        total_bytes: 2048,
        original_save_exists: true,
        original_save_path: "C:\\Users\\Test\\AppData\\Roaming\\EldenRing",
        original_save_kind: "autocloud",
      }),
      makeLocalGameDto({
        app_id: 292030,
        name: "The Witcher 3",
        origin: "official",
        is_installed: true,
      }),
    ],
    { source: "local", replaceSource: true }
  );

  const er = store.getGame("1245620");
  assert.equal(er.original_save_exists, true);
  assert.equal(er.original_save_path, "C:\\Users\\Test\\AppData\\Roaming\\EldenRing");
  assert.equal(er.original_save_kind, "autocloud");

  const w3 = store.getGame("292030");
  assert.equal(w3.original_save_exists, null);
  assert.equal(w3.original_save_path, null);
  assert.equal(w3.original_save_kind, null);

  // Cloud merge must preserve local original_save_* and is_installed
  store.upsertGames(
    [
      {
        account_id: 111111,
        app_id: 1245620,
        folder_id: "fid_er",
        name: "ELDEN RING",
        details_state: "ready",
        file_count: 1,
        total_bytes: 2048,
      },
    ],
    { source: "gdrive_cloud", replaceSource: true }
  );
  assert.equal(store.getGame("1245620").original_save_exists, true);
  assert.equal(
    store.getGame("1245620").original_save_path,
    "C:\\Users\\Test\\AppData\\Roaming\\EldenRing"
  );
  assert.equal(store.getGame("1245620").original_save_kind, "autocloud");
  assert.equal(store.getGame("1245620").is_installed, true);
  assert.equal(store.getGame("1245620").cloud_status, "synced");

  // Enrichment patch updates original_save_* cleanly on 292030
  const patchRes = store.patchGame(
    292030,
    {
      account_id: 111111,
      in_cloud: false,
      file_count: 2,
      total_bytes: 4096,
      total_size_formatted: "4.0 KB",
      original_save_exists: true,
      original_save_path: "C:\\Users\\Test\\Documents\\The Witcher 3\\gamesaves",
      original_save_kind: "autocloud",
    },
    { gdriveConnected: true }
  );
  assert.equal(patchRes.applied, true);
  assert.equal(store.getGame("292030").original_save_exists, true);
  assert.equal(
    store.getGame("292030").original_save_path,
    "C:\\Users\\Test\\Documents\\The Witcher 3\\gamesaves"
  );
  assert.equal(store.getGame("292030").original_save_kind, "autocloud");
  assert.equal(store.getGame("292030").is_installed, true);
  assert.equal(store.getGame("292030").cloud_status, "local_only");
});

// ==========================================================================
// S-15 (AC-05, AC-11): index.html DOM contracts for Orphaned Saves & Detail Modal
// ==========================================================================
test("S-15: index.html includes #tab-btn-uninstalled, default active #tab-btn-all, and separate #btn-detail-open-original-save + #btn-detail-open-vault buttons", () => {
  const html = fs.readFileSync(path.join(uiDir, "index.html"), "utf8");

  assert.ok(html.includes('id="tab-btn-uninstalled"'), "index.html missing #tab-btn-uninstalled");
  assert.ok(html.includes('data-tab="uninstalled"'), "index.html missing data-tab=uninstalled");
  assert.ok(html.includes('id="count-uninstalled"'), "index.html missing #count-uninstalled");
  assert.ok(
    html.includes('class="saves-tab-btn active" id="tab-btn-all" data-tab="all"'),
    "#tab-btn-all must be the default active tab in #page-cloud-saves"
  );
  assert.ok(
    !html.includes('class="saves-tab-btn active" id="tab-btn-tools"'),
    "#tab-btn-tools must no longer be active by default"
  );
  assert.ok(
    html.includes('data-i18n="saves.tab_uninstalled"'),
    "index.html missing data-i18n for saves.tab_uninstalled"
  );
  assert.ok(
    html.includes('data-i18n="saves.legend_badge_uninstalled"'),
    "index.html missing legend badge for uninstalled games"
  );

  // Distinct buttons inside #modal-game-detail
  const modalStart = html.indexOf('id="modal-game-detail"');
  const modalEnd = html.indexOf('id="modal-hidden-games"', modalStart);
  assert.ok(modalStart !== -1 && modalEnd > modalStart);
  const modalSlice = html.slice(modalStart, modalEnd);

  assert.ok(
    modalSlice.includes('id="btn-detail-open-original-save"'),
    "#modal-game-detail missing #btn-detail-open-original-save"
  );
  assert.ok(
    modalSlice.includes('id="btn-detail-open-vault"'),
    "#modal-game-detail missing #btn-detail-open-vault"
  );
  assert.ok(modalSlice.includes('data-i18n="games.btn_open_original_save"'));
  assert.ok(modalSlice.includes('data-i18n="games.btn_open_vault"'));
});

// ==========================================================================
// S-16 (AC-11 / R10): 100% pt-BR and en-US parity + live switch
// ==========================================================================
test("S-16: i18n.js has 100% pt-BR and en-US parity for all Axis 2 keys and placeholders and switches live", () => {
  const { sandbox } = createAppSandbox({ initialLang: "en-US" });
  const locales = vm.runInContext("CHRONO_LOCALES", sandbox);
  const en = locales["en-US"];
  const pt = locales["pt-BR"];

  const enKeys = Object.keys(en).sort();
  const ptKeys = Object.keys(pt).sort();
  assert.deepEqual(enKeys, ptKeys, "en-US and pt-BR must have identical key sets");

  const requiredKeys = [
    "saves.tab_uninstalled",
    "saves.legend_badge_uninstalled",
    "saves.legend_uninstalled_html",
    "saves.status_uninstalled",
    "saves.status_pending_migration",
    "saves.account_label",
    "saves.source_autocloud",
    "saves.source_autocloud_vault",
    "saves.source_steam_autocloud",
    "saves.source_steam_autocloud_vault",
    "saves.empty_none_found",
    "saves.empty_uninstalled",
    "saves.btn_open_original_title",
    "saves.btn_open_original_unavailable",
    "saves.btn_open_original_aria",
    "games.btn_open_original_save",
    "games.btn_open_original_save_title",
    "games.btn_open_original_save_path_title",
    "games.btn_open_original_save_unavailable",
    "games.btn_open_vault",
    "games.btn_open_vault_title",
    "games.ctx_open_original_save",
    "games.toast_original_save_not_found",
  ];

  const extractPlaceholders = (s) =>
    Array.from(String(s).matchAll(/\{[a-zA-Z0-9_]+\}/g))
      .map((m) => m[0])
      .sort();

  for (const key of requiredKeys) {
    assert.ok(typeof en[key] === "string" && en[key].trim().length > 0, `missing en-US key ${key}`);
    assert.ok(typeof pt[key] === "string" && pt[key].trim().length > 0, `missing pt-BR key ${key}`);
    assert.deepEqual(
      extractPlaceholders(en[key]),
      extractPlaceholders(pt[key]),
      `placeholder mismatch for ${key}`
    );
  }

  // Dynamic language switch verification
  assert.equal(sandbox.window.t("saves.status_uninstalled"), "Not installed");
  assert.equal(sandbox.window.t("games.ctx_open_original_save"), "Open original save location");

  sandbox.window.applyLanguage("pt-BR", true);
  assert.equal(sandbox.window.t("saves.status_uninstalled"), "Jogo não instalado");
  assert.equal(
    sandbox.window.t("games.ctx_open_original_save"),
    "Abrir localização original do save"
  );
});

// ==========================================================================
// S-17 (AC-11 / R10 / S-20): styles.css selectors, light theme & zero hex backgrounds
// ==========================================================================
test("S-17: styles.css defines all Axis 2 classes with light-theme overrides and zero hardcoded hex backgrounds", () => {
  const css = fs.readFileSync(path.join(uiDir, "styles.css"), "utf8");
  const axis2Idx = css.indexOf("Eixo 2: Orphaned Saves Status");
  assert.ok(axis2Idx !== -1, "Axis 2 CSS section header missing");
  const axis2Css = css.slice(axis2Idx);

  const requiredSelectors = [
    ".orphan-game-cell",
    ".orphan-meta-row",
    ".badge-orphan-uninstalled",
    ".badge-orphan-migration",
    ".orphan-account-tag",
    ".orphan-actions-cell",
    ".btn-open-original-save",
    ".btn-save-location-unavailable",
    '[data-theme="light"] .badge-orphan-uninstalled',
    '[data-theme="light"] .badge-orphan-migration',
    '[data-theme="light"] .btn-open-original-save',
  ];
  for (const sel of requiredSelectors) {
    assert.ok(axis2Css.includes(sel), `styles.css missing selector ${sel}`);
  }

  // Must preserve S-20 invariant (zero hex background colors from Wizard section onward)
  const wizardIdx = css.indexOf("First-Run Onboarding Wizard");
  assert.ok(wizardIdx !== -1);
  const postWizardCss = css.slice(wizardIdx);
  assert.equal(
    postWizardCss.match(/background(?:-color)?:\s*#[0-9a-fA-F]{3,6}\b/),
    null,
    "CSS after Wizard section must NOT contain hardcoded hex background colors"
  );
});

// ==========================================================================
// S-18 (AC-01, AC-02, AC-03): Orphaned Saves scan, tabs, badges, account, sources & empty state
// ==========================================================================
test("S-18: Orphaned Saves defaults to 'all' tab, filters 'uninstalled', displays distinct status badges + account + translated sources, and shows empty_none_found after empty scan", async () => {
  const scannedItems = [
    {
      account_id: 111111,
      app_id: 400001,
      name: "Uninstalled AutoCloud RPG",
      file_count: 3,
      total_bytes: 3072,
      total_size_formatted: "3.0 KB",
      source: "autocloud_vault",
      in_local: true,
      in_cloud: true,
      origin: "official",
      origin_label: "Steam Oficial",
      is_installed: false,
      orphan_reason: "uninstalled_game",
      local_sources: ["autocloud", "vault_local"],
      original_save_path: "C:\\Users\\Test\\Documents\\MyRPG",
      original_save_exists: true,
      original_save_kind: "autocloud",
    },
    {
      account_id: 222222,
      app_id: 400002,
      name: "Installed Legacy Game",
      file_count: 1,
      total_bytes: 512,
      total_size_formatted: "512 B",
      source: "steam_userdata",
      in_local: true,
      in_cloud: false,
      origin: "tools",
      origin_label: "SteamTools",
      is_installed: true,
      orphan_reason: "pending_migration",
      local_sources: ["steam_userdata"],
      original_save_path: "C:\\Steam\\userdata\\222222\\400002\\remote",
      original_save_exists: true,
      original_save_kind: "steam_userdata",
    },
  ];

  let returnEmpty = false;
  const { sandbox, elements } = createAppSandbox({
    initialLang: "pt-BR",
    invokeImpl: async (cmd) => {
      if (cmd === "scan_saves") {
        return returnEmpty ? [] : scannedItems;
      }
      return null;
    },
  });

  // Verify formatSaveSource for all new AutoCloud combinations
  assert.equal(sandbox.window.formatSaveSource("autocloud"), "AutoCloud");
  assert.equal(sandbox.window.formatSaveSource("autocloud_vault"), "AutoCloud + Cofre");
  assert.equal(sandbox.window.formatSaveSource("steam_autocloud"), "Steam + AutoCloud");
  assert.equal(
    sandbox.window.formatSaveSource("steam_autocloud_vault"),
    "Steam + AutoCloud + Cofre"
  );
  assert.equal(sandbox.window.formatSaveSource("steam_vault"), "Steam + Cofre");
  assert.equal(sandbox.window.formatSaveSource("vault_local"), "Cofre Local");

  await sandbox.window.scanSaves();

  // Counters reflect all 4 tabs
  assert.equal(elements.get("count-all").textContent, 2);
  assert.equal(elements.get("count-uninstalled").textContent, 1);
  assert.equal(elements.get("count-tools").textContent, 1);
  assert.equal(elements.get("count-official").textContent, 1);

  // Default tab is "all" -> both items rendered with distinct status badges and Steam account tags
  const htmlAll = elements.get("tbody-saves").innerHTML;
  assert.ok(htmlAll.includes("Uninstalled AutoCloud RPG"));
  assert.ok(htmlAll.includes("Installed Legacy Game"));
  assert.ok(htmlAll.includes("badge-orphan-uninstalled"));
  assert.ok(htmlAll.includes("Jogo não instalado"));
  assert.ok(htmlAll.includes("badge-orphan-migration"));
  assert.ok(htmlAll.includes("Pendente de migração"));
  assert.ok(htmlAll.includes("Conta: 111111"));
  assert.ok(htmlAll.includes("Conta: 222222"));
  assert.ok(htmlAll.includes("AutoCloud + Cofre"));

  // Switch to "uninstalled" tab -> only uninstalled item shown
  vm.runInContext(`currentSavesTab = "uninstalled"; renderSavesTable();`, sandbox);
  const htmlUninst = elements.get("tbody-saves").innerHTML;
  assert.ok(htmlUninst.includes("Uninstalled AutoCloud RPG"));
  assert.ok(!htmlUninst.includes("Installed Legacy Game"));

  // Empty post-scan state uses saves.empty_none_found
  returnEmpty = true;
  await sandbox.window.scanSaves();
  assert.ok(
    elements.get("tbody-saves").innerHTML.includes("Nenhum save órfão encontrado"),
    "empty post-scan must display saves.empty_none_found"
  );
});

// ==========================================================================
// S-19 (AC-04, AC-08, AC-09): Orphaned Saves open original location + batch sync
// ==========================================================================
test("S-19: Orphaned Saves renders enabled/disabled original-save button per row, opens with strictAccount=true, and preserves syncSelectedSaves for uninstalled games", async () => {
  const { sandbox, elements, invokeCalls, setQuerySelectorAll } = createAppSandbox({
    initialLang: "pt-BR",
    invokeImpl: async (cmd, args) => {
      if (cmd === "scan_saves") {
        return [
          {
            account_id: 111111,
            app_id: 500001,
            name: "Disk Uninstalled Game",
            file_count: 2,
            total_bytes: 1024,
            total_size_formatted: "1.0 KB",
            source: "steam_userdata",
            in_local: true,
            in_cloud: false,
            origin: "official",
            origin_label: "Steam Oficial",
            is_installed: false,
            orphan_reason: "uninstalled_game",
            local_sources: ["steam_userdata"],
            original_save_path: "C:\\Steam\\userdata\\111111\\500001\\remote",
            original_save_exists: true,
            original_save_kind: "steam_userdata",
          },
          {
            account_id: 222222,
            app_id: 500002,
            name: "Vault Only Uninstalled Game",
            file_count: 1,
            total_bytes: 512,
            total_size_formatted: "512 B",
            source: "vault_local",
            in_local: true,
            in_cloud: false,
            origin: "vault_only",
            origin_label: "Arquivado",
            is_installed: false,
            orphan_reason: "uninstalled_game",
            local_sources: ["vault_local"],
            original_save_path: null,
            original_save_exists: false,
            original_save_kind: "steam_userdata",
          },
        ];
      }
      if (cmd === "open_original_save_location") {
        return { success: true, message: "Opened!" };
      }
      if (cmd === "upload_game_save") {
        return { success: true, message: `Uploaded ${args.appId}` };
      }
      return null;
    },
  });

  await sandbox.window.scanSaves();
  const tbodyHtml = elements.get("tbody-saves").innerHTML;

  // Row 1 (exists=true): enabled button calling openOriginalSaveLocation with strictAccount: true
  assert.ok(
    tbodyHtml.includes(
      "openOriginalSaveLocation(500001, 111111, { strictAccount: true, triggerBtn: this })"
    )
  );
  // Row 2 (exists=false, vault only): disabled button with unavailable class & tooltip
  assert.ok(tbodyHtml.includes("btn-open-original-save btn-save-location-unavailable"));
  assert.ok(tbodyHtml.includes("disponível apenas no Cofre Local"));

  // Invoke openOriginalSaveLocation with strictAccount: true
  await sandbox.window.openOriginalSaveLocation(500001, 111111, { strictAccount: true });
  const openCall = invokeCalls.find((c) => c.cmd === "open_original_save_location");
  assert.ok(openCall);
  assert.equal(openCall.args.appId, 500001);
  assert.equal(openCall.args.accountId, 111111);
  assert.equal(openCall.args.strictAccount, true);

  // Batch upload via syncSelectedSaves works for uninstalled games and marks in_cloud=true
  const cloudCell = makeMockElement("td-cloud");
  const mockRow = {
    querySelectorAll: () => Array.from({ length: 9 }, (_, i) => (i === 7 ? cloudCell : makeMockElement())),
  };
  const mockCheckbox = makeMockElement("chk-500001");
  mockCheckbox.checked = true;
  mockCheckbox.setAttribute("data-appid", "500001");
  mockCheckbox.setAttribute("data-accountid", "111111");
  mockCheckbox.setAttribute("data-name", "Disk Uninstalled Game");
  mockCheckbox.setAttribute("data-bytes", "1024");
  mockCheckbox.closest = () => mockRow;

  setQuerySelectorAll((sel) => (sel === ".orphan-checkbox:checked" ? [mockCheckbox] : []));
  await sandbox.window.syncSelectedSaves();

  const uploadCall = invokeCalls.find((c) => c.cmd === "upload_game_save");
  assert.ok(uploadCall);
  assert.equal(uploadCall.args.appId, 500001);
  assert.equal(uploadCall.args.accountId, 111111);
  assert.ok(cloudCell.innerHTML.includes("Na Nuvem"));
});

// ==========================================================================
// S-20 (AC-05, AC-09): Detail Modal separates Original Save vs Local Vault
// ==========================================================================
test("S-20: Detail Modal enables #btn-detail-open-original-save when found, keeps #btn-detail-open-vault separate, and disables when not found", async () => {
  let resolveExists = true;
  const { sandbox, elements, invokeCalls } = createAppSandbox({
    initialLang: "en-US",
    invokeImpl: async (cmd) => {
      if (cmd === "resolve_original_save_location") {
        if (resolveExists) {
          return {
            app_id: 1245620,
            account_id: 111111,
            exists: true,
            path: "C:\\Users\\Test\\AppData\\Roaming\\EldenRing",
            kind: "autocloud",
            root_token: "%WinAppDataRoaming%",
            status: "found",
            message: "Found",
          };
        }
        return {
          app_id: 814380,
          account_id: 111111,
          exists: false,
          path: null,
          kind: "steam_userdata",
          root_token: null,
          status: "not_found",
          message: "Original save folder not found on this PC",
        };
      }
      if (cmd === "open_original_save_location") {
        return { success: true, message: "Opened original" };
      }
      if (cmd === "open_directory") {
        return { success: true, message: "Opened vault" };
      }
      if (cmd === "get_game_save_details") {
        return {
          cloud_fetch_status: "no_cloud_backup",
          cloud_file_count: 0,
          cloud_total_bytes: 0,
          local_file_count: 0,
          local_total_bytes: 0,
          cloud_files: [],
          local_files: [],
        };
      }
      return null;
    },
  });

  sandbox.window.gameCatalogStore.upsertGames(
    [
      makeLocalGameDto({ app_id: 1245620, name: "ELDEN RING", origin: "tools" }),
      makeLocalGameDto({ app_id: 814380, name: "Sekiro", origin: "official" }),
    ],
    { source: "local", replaceSource: true }
  );

  // Case 1: Original save exists
  sandbox.window.openGameDetailModal("1245620");
  await new Promise((r) => setTimeout(r, 15));

  const btnOrig = elements.get("btn-detail-open-original-save");
  const btnVault = elements.get("btn-detail-open-vault");
  assert.equal(btnOrig.disabled, false);
  assert.ok(btnOrig.title.includes("AppData\\Roaming\\EldenRing"));

  // Click Original Save button -> invokes open_original_save_location
  btnOrig.onclick();
  await new Promise((r) => setTimeout(r, 10));
  assert.ok(
    invokeCalls.some((c) => c.cmd === "open_original_save_location" && c.args.appId === 1245620)
  );

  // Click Local Vault button -> invokes open_directory on Vault path (NOT open_original_save_location)
  btnVault.onclick();
  await new Promise((r) => setTimeout(r, 10));
  assert.ok(
    invokeCalls.some(
      (c) => c.cmd === "open_directory" && String(c.args.path).includes("C:\\Vault\\111111\\1245620")
    )
  );

  // Case 2: Original save does NOT exist -> button disabled with explanatory tooltip
  resolveExists = false;
  sandbox.window.openGameDetailModal("814380");
  await new Promise((r) => setTimeout(r, 15));

  assert.equal(btnOrig.disabled, true);
  assert.equal(btnOrig.classList.contains("btn-save-location-unavailable"), true);
  assert.ok(btnOrig.title.includes("not found"));
});

// ==========================================================================
// S-21 (AC-09): Concurrent folder deletion before click shows toast & disables button
// ==========================================================================
test("S-21: when original save folder is deleted before click, openOriginalSaveLocation shows friendly toast and marks button unavailable", async () => {
  const { sandbox, elements } = createAppSandbox({
    initialLang: "pt-BR",
    invokeImpl: async (cmd) => {
      if (cmd === "open_original_save_location") {
        return {
          success: false,
          message: "Pasta original do save não encontrada neste PC.",
        };
      }
      return null;
    },
  });

  const btn = makeMockElement("trigger-btn");
  btn.disabled = false;

  const res = await sandbox.window.openOriginalSaveLocation(1245620, 111111, {
    strictAccount: true,
    triggerBtn: btn,
  });

  assert.equal(res.success, false);
  assert.equal(btn.disabled, true);
  assert.equal(btn.classList.contains("btn-save-location-unavailable"), true);
  assert.ok(elements.get("toast").textContent.includes("não encontrada"));
});

// ==========================================================================
// S-22 (AC-06, AC-09): Context Menu (Grid & List) for exists=true, false, null
// ==========================================================================
test("S-22: context menu shows open-original-save when exists=true, hides when exists=false, and inserts dynamically when exists=null resolves asynchronously", async () => {
  const { sandbox, elements, invokeCalls } = createAppSandbox({
    initialFilter: "all",
    initialLang: "pt-BR",
    invokeImpl: async (cmd, args) => {
      if (cmd === "resolve_original_save_location") {
        return {
          app_id: args.appId,
          account_id: 111111,
          exists: true,
          path: "C:\\Steam\\userdata\\111111\\300003\\remote",
          kind: "steam_userdata",
          status: "found",
          message: "Found",
        };
      }
      if (cmd === "open_original_save_location") {
        return { success: true, message: "Opened!" };
      }
      return null;
    },
  });

  sandbox.window.gameCatalogStore.upsertGames(
    [
      makeLocalGameDto({
        app_id: 300001,
        name: "Has Original Save",
        origin: "tools",
        original_save_exists: true,
        original_save_path: "C:\\Steam\\userdata\\111111\\300001\\remote",
      }),
      makeLocalGameDto({
        app_id: 300002,
        name: "Cloud Only No Original",
        origin: "official",
        original_save_exists: false,
        original_save_path: null,
      }),
      makeLocalGameDto({
        app_id: 300003,
        name: "Lazy Resolved Game",
        origin: "tools",
        // original_save_exists left omitted -> null
      }),
    ],
    { source: "local", replaceSource: true }
  );

  const menu = elements.get("game-context-menu");
  const getActions = () =>
    menu.children.filter((c) => c.dataset?.ctxAction).map((c) => c.dataset.ctxAction);

  // 1. Grid view: exists === true -> open-original-save appears immediately before open-vault
  sandbox.window.renderGamesCatalog();
  const evt = { clientX: 100, clientY: 100, preventDefault() {}, stopPropagation() {} };
  sandbox.window.openGameContextMenu(evt, "300001");
  assert.deepEqual(getActions(), [
    "details",
    "steam",
    "copy-appid",
    "open-original-save",
    "open-vault",
    "hide",
  ]);
  const origMenuBtn = menu.children.find((c) => c.dataset?.ctxAction === "open-original-save");
  origMenuBtn.onclick({ stopPropagation() {} });
  await new Promise((r) => setTimeout(r, 10));
  assert.ok(
    invokeCalls.some((c) => c.cmd === "open_original_save_location" && c.args.appId === 300001)
  );

  // 2. List view: exists === false -> open-original-save is hidden
  vm.runInContext(`currentGamesViewMode = "list"; renderGamesCatalog();`, sandbox);
  sandbox.window.openGameContextMenu(evt, "300002");
  assert.deepEqual(getActions(), ["details", "steam", "copy-appid", "open-vault", "hide"]);

  // 3. exists === null -> opens synchronously with standard actions, then dynamically inserts open-original-save before open-vault
  sandbox.window.openGameContextMenu(evt, "300003");
  assert.deepEqual(getActions(), ["details", "steam", "copy-appid", "open-vault", "hide"]);
  await new Promise((r) => setTimeout(r, 15));
  assert.deepEqual(getActions(), [
    "details",
    "steam",
    "copy-appid",
    "open-original-save",
    "open-vault",
    "hide",
  ]);
});
