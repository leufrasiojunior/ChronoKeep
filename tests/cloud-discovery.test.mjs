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

function createDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeMockElement(id = "") {
  const classes = new Set();
  const children = [];
  const el = {
    id,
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
    appendChild(child) {
      child.parentElement = el;
      children.push(child);
      return child;
    },
    querySelector(sel) {
      if (sel && sel.startsWith(".")) {
        const cls = sel.slice(1);
        const found = children.find((c) => c.classList && c.classList.contains(cls));
        if (found) return found;
      }
      if (sel && sel.includes("data-detail-saves-action")) {
        const m = sel.match(/data-detail-saves-action="([^"]+)"/);
        if (m && el.innerHTML.includes(`data-detail-saves-action="${m[1]}"`)) {
          return makeMockElement();
        }
      }
      return null;
    },
    querySelectorAll() {
      return [];
    },
    addEventListener() {},
    removeEventListener() {},
  };
  return el;
}

function createAppSandbox({ invokeImpl, fastTimers = false } = {}) {
  const elements = new Map([
    ["games-cloud-status-banner", makeMockElement("games-cloud-status-banner")],
    ["home-gdrive-discovery-banner", makeMockElement("home-gdrive-discovery-banner")],
    ["provider-gdrive-discovery-banner", makeMockElement("provider-gdrive-discovery-banner")],
    ["games-refresh-indicator", makeMockElement("games-refresh-indicator")],
    ["games-refresh-indicator-text", makeMockElement("games-refresh-indicator-text")],
    ["btn-refresh-games", makeMockElement("btn-refresh-games")],
    ["btn-refresh-games-metadata", makeMockElement("btn-refresh-games-metadata")],
    ["games-cloud-account-filter-wrap", makeMockElement("games-cloud-account-filter-wrap")],
    ["games-cloud-account-select", makeMockElement("games-cloud-account-select")],
    ["page-games", makeMockElement("page-games")],
    ["modal-game-detail", makeMockElement("modal-game-detail")],
    ["detail-hero-banner", makeMockElement("detail-hero-banner")],
    ["detail-hero-img", makeMockElement("detail-hero-img")],
    ["modal-detail-title", makeMockElement("modal-detail-title")],
    ["detail-badge-appid", makeMockElement("detail-badge-appid")],
    ["detail-badge-origin", makeMockElement("detail-badge-origin")],
    ["detail-badge-account", makeMockElement("detail-badge-account")],
    ["detail-cloud-status", makeMockElement("detail-cloud-status")],
    ["detail-cloud-last-sync", makeMockElement("detail-cloud-last-sync")],
    ["detail-cloud-icon-box", makeMockElement("detail-cloud-icon-box")],
    ["detail-saves-count", makeMockElement("detail-saves-count")],
    ["detail-saves-size", makeMockElement("detail-saves-size")],
    ["detail-playtime-val", makeMockElement("detail-playtime-val")],
    ["detail-last-played", makeMockElement("detail-last-played")],
    ["detail-saves-cloud-pill", makeMockElement("detail-saves-cloud-pill")],
    ["detail-saves-local-pill", makeMockElement("detail-saves-local-pill")],
    ["detail-saves-status", makeMockElement("detail-saves-status")],
    ["detail-saves-list-wrap", makeMockElement("detail-saves-list-wrap")],
    ["detail-saves-tbody", makeMockElement("detail-saves-tbody")],
    ["btn-detail-download-cloud", makeMockElement("btn-detail-download-cloud")],
    ["btn-detail-download-cloud-label", makeMockElement("btn-detail-download-cloud-label")],
    ["games-count-tools", makeMockElement("games-count-tools")],
    ["games-count-official", makeMockElement("games-count-official")],
    ["games-count-cloud", makeMockElement("games-count-cloud")],
    ["games-count-all", makeMockElement("games-count-all")],
  ]);
  elements.get("modal-game-detail").style.display = "none";
  elements.get("page-games").classList.add("active");

  const warnCalls = [];
  const invokeCalls = [];
  const storage = new Map();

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
    addEventListener() {},
    removeEventListener() {},
  };

  const sandboxSetTimeout = fastTimers
    ? (fn, ms) => setTimeout(fn, Math.min(Number(ms) || 0, 25))
    : setTimeout;
  const sandboxSetInterval = fastTimers
    ? (fn, ms) => setInterval(fn, Math.min(Number(ms) || 0, 25))
    : setInterval;

  const sandbox = {
    console: {
      log() {},
      debug() {},
      info() {},
      error() {},
      warn(...args) {
        warnCalls.push(args);
      },
    },
    navigator: { language: "en-US" },
    document: documentMock,
    CSS: { escape: (v) => String(v) },
    localStorage: {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
      removeItem: (k) => storage.delete(k),
    },
    setTimeout: sandboxSetTimeout,
    clearTimeout,
    setInterval: sandboxSetInterval,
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
  sandbox.window.addEventListener = () => {};
  sandbox.window.removeEventListener = () => {};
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

  // Configure active cloud tab and connected Drive state for banner assertions
  vm.runInContext(
    `
    appConfig.gdrive_connected = true;
    appConfig.steam_dir = "C:\\\\Steam";
    appConfig.vault_dir = "C:\\\\Vault";
    activeGameFilter = "cloud";
    `,
    sandbox
  );

  return { sandbox, elements, warnCalls, invokeCalls };
}

test("app.js parses cleanly without syntax errors", () => {
  const appSrc = fs.readFileSync(path.join(uiDir, "app.js"), "utf8");
  assert.doesNotThrow(() => new vm.Script(appSrc, { filename: "app.js" }));
});

test("coalesces concurrent calls with same context into a single discover_cloud_game_folders IPC call", async () => {
  const deferred = createDeferred();
  const { sandbox, invokeCalls } = createAppSandbox({
    invokeImpl: async (cmd) => {
      if (cmd === "discover_cloud_game_folders") {
        return await deferred.promise;
      }
      return null;
    },
  });

  const progressA = [];
  const progressB = [];

  const p1 = sandbox.window.discoverCloudGamesAfterConnect({
    force: false,
    silent: true,
    onProgress: (ev) => progressA.push(ev.status),
  });
  const p2 = sandbox.window.discoverCloudGamesAfterConnect({
    force: false,
    silent: false,
    onProgress: (ev) => progressB.push(ev.status),
  });

  const discoverCalls = invokeCalls.filter((c) => c.cmd === "discover_cloud_game_folders");
  assert.equal(discoverCalls.length, 1, "expected exactly 1 backend IPC call for concurrent Phase 1");

  deferred.resolve({
    status: "found",
    account_mode: "active_account",
    active_local_account: 111,
    accounts_found: [111],
    multiple_accounts: false,
    games_count: 1,
    ready_count: 1,
    pending_count: 0,
    saves_count: 3,
    total_bytes: 4096,
    total_size_formatted: "4.0 KB",
    from_cache: false,
    rate_limited: false,
    retry_after_ms: null,
    games: [
      {
        account_id: 111,
        app_id: 1245620,
        folder_id: "fid_1245620",
        name: "ELDEN RING",
        name_resolved: true,
        details_state: "ready",
        file_count: 3,
        total_bytes: 4096,
        total_size_formatted: "4.0 KB",
        last_sync_ts: 1760000000,
        change_number: 5,
        has_manifest: true,
        cover_url: "",
        hero_url: "",
        header_url: "",
      },
    ],
    message: "1 game found",
    error: null,
  });

  const [res1, res2] = await Promise.all([p1, p2]);
  assert.equal(res1.status, "found");
  assert.equal(res2.status, "found");
  assert.equal(res1.gamesCount, 1);
  assert.equal(res2.gamesCount, 1);
  assert.deepEqual(progressA, ["loading", "found"]);
  assert.deepEqual(progressB, ["loading", "found"]);
});

