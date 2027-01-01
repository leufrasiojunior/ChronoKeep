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
  WORKSPACE_TABS,
  STAT_FILTERS,
  STAT_TYPES,
  parseStatInputValue,
  validateStatEdit,
  createAchievementsManagerController,
} = require(path.join(uiDir, "achievements-manager.js"));

function sampleStats() {
  return [
    {
      stat_id: 1,
      api_name: "STAT_KILLS",
      display_name: "Total Kills",
      stat_type: "integer",
      current_value: 25,
      min_val: 0,
      max_val: 1000,
      default_val: 0,
      increment_only: true,
      protected: false,
      permission: 0,
    },
    {
      stat_id: 2,
      api_name: "STAT_DISTANCE",
      display_name: "Distance Traveled",
      stat_type: "float",
      current_value: 10.0,
      min_val: -50.0,
      max_val: 500.5,
      default_val: 0.0,
      increment_only: false,
      protected: false,
      permission: 0,
    },
    {
      stat_id: 3,
      api_name: "STAT_SCORE_RATE",
      display_name: "Score Per Hour",
      stat_type: "average_rate",
      current_value: 42.5,
      min_val: 0.0,
      max_val: 200.0,
      default_val: 0.0,
      increment_only: false,
      protected: true,
      permission: 2,
    },
    {
      stat_id: 4,
      api_name: "STAT_BALANCE",
      display_name: "Net Balance",
      stat_type: "integer",
      current_value: -5,
      min_val: null,
      max_val: null,
      default_val: 0,
      increment_only: false,
      protected: false,
      permission: 0,
    },
  ];
}

function sampleAchievements() {
  return [
    {
      name: "ACH_KILLS_100",
      display_name: "Centurion",
      description: "Reach 100 kills",
      icon: "https://cdn/1.jpg",
      icon_gray: "https://cdn/1g.jpg",
      unlocked: false,
      unlock_time: null,
      hidden: false,
      protected: false,
      permission: 0,
      stat_id: 80,
      bit: 0,
      progress: { stat_name: "STAT_KILLS", min: 0, max: 100, current_value: 25 },
    },
    {
      name: "ACH_RATE_150",
      display_name: "Speedrunner",
      description: "Reach 150 score/hour",
      icon: "https://cdn/2.jpg",
      icon_gray: "https://cdn/2g.jpg",
      unlocked: false,
      unlock_time: null,
      hidden: false,
      protected: false,
      permission: 0,
      stat_id: 80,
      bit: 1,
      progress: { stat_name: "STAT_SCORE_RATE", min: 0, max: 150, current_value: 42.5 },
    },
    {
      name: "ACH_KILLS_10",
      display_name: "First Ten",
      description: "Reach 10 kills",
      icon: "https://cdn/3.jpg",
      icon_gray: "https://cdn/3g.jpg",
      unlocked: true,
      unlock_time: 1750000100,
      hidden: false,
      protected: false,
      permission: 0,
      stat_id: 80,
      bit: 2,
      progress: { stat_name: "STAT_KILLS", min: 0, max: 10, current_value: 25 },
    },
    {
      name: "ACH_OUT_OF_BOUNDS",
      display_name: "Impossible Goal",
      description: "Exceed max kills",
      icon: "https://cdn/4.jpg",
      icon_gray: "https://cdn/4g.jpg",
      unlocked: false,
      unlock_time: null,
      hidden: false,
      protected: false,
      permission: 0,
      stat_id: 80,
      bit: 3,
      progress: { stat_name: "STAT_KILLS", min: 0, max: 5000, current_value: 25 },
    },
    {
      name: "ACH_MISSING_STAT",
      display_name: "Ghost Stat",
      description: "Unknown stat",
      icon: "https://cdn/5.jpg",
      icon_gray: "https://cdn/5g.jpg",
      unlocked: false,
      unlock_time: null,
      hidden: false,
      protected: false,
      permission: 0,
      stat_id: 80,
      bit: 4,
      progress: { stat_name: "STAT_DOES_NOT_EXIST", min: 0, max: 20, current_value: 0 },
    },
  ];
}

