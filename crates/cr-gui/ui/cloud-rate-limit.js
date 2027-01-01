/**
 * Pure, testable controller for Google Drive global rate-limit state,
 * countdown formatting, banner model building, and UI control gating.
 *
 * Exposed on `window.ChronoCloudRateLimit` / `globalThis.ChronoCloudRateLimit`.
 */
(function initChronoCloudRateLimit(root) {
  const MAX_PAUSE_MS = 300_000;
  const DEFAULT_BASE_PAUSE_MS = 15_000;

  function pad2(n) {
    return String(n).padStart(2, "0");
  }

  function formatResumeTime(resumeAtMs, locale) {
    const ts = Number(resumeAtMs) || 0;
    if (ts <= 0) return "";
    const date = new Date(ts);
    if (Number.isNaN(date.getTime())) return "";
    try {
      if (typeof Intl !== "undefined" && typeof Intl.DateTimeFormat === "function") {
        const effectiveLocale = locale === "pt-BR" ? "pt-BR" : "en-US";
        return new Intl.DateTimeFormat(effectiveLocale, {
          hour: "2-digit",
          minute: "2-digit",
          second: "2-digit",
          hour12: false,
        }).format(date);
      }
    } catch (_) {
      // Fallback below
    }
    return `${pad2(date.getHours())}:${pad2(date.getMinutes())}:${pad2(date.getSeconds())}`;
  }

  function shouldDisableCloudRefresh({ paused, activeGameFilter } = {}) {
    return Boolean(paused) && activeGameFilter === "cloud";
  }

  function shouldDisableCloudRetry({ paused } = {}) {
    return Boolean(paused);
  }

  function buildBannerModel({
    snapshot,
    t,
    locale = "en-US",
    hasCachedCloudGames = true,
    gdriveConnected = true,
  } = {}) {
    const translate = typeof t === "function" ? t : (k) => k;
    if (!gdriveConnected || !snapshot || !snapshot.paused) {
      return {
        visible: false,
        title: "",
        description: "",
        pendingText: "",
        emptyHint: "",
        remainingSecs: 0,
        resumeTimeStr: "",
      };
    }

    const remainingSecs = Math.max(1, Number(snapshot.remainingSecs) || 1);
    const resumeTimeStr = formatResumeTime(snapshot.resumeAtMs, locale);
    const title = translate("games.cloud_rate_limit_title");
    const description = resumeTimeStr
      ? translate("games.cloud_rate_limit_desc_time", {
          seconds: remainingSecs,
          time: resumeTimeStr,
        })
      : translate("games.cloud_rate_limit_wait", {
          seconds: remainingSecs,
        });

    const pendingCount = Math.max(0, Number(snapshot.pendingCount) || 0);
    const pendingText =
      pendingCount > 0
        ? translate("games.cloud_rate_limit_pending_suffix", {
            count: pendingCount,
          })
        : "";

    const emptyHint = !hasCachedCloudGames
      ? translate("games.cloud_rate_limit_empty_hint")
      : "";

    return {
      visible: true,
      title,
      description,
      pendingText,
      emptyHint,
      remainingSecs,
      resumeTimeStr,
    };
  }

  function createCloudRateLimitController({ nowFn } = {}) {
    const getNow = typeof nowFn === "function" ? nowFn : () => Date.now();

    let state = {
      paused: false,
      resumeAtMs: 0,
      streak: 0,
      reason: "",
      source: "",
      pendingCount: 0,
      daemonOnline: false,
    };

    function computeSnapshot() {
      const now = getNow();
      let remainingMs = 0;
      let paused = false;

      if (state.resumeAtMs > now) {
        remainingMs = Math.min(state.resumeAtMs - now, MAX_PAUSE_MS);
        paused = remainingMs > 0;
      }

      if (!paused && state.paused) {
        state.paused = false;
        state.resumeAtMs = 0;
        state.reason = "";
      }

      const remainingSecs = paused ? Math.max(1, Math.ceil(remainingMs / 1000)) : 0;

      return {
        paused,
        resumeAtMs: paused ? now + remainingMs : 0,
        remainingSecs,
        remainingMs,
        streak: paused ? state.streak : 0,
        reason: paused ? state.reason : "",
        source: state.source,
        pendingCount: state.pendingCount,
        daemonOnline: state.daemonOnline,
      };
    }

    function applyBackendStatus(dto, { gdriveConnected = true } = {}) {
      const wasPaused = computeSnapshot().paused;

      if (!gdriveConnected || !dto) {
        reset();
        const snap = computeSnapshot();
        return {
          becamePaused: false,
          becameUnpaused: wasPaused && !snap.paused,
          snapshot: snap,
        };
      }

      const now = getNow();
      const pendingCount = Math.max(0, Number(dto.pending_count) || 0);
      const daemonOnline = Boolean(dto.daemon_online);
      const incomingSource = String(dto.source || state.source || "");

      let incomingRemainingMs = 0;
      if (dto.paused) {
        const remMs = Number(dto.remaining_ms) || 0;
        const remSecs = Number(dto.remaining_secs) || 0;
        const resumeAtUnix = Number(dto.resume_at_unix) || 0;
        if (remMs > 0) {
          incomingRemainingMs = remMs;
        } else if (remSecs > 0) {
          incomingRemainingMs = remSecs * 1000;
        } else if (resumeAtUnix > 0) {
          incomingRemainingMs = Math.max(0, resumeAtUnix * 1000 - now);
        }
        incomingRemainingMs = Math.min(incomingRemainingMs, MAX_PAUSE_MS);
      }

      if (dto.paused && incomingRemainingMs > 0) {
        state.paused = true;
        state.resumeAtMs = now + incomingRemainingMs;
        state.streak = Math.max(1, Number(dto.streak) || state.streak || 1);
        state.reason = String(dto.reason || state.reason || "rateLimitExceeded");
        state.source = incomingSource;
        state.pendingCount = pendingCount;
        state.daemonOnline = daemonOnline;
      } else {
        state.paused = false;
        state.resumeAtMs = 0;
        state.streak = 0;
        state.reason = "";
        state.source = incomingSource;
        state.pendingCount = pendingCount;
        state.daemonOnline = daemonOnline;
      }

      const snap = computeSnapshot();
      return {
        becamePaused: !wasPaused && snap.paused,
        becameUnpaused: wasPaused && !snap.paused,
        snapshot: snap,
      };
    }

    function applyLocalRateLimit(retryAfterMs, { reason = "rateLimitExceeded", pendingCount } = {}) {
      const wasPaused = computeSnapshot().paused;
      const now = getNow();
      const nextStreak = state.streak + 1;
      const expDelay = Math.min(
        DEFAULT_BASE_PAUSE_MS * Math.pow(2, Math.max(0, nextStreak - 1)),
        MAX_PAUSE_MS
      );
      const parsedRetry = Number(retryAfterMs);
      const delayMs = Math.min(
        Math.max(Number.isFinite(parsedRetry) && parsedRetry > 0 ? parsedRetry : 0, expDelay),
        MAX_PAUSE_MS
      );
      const targetUntil = now + delayMs;

      state.paused = true;
      state.resumeAtMs = Math.max(state.resumeAtMs, targetUntil);
      state.streak = nextStreak;
      state.reason = String(reason || "rateLimitExceeded");
      state.source = "gui";
      if (pendingCount !== undefined && pendingCount !== null) {
        state.pendingCount = Math.max(0, Number(pendingCount) || 0);
      }

      const snap = computeSnapshot();
      return {
        becamePaused: !wasPaused && snap.paused,
        becameUnpaused: false,
        snapshot: snap,
      };
    }

    function reset() {
      state = {
        paused: false,
        resumeAtMs: 0,
        streak: 0,
        reason: "",
        source: "",
        pendingCount: 0,
        daemonOnline: false,
      };
      return computeSnapshot();
    }

    function isPaused() {
      return computeSnapshot().paused;
    }

    return {
      applyBackendStatus,
      applyLocalRateLimit,
      reset,
      getSnapshot: computeSnapshot,
      isPaused,
      formatResumeTime,
      buildBannerModel,
      shouldDisableCloudRefresh,
      shouldDisableCloudRetry,
    };
  }

  const api = {
    MAX_PAUSE_MS,
    DEFAULT_BASE_PAUSE_MS,
    createCloudRateLimitController,
    formatResumeTime,
    buildBannerModel,
    shouldDisableCloudRefresh,
    shouldDisableCloudRetry,
  };

  if (root && typeof root === "object") {
    root.ChronoCloudRateLimit = api;
  }
  if (typeof globalThis !== "undefined" && globalThis && typeof globalThis === "object") {
    globalThis.ChronoCloudRateLimit = api;
  }
})(typeof window !== "undefined" ? window : globalThis);
