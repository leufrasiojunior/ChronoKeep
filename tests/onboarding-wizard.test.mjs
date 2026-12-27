import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const repoRoot = path.resolve(__dirname, "..");
const uiDir = path.join(repoRoot, "crates", "cr-gui", "ui");

const require = createRequire(import.meta.url);
const {
  WIZARD_STEPS,
  evaluateOnboardingAutoStart,
  deriveDependenciesStepState,
  deriveSummaryState,
  createOnboardingWizardController,
} = require(path.join(uiDir, "onboarding-wizard.js"));
const { createGameCatalogStore } = require(path.join(uiDir, "games-catalog-store.js"));

function createDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeDeps(overrides = {}) {
  const calls = {
    persist: [],
    openCloudTab: 0,
    navigateHome: 0,
    connectGDrive: [],
    discoverCloud: [],
    checkDeps: 0,
    install: [],
  };

  let sysInfo = {
    is_installed: false,
    legacy_bridge_detected: false,
    opensteamtool_active: false,
    onboarding_completed: false,
    started_minimized: false,
    window_revealed: true,
  };

  let config = {
    gdrive_connected: false,
  };

  let cloudDiscovery = {
    status: "idle",
    gamesCount: 0,
    savesCount: 0,
    totalSizeFormatted: "0 B",
  };

  let depReport = {
    all_ok: true,
    can_install: true,
    has_missing_required: false,
    has_missing_third_party: false,
    items: [
      {
        id: "steam",
        name: "Steam Client",
        is_required: true,
        is_installed: true,
        status_text: "Installed",
        description: "Steam detected",
        action_type: "none",
      },
    ],
  };

  const base = {
    getSystemInfo: async () => ({ ...sysInfo }),
    getConfig: async () => ({ ...config }),
    getCloudDiscoveryState: () => ({ ...cloudDiscovery }),
    connectGDriveAndDiscover: async (opts) => {
      calls.connectGDrive.push(opts);
      opts?.onStateChange?.({ phase: "connecting" });
      config.gdrive_connected = true;
      opts?.onStateChange?.({ phase: "discovering" });
      cloudDiscovery = {
        status: "found",
        gamesCount: 3,
        savesCount: 12,
        totalSizeFormatted: "4.2 MB",
      };
      return { connected: true, ...cloudDiscovery };
    },
    discoverCloudGamesAfterConnect: async (opts) => {
      calls.discoverCloud.push(opts);
      return { ...cloudDiscovery };
    },
    checkSystemDependencies: async () => {
      calls.checkDeps += 1;
      return { ...depReport, items: [...depReport.items] };
    },
    executeChronoKeepInstall: async (opts) => {
      calls.install.push(opts);
      opts?.onStageChange?.("disclaimer");
      opts?.onStageChange?.("installing");
      sysInfo.is_installed = true;
      sysInfo.legacy_bridge_detected = false;
      opts?.onStageChange?.("installed");
      return { status: "installed", result: { success: true, message: "Installed" } };
    },
    persistOnboardingCompleted: async (val) => {
      calls.persist.push(val);
    },
    openGamesCloudTab: async () => {
      calls.openCloudTab += 1;
    },
    navigateToHome: async () => {
      calls.navigateHome += 1;
    },
    isOverlayBlockedByHigherModal: () => false,
    ...overrides,
  };

  return {
    deps: base,
    calls,
    setSysInfo: (next) => {
      sysInfo = { ...sysInfo, ...next };
    },
    setConfig: (next) => {
      config = { ...config, ...next };
    },
    setCloudDiscovery: (next) => {
      cloudDiscovery = { ...cloudDiscovery, ...next };
    },
    setDepReport: (next) => {
      depReport = { ...depReport, ...next };
    },
  };
}