// ---------------------------------------------------------------------------
// E2-S16 (AC-01): Stat metadata display and empty / stats-only game states
// ---------------------------------------------------------------------------
test("E2-S16 (AC-01): Exposes full stat metadata (Integer, Float, AverageRate, min/max, increment_only, protected) and handles empty & stats-only states", () => {
  const ctrl = createAchievementsManagerController();

  // 1. Stats-only game (0 achievements, 4 stats) defaults to stats sub-tab
  ctrl.loadGame(
    { app_id: 440200, name: "Stats Only Game", origin: "tools" },
    {
      is_official: false,
      steam_running: true,
      schema_status: "ok",
      achievements: [],
      stats: sampleStats(),
    }
  );
  let st = ctrl.getState();
  assert.equal(st.activeTab, WORKSPACE_TABS.stats);
  assert.equal(st.statCounts.all, 4);
  assert.equal(st.statCounts.protected, 1);
  assert.equal(st.statCounts.increment_only, 1);
  assert.equal(st.statCounts.modified, 0);

  const kills = st.visibleStats.find((s) => s.api_name === "STAT_KILLS");
  assert.equal(kills.display_name, "Total Kills");
  assert.equal(kills.statTypeNormalized, STAT_TYPES.integer);
  assert.equal(kills.min_val, 0);
  assert.equal(kills.max_val, 1000);
  assert.equal(kills.increment_only, true);
  assert.equal(kills.protected, false);

  const dist = st.visibleStats.find((s) => s.api_name === "STAT_DISTANCE");
  assert.equal(dist.statTypeNormalized, STAT_TYPES.float);
  assert.equal(dist.min_val, -50.0);
  assert.equal(dist.max_val, 500.5);

  const rate = st.visibleStats.find((s) => s.api_name === "STAT_SCORE_RATE");
  assert.equal(rate.statTypeNormalized, STAT_TYPES.average_rate);
  assert.equal(rate.protected, true);

  // 2. Game with achievements and empty stats
  ctrl.loadGame(
    { app_id: 232090, name: "Ach Only Game", origin: "tools" },
    {
      is_official: false,
      steam_running: true,
      schema_status: "ok",
      achievements: sampleAchievements(),
      stats: [],
    }
  );
  st = ctrl.getState();
  assert.equal(st.activeTab, WORKSPACE_TABS.achievements);
  assert.equal(st.statCounts.all, 0);
  assert.equal(st.visibleStats.length, 0);
});

// ---------------------------------------------------------------------------
// E2-S17 (AC-02): Search (friendly & API name) and quick filters preserve hidden pending edits
// ---------------------------------------------------------------------------
test("E2-S17 (AC-02): Stat search (friendly & API name) and quick filters preserve pending edits on temporarily hidden stats", () => {
  const ctrl = createAchievementsManagerController();
  ctrl.loadGame(
    { app_id: 232090, name: "KF2", origin: "tools" },
    {
      is_official: false,
      steam_running: true,
      schema_status: "ok",
      achievements: sampleAchievements(),
      stats: sampleStats(),
    }
  );

  // Edit STAT_KILLS (friendly: Total Kills) and STAT_DISTANCE
  assert.equal(ctrl.setStatValue("STAT_KILLS", "120").ok, true);
  assert.equal(ctrl.setStatValue("STAT_DISTANCE", "45,5").ok, true);

  // Filter by protected -> hides both modified stats, yet pending edits stay preserved
  ctrl.setStatFilter(STAT_FILTERS.protected);
  assert.deepEqual(
    ctrl.getState().visibleStats.map((s) => s.api_name),
    ["STAT_SCORE_RATE"]
  );
  assert.equal(ctrl.getPendingStatsPayload().total, 2);

  // Filter by increment_only
  ctrl.setStatFilter(STAT_FILTERS.increment_only);
  assert.deepEqual(
    ctrl.getState().visibleStats.map((s) => s.api_name),
    ["STAT_KILLS"]
  );

  // Filter by modified
  ctrl.setStatFilter(STAT_FILTERS.modified);
  assert.deepEqual(
    ctrl.getState().visibleStats.map((s) => s.api_name).sort(),
    ["STAT_DISTANCE", "STAT_KILLS"]
  );

  // Search by friendly name
  ctrl.setStatFilter(STAT_FILTERS.all);
  ctrl.setStatSearchQuery("traveled");
  assert.deepEqual(
    ctrl.getState().visibleStats.map((s) => s.api_name),
    ["STAT_DISTANCE"]
  );

  // Search by technical API name
  ctrl.setStatSearchQuery("STAT_SCORE_RATE");
  assert.deepEqual(
    ctrl.getState().visibleStats.map((s) => s.api_name),
    ["STAT_SCORE_RATE"]
  );

  // Pending changes remained intact across all filter/search transitions
  const payload = ctrl.getPendingStatsPayload();
  assert.equal(payload.changes.STAT_KILLS, 120);
  assert.equal(payload.changes.STAT_DISTANCE, 45.5);
});

