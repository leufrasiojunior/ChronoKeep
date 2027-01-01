import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const repoRoot = path.resolve(__dirname, "..");
const uiDir = path.join(repoRoot, "crates", "cr-gui", "ui");

const require = createRequire(import.meta.url);
const {
  ACH_FILTERS,
  GAME_ORIGIN_FILTERS,
  computeProgressBar,
  filterCatalogGamesForAchievements,
  createAchievementsManagerController,
} = require(path.join(uiDir, "achievements-manager.js"));

function sampleAchievements() {
  return [
    {
      name: "ACH_UNLOCKED_NORMAL",
      display_name: "First Victory",
      description: "Win your first match",
      icon: "https://cdn/1.jpg",
      icon_gray: "https://cdn/1g.jpg",
      unlocked: true,
      unlock_time: 1750000100,
      hidden: false,
      protected: false,
      permission: 0,
      stat_id: 80,
      bit: 0,
      progress: null,
    },
    {
      name: "ACH_LOCKED_PROGRESS",
      display_name: "Gem Collector",
      description: "Collect 50 gems",
      icon: "https://cdn/2.jpg",
      icon_gray: "https://cdn/2g.jpg",
      unlocked: false,
      unlock_time: null,
      hidden: false,
      protected: false,
      permission: 0,
      stat_id: 80,
      bit: 1,
      progress: { stat_name: "STAT_GEMS", min: 0, max: 50, current_value: 25 },
    },
    {
      name: "ACH_HIDDEN_LOCKED",
      display_name: "Secret Dragon Ending",
      description: "Defeat the hidden dragon behind the waterfall",
      icon: "https://cdn/3.jpg",
      icon_gray: "https://cdn/3g.jpg",
      unlocked: false,
      unlock_time: null,
      hidden: true,
      protected: false,
      permission: 0,
      stat_id: 80,
      bit: 2,
      progress: null,
    },
    {
      name: "ACH_HIDDEN_UNLOCKED",
      display_name: "Secret Tutorial",
      description: "Completed the secret tutorial",
      icon: "https://cdn/4.jpg",
      icon_gray: "https://cdn/4g.jpg",
      unlocked: true,
      unlock_time: 1750000200,
      hidden: true,
      protected: false,
      permission: 0,
      stat_id: 80,
      bit: 3,
      progress: null,
    },
    {
      name: "ACH_SERVER_PROTECTED",
      display_name: "Ranked Grandmaster",
      description: "Granted exclusively by game server",
      icon: "https://cdn/5.jpg",
      icon_gray: "https://cdn/5g.jpg",
      unlocked: false,
      unlock_time: null,
      hidden: false,
      protected: true,
      permission: 2,
      stat_id: 80,
      bit: 4,
      progress: null,
    },
  ];
}