test("force: true starts a new generation instead of returning TTL cache", async () => {
  let seq = 0;
  const { sandbox, invokeCalls } = createAppSandbox({
    invokeImpl: async (cmd) => {
      if (cmd === "discover_cloud_game_folders") {
        seq += 1;
        return {
          status: "found",
          account_mode: "active_account",
          active_local_account: 111,
          accounts_found: [111],
          multiple_accounts: false,
          games_count: seq,
          ready_count: 1,
          pending_count: 0,
          saves_count: seq * 2,
          total_bytes: 1024 * seq,
          total_size_formatted: `${seq}.0 KB`,
          from_cache: false,
          rate_limited: false,
          retry_after_ms: null,
          games: [
            {
              account_id: 111,
              app_id: 1245620,
              folder_id: "fid_1245620",
              name: "ELDEN RING",
              name_resolved: true,
              details_state: "ready",
              file_count: seq * 2,
              total_bytes: 1024 * seq,
              total_size_formatted: `${seq}.0 KB`,
              last_sync_ts: 1760000000 + seq,
              change_number: seq,
              has_manifest: true,
              cover_url: "",
              hero_url: "",
              header_url: "",
            },
          ],
          message: "ok",
          error: null,
        };
      }
      return null;
    },
  });

  const first = await sandbox.window.discoverCloudGamesAfterConnect({ force: false, silent: true });
  assert.equal(first.status, "found");
  assert.equal(first.gamesCount, 1);

  // Within TTL with force: false -> returns cached result without calling backend again
  const cached = await sandbox.window.discoverCloudGamesAfterConnect({ force: false, silent: true });
  assert.equal(cached.gamesCount, 1);
  assert.equal(
    invokeCalls.filter((c) => c.cmd === "discover_cloud_game_folders").length,
    1,
    "TTL cache should serve second !force call"
  );

  // With force: true -> bypasses TTL cache and invokes backend again
  const forced = await sandbox.window.discoverCloudGamesAfterConnect({ force: true, silent: true });
  assert.equal(forced.status, "found");
  assert.equal(forced.gamesCount, 2);
  const discoverCalls = invokeCalls.filter((c) => c.cmd === "discover_cloud_game_folders");
  assert.equal(discoverCalls.length, 2);
  assert.equal(discoverCalls[1].args.forceRefresh, true);
});

test("propagates diagnostic error details to cloudDiscoveryState, banners, and console.warn without tokens", async () => {
  const responses = [
    {
      status: "error",
      account_mode: "none",
      active_local_account: 111,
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
      message: "Failed to list backup accounts on Google Drive.",
      error: "drive_accounts_list_error [http=503 reason=backendError attempts=2]",
    },
    {
      status: "error",
      account_mode: "none",
      active_local_account: 111,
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
      message: "Failed to query ChronoKeep root folder.",
      error: "drive_root_lookup_error [winhttp=12002 stage=recv attempts=2]",
    },
  ];
  let idx = 0;

  const { sandbox, elements, warnCalls } = createAppSandbox({
    invokeImpl: async (cmd) => {
      if (cmd === "discover_cloud_game_folders") {
        return responses[idx++];
      }
      return null;
    },
  });

  // Case 1: HTTP 503 backendError diagnostic
  const err1 = await sandbox.window.discoverCloudGamesAfterConnect({ force: true, silent: false });
  assert.equal(err1.status, "error");
  assert.equal(err1.error, "drive_accounts_list_error [http=503 reason=backendError attempts=2]");
  assert.equal(
    sandbox.window.getCloudDiscoveryState().error,
    "drive_accounts_list_error [http=503 reason=backendError attempts=2]"
  );
  assert.ok(
    elements
      .get("games-cloud-status-banner")
      .innerHTML.includes("drive_accounts_list_error [http=503 reason=backendError attempts=2]")
  );
  assert.ok(
    elements
      .get("home-gdrive-discovery-banner")
      .innerHTML.includes("drive_accounts_list_error [http=503 reason=backendError attempts=2]")
  );
  assert.equal(warnCalls.length, 1);
  assert.equal(warnCalls[0][0], "[ChronoKeep Cloud] discovery failed:");
  assert.deepEqual(
    { ...warnCalls[0][1] },
    {
      status: "error",
      error: "drive_accounts_list_error [http=503 reason=backendError attempts=2]",
      accountMode: "none",
    }
  );
  assert.ok(!JSON.stringify(warnCalls[0]).includes("Bearer"));

  // Case 2: WinHTTP 12002 timeout diagnostic
  const err2 = await sandbox.window.discoverCloudGamesAfterConnect({ force: true, silent: false });
  assert.equal(err2.status, "error");
  assert.equal(err2.error, "drive_root_lookup_error [winhttp=12002 stage=recv attempts=2]");
  assert.equal(
    sandbox.window.getCloudDiscoveryState().error,
    "drive_root_lookup_error [winhttp=12002 stage=recv attempts=2]"
  );
  assert.ok(
    elements
      .get("games-cloud-status-banner")
      .innerHTML.includes("drive_root_lookup_error [winhttp=12002 stage=recv attempts=2]")
  );
  assert.equal(warnCalls.length, 2);
  assert.deepEqual(
    { ...warnCalls[1][1] },
    {
      status: "error",
      error: "drive_root_lookup_error [winhttp=12002 stage=recv attempts=2]",
      accountMode: "none",
    }
  );
  assert.ok(!JSON.stringify(warnCalls[1]).includes("Bearer"));
});