// ---------------------------------------------------------------------------
// E2-S18 (AC-03): Exhaustive parsing & validation for Integer, Float, AverageRate, bounds, overflow, IncrementOnly
// ---------------------------------------------------------------------------
test("E2-S18 (AC-03): parseStatInputValue and validateStatEdit enforce types, comma/dot decimals, overflow, bounds, negatives, out-of-bounds unchanged, and IncrementOnly", () => {
  // Integer parsing
  assert.deepEqual(parseStatInputValue("", "integer"), { ok: false, errorCode: "empty" });
  assert.deepEqual(parseStatInputValue("12.5", "integer"), { ok: false, errorCode: "invalid_integer" });
  assert.deepEqual(parseStatInputValue("abc", "integer"), { ok: false, errorCode: "invalid_integer" });
  assert.deepEqual(parseStatInputValue("2147483648", "integer"), { ok: false, errorCode: "overflow_int32" });
  assert.deepEqual(parseStatInputValue("-2147483649", "integer"), { ok: false, errorCode: "overflow_int32" });
  assert.deepEqual(parseStatInputValue("-42", "integer"), { ok: true, value: -42 });

  // Float & AverageRate parsing (dot and comma accepted; ambiguous & NaN/Infinity rejected)
  assert.deepEqual(parseStatInputValue("12,5", "float"), { ok: true, value: 12.5 });
  assert.deepEqual(parseStatInputValue("12.5", "average_rate"), { ok: true, value: 12.5 });
  assert.deepEqual(parseStatInputValue("-7,25", "float"), { ok: true, value: -7.25 });
  assert.deepEqual(parseStatInputValue("12.5.3", "float"), { ok: false, errorCode: "invalid_decimal" });
  assert.deepEqual(parseStatInputValue("1,2.3", "average_rate"), { ok: false, errorCode: "invalid_decimal" });
  assert.deepEqual(parseStatInputValue("NaN", "float"), { ok: false, errorCode: "invalid_decimal" });
  assert.deepEqual(parseStatInputValue("Infinity", "float"), { ok: false, errorCode: "invalid_decimal" });
  assert.deepEqual(parseStatInputValue("1e39", "float"), { ok: false, errorCode: "invalid_decimal" });
  assert.deepEqual(parseStatInputValue("9".repeat(45), "float"), { ok: false, errorCode: "overflow_float32" });

  // Bounds & IncrementOnly validation
  const incStat = sampleStats()[0]; // STAT_KILLS: int, cur=25, min=0, max=1000, increment_only=true
  assert.equal(validateStatEdit(incStat, "-1", { isOfficial: false }).errorCode, "below_min");
  assert.equal(validateStatEdit(incStat, "1001", { isOfficial: false }).errorCode, "above_max");
  const decErr = validateStatEdit(incStat, "20", { isOfficial: false });
  assert.equal(decErr.ok, false);
  assert.equal(decErr.errorCode, "increment_only_decrease");
  assert.equal(decErr.current, 25);

  // Negatives allowed when min_val allows or is null and not increment_only
  const negFloatStat = sampleStats()[1]; // STAT_DISTANCE: min=-50, max=500.5
  assert.equal(validateStatEdit(negFloatStat, "-25,5", { isOfficial: false }).ok, true);
  assert.equal(validateStatEdit(negFloatStat, "-51", { isOfficial: false }).errorCode, "below_min");

  const unboundedInt = sampleStats()[3]; // STAT_BALANCE: min=null, max=null
  assert.equal(validateStatEdit(unboundedInt, "-999", { isOfficial: false }).ok, true);

  // Edge case: initial value outside min/max kept unchanged neutralizes without blocking
  const preOutOfBoundsStat = {
    api_name: "STAT_LEGACY_OOB",
    stat_type: "integer",
    current_value: 2000,
    min_val: 0,
    max_val: 1000,
    increment_only: false,
    protected: false,
  };
  const kept = validateStatEdit(preOutOfBoundsStat, "2000", { isOfficial: false });
  assert.equal(kept.ok, true);
  assert.equal(kept.neutralized, true);
  assert.equal(validateStatEdit(preOutOfBoundsStat, "1500", { isOfficial: false }).errorCode, "above_max");
  assert.equal(validateStatEdit(preOutOfBoundsStat, "500", { isOfficial: false }).ok, true);
});

// ---------------------------------------------------------------------------
// E2-S19 (AC-04): Protected stats read-only on Official games, editable with warning on Tools
// ---------------------------------------------------------------------------
test("E2-S19 (AC-04): Server-protected stats are read-only on Official Steam games and editable with warning on Tools games", () => {
  // Official Steam game
  const offCtrl = createAchievementsManagerController();
  offCtrl.loadGame(
    { app_id: 730, name: "CS2", origin: "official" },
    {
      is_official: true,
      steam_running: true,
      schema_status: "ok",
      achievements: sampleAchievements(),
      stats: sampleStats(),
    }
  );
  const offProtectedItem = offCtrl.getState().visibleStats.find((s) => s.api_name === "STAT_SCORE_RATE");
  assert.equal(offProtectedItem.isReadOnly, true);

  const offRes = offCtrl.setStatValue("STAT_SCORE_RATE", "100");
  assert.equal(offRes.ok, false);
  assert.equal(offRes.blockedReason, "official_protected");
  assert.equal(offCtrl.hasUnsavedStatChanges(), false);

  // Tools game
  const toolsCtrl = createAchievementsManagerController();
  toolsCtrl.loadGame(
    { app_id: 232090, name: "KF2", origin: "tools" },
    {
      is_official: false,
      steam_running: true,
      schema_status: "ok",
      achievements: sampleAchievements(),
      stats: sampleStats(),
    }
  );
  const toolsProtectedItem = toolsCtrl.getState().visibleStats.find((s) => s.api_name === "STAT_SCORE_RATE");
  assert.equal(toolsProtectedItem.isReadOnly, false);

  const toolsRes = toolsCtrl.setStatValue("STAT_SCORE_RATE", "100,25");
  assert.equal(toolsRes.ok, true);
  assert.equal(toolsRes.warning, "tools_protected_live_may_reject");
  assert.equal(toolsCtrl.getPendingStatsPayload().changes.STAT_SCORE_RATE, 100.25);
});