// ---------------------------------------------------------------------------
// S-22 (AC-01, N9 AC-01/AC-02): filterCatalogGamesForAchievements origin toggle, installed-only, cloud_only & hidden games
// ---------------------------------------------------------------------------
test("S-22 (AC-01, N9): filterCatalogGamesForAchievements filters tools, official, cloud, all, showAllGames, and hidden games", () => {
  const catalog = [
    { app_id: 232090, name: "Killing Floor 2", origin: "tools", is_installed: true, cloud_status: "synced" },
    { app_id: 730, name: "Counter-Strike 2", origin: "official", is_installed: true, cloud_status: "local_only" },
    { app_id: 1091500, name: "Cyberpunk 2077", origin: "tools", is_installed: false, cloud_status: "local_only" },
    { app_id: 292030, name: "The Witcher 3", origin: "official", is_installed: false, cloud_status: "local_only" },
    { app_id: 2420110, name: "Horizon Cloud Only", origin: "cloud", is_installed: false, cloud_status: "cloud_only" },
    { app_id: 4170200, name: "Ignored Tools Game", origin: "tools", is_installed: true, cloud_status: "local_only" },
  ];

  // Default (showAllGames: false): ONLY installed games, excluding cloud_only & hidden
  const toolsInstalled = filterCatalogGamesForAchievements(catalog, {
    originFilter: GAME_ORIGIN_FILTERS.tools,
    hiddenAppIds: new Set([4170200]),
  });
  assert.deepEqual(
    toolsInstalled.map((g) => g.app_id),
    [232090]
  );

  const officialInstalled = filterCatalogGamesForAchievements(catalog, {
    originFilter: GAME_ORIGIN_FILTERS.official,
  });
  assert.deepEqual(
    officialInstalled.map((g) => g.app_id),
    [730]
  );

  const allInstalled = filterCatalogGamesForAchievements(catalog, {
    originFilter: GAME_ORIGIN_FILTERS.all,
    hiddenAppIds: new Set([4170200]),
  });
  assert.deepEqual(
    allInstalled.map((g) => g.app_id),
    [232090, 730]
  );

  // Dedicated "cloud" filter shows cloud_only even with showAllGames: false (N9 AC-02)
  const cloudOnlyFiltered = filterCatalogGamesForAchievements(catalog, {
    originFilter: GAME_ORIGIN_FILTERS.cloud,
    showAllGames: false,
    hiddenAppIds: new Set([4170200]),
  });
  assert.deepEqual(
    cloudOnlyFiltered.map((g) => g.app_id),
    [2420110]
  );

  // With showAllGames: true -> tools & all include cloud_only (N9 AC-01), official excludes cloud_only (R02), hidden excluded
  const toolsAll = filterCatalogGamesForAchievements(catalog, {
    originFilter: GAME_ORIGIN_FILTERS.tools,
    showAllGames: true,
    hiddenAppIds: [4170200],
  });
  assert.deepEqual(
    toolsAll.map((g) => g.app_id),
    [232090, 1091500, 2420110]
  );

  const officialAll = filterCatalogGamesForAchievements(catalog, {
    originFilter: GAME_ORIGIN_FILTERS.official,
    showAllGames: true,
  });
  assert.deepEqual(
    officialAll.map((g) => g.app_id),
    [730, 292030]
  );

  const allWithUninstalled = filterCatalogGamesForAchievements(catalog, {
    originFilter: GAME_ORIGIN_FILTERS.all,
    showAllGames: true,
    hiddenAppIds: new Set([4170200]),
  });
  assert.deepEqual(
    allWithUninstalled.map((g) => g.app_id),
    [232090, 730, 1091500, 292030, 2420110]
  );

  const byName = filterCatalogGamesForAchievements(catalog, {
    originFilter: "all",
    showAllGames: true,
    searchQuery: "witcher",
  });
  assert.deepEqual(
    byName.map((g) => g.app_id),
    [292030]
  );

  const byAppId = filterCatalogGamesForAchievements(catalog, {
    originFilter: "tools",
    searchQuery: "232090",
  });
  assert.deepEqual(
    byAppId.map((g) => g.app_id),
    [232090]
  );
});

// ---------------------------------------------------------------------------
// S-23 (AC-02): computeProgressBar calculation, clamp, and invalid target handling
// ---------------------------------------------------------------------------
test("S-23 (AC-02): computeProgressBar calculates percentage, clamps at 100%, and returns null for invalid targets", () => {
  assert.deepEqual(computeProgressBar({ min: 0, max: 50, current_value: 25 }), {
    current: 25,
    min: 0,
    max: 50,
    percent: 50,
    label: "25 / 50",
  });

  // Value above max clamps percent at 100 while preserving actual / max label
  assert.deepEqual(computeProgressBar({ min: 0, max: 10, current_value: 15 }), {
    current: 15,
    min: 0,
    max: 10,
    percent: 100,
    label: "15 / 10",
  });

  // Invalid bounds return null
  assert.equal(computeProgressBar(null), null);
  assert.equal(computeProgressBar({ min: 0, max: 0, current_value: 0 }), null);
  assert.equal(computeProgressBar({ min: 10, max: 5, current_value: 7 }), null);
  assert.equal(computeProgressBar({ min: 10, max: 10, current_value: 10 }), null);
});

// ---------------------------------------------------------------------------
// S-24 (AC-03): Spoiler protection for locked hidden achievements (individual & global)
// ---------------------------------------------------------------------------
test("S-24 (AC-03): Locked hidden achievements start masked, unlocked hidden start visible, individual and global toggles work", () => {
  const ctrl = createAchievementsManagerController();
  ctrl.loadGame(
    { app_id: 232090, name: "KF2", origin: "tools" },
    { is_official: false, steam_running: true, schema_status: "ok", achievements: sampleAchievements() }
  );

  let st = ctrl.getState();
  const hiddenLocked = st.visibleItems.find((a) => a.name === "ACH_HIDDEN_LOCKED");
  const hiddenUnlocked = st.visibleItems.find((a) => a.name === "ACH_HIDDEN_UNLOCKED");
  assert.equal(hiddenLocked.spoilerMasked, true);
  assert.equal(hiddenUnlocked.spoilerMasked, false);

  // Individual reveal
  ctrl.toggleAchievementSpoiler("ACH_HIDDEN_LOCKED");
  st = ctrl.getState();
  assert.equal(st.visibleItems.find((a) => a.name === "ACH_HIDDEN_LOCKED").spoilerMasked, false);

  // Individual hide again
  ctrl.toggleAchievementSpoiler("ACH_HIDDEN_LOCKED");
  st = ctrl.getState();
  assert.equal(st.visibleItems.find((a) => a.name === "ACH_HIDDEN_LOCKED").spoilerMasked, true);

  // Global reveal reveals all locked hidden achievements
  assert.equal(ctrl.toggleGlobalRevealHidden(), true);
  st = ctrl.getState();
  assert.equal(st.visibleItems.find((a) => a.name === "ACH_HIDDEN_LOCKED").spoilerMasked, false);

  // Global hide masks them again
  assert.equal(ctrl.toggleGlobalRevealHidden(), false);
  st = ctrl.getState();
  assert.equal(st.visibleItems.find((a) => a.name === "ACH_HIDDEN_LOCKED").spoilerMasked, true);
});

