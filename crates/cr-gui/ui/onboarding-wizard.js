/**
 * ChronoKeep — First-Run Onboarding Wizard State Machine (UMD)
 *
 * Pure decision rules and state machine for the First-Run Wizard:
 * Welcome -> Step 1 (Google Drive) -> Step 2 (Dependencies) -> Summary
 */
(function (root) {
  "use strict";

  const WIZARD_STEPS = Object.freeze({
    IDLE: "idle",
    WELCOME: "welcome",
    GDRIVE: "gdrive",
    DEPENDENCIES: "dependencies",
    SUMMARY: "summary",
  });

  function evaluateOnboardingAutoStart(context = {}) {
    const {
      launchMode = "normal",
      startedMinimized = false,
      windowRevealed = true,
      onboardingCompleted = false,
      isInstalled = false,
      gdriveConnected = false,
    } = context || {};

    if (launchMode === "uninstall") {
      return { action: "skip", reason: "uninstall_mode" };
    }

    if (Boolean(onboardingCompleted)) {
      return { action: "skip", reason: "already_completed" };
    }

    if (Boolean(isInstalled) || Boolean(gdriveConnected)) {
      return { action: "auto_complete_existing", reason: "existing_user" };
    }

    if (Boolean(startedMinimized) && !Boolean(windowRevealed)) {
      return { action: "defer_minimized", reason: "started_minimized" };
    }

    return { action: "open", reason: "first_run" };
  }

  function deriveDependenciesStepState(input = {}) {
    const {
      loading = false,
      error = null,
      installing = false,
      installError = null,
      installSucceeded = false,
      sysInfo = null,
      depReport = null,
    } = input || {};

    const items = Array.isArray(depReport && depReport.items) ? depReport.items : [];
    const hasMissingRequired = Boolean(depReport && depReport.has_missing_required);
    const hasMissingThirdParty = Boolean(depReport && depReport.has_missing_third_party);
    const isInstalled = Boolean(sysInfo && sysInfo.is_installed);
    const legacyBridge = Boolean(sysInfo && sysInfo.legacy_bridge_detected);

    let status = "ready_to_install";
    let isCompleted = false;
    let canInstall = depReport ? Boolean(depReport.can_install) : false;

    if (installing) {
      status = "installing";
      isCompleted = false;
    } else if (loading) {
      status = "loading";
      isCompleted = false;
    } else if (error) {
      status = "error";
      isCompleted = false;
    } else if (isInstalled && !legacyBridge && !hasMissingRequired) {
      status = "completed";
      isCompleted = true;
    } else if (hasMissingRequired) {
      status = "missing_required";
      isCompleted = false;
      canInstall = false;
    } else if (legacyBridge) {
      status = "legacy_repair";
      isCompleted = false;
      canInstall = Boolean(depReport ? depReport.can_install : true);
    } else {
      status = "ready_to_install";
      isCompleted = false;
      canInstall = true;
    }

    return {
      status,
      canInstall,
      isCompleted,
      isInstalled,
      legacyBridge,
      hasMissingRequired,
      hasMissingThirdParty,
      items,
      installError: installError || null,
      installSucceeded: Boolean(installSucceeded),
    };
  }

  function deriveSummaryState(input = {}) {
    const {
      gdriveConnected = false,
      gdriveSkipped = false,
      cloudDiscovery = null,
      depsCompleted = false,
      depsSkipped = false,
    } = input || {};

    const gdriveStatus = gdriveConnected ? "connected" : "pending";
    const cloudDiscoveryStatus =
      (cloudDiscovery && cloudDiscovery.status) ||
      (gdriveConnected ? "idle" : "not_connected");
    const cloudGamesCount = Number(cloudDiscovery && cloudDiscovery.gamesCount) || 0;
    const cloudSavesCount = Number(cloudDiscovery && cloudDiscovery.savesCount) || 0;
    const cloudTotalSizeFormatted =
      (cloudDiscovery && cloudDiscovery.totalSizeFormatted) || "0 B";
    const depsStatus = depsCompleted ? "installed" : "pending";
    const showCloudGamesShortcut = Boolean(
      gdriveConnected && cloudDiscoveryStatus === "found" && cloudGamesCount > 0
    );

    return {
      gdriveStatus,
      cloudGamesCount,
      cloudSavesCount,
      cloudTotalSizeFormatted,
      cloudDiscoveryStatus,
      depsStatus,
      showCloudGamesShortcut,
      gdriveSkipped: Boolean(!gdriveConnected && gdriveSkipped),
      depsSkipped: Boolean(!depsCompleted && depsSkipped),
    };
  }

  function isPromiseLike(value) {
    return Boolean(value && typeof value.then === "function");
  }

  function createOnboardingWizardController(deps = {}) {
    const listeners = new Set();
    let operationToken = 0;

    const nextToken = () => {
      operationToken += 1;
      return operationToken;
    };

    const state = {
      isOpen: false,
      mode: "auto",
      step: WIZARD_STEPS.IDLE,
      stepIndex: 0,
      totalSteps: 2,
      gdriveConnected: false,
      gdriveBusy: false,
      gdrivePhase: "idle",
      gdriveError: null,
      gdriveSkipped: false,
      cloudDiscovery: null,
      depsLoading: false,
      depsError: null,
      depsInstalling: false,
      depsInstallStage: "idle",
      depsInstallError: null,
      depsSkipped: false,
      sysInfo: null,
      depReport: null,
      depsView: deriveDependenciesStepState({}),
      summary: deriveSummaryState({}),
    };

    function recomputeDerived() {
      state.depsView = deriveDependenciesStepState({
        loading: state.depsLoading,
        error: state.depsError,
        installing: state.depsInstalling,
        installError: state.depsInstallError,
        installSucceeded: state.depsInstallStage === "installed",
        sysInfo: state.sysInfo,
        depReport: state.depReport,
      });

      const depsCompleted = Boolean(
        state.depsView.isCompleted ||
          (state.sysInfo &&
            state.sysInfo.is_installed &&
            !state.sysInfo.legacy_bridge_detected &&
            !(state.depReport && state.depReport.has_missing_required))
      );

      state.summary = deriveSummaryState({
        gdriveConnected: state.gdriveConnected,
        gdriveSkipped: state.gdriveSkipped,
        cloudDiscovery: state.cloudDiscovery,
        depsCompleted,
        depsSkipped: state.depsSkipped,
      });
    }

    function getState() {
      return {
        ...state,
        cloudDiscovery: state.cloudDiscovery ? { ...state.cloudDiscovery } : null,
        sysInfo: state.sysInfo ? { ...state.sysInfo } : null,
        depReport: state.depReport ? { ...state.depReport } : null,
        depsView: { ...state.depsView, items: [...state.depsView.items] },
        summary: { ...state.summary },
      };
    }

    function notify() {
      const snapshot = getState();
      for (const listener of listeners) {
        try {
          listener(snapshot);
        } catch (_) {}
      }
    }

    function subscribe(listener) {
      if (typeof listener !== "function") {
        return () => {};
      }
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    }

    function applyConfigSnapshot(cfg) {
      if (cfg && typeof cfg === "object") {
        state.gdriveConnected = Boolean(cfg.gdrive_connected);
      }
    }

    function applySysInfoSnapshot(info) {
      if (info && typeof info === "object") {
        state.sysInfo = info;
      }
    }

    function applyCloudDiscoverySnapshot(disc) {
      if (disc && typeof disc === "object") {
        state.cloudDiscovery = { ...disc };
        if (state.gdriveConnected) {
          if (disc.status === "error" || disc.status === "auth_expired") {
            state.gdrivePhase = "error";
            state.gdriveError = disc.error || disc.message || "discovery_failed";
          } else if (disc.status === "found" || disc.status === "empty") {
            state.gdrivePhase = "done";
            state.gdriveError = null;
          }
        }
      }
    }

    function syncPassiveSnapshots(token, { refreshAsync = true } = {}) {
      const pending = [];

      if (typeof deps.getCloudDiscoveryState === "function") {
        try {
          const disc = deps.getCloudDiscoveryState();
          if (disc) applyCloudDiscoverySnapshot(disc);
        } catch (_) {}
      }

      if (typeof deps.getConfig === "function") {
        try {
          const cfgOrPromise = deps.getConfig();
          if (isPromiseLike(cfgOrPromise)) {
            if (refreshAsync) {
              pending.push(
                cfgOrPromise
                  .then((cfg) => {
                    if (token !== operationToken || !state.isOpen) return;
                    applyConfigSnapshot(cfg);
                  })
                  .catch(() => {})
              );
            }
          } else {
            applyConfigSnapshot(cfgOrPromise);
          }
        } catch (_) {}
      }

      if (typeof deps.getSystemInfo === "function") {
        try {
          const infoOrPromise = deps.getSystemInfo();
          if (isPromiseLike(infoOrPromise)) {
            if (refreshAsync) {
              pending.push(
                infoOrPromise
                  .then((info) => {
                    if (token !== operationToken || !state.isOpen) return;
                    applySysInfoSnapshot(info);
                  })
                  .catch(() => {})
              );
            }
          } else {
            applySysInfoSnapshot(infoOrPromise);
          }
        } catch (_) {}
      }

      recomputeDerived();

      if (pending.length === 0) {
        return Promise.resolve(getState());
      }

      return Promise.all(pending).then(() => {
        if (token !== operationToken || !state.isOpen) return getState();
        recomputeDerived();
        notify();
        return getState();
      });
    }

    function open({ mode = "auto" } = {}) {
      const token = nextToken();
      state.isOpen = true;
      state.mode = mode === "manual" ? "manual" : "auto";
      state.step = WIZARD_STEPS.WELCOME;
      state.stepIndex = 0;
      state.gdriveBusy = false;
      state.gdrivePhase = "idle";
      state.gdriveError = null;
      state.gdriveSkipped = false;
      state.depsLoading = false;
      state.depsError = null;
      state.depsInstalling = false;
      state.depsInstallStage = "idle";
      state.depsInstallError = null;
      state.depsSkipped = false;

      const syncPromise = syncPassiveSnapshots(token, { refreshAsync: true });
      notify();
      return syncPromise;
    }

    async function retryCloudDiscovery({ force = true } = {}) {
      if (typeof deps.discoverCloudGamesAfterConnect !== "function") {
        return null;
      }

      const token = nextToken();
      state.gdriveBusy = true;
      state.gdrivePhase = "discovering";
      state.gdriveError = null;
      recomputeDerived();
      notify();

      try {
        const result = await deps.discoverCloudGamesAfterConnect({
          force: Boolean(force),
          silent: true,
        });

        if (token !== operationToken || !state.isOpen) {
          return { status: "stale", stale: true };
        }

        state.gdriveBusy = false;
        state.cloudDiscovery = result ? { ...result } : null;

        if (result && result.status === "not_connected") {
          state.gdriveConnected = false;
          state.gdrivePhase = "idle";
          state.gdriveError = null;
        } else if (!result || result.status === "error" || result.status === "auth_expired") {
          state.gdrivePhase = "error";
          state.gdriveError =
            (result && (result.error || result.message)) || "discovery_failed";
        } else {
          state.gdrivePhase = "done";
          state.gdriveError = null;
          state.gdriveSkipped = false;
        }

        recomputeDerived();
        notify();
        return result;
      } catch (err) {
        if (token !== operationToken || !state.isOpen) {
          return { status: "stale", stale: true };
        }
        state.gdriveBusy = false;
        state.gdrivePhase = "error";
        state.gdriveError = String(err || "discovery_failed");
        recomputeDerived();
        notify();
        return { status: "error", error: state.gdriveError };
      }
    }

    async function enterGDriveStep() {
      const token = nextToken();
      state.gdriveBusy = false;
      state.gdriveError = null;

      if (typeof deps.getConfig === "function") {
        try {
          const cfg = await deps.getConfig();
          if (token !== operationToken || !state.isOpen) return getState();
          applyConfigSnapshot(cfg);
        } catch (_) {}
      }

      if (typeof deps.getCloudDiscoveryState === "function") {
        try {
          const disc = deps.getCloudDiscoveryState();
          if (disc) applyCloudDiscoverySnapshot(disc);
        } catch (_) {}
      }

      if (state.gdriveConnected) {
        state.gdriveSkipped = false;
        const discStatus = state.cloudDiscovery && state.cloudDiscovery.status;
        if (!state.cloudDiscovery || !discStatus || discStatus === "idle") {
          recomputeDerived();
          notify();
          return await retryCloudDiscovery({ force: false });
        }
        if (discStatus === "error" || discStatus === "auth_expired") {
          state.gdrivePhase = "error";
          state.gdriveError =
            state.cloudDiscovery.error || state.cloudDiscovery.message || "discovery_failed";
        } else {
          state.gdrivePhase = "done";
          state.gdriveError = null;
        }
      } else {
        state.gdrivePhase = "idle";
      }

      recomputeDerived();
      notify();
      return getState();
    }

    async function connectGDrive() {
      if (typeof deps.connectGDriveAndDiscover !== "function") {
        return { connected: false, status: "error", error: "missing_handler" };
      }

      const token = nextToken();
      state.gdriveBusy = true;
      state.gdrivePhase = "connecting";
      state.gdriveError = null;
      recomputeDerived();
      notify();

      try {
        const outcome = await deps.connectGDriveAndDiscover({
          silent: true,
          onStateChange: (payload) => {
            if (token !== operationToken || !state.isOpen) return;
            if (payload && payload.phase === "discovering") {
              state.gdriveConnected = true;
              state.gdrivePhase = "discovering";
              recomputeDerived();
              notify();
            }
          },
        });

        if (token !== operationToken || !state.isOpen) {
          return { ...(outcome || {}), stale: true };
        }

        if (!outcome || !outcome.connected) {
          state.gdriveBusy = false;
          state.gdrivePhase = "error";
          state.gdriveError =
            (outcome && (outcome.error || outcome.message)) || "auth_failed";
          recomputeDerived();
          notify();
          return outcome || { connected: false, status: "auth_failed", error: state.gdriveError };
        }

        state.gdriveConnected = true;
        state.gdriveBusy = false;
        state.cloudDiscovery = { ...outcome };
        state.gdriveSkipped = false;

        const isDiscoveryError =
          outcome.status === "error" || outcome.status === "auth_expired";
        state.gdrivePhase = isDiscoveryError ? "error" : "done";
        state.gdriveError = isDiscoveryError
          ? outcome.error || outcome.message || "discovery_failed"
          : null;

        recomputeDerived();
        notify();
        return outcome;
      } catch (err) {
        if (token !== operationToken || !state.isOpen) {
          return { connected: false, status: "stale", stale: true };
        }
        state.gdriveBusy = false;
        state.gdrivePhase = "error";
        state.gdriveError = String(err || "auth_failed");
        recomputeDerived();
        notify();
        return { connected: false, status: "error", error: state.gdriveError };
      }
    }

    async function refreshDependencies() {
      const token = nextToken();
      state.depsLoading = true;
      state.depsError = null;
      recomputeDerived();
      notify();

      try {
        const [sysInfo, depReport] = await Promise.all([
          typeof deps.getSystemInfo === "function" ? deps.getSystemInfo() : Promise.resolve(state.sysInfo),
          typeof deps.checkSystemDependencies === "function"
            ? deps.checkSystemDependencies()
            : Promise.resolve(state.depReport),
        ]);

        if (token !== operationToken || !state.isOpen) {
          return null;
        }

        if (sysInfo) state.sysInfo = sysInfo;
        state.depReport = depReport || null;
        state.depsLoading = false;
        state.depsError = null;
        recomputeDerived();
        if (state.depsView.isCompleted) {
          state.depsSkipped = false;
          recomputeDerived();
        }
        notify();
        return { sysInfo: state.sysInfo, depReport: state.depReport };
      } catch (err) {
        if (token !== operationToken || !state.isOpen) {
          return null;
        }
        state.depsLoading = false;
        state.depsError = String(err || "deps_check_failed");
        recomputeDerived();
        notify();
        return null;
      }
    }

    async function installDependencies() {
      if (state.depsInstalling || !state.depsView.canInstall) {
        return { status: "blocked" };
      }
      if (typeof deps.executeChronoKeepInstall !== "function") {
        return { status: "failed", error: "missing_handler" };
      }

      const token = nextToken();
      state.depsInstallError = null;
      state.depsInstallStage = "disclaimer";
      recomputeDerived();
      notify();

      try {
        const res = await deps.executeChronoKeepInstall({
          forceDisclaimer: true,
          onStageChange: (stage) => {
            if (token !== operationToken || !state.isOpen) return;
            if (stage === "installing") {
              state.depsInstalling = true;
              state.depsInstallStage = "installing";
              recomputeDerived();
              notify();
            }
          },
        });

        if (token !== operationToken) {
          return res;
        }

        state.depsInstalling = false;

        if (res && res.status === "cancelled") {
          state.depsInstallStage = "cancelled";
          recomputeDerived();
          notify();
          return res;
        }

        if (res && res.status === "installed") {
          state.depsInstallStage = "installed";
          state.depsSkipped = false;
          recomputeDerived();
          notify();

          try {
            const [sysInfo, depReport] = await Promise.all([
              typeof deps.getSystemInfo === "function" ? deps.getSystemInfo() : Promise.resolve(state.sysInfo),
              typeof deps.checkSystemDependencies === "function"
                ? deps.checkSystemDependencies()
                : Promise.resolve(state.depReport),
            ]);
            if (token === operationToken && state.isOpen) {
              if (sysInfo) state.sysInfo = sysInfo;
              if (depReport) state.depReport = depReport;
              recomputeDerived();
              notify();
            }
          } catch (_) {}

          return res;
        }

        if (res && res.status === "busy") {
          state.depsInstallStage = "idle";
          recomputeDerived();
          notify();
          return res;
        }

        state.depsInstallStage = "failed";
        state.depsInstallError =
          (res && res.result && res.result.message) ||
          (res && res.error ? String(res.error) : "") ||
          "install_failed";
        recomputeDerived();
        notify();
        return res || { status: "failed", error: state.depsInstallError };
      } catch (err) {
        if (token !== operationToken) {
          return { status: "failed", error: err };
        }
        state.depsInstalling = false;
        state.depsInstallStage = "failed";
        state.depsInstallError = String(err || "install_failed");
        recomputeDerived();
        notify();
        return { status: "failed", error: err };
      }
    }

    function startFromWelcome() {
      if (!state.isOpen) return Promise.resolve(getState());
      state.step = WIZARD_STEPS.GDRIVE;
      state.stepIndex = 1;
      recomputeDerived();
      notify();
      return enterGDriveStep();
    }

    function goNext() {
      if (!state.isOpen) return Promise.resolve(getState());

      if (state.step === WIZARD_STEPS.WELCOME) {
        return startFromWelcome();
      }

      if (state.step === WIZARD_STEPS.GDRIVE) {
        state.gdriveBusy = false;
        state.step = WIZARD_STEPS.DEPENDENCIES;
        state.stepIndex = 2;
        state.depsInstallStage = "idle";
        state.depsInstallError = null;
        recomputeDerived();
        notify();
        return refreshDependencies();
      }

      if (state.step === WIZARD_STEPS.DEPENDENCIES) {
        if (state.depsInstalling) return Promise.resolve(getState());
        nextToken();
        state.step = WIZARD_STEPS.SUMMARY;
        state.stepIndex = 0;
        recomputeDerived();
        notify();
        return Promise.resolve(getState());
      }

      return Promise.resolve(getState());
    }

    function goBack() {
      if (!state.isOpen) return Promise.resolve(getState());

      if (state.step === WIZARD_STEPS.GDRIVE) {
        nextToken();
        state.gdriveBusy = false;
        state.step = WIZARD_STEPS.WELCOME;
        state.stepIndex = 0;
        recomputeDerived();
        notify();
        return Promise.resolve(getState());
      }

      if (state.step === WIZARD_STEPS.DEPENDENCIES) {
        if (state.depsInstalling) return Promise.resolve(getState());
        state.step = WIZARD_STEPS.GDRIVE;
        state.stepIndex = 1;
        recomputeDerived();
        notify();
        return enterGDriveStep();
      }

      if (state.step === WIZARD_STEPS.SUMMARY) {
        state.step = WIZARD_STEPS.DEPENDENCIES;
        state.stepIndex = 2;
        recomputeDerived();
        notify();
        return refreshDependencies();
      }

      return Promise.resolve(getState());
    }

    function skipCurrentStep() {
      if (!state.isOpen) return Promise.resolve(getState());

      if (state.step === WIZARD_STEPS.GDRIVE) {
        state.gdriveSkipped = !state.gdriveConnected;
        state.gdriveBusy = false;
        state.step = WIZARD_STEPS.DEPENDENCIES;
        state.stepIndex = 2;
        state.depsInstallStage = "idle";
        state.depsInstallError = null;
        recomputeDerived();
        notify();
        return refreshDependencies();
      }

      if (state.step === WIZARD_STEPS.DEPENDENCIES) {
        if (state.depsInstalling) return Promise.resolve(getState());
        state.depsSkipped = !state.depsView.isCompleted;
        nextToken();
        state.step = WIZARD_STEPS.SUMMARY;
        state.stepIndex = 0;
        recomputeDerived();
        notify();
        return Promise.resolve(getState());
      }

      return Promise.resolve(getState());
    }

    async function dismiss() {
      if (!state.isOpen) return false;
      if (
        typeof deps.isOverlayBlockedByHigherModal === "function" &&
        deps.isOverlayBlockedByHigherModal()
      ) {
        return false;
      }
      if (state.depsInstalling) {
        return false;
      }

      nextToken();
      state.isOpen = false;
      state.step = WIZARD_STEPS.IDLE;
      state.stepIndex = 0;
      state.gdriveBusy = false;
      state.depsLoading = false;
      recomputeDerived();
      notify();

      if (typeof deps.persistOnboardingCompleted === "function") {
        try {
          await deps.persistOnboardingCompleted(true);
        } catch (_) {}
      }

      return true;
    }

    async function finish({ openCloudTab = false } = {}) {
      if (!state.isOpen) return false;
      if (state.depsInstalling) return false;

      recomputeDerived();
      const shouldOpenCloud = Boolean(openCloudTab && state.summary.showCloudGamesShortcut);

      nextToken();
      state.isOpen = false;
      state.step = WIZARD_STEPS.IDLE;
      state.stepIndex = 0;
      state.gdriveBusy = false;
      state.depsLoading = false;
      recomputeDerived();
      notify();

      if (typeof deps.persistOnboardingCompleted === "function") {
        try {
          await deps.persistOnboardingCompleted(true);
        } catch (_) {}
      }

      if (shouldOpenCloud) {
        if (typeof deps.openGamesCloudTab === "function") {
          await deps.openGamesCloudTab();
        }
      } else if (typeof deps.navigateToHome === "function") {
        await deps.navigateToHome();
      }

      return true;
    }

    function handleExternalStateRefresh() {
      if (!state.isOpen) return Promise.resolve(getState());
      const currentToken = operationToken;
      return syncPassiveSnapshots(currentToken, { refreshAsync: true }).then(() => {
        if (state.isOpen) notify();
        return getState();
      });
    }

    return {
      getState,
      subscribe,
      open,
      startFromWelcome,
      goNext,
      goBack,
      skipCurrentStep,
      dismiss,
      finish,
      connectGDrive,
      retryCloudDiscovery,
      refreshDependencies,
      installDependencies,
      handleExternalStateRefresh,
    };
  }

  if (root) {
    root.WIZARD_STEPS = WIZARD_STEPS;
    root.evaluateOnboardingAutoStart = evaluateOnboardingAutoStart;
    root.deriveDependenciesStepState = deriveDependenciesStepState;
    root.deriveSummaryState = deriveSummaryState;
    root.createOnboardingWizardController = createOnboardingWizardController;
  }

  if (typeof module !== "undefined" && module.exports) {
    module.exports = {
      WIZARD_STEPS,
      evaluateOnboardingAutoStart,
      deriveDependenciesStepState,
      deriveSummaryState,
      createOnboardingWizardController,
    };
  }
})(typeof window !== "undefined" ? window : globalThis);