// ---------------------------------------------------------------------------
// E2-S20 (AC-05): Independent pending changes per sub-tab, numeric equivalence, unified unsaved guard
// ---------------------------------------------------------------------------
test("E2-S20 (AC-05): Achievements and Stats pending changes are independent, 10.0==10 neutralizes, and unified unsaved guard protects exit", () => {
  const ctrl = createAchievementsManagerController();
  ctrl.loadGame(
    { app_id: 232090, name: "KF2", origin: "tools" },
    {
      is_official: false,
      steam_running: true,
      schema_status: "ok",
      achievements: sampleAchievements(),
      stats: sampleStats(),
    }
  );

  // Edit 1 achievement + 1 stat
  ctrl.toggleAchievement("ACH_KILLS_100");
  ctrl.setStatValue("STAT_DISTANCE", "25.5");

  assert.equal(ctrl.hasUnsavedAchievementChanges(), true);
  assert.equal(ctrl.hasUnsavedStatChanges(), true);
  assert.equal(ctrl.hasUnsavedChanges(), true);
  assert.equal(ctrl.getTotalUnsavedCount(), 2);

  // Numeric equivalence: typing "10.0" or "10,00" on STAT_DISTANCE (saved 10.0) neutralizes stat pending
  const neut = ctrl.setStatValue("STAT_DISTANCE", "10,00");
  assert.equal(neut.ok, true);
  assert.equal(neut.neutralized, true);
  assert.equal(ctrl.hasUnsavedStatChanges(), false);
  assert.equal(ctrl.hasUnsavedAchievementChanges(), true);
  assert.equal(ctrl.getTotalUnsavedCount(), 1);

  // Edit stat again, discard ONLY stats -> achievement pending remains untouched
  ctrl.setStatValue("STAT_KILLS", "80");
  ctrl.discardPendingStatChanges();
  assert.equal(ctrl.hasUnsavedStatChanges(), false);
  assert.equal(ctrl.hasUnsavedAchievementChanges(), true);

  // Edit stat again, discard ONLY achievements -> stat pending remains untouched
  ctrl.setStatValue("STAT_KILLS", "80");
  ctrl.discardPendingChanges();
  assert.equal(ctrl.hasUnsavedAchievementChanges(), false);
  assert.equal(ctrl.hasUnsavedStatChanges(), true);
  assert.equal(ctrl.hasUnsavedChanges(), true);

  // Unified discardAllPendingChanges clears both sub-tabs (including validation errors)
  ctrl.toggleAchievement("ACH_KILLS_100");
  ctrl.setStatValue("STAT_DISTANCE", "invalid_text");
  assert.equal(ctrl.getTotalUnsavedCount(), 3);
  ctrl.discardAllPendingChanges();
  assert.equal(ctrl.hasUnsavedChanges(), false);
  assert.equal(ctrl.getTotalUnsavedCount(), 0);
});

// ---------------------------------------------------------------------------
// E2-S21 (AC-06, AC-11): Stats save preconditions & applyStatsSaveResult preserving achievement pendings
// ---------------------------------------------------------------------------
test("E2-S21 (AC-06, AC-11): evaluateStatsSavePreconditions enforces validation/confirm/offline-block and applyStatsSaveResult preserves achievement pendings", () => {
  // Official game
  const offCtrl = createAchievementsManagerController();
  offCtrl.loadGame(
    { app_id: 730, name: "CS2", origin: "official" },
    {
      is_official: true,
      steam_running: false,
      schema_status: "ok",
      achievements: sampleAchievements(),
      stats: sampleStats(),
    }
  );
  assert.equal(offCtrl.evaluateStatsSavePreconditions().action, "noop");

  // Validation error blocks save
  offCtrl.setStatValue("STAT_KILLS", "10"); // increment_only decrease from 25 -> error
  assert.equal(offCtrl.evaluateStatsSavePreconditions({ steamRunning: true }).action, "validation_error");

  // Valid edit -> blocked offline, requires confirm when online
  offCtrl.setStatValue("STAT_KILLS", "60");
  assert.equal(
    offCtrl.evaluateStatsSavePreconditions({ steamRunning: false, confirmed: false }).action,
    "block_official_offline"
  );
  const offReq = offCtrl.evaluateStatsSavePreconditions({ steamRunning: true, confirmed: false });
  assert.equal(offReq.action, "require_official_confirm");
  assert.equal(offReq.summary.items[0].previous_value, 25);
  assert.equal(offReq.summary.items[0].new_value, 60);
  assert.equal(
    offCtrl.evaluateStatsSavePreconditions({ steamRunning: true, confirmed: true }).action,
    "proceed_live"
  );

  // Tools game: confirm required in both live and offline, and saving stats keeps achievement pendings intact
  const toolsCtrl = createAchievementsManagerController();
  toolsCtrl.loadGame(
    { app_id: 232090, name: "KF2", origin: "tools" },
    {
      is_official: false,
      steam_running: false,
      schema_status: "ok",
      achievements: sampleAchievements(),
      stats: sampleStats(),
    }
  );
  toolsCtrl.toggleAchievement("ACH_KILLS_100"); // pending achievement edit!
  toolsCtrl.setStatValue("STAT_KILLS", "75");
  toolsCtrl.setStatValue("STAT_SCORE_RATE", "90");

  assert.equal(
    toolsCtrl.evaluateStatsSavePreconditions({ steamRunning: false, confirmed: false }).action,
    "require_tools_confirm"
  );
  assert.equal(
    toolsCtrl.evaluateStatsSavePreconditions({ steamRunning: false, confirmed: true }).action,
    "proceed_offline"
  );

  // LivePartialReject: STAT_KILLS accepted, STAT_SCORE_RATE rejected; achievement pending untouched!
  const updatedStats = sampleStats().map((s) =>
    s.api_name === "STAT_KILLS" ? { ...s, current_value: 75 } : s
  );
  const updatedAchs = sampleAchievements().map((a) =>
    a.name === "ACH_KILLS_100"
      ? { ...a, progress: { ...a.progress, current_value: 75 } }
      : a
  );
  toolsCtrl.applyStatsSaveResult({
    ok: true,
    outcome: "LivePartialReject",
    mode_used: "live",
    applied_count: 1,
    rejected_stats: ["STAT_SCORE_RATE"],
    updated_stats: updatedStats,
    updated_achievements: updatedAchs,
  });
  assert.equal(toolsCtrl.getPendingStatsPayload().changes.STAT_KILLS, undefined);
  assert.equal(toolsCtrl.getPendingStatsPayload().changes.STAT_SCORE_RATE, 90);
  assert.equal(toolsCtrl.hasUnsavedAchievementChanges(), true);

  // LiveRejected keeps pending stat intact
  toolsCtrl.applyStatsSaveResult({
    ok: false,
    outcome: "LiveRejected",
    mode_used: "live",
    applied_count: 0,
    rejected_stats: ["STAT_SCORE_RATE"],
  });
  assert.equal(toolsCtrl.getPendingStatsPayload().changes.STAT_SCORE_RATE, 90);

  // SavedToFile clears all stat pendings while keeping achievement pending untouched
  toolsCtrl.applyStatsSaveResult({
    ok: true,
    outcome: "SavedToFile",
    mode_used: "offline",
    applied_count: 1,
    rejected_stats: [],
    updated_stats: updatedStats.map((s) =>
      s.api_name === "STAT_SCORE_RATE" ? { ...s, current_value: 90 } : s
    ),
    updated_achievements: updatedAchs,
  });
  assert.equal(toolsCtrl.hasUnsavedStatChanges(), false);
  assert.equal(toolsCtrl.hasUnsavedAchievementChanges(), true);
});