// ---------------------------------------------------------------------------
// S-25 (AC-04): Quick filters and anti-spoiler text search
// ---------------------------------------------------------------------------
test("S-25 (AC-04): Quick filters work and search never leaks masked hidden achievements until revealed", () => {
  const ctrl = createAchievementsManagerController();
  ctrl.loadGame(
    { app_id: 232090, name: "KF2", origin: "tools" },
    { is_official: false, steam_running: true, schema_status: "ok", achievements: sampleAchievements() }
  );

  // Quick filters
  ctrl.setFilter(ACH_FILTERS.unlocked);
  assert.equal(ctrl.getState().visibleItems.length, 2);

  ctrl.setFilter(ACH_FILTERS.locked);
  assert.equal(ctrl.getState().visibleItems.length, 3);

  ctrl.setFilter(ACH_FILTERS.hidden);
  assert.equal(ctrl.getState().visibleItems.length, 2);

  ctrl.setFilter(ACH_FILTERS.protected);
  assert.deepEqual(
    ctrl.getState().visibleItems.map((a) => a.name),
    ["ACH_SERVER_PROTECTED"]
  );

  // Anti-spoiler search while masked
  ctrl.setFilter(ACH_FILTERS.all);
  ctrl.setSearchQuery("Dragon");
  assert.equal(
    ctrl.getState().visibleItems.length,
    0,
    "Search must NOT match masked hidden achievement title/description"
  );

  // Once revealed individually, it participates in search
  ctrl.toggleAchievementSpoiler("ACH_HIDDEN_LOCKED");
  assert.deepEqual(
    ctrl.getState().visibleItems.map((a) => a.name),
    ["ACH_HIDDEN_LOCKED"]
  );

  // Re-mask and verify global reveal also enables search match
  ctrl.toggleAchievementSpoiler("ACH_HIDDEN_LOCKED");
  assert.equal(ctrl.getState().visibleItems.length, 0);
  ctrl.toggleGlobalRevealHidden();
  assert.deepEqual(
    ctrl.getState().visibleItems.map((a) => a.name),
    ["ACH_HIDDEN_LOCKED"]
  );
});

// ---------------------------------------------------------------------------
// S-26 (AC-05): Missing schema (Steam closed), no achievements, and live fetch without API key
// ---------------------------------------------------------------------------
test("S-26 (AC-05): Controller tracks missing_steam_closed, no_achievements, and live data_source without API key", () => {
  const ctrl = createAchievementsManagerController();

  ctrl.loadGame(
    { app_id: 999, name: "NoSchema", origin: "tools" },
    {
      is_official: false,
      steam_running: false,
      data_source: "none",
      schema_status: "missing_steam_closed",
      achievements: [],
      error: "Open Steam first",
    }
  );
  assert.equal(ctrl.getState().schemaStatus, "missing_steam_closed");
  assert.equal(ctrl.getState().counts.all, 0);

  ctrl.loadGame(
    { app_id: 1000, name: "EmptyGame", origin: "tools" },
    {
      is_official: false,
      steam_running: true,
      data_source: "live",
      schema_status: "no_achievements",
      achievements: [],
    }
  );
  assert.equal(ctrl.getState().schemaStatus, "no_achievements");
  assert.equal(ctrl.getState().dataSource, "live");

  ctrl.loadGame(
    { app_id: 232090, name: "LiveFetched", origin: "tools" },
    {
      is_official: false,
      steam_running: true,
      data_source: "live",
      schema_status: "ok",
      achievements: sampleAchievements(),
    }
  );
  assert.equal(ctrl.getState().schemaStatus, "ok");
  assert.equal(ctrl.getState().dataSource, "live");
  assert.equal(ctrl.getState().counts.all, 5);
});