function loadI18nLocales() {
  const i18nSource = fs.readFileSync(path.join(uiDir, "i18n.js"), "utf8");
  const sandbox = {
    window: {},
    navigator: { language: "en-US" },
    document: {
      documentElement: { setAttribute() {} },
      querySelectorAll: () => [],
      title: "",
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(i18nSource, sandbox, { filename: "i18n.js" });
  return sandbox.window.ChronoI18n.LOCALES;
}

function extractPlaceholders(str) {
  const matches = String(str).match(/\{[a-zA-Z0-9_]+\}/g) || [];
  return [...new Set(matches)].sort();
}

// ---------------------------------------------------------------------------
// S-6 (AC-01, AC-02): Auto-start on virgin installation & Welcome -> Step 1
// ---------------------------------------------------------------------------
test("S-6 (AC-01, AC-02): virgin install auto-starts in welcome without persisting and starts Step 1", async () => {
  const decision = evaluateOnboardingAutoStart({
    launchMode: "normal",
    startedMinimized: false,
    windowRevealed: true,
    onboardingCompleted: false,
    isInstalled: false,
    gdriveConnected: false,
  });
  assert.equal(decision.action, "open");
  assert.equal(decision.reason, "first_run");

  const { deps, calls } = makeDeps();
  const wizard = createOnboardingWizardController(deps);

  await wizard.open({ mode: "auto" });
  let state = wizard.getState();
  assert.equal(state.isOpen, true);
  assert.equal(state.mode, "auto");
  assert.equal(state.step, WIZARD_STEPS.WELCOME);
  assert.equal(state.stepIndex, 0);
  assert.equal(state.totalSteps, 2);
  assert.deepEqual(calls.persist, []);

  await wizard.startFromWelcome();
  state = wizard.getState();
  assert.equal(state.step, WIZARD_STEPS.GDRIVE);
  assert.equal(state.stepIndex, 1);
  assert.equal(state.totalSteps, 2);
});

// ---------------------------------------------------------------------------
// S-7 (AC-03): Step 1 Google Drive connect -> discovering -> found games
// ---------------------------------------------------------------------------
test("S-7 (AC-03): connectGDrive transitions connecting -> discovering -> done with cloud counts", async () => {
  const phasesSeen = [];
  const { deps } = makeDeps();
  const wizard = createOnboardingWizardController(deps);

  wizard.subscribe((s) => {
    if (s.step === WIZARD_STEPS.GDRIVE) {
      phasesSeen.push(s.gdrivePhase);
    }
  });

  await wizard.open({ mode: "auto" });
  await wizard.startFromWelcome();
  const outcome = await wizard.connectGDrive();

  assert.equal(outcome.connected, true);
  assert.ok(phasesSeen.includes("connecting"));
  assert.ok(phasesSeen.includes("discovering"));
  assert.ok(phasesSeen.includes("done"));

  const state = wizard.getState();
  assert.equal(state.gdriveConnected, true);
  assert.equal(state.gdriveBusy, false);
  assert.equal(state.gdrivePhase, "done");
  assert.equal(state.cloudDiscovery.gamesCount, 3);
  assert.equal(state.cloudDiscovery.savesCount, 12);
  assert.equal(state.cloudDiscovery.totalSizeFormatted, "4.2 MB");
});

// ---------------------------------------------------------------------------
// S-8 (AC-03): Empty cloud & recoverable auth/discovery errors
// ---------------------------------------------------------------------------
test("S-8 (AC-03): empty cloud shows friendly state and auth/discovery errors are recoverable", async () => {
  let attempt = 0;
  const { deps, setConfig, setCloudDiscovery } = makeDeps({
    connectGDriveAndDiscover: async () => {
      attempt += 1;
      if (attempt === 1) {
        return { connected: false, status: "auth_failed", error: "OAuth cancelled" };
      }
      setConfig({ gdrive_connected: true });
      const res = {
        connected: true,
        status: "error",
        gamesCount: 0,
        savesCount: 0,
        totalSizeFormatted: "0 B",
        error: "Network timeout",
      };
      setCloudDiscovery(res);
      return res;
    },
    discoverCloudGamesAfterConnect: async () => {
      const empty = {
        status: "empty",
        gamesCount: 0,
        savesCount: 0,
        totalSizeFormatted: "0 B",
      };
      setCloudDiscovery(empty);
      return empty;
    },
  });

  const wizard = createOnboardingWizardController(deps);
  await wizard.open({ mode: "auto" });
  await wizard.startFromWelcome();

  // Attempt 1: auth failure
  await wizard.connectGDrive();
  let state = wizard.getState();
  assert.equal(state.gdriveConnected, false);
  assert.equal(state.gdriveBusy, false);
  assert.equal(state.gdrivePhase, "error");
  assert.equal(state.gdriveError, "OAuth cancelled");

  // Attempt 2: connected, but discovery fails
  await wizard.connectGDrive();
  state = wizard.getState();
  assert.equal(state.gdriveConnected, true);
  assert.equal(state.gdriveBusy, false);
  assert.equal(state.gdrivePhase, "error");
  assert.equal(state.gdriveError, "Network timeout");

  // Retry discovery -> empty cloud
  await wizard.retryCloudDiscovery({ force: true });
  state = wizard.getState();
  assert.equal(state.gdriveConnected, true);
  assert.equal(state.gdriveBusy, false);
  assert.equal(state.gdrivePhase, "done");
  assert.equal(state.gdriveError, null);
  assert.equal(state.cloudDiscovery.status, "empty");
});

// ---------------------------------------------------------------------------
// S-9 (AC-04): Entering Step 1 already connected auto-discovers idle & allows goNext
// ---------------------------------------------------------------------------
test("S-9 (AC-04): entering Step 1 already connected marks completed, auto-scans idle, and advances", async () => {
  const { deps, calls, setConfig, setCloudDiscovery } = makeDeps({
    discoverCloudGamesAfterConnect: async (opts) => {
      calls.discoverCloud.push(opts);
      const found = {
        status: "found",
        gamesCount: 2,
        savesCount: 5,
        totalSizeFormatted: "1.5 MB",
      };
      setCloudDiscovery(found);
      return found;
    },
  });
  setConfig({ gdrive_connected: true });
  setCloudDiscovery({ status: "idle", gamesCount: 0, savesCount: 0, totalSizeFormatted: "0 B" });

  const wizard = createOnboardingWizardController(deps);
  await wizard.open({ mode: "manual" });
  await wizard.startFromWelcome();

  assert.equal(calls.discoverCloud.length, 1);
  assert.equal(calls.discoverCloud[0].force, false);

  let state = wizard.getState();
  assert.equal(state.gdriveConnected, true);
  assert.equal(state.gdrivePhase, "done");
  assert.equal(state.cloudDiscovery.gamesCount, 2);

  await wizard.goNext();
  state = wizard.getState();
  assert.equal(state.step, WIZARD_STEPS.DEPENDENCIES);
  assert.equal(state.stepIndex, 2);
});

// ---------------------------------------------------------------------------
// S-10 (AC-05, AC-07): Step 2 real status check (already installed vs missing required)
// ---------------------------------------------------------------------------
test("S-10 (AC-05, AC-07): Step 2 checks real dependencies, marks completed when installed, blocks when missing required", async () => {
  const { deps, calls, setSysInfo, setDepReport } = makeDeps();
  setSysInfo({ is_installed: true, legacy_bridge_detected: false });
  setDepReport({ all_ok: true, can_install: true, has_missing_required: false });

  const wizard = createOnboardingWizardController(deps);
  await wizard.open({ mode: "manual" });
  await wizard.startFromWelcome();
  await wizard.goNext();

  assert.equal(calls.checkDeps, 1);
  let state = wizard.getState();
  assert.equal(state.step, WIZARD_STEPS.DEPENDENCIES);
  assert.equal(state.depsView.status, "completed");
  assert.equal(state.depsView.isCompleted, true);

  // Missing required prerequisites scenario
  const missingView = deriveDependenciesStepState({
    loading: false,
    sysInfo: { is_installed: false, legacy_bridge_detected: false },
    depReport: {
      all_ok: false,
      can_install: false,
      has_missing_required: true,
      has_missing_third_party: false,
      items: [{ id: "vc_redist", is_required: true, is_installed: false }],
    },
  });
  assert.equal(missingView.status, "missing_required");
  assert.equal(missingView.isCompleted, false);
  assert.equal(missingView.canInstall, false);
});

// ---------------------------------------------------------------------------
// S-11 (AC-06): Mandatory Disclaimer before install (cancel, confirm, fail)
// ---------------------------------------------------------------------------
test("S-11 (AC-06): Step 2 install enforces forceDisclaimer:true for cancel, install success, and failure", async () => {
  let mode = "cancel";
  let sawInstalling = false;

  const { deps, calls, setSysInfo } = makeDeps({
    executeChronoKeepInstall: async (opts) => {
      calls.install.push(opts);
      assert.equal(opts.forceDisclaimer, true);
      opts.onStageChange?.("disclaimer");

      if (mode === "cancel") {
        opts.onStageChange?.("cancelled");
        return { status: "cancelled", stage: "disclaimer" };
      }

      if (mode === "fail") {
        opts.onStageChange?.("installing");
        opts.onStageChange?.("failed");
        return { status: "failed", result: { success: false, message: "Steam is locked" } };
      }

      opts.onStageChange?.("installing");
      setSysInfo({ is_installed: true, legacy_bridge_detected: false });
      opts.onStageChange?.("installed");
      return { status: "installed", result: { success: true, message: "Installed OK" } };
    },
  });

  const wizard = createOnboardingWizardController(deps);
  wizard.subscribe((s) => {
    if (s.depsInstalling) sawInstalling = true;
  });

  await wizard.open({ mode: "auto" });
  await wizard.startFromWelcome();
  await wizard.goNext();

  // 1. Cancelled at disclaimer
  const cancelRes = await wizard.installDependencies();
  assert.equal(cancelRes.status, "cancelled");
  let state = wizard.getState();
  assert.equal(state.step, WIZARD_STEPS.DEPENDENCIES);
  assert.equal(state.depsInstallStage, "cancelled");
  assert.equal(state.depsView.isCompleted, false);
  assert.equal(sawInstalling, false);

  // 2. Failed during install
  mode = "fail";
  const failRes = await wizard.installDependencies();
  assert.equal(failRes.status, "failed");
  state = wizard.getState();
  assert.equal(state.step, WIZARD_STEPS.DEPENDENCIES);
  assert.equal(state.depsInstallStage, "failed");
  assert.equal(state.depsInstallError, "Steam is locked");
  assert.equal(state.depsView.isCompleted, false);

  // 3. Retry and succeed
  mode = "install";
  const okRes = await wizard.installDependencies();
  assert.equal(okRes.status, "installed");
  assert.equal(sawInstalling, true);
  state = wizard.getState();
  assert.equal(state.depsInstalling, false);
  assert.equal(state.depsInstallStage, "installed");
  assert.equal(state.depsView.isCompleted, true);
});

// ---------------------------------------------------------------------------
// S-12 (AC-08): Skip & Back preserve completed state
// ---------------------------------------------------------------------------
test("S-12 (AC-08): skipCurrentStep marks pending and advances; goBack preserves completed state", async () => {
  const { deps } = makeDeps();
  const wizard = createOnboardingWizardController(deps);

  await wizard.open({ mode: "auto" });
  await wizard.startFromWelcome();

  // Skip Step 1
  await wizard.skipCurrentStep();
  let state = wizard.getState();
  assert.equal(state.step, WIZARD_STEPS.DEPENDENCIES);
  assert.equal(state.gdriveSkipped, true);

  // Skip Step 2 -> Summary
  await wizard.skipCurrentStep();
  state = wizard.getState();
  assert.equal(state.step, WIZARD_STEPS.SUMMARY);
  assert.equal(state.depsSkipped, true);
  assert.equal(state.summary.gdriveStatus, "pending");
  assert.equal(state.summary.depsStatus, "pending");

  // Go back to Dependencies -> GDrive, connect GDrive, advance to Dependencies, goBack again
  await wizard.goBack();
  assert.equal(wizard.getState().step, WIZARD_STEPS.DEPENDENCIES);
  await wizard.goBack();
  assert.equal(wizard.getState().step, WIZARD_STEPS.GDRIVE);

  await wizard.connectGDrive();
  assert.equal(wizard.getState().gdriveConnected, true);

  await wizard.goNext();
  assert.equal(wizard.getState().step, WIZARD_STEPS.DEPENDENCIES);

  await wizard.goBack();
  state = wizard.getState();
  assert.equal(state.step, WIZARD_STEPS.GDRIVE);
  assert.equal(state.gdriveConnected, true);
  assert.equal(state.gdrivePhase, "done");
});

// ---------------------------------------------------------------------------
// S-13 (AC-08 / Edge Case): Cancel/Skip/Back/Dismiss during in-flight cloud op
// ---------------------------------------------------------------------------
test("S-13 (AC-08): skip, back, and dismiss during in-flight cloud op respond immediately and discard stale results", async () => {
  const deferred1 = createDeferred();
  const deferred2 = createDeferred();
  let callIndex = 0;

  const { deps } = makeDeps({
    connectGDriveAndDiscover: async () => {
      callIndex += 1;
      return callIndex === 1 ? deferred1.promise : deferred2.promise;
    },
  });

  const wizard = createOnboardingWizardController(deps);
  await wizard.open({ mode: "auto" });
  await wizard.startFromWelcome();

  // Start connect (stays pending) and immediately skip
  const pendingConnect1 = wizard.connectGDrive();
  assert.equal(wizard.getState().gdriveBusy, true);

  await wizard.skipCurrentStep();
  assert.equal(wizard.getState().step, WIZARD_STEPS.DEPENDENCIES);
  assert.equal(wizard.getState().gdriveBusy, false);

  // Resolve stale promise 1 -> must NOT revert step or overwrite state
  deferred1.resolve({
    connected: true,
    status: "found",
    gamesCount: 99,
    savesCount: 200,
    totalSizeFormatted: "99 MB",
  });
  const staleRes1 = await pendingConnect1;
  assert.equal(staleRes1.stale, true);
  assert.equal(wizard.getState().step, WIZARD_STEPS.DEPENDENCIES);
  assert.equal(wizard.getState().gdriveConnected, false);

  // Go back to GDrive, start connect 2, and immediately dismiss
  await wizard.goBack();
  const pendingConnect2 = wizard.connectGDrive();
  const dismissed = await wizard.dismiss();
  assert.equal(dismissed, true);
  assert.equal(wizard.getState().isOpen, false);

  // Resolve stale promise 2 -> must NOT reopen wizard
  deferred2.resolve({
    connected: true,
    status: "found",
    gamesCount: 5,
    savesCount: 10,
    totalSizeFormatted: "5 MB",
  });
  const staleRes2 = await pendingConnect2;
  assert.equal(staleRes2.stale, true);
  assert.equal(wizard.getState().isOpen, false);
});

// ---------------------------------------------------------------------------
// S-14 (AC-09): Dismiss persists completion; blocked when higher modal is open
// ---------------------------------------------------------------------------
test("S-14 (AC-09): dismiss persists onboarding_completed and is blocked while higher modal is open", async () => {
  let higherModalOpen = true;
  const { deps, calls } = makeDeps({
    isOverlayBlockedByHigherModal: () => higherModalOpen,
  });

  const wizard = createOnboardingWizardController(deps);
  await wizard.open({ mode: "auto" });
  await wizard.startFromWelcome();
  await wizard.goNext();

  // Blocked while disclaimer/dependencies modal is above
  const blockedResult = await wizard.dismiss();
  assert.equal(blockedResult, false);
  assert.equal(wizard.getState().isOpen, true);
  assert.equal(wizard.getState().step, WIZARD_STEPS.DEPENDENCIES);
  assert.deepEqual(calls.persist, []);

  // Once higher modal closes, dismiss works and persists true
  higherModalOpen = false;
  const dismissed = await wizard.dismiss();
  assert.equal(dismissed, true);
  assert.equal(wizard.getState().isOpen, false);
  assert.equal(wizard.getState().step, WIZARD_STEPS.IDLE);
  assert.deepEqual(calls.persist, [true]);
});

// ---------------------------------------------------------------------------
// S-15 (AC-10, AC-11): Summary status, conditional cloud shortcut, finish & persistence
// ---------------------------------------------------------------------------
test("S-15 (AC-10, AC-11): summary shows statuses & conditional cloud shortcut; finish persists and navigates", async () => {
  // Pure summary shortcut checks
  assert.equal(
    deriveSummaryState({
      gdriveConnected: true,
      cloudDiscovery: { status: "found", gamesCount: 3, savesCount: 8, totalSizeFormatted: "2 MB" },
      depsCompleted: true,
    }).showCloudGamesShortcut,
    true
  );
  assert.equal(
    deriveSummaryState({
      gdriveConnected: true,
      cloudDiscovery: { status: "empty", gamesCount: 0, savesCount: 0, totalSizeFormatted: "0 B" },
      depsCompleted: true,
    }).showCloudGamesShortcut,
    false
  );
  assert.equal(
    deriveSummaryState({
      gdriveConnected: false,
      cloudDiscovery: { status: "found", gamesCount: 3, savesCount: 8, totalSizeFormatted: "2 MB" },
      depsCompleted: false,
    }).showCloudGamesShortcut,
    false
  );

  // Full flow -> finish with openCloudTab: true
  const { deps, calls } = makeDeps();
  const wizard = createOnboardingWizardController(deps);
  await wizard.open({ mode: "auto" });
  await wizard.startFromWelcome();
  await wizard.connectGDrive();
  await wizard.goNext();
  await wizard.installDependencies();
  await wizard.goNext();

  const summaryState = wizard.getState();
  assert.equal(summaryState.step, WIZARD_STEPS.SUMMARY);
  assert.equal(summaryState.summary.gdriveStatus, "connected");
  assert.equal(summaryState.summary.depsStatus, "installed");
  assert.equal(summaryState.summary.showCloudGamesShortcut, true);

  await wizard.finish({ openCloudTab: true });
  assert.equal(wizard.getState().isOpen, false);
  assert.deepEqual(calls.persist, [true]);
  assert.equal(calls.openCloudTab, 1);
  assert.equal(calls.navigateHome, 0);

  // Reopen and finish with openCloudTab: false -> navigateToHome
  await wizard.open({ mode: "manual" });
  await wizard.startFromWelcome();
  await wizard.goNext();
  await wizard.goNext();
  await wizard.finish({ openCloudTab: false });
  assert.equal(calls.navigateHome, 1);

  // Subsequent launch skips auto-open
  const nextLaunch = evaluateOnboardingAutoStart({
    launchMode: "normal",
    startedMinimized: false,
    windowRevealed: true,
    onboardingCompleted: true,
    isInstalled: false,
    gdriveConnected: false,
  });
  assert.equal(nextLaunch.action, "skip");
});

// ---------------------------------------------------------------------------
// S-16 (AC-12): Existing users auto-complete & uninstall mode skips
// ---------------------------------------------------------------------------
test("S-16 (AC-12): existing users auto-complete silently and uninstall mode always skips", () => {
  const installedOnly = evaluateOnboardingAutoStart({
    launchMode: "normal",
    startedMinimized: false,
    windowRevealed: true,
    onboardingCompleted: false,
    isInstalled: true,
    gdriveConnected: false,
  });
  assert.equal(installedOnly.action, "auto_complete_existing");

  const gdriveOnly = evaluateOnboardingAutoStart({
    launchMode: "normal",
    startedMinimized: true,
    windowRevealed: false,
    onboardingCompleted: false,
    isInstalled: false,
    gdriveConnected: true,
  });
  assert.equal(gdriveOnly.action, "auto_complete_existing");

  const uninstallMode = evaluateOnboardingAutoStart({
    launchMode: "uninstall",
    startedMinimized: false,
    windowRevealed: true,
    onboardingCompleted: false,
    isInstalled: false,
    gdriveConnected: false,
  });
  assert.equal(uninstallMode.action, "skip");
  assert.equal(uninstallMode.reason, "uninstall_mode");
});

// ---------------------------------------------------------------------------
// S-17 (AC-13): Manual reopen reflects partial config and cancelling preserves state
// ---------------------------------------------------------------------------
test("S-17 (AC-13): manual reopen starts at welcome, reflects partial config, and closing preserves state", async () => {
  const { deps, calls, setConfig, setCloudDiscovery, setSysInfo } = makeDeps();
  setConfig({ gdrive_connected: true });
  setCloudDiscovery({ status: "found", gamesCount: 1, savesCount: 2, totalSizeFormatted: "512 KB" });
  setSysInfo({ is_installed: false, legacy_bridge_detected: false });

  const wizard = createOnboardingWizardController(deps);
  await wizard.open({ mode: "manual" });

  let state = wizard.getState();
  assert.equal(state.isOpen, true);
  assert.equal(state.mode, "manual");
  assert.equal(state.step, WIZARD_STEPS.WELCOME);
  assert.equal(state.gdriveConnected, true);

  await wizard.startFromWelcome();
  assert.equal(wizard.getState().gdriveConnected, true);
  assert.equal(wizard.getState().gdrivePhase, "done");

  await wizard.goNext();
  state = wizard.getState();
  assert.equal(state.step, WIZARD_STEPS.DEPENDENCIES);
  assert.equal(state.depsView.isCompleted, false);

  // Close midway -> keeps onboarding completed = true and preserves GDrive connected
  await wizard.dismiss();
  assert.equal(wizard.getState().isOpen, false);
  assert.equal(wizard.getState().gdriveConnected, true);
  assert.deepEqual(calls.persist, [true]);
});

// ---------------------------------------------------------------------------
// S-17b (AC-14): Minimized / tray startup defers until window is revealed
// ---------------------------------------------------------------------------
test("S-17b (AC-14): minimized startup defers wizard and opens when revealed on virgin install", () => {
  const deferred = evaluateOnboardingAutoStart({
    launchMode: "normal",
    startedMinimized: true,
    windowRevealed: false,
    onboardingCompleted: false,
    isInstalled: false,
    gdriveConnected: false,
  });
  assert.equal(deferred.action, "defer_minimized");

  const revealed = evaluateOnboardingAutoStart({
    launchMode: "normal",
    startedMinimized: true,
    windowRevealed: true,
    onboardingCompleted: false,
    isInstalled: false,
    gdriveConnected: false,
  });
  assert.equal(revealed.action, "open");
});

// ---------------------------------------------------------------------------
// S-18 (AC-15 / R10): 100% i18n parity between en-US and pt-BR
// ---------------------------------------------------------------------------
test("S-18 (AC-15 / R10): i18n.js has 100% key and placeholder parity between en-US and pt-BR", () => {
  const locales = loadI18nLocales();
  assert.ok(locales["en-US"], "en-US locale must exist");
  assert.ok(locales["pt-BR"], "pt-BR locale must exist");

  const enKeys = Object.keys(locales["en-US"]).sort();
  const ptKeys = Object.keys(locales["pt-BR"]).sort();

  const missingInPt = enKeys.filter((k) => !(k in locales["pt-BR"]));
  const missingInEn = ptKeys.filter((k) => !(k in locales["en-US"]));
  assert.deepEqual(missingInPt, [], `Keys missing in pt-BR: ${missingInPt.join(", ")}`);
  assert.deepEqual(missingInEn, [], `Keys missing in en-US: ${missingInEn.join(", ")}`);

  const requiredKeys = [
    "settings.onboarding_title",
    "settings.onboarding_desc",
    "settings.onboarding_btn_reopen",
    "wizard.progress_step",
    "wizard.btn_start",
    "wizard.btn_configure_later",
    "wizard.btn_back",
    "wizard.btn_next",
    "wizard.btn_skip",
    "wizard.btn_finish",
    "wizard.btn_view_cloud_games",
    "wizard.close_aria",
    "wizard.status_completed",
    "wizard.status_pending",
    "wizard.welcome_title",
    "wizard.welcome_subtitle",
    "wizard.welcome_desc",
    "wizard.welcome_safe_note",
    "wizard.welcome_step1_title",
    "wizard.welcome_step1_desc",
    "wizard.welcome_step2_title",
    "wizard.welcome_step2_desc",
    "wizard.gdrive_title",
    "wizard.gdrive_subtitle",
    "wizard.gdrive_disconnected_title",
    "wizard.gdrive_disconnected_desc",
    "wizard.gdrive_btn_connect",
    "wizard.gdrive_connecting_title",
    "wizard.gdrive_connecting_desc",
    "wizard.gdrive_discovering_title",
    "wizard.gdrive_discovering_desc",
    "wizard.gdrive_connected_badge",
    "wizard.gdrive_found_title",
    "wizard.gdrive_found_desc",
    "wizard.gdrive_empty_title",
    "wizard.gdrive_empty_desc",
    "wizard.gdrive_error_title",
    "wizard.gdrive_auth_error_title",
    "wizard.gdrive_btn_retry",
    "wizard.gdrive_btn_rescan",
    "wizard.deps_title",
    "wizard.deps_subtitle",
    "wizard.deps_checking",
    "wizard.deps_completed_title",
    "wizard.deps_completed_desc",
    "wizard.deps_ready_title",
    "wizard.deps_ready_desc",
    "wizard.deps_legacy_title",
    "wizard.deps_legacy_desc",
    "wizard.deps_missing_req_title",
    "wizard.deps_missing_req_desc",
    "wizard.deps_tp_note",
    "wizard.deps_disclaimer_note",
    "wizard.deps_btn_install",
    "wizard.deps_btn_repair_install",
    "wizard.deps_btn_refresh",
    "wizard.deps_installing_title",
    "wizard.deps_installing_desc",
    "wizard.deps_cancelled_note",
    "wizard.deps_install_error_title",
    "wizard.deps_check_error_title",
    "wizard.deps_steam_component_name",
    "wizard.deps_steam_component_installed",
    "wizard.deps_steam_component_pending",
    "wizard.deps_steam_component_legacy",
    "wizard.summary_title",
    "wizard.summary_subtitle_complete",
    "wizard.summary_subtitle_partial",
    "wizard.summary_gdrive_title",
    "wizard.summary_gdrive_connected_found",
    "wizard.summary_gdrive_connected_empty",
    "wizard.summary_gdrive_connected_basic",
    "wizard.summary_gdrive_pending",
    "wizard.summary_deps_title",
    "wizard.summary_deps_installed",
    "wizard.summary_deps_pending",
    "wizard.summary_cloud_callout_title",
    "wizard.summary_cloud_callout_desc",
  ];

  for (const key of requiredKeys) {
    assert.equal(typeof locales["en-US"][key], "string", `Missing en-US key: ${key}`);
    assert.equal(typeof locales["pt-BR"][key], "string", `Missing pt-BR key: ${key}`);
    assert.ok(locales["en-US"][key].trim().length > 0, `Empty en-US value for ${key}`);
    assert.ok(locales["pt-BR"][key].trim().length > 0, `Empty pt-BR value for ${key}`);
  }

  for (const key of enKeys) {
    const enPh = extractPlaceholders(locales["en-US"][key]);
    const ptPh = extractPlaceholders(locales["pt-BR"][key]);
    assert.deepEqual(
      ptPh,
      enPh,
      `Placeholder mismatch for key '${key}': en-US=${JSON.stringify(enPh)} pt-BR=${JSON.stringify(ptPh)}`
    );
  }
});

// ---------------------------------------------------------------------------
// S-19: DOM contracts in index.html
// ---------------------------------------------------------------------------
test("S-19: index.html includes onboarding-wizard.js before app.js, settings reopen button, and overlay before higher modals", () => {
  const html = fs.readFileSync(path.join(uiDir, "index.html"), "utf8");

  const wizardScriptIdx = html.indexOf('<script src="onboarding-wizard.js"></script>');
  const appScriptIdx = html.indexOf('<script src="app.js"></script>');
  assert.ok(wizardScriptIdx !== -1, "onboarding-wizard.js script tag missing");
  assert.ok(appScriptIdx !== -1, "app.js script tag missing");
  assert.ok(wizardScriptIdx < appScriptIdx, "onboarding-wizard.js must load before app.js");

  const settingsStart = html.indexOf('id="page-settings"');
  const settingsEnd = html.indexOf("</section>", settingsStart);
  const reopenBtnIdx = html.indexOf('id="btn-reopen-onboarding-wizard"');
  assert.ok(settingsStart !== -1 && settingsEnd !== -1, "#page-settings section missing");
  assert.ok(
    reopenBtnIdx > settingsStart && reopenBtnIdx < settingsEnd,
    "#btn-reopen-onboarding-wizard must be inside #page-settings"
  );

  const wizardOverlayIdx = html.indexOf('id="onboarding-wizard-overlay"');
  const disclaimerModalIdx = html.indexOf('id="disclaimer-modal"');
  const depsModalIdx = html.indexOf('id="dependencies-modal"');
  assert.ok(wizardOverlayIdx !== -1, "#onboarding-wizard-overlay missing");
  assert.ok(disclaimerModalIdx !== -1, "#disclaimer-modal missing");
  assert.ok(depsModalIdx !== -1, "#dependencies-modal missing");
  assert.ok(
    wizardOverlayIdx < disclaimerModalIdx && wizardOverlayIdx < depsModalIdx,
    "#onboarding-wizard-overlay must precede #disclaimer-modal and #dependencies-modal"
  );
});

// ---------------------------------------------------------------------------
// S-20 (AC-15): z-index invariant and theme-safe Fluent styles in styles.css
// ---------------------------------------------------------------------------
test("S-20 (AC-15): styles.css keeps .wizard-overlay z-index below .fluent-dialog-overlay and uses theme variables", () => {
  const css = fs.readFileSync(path.join(uiDir, "styles.css"), "utf8");

  const dialogMatch = css.match(/\.fluent-dialog-overlay\s*\{[^}]*z-index:\s*(\d+)\s*;/s);
  const wizardMatch = css.match(/\.wizard-overlay\s*\{[^}]*z-index:\s*(\d+)\s*;/s);

  assert.ok(dialogMatch, ".fluent-dialog-overlay z-index rule not found");
  assert.ok(wizardMatch, ".wizard-overlay z-index rule not found");

  const dialogZ = Number(dialogMatch[1]);
  const wizardZ = Number(wizardMatch[1]);
  assert.ok(wizardZ < dialogZ, `Expected .wizard-overlay z-index (${wizardZ}) < .fluent-dialog-overlay (${dialogZ})`);
  assert.equal(wizardZ, 9000);
  assert.equal(dialogZ, 9999);

  const wizardSectionIdx = css.indexOf("First-Run Onboarding Wizard");
  assert.ok(wizardSectionIdx !== -1, "Wizard CSS section header missing");
  const wizardCss = css.slice(wizardSectionIdx);

  assert.ok(wizardCss.includes("var(--dialog-bg)"), "Wizard dialog must use var(--dialog-bg)");
  assert.ok(wizardCss.includes("var(--text-primary)"), "Wizard must use var(--text-primary)");
  assert.ok(wizardCss.includes("var(--card-bg)"), "Wizard must use var(--card-bg)");
  assert.ok(
    !wizardCss.match(/background(?:-color)?:\s*#[0-9a-fA-F]{3,6}\b/),
    "Wizard CSS must not hardcode hex surface backgrounds that break light/dark themes"
  );
});

// ---------------------------------------------------------------------------
// S-21: app.js integration hooks and valid JS syntax
// ---------------------------------------------------------------------------
test("S-21: app.js wires onStageChange, window-revealed event, isHigherModalOpen, settings reopen button, and parses cleanly", () => {
  const appJs = fs.readFileSync(path.join(uiDir, "app.js"), "utf8");
  const wizardJs = fs.readFileSync(path.join(uiDir, "onboarding-wizard.js"), "utf8");
  const i18nJs = fs.readFileSync(path.join(uiDir, "i18n.js"), "utf8");

  // Validate syntax parse of all 3 frontend files
  assert.doesNotThrow(() => new vm.Script(wizardJs, { filename: "onboarding-wizard.js" }));
  assert.doesNotThrow(() => new vm.Script(i18nJs, { filename: "i18n.js" }));
  assert.doesNotThrow(() => new vm.Script(appJs, { filename: "app.js" }));

  assert.ok(appJs.includes("onStageChange"), "app.js must support onStageChange in executeChronoKeepInstall");
  assert.ok(appJs.includes("chronokeep://window-revealed"), "app.js must listen for chronokeep://window-revealed");
  assert.ok(appJs.includes("isHigherModalOpen"), "app.js must guard Escape/dismiss with isHigherModalOpen");
  assert.ok(appJs.includes("btn-reopen-onboarding-wizard"), "app.js must bind #btn-reopen-onboarding-wizard");
  assert.ok(appJs.includes("window.openOnboardingWizard"), "app.js must expose window.openOnboardingWizard");
  assert.ok(appJs.includes("window.getOnboardingWizardState"), "app.js must expose window.getOnboardingWizardState");
  assert.ok(!appJs.includes("rawSafeName"), "app.js must not interpolate rawSafeName into inline onerror");
  assert.ok(
    !appJs.includes("Erro ao verificar dependências:"),
    "app.js must use i18n key modal.dep_check_error instead of hardcoded PT-BR string"
  );
  assert.ok(appJs.includes("modal.dep_check_error"), "app.js must reference modal.dep_check_error");

  // Verify registerWindowRevealListeners runs in DOMContentLoaded before loadInitialData
  const domReadyIdx = appJs.indexOf('document.addEventListener("DOMContentLoaded"');
  const revealRegIdx = appJs.indexOf("registerWindowRevealListeners();", domReadyIdx);
  const loadInitialIdx = appJs.indexOf("loadInitialData()", domReadyIdx);
  assert.ok(domReadyIdx !== -1 && revealRegIdx !== -1 && loadInitialIdx !== -1);
  assert.ok(
    revealRegIdx < loadInitialIdx,
    "registerWindowRevealListeners() must run before loadInitialData() to avoid AC-14 race condition"
  );
});

// ---------------------------------------------------------------------------
// S-22 (PR-Fix #3): clearCloudSource transitions surviving local_vault games
// from cloud -> tools with local_only status and coherent 4-tab counts
// ---------------------------------------------------------------------------
test("S-22 (PR-Fix #3): clearCloudSource updates surviving local_vault entries to tools/local_only with coherent tab counts", () => {
  const store = createGameCatalogStore();

  // Seed 2 cloud-only games from Google Drive + 1 local official Steam game
  store.upsertGames(
    [
      {
        account_id: 12345,
        app_id: 292030,
        name: "The Witcher 3",
        origin: "official",
        origin_label: "Official Steam",
        saves_loaded: true,
        file_count: 1,
        total_bytes: 512,
      },
    ],
    { source: "local", replaceSource: true }
  );

  store.upsertGames(
    [
      {
        account_id: 12345,
        app_id: 1091500,
        name: "Cyberpunk 2077",
        origin: "cloud",
        origin_label: "Google Drive",
        file_count: 2,
        total_bytes: 4096,
        total_size_formatted: "4.0 KB",
        change_number: 5,
        in_cloud: true,
        saves_loaded: true,
      },
      {
        account_id: 12345,
        app_id: 1245620,
        name: "ELDEN RING",
        origin: "cloud",
        origin_label: "Google Drive",
        file_count: 1,
        total_bytes: 2048,
        total_size_formatted: "2.0 KB",
        change_number: 3,
        in_cloud: true,
        saves_loaded: true,
      },
    ],
    { source: "gdrive_cloud", replaceSource: true }
  );

  // Download Cyberpunk 2077 to Local Vault (adds "local_vault" source)
  const dlApplied = store.applyCloudDownloadResult("1091500", 12345, {
    downloaded_files: 2,
    total_bytes: 4096,
    total_size_formatted: "4.0 KB",
    cloud_cn: 5,
    last_sync_ts: 1760000000,
  });
  assert.equal(dlApplied.applied, true);
  assert.equal(store.getGame("1091500").cloud_status, "synced");

  // Disconnect Google Drive -> clearCloudSource()
  const cleared = store.clearCloudSource();

  // ELDEN RING had only gdrive_cloud -> removed
  assert.equal(store.getGame("1245620"), undefined);
  assert.ok(cleared.removedKeys.includes("1245620"));

  // Cyberpunk 2077 survives via local_vault -> origin becomes "tools" (NOT "cloud" or "official")
  const survived = store.getGame("1091500");
  assert.ok(survived, "downloaded local_vault game must survive disconnect");
  assert.equal(survived.origin, "tools");
  assert.notEqual(survived.origin_label, "Google Drive");
  assert.equal(survived.in_cloud, false);
  assert.equal(survived.cloud_status, "local_only");
  assert.equal(survived.sources.has("gdrive_cloud"), false);
  assert.equal(survived.sources.has("local_vault"), true);
  assert.ok(cleared.originChangedKeys.includes("1091500"));

  // Tab counts must be 100% coherent: tools(1) + official(1) = all(2), cloud(0)
  assert.deepEqual(cleared.counts, { tools: 1, official: 1, cloud: 0, all: 2 });
  assert.deepEqual(store.getCounts(), { tools: 1, official: 1, cloud: 0, all: 2 });
});