// ---------------------------------------------------------------------------
// E2-S22 (AC-07, AC-08): Progress bar integration (Fill target, blocking rules, focusStatInStatsTab, progress update)
// ---------------------------------------------------------------------------
test("E2-S22 (AC-07, AC-08): Fill target prepares stat without toggling achievement, enforces blocking rules, focusStatInStatsTab clears hiding filter/search, and save updates progress bar", () => {
  // 1. Official game blocks fill target on protected stat (ACH_RATE_150 -> STAT_SCORE_RATE)
  const offCtrl = createAchievementsManagerController();
  offCtrl.loadGame(
    { app_id: 730, name: "CS2", origin: "official" },
    {
      is_official: true,
      steam_running: true,
      schema_status: "ok",
      achievements: sampleAchievements(),
      stats: sampleStats(),
    }
  );
  assert.equal(
    offCtrl.evaluateFillTargetEligibility("ACH_RATE_150").reason,
    "official_protected"
  );
  assert.equal(offCtrl.prepareFillTargetForAchievement("ACH_RATE_150").prepared, false);

  // 2. Tools game: eligible, already_met, out_of_bounds, not_found, increment_only
  const ctrl = createAchievementsManagerController();
  ctrl.loadGame(
    { app_id: 232090, name: "KF2", origin: "tools" },
    {
      is_official: false,
      steam_running: true,
      schema_status: "ok",
      achievements: sampleAchievements(),
      stats: sampleStats(),
    }
  );

  assert.equal(ctrl.evaluateFillTargetEligibility("ACH_KILLS_10").reason, "already_met");
  assert.equal(ctrl.evaluateFillTargetEligibility("ACH_OUT_OF_BOUNDS").reason, "out_of_bounds");
  assert.equal(ctrl.evaluateFillTargetEligibility("ACH_MISSING_STAT").reason, "not_found");

  // Eligible fill target on ACH_KILLS_100 (STAT_KILLS 25 -> 100)
  const prep = ctrl.prepareFillTargetForAchievement("ACH_KILLS_100");
  assert.equal(prep.prepared, true);
  assert.equal(prep.statName, "STAT_KILLS");
  assert.equal(prep.targetValue, 100);
  assert.equal(ctrl.getPendingStatsPayload().changes.STAT_KILLS, 100);
  // Achievement checkbox MUST NOT be toggled automatically!
  assert.equal(ctrl.hasUnsavedAchievementChanges(), false);
  // Now already_met because pending value is 100 >= 100
  assert.equal(ctrl.evaluateFillTargetEligibility("ACH_KILLS_100").reason, "already_met");

  // Navigating to STAT_KILLS when Stats tab has a hiding filter/search clears both and highlights stat
  ctrl.setStatFilter(STAT_FILTERS.protected);
  ctrl.setStatSearchQuery("nonexistent_query");
  const focusedState = ctrl.focusStatInStatsTab("STAT_KILLS");
  assert.equal(focusedState.activeTab, WORKSPACE_TABS.stats);
  assert.equal(focusedState.statFilter, STAT_FILTERS.all);
  assert.equal(focusedState.statSearchQuery, "");
  assert.equal(focusedState.focusedStatName, "STAT_KILLS");
  assert.equal(
    focusedState.visibleStats.find((s) => s.api_name === "STAT_KILLS").isFocused,
    true
  );

  // Applying stats updates achievement progressBar immediately
  ctrl.applyStatsSaveResult({
    ok: true,
    outcome: "SavedLive",
    mode_used: "live",
    applied_count: 1,
    rejected_stats: [],
    updated_stats: sampleStats().map((s) =>
      s.api_name === "STAT_KILLS" ? { ...s, current_value: 100 } : s
    ),
    updated_achievements: sampleAchievements().map((a) =>
      a.name === "ACH_KILLS_100"
        ? { ...a, progress: { stat_name: "STAT_KILLS", min: 0, max: 100, current_value: 100 } }
        : a
    ),
  });
  const achAfter = ctrl.getState().visibleItems.find((a) => a.name === "ACH_KILLS_100");
  assert.equal(achAfter.progressBar.current, 100);
  assert.equal(achAfter.progressBar.percent, 100);
});

