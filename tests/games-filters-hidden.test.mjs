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
    _queryElements: new Map(),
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
    contains(target) {
      if (target === el) return true;
      return children.some((c) => c === target || (typeof c.contains === "function" && c.contains(target)));
    },
    setAttribute(name, val) {
      el._attrs = el._attrs || {};
      el._attrs[name] = String(val);
    },
    getAttribute(name) {
      return el._attrs ? el._attrs[name] ?? null : null;
    },
    getBoundingClientRect() {
      return { width: 220, height: 200, left: 0, top: 0, right: 220, bottom: 200 };
    },
    querySelector(sel) {
      if (sel === "h3") {
        if (!el._h3) el._h3 = makeMockElement("h3");
        return el._h3;
      }
      if (sel && sel.startsWith(".")) {
        const cls = sel.slice(1);
        const found = children.find((c) => c.classList && c.classList.contains(cls));
        if (found) return found;
      }
      if (sel && sel.includes("data-empty-action")) {
        const m = sel.match(/data-empty-action="([^"]+)"/);
        if (m && _innerHTML.includes(`data-empty-action="${m[1]}"`)) {
          if (!el._queryElements.has(sel)) {
            el._queryElements.set(sel, makeMockElement(`empty-action-${m[1]}`));
          }
          return el._queryElements.get(sel);
        }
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

function createAppSandbox({ invokeImpl, initialFilter = "tools", initialLang = "en-US" } = {}) {
  const ids = [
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
    "btn-close-hidden-games-modal",
    "btn-close-hidden-games-footer",
    "hidden-games-empty",
    "hidden-games-list",
    "btn-restore-all-hidden-games",
    "game-context-menu",
    "toast",
  ];
  const elements = new Map(ids.map((id) => [id, makeMockElement(id)]));
  elements.get("page-games").classList.add("active");
  elements.get("modal-game-detail").style.display = "none";
  elements.get("modal-hidden-games").style.display = "none";
  elements.get("game-context-menu").style.display = "none";
  elements.get("games-empty-state").style.display = "none";
  elements.get("games-hidden-count-badge").style.display = "none";

  const invokeCalls = [];
  const copiedTexts = [];
  const storage = new Map();
  const docListeners = new Map();
  const winListeners = new Map();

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
    querySelectorAll() {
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
    innerWidth: 1000,
    innerHeight: 700,
    navigator: {
      language: initialLang,
      clipboard: {
        writeText: async (text) => {
          copiedTexts.push(String(text));
        },
      },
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
  sandbox.window.dispatchEvent = (evt) => {
    const arr = winListeners.get(evt?.type) || [];
    for (const fn of arr) fn(evt);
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

  return { sandbox, elements, invokeCalls, copiedTexts, documentMock };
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
    playtime_minutes: overrides.playtime_minutes ?? 0,
    last_played_ts: overrides.last_played_ts ?? 0,
    cover_url: `https://cdn.cloudflare.steamstatic.com/steam/apps/${id}/library_600x900.jpg`,
    hero_url: `https://cdn.cloudflare.steamstatic.com/steam/apps/${id}/library_hero.jpg`,
    header_url: `https://cdn.cloudflare.steamstatic.com/steam/apps/${id}/header.jpg`,
    name_resolved: overrides.name_resolved ?? true,
    saves_loaded: overrides.saves_loaded ?? false,
    has_save_hint: overrides.has_save_hint ?? false,
    sources: ["local"],
    is_installed: overrides.is_installed ?? false,
    ...overrides,
  };
}

// ==========================================================================
// S-6 (AC-01, AC-02): Store is_installed merging, uninstall downgrade & legacy getCounts
// ==========================================================================
test("S-6: store preserves is_installed across local/cloud merges, downgrades on uninstall refresh, and keeps legacy getCounts() backward compatible", () => {
  const { sandbox } = createAppSandbox();
  const store = sandbox.window.createGameCatalogStore();

  store.upsertGames(
    [
      makeLocalGameDto({ app_id: 1245620, name: "ELDEN RING", origin: "tools", is_installed: true }),
      makeLocalGameDto({ app_id: 1091500, name: "Cyberpunk 2077", origin: "tools", is_installed: false }),
      makeLocalGameDto({ app_id: 292030, name: "The Witcher 3", origin: "official", is_installed: true }),
      makeLocalGameDto({ app_id: 570, name: "Dota 2", origin: "official", is_installed: false }),
    ],
    { source: "local", replaceSource: true }
  );

  // Merge cloud data for an installed game + cloud-only uninstalled game
  store.upsertGames(
    [
      {
        account_id: 111111,
        app_id: 1245620,
        folder_id: "fid_1245620",
        name: "ELDEN RING",
        details_state: "ready",
        file_count: 2,
        total_bytes: 4096,
      },
      {
        account_id: 111111,
        app_id: 814380,
        folder_id: "fid_814380",
        name: "Sekiro",
        origin: "cloud",
        details_state: "ready",
        file_count: 1,
        total_bytes: 2048,
      },
    ],
    { source: "gdrive_cloud", replaceSource: true }
  );

  assert.equal(store.getGame("1245620").is_installed, true, "cloud merge must preserve local is_installed=true");
  assert.equal(store.getGame("814380").is_installed, false, "cloud-only game must default to is_installed=false");

  // Legacy getCounts() with no options keeps backward-compatible showAllGames=true semantics
  const legacyCounts = { ...store.getCounts() };
  assert.deepEqual(legacyCounts, { tools: 2, official: 2, cloud: 2, all: 5 });

  // Installed-only counts (showAllGames: false)
  const installedCounts = { ...store.getCounts({ showAllGames: false }) };
  assert.deepEqual(installedCounts, { tools: 1, official: 1, cloud: 2, all: 2 });

  // Simulate uninstall: 1245620 drops out of local source (survives via gdrive_cloud) and 292030 flips to is_installed=false
  store.upsertGames(
    [
      makeLocalGameDto({ app_id: 1091500, name: "Cyberpunk 2077", origin: "tools", is_installed: false }),
      makeLocalGameDto({ app_id: 292030, name: "The Witcher 3", origin: "official", is_installed: false }),
    ],
    { source: "local", replaceSource: true }
  );

  assert.equal(store.getGame("1245620").is_installed, false, "removing local source on replaceSource must downgrade is_installed to false");
  assert.equal(store.getGame("292030").is_installed, false, "new local discovery with is_installed=false must downgrade existing entry");
  assert.deepEqual({ ...store.getCounts({ showAllGames: false }) }, { tools: 0, official: 0, cloud: 2, all: 0 });
});

// ==========================================================================
// S-7 (AC-01, AC-04, AC-05): Default showAllGames=false + In Cloud always complete + toggle
// ==========================================================================
test("S-7: default showAllGames=false shows only installed in Tools/Official/All while keeping In Cloud complete with account filter, and toggling updates immediately", () => {
  const { sandbox, elements } = createAppSandbox({ initialFilter: "tools" });

  assert.equal(sandbox.window.getShowAllGames(), false, "toggle must start OFF by default");

  sandbox.window.gameCatalogStore.upsertGames(
    [
      makeLocalGameDto({ app_id: 1245620, name: "ELDEN RING", origin: "tools", is_installed: true, saves_loaded: true }),
      makeLocalGameDto({ app_id: 1091500, name: "Cyberpunk 2077", origin: "tools", is_installed: false, saves_loaded: true }),
      makeLocalGameDto({ app_id: 292030, name: "The Witcher 3", origin: "official", is_installed: true, saves_loaded: true }),
      makeLocalGameDto({ app_id: 570, name: "Dota 2", origin: "official", is_installed: false, saves_loaded: true }),
    ],
    { source: "local", replaceSource: true }
  );

  // Two uninstalled cloud games across two distinct Steam accounts
  sandbox.window.gameCatalogStore.upsertGames(
    [
      {
        account_id: 111111,
        app_id: 814380,
        folder_id: "fid_814380",
        name: "Sekiro",
        origin: "cloud",
        details_state: "ready",
        file_count: 2,
        total_bytes: 2048,
      },
      {
        account_id: 222222,
        app_id: 374320,
        folder_id: "fid_374320",
        name: "Dark Souls III",
        origin: "cloud",
        details_state: "ready",
        file_count: 3,
        total_bytes: 3072,
      },
    ],
    { source: "gdrive_cloud", replaceSource: true, multipleAccounts: true }
  );

  sandbox.window.updateGamesCounts();
  sandbox.window.renderGamesCatalog();

  // Default state (showAllGames === false): Tools=1, Official=1, Cloud=2, All=2
  assert.equal(elements.get("games-count-tools").textContent, 1);
  assert.equal(elements.get("games-count-official").textContent, 1);
  assert.equal(elements.get("games-count-cloud").textContent, 2);
  assert.equal(elements.get("games-count-all").textContent, 2);
  assert.equal(elements.get("games-grid").children.length, 1);
  assert.equal(elements.get("games-grid").children[0].dataset.appId, "1245620");

  // Switch to In Cloud tab with toggle OFF -> both uninstalled cloud games visible
  vm.runInContext(`activeGameFilter = "cloud"; renderGamesCatalog();`, sandbox);
  assert.equal(elements.get("games-grid").children.length, 2);

  // Apply Steam account filter on In Cloud tab -> only account 222222 visible
  sandbox.window.setCloudAccountFilter("222222", { userInitiated: true });
  assert.equal(elements.get("games-count-cloud").textContent, 1);
  assert.equal(elements.get("games-grid").children.length, 1);
  assert.equal(elements.get("games-grid").children[0].dataset.appId, "374320");

  // Reset account filter and switch back to Tools, then turn toggle ON
  sandbox.window.setCloudAccountFilter("all", { userInitiated: true });
  vm.runInContext(`activeGameFilter = "tools";`, sandbox);
  sandbox.window.setShowAllGames(true);

  assert.equal(sandbox.window.getShowAllGames(), true);
  assert.equal(elements.get("check-games-show-all").checked, true);
  assert.equal(elements.get("games-show-all-wrap").classList.contains("is-active"), true);
  assert.equal(elements.get("games-count-tools").textContent, 2);
  assert.equal(elements.get("games-count-official").textContent, 2);
  assert.equal(elements.get("games-count-cloud").textContent, 2);
  assert.equal(elements.get("games-count-all").textContent, 6);
  assert.equal(elements.get("games-grid").children.length, 2);

  // Turn toggle OFF again -> back to installed-only in local tabs, In Cloud untouched
  sandbox.window.setShowAllGames(false);
  assert.equal(elements.get("games-count-tools").textContent, 1);
  assert.equal(elements.get("games-count-official").textContent, 1);
  assert.equal(elements.get("games-count-cloud").textContent, 2);
  assert.equal(elements.get("games-count-all").textContent, 2);
  assert.equal(elements.get("games-grid").children.length, 1);
});

// ==========================================================================
// S-8 (AC-03, AC-04): Enrichment & media economy + on-demand trigger + queue pruning
// ==========================================================================
test("S-8: skips enrich_game_item and resolve_steam_media_batch for uninstalled non-cloud games when toggle is OFF, triggers on-demand when toggled ON, and prunes queue when toggled OFF", async () => {
  const historicalIds = [50001, 50002, 50003, 50004, 50005];
  const installedIds = [10001, 10002];
  const cloudUninstalledId = 20001;
  const hiddenInstalledId = 30001;

  const pendingEnrichResolvers = new Map();

  const { sandbox, invokeCalls } = createAppSandbox({
    invokeImpl: async (cmd, args) => {
      if (cmd === "get_hidden_games") {
        return [{ app_id: hiddenInstalledId, name: "Hidden Game", hidden_at_ts: 1700000000 }];
      }
      if (cmd === "discover_games_fast") {
        return {
          account_id: 111111,
          games: [
            ...installedIds.map((id) =>
              makeLocalGameDto({ app_id: id, name: `AppID ${id}`, name_resolved: false, is_installed: true, origin: "tools" })
            ),
            makeLocalGameDto({
              app_id: hiddenInstalledId,
              name: "Hidden Game",
              name_resolved: false,
              is_installed: true,
              origin: "tools",
            }),
            ...historicalIds.map((id) =>
              makeLocalGameDto({ app_id: id, name: `AppID ${id}`, name_resolved: false, is_installed: false, origin: "official" })
            ),
          ],
        };
      }
      if (cmd === "resolve_steam_media_batch") {
        return {};
      }
      if (cmd === "enrich_game_item") {
        if (historicalIds.includes(args.appId)) {
          return await new Promise((resolve) => {
            pendingEnrichResolvers.set(args.appId, () =>
              resolve({
                app_id: args.appId,
                name: `Historical ${args.appId}`,
                name_resolved: true,
                in_cloud: false,
                cloud_status: "none",
                last_sync_ts: null,
                file_count: 0,
                total_bytes: 0,
                total_size_formatted: "0 B",
                cover_url: null,
                header_url: null,
                hero_url: null,
                saves_loaded: true,
                metadata_fallback: false,
              })
            );
          });
        }
        return {
          app_id: args.appId,
          name: `Resolved ${args.appId}`,
          name_resolved: true,
          in_cloud: false,
          cloud_status: "none",
          last_sync_ts: null,
          file_count: 0,
          total_bytes: 0,
          total_size_formatted: "0 B",
          cover_url: null,
          header_url: null,
          hero_url: null,
          saves_loaded: true,
          metadata_fallback: false,
        };
      }
      return null;
    },
  });

  // Pre-seed uninstalled cloud game (always eligible because In Cloud tab is visible)
  sandbox.window.gameCatalogStore.upsertGames(
    [
      {
        account_id: 111111,
        app_id: cloudUninstalledId,
        folder_id: "fid_20001",
        name: `AppID ${cloudUninstalledId}`,
        name_resolved: false,
        origin: "cloud",
        details_state: "ready",
        file_count: 1,
        total_bytes: 512,
      },
    ],
    { source: "gdrive_cloud", replaceSource: true }
  );

  await sandbox.window.loadGamesCatalog({ force: false, silent: true, includeCloud: false });
  await new Promise((r) => setTimeout(r, 25));

  const initialEnrichIds = invokeCalls.filter((c) => c.cmd === "enrich_game_item").map((c) => c.args.appId);
  const initialMediaIds = invokeCalls
    .filter((c) => c.cmd === "resolve_steam_media_batch")
    .flatMap((c) => c.args.appIds || []);

  // Installed + cloudUninstalled are enriched; ZERO historical non-cloud & ZERO hidden
  for (const id of installedIds) {
    assert.ok(initialEnrichIds.includes(id), `installed game ${id} should be enriched`);
    assert.ok(initialMediaIds.includes(id), `installed game ${id} should request media`);
  }
  assert.ok(initialMediaIds.includes(cloudUninstalledId), "uninstalled cloud game must remain eligible for media");
  for (const id of historicalIds) {
    assert.ok(!initialEnrichIds.includes(id), `historical uninstalled game ${id} must NOT be enriched while toggle is OFF`);
    assert.ok(!initialMediaIds.includes(id), `historical uninstalled game ${id} must NOT request media while toggle is OFF`);
  }
  assert.ok(!initialEnrichIds.includes(hiddenInstalledId), "hidden game must NOT be enriched");
  assert.ok(!initialMediaIds.includes(hiddenInstalledId), "hidden game must NOT request media");

  // Toggle ON -> triggers on-demand enrichment and media for the 5 historical games
  const callsBeforeToggle = invokeCalls.length;
  sandbox.window.setShowAllGames(true);
  await new Promise((r) => setTimeout(r, 15));

  const afterToggleCalls = invokeCalls.slice(callsBeforeToggle);
  const onDemandMediaIds = afterToggleCalls
    .filter((c) => c.cmd === "resolve_steam_media_batch")
    .flatMap((c) => c.args.appIds || []);
  for (const id of historicalIds) {
    assert.ok(onDemandMediaIds.includes(id), `toggling ON must trigger media batch for ${id}`);
  }
  assert.ok(
    afterToggleCalls.some((c) => c.cmd === "enrich_game_item" && historicalIds.includes(c.args.appId)),
    "toggling ON must trigger enrich_game_item for historical games"
  );
  assert.ok(
    sandbox.window.gameCatalogStore.getPendingEnrichmentCount() > 0,
    "remaining historical games should still be queued while workers are in flight"
  );

  // Toggle OFF -> prunes remaining pending historical games from queue
  sandbox.window.setShowAllGames(false);
  assert.equal(
    sandbox.window.gameCatalogStore.getPendingEnrichmentCount(),
    0,
    "toggling OFF must prune ineligible pending historical games from enrichment queue"
  );

  // Unblock any in-flight mock workers cleanly
  for (const resolveFn of pendingEnrichResolvers.values()) resolveFn();
  await new Promise((r) => setTimeout(r, 15));
});

// ==========================================================================
// S-9 (AC-06 + edge case): Contextual empty state with direct actions
// ==========================================================================
test("S-9: empty state reports hidden uninstalled count with direct show-all action and handles all-installed-hidden edge case", async () => {
  const { sandbox, elements } = createAppSandbox({
    initialFilter: "official",
    invokeImpl: async (cmd, args) => {
      if (cmd === "hide_game") return [{ app_id: args.appId, name: args.name, hidden_at_ts: 1700000000 }];
      return [];
    },
  });

  // (a) 0 installed official games, 4 uninstalled official games
  sandbox.window.gameCatalogStore.upsertGames(
    [1, 2, 3, 4].map((n) =>
      makeLocalGameDto({
        app_id: 9000 + n,
        name: `Old Game ${n}`,
        origin: "official",
        is_installed: false,
        saves_loaded: true,
      })
    ),
    { source: "local", replaceSource: true }
  );

  sandbox.window.renderGamesCatalog();

  assert.equal(elements.get("games-empty-state").style.display, "flex");
  assert.ok(
    elements.get("games-empty-desc").textContent.includes("4"),
    "empty description must mention the 4 hidden uninstalled games"
  );
  assert.equal(elements.get("games-empty-actions").style.display, "flex");
  assert.ok(elements.get("games-empty-actions").innerHTML.includes('data-empty-action="show-all"'));

  // Clicking the show-all empty-state button enables toggle and reveals all 4 games
  const btnShowAll = elements.get("games-empty-actions").querySelector('[data-empty-action="show-all"]');
  assert.ok(btnShowAll && typeof btnShowAll.onclick === "function");
  btnShowAll.onclick();
  assert.equal(sandbox.window.getShowAllGames(), true);
  assert.equal(elements.get("games-empty-state").style.display, "none");
  assert.equal(elements.get("games-grid").children.length, 4);

  // (b) Reset to toggle OFF with 1 installed tools game and hide it -> all installed hidden edge case
  sandbox.window.setShowAllGames(false);
  sandbox.window.gameCatalogStore.upsertGames(
    [
      makeLocalGameDto({
        app_id: 1245620,
        name: "ELDEN RING",
        origin: "tools",
        is_installed: true,
        saves_loaded: true,
      }),
    ],
    { source: "local", replaceSource: true }
  );
  vm.runInContext(`activeGameFilter = "tools";`, sandbox);
  await sandbox.window.hideGameFromCatalog(1245620);

  assert.equal(elements.get("games-empty-state").style.display, "flex");
  assert.ok(
    elements.get("games-empty-desc").textContent.includes("1"),
    "all-installed-hidden empty state must report ignored count"
  );
  assert.ok(elements.get("games-empty-actions").innerHTML.includes('data-empty-action="manage-hidden"'));
});

// ==========================================================================
// S-10 (AC-07): Hide action in Grid, List, and Detail Modal
// ==========================================================================
test("S-10: hiding a game from grid card, list row, or detail modal removes it immediately across all tabs, closes detail modal, updates counters, and shows toast", async () => {
  const { sandbox, elements, invokeCalls } = createAppSandbox({
    initialFilter: "tools",
    invokeImpl: async (cmd, args) => {
      if (cmd === "hide_game") {
        return [{ app_id: args.appId, name: args.name, hidden_at_ts: 1700000000 }];
      }
      return [];
    },
  });

  sandbox.window.gameCatalogStore.upsertGames(
    [
      makeLocalGameDto({ app_id: 1245620, name: "ELDEN RING", origin: "tools", is_installed: true, saves_loaded: true }),
      makeLocalGameDto({ app_id: 292030, name: "The Witcher 3", origin: "official", is_installed: true, saves_loaded: true }),
    ],
    { source: "local", replaceSource: true }
  );
  sandbox.window.gameCatalogStore.upsertGames(
    [
      {
        account_id: 111111,
        app_id: 1245620,
        folder_id: "fid_1245620",
        name: "ELDEN RING",
        details_state: "ready",
        file_count: 2,
        total_bytes: 2048,
      },
    ],
    { source: "gdrive_cloud", replaceSource: true }
  );

  // 1. Grid view includes .game-card-hide-btn calling hideGameFromCatalog
  sandbox.window.renderGamesCatalog();
  assert.equal(elements.get("games-grid").children.length, 1);
  assert.ok(elements.get("games-grid").children[0].innerHTML.includes("game-card-hide-btn"));
  assert.ok(elements.get("games-grid").children[0].innerHTML.includes("hideGameFromCatalog(1245620)"));

  // 2. List view includes .btn-hide-game calling hideGameFromCatalog
  vm.runInContext(`currentGamesViewMode = "list"; renderGamesCatalog();`, sandbox);
  assert.equal(elements.get("games-table-tbody").children.length, 1);
  assert.ok(elements.get("games-table-tbody").children[0].innerHTML.includes("btn-hide-game"));
  assert.ok(elements.get("games-table-tbody").children[0].innerHTML.includes("hideGameFromCatalog(1245620)"));

  // 3. Open Detail Modal for 1245620 and hide from #btn-detail-hide-game
  vm.runInContext(`currentGamesViewMode = "grid"; openGameDetailModal("1245620");`, sandbox);
  assert.equal(elements.get("modal-game-detail").style.display, "flex");
  assert.equal(typeof elements.get("btn-detail-hide-game").onclick, "function");

  await elements.get("btn-detail-hide-game").onclick();

  // Detail modal auto-closes, game disappears from Tools/Cloud/All counters, badge shows 1, toast appears
  assert.equal(elements.get("modal-game-detail").style.display, "none");
  assert.equal(elements.get("games-count-tools").textContent, 0);
  assert.equal(elements.get("games-count-cloud").textContent, 0);
  assert.equal(elements.get("games-count-all").textContent, 1);
  assert.equal(elements.get("games-count-official").textContent, 1);
  assert.equal(elements.get("games-hidden-count-badge").textContent, "1");
  assert.equal(elements.get("games-hidden-count-badge").style.display, "inline-flex");
  assert.ok(elements.get("toast").textContent.includes("ELDEN RING"));
  assert.ok(invokeCalls.some((c) => c.cmd === "hide_game" && c.args.appId === 1245620));
});

// ==========================================================================
// S-11 (AC-08): Hydration before first render on restart + IPC persistence + rollback
// ==========================================================================
test("S-11: hidden games hydrate before first render on restart and hide_game/unhide_game persist via Tauri IPC", async () => {
  let rejectHide = false;
  const { sandbox, elements, invokeCalls } = createAppSandbox({
    initialFilter: "tools",
    invokeImpl: async (cmd, args) => {
      if (cmd === "get_hidden_games") {
        return [{ app_id: 1245620, name: "ELDEN RING", hidden_at_ts: 1700000000 }];
      }
      if (cmd === "discover_games_fast") {
        return {
          account_id: 111111,
          games: [
            makeLocalGameDto({ app_id: 1245620, name: "ELDEN RING", origin: "tools", is_installed: true }),
            makeLocalGameDto({ app_id: 292030, name: "The Witcher 3", origin: "tools", is_installed: true }),
          ],
        };
      }
      if (cmd === "hide_game") {
        if (rejectHide) throw new Error("Disk full");
        return [
          { app_id: 1245620, name: "ELDEN RING", hidden_at_ts: 1700000000 },
          { app_id: args.appId, name: args.name, hidden_at_ts: 1700000100 },
        ];
      }
      if (cmd === "resolve_steam_media_batch") return {};
      if (cmd === "enrich_game_item") {
        return {
          app_id: args.appId,
          name: null,
          name_resolved: true,
          in_cloud: false,
          cloud_status: "none",
          last_sync_ts: null,
          file_count: 0,
          total_bytes: 0,
          total_size_formatted: "0 B",
          cover_url: null,
          header_url: null,
          hero_url: null,
          saves_loaded: true,
          metadata_fallback: false,
        };
      }
      return null;
    },
  });

  // Track rendered AppIDs on every render call to assert ZERO flash of hidden game 1245620
  const renderedAppIdSnapshots = [];
  const origAppend = elements.get("games-grid").appendChild.bind(elements.get("games-grid"));
  elements.get("games-grid").appendChild = (child) => {
    renderedAppIdSnapshots.push(child.dataset.appId);
    return origAppend(child);
  };

  await sandbox.window.loadGamesCatalog({ force: false, silent: true, includeCloud: false });
  await new Promise((r) => setTimeout(r, 20));

  assert.ok(!renderedAppIdSnapshots.includes("1245620"), "persisted hidden game must NEVER flash during first render");
  assert.ok(renderedAppIdSnapshots.includes("292030"), "non-hidden installed game must render");
  assert.ok(
    !invokeCalls.some((c) => c.cmd === "enrich_game_item" && c.args.appId === 1245620),
    "persisted hidden game must NOT enter enrichment"
  );
  assert.equal(elements.get("games-hidden-count-badge").textContent, "1");

  // Error rollback on hide_game rejection
  rejectHide = true;
  const ok = await sandbox.window.hideGameFromCatalog(292030);
  assert.equal(ok, false);
  assert.equal(sandbox.window.isGameHidden(292030), false, "failed hide_game must roll back hiddenGamesMap");
  assert.equal(elements.get("games-count-tools").textContent, 1, "failed hide_game must restore counts");
  assert.ok(elements.get("toast").textContent.includes("Disk full"), "failed hide_game must show error toast");
});

// ==========================================================================
// S-12 (AC-09 + edge cases): Hidden modal fallback titles, contextual restore & restore all
// ==========================================================================
test("S-12: hidden games modal displays fallback titles for uncached games, restores single game with contextual toast, and restores all at once", async () => {
  const persisted = [
    { app_id: 999001, name: null, hidden_at_ts: 1700000300 },
    { app_id: 999002, name: "Cloud Backup Game", hidden_at_ts: 1700000200 },
    { app_id: 999003, name: "Local Uninstalled Game", hidden_at_ts: 1700000100 },
  ];

  const { sandbox, elements } = createAppSandbox({
    initialFilter: "tools",
    invokeImpl: async (cmd, args) => {
      if (cmd === "get_hidden_games") return persisted.slice();
      if (cmd === "unhide_game") {
        const idx = persisted.findIndex((g) => g.app_id === args.appId);
        if (idx !== -1) persisted.splice(idx, 1);
        return persisted.slice();
      }
      if (cmd === "unhide_all_games") {
        persisted.length = 0;
        return [];
      }
      return null;
    },
  });

  // Seed store: 999002 is uninstalled + cloud; 999003 is uninstalled + local only; 999001 is uncached
  sandbox.window.gameCatalogStore.upsertGames(
    [
      makeLocalGameDto({ app_id: 999003, name: "Local Uninstalled Game", origin: "tools", is_installed: false, saves_loaded: true }),
    ],
    { source: "local", replaceSource: true }
  );
  sandbox.window.gameCatalogStore.upsertGames(
    [
      {
        account_id: 111111,
        app_id: 999002,
        folder_id: "fid_999002",
        name: "Cloud Backup Game",
        origin: "cloud",
        details_state: "ready",
        file_count: 1,
        total_bytes: 1024,
      },
    ],
    { source: "gdrive_cloud", replaceSource: true }
  );

  await sandbox.window.loadHiddenGames({ force: true });
  sandbox.window.openHiddenGamesModal();

  assert.equal(elements.get("modal-hidden-games").style.display, "flex");
  assert.equal(elements.get("hidden-games-list").children.length, 3);
  assert.ok(
    elements.get("hidden-games-list").children[0].innerHTML.includes("AppID 999001"),
    "uncached hidden game must display AppID fallback"
  );

  // Restore uninstalled cloud game while toggle is OFF -> contextual cloud toast
  await sandbox.window.unhideGameFromCatalog(999002);
  assert.ok(
    elements.get("toast").textContent.includes("In Cloud"),
    `expected contextual cloud restore toast, got: ${elements.get("toast").textContent}`
  );
  assert.equal(elements.get("games-count-cloud").textContent, 1);

  // Restore uninstalled local-only game while toggle is OFF -> contextual show-all toast
  await sandbox.window.unhideGameFromCatalog(999003);
  assert.ok(
    elements.get("toast").textContent.includes("Show all games"),
    `expected contextual uninstalled restore toast, got: ${elements.get("toast").textContent}`
  );

  // Restore all remaining (999001)
  await sandbox.window.unhideAllGamesFromCatalog();
  assert.equal(sandbox.window.getHiddenGamesList().length, 0);
  assert.equal(elements.get("games-hidden-count-badge").style.display, "none");
  assert.equal(elements.get("hidden-games-empty").style.display, "block");
  assert.equal(elements.get("btn-restore-all-hidden-games").style.display, "none");
});

// ==========================================================================
// S-13 (AC-10): 100% pt-BR and en-US i18n parity + live modal language switch
// ==========================================================================
test("S-13: i18n.js has 100% pt-BR and en-US parity for all new games.* keys and switches language live including open hidden modal", async () => {
  const { sandbox, elements } = createAppSandbox({
    initialLang: "en-US",
    invokeImpl: async (cmd) => {
      if (cmd === "get_hidden_games") {
        return [{ app_id: 1245620, name: "ELDEN RING", hidden_at_ts: 1700000000 }];
      }
      return null;
    },
  });

  const requiredKeys = [
    "games.toggle_show_all",
    "games.toggle_show_all_title",
    "games.btn_hidden_games",
    "games.btn_hidden_games_title",
    "games.btn_hide_game",
    "games.btn_hide_game_title",
    "games.badge_not_installed",
    "games.badge_installed",
    "games.empty_installed_title",
    "games.empty_installed_desc",
    "games.empty_installed_and_ignored_desc",
    "games.empty_all_ignored_title",
    "games.empty_all_ignored_desc",
    "games.empty_action_show_all",
    "games.empty_action_manage_hidden",
    "games.hidden_modal_title",
    "games.hidden_modal_subtitle",
    "games.hidden_modal_notice",
    "games.hidden_modal_empty",
    "games.btn_restore_game",
    "games.btn_restore_all",
    "games.toast_game_hidden",
    "games.toast_game_restored",
    "games.toast_game_restored_uninstalled",
    "games.toast_game_restored_uninstalled_cloud",
    "games.toast_all_restored",
    "games.toast_hide_error",
    "games.ctx_view_details",
    "games.ctx_open_steam",
    "games.ctx_copy_appid",
    "games.ctx_open_vault",
    "games.ctx_hide_game",
    "games.ctx_appid_copied",
  ];

  const extractPlaceholders = (str) => Array.from(String(str).matchAll(/\{[a-zA-Z0-9_]+\}/g)).map((m) => m[0]).sort();

  const locales = vm.runInContext("CHRONO_LOCALES", sandbox);
  const enDict = locales["en-US"];
  const ptDict = locales["pt-BR"];

  for (const key of requiredKeys) {
    assert.ok(typeof enDict[key] === "string" && enDict[key].trim().length > 0, `missing en-US key: ${key}`);
    assert.ok(typeof ptDict[key] === "string" && ptDict[key].trim().length > 0, `missing pt-BR key: ${key}`);
    assert.deepEqual(
      extractPlaceholders(enDict[key]),
      extractPlaceholders(ptDict[key]),
      `placeholder mismatch between en-US and pt-BR for key ${key}`
    );
  }

  // Open hidden games modal in en-US, then switch live to pt-BR
  await sandbox.window.loadHiddenGames({ force: true });
  sandbox.window.openHiddenGamesModal();
  assert.ok(elements.get("hidden-games-list").children[0].innerHTML.includes("Restore"));

  sandbox.window.applyLanguage("pt-BR", true);
  assert.ok(
    elements.get("hidden-games-list").children[0].innerHTML.includes("Restaurar"),
    "switching language while hidden games modal is open must re-render rows in pt-BR immediately"
  );
});

// ==========================================================================
// S-14 (AC-10): HTML structure & Fluent Dark/Light CSS rules
// ==========================================================================
test("S-14: index.html and styles.css declare all visibility controls, hidden modal structure, and Fluent Dark/Light theme rules", () => {
  const html = fs.readFileSync(path.join(uiDir, "index.html"), "utf8");
  const css = fs.readFileSync(path.join(uiDir, "styles.css"), "utf8");

  const requiredIds = [
    'id="games-show-all-wrap"',
    'id="check-games-show-all"',
    'id="btn-manage-hidden-games"',
    'id="games-hidden-count-badge"',
    'id="games-empty-actions"',
    'id="btn-detail-hide-game"',
    'id="modal-hidden-games"',
    'id="btn-close-hidden-games-modal"',
    'id="btn-close-hidden-games-footer"',
    'id="hidden-games-empty"',
    'id="hidden-games-list"',
    'id="btn-restore-all-hidden-games"',
    'id="game-context-menu"',
    'class="games-toolbar-primary"',
    'class="games-toolbar-secondary"',
  ];
  for (const attr of requiredIds) {
    assert.ok(html.includes(attr), `index.html missing ${attr}`);
  }

  const requiredI18nAttrs = [
    'data-i18n="games.toggle_show_all"',
    'data-i18n="games.btn_hidden_games"',
    'data-i18n="games.btn_hide_game"',
    'data-i18n="games.hidden_modal_title"',
    'data-i18n="games.hidden_modal_subtitle"',
    'data-i18n="games.hidden_modal_notice"',
    'data-i18n="games.hidden_modal_empty"',
    'data-i18n="games.btn_restore_all"',
  ];
  for (const attr of requiredI18nAttrs) {
    assert.ok(html.includes(attr), `index.html missing ${attr}`);
  }

  const requiredCssSelectors = [
    ".games-visibility-controls",
    ".games-show-all-toggle",
    ".games-show-all-toggle.is-active",
    ".btn-hidden-games-pill",
    ".btn-hidden-games-pill.has-hidden",
    ".game-card-title-row",
    ".game-card-hide-btn",
    ".btn-hide-game",
    ".game-not-installed-pill",
    ".games-empty-actions",
    ".hidden-games-dialog",
    ".hidden-games-list",
    ".hidden-game-row",
    '[data-theme="light"] .games-show-all-toggle',
    '[data-theme="light"] .btn-hidden-games-pill',
    '[data-theme="light"] .hidden-game-row',
    ".games-toolbar-primary",
    ".games-toolbar-secondary",
    "minmax(190px, 1fr)",
    ".fluent-context-menu",
    ".context-menu-item",
    ".context-menu-divider",
    '[data-theme="light"] .fluent-context-menu',
  ];
  for (const sel of requiredCssSelectors) {
    assert.ok(css.includes(sel), `styles.css missing selector: ${sel}`);
  }
});

// ==========================================================================
// S-15 (AC-11): Search, view switcher, cloud account filter, metadata refresh & system AppIDs
// ==========================================================================
test("S-15: search, view switcher, cloud account filter, metadata refresh, and system AppID exclusion continue working with toggle and hidden games active", async () => {
  const { sandbox, elements } = createAppSandbox({
    initialFilter: "all",
    invokeImpl: async (cmd) => {
      if (cmd === "get_hidden_games") {
        return [{ app_id: 292030, name: "The Witcher 3", hidden_at_ts: 1700000000 }];
      }
      if (cmd === "discover_games_fast") {
        return {
          account_id: 111111,
          games: [
            makeLocalGameDto({ app_id: 1245620, name: "ELDEN RING", origin: "tools", is_installed: true, saves_loaded: true }),
            makeLocalGameDto({ app_id: 1091500, name: "Cyberpunk 2077", origin: "tools", is_installed: false, saves_loaded: true }),
            makeLocalGameDto({ app_id: 292030, name: "The Witcher 3", origin: "official", is_installed: true, saves_loaded: true }),
            // System AppIDs that must ALWAYS be excluded even with showAllGames=true
            makeLocalGameDto({ app_id: 241100, name: "Steam Controller", origin: "official", is_installed: true, saves_loaded: true }),
            makeLocalGameDto({ app_id: 760, name: "Screenshots", origin: "official", is_installed: true, saves_loaded: true }),
            makeLocalGameDto({ app_id: 7, name: "Steam Client", origin: "official", is_installed: true, saves_loaded: true }),
          ],
        };
      }
      if (cmd === "resolve_steam_media_batch") return {};
      return null;
    },
  });

  await sandbox.window.loadGamesCatalog({ force: false, silent: true, includeCloud: false });

  // Search for uninstalled game "Cyberpunk" with toggle OFF -> 0 results
  vm.runInContext(`gamesSearchQuery = "Cyberpunk"; renderGamesCatalog();`, sandbox);
  assert.equal(elements.get("games-empty-state").style.display, "flex");

  // Turn toggle ON without clearing search -> Cyberpunk appears immediately
  sandbox.window.setShowAllGames(true);
  assert.equal(elements.get("games-grid").children.length, 1);
  assert.equal(elements.get("games-grid").children[0].dataset.appId, "1091500");

  // Clear search with toggle ON -> ELDEN RING + Cyberpunk visible; Witcher 3 (hidden) & system AppIDs (241100, 760, 7) excluded
  vm.runInContext(`gamesSearchQuery = ""; renderGamesCatalog();`, sandbox);
  const visibleIds = elements.get("games-grid").children.map((c) => c.dataset.appId);
  assert.deepEqual(visibleIds.sort(), ["1091500", "1245620"]);
  assert.ok(!visibleIds.includes("292030"), "hidden game must stay excluded");
  assert.ok(!visibleIds.includes("241100"));
  assert.ok(!visibleIds.includes("760"));
  assert.ok(!visibleIds.includes("7"));

  // List view works cleanly with toggle ON and hidden active
  vm.runInContext(`currentGamesViewMode = "list"; renderGamesCatalog();`, sandbox);
  assert.equal(elements.get("games-table-tbody").children.length, 2);

  // refreshGamesMetadataOnly preserves hidden state and keeps system AppIDs excluded
  await sandbox.window.refreshGamesMetadataOnly();
  const afterRefreshIds = elements.get("games-table-tbody").children.map((c) => c.dataset.appId);
  assert.deepEqual(afterRefreshIds.sort(), ["1091500", "1245620"]);
  assert.ok(!afterRefreshIds.includes("292030"), "hidden game must remain hidden after metadata refresh");
});

// ==========================================================================
// S-16: Custom Fluent context menu on right-click (cards & list rows)
// ==========================================================================
test("S-16: right-click on game card or list row opens custom Fluent context menu, clamps to viewport, runs actions, and closes on Escape/outside click", async () => {
  const { sandbox, elements, invokeCalls, copiedTexts, documentMock } = createAppSandbox({
    initialFilter: "tools",
    initialLang: "pt-BR",
    invokeImpl: async (cmd, args) => {
      if (cmd === "hide_game") {
        return [{ app_id: args.appId, name: args.name, hidden_at_ts: 1700000000 }];
      }
      if (cmd === "open_directory") {
        if (String(args.path).includes("1245620")) {
          return { success: false, message: "not found" };
        }
        return { success: true, message: "ok" };
      }
      return null;
    },
  });

  sandbox.window.gameCatalogStore.upsertGames(
    [
      makeLocalGameDto({
        app_id: 1245620,
        name: "ELDEN RING",
        origin: "tools",
        is_installed: true,
        saves_loaded: true,
        has_save_hint: true,
      }),
    ],
    { source: "local", replaceSource: true }
  );

  // 1. Right-click on Grid card triggers preventDefault + opens menu clamped within viewport
  sandbox.window.renderGamesCatalog();
  const card = elements.get("games-grid").children[0];
  let prevented = false;
  let stopped = false;
  card.dispatchEvent({
    type: "contextmenu",
    clientX: 980,
    clientY: 680,
    preventDefault: () => {
      prevented = true;
    },
    stopPropagation: () => {
      stopped = true;
    },
  });

  const menu = elements.get("game-context-menu");
  assert.equal(prevented, true, "contextmenu must prevent native WebView2 menu");
  assert.equal(stopped, true, "contextmenu must stop propagation");
  assert.equal(menu.style.display, "flex");
  assert.ok(parseInt(menu.style.left, 10) <= 1000 - 220 - 8, "menu X must clamp inside viewport");
  assert.ok(parseInt(menu.style.top, 10) <= 700 - 200 - 8, "menu Y must clamp inside viewport");

  const actions = menu.children.filter((c) => c.dataset?.ctxAction).map((c) => c.dataset.ctxAction);
  assert.deepEqual(actions, ["details", "steam", "copy-appid", "open-vault", "hide"]);
  assert.ok(menu.children.some((c) => c.classList.contains("context-menu-divider")));

  // 2. Copy AppID action copies to clipboard, closes menu, and shows localized toast
  const copyBtn = menu.children.find((c) => c.dataset?.ctxAction === "copy-appid");
  copyBtn.onclick({ stopPropagation() {} });
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(menu.style.display, "none");
  assert.deepEqual(copiedTexts, ["1245620"]);
  assert.equal(elements.get("toast").textContent, "AppID 1245620 copiado!");

  // 3. Re-open on List row and close with Escape
  vm.runInContext(`currentGamesViewMode = "list"; renderGamesCatalog();`, sandbox);
  const row = elements.get("games-table-tbody").children[0];
  row.dispatchEvent({
    type: "contextmenu",
    clientX: 120,
    clientY: 160,
    preventDefault() {},
    stopPropagation() {},
  });
  assert.equal(menu.style.display, "flex");
  documentMock.dispatchEvent({ type: "keydown", key: "Escape" });
  assert.equal(menu.style.display, "none", "Escape key must close context menu");

  // 4. Re-open and close on outside click
  sandbox.window.openGameContextMenu({ clientX: 100, clientY: 100, preventDefault() {}, stopPropagation() {} }, "1245620");
  assert.equal(menu.style.display, "flex");
  documentMock.dispatchEvent({ type: "click", target: elements.get("page-games") });
  assert.equal(menu.style.display, "none", "clicking outside must close context menu");

  // 5. Open Vault folder action tries game subfolder then falls back to vault root
  sandbox.window.openGameContextMenu({ clientX: 100, clientY: 100, preventDefault() {}, stopPropagation() {} }, "1245620");
  const vaultBtn = menu.children.find((c) => c.dataset?.ctxAction === "open-vault");
  vaultBtn.onclick({ stopPropagation() {} });
  await new Promise((r) => setTimeout(r, 10));
  const dirCalls = invokeCalls.filter((c) => c.cmd === "open_directory").map((c) => c.args.path);
  assert.deepEqual(dirCalls, ["C:\\Vault\\111111\\1245620", "C:\\Vault"]);

  // 6. Hide action from context menu hides the game immediately and persists
  sandbox.window.openGameContextMenu({ clientX: 100, clientY: 100, preventDefault() {}, stopPropagation() {} }, "1245620");
  const hideBtn = menu.children.find((c) => c.dataset?.ctxAction === "hide");
  hideBtn.onclick({ stopPropagation() {} });
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(sandbox.window.isGameHidden(1245620), true);
  assert.ok(invokeCalls.some((c) => c.cmd === "hide_game" && c.args.appId === 1245620));

  // 7. Pressing Escape closes #modal-hidden-games when open
  sandbox.window.openHiddenGamesModal();
  assert.equal(elements.get("modal-hidden-games").style.display, "flex");
  documentMock.dispatchEvent({ type: "keydown", key: "Escape" });
  assert.equal(
    elements.get("modal-hidden-games").style.display,
    "none",
    "Escape key must close #modal-hidden-games when open"
  );
});