// ---------------------------------------------------------------------------
// S-27 (AC-06): Individual toggle, exact pending counts, neutral edit removal, discard
// ---------------------------------------------------------------------------
test("S-27 (AC-06): Individual toggles track unlock/lock counts, neutralize reverted edits, and discard resets all", () => {
  const ctrl = createAchievementsManagerController();
  ctrl.loadGame(
    { app_id: 232090, name: "KF2", origin: "tools" },
    { is_official: false, steam_running: true, schema_status: "ok", achievements: sampleAchievements() }
  );

  assert.equal(ctrl.hasUnsavedChanges(), false);

  // Unlock a locked achievement (+1 unlock)
  ctrl.toggleAchievement("ACH_LOCKED_PROGRESS");
  // Lock an unlocked achievement (+1 lock)
  ctrl.toggleAchievement("ACH_UNLOCKED_NORMAL");

  assert.equal(ctrl.hasUnsavedChanges(), true);
  let payload = ctrl.getPendingPayload();
  assert.equal(payload.total, 2);
  assert.equal(payload.toUnlock, 1);
  assert.equal(payload.toLock, 1);
  assert.equal(payload.changes.ACH_LOCKED_PROGRESS, true);
  assert.equal(payload.changes.ACH_UNLOCKED_NORMAL, false);

  // Neutral edit: toggling ACH_LOCKED_PROGRESS back removes it from pendingChanges
  const neutralRes = ctrl.toggleAchievement("ACH_LOCKED_PROGRESS");
  assert.equal(neutralRes.neutralized, true);
  payload = ctrl.getPendingPayload();
  assert.equal(payload.total, 1);
  assert.equal(payload.toUnlock, 0);
  assert.equal(payload.toLock, 1);

  // Discard clears remaining pending changes
  ctrl.discardPendingChanges();
  assert.equal(ctrl.hasUnsavedChanges(), false);
  assert.equal(ctrl.getPendingPayload().total, 0);
});

// ---------------------------------------------------------------------------
// S-28 (AC-07): Protected achievements rules (Official read-only vs Tools warning & batch skip)
// ---------------------------------------------------------------------------
test("S-28 (AC-07): Protected achievements are read-only on Official games and allowed individually with warning (but skipped in batch) on Tools", () => {
  // 1. Official Steam game
  const offCtrl = createAchievementsManagerController();
  offCtrl.loadGame(
    { app_id: 730, name: "CS2", origin: "official" },
    { is_official: true, steam_running: true, schema_status: "ok", achievements: sampleAchievements() }
  );
  const offToggle = offCtrl.toggleAchievement("ACH_SERVER_PROTECTED");
  assert.equal(offToggle.changed, false);
  assert.equal(offToggle.blockedReason, "official_protected");
  assert.equal(offCtrl.hasUnsavedChanges(), false);

  const offBatch = offCtrl.selectAllVisible();
  assert.equal(offBatch.skippedProtectedCount, 1);
  assert.equal(offCtrl.getPendingPayload().changes.ACH_SERVER_PROTECTED, undefined);

  // 2. Tools game
  const toolsCtrl = createAchievementsManagerController();
  toolsCtrl.loadGame(
    { app_id: 232090, name: "KF2", origin: "tools" },
    { is_official: false, steam_running: true, schema_status: "ok", achievements: sampleAchievements() }
  );

  // Batch skips protected even on Tools
  const toolsBatch = toolsCtrl.selectAllVisible();
  assert.equal(toolsBatch.skippedProtectedCount, 1);
  assert.equal(toolsCtrl.getPendingPayload().changes.ACH_SERVER_PROTECTED, undefined);

  // Individual toggle on Tools is allowed and emits warning
  const ind = toolsCtrl.toggleAchievement("ACH_SERVER_PROTECTED");
  assert.equal(ind.changed, true);
  assert.equal(ind.warning, "tools_protected_live_may_reject");
  assert.equal(toolsCtrl.getPendingPayload().changes.ACH_SERVER_PROTECTED, true);
});

// ---------------------------------------------------------------------------
// S-29 (AC-08): selectAllVisible / deselectAllVisible affect ONLY visible non-protected items
// ---------------------------------------------------------------------------
test("S-29 (AC-08): Batch select/deselect only affects currently visible eligible items and accumulates pending counts", () => {
  const ctrl = createAchievementsManagerController();
  ctrl.loadGame(
    { app_id: 232090, name: "KF2", origin: "tools" },
    { is_official: false, steam_running: true, schema_status: "ok", achievements: sampleAchievements() }
  );

  // Filter to locked achievements (ACH_LOCKED_PROGRESS, ACH_HIDDEN_LOCKED, ACH_SERVER_PROTECTED)
  ctrl.setFilter(ACH_FILTERS.locked);
  const res = ctrl.selectAllVisible();
  assert.equal(res.affectedCount, 2);
  assert.equal(res.skippedProtectedCount, 1);
  assert.equal(res.totalPending, 2);

  // Now search "Victory" (only ACH_UNLOCKED_NORMAL matches when filter=all) and deselect visible
  ctrl.setFilter(ACH_FILTERS.all);
  ctrl.setSearchQuery("Victory");
  const desel = ctrl.deselectAllVisible();
  assert.equal(desel.affectedCount, 1);

  const payload = ctrl.getPendingPayload();
  assert.equal(payload.total, 3);
  assert.equal(payload.toUnlock, 2);
  assert.equal(payload.toLock, 1);
  assert.equal(payload.changes.ACH_UNLOCKED_NORMAL, false);
  assert.equal(payload.changes.ACH_HIDDEN_UNLOCKED, undefined); // outside search filter -> untouched!
});