test("deduplicates cloud_only origin badge in grid view and restores it in-place on transition to synced", () => {
  const { sandbox } = createAppSandbox();

  const cards = [];
  const createCardMock = () => {
    const originSlot = makeMockElement();
    const cloudSlot = makeMockElement();
    const metaSlot = makeMockElement();
    const titleEl = makeMockElement();
    let rawHtml = "";

    return {
      className: "",
      dataset: {},
      get innerHTML() {
        return rawHtml;
      },
      set innerHTML(val) {
        rawHtml = String(val);
        const originMatch = rawHtml.match(
          /<span class="game-origin-badge-slot">([\s\S]*?)<\/span>/
        );
        const cloudMatch = rawHtml.match(
          /<span class="game-cloud-badge-slot">([\s\S]*?)<\/span>/
        );
        originSlot.innerHTML = originMatch ? originMatch[1] : "";
        cloudSlot.innerHTML = cloudMatch ? cloudMatch[1] : "";
      },
      addEventListener() {},
      querySelector(sel) {
        if (sel === ".game-origin-badge-slot") return originSlot;
        if (sel === ".game-cloud-badge-slot") return cloudSlot;
        if (sel === ".game-card-cloud-meta-slot") return metaSlot;
        if (sel === ".game-card-title") return titleEl;
        return null;
      },
    };
  };

  const gridEl = {
    innerHTML: "",
    appendChild(node) {
      cards.push(node);
    },
  };

  sandbox.CSS = { escape: (v) => String(v) };
  sandbox.document.createElement = () => createCardMock();
  sandbox.document.querySelector = (selector) => {
    const match = selector.match(/^#games-grid \.game-card\[data-catalog-key="(.+)"\]$/);
    if (!match) return null;
    return cards.find((c) => c.dataset.catalogKey === match[1]) || null;
  };

  const cloudOnlyGame = {
    catalog_key: "111:1245620",
    app_id: 1245620,
    name: "ELDEN RING",
    name_resolved: true,
    origin: "cloud",
    origin_label: "Google Drive",
    cloud_status: "cloud_only",
    saves_loaded: true,
    playtime_minutes: 0,
    cover_url: "",
    sources: new Set(["gdrive_cloud"]),
    cloud_file_count: 2,
    cloud_total_bytes: 2048,
    cloud_total_size_formatted: "2.0 KB",
  };

  const toolsGame = {
    catalog_key: "111:570",
    app_id: 570,
    name: "Managed Tool Game",
    name_resolved: true,
    origin: "tools",
    origin_label: "ChronoKeep",
    cloud_status: "synced",
    saves_loaded: true,
    playtime_minutes: 0,
    cover_url: "",
    sources: new Set(["local_tools"]),
  };

  const officialGame = {
    catalog_key: "111:730",
    app_id: 730,
    name: "Official Steam Game",
    name_resolved: true,
    origin: "official",
    origin_label: "Steam",
    cloud_status: "local_only",
    saves_loaded: true,
    playtime_minutes: 0,
    cover_url: "",
    sources: new Set(["local_official"]),
  };

  // Direct helper assertions
  assert.equal(sandbox.buildGridOriginBadgeHtml(cloudOnlyGame), "");
  assert.ok(sandbox.buildGridOriginBadgeHtml(toolsGame).includes('class="game-badge origin-tools"'));
  assert.ok(sandbox.buildGridOriginBadgeHtml(officialGame).includes('class="game-badge origin-official"'));

  // Render cards in grid view
  sandbox.renderGamesGridView([cloudOnlyGame, toolsGame, officialGame], gridEl);
  assert.equal(cards.length, 3);

  const cloudCard = cards[0];
  assert.equal(cloudCard.querySelector(".game-origin-badge-slot").innerHTML, "");
  assert.ok(
    cloudCard.querySelector(".game-cloud-badge-slot").innerHTML.includes('class="game-badge cloud-only"')
  );

  // Tools and official cards keep their origin badges intact
  assert.ok(
    cards[1].querySelector(".game-origin-badge-slot").innerHTML.includes('class="game-badge origin-tools"')
  );
  assert.ok(
    cards[2].querySelector(".game-origin-badge-slot").innerHTML.includes('class="game-badge origin-official"')
  );

  // In-place transition cloud_only -> synced restores origin-cloud and updates cloud slot to cloud-synced
  const syncedCloudGame = {
    ...cloudOnlyGame,
    cloud_status: "synced",
  };
  sandbox.patchGameDomInPlace(syncedCloudGame);

  assert.ok(
    cloudCard.querySelector(".game-origin-badge-slot").innerHTML.includes('class="game-badge origin-cloud"')
  );
  assert.ok(
    cloudCard.querySelector(".game-cloud-badge-slot").innerHTML.includes('class="game-badge cloud-synced"')
  );
});

test("styles.css enforces compact single-line and high-contrast cloud card badges in Dark and Light themes", () => {
  const css = fs.readFileSync(path.join(uiDir, "styles.css"), "utf8");

  const badgesBlock = css.match(/\.game-card-badges\s*\{[\s\S]*?\}/);
  assert.ok(badgesBlock, "expected .game-card-badges rule");
  assert.ok(badgesBlock[0].includes("align-items: center;"));
  assert.ok(badgesBlock[0].includes("gap: 6px;"));
  assert.ok(badgesBlock[0].includes("flex-wrap: nowrap;"));

  const badgeBaseBlock = css.match(/\.game-badge\s*\{[\s\S]*?\}/);
  assert.ok(badgeBaseBlock, "expected .game-badge rule");
  assert.ok(badgeBaseBlock[0].includes("display: inline-flex;"));
  assert.ok(badgeBaseBlock[0].includes("white-space: nowrap;"));
  assert.ok(badgeBaseBlock[0].includes("text-overflow: ellipsis;"));

  const darkOriginCloud = css.match(/(?<!\[data-theme="light"\] )\.game-badge\.origin-cloud\s*\{[\s\S]*?\}/);
  assert.ok(darkOriginCloud, "expected Dark .game-badge.origin-cloud rule");
  assert.ok(darkOriginCloud[0].includes("0.88"));
  assert.ok(darkOriginCloud[0].includes("color: #fff;"));
  assert.ok(darkOriginCloud[0].includes("box-shadow:"));

  const darkCloudOnly = css.match(/(?<!\[data-theme="light"\] )\.game-badge\.cloud-only\s*\{[\s\S]*?\}/);
  assert.ok(darkCloudOnly, "expected Dark .game-badge.cloud-only rule");
  assert.ok(darkCloudOnly[0].includes("0.88"));
  assert.ok(darkCloudOnly[0].includes("color: #fff;"));
  assert.ok(darkCloudOnly[0].includes("box-shadow:"));

  const lightOriginCloud = css.match(/\[data-theme="light"\] \.game-badge\.origin-cloud\s*\{[\s\S]*?\}/);
  assert.ok(lightOriginCloud, "expected Light .game-badge.origin-cloud rule");
  assert.ok(lightOriginCloud[0].includes("0.88"));
  assert.ok(lightOriginCloud[0].includes("color: #fff;"));
  assert.ok(lightOriginCloud[0].includes("box-shadow:"));

  const lightCloudOnly = css.match(/\[data-theme="light"\] \.game-badge\.cloud-only\s*\{[\s\S]*?\}/);
  assert.ok(lightCloudOnly, "expected Light .game-badge.cloud-only rule");
  assert.ok(lightCloudOnly[0].includes("0.88"));
  assert.ok(lightCloudOnly[0].includes("color: #fff;"));
  assert.ok(lightCloudOnly[0].includes("box-shadow:"));
});

// ==========================================================================
// S-10: Persistent cache instant load, navigation reuse, disconnect clear, manual refresh
// ==========================================================================
test("S-10: loads cached cloud catalog with 0 Drive calls, reuses on navigation, clears on disconnect, refreshes on force", async () => {
  const { sandbox, invokeCalls } = createAppSandbox({
    invokeImpl: async (cmd) => {
      if (cmd === "load_cached_cloud_catalog") {
        return {
          status: "cached",
          account_mode: "active_account",
          active_local_account: 111,
          accounts_found: [111],
          multiple_accounts: false,
          games_count: 2,
          ready_count: 2,
          pending_count: 0,
          saves_count: 5,
          total_bytes: 16384,
          total_size_formatted: "16.0 KB",
          from_cache: true,
          rate_limited: false,
          retry_after_ms: null,
          games: [
            {
              account_id: 111,
              app_id: 2420110,
              folder_id: "fid_2420110",
              name: "Game 2420110",
              name_resolved: true,
              details_state: "ready",
              file_count: 3,
              total_bytes: 10240,
              total_size_formatted: "10.0 KB",
              last_sync_ts: 1766700000,
              change_number: 4,
              has_manifest: true,
              cover_url: "",
              hero_url: "",
              header_url: "",
            },
            {
              account_id: 111,
              app_id: 4348910,
              folder_id: "fid_4348910",
              name: "AppID 4348910",
              name_resolved: false,
              details_state: "ready",
              file_count: 2,
              total_bytes: 6144,
              total_size_formatted: "6.0 KB",
              last_sync_ts: 1766700100,
              change_number: 2,
              has_manifest: true,
              cover_url: "",
              hero_url: "",
              header_url: "",
            },
          ],
          message: "loaded from cache",
          error: null,
        };
      }
      if (cmd === "discover_games_fast") {
        return { games: [] };
      }
      if (cmd === "discover_cloud_game_folders") {
        return {
          status: "found",
          account_mode: "active_account",
          active_local_account: 111,
          accounts_found: [111],
          multiple_accounts: false,
          games_count: 1,
          ready_count: 1,
          pending_count: 0,
          saves_count: 3,
          total_bytes: 10240,
          total_size_formatted: "10.0 KB",
          from_cache: false,
          rate_limited: false,
          retry_after_ms: null,
          games: [
            {
              account_id: 111,
              app_id: 2420110,
              folder_id: "fid_2420110",
              name: "Game 2420110",
              name_resolved: true,
              details_state: "ready",
              file_count: 3,
              total_bytes: 10240,
              total_size_formatted: "10.0 KB",
              last_sync_ts: 1766700000,
              change_number: 4,
              has_manifest: true,
              cover_url: "",
              hero_url: "",
              header_url: "",
            },
          ],
          message: "refreshed",
          error: null,
        };
      }
      return null;
    },
  });

  // 1. Opening Games loads from persisted cache with 0 Google Drive discovery calls (AC-01)
  await sandbox.window.loadGamesCatalog({ force: false, silent: true });
  await new Promise((r) => setTimeout(r, 15));

  assert.equal(invokeCalls.filter((c) => c.cmd === "load_cached_cloud_catalog").length, 1);
  assert.equal(
    invokeCalls.filter((c) => c.cmd === "discover_cloud_game_folders").length,
    0,
    "cache hit must NOT call discover_cloud_game_folders"
  );
  assert.equal(sandbox.window.gameCatalogStore.getCounts().cloud, 2);

  // 2. Navigating away and returning to Games reuses in-memory data without new Drive calls (AC-02)
  const callsBeforeNav = invokeCalls.length;
  sandbox.navigateToPage("settings");
  sandbox.navigateToPage("games");
  await new Promise((r) => setTimeout(r, 15));
  assert.equal(
    invokeCalls.slice(callsBeforeNav).filter((c) => c.cmd === "discover_cloud_game_folders").length,
    0
  );
  assert.equal(
    invokeCalls.slice(callsBeforeNav).filter((c) => c.cmd === "load_cached_cloud_catalog").length,
    0
  );

  // 3. Disconnect removes cloud games immediately (AC-03)
  sandbox.window.clearCloudGamesFromCatalog();
  assert.equal(sandbox.window.gameCatalogStore.getCounts().cloud, 0);

  // 4. Manual Refresh (force: true) triggers Phase 1 with forceRefresh: true (AC-04)
  await sandbox.window.loadGamesCatalog({ force: true, silent: true });
  await new Promise((r) => setTimeout(r, 15));
  const phase1Calls = invokeCalls.filter((c) => c.cmd === "discover_cloud_game_folders");
  assert.equal(phase1Calls.length, 1);
  assert.equal(phase1Calls[0].args.forceRefresh, true);
  assert.equal(sandbox.window.gameCatalogStore.getCounts().cloud, 1);
});

// ==========================================================================
// S-11: 2-phase progressive discovery + sequential worker (concurrency 1) + modal/tab prioritization
// ==========================================================================
test("S-11: Phase 1 displays all valid AppIDs immediately and Phase 2 inspects sequentially prioritizing open modal", async () => {
  let inFlight = 0;
  let maxConcurrent = 0;
  const inspectedOrder = [];
  const gateFirst = createDeferred();

  const { sandbox } = createAppSandbox({
    fastTimers: true,
    invokeImpl: async (cmd, args) => {
      if (cmd === "discover_cloud_game_folders") {
        return {
          status: "found",
          account_mode: "active_account",
          active_local_account: 111,
          accounts_found: [111],
          multiple_accounts: false,
          games_count: 3,
          ready_count: 0,
          pending_count: 3,
          saves_count: 0,
          total_bytes: 0,
          total_size_formatted: "0 B",
          from_cache: false,
          rate_limited: false,
          retry_after_ms: null,
          games: [
            {
              account_id: 111,
              app_id: 2420110,
              folder_id: "fid_2420110",
              name: "AppID 2420110",
              name_resolved: false,
              details_state: "pending",
              file_count: 0,
              total_bytes: 0,
              total_size_formatted: "0 B",
              last_sync_ts: null,
              change_number: 0,
              has_manifest: false,
              cover_url: "",
              hero_url: "",
              header_url: "",
            },
            {
              account_id: 111,
              app_id: 1245620,
              folder_id: "fid_1245620",
              name: "AppID 1245620",
              name_resolved: false,
              details_state: "pending",
              file_count: 0,
              total_bytes: 0,
              total_size_formatted: "0 B",
              last_sync_ts: null,
              change_number: 0,
              has_manifest: false,
              cover_url: "",
              hero_url: "",
              header_url: "",
            },
            {
              account_id: 111,
              app_id: 4348910,
              folder_id: "fid_4348910",
              name: "AppID 4348910",
              name_resolved: false,
              details_state: "pending",
              file_count: 0,
              total_bytes: 0,
              total_size_formatted: "0 B",
              last_sync_ts: null,
              change_number: 0,
              has_manifest: false,
              cover_url: "",
              hero_url: "",
              header_url: "",
            },
          ],
          message: "Found 3 games",
          error: null,
        };
      }
      if (cmd === "inspect_cloud_game_item") {
        inFlight += 1;
        maxConcurrent = Math.max(maxConcurrent, inFlight);
        inspectedOrder.push(args.appId);
        if (inspectedOrder.length === 1) {
          await gateFirst.promise;
        }
        inFlight -= 1;
        return {
          status: "ready",
          account_id: 111,
          app_id: args.appId,
          folder_id: args.folderId,
          file_count: 2,
          total_bytes: 4096,
          total_size_formatted: "4.0 KB",
          last_sync_ts: 1766750000,
          change_number: 3,
          has_manifest: true,
          files: [],
          rate_limited: false,
          retry_after_ms: null,
          error: null,
        };
      }
      if (cmd === "get_game_save_details") {
        return {
          account_id: 111,
          app_id: args.appId,
          cloud_fetch_status: "ready",
          cloud_error: null,
          cloud_change_number: 3,
          cloud_last_sync_ts: 1766750000,
          cloud_file_count: 2,
          cloud_total_bytes: 4096,
          cloud_total_size_formatted: "4.0 KB",
          cloud_files: [],
          local_change_number: 0,
          local_last_modified_ts: null,
          local_file_count: 0,
          local_total_bytes: 0,
          local_total_size_formatted: "0 B",
          local_files: [],
          restore_eligibility: "downloadable",
        };
      }
      return null;
    },
  });

  const phase1 = await sandbox.window.discoverCloudGamesAfterConnect({ force: false, silent: true });
  assert.equal(phase1.status, "found");
  assert.equal(phase1.gamesCount, 3);

  // Immediately after Phase 1, both 2420110 and 4348910 are in store (AC-05)
  const store = sandbox.window.gameCatalogStore;
  assert.ok(store.getGame("2420110"), "2420110 must appear immediately after Phase 1");
  assert.ok(store.getGame("4348910"), "4348910 must appear immediately after Phase 1");
  assert.equal(store.getCounts().cloud, 3);
  assert.equal(store.getCounts().all, 3);

  // User opens modal for 4348910 while 1st item is in flight -> 4348910 must jump to 2nd position (AC-07)
  sandbox.window.openGameDetailModal("4348910");
  gateFirst.resolve();

  // Wait for Phase 2 sequential worker to finish all 3 items
  for (let i = 0; i < 40 && inspectedOrder.length < 3; i++) {
    await new Promise((r) => setTimeout(r, 15));
  }

  assert.equal(maxConcurrent, 1, "Phase 2 worker must enforce concurrency = 1");
  assert.equal(inspectedOrder.length, 3);
  assert.equal(inspectedOrder[1], 4348910, "Open modal game 4348910 must be prioritized ahead of queued games");

  // All games transitioned individually to ready with real counts (AC-06)
  assert.equal(store.getGame("4348910").cloud_details_state, "ready");
  assert.equal(store.getGame("4348910").cloud_file_count, 2);
  assert.equal(store.getGame("2420110").cloud_details_state, "ready");
});

// ==========================================================================
// S-12: Anti-rate-limit cooldown + recoverable error preservation (never 0 saves / never removed)
// ==========================================================================
test("S-12: pauses on rate limit showing countdown banner, resumes, and preserves card on permanent error", async () => {
  let attempts434 = 0;
  let sawRateLimitBanner = false;

  const { sandbox, elements } = createAppSandbox({
    fastTimers: true,
    invokeImpl: async (cmd, args) => {
      if (cmd === "discover_cloud_game_folders") {
        return {
          status: "found",
          account_mode: "active_account",
          active_local_account: 111,
          accounts_found: [111],
          multiple_accounts: false,
          games_count: 2,
          ready_count: 0,
          pending_count: 2,
          saves_count: 0,
          total_bytes: 0,
          total_size_formatted: "0 B",
          from_cache: false,
          rate_limited: false,
          retry_after_ms: null,
          games: [
            {
              account_id: 111,
              app_id: 4348910,
              folder_id: "fid_4348910",
              name: "AppID 4348910",
              name_resolved: false,
              details_state: "pending",
              file_count: 0,
              total_bytes: 0,
              total_size_formatted: "0 B",
              last_sync_ts: null,
              change_number: 0,
              has_manifest: false,
              cover_url: "",
              hero_url: "",
              header_url: "",
            },
            {
              account_id: 111,
              app_id: 2420110,
              folder_id: "fid_2420110",
              name: "Game 2420110",
              name_resolved: true,
              details_state: "pending",
              file_count: 0,
              total_bytes: 0,
              total_size_formatted: "0 B",
              last_sync_ts: null,
              change_number: 0,
              has_manifest: false,
              cover_url: "",
              hero_url: "",
              header_url: "",
            },
          ],
          message: "Found 2 games",
          error: null,
        };
      }
      if (cmd === "inspect_cloud_game_item") {
        if (args.appId === 4348910) {
          attempts434 += 1;
          if (attempts434 === 1) {
            return {
              status: "error",
              account_id: 111,
              app_id: 4348910,
              folder_id: "fid_4348910",
              file_count: 0,
              total_bytes: 0,
              total_size_formatted: "0 B",
              last_sync_ts: null,
              change_number: 0,
              has_manifest: false,
              files: [],
              rate_limited: true,
              retry_after_ms: 50,
              error: "drive_inspect_error [http=429 reason=userRateLimitExceeded attempts=2]",
            };
          }
          return {
            status: "ready",
            account_id: 111,
            app_id: 4348910,
            folder_id: "fid_4348910",
            file_count: 4,
            total_bytes: 8192,
            total_size_formatted: "8.0 KB",
            last_sync_ts: 1766755000,
            change_number: 2,
            has_manifest: true,
            files: [],
            rate_limited: false,
            retry_after_ms: null,
            error: null,
          };
        }
        // 2420110 fails permanently (non-rate-limit error)
        return {
          status: "error",
          account_id: 111,
          app_id: 2420110,
          folder_id: "fid_2420110",
          file_count: 0,
          total_bytes: 0,
          total_size_formatted: "0 B",
          last_sync_ts: null,
          change_number: 0,
          has_manifest: false,
          files: [],
          rate_limited: false,
          retry_after_ms: null,
          error: "drive_inspect_error [winhttp=12002 stage=recv attempts=2]",
        };
      }
      return null;
    },
  });

  await sandbox.window.discoverCloudGamesAfterConnect({ force: false, silent: true });

  // Poll while cooldown + retry run
  const banner = elements.get("games-cloud-status-banner");
  for (let i = 0; i < 60; i++) {
    if (banner.className.includes("is-rate-limited")) {
      sawRateLimitBanner = true;
    }
    const g434 = sandbox.window.gameCatalogStore.getGame("4348910");
    const g242 = sandbox.window.gameCatalogStore.getGame("2420110");
    if (g434?.cloud_details_state === "ready" && g242?.cloud_details_state === "error") {
      break;
    }
    await new Promise((r) => setTimeout(r, 15));
  }

  assert.ok(sawRateLimitBanner, "Rate limit cooldown must display .is-rate-limited banner (AC-08)");
  assert.equal(attempts434, 2, "Rate-limited game must automatically resume and succeed after cooldown");

  const game434 = sandbox.window.gameCatalogStore.getGame("4348910");
  assert.equal(game434.cloud_details_state, "ready");
  assert.equal(game434.cloud_file_count, 4);

  // Permanently failed 2420110 must stay visible in store with error state + retry button, NEVER "0 saves" (AC-09)
  const game242 = sandbox.window.gameCatalogStore.getGame("2420110");
  assert.ok(game242, "Failed game must NEVER be removed from store");
  assert.equal(game242.cloud_details_state, "error");
  const metaHtml = sandbox.buildGridCloudMetaHtml(game242);
  assert.ok(metaHtml.includes("btn-card-retry"), "Error card must render Try Again retry button");
  assert.ok(!metaHtml.includes("0 saves"), "Error card must NEVER display '0 saves'");
});

// ==========================================================================
// S-13: Strict 2:3 vertical cover chain vs list-view horizontal thumb chain
// ==========================================================================
test("S-13: handleCoverError keeps 2:3 vertical chain for cards and horizontal chain for list thumbs", async () => {
  const coverCalls = [];
  const { sandbox } = createAppSandbox({
    invokeImpl: async (cmd, args) => {
      if (cmd === "resolve_game_cover_url") {
        coverCalls.push(args);
        return null;
      }
      return null;
    },
  });

  // 1. Grid vertical card (.game-card-cover)
  const cardWrap = makeMockElement("wrap");
  cardWrap.classList.add("game-card-cover-wrap");
  const skeleton = makeMockElement("skel");
  skeleton.classList.add("game-cover-skeleton");
  const cardImg = makeMockElement("img");
  cardImg.classList.add("game-card-cover");
  cardWrap.appendChild(skeleton);
  cardWrap.appendChild(cardImg);

  // Error 1 -> library_600x900_2x.jpg
  await sandbox.window.handleCoverError(cardImg, 4348910);
  assert.ok(cardImg.src.endsWith("/4348910/library_600x900_2x.jpg"));
  assert.ok(!cardImg.classList.contains("fallback-header"));

  // Error 2 -> library_capsule.jpg
  await sandbox.window.handleCoverError(cardImg, 4348910);
  assert.ok(cardImg.src.endsWith("/4348910/library_capsule.jpg"));
  assert.ok(!cardImg.src.includes("header.jpg"));
  assert.ok(!cardImg.src.includes("capsule_616x353.jpg"));

  // Error 3 -> resolve_game_cover_url(kind: "vertical") -> null -> .fluent-art-cover
  await sandbox.window.handleCoverError(cardImg, 4348910);
  assert.equal(coverCalls[0].kind, "vertical");
  assert.equal(cardImg.style.display, "none");
  assert.ok(cardWrap.querySelector(".fluent-art-cover"), "must render vertical .fluent-art-cover fallback");

  // 2. List horizontal thumb (.game-list-thumb)
  const thumbWrap = makeMockElement("twrap");
  thumbWrap.classList.add("game-list-thumb-wrap");
  const thumbImg = makeMockElement("timg");
  thumbImg.classList.add("game-list-thumb");
  thumbWrap.appendChild(thumbImg);

  await sandbox.window.handleCoverError(thumbImg, 4348910);
  assert.ok(thumbImg.src.endsWith("/4348910/header.jpg"));
  await sandbox.window.handleCoverError(thumbImg, 4348910);
  assert.ok(thumbImg.src.endsWith("/4348910/capsule_616x353.jpg"));
  await sandbox.window.handleCoverError(thumbImg, 4348910);
  assert.equal(coverCalls[1].kind, "horizontal");
  assert.ok(thumbWrap.querySelector(".fluent-art-thumb"), "must render .fluent-art-thumb fallback");
});

// ==========================================================================
// S-14: Real modal hero fallback + 4 explicit save states in detail modal
// ==========================================================================
test("S-14: loadDetailHeroImage applies .is-fallback when all hero sources fail and modal handles all 4 save states", async () => {
  const resolveKinds = [];
  const { sandbox, elements } = createAppSandbox({
    invokeImpl: async (cmd, args) => {
      if (cmd === "resolve_game_cover_url") {
        resolveKinds.push(args.kind);
        return null;
      }
      return null;
    },
  });

  // 1. Hero fallback chain: hero_url -> header_url -> resolve_game_cover_url(kind: "hero") -> .is-fallback
  const heroBanner = elements.get("detail-hero-banner");
  const heroImg = elements.get("detail-hero-img");
  sandbox.window.loadDetailHeroImage({
    app_id: 4348910,
    name: "AppID 4348910",
    hero_url: "https://cdn.example/library_hero.jpg",
    header_url: "https://cdn.example/header.jpg",
  });
  assert.equal(heroImg.src, "https://cdn.example/library_hero.jpg");
  heroImg.onerror();
  assert.equal(heroImg.src, "https://cdn.example/header.jpg");
  heroImg.onerror();
  await new Promise((r) => setTimeout(r, 15));
  assert.deepEqual(resolveKinds, ["hero"]);
  assert.ok(heroBanner.classList.contains("is-fallback"), "Hero banner must enter .is-fallback when all images fail");
  assert.equal(heroImg.style.display, "none");

  // 2. Modal 4 states
  const statusEl = elements.get("detail-saves-status");
  const listWrap = elements.get("detail-saves-list-wrap");
  const dlBtn = elements.get("btn-detail-download-cloud");

  // Seed pending game in store
  sandbox.window.gameCatalogStore.upsertGames(
    [
      {
        account_id: 111,
        app_id: 4348910,
        folder_id: "fid_4348910",
        details_state: "pending",
        name: "AppID 4348910",
        name_resolved: false,
        origin: "cloud",
        file_count: 0,
        total_bytes: 0,
      },
    ],
    { source: "gdrive_cloud", replaceSource: true }
  );

  // State (a): Loading (pending Phase 2)
  sandbox.window.openGameDetailModal("4348910");
  assert.ok(statusEl.classList.contains("is-loading"), "Pending game modal must show loading state");
  assert.equal(dlBtn.disabled, true);

  const game = sandbox.window.gameCatalogStore.getGame("4348910");

  // State (b): Ready with save files
  sandbox.renderGameSaveDetailsSection(game, {
    cloud_fetch_status: "ready",
    cloud_error: null,
    cloud_file_count: 1,
    cloud_total_bytes: 4096,
    cloud_total_size_formatted: "4.0 KB",
    cloud_files: [
      {
        filename: "slot1.sav",
        root_token: "%WinAppDataLocal%",
        size: 4096,
        size_formatted: "4.0 KB",
        timestamp: 1766755000,
      },
    ],
    local_file_count: 0,
    local_total_bytes: 0,
    local_total_size_formatted: "0 B",
    local_files: [],
  });
  assert.equal(listWrap.style.display, "block");
  assert.equal(dlBtn.disabled, false, "Download button must be enabled when cloud saves are ready");

  // State (c): Confirmed empty without error
  sandbox.renderGameSaveDetailsSection(game, {
    cloud_fetch_status: "ready",
    cloud_error: null,
    cloud_file_count: 0,
    cloud_total_bytes: 0,
    cloud_total_size_formatted: "0 B",
    cloud_files: [],
    local_file_count: 0,
    local_total_bytes: 0,
    local_total_size_formatted: "0 B",
    local_files: [],
  });
  assert.equal(listWrap.style.display, "none");
  assert.ok(!statusEl.classList.contains("is-error"));
  assert.equal(dlBtn.disabled, true);

  // State (d): Recoverable error with explicit Try Again button
  sandbox.renderGameSaveDetailsSection(game, {
    cloud_fetch_status: "error",
    cloud_error: "drive_inspect_error [http=429]",
    cloud_file_count: 0,
    cloud_total_bytes: 0,
    cloud_total_size_formatted: "0 B",
    cloud_files: [],
    local_file_count: 0,
    local_total_bytes: 0,
    local_total_size_formatted: "0 B",
    local_files: [],
  });
  assert.ok(statusEl.classList.contains("is-error"), "Error state must apply .is-error class");
  assert.ok(
    statusEl.innerHTML.includes('data-detail-saves-action="retry"'),
    "Error state must include explicit Try Again button"
  );
  assert.equal(dlBtn.disabled, true);
});

// ==========================================================================
// S-15: index.html includes #detail-hero-img inside #detail-hero-banner
// ==========================================================================
test("S-15: index.html declares #detail-hero-img inside #detail-hero-banner", () => {
  const html = fs.readFileSync(path.join(uiDir, "index.html"), "utf8");
  const heroMatch = html.match(
    /<div class="game-detail-hero" id="detail-hero-banner">[\s\S]*?<div class="game-detail-hero-overlay">/
  );
  assert.ok(heroMatch, "expected #detail-hero-banner block before overlay");
  assert.ok(
    heroMatch[0].includes('id="detail-hero-img"') &&
      heroMatch[0].includes('class="game-detail-hero-img"'),
    "expected <img id=\"detail-hero-img\" class=\"game-detail-hero-img\"> as first child of #detail-hero-banner"
  );
});

// ==========================================================================
// S-16: i18n parity between en-US and pt-BR for all 11 new keys + immediate toggle
// ==========================================================================
test("S-16: i18n.js provides en-US and pt-BR parity for all 11 progressive cloud keys and translates immediately", () => {
  const { sandbox } = createAppSandbox();
  const keys = [
    "games.cloud_discovering_folders",
    "games.cloud_inspecting_progress",
    "games.cloud_details_pending",
    "games.cloud_details_error_short",
    "games.cloud_rate_limit_wait",
    "games.cloud_rate_limit_title",
    "games.cloud_cached_hint",
    "games.detail_saves_error_title",
    "games.detail_saves_rate_limited",
    "games.btn_retry_item",
    "gdrive.discovered_folders_found",
  ];

  sandbox.setLocale("en-US");
  const enValues = new Map();
  for (const key of keys) {
    const val = sandbox.t(key, { count: 2, done: 1, total: 3, seconds: 4 });
    assert.ok(val && val !== key, `Missing en-US translation for ${key}`);
    enValues.set(key, val);
  }

  sandbox.setLocale("pt-BR");
  for (const key of keys) {
    const val = sandbox.t(key, { count: 2, done: 1, total: 3, seconds: 4 });
    assert.ok(val && val !== key, `Missing pt-BR translation for ${key}`);
    assert.notEqual(
      val,
      enValues.get(key),
      `Expected pt-BR translation to differ from en-US for ${key}`
    );
  }
});

// ==========================================================================
// S-17: CSS Fluent Dark/Light rules & modal Flexbox integrity
// ==========================================================================
test("S-17: styles.css enforces modal flex-shrink integrity, hero fallback, rate-limit banner, retry button, and Light overrides", () => {
  const css = fs.readFileSync(path.join(uiDir, "styles.css"), "utf8");

  const heroBlock = css.match(/\.game-detail-hero\s*\{[\s\S]*?\}/);
  assert.ok(heroBlock, "expected .game-detail-hero rule");
  assert.ok(heroBlock[0].includes("flex-shrink: 0;"));
  assert.ok(heroBlock[0].includes("min-height:"));
  assert.ok(heroBlock[0].includes("overflow: hidden;"));

  assert.ok(css.includes(".game-detail-hero-img"), "expected .game-detail-hero-img rule");
  assert.ok(css.includes(".game-detail-hero.is-fallback"), "expected .game-detail-hero.is-fallback rule");
  assert.ok(
    css.includes('[data-theme="light"] .game-detail-hero.is-fallback'),
    "expected Light theme .game-detail-hero.is-fallback rule"
  );

  const bodyChildrenBlock = css.match(/\.game-detail-body\s*>\s*\*\s*\{[\s\S]*?\}/);
  assert.ok(bodyChildrenBlock && bodyChildrenBlock[0].includes("flex-shrink: 0;"));

  const footerBlock = css.match(/\.game-detail-dialog\s+\.dialog-footer\s*\{[\s\S]*?\}/);
  assert.ok(footerBlock && footerBlock[0].includes("flex-shrink: 0;"));

  assert.ok(css.includes(".games-cloud-banner.is-rate-limited"));
  assert.ok(css.includes('[data-theme="light"] .games-cloud-banner.is-rate-limited'));
  assert.ok(css.includes(".btn-card-retry"));
  assert.ok(css.includes('[data-theme="light"] .btn-card-retry'));
  assert.ok(css.includes(".detail-saves-status.is-error"));
  assert.ok(css.includes('[data-theme="light"] .detail-saves-status.is-error'));
  assert.ok(css.includes('[data-theme="light"] .fluent-art-cover'));
});

// ==========================================================================
// S-18: Cloud account filter in In Cloud & All tabs + Phase 2 account scoping
// ==========================================================================
test("S-18: defaults to active local Steam account, deduplicates CONTROL Resonant, scopes Phase 2, and switches account cleanly", async () => {
  const inspected = [];
  const { sandbox, elements } = createAppSandbox({
    fastTimers: true,
    invokeImpl: async (cmd, args) => {
      if (cmd === "discover_cloud_game_folders") {
        return {
          status: "found",
          account_mode: "all_accounts_fallback",
          active_local_account: 182447275,
          accounts_found: [1, 182447275],
          multiple_accounts: true,
          games_count: 3,
          ready_count: 0,
          pending_count: 3,
          saves_count: 0,
          total_bytes: 0,
          total_size_formatted: "0 B",
          from_cache: false,
          rate_limited: false,
          retry_after_ms: null,
          games: [
            {
              account_id: 182447275,
              app_id: 3669870,
              folder_id: "fid_3669870_main",
              name: "CONTROL Resonant",
              name_resolved: true,
              details_state: "pending",
              file_count: 0,
              total_bytes: 0,
              total_size_formatted: "0 B",
              last_sync_ts: null,
              change_number: 0,
              has_manifest: false,
              cover_url: "",
              hero_url: "",
              header_url: "",
            },
            {
              account_id: 1,
              app_id: 3669870,
              folder_id: "fid_3669870_alt",
              name: "CONTROL Resonant",
              name_resolved: true,
              details_state: "pending",
              file_count: 0,
              total_bytes: 0,
              total_size_formatted: "0 B",
              last_sync_ts: null,
              change_number: 0,
              has_manifest: false,
              cover_url: "",
              hero_url: "",
              header_url: "",
            },
            {
              account_id: 1,
              app_id: 1245620,
              folder_id: "fid_1245620_alt",
              name: "ELDEN RING",
              name_resolved: true,
              details_state: "pending",
              file_count: 0,
              total_bytes: 0,
              total_size_formatted: "0 B",
              last_sync_ts: null,
              change_number: 0,
              has_manifest: false,
              cover_url: "",
              hero_url: "",
              header_url: "",
            },
          ],
          message: "Found 3 entries across 2 accounts",
          error: null,
        };
      }
      if (cmd === "inspect_cloud_game_item") {
        inspected.push({ appId: args.appId, accountId: args.accountId });
        return {
          status: "ready",
          account_id: args.accountId,
          app_id: args.appId,
          folder_id: args.folderId,
          file_count: 2,
          total_bytes: 2048,
          total_size_formatted: "2.0 KB",
          last_sync_ts: 1766800000,
          change_number: 3,
          has_manifest: true,
          files: [],
          rate_limited: false,
          retry_after_ms: null,
          error: null,
        };
      }
      return null;
    },
  });

  await sandbox.window.discoverCloudGamesAfterConnect({ force: false, silent: true });

  // Wait for Phase 2 of default selected account (182447275) to complete
  for (let i = 0; i < 30 && inspected.length < 1; i++) {
    await new Promise((r) => setTimeout(r, 15));
  }
  await new Promise((r) => setTimeout(r, 35));

  const wrap = elements.get("games-cloud-account-filter-wrap");
  const select = elements.get("games-cloud-account-select");
  assert.equal(wrap.style.display, "inline-flex", "account selector must be visible on Cloud tab with >1 accounts");
  assert.equal(select.value, "182447275", "must default to active local account 182447275");

  // Counts and matchesActiveGameFilters deduplicate CONTROL Resonant for account 182447275
  // With default showAllGames=false, In Cloud still displays the uninstalled cloud game (1) while local All tab shows 0
  assert.equal(elements.get("games-count-cloud").textContent, 1);
  assert.equal(elements.get("games-count-all").textContent, 0);

  const cloudVisible = sandbox.window.gameCatalogStore
    .getAllGames()
    .filter((g) => sandbox.matchesActiveGameFilters(g));
  assert.equal(cloudVisible.length, 1);
  assert.equal(cloudVisible[0].app_id, 3669870);
  assert.equal(cloudVisible[0].cloud_account_id, 182447275);

  // Enable "Show all games" to verify deduplication in the "all" tab as well
  sandbox.window.setShowAllGames(true);
  assert.equal(elements.get("games-count-all").textContent, 1);
  vm.runInContext(`activeGameFilter = "all";`, sandbox);
  const allVisible = sandbox.window.gameCatalogStore
    .getAllGames()
    .filter((g) => sandbox.matchesActiveGameFilters(g));
  assert.equal(allVisible.length, 1);
  vm.runInContext(`activeGameFilter = "cloud";`, sandbox);

  // Phase 2 must have inspected ONLY account 182447275, NOT account 1
  assert.deepEqual(inspected, [{ appId: 3669870, accountId: 182447275 }]);

  // Switch filter to Account 1 -> immediately displays 2 games and enqueues their pending Phase 2 items
  sandbox.window.setCloudAccountFilter("1", { userInitiated: true });
  assert.equal(select.value, "1");
  assert.equal(elements.get("games-count-cloud").textContent, 2);
  assert.equal(elements.get("games-count-all").textContent, 2);

  const acct1Visible = sandbox.window.gameCatalogStore
    .getAllGames()
    .filter((g) => sandbox.matchesActiveGameFilters(g));
  assert.equal(acct1Visible.length, 2);

  for (let i = 0; i < 40 && inspected.length < 3; i++) {
    await new Promise((r) => setTimeout(r, 15));
  }
  assert.equal(inspected.length, 3, "switching to account 1 must inspect its 2 pending games");
  assert.ok(inspected.some((it) => it.appId === 3669870 && it.accountId === 1));
  assert.ok(inspected.some((it) => it.appId === 1245620 && it.accountId === 1));

  // Switch filter to "all" -> displays all 3 entries across both accounts
  sandbox.window.setCloudAccountFilter("all", { userInitiated: true });
  assert.equal(elements.get("games-count-cloud").textContent, 3);
  assert.equal(elements.get("games-count-all").textContent, 3);
});

// ==========================================================================
// S-19: refreshGamesMetadataOnly runs 0 Google Drive calls and updates media/name
// ==========================================================================
test("S-19: refreshGamesMetadataOnly invokes discover_games_fast + resolve_steam_media_batch(forceRefresh:true) with ZERO Drive calls", async () => {
  const hashedCover =
    "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/3669870/abc123/library_capsule_2x.jpg";
  const hashedHero =
    "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/3669870/def456/library_hero.jpg";
  const hashedHeader =
    "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/3669870/789012/header.jpg";

  const { sandbox, invokeCalls } = createAppSandbox({
    invokeImpl: async (cmd, args) => {
      if (cmd === "discover_games_fast") {
        return {
          account_id: 182447275,
          games: [
            {
              account_id: 182447275,
              app_id: 292030,
              name: "The Witcher 3",
              origin: "official",
              origin_label: "Official Steam",
              in_cloud: false,
              cloud_status: "loading",
              last_sync_ts: null,
              file_count: 0,
              total_bytes: 0,
              total_size_formatted: "0 B",
              playtime_minutes: 60,
              last_played_ts: 1766000000,
              cover_url: "https://cdn.cloudflare.steamstatic.com/steam/apps/292030/library_600x900.jpg",
              hero_url: "https://cdn.cloudflare.steamstatic.com/steam/apps/292030/library_hero.jpg",
              header_url: "https://cdn.cloudflare.steamstatic.com/steam/apps/292030/header.jpg",
              name_resolved: true,
              saves_loaded: false,
              has_save_hint: false,
              sources: ["local"],
            },
          ],
        };
      }
      if (cmd === "resolve_steam_media_batch") {
        return {
          "3669870": {
            app_id: 3669870,
            name: "CONTROL Resonant",
            cover_url: hashedCover,
            hero_url: hashedHero,
            header_url: hashedHeader,
            updated_at_ts: 1766800000,
          },
        };
      }
      return null;
    },
  });

  // Pre-seed a cloud-only game in the store before refreshing metadata
  sandbox.window.gameCatalogStore.upsertGames(
    [
      {
        account_id: 182447275,
        app_id: 3669870,
        folder_id: "fid_3669870",
        name: "AppID 3669870",
        name_resolved: false,
        origin: "cloud",
        details_state: "ready",
        file_count: 4,
        total_bytes: 12288,
        total_size_formatted: "12.0 KB",
        last_sync_ts: 1766700000,
        change_number: 5,
      },
    ],
    { source: "gdrive_cloud", replaceSource: true }
  );

  // Mock card DOM for 3669870 to verify in-place DOM update
  const cardImg = makeMockElement("cover");
  cardImg.classList.add("game-card-cover", "fallback-header");
  cardImg.src = "https://cdn.cloudflare.steamstatic.com/steam/apps/3669870/library_600x900.jpg";
  cardImg.style.display = "none";
  const artCover = makeMockElement("art");
  artCover.classList.add("fluent-art-cover");
  artCover.style.display = "flex";
  const titleEl = makeMockElement("title");
  titleEl.classList.add("game-card-title");

  const cardMock = {
    dataset: { catalogKey: "3669870" },
    querySelector(sel) {
      if (sel === "img.game-card-cover") return cardImg;
      if (sel === ".fluent-art-cover") return artCover;
      if (sel === ".game-card-title") return titleEl;
      return null;
    },
  };
  sandbox.document.querySelector = (sel) => {
    if (sel === '#games-grid .game-card[data-catalog-key="3669870"]') return cardMock;
    return null;
  };

  await sandbox.window.refreshGamesMetadataOnly();

  // Verify ZERO Google Drive commands were invoked
  const driveCmds = invokeCalls.filter((c) =>
    ["discover_cloud_game_folders", "load_cached_cloud_catalog", "inspect_cloud_game_item"].includes(c.cmd)
  );
  assert.equal(driveCmds.length, 0, "refreshGamesMetadataOnly must NEVER call Google Drive commands");

  // Verify discover_games_fast and resolve_steam_media_batch(forceRefresh: true) were called
  assert.equal(invokeCalls.filter((c) => c.cmd === "discover_games_fast").length, 1);
  const mediaCalls = invokeCalls.filter((c) => c.cmd === "resolve_steam_media_batch");
  assert.equal(mediaCalls.length, 1);
  assert.equal(mediaCalls[0].args.forceRefresh, true);
  assert.ok(mediaCalls[0].args.appIds.includes(3669870));

  // Verify existing cloud game is preserved and patched in store + DOM
  const updated = sandbox.window.gameCatalogStore.getGame("3669870");
  assert.ok(updated, "cloud game must be preserved after metadata refresh");
  assert.equal(updated.name, "CONTROL Resonant");
  assert.equal(updated.name_resolved, true);
  assert.equal(updated.cover_url, hashedCover);
  assert.equal(updated.hero_url, hashedHero);
  assert.equal(updated.header_url, hashedHeader);
  assert.equal(updated.cloud_file_count, 4, "cloud save metrics must remain untouched");

  assert.equal(cardImg.src, hashedCover);
  assert.equal(cardImg.style.display, "block");
  assert.ok(!cardImg.classList.contains("fallback-header"));
  assert.equal(artCover.style.display, "none");
  assert.equal(titleEl.title, "CONTROL Resonant");
});

// ==========================================================================
// S-20: handleCoverError hashed URL recovery + HTML, CSS Dark/Light, i18n parity
// ==========================================================================
test("S-20: handleCoverError applies resolved vertical hashed URL, removes .fallback-header, and HTML/CSS/i18n are complete", async () => {
  const hashedVertical =
    "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/3669870/a1b2c3d4/library_capsule_2x.jpg";

  const { sandbox } = createAppSandbox({
    invokeImpl: async (cmd, args) => {
      if (cmd === "resolve_game_cover_url" && args.kind === "vertical") {
        return hashedVertical;
      }
      return null;
    },
  });

  sandbox.window.gameCatalogStore.upsertGames(
    [
      {
        account_id: 182447275,
        app_id: 3669870,
        name: "CONTROL Resonant",
        origin: "cloud",
        details_state: "ready",
        file_count: 1,
        total_bytes: 1024,
      },
    ],
    { source: "gdrive_cloud", replaceSource: true }
  );

  const cardWrap = makeMockElement("wrap");
  cardWrap.classList.add("game-card-cover-wrap");
  const artCover = makeMockElement("art");
  artCover.classList.add("fluent-art-cover");
  artCover.style.display = "flex";
  const cardImg = makeMockElement("img");
  cardImg.classList.add("game-card-cover", "fallback-header");
  cardImg.style.display = "none";
  cardWrap.appendChild(artCover);
  cardWrap.appendChild(cardImg);

  // Trigger stages 1 & 2, then stage 3 resolves hashed vertical URL
  await sandbox.window.handleCoverError(cardImg, 3669870);
  await sandbox.window.handleCoverError(cardImg, 3669870);
  await sandbox.window.handleCoverError(cardImg, 3669870);

  assert.equal(cardImg.src, hashedVertical);
  assert.equal(cardImg.style.display, "block");
  assert.ok(!cardImg.classList.contains("fallback-header"), "must remove .fallback-header on resolved vertical URL");
  assert.equal(artCover.style.display, "none", "must hide .fluent-art-cover on resolved vertical URL");
  assert.equal(
    sandbox.window.gameCatalogStore.getGame("3669870").cover_url,
    hashedVertical,
    "store cover_url must be updated via patchGameMedia"
  );

  // Verify index.html declares #games-cloud-account-select and #btn-refresh-games-metadata
  const html = fs.readFileSync(path.join(uiDir, "index.html"), "utf8");
  assert.ok(html.includes('id="games-cloud-account-filter-wrap"'));
  assert.ok(html.includes('id="games-cloud-account-select"'));
  assert.ok(html.includes('id="btn-refresh-games-metadata"'));
  assert.ok(html.includes('data-i18n="games.btn_refresh_cloud"'));

  // Verify styles.css Dark & Light rules for account filter and page actions
  const css = fs.readFileSync(path.join(uiDir, "styles.css"), "utf8");
  assert.ok(css.includes(".games-cloud-account-filter-wrap"));
  assert.ok(css.includes(".games-cloud-account-label"));
  assert.ok(css.includes(".games-cloud-account-select"));
  assert.ok(css.includes('[data-theme="light"] .games-cloud-account-filter-wrap'));
  assert.ok(css.includes('[data-theme="light"] .games-cloud-account-select'));
  assert.ok(css.includes(".games-page-actions"));

  // Verify i18n parity between en-US and pt-BR for all 8 new keys
  const newKeys = [
    "games.btn_refresh_metadata",
    "games.btn_refresh_metadata_title",
    "games.btn_refresh_cloud",
    "games.btn_refresh_cloud_title",
    "games.refreshing_metadata_status",
    "games.cloud_account_filter_label",
    "games.cloud_account_all",
    "games.cloud_account_current",
  ];

  sandbox.setLocale("en-US");
  const enMap = new Map();
  for (const key of newKeys) {
    const val = sandbox.t(key, { account: 182447275 });
    assert.ok(val && val !== key, `Missing en-US translation for ${key}`);
    enMap.set(key, val);
  }

  sandbox.setLocale("pt-BR");
  for (const key of newKeys) {
    const val = sandbox.t(key, { account: 182447275 });
    assert.ok(val && val !== key, `Missing pt-BR translation for ${key}`);
    assert.notEqual(val, enMap.get(key), `Expected pt-BR translation to differ from en-US for ${key}`);
  }
});

// ==========================================================================
// S-21: patchGameDomInPlace tracks appliedCoverUrl / appliedHeaderUrl to avoid re-triggering fallback
// ==========================================================================
test("S-21: patchGameDomInPlace skips reload after cover fallback on same cover_url, but updates on new resolved cover_url", async () => {
  const initialCover = "https://cdn.cloudflare.steamstatic.com/steam/apps/3669870/library_600x900.jpg";
  const initialHeader = "https://cdn.cloudflare.steamstatic.com/steam/apps/3669870/header.jpg";
  const resolvedCover =
    "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/3669870/a1b2c3d4/library_capsule_2x.jpg";
  const resolvedHeader =
    "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/3669870/e5f6a7b8/header.jpg";

  const { sandbox, invokeCalls } = createAppSandbox({
    invokeImpl: async () => null,
  });

  // 1. Setup grid card after handleCoverError exhausted all CDN/IPC fallbacks into .fluent-art-cover
  const cardWrap = makeMockElement("wrap");
  cardWrap.classList.add("game-card-cover-wrap");
  const cardImg = makeMockElement("img");
  cardImg.classList.add("game-card-cover");
  cardImg.src = initialCover;
  cardImg.dataset.appliedCoverUrl = initialCover;
  cardWrap.appendChild(cardImg);

  let coverSrcWrites = 0;
  let coverSrcBacking = cardImg.src;
  Object.defineProperty(cardImg, "src", {
    get() {
      return coverSrcBacking;
    },
    set(v) {
      coverSrcWrites += 1;
      coverSrcBacking = v;
    },
  });

  // Exhaust 4 stages of handleCoverError -> fallback to .fluent-art-cover
  await sandbox.window.handleCoverError(cardImg, 3669870);
  await sandbox.window.handleCoverError(cardImg, 3669870);
  await sandbox.window.handleCoverError(cardImg, 3669870);
  await sandbox.window.handleCoverError(cardImg, 3669870);

  const artCover = cardWrap.querySelector(".fluent-art-cover");
  assert.ok(artCover, "expected .fluent-art-cover fallback to be created");
  assert.equal(cardImg.style.display, "none");
  assert.equal(cardImg.dataset.triedVertical2x, "1");
  assert.equal(cardImg.dataset.triedVerticalCapsule, "1");
  assert.equal(cardImg.dataset.triedResolved, "1");
  assert.equal(cardImg.dataset.appliedCoverUrl, initialCover);
  const srcWritesAfterFallback = coverSrcWrites;

  // Also setup list row thumbnail that fell back to .fluent-art-thumb
  const rowWrap = makeMockElement("row-wrap");
  rowWrap.classList.add("game-list-thumb-wrap");
  const thumbImg = makeMockElement("thumb");
  thumbImg.classList.add("game-list-thumb");
  thumbImg.src = initialHeader;
  thumbImg.dataset.appliedHeaderUrl = initialHeader;
  rowWrap.appendChild(thumbImg);
  await sandbox.window.handleCoverError(thumbImg, 3669870);
  await sandbox.window.handleCoverError(thumbImg, 3669870);
  await sandbox.window.handleCoverError(thumbImg, 3669870);
  await sandbox.window.handleCoverError(thumbImg, 3669870);
  const artThumb = rowWrap.querySelector(".fluent-art-thumb");
  assert.ok(artThumb, "expected .fluent-art-thumb fallback to be created");
  assert.equal(thumbImg.style.display, "none");
  const thumbSrcBeforePatch = thumbImg.src;
  const resolveCallsAfterFallback = invokeCalls.filter((c) => c.cmd === "resolve_game_cover_url").length;

  const cardMock = {
    dataset: { catalogKey: "3669870" },
    querySelector(sel) {
      if (sel === "img.game-card-cover") return cardImg;
      if (sel === ".fluent-art-cover") return artCover;
      return null;
    },
  };
  const rowMock = {
    dataset: { catalogKey: "3669870" },
    querySelector(sel) {
      if (sel === "img.game-list-thumb") return thumbImg;
      if (sel === ".fluent-art-thumb") return artThumb;
      return null;
    },
  };
  sandbox.document.querySelector = (sel) => {
    if (sel === '#games-grid .game-card[data-catalog-key="3669870"]') return cardMock;
    if (sel === '#games-table-tbody tr.game-list-row[data-catalog-key="3669870"]') return rowMock;
    return null;
  };

  // 2. Calling patchGameDomInPlace with the SAME cover_url / header_url must NOT reload or clear fallback
  sandbox.patchGameDomInPlace({
    catalog_key: "3669870",
    app_id: 3669870,
    name: "CONTROL Resonant",
    name_resolved: true,
    origin: "cloud",
    cloud_status: "cloud_only",
    saves_loaded: true,
    cover_url: initialCover,
    header_url: initialHeader,
  });

  assert.equal(coverSrcWrites, srcWritesAfterFallback, "must not re-assign img.src when cover_url is unchanged");
  assert.equal(cardImg.style.display, "none", "must keep img hidden when fallback is active");
  assert.notEqual(artCover.style.display, "none", "must not hide .fluent-art-cover on unchanged cover_url");
  assert.equal(cardImg.dataset.triedVertical2x, "1", "must preserve triedVertical2x flag");
  assert.equal(cardImg.dataset.triedVerticalCapsule, "1", "must preserve triedVerticalCapsule flag");
  assert.equal(cardImg.dataset.triedResolved, "1", "must preserve triedResolved flag");
  assert.equal(
    invokeCalls.filter((c) => c.cmd === "resolve_game_cover_url").length,
    resolveCallsAfterFallback,
    "must not re-trigger cover IPC on unchanged URL"
  );
  assert.equal(thumbImg.src, thumbSrcBeforePatch, "must not re-assign thumb.src when header_url is unchanged");
  assert.equal(thumbImg.style.display, "none", "must keep thumb hidden when fallback is active");

  // 3. Calling patchGameDomInPlace with a NEW resolved cover_url / header_url updates normally
  sandbox.patchGameDomInPlace({
    catalog_key: "3669870",
    app_id: 3669870,
    name: "CONTROL Resonant",
    name_resolved: true,
    origin: "cloud",
    cloud_status: "cloud_only",
    saves_loaded: true,
    cover_url: resolvedCover,
    header_url: resolvedHeader,
  });

  assert.equal(coverSrcWrites, srcWritesAfterFallback + 1, "must update img.src when cover_url changes");
  assert.equal(cardImg.src, resolvedCover);
  assert.equal(cardImg.dataset.appliedCoverUrl, resolvedCover);
  assert.equal(cardImg.style.display, "block");
  assert.equal(artCover.style.display, "none");
  assert.equal(cardImg.dataset.triedVertical2x, undefined);
  assert.equal(cardImg.dataset.triedVerticalCapsule, undefined);
  assert.equal(cardImg.dataset.triedResolved, undefined);

  assert.equal(thumbImg.src, resolvedHeader);
  assert.equal(thumbImg.dataset.appliedHeaderUrl, resolvedHeader);
  assert.equal(thumbImg.style.display, "block");
  assert.equal(artThumb.style.display, "none");
  assert.equal(thumbImg.dataset.triedHeader, undefined);
  assert.equal(thumbImg.dataset.triedCapsule, undefined);
  assert.equal(thumbImg.dataset.triedResolved, undefined);
});
