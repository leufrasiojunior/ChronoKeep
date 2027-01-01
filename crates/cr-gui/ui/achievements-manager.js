/**
 * ChronoKeep — Achievements Manager Pure State Engine (UMD)
 *
 * Shared pure state machine used by both the Games detail modal (#modal-achievements)
 * and the dedicated Achievements page (#page-achievements).
 * Zero direct DOM dependencies so every UX rule is deterministically testable via `node --test`.
 */
(function (root) {
  "use strict";

  const ACH_FILTERS = Object.freeze({
    all: "all",
    unlocked: "unlocked",
    locked: "locked",
    hidden: "hidden",
    protected: "protected",
  });

  const GAME_ORIGIN_FILTERS = Object.freeze({
    all: "all",
    tools: "tools",
    official: "official",
    cloud: "cloud",
  });

  const SYSTEM_APP_IDS = Object.freeze(new Set([0, 7, 760, 241100, 241300]));

  function isSystemAppId(appId) {
    const num = Number(appId);
    if (!Number.isFinite(num) || num <= 0) return true;
    return SYSTEM_APP_IDS.has(num);
  }

  function isCloudOnlyGame(g) {
    if (!g || typeof g !== "object") return false;
    if (Boolean(g.is_installed)) return false;
    const origin = String(g.origin || "").toLowerCase();
    const cloudStatus = String(g.cloud_status || "").toLowerCase();
    return origin === "cloud" || cloudStatus === "cloud_only";
  }

  const WORKSPACE_TABS = Object.freeze({
    achievements: "achievements",
    stats: "stats",
  });

  const STAT_FILTERS = Object.freeze({
    all: "all",
    modified: "modified",
    protected: "protected",
    increment_only: "increment_only",
  });

  const STAT_TYPES = Object.freeze({
    integer: "integer",
    float: "float",
    average_rate: "average_rate",
  });

  const INT32_MIN = -2147483648;
  const INT32_MAX = 2147483647;
  const FLOAT32_MAX = 3.4028234663852886e38;

  function normalizeStatType(statType) {
    const raw = String(statType || "integer").trim().toLowerCase();
    if (raw === "float") return STAT_TYPES.float;
    if (raw === "average_rate" || raw === "avgrate") return STAT_TYPES.average_rate;
    return STAT_TYPES.integer;
  }

  /**
   * Strictly parses user input for a stat according to its type (`integer`, `float`, `average_rate`).
   * Supports both `.` and `,` as decimal separator for float/average_rate while rejecting ambiguous
   * formats (`12.5.3`, `1,2.3`, `NaN`, `Infinity`) and i32/f32 overflows.
   */
  function parseStatInputValue(rawInput, statType) {
    const str = rawInput === null || rawInput === undefined ? "" : String(rawInput).trim();
    if (!str) {
      return { ok: false, errorCode: "empty" };
    }

    const type = normalizeStatType(statType);
    if (type === STAT_TYPES.integer) {
      if (!/^[+-]?\d+$/.test(str)) {
        return { ok: false, errorCode: "invalid_integer" };
      }
      const val = Number(str);
      if (!Number.isSafeInteger(val) || val < INT32_MIN || val > INT32_MAX) {
        return { ok: false, errorCode: "overflow_int32" };
      }
      return { ok: true, value: val };
    }

    // Float or AverageRate
    const dotCount = (str.match(/\./g) || []).length;
    const commaCount = (str.match(/,/g) || []).length;
    if (dotCount > 1 || commaCount > 1 || (dotCount > 0 && commaCount > 0)) {
      return { ok: false, errorCode: "invalid_decimal" };
    }
    if (!/^[+-]?(?:\d+(?:[.,]\d*)?|[.,]\d+)$/.test(str)) {
      return { ok: false, errorCode: "invalid_decimal" };
    }

    const normalized = str.replace(",", ".");
    const val = Number(normalized);
    if (!Number.isFinite(val) || Math.abs(val) > FLOAT32_MAX) {
      return { ok: false, errorCode: "overflow_float32" };
    }
    return { ok: true, value: val };
  }

  function isStatValueEqual(statType, a, b) {
    const numA = Number(a);
    const numB = Number(b);
    if (!Number.isFinite(numA) || !Number.isFinite(numB)) return false;
    if (normalizeStatType(statType) === STAT_TYPES.integer) {
      return Math.round(numA) === Math.round(numB);
    }
    return Math.fround(numA) === Math.fround(numB) || Math.abs(numA - numB) <= 1e-6;
  }

  function formatStatNumericValue(statType, val) {
    const num = Number(val);
    if (!Number.isFinite(num)) return "0";
    if (normalizeStatType(statType) === STAT_TYPES.integer) {
      return String(Math.round(num));
    }
    if (Number.isInteger(num)) {
      return String(num);
    }
    return String(Number(num.toFixed(4)));
  }

  /**
   * Validates an edit against a stat definition (protected rules, type/overflow, numeric equivalence,
   * min/max bounds, and IncrementOnly restriction).
   */
  function validateStatEdit(statDef, rawInput, options = {}) {
    if (!statDef || typeof statDef !== "object") {
      return { ok: false, blockedReason: "not_found", errorCode: "not_found" };
    }
    const isOfficial = Boolean(options.isOfficial);
    if (isOfficial && statDef.protected) {
      return {
        ok: false,
        blockedReason: "official_protected",
        errorCode: "official_protected",
      };
    }

    const parsed = parseStatInputValue(rawInput, statDef.stat_type);
    if (!parsed.ok) {
      return { ok: false, errorCode: parsed.errorCode };
    }

    const val = parsed.value;
    const currentVal = Number(statDef.current_value);

    // Numeric equivalence to saved value neutralizes the pending edit even if initial value was out of bounds
    if (Number.isFinite(currentVal) && isStatValueEqual(statDef.stat_type, val, currentVal)) {
      return { ok: true, value: val, neutralized: true, warning: null };
    }

    if (
      statDef.min_val !== null &&
      statDef.min_val !== undefined &&
      Number.isFinite(Number(statDef.min_val)) &&
      val < Number(statDef.min_val)
    ) {
      return { ok: false, errorCode: "below_min", min: Number(statDef.min_val) };
    }

    if (
      statDef.max_val !== null &&
      statDef.max_val !== undefined &&
      Number.isFinite(Number(statDef.max_val)) &&
      val > Number(statDef.max_val)
    ) {
      return { ok: false, errorCode: "above_max", max: Number(statDef.max_val) };
    }

    if (statDef.increment_only && Number.isFinite(currentVal) && val < currentVal) {
      return { ok: false, errorCode: "increment_only_decrease", current: currentVal };
    }

    const warning =
      !isOfficial && statDef.protected ? "tools_protected_live_may_reject" : null;
    return { ok: true, value: val, neutralized: false, warning };
  }

  /**
   * Computes a clamped 0..100 progress bar view-model from an AchievementProgressDto.
   * Returns `null` if there is no valid target (`max <= 0` or `max <= min`).
   */
  function computeProgressBar(progress) {
    if (!progress || typeof progress !== "object") return null;
    const min = Number(progress.min);
    const max = Number(progress.max);
    const rawCurrent =
      progress.current_value !== undefined
        ? Number(progress.current_value)
        : Number(progress.current);

    const safeMin = Number.isFinite(min) ? min : 0;
    if (!Number.isFinite(max) || max <= 0 || max <= safeMin) {
      return null;
    }

    const current = Number.isFinite(rawCurrent) ? rawCurrent : safeMin;
    const span = max - safeMin;
    const rawPercent = ((current - safeMin) / span) * 100;
    const percent = Math.max(0, Math.min(100, Math.round(rawPercent)));

    const fmtNum = (n) => (Number.isInteger(n) ? String(n) : String(Number(n.toFixed(2))));

    return {
      current,
      min: safeMin,
      max,
      percent,
      label: `${fmtNum(current)} / ${fmtNum(max)}`,
    };
  }

  /**
   * Filters a list of catalog games for the dedicated Achievements page sidebar
   * according to origin toggle (`tools` | `official` | `cloud` | `all`), search query (name or AppID),
   * installed-only toggle (`showAllGames`, default false), optional Steam account filter
   * (`cloudAccountFilter` / `activeAccountId`), Valve system AppID exclusion,
   * and optional `hiddenAppIds` (Set or Array).
   */
  function filterCatalogGamesForAchievements(games, options = {}) {
    const list = Array.isArray(games) ? games : [];
    const rawOrigin = String(options.originFilter || "all").toLowerCase();
    const originFilter = Object.values(GAME_ORIGIN_FILTERS).includes(rawOrigin)
      ? rawOrigin
      : GAME_ORIGIN_FILTERS.all;
    const query = String(options.searchQuery || "").trim().toLowerCase();
    const showAllGames = Boolean(options.showAllGames);

    const rawCloudAcctFilter = options.cloudAccountFilter;
    const cloudAcctFilterStr =
      rawCloudAcctFilter !== undefined && rawCloudAcctFilter !== null
        ? String(rawCloudAcctFilter).trim().toLowerCase()
        : "";
    const cloudAcctFilterNum =
      cloudAcctFilterStr && cloudAcctFilterStr !== "all" ? Number(cloudAcctFilterStr) : 0;
    const activeAcctNum = Number(options.activeAccountId) || 0;

    function matchesCloudAccount(g) {
      const gameAcct = Number(g.cloud_account_id || g.account_id) || 0;
      if (Number.isFinite(cloudAcctFilterNum) && cloudAcctFilterNum > 0) {
        return gameAcct === cloudAcctFilterNum;
      }
      if (cloudAcctFilterStr !== "all" && Number.isFinite(activeAcctNum) && activeAcctNum > 0) {
        return gameAcct === activeAcctNum;
      }
      return true;
    }

    let hiddenSet = null;
    if (options.hiddenAppIds instanceof Set) {
      hiddenSet = options.hiddenAppIds;
    } else if (Array.isArray(options.hiddenAppIds)) {
      hiddenSet = new Set(options.hiddenAppIds.map((id) => Number(id)));
    }

    return list.filter((g) => {
      if (!g) return false;
      if (isSystemAppId(g.app_id)) return false;

      if (hiddenSet && hiddenSet.has(Number(g.app_id))) {
        return false;
      }

      const isInstalled = Boolean(g.is_installed);
      const isCloudOnly = isCloudOnlyGame(g);
      const isOfficial =
        !isCloudOnly &&
        (String(g.origin || "").toLowerCase() === "official" || Boolean(g.is_official));

      if (originFilter === GAME_ORIGIN_FILTERS.cloud) {
        if (!isCloudOnly || !matchesCloudAccount(g)) {
          return false;
        }
      } else if (originFilter === GAME_ORIGIN_FILTERS.official) {
        if (isCloudOnly || !isOfficial) {
          return false;
        }
        if (!showAllGames && !isInstalled) {
          return false;
        }
      } else if (originFilter === GAME_ORIGIN_FILTERS.tools) {
        if (isCloudOnly) {
          if (!showAllGames || !matchesCloudAccount(g)) {
            return false;
          }
        } else {
          if (isOfficial) return false;
          if (!showAllGames && !isInstalled) return false;
        }
      } else {
        // GAME_ORIGIN_FILTERS.all
        if (isCloudOnly) {
          if (!showAllGames || !matchesCloudAccount(g)) {
            return false;
          }
        } else if (!showAllGames && !isInstalled) {
          return false;
        }
      }

      if (query) {
        const name = String(g.name || "").toLowerCase();
        const appIdStr = String(g.app_id || "").toLowerCase();
        if (!name.includes(query) && !appIdStr.includes(query)) {
          return false;
        }
      }

      return true;
    });
  }

  /**
   * Creates an isolated Achievements Manager controller instance.
   */
  function createAchievementsManagerController() {
    let game = null;
    let isOfficial = false;
    let origin = "tools";
    let readOnly = false;
    let cloudOnly = false;
    let cloudBackupKind = null;
    let fromCache = false;
    let rateLimited = false;
    let retryAfterMs = null;
    let statsUpdatedAt = null;
    let steamRunning = false;
    let isGameRunning = false;
    let dataSource = "none";
    let schemaStatus = "idle";
    let error = null;
    let achievements = [];
    let stats = [];
    let filter = ACH_FILTERS.all;
    let searchQuery = "";
    let globalRevealHidden = false;
    let revealedSpoilers = new Set();
    let pendingChanges = new Map();
    let activeTab = WORKSPACE_TABS.achievements;
    let statFilter = STAT_FILTERS.all;
    let statSearchQuery = "";
    let pendingStatChanges = new Map();
    let statDrafts = new Map();
    let statErrors = new Map();
    let focusedStatName = null;
    let busy = false;
    let lastSaveResult = null;

    function isSpoilerMasked(ach) {
      if (!ach) return false;
      // Unlocked hidden achievements are NEVER masked (AC-03)
      if (!ach.hidden || Boolean(ach.unlocked)) return false;
      if (globalRevealHidden) return false;
      return !revealedSpoilers.has(ach.name);
    }

    function getEffectiveUnlocked(ach) {
      if (!ach) return false;
      if (pendingChanges.has(ach.name)) {
        return Boolean(pendingChanges.get(ach.name));
      }
      return Boolean(ach.unlocked);
    }

    function getPendingPayload() {
      const changes = {};
      let toUnlock = 0;
      let toLock = 0;
      for (const [apiName, desired] of pendingChanges.entries()) {
        const target = Boolean(desired);
        changes[apiName] = target;
        if (target) toUnlock += 1;
        else toLock += 1;
      }
      return {
        changes,
        toUnlock,
        toLock,
        total: pendingChanges.size,
      };
    }

    function computeCounts() {
      let unlocked = 0;
      let locked = 0;
      let hidden = 0;
      let protectedCount = 0;

      for (const ach of achievements) {
        if (ach.unlocked) unlocked += 1;
        else locked += 1;
        if (ach.hidden) hidden += 1;
        if (ach.protected) protectedCount += 1;
      }

      return {
        all: achievements.length,
        unlocked,
        locked,
        hidden,
        protected: protectedCount,
      };
    }

    function getEffectiveStatValue(statDef) {
      if (!statDef) return 0;
      if (pendingStatChanges.has(statDef.api_name)) {
        return Number(pendingStatChanges.get(statDef.api_name));
      }
      return Number(statDef.current_value);
    }

    function evaluateFillTargetEligibility(achOrName) {
      if (readOnly) {
        return { eligible: false, reason: "cloud_only_read_only" };
      }
      const ach =
        typeof achOrName === "string"
          ? achievements.find((a) => a.name === achOrName)
          : achOrName;
      if (!ach || !ach.progress || !ach.progress.stat_name) {
        return { eligible: false, reason: "no_progress" };
      }
      const pb = computeProgressBar(ach.progress);
      if (!pb) {
        return { eligible: false, reason: "no_progress" };
      }

      const statName = String(ach.progress.stat_name);
      const statDef = stats.find((s) => s.api_name === statName);
      if (!statDef) {
        return { eligible: false, reason: "not_found", statName, targetValue: pb.max };
      }

      const targetValue =
        normalizeStatType(statDef.stat_type) === STAT_TYPES.integer
          ? Math.round(pb.max)
          : pb.max;
      const effectiveCurrent = getEffectiveStatValue(statDef);

      if (isOfficial && statDef.protected) {
        return {
          eligible: false,
          reason: "official_protected",
          statName,
          targetValue,
          currentValue: effectiveCurrent,
        };
      }

      if (Number.isFinite(effectiveCurrent) && effectiveCurrent >= targetValue) {
        return {
          eligible: false,
          reason: "already_met",
          statName,
          targetValue,
          currentValue: effectiveCurrent,
        };
      }

      if (
        statDef.increment_only &&
        Number.isFinite(Number(statDef.current_value)) &&
        targetValue < Number(statDef.current_value)
      ) {
        return {
          eligible: false,
          reason: "increment_only",
          statName,
          targetValue,
          currentValue: effectiveCurrent,
        };
      }

      const minVal =
        statDef.min_val !== null && statDef.min_val !== undefined
          ? Number(statDef.min_val)
          : null;
      const maxVal =
        statDef.max_val !== null && statDef.max_val !== undefined
          ? Number(statDef.max_val)
          : null;
      if (
        (minVal !== null && Number.isFinite(minVal) && targetValue < minVal) ||
        (maxVal !== null && Number.isFinite(maxVal) && targetValue > maxVal)
      ) {
        return {
          eligible: false,
          reason: "out_of_bounds",
          statName,
          targetValue,
          currentValue: effectiveCurrent,
        };
      }

      return {
        eligible: true,
        reason: null,
        statName,
        targetValue,
        currentValue: effectiveCurrent,
        warning: !isOfficial && statDef.protected ? "tools_protected_live_may_reject" : null,
      };
    }

    function computeStatCounts() {
      let modified = 0;
      let protectedCount = 0;
      let incrementOnly = 0;

      for (const st of stats) {
        if (pendingStatChanges.has(st.api_name) || statErrors.has(st.api_name)) {
          modified += 1;
        }
        if (st.protected) protectedCount += 1;
        if (st.increment_only) incrementOnly += 1;
      }

      return {
        all: stats.length,
        modified,
        protected: protectedCount,
        increment_only: incrementOnly,
      };
    }

    function getPendingStatsPayload() {
      const changes = {};
      const items = [];
      for (const [apiName, newVal] of pendingStatChanges.entries()) {
        const st = stats.find((s) => s.api_name === apiName);
        changes[apiName] = newVal;
        items.push({
          api_name: apiName,
          display_name: (st && st.display_name) || apiName,
          stat_type: st ? normalizeStatType(st.stat_type) : STAT_TYPES.integer,
          previous_value: st ? Number(st.current_value) : 0,
          new_value: newVal,
          protected: Boolean(st && st.protected),
        });
      }
      return {
        changes,
        items,
        total: pendingStatChanges.size,
        errorCount: statErrors.size,
        hasErrors: statErrors.size > 0,
      };
    }

    function computeVisibleStats() {
      const q = statSearchQuery.trim().toLowerCase();
      const out = [];

      for (const st of stats) {
        const isModified = pendingStatChanges.has(st.api_name);
        const validationError = statErrors.get(st.api_name) || null;

        if (statFilter === STAT_FILTERS.modified && !isModified && !validationError) continue;
        if (statFilter === STAT_FILTERS.protected && !st.protected) continue;
        if (statFilter === STAT_FILTERS.increment_only && !st.increment_only) continue;

        if (q) {
          const disp = String(st.display_name || "").toLowerCase();
          const api = String(st.api_name || "").toLowerCase();
          if (!disp.includes(q) && !api.includes(q)) continue;
        }

        const normType = normalizeStatType(st.stat_type);
        out.push({
          ...st,
          statTypeNormalized: normType,
          rawValue: statDrafts.has(st.api_name)
            ? statDrafts.get(st.api_name)
            : formatStatNumericValue(normType, st.current_value),
          effectiveValue: getEffectiveStatValue(st),
          isModified,
          validationError,
          isReadOnly: Boolean(readOnly || (isOfficial && st.protected)),
          isFocused: focusedStatName === st.api_name,
        });
      }

      return out;
    }

    function computeVisibleItems() {
      const q = searchQuery.trim().toLowerCase();
      const out = [];

      for (const ach of achievements) {
        const unlocked = Boolean(ach.unlocked);
        if (filter === ACH_FILTERS.unlocked && !unlocked) continue;
        if (filter === ACH_FILTERS.locked && unlocked) continue;
        if (filter === ACH_FILTERS.hidden && !ach.hidden) continue;
        if (filter === ACH_FILTERS.protected && !ach.protected) continue;

        const masked = isSpoilerMasked(ach);

        // Anti-spoiler search (AC-04 + edge case): masked hidden achievements never match search text
        if (q) {
          if (masked) continue;
          const displayName = String(ach.display_name || "").toLowerCase();
          const desc = String(ach.description || "").toLowerCase();
          const apiName = String(ach.name || "").toLowerCase();
          if (!displayName.includes(q) && !desc.includes(q) && !apiName.includes(q)) {
            continue;
          }
        }

        const isPending = pendingChanges.has(ach.name);
        const pendingTarget = isPending ? Boolean(pendingChanges.get(ach.name)) : null;
        const effectiveUnlocked = isPending ? pendingTarget : unlocked;

        out.push({
          ...ach,
          spoilerMasked: masked,
          isPending,
          pendingTarget,
          effectiveUnlocked,
          progressBar: computeProgressBar(ach.progress),
          fillTarget: evaluateFillTargetEligibility(ach),
        });
      }

      return out;
    }

    function getState() {
      const pendingPayload = getPendingPayload();
      const statsPendingPayload = getPendingStatsPayload();
      return {
        game: game ? { ...game } : null,
        isOfficial,
        origin,
        readOnly,
        cloudOnly,
        cloudBackupKind,
        fromCache,
        rateLimited,
        retryAfterMs,
        statsUpdatedAt,
        steamRunning,
        isGameRunning,
        dataSource,
        schemaStatus,
        error,
        activeTab,
        filter,
        searchQuery,
        statFilter,
        statSearchQuery,
        focusedStatName,
        globalRevealHidden,
        revealedSpoilers: new Set(revealedSpoilers),
        pendingChanges: new Map(pendingChanges),
        counts: computeCounts(),
        statCounts: computeStatCounts(),
        pendingSummary: {
          toUnlock: pendingPayload.toUnlock,
          toLock: pendingPayload.toLock,
          total: pendingPayload.total,
        },
        statsPendingSummary: {
          total: statsPendingPayload.total,
          errorCount: statsPendingPayload.errorCount,
          hasErrors: statsPendingPayload.hasErrors,
          items: statsPendingPayload.items,
        },
        totalUnsavedCount: pendingChanges.size + pendingStatChanges.size + statErrors.size,
        achievements: achievements.map((a) => ({ ...a })),
        stats: stats.map((s) => ({ ...s })),
        visibleItems: computeVisibleItems(),
        visibleStats: computeVisibleStats(),
        busy,
        lastSaveResult: lastSaveResult ? { ...lastSaveResult } : null,
      };
    }

    function loadGame(gameMeta, payload = {}) {
      game = gameMeta ? { ...gameMeta } : null;
      cloudOnly = Boolean((payload && payload.cloud_only) || isCloudOnlyGame(gameMeta));
      readOnly = Boolean((payload && payload.read_only) || cloudOnly);
      cloudBackupKind = (payload && payload.cloud_backup_kind) || null;
      fromCache = Boolean(payload && payload.from_cache);
      rateLimited = Boolean(payload && payload.rate_limited);
      retryAfterMs =
        payload && payload.retry_after_ms != null ? Number(payload.retry_after_ms) : null;
      statsUpdatedAt =
        payload && payload.stats_updated_at != null ? Number(payload.stats_updated_at) : null;

      const fallbackOfficial =
        !cloudOnly &&
        gameMeta &&
        (String(gameMeta.origin || "").toLowerCase() === "official" ||
          Boolean(gameMeta.is_official));
      isOfficial = cloudOnly
        ? false
        : payload && payload.is_official !== undefined
          ? Boolean(payload.is_official)
          : Boolean(fallbackOfficial);
      origin =
        payload && payload.origin
          ? String(payload.origin)
          : cloudOnly
            ? "cloud"
            : isOfficial
              ? "official"
              : "tools";
      steamRunning = Boolean(payload && payload.steam_running);
      isGameRunning = Boolean(payload && payload.is_game_running);
      dataSource = (payload && payload.data_source) || "none";
      schemaStatus = (payload && payload.schema_status) || "ok";
      error = (payload && payload.error) || null;
      achievements = Array.isArray(payload && payload.achievements)
        ? payload.achievements.map((a) => ({ ...a }))
        : [];
      stats = Array.isArray(payload && payload.stats)
        ? payload.stats.map((s) => ({ ...s }))
        : [];
      filter = ACH_FILTERS.all;
      searchQuery = "";
      globalRevealHidden = false;
      revealedSpoilers = new Set();
      pendingChanges = new Map();
      activeTab =
        achievements.length === 0 && stats.length > 0
          ? WORKSPACE_TABS.stats
          : WORKSPACE_TABS.achievements;
      statFilter = STAT_FILTERS.all;
      statSearchQuery = "";
      pendingStatChanges = new Map();
      statDrafts = new Map();
      statErrors = new Map();
      focusedStatName = null;
      busy = false;
      lastSaveResult = null;
      return getState();
    }

    function setBusy(nextBusy) {
      busy = Boolean(nextBusy);
      return getState();
    }

    function setRuntimeStatus(status = {}) {
      if (status.steamRunning !== undefined) {
        steamRunning = Boolean(status.steamRunning);
      } else if (status.steam_running !== undefined) {
        steamRunning = Boolean(status.steam_running);
      }
      if (status.isGameRunning !== undefined) {
        isGameRunning = Boolean(status.isGameRunning);
      } else if (status.is_game_running !== undefined) {
        isGameRunning = Boolean(status.is_game_running);
      }
      return getState();
    }

    function toggleGlobalRevealHidden() {
      globalRevealHidden = !globalRevealHidden;
      return globalRevealHidden;
    }

    function toggleAchievementSpoiler(apiName) {
      const key = String(apiName || "");
      if (!key) return false;
      if (revealedSpoilers.has(key)) {
        revealedSpoilers.delete(key);
        return false;
      }
      revealedSpoilers.add(key);
      return true;
    }

    function setFilter(nextFilter) {
      const normalized = String(nextFilter || "all").toLowerCase();
      filter = Object.values(ACH_FILTERS).includes(normalized)
        ? normalized
        : ACH_FILTERS.all;
      return getState();
    }

    function setSearchQuery(nextQuery) {
      searchQuery = String(nextQuery || "");
      return getState();
    }

    function toggleAchievement(apiName) {
      if (readOnly) {
        return { changed: false, blockedReason: "cloud_only_read_only" };
      }
      const ach = achievements.find((a) => a.name === apiName);
      if (!ach) {
        return { changed: false, blockedReason: "not_found" };
      }

      // AC-07: Official Steam games keep server-protected achievements strictly read-only
      if (isOfficial && ach.protected) {
        return { changed: false, blockedReason: "official_protected" };
      }

      const currentDesired = getEffectiveUnlocked(ach);
      const nextDesired = !currentDesired;

      // Neutral edit removal: toggling back to original saved state removes pending entry
      if (nextDesired === Boolean(ach.unlocked)) {
        pendingChanges.delete(ach.name);
        return {
          changed: true,
          desiredUnlocked: nextDesired,
          neutralized: true,
          warning: null,
        };
      }

      pendingChanges.set(ach.name, nextDesired);
      const warning =
        !isOfficial && ach.protected ? "tools_protected_live_may_reject" : null;
      return {
        changed: true,
        desiredUnlocked: nextDesired,
        neutralized: false,
        warning,
      };
    }

    function applyBatchToVisible(targetUnlocked) {
      if (readOnly) {
        return {
          affectedCount: 0,
          skippedProtectedCount: 0,
          totalPending: 0,
          blockedReason: "cloud_only_read_only",
        };
      }
      const visible = computeVisibleItems();
      let affectedCount = 0;
      let skippedProtectedCount = 0;

      for (const item of visible) {
        // AC-07 & AC-08: Batch operations always skip server-protected achievements
        if (item.protected) {
          skippedProtectedCount += 1;
          continue;
        }

        const before = getEffectiveUnlocked(item);
        const orig = Boolean(item.unlocked);

        if (targetUnlocked === orig) {
          pendingChanges.delete(item.name);
        } else {
          pendingChanges.set(item.name, targetUnlocked);
        }

        if (before !== targetUnlocked) {
          affectedCount += 1;
        }
      }

      return {
        affectedCount,
        skippedProtectedCount,
        totalPending: pendingChanges.size,
      };
    }

    function selectAllVisible() {
      return applyBatchToVisible(true);
    }

    function deselectAllVisible() {
      return applyBatchToVisible(false);
    }

    function discardPendingChanges() {
      pendingChanges.clear();
      return getState();
    }

    function setActiveTab(tab) {
      const normalized = String(tab || "achievements").toLowerCase();
      activeTab = Object.values(WORKSPACE_TABS).includes(normalized)
        ? normalized
        : WORKSPACE_TABS.achievements;
      return getState();
    }

    function setStatFilter(nextFilter) {
      const normalized = String(nextFilter || "all").toLowerCase();
      statFilter = Object.values(STAT_FILTERS).includes(normalized)
        ? normalized
        : STAT_FILTERS.all;
      return getState();
    }

    function setStatSearchQuery(nextQuery) {
      statSearchQuery = String(nextQuery || "");
      return getState();
    }

    function setStatValue(apiName, rawInput) {
      if (readOnly) {
        return {
          ok: false,
          blockedReason: "cloud_only_read_only",
          errorCode: "cloud_only_read_only",
        };
      }
      const key = String(apiName || "");
      const statDef = stats.find((s) => s.api_name === key);
      if (!statDef) {
        return { ok: false, blockedReason: "not_found", errorCode: "not_found" };
      }
      if (isOfficial && statDef.protected) {
        return {
          ok: false,
          blockedReason: "official_protected",
          errorCode: "official_protected",
        };
      }

      const rawStr = rawInput === null || rawInput === undefined ? "" : String(rawInput);
      const validation = validateStatEdit(statDef, rawStr, { isOfficial });

      if (!validation.ok) {
        statDrafts.set(key, rawStr);
        pendingStatChanges.delete(key);
        statErrors.set(key, {
          errorCode: validation.errorCode,
          min: validation.min,
          max: validation.max,
          current: validation.current,
        });
        return {
          ok: false,
          errorCode: validation.errorCode,
          min: validation.min,
          max: validation.max,
          current: validation.current,
        };
      }

      if (validation.neutralized) {
        statDrafts.delete(key);
        pendingStatChanges.delete(key);
        statErrors.delete(key);
        return { ok: true, value: validation.value, neutralized: true, warning: null };
      }

      statDrafts.set(key, rawStr);
      pendingStatChanges.set(key, validation.value);
      statErrors.delete(key);
      return {
        ok: true,
        value: validation.value,
        neutralized: false,
        warning: validation.warning,
      };
    }

    function discardPendingStatChanges() {
      pendingStatChanges.clear();
      statDrafts.clear();
      statErrors.clear();
      return getState();
    }

    function discardAllPendingChanges() {
      pendingChanges.clear();
      pendingStatChanges.clear();
      statDrafts.clear();
      statErrors.clear();
      return getState();
    }

    function hasUnsavedAchievementChanges() {
      return pendingChanges.size > 0;
    }

    function hasUnsavedStatChanges() {
      return pendingStatChanges.size > 0 || statErrors.size > 0;
    }

    function hasUnsavedChanges() {
      return pendingChanges.size > 0 || pendingStatChanges.size > 0 || statErrors.size > 0;
    }

    function getTotalUnsavedCount() {
      return pendingChanges.size + pendingStatChanges.size + statErrors.size;
    }

    function prepareFillTargetForAchievement(achApiName) {
      const elig = evaluateFillTargetEligibility(achApiName);
      if (!elig.eligible) {
        return {
          prepared: false,
          reason: elig.reason,
          statName: elig.statName || null,
          targetValue: elig.targetValue,
        };
      }

      const res = setStatValue(elig.statName, String(elig.targetValue));
      return {
        prepared: Boolean(res && res.ok && !res.neutralized),
        reason: res && !res.ok ? res.errorCode : null,
        statName: elig.statName,
        targetValue: elig.targetValue,
        warning: res ? res.warning : null,
      };
    }

    function focusStatInStatsTab(statApiName) {
      const key = String(statApiName || "");
      if (!key) return getState();
      activeTab = WORKSPACE_TABS.stats;
      const visibleNow = computeVisibleStats();
      if (!visibleNow.some((s) => s.api_name === key)) {
        statFilter = STAT_FILTERS.all;
        statSearchQuery = "";
      }
      focusedStatName = key;
      return getState();
    }

    function clearFocusedStat() {
      focusedStatName = null;
      return getState();
    }

    function evaluateStatsSavePreconditions(options = {}) {
      const summary = getPendingStatsPayload();
      if (readOnly) {
        return {
          action: "block_cloud_only_read_only",
          reason: "cloud_only_read_only",
          summary,
        };
      }
      if (summary.hasErrors) {
        return { action: "validation_error", summary };
      }
      if (summary.total === 0) {
        return { action: "noop", summary };
      }

      const effectiveSteamRunning =
        options.steamRunning !== undefined ? Boolean(options.steamRunning) : steamRunning;
      const confirmed = Boolean(options.confirmed || options.officialConfirmed);

      if (isOfficial && !effectiveSteamRunning) {
        return { action: "block_official_offline", summary };
      }

      if (!confirmed) {
        if (isOfficial) {
          return { action: "require_official_confirm", mode: "live", summary };
        }
        return {
          action: "require_tools_confirm",
          mode: effectiveSteamRunning ? "live" : "offline",
          summary,
        };
      }

      return {
        action: effectiveSteamRunning ? "proceed_live" : "proceed_offline",
        summary,
      };
    }

    function evaluateResetPreconditions(options = {}) {
      const effectiveSteamRunning =
        options.steamRunning !== undefined ? Boolean(options.steamRunning) : steamRunning;
      const confirmed = Boolean(options.confirmed || options.officialConfirmed);
      const achievementsToo = Boolean(options.achievementsToo);

      if (readOnly) {
        return {
          action: "block_cloud_only_read_only",
          reason: "cloud_only_read_only",
          achievementsToo,
        };
      }

      if (isOfficial && !effectiveSteamRunning) {
        return { action: "block_official_offline", achievementsToo };
      }

      if (!confirmed) {
        return {
          action: "require_reset_confirm",
          mode: effectiveSteamRunning ? "live" : "offline",
          isOfficial,
          achievementsToo,
        };
      }

      return {
        action: effectiveSteamRunning ? "proceed_live" : "proceed_offline",
        achievementsToo,
      };
    }

    /**
     * Reusable save precondition evaluator (shared with Eixo 2).
     * Requires explicit confirmation for ALL games (Official and Tools) before applying.
     */
    function evaluateSavePreconditions(options = {}) {
      const summary = getPendingPayload();
      if (readOnly) {
        return {
          action: "block_cloud_only_read_only",
          reason: "cloud_only_read_only",
          summary,
        };
      }
      const hasExplicitChanges =
        options.pendingCount !== undefined
          ? Number(options.pendingCount) > 0
          : pendingChanges.size > 0;

      if (!hasExplicitChanges) {
        return { action: "noop", summary };
      }

      const effectiveSteamRunning =
        options.steamRunning !== undefined ? Boolean(options.steamRunning) : steamRunning;
      const confirmed = Boolean(options.confirmed || options.officialConfirmed);

      if (isOfficial && !effectiveSteamRunning) {
        return { action: "block_official_offline", summary };
      }

      if (!confirmed) {
        if (isOfficial) {
          return { action: "require_official_confirm", mode: "live", summary };
        }
        return {
          action: "require_tools_confirm",
          mode: effectiveSteamRunning ? "live" : "offline",
          summary,
        };
      }

      if (effectiveSteamRunning) {
        return { action: "proceed_live", summary };
      }

      return { action: "proceed_offline", summary };
    }

    function applySaveResult(result) {
      if (!result || typeof result !== "object") {
        return getState();
      }
      lastSaveResult = { ...result };

      if (result.is_game_running !== undefined) {
        isGameRunning = Boolean(result.is_game_running);
      }
      if (result.mode_used === "live") {
        steamRunning = true;
      } else if (result.mode_used === "offline") {
        steamRunning = false;
      }

      if (Array.isArray(result.updated_achievements) && result.updated_achievements.length > 0) {
        achievements = result.updated_achievements.map((a) => ({ ...a }));
      }
      if (Array.isArray(result.updated_stats) && result.updated_stats.length > 0) {
        stats = result.updated_stats.map((s) => ({ ...s }));
      }

      if (result.ok) {
        const rejectedSet = new Set(
          Array.isArray(result.rejected_achievements) ? result.rejected_achievements : []
        );
        if (rejectedSet.size === 0) {
          pendingChanges.clear();
        } else {
          // Clear confirmed pending changes, keep rejected ones only if still differing from saved state
          for (const [apiName, desired] of Array.from(pendingChanges.entries())) {
            if (!rejectedSet.has(apiName)) {
              pendingChanges.delete(apiName);
            } else {
              const saved = achievements.find((a) => a.name === apiName);
              if (saved && Boolean(saved.unlocked) === Boolean(desired)) {
                pendingChanges.delete(apiName);
              }
            }
          }
        }
      }

      busy = false;
      return getState();
    }

    function applyStatsSaveResult(result) {
      if (!result || typeof result !== "object") {
        return getState();
      }
      lastSaveResult = { ...result };

      if (result.is_game_running !== undefined) {
        isGameRunning = Boolean(result.is_game_running);
      }
      if (result.mode_used === "live") {
        steamRunning = true;
      } else if (result.mode_used === "offline") {
        steamRunning = false;
      }

      if (Array.isArray(result.updated_stats) && result.updated_stats.length > 0) {
        stats = result.updated_stats.map((s) => ({ ...s }));
      }
      if (Array.isArray(result.updated_achievements) && result.updated_achievements.length > 0) {
        achievements = result.updated_achievements.map((a) => ({ ...a }));
      }

      if (result.ok) {
        const rejectedSet = new Set(
          Array.isArray(result.rejected_stats) ? result.rejected_stats : []
        );
        if (rejectedSet.size === 0) {
          pendingStatChanges.clear();
          statDrafts.clear();
          statErrors.clear();
        } else {
          for (const [apiName, desired] of Array.from(pendingStatChanges.entries())) {
            if (!rejectedSet.has(apiName)) {
              pendingStatChanges.delete(apiName);
              statDrafts.delete(apiName);
              statErrors.delete(apiName);
            } else {
              const saved = stats.find((s) => s.api_name === apiName);
              if (saved && isStatValueEqual(saved.stat_type, saved.current_value, desired)) {
                pendingStatChanges.delete(apiName);
                statDrafts.delete(apiName);
                statErrors.delete(apiName);
              }
            }
          }
        }
      }

      busy = false;
      return getState();
    }

    function applyResetResult(result) {
      if (!result || typeof result !== "object") {
        return getState();
      }
      lastSaveResult = { ...result };

      if (result.is_game_running !== undefined) {
        isGameRunning = Boolean(result.is_game_running);
      }
      if (result.mode_used === "live") {
        steamRunning = true;
      } else if (result.mode_used === "offline") {
        steamRunning = false;
      }

      if (Array.isArray(result.updated_stats) && result.updated_stats.length > 0) {
        stats = result.updated_stats.map((s) => ({ ...s }));
      }
      if (Array.isArray(result.updated_achievements) && result.updated_achievements.length > 0) {
        achievements = result.updated_achievements.map((a) => ({ ...a }));
      }

      if (result.ok) {
        pendingChanges.clear();
        pendingStatChanges.clear();
        statDrafts.clear();
        statErrors.clear();
      }

      busy = false;
      return getState();
    }

    return {
      loadGame,
      getState,
      setBusy,
      setRuntimeStatus,
      isSpoilerMasked,
      toggleGlobalRevealHidden,
      toggleAchievementSpoiler,
      setFilter,
      setSearchQuery,
      toggleAchievement,
      selectAllVisible,
      deselectAllVisible,
      discardPendingChanges,
      hasUnsavedChanges,
      getPendingPayload,
      evaluateSavePreconditions,
      applySaveResult,
      // Eixo 2: Stats Editor, Progress Integration & ResetAllStats
      setActiveTab,
      setStatFilter,
      setStatSearchQuery,
      setStatValue,
      discardPendingStatChanges,
      discardAllPendingChanges,
      getPendingStatsPayload,
      hasUnsavedAchievementChanges,
      hasUnsavedStatChanges,
      getTotalUnsavedCount,
      evaluateFillTargetEligibility,
      prepareFillTargetForAchievement,
      focusStatInStatsTab,
      clearFocusedStat,
      evaluateStatsSavePreconditions,
      evaluateResetPreconditions,
      applyStatsSaveResult,
      applyResetResult,
    };
  }

  const api = {
    ACH_FILTERS,
    GAME_ORIGIN_FILTERS,
    WORKSPACE_TABS,
    STAT_FILTERS,
    STAT_TYPES,
    isCloudOnlyGame,
    computeProgressBar,
    filterCatalogGamesForAchievements,
    parseStatInputValue,
    validateStatEdit,
    createAchievementsManagerController,
  };

  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  } else if (root) {
    root.ChronoAchievementsManager = api;
  }
})(typeof window !== "undefined" ? window : globalThis);