// ---------------------------------------------------------------------------
// S-30 (AC-09, AC-10, AC-12, AC-14): Save preconditions and applySaveResult handling
// ---------------------------------------------------------------------------
test("S-30 (AC-09, AC-10, AC-12, AC-14): Save preconditions enforce Official confirmation/offline block and applySaveResult handles all outcomes", () => {
  // Official game preconditions
  const offCtrl = createAchievementsManagerController();
  offCtrl.loadGame(
    { app_id: 730, name: "CS2", origin: "official" },
    { is_official: true, steam_running: false, schema_status: "ok", achievements: sampleAchievements() }
  );
  assert.equal(offCtrl.evaluateSavePreconditions().action, "noop");

  offCtrl.toggleAchievement("ACH_LOCKED_PROGRESS");
  // Official + Steam closed -> blocked offline
  assert.equal(
    offCtrl.evaluateSavePreconditions({ steamRunning: false, officialConfirmed: false }).action,
    "block_official_offline"
  );
  // Official + Steam open + not confirmed -> require confirmation modal
  assert.equal(
    offCtrl.evaluateSavePreconditions({ steamRunning: true, officialConfirmed: false }).action,
    "require_official_confirm"
  );
  // Official + Steam open + confirmed -> proceed live (both officialConfirmed and confirmed supported)
  assert.equal(
    offCtrl.evaluateSavePreconditions({ steamRunning: true, officialConfirmed: true }).action,
    "proceed_live"
  );
  assert.equal(
    offCtrl.evaluateSavePreconditions({ steamRunning: true, confirmed: true }).action,
    "proceed_live"
  );

  // Tools game preconditions & outcomes
  const toolsCtrl = createAchievementsManagerController();
  toolsCtrl.loadGame(
    { app_id: 232090, name: "KF2", origin: "tools" },
    { is_official: false, steam_running: false, schema_status: "ok", achievements: sampleAchievements() }
  );
  toolsCtrl.toggleAchievement("ACH_LOCKED_PROGRESS");

  // Tools requires confirmation before applying in both Offline and Live modes
  const toolsPreOffline = toolsCtrl.evaluateSavePreconditions({ steamRunning: false, confirmed: false });
  assert.equal(toolsPreOffline.action, "require_tools_confirm");
  assert.equal(toolsPreOffline.mode, "offline");

  const toolsPreLive = toolsCtrl.evaluateSavePreconditions({ steamRunning: true, confirmed: false });
  assert.equal(toolsPreLive.action, "require_tools_confirm");
  assert.equal(toolsPreLive.mode, "live");

  // After confirmation -> proceeds to offline or live
  assert.equal(
    toolsCtrl.evaluateSavePreconditions({ steamRunning: false, confirmed: true }).action,
    "proceed_offline"
  );
  assert.equal(
    toolsCtrl.evaluateSavePreconditions({ steamRunning: true, confirmed: true }).action,
    "proceed_live"
  );

  // SavedToFile with Google Drive failure still clears pending & keeps updated state (AC-14)
  const updatedAfterOffline = sampleAchievements().map((a) =>
    a.name === "ACH_LOCKED_PROGRESS" ? { ...a, unlocked: true, unlock_time: 1750009999 } : a
  );
  toolsCtrl.applySaveResult({
    ok: true,
    outcome: "SavedToFile",
    mode_used: "offline",
    applied_count: 1,
    rejected_achievements: [],
    vault_synced: true,
    cloud_sync_status: "failed",
    cloud_sync_error: "Offline",
    updated_achievements: updatedAfterOffline,
  });
  assert.equal(toolsCtrl.hasUnsavedChanges(), false);
  assert.equal(
    toolsCtrl.getState().achievements.find((a) => a.name === "ACH_LOCKED_PROGRESS").unlocked,
    true
  );

  // LivePartialReject clears confirmed item and keeps rejected item traceable
  toolsCtrl.toggleAchievement("ACH_UNLOCKED_NORMAL"); // lock
  toolsCtrl.toggleAchievement("ACH_SERVER_PROTECTED"); // unlock
  const partialUpdated = updatedAfterOffline.map((a) =>
    a.name === "ACH_UNLOCKED_NORMAL" ? { ...a, unlocked: false, unlock_time: null } : a
  );
  toolsCtrl.applySaveResult({
    ok: true,
    outcome: "LivePartialReject",
    mode_used: "live",
    applied_count: 1,
    rejected_achievements: ["ACH_SERVER_PROTECTED"],
    updated_achievements: partialUpdated,
  });
  assert.equal(toolsCtrl.getPendingPayload().changes.ACH_UNLOCKED_NORMAL, undefined);
  assert.equal(toolsCtrl.getPendingPayload().changes.ACH_SERVER_PROTECTED, true);

  // LiveRejected keeps pending changes intact for user review
  toolsCtrl.applySaveResult({
    ok: false,
    outcome: "LiveRejected",
    mode_used: "live",
    applied_count: 0,
    rejected_achievements: ["ACH_SERVER_PROTECTED"],
    updated_achievements: partialUpdated,
  });
  assert.equal(toolsCtrl.hasUnsavedChanges(), true);
});