// ---------------------------------------------------------------------------
// E2-S23 (AC-09, AC-10, AC-11): ResetAllStats preconditions & post-result reconciliation
// ---------------------------------------------------------------------------
test("E2-S23 (AC-09, AC-10, AC-11): evaluateResetPreconditions and applyResetResult handle Official/Tools, Live/Offline, and stats-only vs with-achievements", () => {
  // Official game preconditions
  const offCtrl = createAchievementsManagerController();
  offCtrl.loadGame(
    { app_id: 730, name: "CS2", origin: "official" },
    {
      is_official: true,
      steam_running: false,
      schema_status: "ok",
      achievements: sampleAchievements(),
      stats: sampleStats(),
    }
  );
  assert.equal(
    offCtrl.evaluateResetPreconditions({ steamRunning: false, confirmed: false }).action,
    "block_official_offline"
  );
  assert.equal(
    offCtrl.evaluateResetPreconditions({ steamRunning: true, confirmed: false }).action,
    "require_reset_confirm"
  );
  assert.equal(
    offCtrl.evaluateResetPreconditions({ steamRunning: true, confirmed: true, achievementsToo: false }).action,
    "proceed_live"
  );

  // Tools game: Offline & Live reset, clearing all pending changes across BOTH sub-tabs
  const toolsCtrl = createAchievementsManagerController();
  toolsCtrl.loadGame(
    { app_id: 232090, name: "KF2", origin: "tools" },
    {
      is_official: false,
      steam_running: false,
      schema_status: "ok",
      achievements: sampleAchievements(),
      stats: sampleStats(),
    }
  );
  assert.equal(
    toolsCtrl.evaluateResetPreconditions({ steamRunning: false, confirmed: true }).action,
    "proceed_offline"
  );

  // Create pending changes in BOTH sub-tabs before ResetAllStats
  toolsCtrl.toggleAchievement("ACH_KILLS_100");
  toolsCtrl.setStatValue("STAT_KILLS", "200");
  assert.equal(toolsCtrl.getTotalUnsavedCount(), 2);

  // 1. Reset stats only (achievements_too = false): stats return to default, ACH_KILLS_10 stays unlocked, all pendings cleared
  const resetStatsOnly = sampleStats().map((s) => ({ ...s, current_value: s.default_val }));
  toolsCtrl.applyResetResult({
    ok: true,
    outcome: "SavedToFile",
    mode_used: "offline",
    updated_stats: resetStatsOnly,
    updated_achievements: sampleAchievements(),
  });
  assert.equal(toolsCtrl.hasUnsavedChanges(), false);
  assert.equal(toolsCtrl.getState().stats.find((s) => s.api_name === "STAT_KILLS").current_value, 0);
  assert.equal(toolsCtrl.getState().achievements.find((a) => a.name === "ACH_KILLS_10").unlocked, true);

  // 2. Reset with achievements (achievements_too = true): all achievements locked and pendings cleared
  toolsCtrl.toggleAchievement("ACH_KILLS_100");
  toolsCtrl.setStatValue("STAT_DISTANCE", "50");
  toolsCtrl.applyResetResult({
    ok: true,
    outcome: "SavedLive",
    mode_used: "live",
    updated_stats: resetStatsOnly,
    updated_achievements: sampleAchievements().map((a) => ({
      ...a,
      unlocked: false,
      unlock_time: null,
    })),
  });
  assert.equal(toolsCtrl.hasUnsavedChanges(), false);
  assert.equal(toolsCtrl.getState().achievements.every((a) => !a.unlocked), true);
});

