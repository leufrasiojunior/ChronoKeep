/**
 * ChronoKeep — Reactive Progressive Games Catalog Store
 *
 * Unified in-memory catalog indexed by composite `catalog_key` (`String(app_id)` in normal mode,
 * `"${app_id}:${account_id}"` on multi-account fallback collisions), supporting:
 * - Multi-source non-regressive merging (`local`, `local_vault`, `gdrive_cloud`, etc.)
 * - Separate local vs. cloud save metrics and explicit `cloud_only` / `synced` / `local_only` states
 * - Generation-based stale response discarding (`generationId`)
 * - Consistent 4-tab counters (`tools`, `official`, `cloud`, `all`)
 * - Prioritized enrichment queue (open modal > active tab > remaining tabs)
 */
(function (root) {
  "use strict";

  const CHRONOKEEP_SYSTEM_APP_IDS = new Set([
    0,
    7,
    760,
    228980,
    241100,
    241300,
    250820,
    1070560,
    1391110,
    1628350,
    1826330,
    2180100,
    1493710,
    1458870,
    1580130,
    1887720,
    2348520,
    2805730,
    3219800,
  ]);

  function isSystemAppId(appId) {
    const id = Number(appId);
    return !Number.isFinite(id) || !Number.isInteger(id) || id <= 0 || CHRONOKEEP_SYSTEM_APP_IDS.has(id);
  }

  function isPlaceholderName(appId, name) {
    if (typeof name !== "string") return true;
    const trimmed = name.trim();
    if (!trimmed) return true;
    return trimmed.toLowerCase() === "appid " + appId;
  }

  function isDataImageUrl(url) {
    return typeof url === "string" && url.startsWith("data:image/");
  }

  function normalizeIgnoredAppIdSet(ignoredAppIds) {
    const out = new Set();
    if (!ignoredAppIds) return out;
    if (ignoredAppIds instanceof Set) {
      for (const raw of ignoredAppIds) {
        const id = Number(raw);
        if (Number.isFinite(id) && id > 0) out.add(id);
      }
      return out;
    }
    if (Array.isArray(ignoredAppIds)) {
      for (const raw of ignoredAppIds) {
        const id = Number(raw && typeof raw === "object" ? raw.app_id : raw);
        if (Number.isFinite(id) && id > 0) out.add(id);
      }
    }
    return out;
  }

  function entryMatchesCloudAccount(entry, cloudAccountFilter) {
    if (!entry) return false;
    if (!cloudAccountFilter || cloudAccountFilter === "all") return true;
    const targetAcct = Number(cloudAccountFilter);
    if (!Number.isFinite(targetAcct) || targetAcct <= 0) return true;
    if (entry.sources && entry.sources.has("gdrive_cloud")) {
      const entryAcct = Number(entry.cloud_account_id || entry.account_id) || 0;
      return entryAcct === targetAcct;
    }
    return true;
  }

  function formatSizeFallback(bytes) {
    const n = Number(bytes) || 0;
    if (n < 1024) return n + " B";
    if (n < 1024 * 1024) return (n / 1024).toFixed(1) + " KB";
    if (n < 1024 * 1024 * 1024) return (n / (1024 * 1024)).toFixed(1) + " MB";
    return (n / (1024 * 1024 * 1024)).toFixed(2) + " GB";
  }

  function getLocalVaultOriginLabel() {
    if (root && typeof root.t === "function") {
      const translated = root.t("saves.source_vault_local");
      if (translated && translated !== "saves.source_vault_local") {
        return translated;
      }
    }
    return "Local Vault";
  }

  function compareCatalogEntries(a, b) {
    const aIsTool = a.origin === "tools";
    const bIsTool = b.origin === "tools";
    if (aIsTool !== bIsTool) return aIsTool ? -1 : 1;

    const aPlayed = Number(a.last_played_ts) || 0;
    const bPlayed = Number(b.last_played_ts) || 0;
    if (aPlayed !== bPlayed) return bPlayed - aPlayed;

    const aHasSaves = Boolean(a.has_save_hint || a.in_cloud || a.has_remote_cloud);
    const bHasSaves = Boolean(b.has_save_hint || b.in_cloud || b.has_remote_cloud);
    if (aHasSaves !== bHasSaves) return aHasSaves ? -1 : 1;

    const aSync = Number(a.last_sync_ts) || 0;
    const bSync = Number(b.last_sync_ts) || 0;
    if (aSync !== bSync) return bSync - aSync;

    const aName = (a.name || "").toLowerCase();
    const bName = (b.name || "").toLowerCase();
    if (aName < bName) return -1;
    if (aName > bName) return 1;

    if ((a.app_id || 0) !== (b.app_id || 0)) {
      return (a.app_id || 0) - (b.app_id || 0);
    }

    return (a.account_id || 0) - (b.account_id || 0);
  }

  function recomputeCloudStatus(entry) {
    const hasGdrive = entry.sources.has("gdrive_cloud");
    entry.has_remote_cloud = hasGdrive;

    if (hasGdrive) {
      entry.in_cloud = true;
      if (entry.local_file_count > 0) {
        entry.cloud_status = "synced";
      } else if (entry.origin !== "cloud" && !entry.saves_loaded) {
        entry.cloud_status = "synced";
      } else {
        entry.cloud_status = "cloud_only";
      }
    } else if (!entry.saves_loaded) {
      entry.in_cloud = false;
      entry.cloud_status = "loading";
    } else if (entry.in_cloud) {
      entry.cloud_status = "synced";
    } else {
      entry.cloud_status = entry.local_file_count > 0 ? "local_only" : "none";
    }

    // Keep legacy top-level fields synchronized from local/cloud metrics
    if (hasGdrive) {
      entry.file_count = Math.max(Number(entry.local_file_count) || 0, Number(entry.cloud_file_count) || 0);
      if ((Number(entry.cloud_total_bytes) || 0) >= (Number(entry.local_total_bytes) || 0)) {
        entry.total_bytes = Number(entry.cloud_total_bytes) || 0;
        entry.total_size_formatted = entry.cloud_total_size_formatted || formatSizeFallback(entry.total_bytes);
      } else {
        entry.total_bytes = Number(entry.local_total_bytes) || 0;
        entry.total_size_formatted = entry.local_total_size_formatted || formatSizeFallback(entry.total_bytes);
      }
      const cTs = entry.cloud_last_sync_ts != null ? Number(entry.cloud_last_sync_ts) : 0;
      const lTs = entry._local_sync_ts != null ? Number(entry._local_sync_ts) : 0;
      const maxTs = Math.max(cTs, lTs);
      entry.last_sync_ts = maxTs > 0 ? maxTs : null;
    } else {
      entry.file_count = Number(entry.local_file_count) || 0;
      entry.total_bytes = Number(entry.local_total_bytes) || 0;
      entry.total_size_formatted = entry.local_total_size_formatted || formatSizeFallback(entry.total_bytes);
      entry.last_sync_ts = entry._local_sync_ts != null ? Number(entry._local_sync_ts) : null;
    }

    if (entry.in_cloud || entry.has_remote_cloud || entry.file_count > 0) {
      entry.has_save_hint = true;
    }
  }

  function createGameCatalogStore() {
    const entriesByKey = new Map();
    let orderedKeys = [];
    let generationId = 0;
    let loadedOnce = false;

    const highPriorityQueue = [];
    const normalQueue = [];
    const queuedSet = new Set();
    const inFlightSet = new Set();
    const cycleTrackedSet = new Set();
    const cycleDoneSet = new Set();

    // Dedicated Phase 2 Cloud Inspection prioritized queue (indexed by catalog_key)
    const cloudHighPriorityQueue = [];
    const cloudNormalQueue = [];
    const cloudQueuedSet = new Set();
    const cloudInFlightSet = new Set();
    const cloudTrackedSet = new Set();
    const cloudDoneSet = new Set();

    function getCounts(options) {
      const cloudAccountFilter = (options && options.cloudAccountFilter) || "all";
      const showAllGames =
        options && options.showAllGames !== undefined ? Boolean(options.showAllGames) : true;
      const ignoredSet = normalizeIgnoredAppIdSet(options && options.ignoredAppIds);
      let tools = 0;
      let official = 0;
      let cloud = 0;
      let all = 0;
      for (const entry of entriesByKey.values()) {
        if (ignoredSet.has(entry.app_id)) {
          continue;
        }
        const hasLocal = entry.sources.has("local") || entry.sources.has("local_vault");
        const matchesCloudAcct = entryMatchesCloudAccount(entry, cloudAccountFilter);
        const matchesInstalledGate = showAllGames || Boolean(entry.is_installed);
        if (entry.origin === "tools" && matchesInstalledGate) {
          tools++;
        } else if (entry.origin === "official" && matchesInstalledGate) {
          official++;
        }
        if (entry.sources.has("gdrive_cloud") && matchesCloudAcct) {
          cloud++;
        }
        if (matchesInstalledGate && (hasLocal || matchesCloudAcct)) {
          all++;
        }
      }
      return { tools, official, cloud, all };
    }

    function getHiddenSummary(options) {
      const opts = options || {};
      const activeFilter = opts.activeFilter || "tools";
      const cloudAccountFilter = opts.cloudAccountFilter || "all";
      const showAllGames = Boolean(opts.showAllGames);
      const ignoredSet = normalizeIgnoredAppIdSet(opts.ignoredAppIds);
      const query =
        typeof opts.searchQuery === "string" ? opts.searchQuery.trim().toLowerCase() : "";

      let uninstalledCountForTab = 0;
      let ignoredCountForTab = 0;

      for (const entry of entriesByKey.values()) {
        if (query) {
          const matchesName = (entry.name || "").toLowerCase().includes(query);
          const matchesId = String(entry.app_id).includes(query);
          if (!matchesName && !matchesId) {
            continue;
          }
        }

        const hasLocal = entry.sources.has("local") || entry.sources.has("local_vault");
        const hasCloud = entry.sources.has("gdrive_cloud");
        const matchesCloudAcct = entryMatchesCloudAccount(entry, cloudAccountFilter);

        let matchesTab = false;
        if (activeFilter === "tools") {
          matchesTab = entry.origin === "tools";
        } else if (activeFilter === "official") {
          matchesTab = entry.origin === "official";
        } else if (activeFilter === "cloud") {
          matchesTab = hasCloud && matchesCloudAcct;
        } else {
          matchesTab = hasLocal || matchesCloudAcct;
        }

        if (!matchesTab) {
          continue;
        }

        if (ignoredSet.has(entry.app_id)) {
          if (activeFilter === "cloud" || showAllGames || Boolean(entry.is_installed)) {
            ignoredCountForTab++;
          }
        } else if (activeFilter !== "cloud" && !showAllGames && !entry.is_installed) {
          uninstalledCountForTab++;
        }
      }

      return {
        uninstalledCountForTab,
        ignoredCountForTab,
        totalIgnoredCount: ignoredSet.size,
      };
    }

    function rebuildOrder() {
      const all = Array.from(entriesByKey.values());
      all.sort(compareCatalogEntries);
      orderedKeys = all.map((entry) => entry.catalog_key);
    }

    function removeFromQueueArray(arr, appId) {
      const idx = arr.indexOf(appId);
      if (idx !== -1) {
        arr.splice(idx, 1);
        return true;
      }
      return false;
    }

    function hasAnyEntryForAppId(appId) {
      const id = Number(appId);
      for (const entry of entriesByKey.values()) {
        if (entry.app_id === id) return true;
      }
      return false;
    }

    function clearEnrichmentQueue() {
      highPriorityQueue.length = 0;
      normalQueue.length = 0;
      queuedSet.clear();
      inFlightSet.clear();
      cycleTrackedSet.clear();
      cycleDoneSet.clear();
    }

    function beginRefresh() {
      generationId += 1;
      clearEnrichmentQueue();
      return generationId;
    }

    function getGenerationId() {
      return generationId;
    }

    function isGenerationCurrent(genId) {
      return genId === generationId;
    }

    function hasLoadedOnce() {
      return loadedOnce;
    }

    function markLoadedOnce() {
      loadedOnce = true;
    }

    function normalizeNewEntry(raw, appId, catalogKey, source, opts) {
      const isCloudSource = source === "gdrive_cloud";
      const nameResolved = !isPlaceholderName(appId, raw.name);
      const cleanName = nameResolved
        ? raw.name.trim()
        : (typeof raw.name === "string" && raw.name.trim() ? raw.name.trim() : "AppID " + appId);

      let origin;
      if (isCloudSource && raw.origin !== "tools" && raw.origin !== "official") {
        origin = "cloud";
      } else if (raw.origin === "tools") {
        origin = "tools";
      } else if (raw.origin === "cloud") {
        origin = "cloud";
      } else {
        origin = "official";
      }

      const originLabel = raw.origin_label || (
        origin === "tools"
          ? "SteamTools"
          : (origin === "cloud" ? "Google Drive" : "Official Steam")
      );

      const acctId = Number(raw.account_id) || 0;
      const rawFileCount = Number(raw.file_count) || 0;
      const rawTotalBytes = Number(raw.total_bytes) || 0;
      const rawSizeFormatted = raw.total_size_formatted || formatSizeFallback(rawTotalBytes);
      const rawSyncTs = raw.last_sync_ts != null ? Number(raw.last_sync_ts) : null;

      const sources = new Set();
      if (source) sources.add(source);
      if (Array.isArray(raw.sources)) {
        for (const s of raw.sources) {
          if (s) sources.add(String(s));
        }
      }

      const coverUrl = raw.cover_url || ("https://cdn.cloudflare.steamstatic.com/steam/apps/" + appId + "/library_600x900.jpg");
      const heroUrl = raw.hero_url || ("https://cdn.cloudflare.steamstatic.com/steam/apps/" + appId + "/library_hero.jpg");
      const headerUrl = raw.header_url || ("https://cdn.cloudflare.steamstatic.com/steam/apps/" + appId + "/header.jpg");

      const cloudDetailsState = isCloudSource
        ? (raw.details_state || raw.cloud_details_state || "ready")
        : "idle";
      const cloudHasCachedDetails = Boolean(
        isCloudSource && (cloudDetailsState === "ready" || rawFileCount > 0 || rawSyncTs != null)
      );

      const entry = {
        catalog_key: catalogKey,
        account_id: acctId,
        app_id: appId,
        name: cleanName,
        name_resolved: nameResolved,
        origin,
        origin_label: originLabel,
        has_remote_cloud: isCloudSource,
        cloud_account_id: isCloudSource && acctId > 0 ? acctId : null,
        cloud_folder_id: isCloudSource ? (raw.folder_id || raw.cloud_folder_id || "") : "",
        cloud_details_state: cloudDetailsState,
        cloud_details_error: raw.cloud_details_error || null,
        cloud_has_cached_details: cloudHasCachedDetails,
        cloud_has_stats: isCloudSource ? Boolean(raw.has_stats || raw.cloud_has_stats) : false,
        multiple_accounts_entry: Boolean(opts && opts.multipleAccountsEntry),
        cloud_file_count: isCloudSource ? rawFileCount : 0,
        cloud_total_bytes: isCloudSource ? rawTotalBytes : 0,
        cloud_total_size_formatted: isCloudSource ? rawSizeFormatted : "0 B",
        cloud_last_sync_ts: isCloudSource ? rawSyncTs : null,
        cloud_change_number: isCloudSource ? (Number(raw.change_number) || 0) : 0,
        local_file_count: isCloudSource ? 0 : rawFileCount,
        local_total_bytes: isCloudSource ? 0 : rawTotalBytes,
        local_total_size_formatted: isCloudSource ? "0 B" : rawSizeFormatted,
        _local_sync_ts: isCloudSource ? null : rawSyncTs,
        in_cloud: isCloudSource ? true : Boolean(raw.in_cloud),
        cloud_status: raw.cloud_status || (isCloudSource ? "cloud_only" : "loading"),
        last_sync_ts: rawSyncTs,
        file_count: rawFileCount,
        total_bytes: rawTotalBytes,
        total_size_formatted: rawSizeFormatted,
        playtime_minutes: Number(raw.playtime_minutes) || 0,
        last_played_ts: Number(raw.last_played_ts) || 0,
        cover_url: coverUrl,
        hero_url: heroUrl,
        header_url: headerUrl,
        saves_loaded: isCloudSource ? true : Boolean(raw.saves_loaded),
        has_save_hint: Boolean(raw.has_save_hint || isCloudSource || raw.in_cloud || rawFileCount > 0),
        is_installed: typeof raw.is_installed === "boolean" ? raw.is_installed : false,
        original_save_exists: typeof raw.original_save_exists === "boolean" ? raw.original_save_exists : null,
        original_save_path: typeof raw.original_save_path === "string" && raw.original_save_path ? raw.original_save_path : null,
        original_save_kind: typeof raw.original_save_kind === "string" && raw.original_save_kind ? raw.original_save_kind : null,
        sources,
        enrichment_state: (isCloudSource || Boolean(raw.saves_loaded)) && nameResolved ? "ready" : "pending",
        metadata_fallback: Boolean(raw.metadata_fallback),
        hero_loaded: isDataImageUrl(heroUrl),
        cover_loaded: false,
      };

      recomputeCloudStatus(entry);
      return entry;
    }

    function mergeIntoExisting(existing, raw, appId, source, opts) {
      const isCloudSource = source === "gdrive_cloud";
      if (source) existing.sources.add(source);
      if (Array.isArray(raw.sources)) {
        for (const s of raw.sources) {
          if (s) existing.sources.add(String(s));
        }
      }

      const incomingAcct = Number(raw.account_id) || 0;
      if (isCloudSource) {
        if (incomingAcct > 0) {
          existing.cloud_account_id = incomingAcct;
          if (!existing.account_id) {
            existing.account_id = incomingAcct;
          }
        }
        if (opts && opts.multipleAccountsEntry !== undefined) {
          existing.multiple_accounts_entry = Boolean(opts.multipleAccountsEntry);
        }
      } else if (incomingAcct > 0) {
        existing.account_id = incomingAcct;
      }

      // Origin: "tools" prevails over "official", both prevail over "cloud"
      if (raw.origin === "tools") {
        existing.origin = "tools";
        if (raw.origin_label) {
          existing.origin_label = raw.origin_label;
        }
      } else if (raw.origin === "official" && existing.origin !== "tools") {
        existing.origin = "official";
        if (raw.origin_label) {
          existing.origin_label = raw.origin_label;
        }
      } else if (existing.origin !== "tools" && existing.origin !== "official" && raw.origin_label && !isCloudSource) {
        existing.origin_label = raw.origin_label;
      }

      // Name: non-regressive (never overwrite resolved name with placeholder)
      const incomingNameResolved = !isPlaceholderName(appId, raw.name);
      if (incomingNameResolved) {
        existing.name = raw.name.trim();
        existing.name_resolved = true;
      } else if (!existing.name_resolved && typeof raw.name === "string" && raw.name.trim()) {
        existing.name = raw.name.trim();
      }

      // Playtime & last played: monotonic max
      existing.playtime_minutes = Math.max(
        Number(existing.playtime_minutes) || 0,
        Number(raw.playtime_minutes) || 0
      );
      existing.last_played_ts = Math.max(
        Number(existing.last_played_ts) || 0,
        Number(raw.last_played_ts) || 0
      );

      // Installation status: authoritative from local discovery; cloud source never alters it
      if (!isCloudSource && typeof raw.is_installed === "boolean") {
        existing.is_installed = raw.is_installed;
      }

      // Original save location metadata: authoritative from local discovery/enrichment
      if (!isCloudSource) {
        if (typeof raw.original_save_exists === "boolean") {
          existing.original_save_exists = raw.original_save_exists;
        }
        if (typeof raw.original_save_path === "string" && raw.original_save_path) {
          existing.original_save_path = raw.original_save_path;
        } else if (raw.original_save_exists === false) {
          existing.original_save_path = null;
        }
        if (typeof raw.original_save_kind === "string" && raw.original_save_kind) {
          existing.original_save_kind = raw.original_save_kind;
        }
      }

      // Save hint
      existing.has_save_hint = Boolean(
        existing.has_save_hint || raw.has_save_hint || isCloudSource || raw.in_cloud || (Number(raw.file_count) > 0)
      );

      const incomingFileCount = Number(raw.file_count) || 0;
      const incomingTotalBytes = Number(raw.total_bytes) || 0;
      const incomingSizeFormatted = raw.total_size_formatted || formatSizeFallback(incomingTotalBytes);
      const incomingSyncTs = raw.last_sync_ts != null ? Number(raw.last_sync_ts) : null;

      if (isCloudSource) {
        existing.has_remote_cloud = true;
        if (raw.has_stats !== undefined || raw.cloud_has_stats !== undefined) {
          existing.cloud_has_stats = Boolean(raw.has_stats || raw.cloud_has_stats);
        }
        const incomingFolderId = raw.folder_id || raw.cloud_folder_id || "";
        if (incomingFolderId) {
          existing.cloud_folder_id = incomingFolderId;
        }
        const incomingDetailsState = raw.details_state || raw.cloud_details_state || "ready";
        if (incomingDetailsState === "pending") {
          // Non-regressive during manual refresh: keep previously cached metrics if available
          if (!existing.cloud_has_cached_details) {
            if (incomingFileCount > 0 || incomingSyncTs != null) {
              existing.cloud_file_count = incomingFileCount;
              existing.cloud_total_bytes = incomingTotalBytes;
              existing.cloud_total_size_formatted = incomingSizeFormatted;
              existing.cloud_last_sync_ts = incomingSyncTs;
              existing.cloud_change_number = Number(raw.change_number) || 0;
              existing.cloud_has_cached_details = true;
            }
          }
          existing.cloud_details_state = "pending";
          existing.cloud_details_error = null;
        } else {
          existing.cloud_file_count = incomingFileCount;
          existing.cloud_total_bytes = incomingTotalBytes;
          existing.cloud_total_size_formatted = incomingSizeFormatted;
          existing.cloud_last_sync_ts = incomingSyncTs;
          existing.cloud_change_number = Number(raw.change_number) || 0;
          existing.cloud_details_state = "ready";
          existing.cloud_details_error = null;
          existing.cloud_has_cached_details = true;
        }
      } else if (Boolean(raw.saves_loaded)) {
        existing.saves_loaded = true;
        existing.local_file_count = incomingFileCount;
        existing.local_total_bytes = incomingTotalBytes;
        existing.local_total_size_formatted = incomingSizeFormatted;
        existing._local_sync_ts = incomingSyncTs;
        if (!existing.sources.has("gdrive_cloud")) {
          existing.in_cloud = Boolean(raw.in_cloud);
        }
      }
      // If local discovery arrives with saves_loaded=false, preserve existing saves_loaded/local metrics.

      // Images: preserve local data:image/ already loaded
      if (!isDataImageUrl(existing.cover_url) && raw.cover_url) {
        existing.cover_url = raw.cover_url;
      }
      if (!isDataImageUrl(existing.header_url) && raw.header_url) {
        existing.header_url = raw.header_url;
      }
      if (!isDataImageUrl(existing.hero_url) && raw.hero_url) {
        existing.hero_url = raw.hero_url;
      }
      if (isDataImageUrl(existing.hero_url)) {
        existing.hero_loaded = true;
      }

      recomputeCloudStatus(existing);

      if (existing.saves_loaded && existing.name_resolved && existing.enrichment_state === "pending") {
        existing.enrichment_state = "ready";
      }
    }

    function upsertGames(items, options) {
      const opts = options || {};
      const source = opts.source || "local";
      const replaceSource = Boolean(opts.replaceSource);
      const reqGenId = opts.generationId;
      const multipleAccounts = Boolean(opts.multipleAccounts);

      if (reqGenId !== undefined && reqGenId !== null && reqGenId !== generationId) {
        return {
          applied: false,
          addedKeys: [],
          updatedKeys: [],
          removedKeys: [],
          addedIds: [],
          updatedIds: [],
          removedIds: [],
          cloudChangedKeys: [],
          counts: getCounts(),
        };
      }

      const list = Array.isArray(items) ? items : [];
      const isCloudSource = source === "gdrive_cloud";

      // Count distinct Steam accounts per app_id in this cloud batch
      const appAccountCounts = new Map();
      if (isCloudSource) {
        const sets = new Map();
        for (const raw of list) {
          if (!raw || typeof raw !== "object") continue;
          const appId = Number(raw.app_id);
          if (isSystemAppId(appId)) continue;
          const acctId = Number(raw.account_id) || 0;
          let set = sets.get(appId);
          if (!set) {
            set = new Set();
            sets.set(appId, set);
          }
          set.add(acctId);
        }
        for (const [appId, set] of sets.entries()) {
          appAccountCounts.set(appId, set.size);
        }
      }

      const incomingKeys = new Set();
      const addedKeySet = new Set();
      const updatedKeySet = new Set();
      const cloudChangedKeySet = new Set();
      const originChangedKeySet = new Set();

      for (const raw of list) {
        if (!raw || typeof raw !== "object") continue;
        const appId = Number(raw.app_id);
        if (isSystemAppId(appId)) continue;
        const acctId = Number(raw.account_id) || 0;

        let targetKey = String(appId);
        let isMultiEntry = false;

        if (isCloudSource) {
          const distinctForApp = appAccountCounts.get(appId) || 1;
          if (distinctForApp > 1) {
            isMultiEntry = true;
            const localSimple = entriesByKey.get(String(appId));
            if (localSimple && localSimple.account_id === acctId) {
              targetKey = String(appId);
            } else {
              targetKey = appId + ":" + acctId;
            }
          } else {
            isMultiEntry = multipleAccounts;
            const simpleEntry = entriesByKey.get(String(appId));
            const compositeKey = appId + ":" + acctId;
            if (simpleEntry) {
              const simpleHasLocal =
                simpleEntry.sources.has("local") || simpleEntry.sources.has("local_vault");
              if (
                simpleHasLocal &&
                simpleEntry.account_id > 0 &&
                acctId > 0 &&
                simpleEntry.account_id !== acctId
              ) {
                targetKey = compositeKey;
              } else {
                targetKey = String(appId);
              }
            } else if (acctId > 0 && entriesByKey.has(compositeKey)) {
              targetKey = compositeKey;
            } else {
              targetKey = String(appId);
            }
          }
        }

        incomingKeys.add(targetKey);
        const existing = entriesByKey.get(targetKey);

        if (existing) {
          const hadCloud = existing.sources.has("gdrive_cloud");
          const prevStatus = existing.cloud_status;
          const prevOrigin = existing.origin;
          mergeIntoExisting(existing, raw, appId, source, { multipleAccountsEntry: isMultiEntry });
          if (!addedKeySet.has(targetKey)) {
            updatedKeySet.add(targetKey);
          }
          if (hadCloud !== existing.sources.has("gdrive_cloud") || prevStatus !== existing.cloud_status) {
            cloudChangedKeySet.add(targetKey);
          }
          if (prevOrigin !== existing.origin) {
            originChangedKeySet.add(targetKey);
          }
        } else {
          const entry = normalizeNewEntry(raw, appId, targetKey, source, {
            multipleAccountsEntry: isMultiEntry,
          });
          entriesByKey.set(targetKey, entry);
          addedKeySet.add(targetKey);
          if (isCloudSource) {
            cloudChangedKeySet.add(targetKey);
          }
        }
      }

      const removedKeys = [];
      if (replaceSource) {
        for (const [key, entry] of Array.from(entriesByKey.entries())) {
          if (entry.sources.has(source) && !incomingKeys.has(key)) {
            const hadCloud = entry.sources.has("gdrive_cloud");
            const prevStatus = entry.cloud_status;
            entry.sources.delete(source);

            if (isCloudSource) {
              entry.has_remote_cloud = false;
              entry.cloud_account_id = null;
              entry.cloud_folder_id = "";
              entry.cloud_details_state = "idle";
              entry.cloud_details_error = null;
              entry.cloud_has_cached_details = false;
              entry.cloud_file_count = 0;
              entry.cloud_total_bytes = 0;
              entry.cloud_total_size_formatted = "0 B";
              entry.cloud_last_sync_ts = null;
              entry.cloud_change_number = 0;
              entry.multiple_accounts_entry = false;
              entry.in_cloud = false;
              cloudQueuedSet.delete(key);
              cloudInFlightSet.delete(key);
              removeFromQueueArray(cloudHighPriorityQueue, key);
              removeFromQueueArray(cloudNormalQueue, key);
            }

            if (entry.sources.size === 0) {
              entriesByKey.delete(key);
              removedKeys.push(key);
              if (hadCloud) {
                cloudChangedKeySet.add(key);
              }
              if (!hasAnyEntryForAppId(entry.app_id)) {
                queuedSet.delete(entry.app_id);
                inFlightSet.delete(entry.app_id);
                removeFromQueueArray(highPriorityQueue, entry.app_id);
                removeFromQueueArray(normalQueue, entry.app_id);
              }
            } else {
              if (source === "local") {
                entry.is_installed = false;
              }
              const prevOrigin = entry.origin;
              if (!entry.sources.has("local") && !entry.sources.has("local_vault") && entry.sources.has("gdrive_cloud") && entry.origin !== "cloud") {
                entry.origin = "cloud";
                entry.origin_label = "Google Drive";
              } else if (isCloudSource && !entry.sources.has("gdrive_cloud") && entry.origin === "cloud") {
                entry.origin = "tools";
                entry.origin_label = getLocalVaultOriginLabel();
              }
              recomputeCloudStatus(entry);
              updatedKeySet.add(key);
              if (hadCloud !== entry.sources.has("gdrive_cloud") || prevStatus !== entry.cloud_status) {
                cloudChangedKeySet.add(key);
              }
              if (prevOrigin !== entry.origin) {
                originChangedKeySet.add(key);
              }
            }
          }
        }
      }

      const addedKeys = Array.from(addedKeySet);
      const updatedKeys = Array.from(updatedKeySet);
      const cloudChangedKeys = Array.from(cloudChangedKeySet);
      const originChangedKeys = Array.from(originChangedKeySet);

      const addedIds = Array.from(new Set(addedKeys.map((k) => entriesByKey.get(k)?.app_id).filter(Boolean)));
      const updatedIds = Array.from(new Set(updatedKeys.map((k) => entriesByKey.get(k)?.app_id).filter(Boolean)));
      const removedIds = Array.from(
        new Set(removedKeys.map((k) => Number(String(k).split(":")[0])).filter((n) => Number.isFinite(n) && n > 0))
      );

      if (addedKeys.length > 0 || removedKeys.length > 0 || originChangedKeys.length > 0 || orderedKeys.length === 0) {
        rebuildOrder();
      }

      return {
        applied: true,
        addedKeys,
        updatedKeys,
        removedKeys,
        addedIds,
        updatedIds,
        removedIds,
        cloudChangedKeys,
        originChangedKeys,
        counts: getCounts(),
      };
    }

    function clearCloudSource() {
      const removedKeys = [];
      const updatedKeys = [];
      const cloudChangedKeys = [];
      const originChangedKeys = [];

      for (const [key, entry] of Array.from(entriesByKey.entries())) {
        const hadCloud = entry.sources.has("gdrive_cloud") || entry.has_remote_cloud || entry.in_cloud;
        if (!hadCloud) continue;

        entry.sources.delete("gdrive_cloud");
        entry.has_remote_cloud = false;
        entry.cloud_account_id = null;
        entry.cloud_folder_id = "";
        entry.cloud_details_state = "idle";
        entry.cloud_details_error = null;
        entry.cloud_has_cached_details = false;
        entry.cloud_file_count = 0;
        entry.cloud_total_bytes = 0;
        entry.cloud_total_size_formatted = "0 B";
        entry.cloud_last_sync_ts = null;
        entry.cloud_change_number = 0;
        entry.multiple_accounts_entry = false;
        entry.in_cloud = false;

        cloudChangedKeys.push(key);

        if (entry.sources.size === 0) {
          entriesByKey.delete(key);
          removedKeys.push(key);
          if (!hasAnyEntryForAppId(entry.app_id)) {
            queuedSet.delete(entry.app_id);
            inFlightSet.delete(entry.app_id);
            removeFromQueueArray(highPriorityQueue, entry.app_id);
            removeFromQueueArray(normalQueue, entry.app_id);
          }
        } else {
          if (entry.origin === "cloud") {
            entry.origin = "tools";
            entry.origin_label = getLocalVaultOriginLabel();
            originChangedKeys.push(key);
          }
          recomputeCloudStatus(entry);
          updatedKeys.push(key);
        }
      }

      clearCloudInspectQueue();
      rebuildOrder();

      return {
        removedKeys,
        updatedKeys,
        cloudChangedKeys,
        originChangedKeys,
        counts: getCounts(),
      };
    }

    function resolveEntryByKeyOrAppAccount(catalogKeyOrAppId, accountId) {
      if (catalogKeyOrAppId == null) return null;
      const keyStr = String(catalogKeyOrAppId);
      const direct = entriesByKey.get(keyStr);
      if (direct) return direct;

      const numId = Number(keyStr.split(":")[0]);
      const acctId = Number(accountId) || 0;
      if (Number.isFinite(numId) && numId > 0) {
        const candidates = getGamesByAppId(numId);
        if (acctId > 0) {
          const matched = candidates.find(
            (c) => c.cloud_account_id === acctId || c.account_id === acctId
          );
          if (matched) return matched;
        }
        if (candidates.length > 0) return candidates[0];
      }
      return null;
    }

    function patchCloudGameDetails(catalogKeyOrAppId, accountId, patch, options) {
      const opts = options || {};
      const entry = resolveEntryByKeyOrAppAccount(catalogKeyOrAppId, accountId);
      if (!entry || !patch || typeof patch !== "object") {
        return { applied: false, game: null, counts: getCounts() };
      }

      const status = patch.status || "ready";
      if (status === "ready") {
        const fc = Number(patch.file_count) || 0;
        const tb = Number(patch.total_bytes) || 0;
        entry.cloud_file_count = fc;
        entry.cloud_total_bytes = tb;
        entry.cloud_total_size_formatted =
          patch.total_size_formatted || formatSizeFallback(tb);
        entry.cloud_last_sync_ts =
          patch.last_sync_ts != null ? Number(patch.last_sync_ts) : null;
        entry.cloud_change_number = Number(patch.change_number) || 0;
        if (patch.folder_id) {
          entry.cloud_folder_id = String(patch.folder_id);
        }
        entry.cloud_details_state = "ready";
        entry.cloud_details_error = null;
        entry.cloud_has_cached_details = true;
        entry.saves_loaded = true;
        entry.sources.add("gdrive_cloud");
        recomputeCloudStatus(entry);
        cloudTrackedSet.add(entry.catalog_key);
        cloudDoneSet.add(entry.catalog_key);
      } else if (status === "loading") {
        entry.cloud_details_state = "loading";
        if (opts.clearError !== false) {
          entry.cloud_details_error = null;
        }
      } else if (status === "pending") {
        entry.cloud_details_state = "pending";
        entry.cloud_details_error = null;
      } else if (status === "error" || status === "auth_expired") {
        // Never overwrite cloud_file_count / cloud_total_bytes / cloud_has_cached_details or remove entry!
        entry.cloud_details_state = "error";
        entry.cloud_details_error = patch.error || status;
        cloudTrackedSet.add(entry.catalog_key);
        cloudDoneSet.add(entry.catalog_key);
      }

      return {
        applied: true,
        game: entry,
        counts: getCounts(),
      };
    }

    function clearCloudInspectQueue() {
      cloudHighPriorityQueue.length = 0;
      cloudNormalQueue.length = 0;
      cloudQueuedSet.clear();
      cloudInFlightSet.clear();
      cloudTrackedSet.clear();
      cloudDoneSet.clear();
    }

    function enqueueCloudInspect(catalogKeys, options) {
      const opts = options || {};
      const priority = opts.priority === "high" ? "high" : "normal";
      const keys = Array.isArray(catalogKeys) ? catalogKeys : [];

      if (cloudQueuedSet.size === 0 && cloudInFlightSet.size === 0) {
        cloudTrackedSet.clear();
        cloudDoneSet.clear();
      }

      for (const rawKey of keys) {
        const key = String(rawKey);
        if (!entriesByKey.has(key)) continue;
        if (cloudInFlightSet.has(key)) continue;

        cloudTrackedSet.add(key);
        cloudDoneSet.delete(key);

        if (priority === "high") {
          removeFromQueueArray(cloudNormalQueue, key);
          if (!cloudHighPriorityQueue.includes(key)) {
            cloudHighPriorityQueue.push(key);
          }
          cloudQueuedSet.add(key);
        } else if (!cloudQueuedSet.has(key)) {
          cloudNormalQueue.push(key);
          cloudQueuedSet.add(key);
        }
      }
    }

    function dequeueNextCloudInspect(options) {
      const opts = options || {};
      const activeFilter = opts.activeFilter || "tools";
      const priorityKey = opts.priorityKey != null ? String(opts.priorityKey) : null;
      const cloudAccountFilter = opts.cloudAccountFilter || "all";

      let chosen = null;

      // 1. Open detail modal priority
      if (priorityKey && cloudQueuedSet.has(priorityKey)) {
        removeFromQueueArray(cloudHighPriorityQueue, priorityKey);
        removeFromQueueArray(cloudNormalQueue, priorityKey);
        chosen = priorityKey;
      }

      // 2. High-priority queue (manual retry / explicit prioritization)
      if (chosen == null && cloudHighPriorityQueue.length > 0) {
        chosen = cloudHighPriorityQueue.shift();
      }

      // 3. First item in cloudNormalQueue matching active tab filter (and cloudAccountFilter)
      if (
        chosen == null &&
        cloudNormalQueue.length > 0 &&
        (activeFilter === "cloud" || activeFilter === "tools" || activeFilter === "official")
      ) {
        const matchIdx = cloudNormalQueue.findIndex((k) => {
          const entry = entriesByKey.get(k);
          if (!entry) return false;
          if (!entryMatchesCloudAccount(entry, cloudAccountFilter)) return false;
          if (activeFilter === "cloud") {
            return entry.sources.has("gdrive_cloud");
          }
          return entry.origin === activeFilter;
        });
        if (matchIdx !== -1) {
          chosen = cloudNormalQueue.splice(matchIdx, 1)[0];
        }
      }

      // 4. First remaining item in cloudNormalQueue matching cloudAccountFilter
      if (chosen == null && cloudNormalQueue.length > 0) {
        if (!cloudAccountFilter || cloudAccountFilter === "all") {
          chosen = cloudNormalQueue.shift();
        } else {
          const acctIdx = cloudNormalQueue.findIndex((k) => {
            const entry = entriesByKey.get(k);
            return Boolean(entry && entryMatchesCloudAccount(entry, cloudAccountFilter));
          });
          if (acctIdx !== -1) {
            chosen = cloudNormalQueue.splice(acctIdx, 1)[0];
          }
        }
      }

      if (chosen == null) return null;

      cloudQueuedSet.delete(chosen);
      cloudInFlightSet.add(chosen);
      cloudTrackedSet.add(chosen);
      return chosen;
    }

    function markCloudInspectInFlight(catalogKey, inFlight) {
      const key = String(catalogKey);
      if (inFlight) {
        cloudQueuedSet.delete(key);
        removeFromQueueArray(cloudHighPriorityQueue, key);
        removeFromQueueArray(cloudNormalQueue, key);
        cloudInFlightSet.add(key);
        cloudTrackedSet.add(key);
      } else {
        cloudInFlightSet.delete(key);
        if (cloudTrackedSet.has(key) && !cloudQueuedSet.has(key)) {
          cloudDoneSet.add(key);
        }
      }
    }

    function getCloudInspectProgress() {
      const pending = cloudQueuedSet.size;
      const inFlight = cloudInFlightSet.size;
      const total = Math.max(cloudTrackedSet.size, cloudDoneSet.size + pending + inFlight);
      const done = Math.min(cloudDoneSet.size, total);
      return { done, total, pending, inFlight };
    }

    function getPendingCloudInspectKeys(options) {
      const cloudAccountFilter = (options && options.cloudAccountFilter) || "all";
      const out = [];
      for (const key of orderedKeys) {
        const entry = entriesByKey.get(key);
        if (
          entry &&
          entry.sources.has("gdrive_cloud") &&
          entry.cloud_details_state === "pending" &&
          entryMatchesCloudAccount(entry, cloudAccountFilter)
        ) {
          out.push(key);
        }
      }
      return out;
    }

    function patchGameMedia(appId, mediaPatch) {
      const id = Number(appId);
      const matched = getGamesByAppId(id);
      if (matched.length === 0 || !mediaPatch || typeof mediaPatch !== "object") {
        return {
          applied: false,
          game: null,
          games: [],
        };
      }

      let changed = false;
      for (const entry of matched) {
        if (
          typeof mediaPatch.name === "string" &&
          !isPlaceholderName(id, mediaPatch.name)
        ) {
          const cleanName = mediaPatch.name.trim();
          if (entry.name !== cleanName || !entry.name_resolved) {
            entry.name = cleanName;
            entry.name_resolved = true;
            changed = true;
          }
        }
        if (
          typeof mediaPatch.cover_url === "string" &&
          mediaPatch.cover_url.trim() &&
          !isDataImageUrl(entry.cover_url)
        ) {
          const nextCover = mediaPatch.cover_url.trim();
          if (entry.cover_url !== nextCover) {
            entry.cover_url = nextCover;
            changed = true;
          }
        }
        if (
          typeof mediaPatch.header_url === "string" &&
          mediaPatch.header_url.trim() &&
          !isDataImageUrl(entry.header_url)
        ) {
          const nextHeader = mediaPatch.header_url.trim();
          if (entry.header_url !== nextHeader) {
            entry.header_url = nextHeader;
            changed = true;
          }
        }
        if (
          typeof mediaPatch.hero_url === "string" &&
          mediaPatch.hero_url.trim() &&
          !isDataImageUrl(entry.hero_url)
        ) {
          const nextHero = mediaPatch.hero_url.trim();
          if (entry.hero_url !== nextHero) {
            entry.hero_url = nextHero;
            changed = true;
          }
        }
      }

      return {
        applied: changed,
        game: matched[0],
        games: matched,
      };
    }

    function patchGame(appId, patch, options) {
      const opts = options || {};
      const reqGenId = opts.generationId;

      if (reqGenId !== undefined && reqGenId !== null && reqGenId !== generationId) {
        return {
          applied: false,
          game: null,
          games: [],
          originChanged: false,
          counts: getCounts(),
        };
      }

      const id = Number(appId);
      const matched = getGamesByAppId(id);
      if (matched.length === 0 || !patch || typeof patch !== "object") {
        return {
          applied: false,
          game: null,
          games: [],
          originChanged: false,
          counts: getCounts(),
        };
      }

      const patchAcct = patch.account_id != null ? Number(patch.account_id) : 0;
      const allowLocalInCloud = opts.gdriveConnected !== false;
      let originChanged = false;

      for (const entry of matched) {
        const prevOrigin = entry.origin;

        // Shared metadata applies to every entry for this app_id
        if (patch.name && !isPlaceholderName(id, patch.name)) {
          entry.name = patch.name.trim();
          entry.name_resolved = true;
        } else if (patch.name_resolved === true && !isPlaceholderName(id, entry.name)) {
          entry.name_resolved = true;
        }

        if (patch.cover_url) {
          entry.cover_url = patch.cover_url;
        }
        if (patch.header_url) {
          entry.header_url = patch.header_url;
        }
        if (patch.hero_url) {
          entry.hero_url = patch.hero_url;
          entry.hero_loaded = true;
        } else if (patch._heroRequested) {
          entry.hero_loaded = true;
        }

        // Local save stats apply only when account matches (or single entry / unspecified account)
        const accountMatches =
          matched.length === 1 ||
          patchAcct === 0 ||
          entry.account_id === patchAcct ||
          entry.cloud_account_id === patchAcct;

        if (accountMatches) {
          const incomingLocalFiles =
            patch.local_file_count != null ? patch.local_file_count : patch.file_count;
          const incomingLocalBytes =
            patch.local_total_bytes != null ? patch.local_total_bytes : patch.total_bytes;
          const incomingLocalSizeFormatted =
            patch.local_total_size_formatted || patch.total_size_formatted;

          if (incomingLocalFiles != null) {
            entry.local_file_count = Number(incomingLocalFiles) || 0;
          }
          if (incomingLocalBytes != null) {
            entry.local_total_bytes = Number(incomingLocalBytes) || 0;
            entry.local_total_size_formatted =
              incomingLocalSizeFormatted || formatSizeFallback(entry.local_total_bytes);
          } else if (incomingLocalSizeFormatted) {
            entry.local_total_size_formatted = incomingLocalSizeFormatted;
          }
          if (patch.last_sync_ts !== undefined) {
            entry._local_sync_ts = patch.last_sync_ts != null ? Number(patch.last_sync_ts) : null;
          }
          if (typeof patch.original_save_exists === "boolean") {
            entry.original_save_exists = patch.original_save_exists;
            entry.original_save_path =
              typeof patch.original_save_path === "string" && patch.original_save_path
                ? patch.original_save_path
                : null;
            entry.original_save_kind =
              typeof patch.original_save_kind === "string" && patch.original_save_kind
                ? patch.original_save_kind
                : null;
          }
          entry.saves_loaded = true;

          if (!entry.sources.has("gdrive_cloud")) {
            entry.in_cloud = allowLocalInCloud && patch.in_cloud === true;
          }
        }

        recomputeCloudStatus(entry);

        entry.metadata_fallback = Boolean(patch.metadata_fallback);
        entry.enrichment_state = patch.metadata_fallback ? "fallback" : "ready";

        if (entry.origin !== prevOrigin) {
          originChanged = true;
        }
      }

      if (cycleTrackedSet.has(id) || inFlightSet.has(id)) {
        cycleTrackedSet.add(id);
        cycleDoneSet.add(id);
      }

      return {
        applied: true,
        game: matched[0],
        games: matched,
        originChanged,
        counts: getCounts(),
      };
    }

    function applyCloudDownloadResult(keyOrAppId, accountId, downloadResult) {
      if (!downloadResult || typeof downloadResult !== "object") {
        return { applied: false, game: null, counts: getCounts() };
      }

      let entry = entriesByKey.get(String(keyOrAppId));
      const numId = Number(String(keyOrAppId).split(":")[0]);
      const acctId = Number(accountId) || 0;

      if (!entry && Number.isFinite(numId) && numId > 0) {
        const candidates = getGamesByAppId(numId);
        if (acctId > 0) {
          entry = candidates.find(
            (c) => c.account_id === acctId || c.cloud_account_id === acctId
          );
        }
        if (!entry && candidates.length > 0) {
          entry = candidates[0];
        }
      }

      if (!entry) {
        return { applied: false, game: null, counts: getCounts() };
      }

      entry.sources.add("local_vault");
      if (acctId > 0 && !entry.account_id) {
        entry.account_id = acctId;
      }

      const dlFiles = Number(downloadResult.downloaded_files) || 0;
      const dlBytes = Number(downloadResult.total_bytes) || 0;
      entry.local_file_count = Math.max(Number(entry.local_file_count) || 0, dlFiles);
      entry.local_total_bytes = Math.max(Number(entry.local_total_bytes) || 0, dlBytes);
      entry.local_total_size_formatted =
        downloadResult.total_size_formatted || formatSizeFallback(entry.local_total_bytes);

      if (Number(downloadResult.cloud_cn) > 0) {
        entry.cloud_change_number = Math.max(
          Number(entry.cloud_change_number) || 0,
          Number(downloadResult.cloud_cn)
        );
      }
      if (downloadResult.last_sync_ts != null) {
        const ts = Number(downloadResult.last_sync_ts);
        if (ts > 0) {
          entry.cloud_last_sync_ts = Math.max(Number(entry.cloud_last_sync_ts) || 0, ts);
          entry._local_sync_ts = Math.max(Number(entry._local_sync_ts) || 0, ts);
        }
      }

      entry.saves_loaded = true;
      entry.has_save_hint = true;
      entry.in_cloud = true;
      recomputeCloudStatus(entry);
      // Force synced after successful cloud download into Local Vault
      entry.cloud_status = "synced";

      return {
        applied: true,
        game: entry,
        counts: getCounts(),
      };
    }

    function getGame(keyOrAppId) {
      if (keyOrAppId == null) return undefined;
      const direct = entriesByKey.get(String(keyOrAppId));
      if (direct) return direct;

      const numeric = Number(keyOrAppId);
      if (Number.isFinite(numeric) && numeric > 0) {
        for (const entry of entriesByKey.values()) {
          if (entry.app_id === numeric) return entry;
        }
      }
      return undefined;
    }

    function getGamesByAppId(appId) {
      const id = Number(appId);
      const out = [];
      for (const key of orderedKeys) {
        const entry = entriesByKey.get(key);
        if (entry && entry.app_id === id) {
          out.push(entry);
        }
      }
      if (out.length === 0) {
        for (const entry of entriesByKey.values()) {
          if (entry.app_id === id) {
            out.push(entry);
          }
        }
      }
      return out;
    }

    function getAllGames() {
      const result = [];
      for (const key of orderedKeys) {
        const entry = entriesByKey.get(key);
        if (entry) result.push(entry);
      }
      return result;
    }

    function enqueueEnrichment(appIds, options) {
      const opts = options || {};
      const priority = opts.priority === "high" ? "high" : "normal";
      const ids = Array.isArray(appIds) ? appIds : [];

      if (queuedSet.size === 0 && inFlightSet.size === 0) {
        cycleTrackedSet.clear();
        cycleDoneSet.clear();
      }

      for (const rawId of ids) {
        const appId = Number(String(rawId).split(":")[0]);
        if (!hasAnyEntryForAppId(appId)) continue;
        if (inFlightSet.has(appId)) continue;

        cycleTrackedSet.add(appId);
        cycleDoneSet.delete(appId);

        if (priority === "high") {
          removeFromQueueArray(normalQueue, appId);
          if (!highPriorityQueue.includes(appId)) {
            highPriorityQueue.push(appId);
          }
          queuedSet.add(appId);
        } else if (!queuedSet.has(appId)) {
          normalQueue.push(appId);
          queuedSet.add(appId);
        }
      }
    }

    function dequeueNextEnrichment(options) {
      const opts = options || {};
      const activeFilter = opts.activeFilter || "tools";
      const priorityAppId = opts.priorityAppId != null ? Number(opts.priorityAppId) : null;

      let chosen = null;

      // 1. Explicit priority app (e.g., open detail modal)
      if (priorityAppId != null && queuedSet.has(priorityAppId)) {
        removeFromQueueArray(highPriorityQueue, priorityAppId);
        removeFromQueueArray(normalQueue, priorityAppId);
        chosen = priorityAppId;
      }

      // 2. High-priority queue
      if (chosen == null && highPriorityQueue.length > 0) {
        chosen = highPriorityQueue.shift();
      }

      // 3. First item in normalQueue matching activeFilter tab (including "cloud")
      if (
        chosen == null &&
        normalQueue.length > 0 &&
        (activeFilter === "tools" || activeFilter === "official" || activeFilter === "cloud")
      ) {
        const matchIdx = normalQueue.findIndex((id) => {
          const entries = getGamesByAppId(id);
          if (activeFilter === "cloud") {
            return entries.some((e) => e.sources.has("gdrive_cloud"));
          }
          return entries.some((e) => e.origin === activeFilter);
        });
        if (matchIdx !== -1) {
          chosen = normalQueue.splice(matchIdx, 1)[0];
        }
      }

      // 4. First remaining item in normalQueue
      if (chosen == null && normalQueue.length > 0) {
        chosen = normalQueue.shift();
      }

      if (chosen == null) return null;

      queuedSet.delete(chosen);
      inFlightSet.add(chosen);
      cycleTrackedSet.add(chosen);
      return chosen;
    }

    function markEnrichmentInFlight(appId, inFlight) {
      const id = Number(appId);
      if (inFlight) {
        queuedSet.delete(id);
        removeFromQueueArray(highPriorityQueue, id);
        removeFromQueueArray(normalQueue, id);
        inFlightSet.add(id);
        cycleTrackedSet.add(id);
      } else {
        inFlightSet.delete(id);
        if (cycleTrackedSet.has(id)) {
          cycleDoneSet.add(id);
        }
      }
    }

    function getPendingEnrichmentCount() {
      return queuedSet.size;
    }

    function pruneEnrichmentQueue(shouldKeepFn) {
      if (typeof shouldKeepFn !== "function") return 0;
      let removed = 0;
      for (const appId of Array.from(queuedSet)) {
        if (!shouldKeepFn(appId)) {
          removeFromQueueArray(highPriorityQueue, appId);
          removeFromQueueArray(normalQueue, appId);
          queuedSet.delete(appId);
          if (!inFlightSet.has(appId) && !cycleDoneSet.has(appId)) {
            cycleTrackedSet.delete(appId);
          }
          removed++;
        }
      }
      return removed;
    }

    function getEnrichmentProgress() {
      const pending = queuedSet.size;
      const inFlight = inFlightSet.size;
      const total = Math.max(cycleTrackedSet.size, cycleDoneSet.size + pending + inFlight);
      const done = Math.min(cycleDoneSet.size, total);
      return { done, total, pending, inFlight };
    }

    return {
      beginRefresh,
      getGenerationId,
      isGenerationCurrent,
      hasLoadedOnce,
      markLoadedOnce,
      upsertGames,
      clearCloudSource,
      patchGame,
      patchGameMedia,
      patchCloudGameDetails,
      applyCloudDownloadResult,
      getGame,
      getGamesByAppId,
      getAllGames,
      getCounts,
      getHiddenSummary,
      enqueueEnrichment,
      dequeueNextEnrichment,
      markEnrichmentInFlight,
      getPendingEnrichmentCount,
      getEnrichmentProgress,
      pruneEnrichmentQueue,
      clearEnrichmentQueue,
      enqueueCloudInspect,
      dequeueNextCloudInspect,
      markCloudInspectInFlight,
      getCloudInspectProgress,
      clearCloudInspectQueue,
      getPendingCloudInspectKeys,
    };
  }

  if (root) {
    root.CHRONOKEEP_SYSTEM_APP_IDS = CHRONOKEEP_SYSTEM_APP_IDS;
    root.isSystemAppId = isSystemAppId;
    root.createGameCatalogStore = createGameCatalogStore;
  }

  if (typeof module !== "undefined" && module.exports) {
    module.exports = {
      CHRONOKEEP_SYSTEM_APP_IDS,
      isSystemAppId,
      createGameCatalogStore,
    };
  }
})(typeof window !== "undefined" ? window : globalThis);