// ---------------------------------------------------------------------------
// S-31 (AC-15): 100% i18n parity & placeholder consistency between en-US and pt-BR
// ---------------------------------------------------------------------------
test("S-31 (AC-15): i18n.js has 100% key and placeholder parity between en-US and pt-BR for all new achievements keys", () => {
  const i18nSrc = fs.readFileSync(path.join(uiDir, "i18n.js"), "utf8");
  const sandbox = { window: {}, globalThis: {} };
  vm.runInNewContext(i18nSrc, sandbox);
  const locales = sandbox.window.ChronoI18n.LOCALES;

  const en = locales["en-US"];
  const pt = locales["pt-BR"];
  assert.ok(en && pt, "Both en-US and pt-BR locales must exist");

  const requiredNewKeys = [
    "nav.achievements",
    "achievements.page_title",
    "achievements.page_subtitle",
    "achievements.toggle_all",
    "achievements.toggle_tools",
    "achievements.toggle_official",
    "achievements.games_search_placeholder",
    "achievements.select_game_prompt",
    "achievements.select_game_desc",
    "achievements.no_games_matching",
    "achievements.search_placeholder",
    "achievements.tab_hidden",
    "achievements.tab_protected",
    "achievements.btn_reveal_hidden",
    "achievements.btn_hide_spoilers",
    "achievements.btn_reveal_one",
    "achievements.btn_hide_one",
    "achievements.spoiler_hidden_title",
    "achievements.spoiler_hidden_desc",
    "achievements.badge_hidden",
    "achievements.badge_protected",
    "achievements.badge_pending_unlock",
    "achievements.badge_pending_lock",
    "achievements.badge_tools",
    "achievements.badge_official",
    "achievements.protected_tooltip_official",
    "achievements.protected_tooltip_tools",
    "achievements.protected_tools_warning_toast",
    "achievements.btn_select_all_visible",
    "achievements.btn_deselect_all_visible",
    "achievements.btn_apply_changes",
    "achievements.btn_discard_changes",
    "achievements.btn_refresh",
    "achievements.pending_summary",
    "achievements.pending_none",
    "achievements.mode_badge_live",
    "achievements.mode_badge_offline",
    "achievements.game_running_warning",
    "achievements.official_offline_title",
    "achievements.official_offline_desc",
    "achievements.missing_schema_steam_closed_title",
    "achievements.missing_schema_steam_closed_desc",
    "achievements.official_no_vault_note",
    "achievements.official_confirm_title",
    "achievements.official_confirm_desc",
    "achievements.official_confirm_warning",
    "achievements.official_confirm_summary",
    "achievements.official_confirm_btn",
    "achievements.tools_confirm_title",
    "achievements.tools_confirm_desc_live",
    "achievements.tools_confirm_warning_live",
    "achievements.tools_confirm_desc_offline",
    "achievements.tools_confirm_warning_offline",
    "achievements.tools_confirm_btn",
    "achievements.unsaved_title",
    "achievements.unsaved_desc",
    "achievements.unsaved_btn_stay",
    "achievements.unsaved_btn_discard",
    "achievements.result_saved_live",
    "achievements.result_saved_offline",
    "achievements.result_partial_reject",
    "achievements.result_live_rejected",
    "achievements.result_cloud_synced",
    "achievements.result_cloud_failed",
    "achievements.result_vault_only",
    "achievements.applying_changes",
    "achievements.progress_stat_label",
    "achievements.unlocked_at_fmt",
  ];

  const extractPlaceholders = (s) =>
    Array.from(String(s).matchAll(/\{([a-zA-Z0-9_]+)\}/g))
      .map((m) => m[1])
      .sort();

  for (const key of requiredNewKeys) {
    assert.ok(typeof en[key] === "string" && en[key].trim().length > 0, `Missing en-US key: ${key}`);
    assert.ok(typeof pt[key] === "string" && pt[key].trim().length > 0, `Missing pt-BR key: ${key}`);
    assert.deepEqual(
      extractPlaceholders(en[key]),
      extractPlaceholders(pt[key]),
      `Placeholder mismatch for key: ${key}`
    );
  }

  // Global parity check across all keys
  assert.deepEqual(Object.keys(en).sort(), Object.keys(pt).sort());
});