// ---------------------------------------------------------------------------
// E2-S24 (AC-01, AC-05, AC-06, AC-07, AC-09, AC-13): DOM contracts & app.js hooks
// ---------------------------------------------------------------------------
test("E2-S24 (AC-01, AC-05, AC-06, AC-07, AC-09, AC-13): index.html defines #modal-reset-all-stats safely and app.js wires all Eixo 2 IPC & UI hooks cleanly", () => {
  const html = fs.readFileSync(path.join(uiDir, "index.html"), "utf8");
  const appJs = fs.readFileSync(path.join(uiDir, "app.js"), "utf8");
  const mgrJs = fs.readFileSync(path.join(uiDir, "achievements-manager.js"), "utf8");

  // Syntax check
  assert.doesNotThrow(() => new vm.Script(mgrJs, { filename: "achievements-manager.js" }));
  assert.doesNotThrow(() => new vm.Script(appJs, { filename: "app.js" }));

  // Modal ordering & safe defaults in index.html
  const unsavedIdx = html.indexOf('id="modal-unsaved-ach-confirm"');
  const resetModalIdx = html.indexOf('id="modal-reset-all-stats"');
  assert.ok(unsavedIdx !== -1 && resetModalIdx !== -1, "Required modals must exist in index.html");
  assert.ok(resetModalIdx > unsavedIdx, "#modal-reset-all-stats must appear after #modal-unsaved-ach-confirm");

  const resetSection = html.slice(resetModalIdx, html.indexOf("<!-- CONTEXT MENU", resetModalIdx));
  assert.ok(resetSection.includes('id="reset-stats-modal-title"'));
  assert.ok(resetSection.includes('id="reset-stats-game-name"'));
  assert.ok(resetSection.includes('id="reset-stats-warnings-box"'));
  assert.ok(resetSection.includes('id="chk-reset-achievements-too"'));
  assert.ok(resetSection.includes('id="chk-reset-acknowledge"'));
  assert.ok(resetSection.includes('id="btn-reset-stats-cancel"'));
  assert.ok(resetSection.includes('id="btn-reset-stats-confirm"'));
  assert.ok(resetSection.includes('id="btn-close-reset-stats-modal"'));

  // Checkboxes unchecked by default & destructive confirm button disabled by default
  const chkAchTag = resetSection.match(/<input[^>]*id="chk-reset-achievements-too"[^>]*>/i)?.[0] || "";
  const chkAckTag = resetSection.match(/<input[^>]*id="chk-reset-acknowledge"[^>]*>/i)?.[0] || "";
  const confirmBtnTag = resetSection.match(/<button[^>]*id="btn-reset-stats-confirm"[^>]*>/i)?.[0] || "";
  assert.ok(!/\bchecked\b/i.test(chkAchTag), "#chk-reset-achievements-too must be unchecked by default");
  assert.ok(!/\bchecked\b/i.test(chkAckTag), "#chk-reset-acknowledge must be unchecked by default");
  assert.ok(/\bdisabled\b/i.test(confirmBtnTag), "#btn-reset-stats-confirm must be disabled by default");

  // Required hooks in app.js
  const requiredHooks = [
    "apply_game_stats",
    "reset_game_stats",
    "openResetAllStatsModal",
    "closeResetAllStatsModal",
    "executeApplyStats",
    "executeResetAllStats",
    "summaryLines",
    "modal-reset-all-stats",
    "Escape",
  ];
  for (const hook of requiredHooks) {
    assert.ok(appJs.includes(hook), `app.js missing Eixo 2 hook: ${hook}`);
  }
});