// ---------------------------------------------------------------------------
// S-32 (AC-01, AC-09, AC-15): DOM contracts in index.html
// ---------------------------------------------------------------------------
test("S-32 (AC-01, AC-09, AC-15): index.html wires achievements-manager.js before app.js, dedicated page, origin toggle, and confirm modals", () => {
  const html = fs.readFileSync(path.join(uiDir, "index.html"), "utf8");

  const mgrScriptIdx = html.indexOf('<script src="achievements-manager.js"></script>');
  const appScriptIdx = html.indexOf('<script src="app.js"></script>');
  assert.ok(mgrScriptIdx !== -1, "achievements-manager.js script tag missing");
  assert.ok(appScriptIdx !== -1, "app.js script tag missing");
  assert.ok(mgrScriptIdx < appScriptIdx, "achievements-manager.js must load before app.js");

  assert.ok(html.includes('data-page="achievements"'), "Nav item data-page='achievements' missing");
  assert.ok(html.includes('id="page-achievements"'), "#page-achievements section missing");
  assert.ok(html.includes('id="ach-page-origin-toggle"'), "#ach-page-origin-toggle missing");
  assert.ok(html.includes('id="ach-page-show-all"'), "#ach-page-show-all toggle missing");
  assert.ok(html.includes('data-origin="tools"'), "Origin toggle button tools missing");
  assert.ok(html.includes('data-origin="official"'), "Origin toggle button official missing");
  assert.ok(html.includes('data-origin="cloud"'), "Origin toggle button cloud missing");
  assert.ok(html.includes('data-origin="all"'), "Origin toggle button all missing");
  assert.ok(html.includes('id="ach-page-cloud-account-wrap"'), "#ach-page-cloud-account-wrap missing");
  assert.ok(html.includes('id="ach-page-cloud-account-select"'), "#ach-page-cloud-account-select missing");
  assert.ok(html.includes('id="ach-modal-workspace"'), "#ach-modal-workspace missing");
  assert.ok(html.includes('id="ach-page-workspace"'), "#ach-page-workspace missing");

  const achModalIdx = html.indexOf('id="modal-achievements"');
  const officialModalIdx = html.indexOf('id="modal-official-ach-confirm"');
  const unsavedModalIdx = html.indexOf('id="modal-unsaved-ach-confirm"');
  assert.ok(achModalIdx !== -1 && officialModalIdx !== -1 && unsavedModalIdx !== -1);
  assert.ok(
    officialModalIdx > achModalIdx && unsavedModalIdx > achModalIdx,
    "Confirmation modals must appear after #modal-achievements in DOM order"
  );
});