// ---------------------------------------------------------------------------
// E2-S25 (AC-09, AC-13): 100% i18n parity & placeholder consistency for all Eixo 2 keys
// ---------------------------------------------------------------------------
test("E2-S25 (AC-09, AC-13): i18n.js has 100% key and placeholder parity between en-US and pt-BR for all Eixo 2 stats & reset keys", () => {
  const i18nSrc = fs.readFileSync(path.join(uiDir, "i18n.js"), "utf8");
  const sandbox = { window: {}, globalThis: {} };
  vm.runInNewContext(i18nSrc, sandbox);
  const en = sandbox.window.ChronoI18n.LOCALES["en-US"];
  const pt = sandbox.window.ChronoI18n.LOCALES["pt-BR"];

  const requiredKeys = [
    "achievements.workspace_tab_achievements",
    "achievements.workspace_tab_stats",
    "achievements.btn_reset_all_stats",
    "achievements.unsaved_desc_both",
    "stats.search_placeholder",
    "stats.tab_all",
    "stats.tab_modified",
    "stats.tab_protected",
    "stats.tab_increment_only",
    "stats.type_integer",
    "stats.type_float",
    "stats.type_average_rate",
    "stats.badge_increment_only",
    "stats.badge_protected",
    "stats.badge_modified",
    "stats.current_value_label",
    "stats.bounds_min_max",
    "stats.bounds_min_only",
    "stats.bounds_max_only",
    "stats.api_name_label",
    "stats.empty_title",
    "stats.empty_desc",
    "stats.no_matching_filter",
    "stats.pending_summary",
    "stats.pending_summary_with_errors",
    "stats.pending_none",
    "stats.btn_apply_changes",
    "stats.btn_discard_changes",
    "stats.applying_changes",
    "stats.protected_tooltip_official",
    "stats.protected_tooltip_tools",
    "stats.protected_tools_inline_warning",
    "stats.protected_tools_warning_toast",
    "stats.err_empty",
    "stats.err_invalid_integer",
    "stats.err_invalid_decimal",
    "stats.err_overflow_int32",
    "stats.err_overflow_float32",
    "stats.err_below_min",
    "stats.err_above_max",
    "stats.err_increment_only_decrease",
    "stats.err_official_protected",
    "stats.btn_fill_target",
    "stats.btn_view_stat",
    "stats.fill_target_prepared_toast",
    "stats.fill_target_disabled_official_protected",
    "stats.fill_target_disabled_already_met",
    "stats.fill_target_disabled_increment_only",
    "stats.fill_target_disabled_out_of_bounds",
    "stats.fill_target_disabled_not_found",
    "stats.confirm_title_official",
    "stats.confirm_title_tools",
    "stats.confirm_desc_official",
    "stats.confirm_desc_tools_live",
    "stats.confirm_desc_tools_offline",
    "stats.confirm_warning_official",
    "stats.confirm_warning_tools_live",
    "stats.confirm_warning_tools_offline",
    "stats.confirm_summary_header",
    "stats.confirm_change_line",
    "stats.confirm_btn_official",
    "stats.confirm_btn_tools",
    "stats.result_saved_live",
    "stats.result_saved_offline",
    "stats.result_partial_reject",
    "stats.result_live_rejected",
    "reset_stats.modal_title",
    "reset_stats.desc_game",
    "reset_stats.warning_irreversible",
    "reset_stats.warning_public_profile",
    "reset_stats.warning_official_profile",
    "reset_stats.warning_offline_tools",
    "reset_stats.warning_unsaved_discard",
    "reset_stats.warning_game_running",
    "reset_stats.chk_achievements_too",
    "reset_stats.chk_achievements_too_hint",
    "reset_stats.chk_acknowledge",
    "reset_stats.btn_confirm",
    "reset_stats.resetting",
    "reset_stats.result_live_stats_only",
    "reset_stats.result_live_with_achs",
    "reset_stats.result_offline_stats_only",
    "reset_stats.result_offline_with_achs",
    "reset_stats.result_rejected",
    "reset_stats.official_offline_blocked",
  ];

  const extractPlaceholders = (s) =>
    Array.from(String(s).matchAll(/\{([a-zA-Z0-9_]+)\}/g))
      .map((m) => m[1])
      .sort();

  for (const key of requiredKeys) {
    assert.ok(typeof en[key] === "string" && en[key].trim().length > 0, `Missing en-US key: ${key}`);
    assert.ok(typeof pt[key] === "string" && pt[key].trim().length > 0, `Missing pt-BR key: ${key}`);
    assert.deepEqual(
      extractPlaceholders(en[key]),
      extractPlaceholders(pt[key]),
      `Placeholder mismatch for key: ${key}`
    );
  }
  assert.deepEqual(Object.keys(en).sort(), Object.keys(pt).sort());
});

// ---------------------------------------------------------------------------
// E2-S26 (AC-13): CSS theme-safe rules inside Achievements Manager section & long-name wrapping
// ---------------------------------------------------------------------------
test("E2-S26 (AC-13): styles.css places Eixo 2 rules inside Achievements Manager section with zero hardcoded hex backgrounds, long-name wrapping, and light theme overrides", () => {
  const css = fs.readFileSync(path.join(uiDir, "styles.css"), "utf8");

  const startIdx = css.indexOf("Achievements Manager (Eixo 1");
  const endIdx = css.indexOf("/* Tutorial Card */", startIdx);
  const wizardIdx = css.indexOf("First-Run Onboarding Wizard");

  assert.ok(startIdx !== -1 && endIdx !== -1 && wizardIdx !== -1 && endIdx < wizardIdx);

  const achCss = css.slice(startIdx, endIdx);
  assert.ok(
    !achCss.match(/background(?:-color)?:\s*#[0-9a-fA-F]{3,6}\b/),
    "Achievements/Stats CSS must NEVER hardcode hex backgrounds"
  );

  const requiredSelectors = [
    ".ach-workspace-subtabs",
    ".ach-subtab-btn",
    ".ach-subtab-pending-dot",
    ".ach-progress-actions",
    ".ach-progress-action-btn",
    ".stats-items-list",
    ".stat-item-card",
    ".stat-item-api",
    ".stat-value-input",
    ".stat-inline-error",
    ".stat-inline-warning",
    ".ach-confirm-summary-list",
    ".reset-stats-checkbox-card",
    ".reset-stats-ack-card",
    ".btn-reset-stats-trigger",
    ".btn-danger",
  ];
  for (const sel of requiredSelectors) {
    assert.ok(achCss.includes(sel), `styles.css missing Eixo 2 selector: ${sel}`);
  }

  assert.ok(
    achCss.includes("overflow-wrap: anywhere") && achCss.includes("word-break: break-word"),
    "Long stat names / API names must wrap safely without breaking layout"
  );
  assert.ok(
    achCss.includes('[data-theme="light"] .stat-item-card.is-modified'),
    "Light theme override for modified stat card missing"
  );
});