// ---------------------------------------------------------------------------
// S-33 (AC-15): styles.css zero hardcoded hex surfaces in new section & valid z-index
// ---------------------------------------------------------------------------
test("S-33 (AC-15): styles.css uses theme variables with zero hardcoded hex backgrounds in Achievements Manager section and valid z-index", () => {
  const css = fs.readFileSync(path.join(uiDir, "styles.css"), "utf8");

  const startMarker = "Achievements Manager (Eixo 1";
  const endMarker = "/* Tutorial Card */";
  const startIdx = css.indexOf(startMarker);
  const endIdx = css.indexOf(endMarker, startIdx);
  const wizardIdx = css.indexOf("First-Run Onboarding Wizard");

  assert.ok(startIdx !== -1 && endIdx !== -1, "Achievements Manager CSS section markers missing");
  assert.ok(wizardIdx !== -1 && endIdx < wizardIdx, "Achievements Manager CSS must precede Onboarding Wizard section");

  const achCss = css.slice(startIdx, endIdx);
  assert.ok(
    !achCss.match(/background(?:-color)?:\s*#[0-9a-fA-F]{3,6}\b/),
    "Achievements Manager CSS must NEVER hardcode hex surface backgrounds"
  );
  assert.ok(achCss.includes("var(--card-bg)"), "Must use var(--card-bg)");
  assert.ok(achCss.includes("var(--dialog-bg)"), "Must use var(--dialog-bg)");
  assert.ok(achCss.includes("var(--text-primary)"), "Must use var(--text-primary)");

  const confirmZMatch = achCss.match(/\.ach-confirm-modal\s*\{[^}]*z-index:\s*(\d+)\s*;/s);
  assert.ok(confirmZMatch, ".ach-confirm-modal z-index rule missing");
  assert.ok(Number(confirmZMatch[1]) > 9999, ".ach-confirm-modal z-index must exceed .fluent-dialog-overlay (9999)");
});

// ---------------------------------------------------------------------------
// S-34 (AC-01, AC-09, AC-15): app.js & achievements-manager.js syntax and integration hooks
// ---------------------------------------------------------------------------
test("S-34 (AC-01, AC-09, AC-15): app.js and achievements-manager.js parse cleanly and wire all required IPC & UI hooks", () => {
  const appJs = fs.readFileSync(path.join(uiDir, "app.js"), "utf8");
  const mgrJs = fs.readFileSync(path.join(uiDir, "achievements-manager.js"), "utf8");

  assert.doesNotThrow(() => new vm.Script(mgrJs, { filename: "achievements-manager.js" }));
  assert.doesNotThrow(() => new vm.Script(appJs, { filename: "app.js" }));

  const requiredHooks = [
    "ChronoAchievementsManager",
    "get_game_achievements_manager",
    "apply_game_achievements",
    "check_achievements_runtime_status",
    "openOfficialStatsConfirmModal",
    "modal-official-ach-confirm",
    "modal-unsaved-ach-confirm",
    "page-achievements",
    "Escape",
  ];
  for (const hook of requiredHooks) {
    assert.ok(appJs.includes(hook), `app.js missing required hook: ${hook}`);
  }
});

// ---------------------------------------------------------------------------
// S-35: Sidebar game metadata layout keeps AppID single-line and wraps badges cleanly
// ---------------------------------------------------------------------------
test("S-35: Achievements sidebar wraps badges cleanly without splitting AppID or clipping pills", () => {
  const appJs = fs.readFileSync(path.join(uiDir, "app.js"), "utf8");
  const css = fs.readFileSync(path.join(uiDir, "styles.css"), "utf8");

  const fnStart = appJs.indexOf("function renderAchievementsPageGamesList()");
  assert.ok(fnStart !== -1, "renderAchievementsPageGamesList function not found in app.js");
  const fnSnippet = appJs.slice(fnStart, fnStart + 2500);
  assert.match(
    fnSnippet,
    /<div class="ach-page-game-meta">[\s\S]*?<span class="ach-page-game-appid">AppID \$\{g\.app_id\}<\/span>[\s\S]*?<\/div>/,
    "renderAchievementsPageGamesList must render .ach-page-game-appid inside .ach-page-game-meta"
  );

  const extractRule = (selectorPattern) => {
    const m = css.match(new RegExp(`${selectorPattern}\\s*\\{([^}]*)\\}`, "s"));
    assert.ok(m, `Missing CSS rule for ${selectorPattern}`);
    return m[1];
  };

  const metaRule = extractRule("\\.ach-page-game-meta");
  assert.match(metaRule, /flex-wrap:\s*wrap\s*;/, ".ach-page-game-meta must allow wrapping");
  assert.match(metaRule, /min-width:\s*0\s*;/, ".ach-page-game-meta must set min-width: 0");

  const appidRule = extractRule("\\.ach-page-game-appid");
  assert.match(appidRule, /white-space:\s*nowrap\s*;/, ".ach-page-game-appid must stay on a single line");
  assert.match(appidRule, /flex-shrink:\s*0\s*;/, ".ach-page-game-appid must not shrink");

  const notInstalledRule = extractRule("\\.ach-badge-not-installed");
  assert.match(notInstalledRule, /white-space:\s*nowrap\s*;/, ".ach-badge-not-installed must stay single-line");
  assert.match(notInstalledRule, /flex-shrink:\s*0\s*;/, ".ach-badge-not-installed must not shrink");
  assert.match(
    notInstalledRule,
    /color:\s*var\(--text-secondary\)\s*;/,
    ".ach-badge-not-installed must use var(--text-secondary)"
  );

  const metaOriginRule = extractRule("\\.ach-page-game-meta\\s+\\.ach-badge-origin");
  assert.match(metaOriginRule, /flex-shrink:\s*0\s*;/, ".ach-page-game-meta .ach-badge-origin must not shrink");

  const rowRule = extractRule("\\.ach-page-game-row");
  assert.match(rowRule, /flex-shrink:\s*0\s*;/, ".ach-page-game-row must set flex-shrink: 0");
  assert.match(rowRule, /overflow:\s*hidden\s*;/, ".ach-page-game-row must set overflow: hidden");
});
