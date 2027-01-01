/**
 * ChronoKeep — Modern Fluent UI Frontend Controller
 * Communicates with Rust backend via Tauri v2 window.__TAURI__.core.invoke
 */

// Helper to invoke Tauri commands with safety
async function invokeBackend(cmd, args = {}) {
  if (window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke) {
    return await window.__TAURI__.core.invoke(cmd, args);
  } else {
    console.warn(`[ChronoKeep Mock] Command '${cmd}' called with:`, args);
    return null;
  }
}

// State
let appConfig = {
  steam_dir: "",
  vault_dir: "",
  port: 39771,
  gdrive_connected: false,
  max_upload_mb: 512,
  theme: "dark",
  language: "system",
  backup_provider: "gdrive",
  debug_mode: false,
  notifications: true,
  guardian: true,
  minimize_to_tray: true,
  notify_close_to_tray: true,
  launch_gui_with_steam: true,
  autostart: false,
  update_channel: "stable",
};
let defaultVaultDir = "";
let osLocale = "";
let sysInfoCache = null;

let daemonOnline = false;
let toastTimeout = null;
let updateCheckRequestId = 0;

function isBetaVersionString(ver) {
  return typeof ver === "string" && /-beta\.[1-9]\d*/i.test(ver);
}

function isAnyInstalledBeta() {
  if (sysInfoCache && sysInfoCache.installed_is_beta) return true;
  if (lastUpdateCheckResult && lastUpdateCheckResult.installed_is_beta) return true;
  if (sysInfoCache) {
    const versions = [
      sysInfoCache.version,
      sysInfoCache.gui_version,
      sysInfoCache.daemon_version,
      sysInfoCache.dll_version,
    ];
    if (versions.some((v) => isBetaVersionString(v))) return true;
  }
  return false;
}

function refreshBetaIndicators() {
  const normalizedChannel = appConfig.update_channel === "beta" ? "beta" : "stable";
  const channelIsBeta = normalizedChannel === "beta";
  const installedIsBeta = isAnyInstalledBeta();
  const showBadge = channelIsBeta || installedIsBeta;
  const tooltipKey = channelIsBeta
    ? "home.beta_badge_tooltip_channel"
    : "home.beta_badge_tooltip_installed";
  const tooltipText = t(tooltipKey);

  const headerBadge = document.getElementById("header-beta-badge");
  if (headerBadge) {
    headerBadge.style.display = showBadge ? "inline-flex" : "none";
    headerBadge.textContent = t("common.beta_badge");
    headerBadge.title = tooltipText;
  }

  const heroBadge = document.getElementById("hero-beta-badge");
  if (heroBadge) {
    heroBadge.style.display = showBadge ? "inline-flex" : "none";
    heroBadge.textContent = t("common.beta_badge");
    heroBadge.title = tooltipText;
  }

  const channelSelect = document.getElementById("select-update-channel");
  if (channelSelect && channelSelect.value !== normalizedChannel) {
    channelSelect.value = normalizedChannel;
  }

  const channelNote = document.getElementById("update-channel-beta-note");
  if (channelNote) {
    channelNote.style.display = channelIsBeta ? "block" : "none";
    channelNote.textContent = t("settings.update_channel_beta_notice");
  }

  const waitingBanner = document.getElementById("update-beta-waiting-banner");
  if (waitingBanner) {
    const shouldShowWaiting =
      !channelIsBeta &&
      installedIsBeta &&
      (lastUpdateCheckResult
        ? !!lastUpdateCheckResult.beta_on_stable_waiting
        : true);
    if (shouldShowWaiting) {
      waitingBanner.style.display = "flex";
      waitingBanner.innerHTML = `<span>ℹ️</span><span>${escapeHtml(t("settings.banner_beta_waiting_stable"))}</span>`;
    } else {
      waitingBanner.style.display = "none";
    }
  }
}

function formatVersionLabel(val) {
  if (!val) return "-";
  const lower = String(val).trim().toLowerCase();
  if (lower === "não instalado" || lower === "nao instalado" || lower === "not installed") {
    return t("common.not_installed");
  }
  if (lower === "instalado" || lower === "installed") {
    return t("common.installed");
  }
  return val;
}

function formatSaveSource(source) {
  if (!source) return t("saves.source_vault_local");
  const norm = String(source).trim().toLowerCase();
  if (norm === "steam_userdata" || norm === "steam userdata") {
    return t("saves.source_steam_userdata");
  }
  if (norm === "steam_vault" || norm === "steam + cofre" || norm === "steam + vault") {
    return t("saves.source_steam_vault");
  }
  if (norm === "vault_local" || norm === "cofre local" || norm === "local vault") {
    return t("saves.source_vault_local");
  }
  if (norm === "autocloud") {
    return t("saves.source_autocloud");
  }
  if (norm === "autocloud_vault" || norm === "autocloud + cofre" || norm === "autocloud + vault") {
    return t("saves.source_autocloud_vault");
  }
  if (norm === "steam_autocloud" || norm === "steam + autocloud") {
    return t("saves.source_steam_autocloud");
  }
  if (
    norm === "steam_autocloud_vault" ||
    norm === "steam + autocloud + cofre" ||
    norm === "steam + autocloud + vault"
  ) {
    return t("saves.source_steam_autocloud_vault");
  }
  return source;
}
window.formatSaveSource = formatSaveSource;

function applyLanguage(pref, refreshDynamic = true) {
  const normalizedPref = pref || "system";
  appConfig.language = normalizedPref;
  try {
    localStorage.setItem("chronokeep_lang_pref", normalizedPref);
  } catch (_) {}

  if (window.ChronoI18n) {
    const resolved = window.ChronoI18n.resolveLocale(normalizedPref, osLocale);
    window.ChronoI18n.setLocale(resolved);
    window.ChronoI18n.applyI18nToDOM();
    const rawVer = (sysInfoCache && sysInfoCache.version) ? sysInfoCache.version : "v1.0.5";
    const vStr = rawVer.startsWith("v") ? rawVer : `v${rawVer}`;
    const heroVerEl = document.getElementById("hero-version");
    if (heroVerEl) heroVerEl.textContent = t("home.hero_version", { version: vStr });
  }

  const langSelect = document.getElementById("select-language");
  if (langSelect && langSelect.value !== normalizedPref) {
    langSelect.value = normalizedPref;
  }

  if (refreshDynamic) {
    refreshDynamicUI();
  }
}

function refreshSystemInfoUI() {
  if (!sysInfoCache) return;
  const ostPill = document.getElementById("ost-status-pill");
  const btnEnableOst = document.getElementById("btn-home-enable-ost");
  if (ostPill) {
    if (sysInfoCache.opensteamtool_active) {
      ostPill.textContent = t("status.ost_active");
      ostPill.className = "status-pill active";
      if (btnEnableOst) btnEnableOst.style.display = "none";
    } else {
      ostPill.textContent = t("status.ost_inactive");
      ostPill.className = "status-pill";
      if (btnEnableOst) btnEnableOst.style.display = "inline-flex";
    }
  }

  if (sysInfoCache.version) {
    const vStr = sysInfoCache.version.startsWith("v") ? sysInfoCache.version : `v${sysInfoCache.version}`;
    const verEl = document.getElementById("about-version");
    if (verEl) verEl.textContent = vStr;
    const heroVerEl = document.getElementById("hero-version") || document.querySelector(".hero-version");
    if (heroVerEl) heroVerEl.textContent = t("home.hero_version", { version: vStr });
  }

  const elGui = document.getElementById("sidebar-ver-gui");
  const elDll = document.getElementById("sidebar-ver-dll");
  const elDaemon = document.getElementById("sidebar-ver-daemon");
  if (elGui && sysInfoCache.gui_version) elGui.textContent = formatVersionLabel(sysInfoCache.gui_version);
  if (elDll && sysInfoCache.dll_version) elDll.textContent = formatVersionLabel(sysInfoCache.dll_version);
  if (elDaemon && sysInfoCache.daemon_version) elDaemon.textContent = formatVersionLabel(sysInfoCache.daemon_version);

  const metaDaemon = document.getElementById("meta-daemon-cur");
  const metaBridge = document.getElementById("meta-bridge-cur");
  if (metaDaemon && sysInfoCache.daemon_version) metaDaemon.textContent = formatVersionLabel(sysInfoCache.daemon_version);
  if (metaBridge && sysInfoCache.dll_version) metaBridge.textContent = formatVersionLabel(sysInfoCache.dll_version);

  const legacyBanner = document.getElementById("home-legacy-bridge-banner");
  if (legacyBanner) {
    if (sysInfoCache.legacy_bridge_detected) {
      legacyBanner.style.display = "flex";
    } else {
      legacyBanner.style.display = "none";
    }
  }

  refreshBetaIndicators();
}

function syncBehaviorSettingsUI() {
  const checkNotif = document.getElementById("check-notifications");
  if (checkNotif) {
    checkNotif.checked = appConfig.notifications !== false;
  }

  const trayEnabled = appConfig.minimize_to_tray !== false;
  const checkMinimizeTray = document.getElementById("check-minimize-to-tray");
  if (checkMinimizeTray) {
    checkMinimizeTray.checked = trayEnabled;
  }

  const checkNotifyClose = document.getElementById("check-notify-close-to-tray");
  if (checkNotifyClose) {
    checkNotifyClose.checked = appConfig.notify_close_to_tray !== false;
    checkNotifyClose.disabled = !trayEnabled;
  }

  const rowNotifyClose = document.getElementById("row-notify-close-to-tray");
  if (rowNotifyClose && rowNotifyClose.classList) {
    rowNotifyClose.classList.toggle("is-disabled", !trayEnabled);
  }

  const checkLaunchSteam = document.getElementById("check-launch-gui-with-steam");
  if (checkLaunchSteam) {
    checkLaunchSteam.checked = appConfig.launch_gui_with_steam !== false;
  }

  const checkGuardian = document.getElementById("check-guardian");
  if (checkGuardian) {
    checkGuardian.checked = appConfig.guardian !== false;
  }

  const checkAutostart = document.getElementById("check-autostart");
  if (checkAutostart) {
    checkAutostart.checked = !!appConfig.autostart;
  }
}

async function refreshWindowsAutostartState() {
  try {
    const real = await invokeBackend("get_windows_autostart_state");
    if (typeof real === "boolean") {
      appConfig.autostart = real;
      const checkAutostart = document.getElementById("check-autostart");
      if (checkAutostart) {
        checkAutostart.checked = real;
      }
    }
  } catch (err) {
    console.debug("refreshWindowsAutostartState failed:", err);
  }
}

async function reloadSystemState() {
  try {
    const sysInfo = await invokeBackend("get_system_info");
    if (sysInfo) {
      sysInfoCache = sysInfo;
      refreshSystemInfoUI();
    }
    const cfg = await invokeBackend("get_config");
    if (cfg) {
      appConfig = { ...appConfig, ...cfg };
      if (!appConfig.vault_dir) {
        appConfig.vault_dir = defaultVaultDir;
      }
      syncBehaviorSettingsUI();
    }
    await checkDaemon();
  } catch (err) {
    console.error("reloadSystemState failed:", err);
  }
}

function refreshDynamicUI() {
  refreshSystemInfoUI();
  updateDaemonStatusUI(daemonOnline, appConfig.port);
  updateGDriveStatusUI(appConfig.gdrive_connected);
  renderSavesTable();
  if (lastUpdateCheckResult) {
    renderUpdateCheckResultUI(lastUpdateCheckResult);
  } else {
    refreshBetaIndicators();
  }
  if (typeof updateGamesCounts === "function") {
    updateGamesCounts();
  }
  if (typeof updateHiddenGamesButtonBadge === "function") {
    updateHiddenGamesButtonBadge();
  }
  if (typeof renderCloudAccountFilterSelect === "function") {
    renderCloudAccountFilterSelect();
  }
  if (typeof renderGamesCloudBanner === "function") {
    renderGamesCloudBanner();
  }
  if (typeof updateGamesRefreshIndicator === "function") {
    updateGamesRefreshIndicator();
  }
  if (typeof updateCloudRateLimitActionControls === "function") {
    updateCloudRateLimitActionControls();
  }
  if (typeof renderPostConnectDiscoveryBanners === "function" && cloudDiscoveryState && cloudDiscoveryState.status !== "idle") {
    renderPostConnectDiscoveryBanners(cloudDiscoveryState);
  }
  const gamesPage = document.getElementById("page-games");
  if (gamesPage && gamesPage.classList.contains("active") && typeof renderGamesCatalog === "function") {
    renderGamesCatalog();
  }
  if (typeof isHiddenGamesModalOpen === "function" && isHiddenGamesModalOpen()) {
    renderHiddenGamesModal();
  }
  if (typeof isGameDetailModalOpen === "function" && isGameDetailModalOpen() && selectedGame) {
    refreshOpenGameDetailModal(selectedGame);
    if (typeof updateDetailOriginalSaveButton === "function") {
      updateDetailOriginalSaveButton(
        document.getElementById("btn-detail-open-original-save"),
        detailOriginalSaveLastResult
      );
    }
    if (currentDetailSaveDetails && typeof renderGameSaveDetailsSection === "function") {
      renderGameSaveDetailsSection(selectedGame, currentDetailSaveDetails);
    }
  }
  const logsPage = document.getElementById("page-logs");
  if (logsPage && logsPage.classList.contains("active")) {
    loadLogs();
  }
  if (typeof updateLogSelectionUI === "function") {
    updateLogSelectionUI();
  }
  if (onboardingWizard && onboardingWizard.getState().isOpen) {
    renderOnboardingWizard(onboardingWizard.getState());
  }
  if (typeof refreshAchievementsManagerLanguageUI === "function") {
    refreshAchievementsManagerLanguageUI();
  }
}

function showToast(message, duration = 3500) {
  const toast = document.getElementById("toast");
  if (!toast) return;
  const timeoutMs = (typeof duration === "number" && duration > 0) ? duration : 5000;
  toast.textContent = message;
  toast.classList.add("show");
  if (toastTimeout) clearTimeout(toastTimeout);
  toastTimeout = setTimeout(() => {
    toast.classList.remove("show");
  }, timeoutMs);
}

// --------------------------------------------------------------------------
// First-Run Disclaimer Modal
// --------------------------------------------------------------------------
function isDisclaimerAccepted() {
  try {
    return localStorage.getItem("chronokeep_disclaimer_accepted") === "true";
  } catch (_) {
    return false;
  }
}

function clearDisclaimerAcceptance() {
  try {
    localStorage.removeItem("chronokeep_disclaimer_accepted");
  } catch (_) {}
}

function confirmDisclaimer({ force = false } = {}) {
  if (!force && isDisclaimerAccepted()) {
    return Promise.resolve(true);
  }

  return new Promise((resolve) => {
    const modal = document.getElementById("disclaimer-modal");
    const btnCancel = document.getElementById("btn-disclaimer-cancel");
    const btnAccept = document.getElementById("btn-disclaimer-accept");
    if (!modal || !btnCancel || !btnAccept) {
      resolve(true);
      return;
    }

    modal.style.display = "flex";

    const onKeydown = (e) => {
      if (e.key === "Escape") {
        cleanup(false);
      }
    };

    const onOverlayClick = (e) => {
      if (e.target === modal) {
        cleanup(false);
      }
    };

    const cleanup = (accepted) => {
      window.removeEventListener("keydown", onKeydown);
      modal.removeEventListener("click", onOverlayClick);
      modal.style.display = "none";
      btnCancel.onclick = null;
      btnAccept.onclick = null;
      resolve(accepted);
    };

    btnCancel.onclick = () => cleanup(false);

    btnAccept.onclick = () => {
      try {
        localStorage.setItem("chronokeep_disclaimer_accepted", "true");
      } catch (_) {}
      cleanup(true);
    };

    modal.addEventListener("click", onOverlayClick);
    window.addEventListener("keydown", onKeydown);
  });
}

function ensureDisclaimerAccepted(onAccepted, options = {}) {
  confirmDisclaimer(options).then((accepted) => {
    if (accepted && typeof onAccepted === "function") {
      onAccepted();
    }
  });
}

window.confirmDisclaimer = confirmDisclaimer;

function openUninstallModal() {
  const modal = document.getElementById("uninstall-modal");
  const btnCancel = document.getElementById("btn-uninstall-cancel");
  const btnConfirm = document.getElementById("btn-uninstall-confirm");
  const checkRestore = document.getElementById("check-restore-saves-on-uninstall");
  const vaultLocEl = document.getElementById("uninstall-vault-location");
  if (!modal || !btnCancel || !btnConfirm) return;

  if (checkRestore) {
    checkRestore.checked = false;
  }
  if (vaultLocEl) {
    const inputVault = document.getElementById("input-vault-dir")?.value?.trim();
    vaultLocEl.textContent = inputVault || appConfig.vault_dir || "—";
  }

  btnConfirm.disabled = false;
  btnConfirm.textContent = t("modal.uninstall_confirm");
  modal.style.display = "flex";

  const closeModal = () => {
    modal.style.display = "none";
    btnCancel.onclick = null;
    btnConfirm.onclick = null;
    btnConfirm.disabled = false;
    btnConfirm.textContent = t("modal.uninstall_confirm");
  };

  btnCancel.onclick = closeModal;

  btnConfirm.onclick = async () => {
    btnConfirm.disabled = true;
    btnConfirm.textContent = t("modal.uninstall_working");
    const restoreSaves = checkRestore ? checkRestore.checked : false;

    try {
      const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
      const inputVault = document.getElementById("input-vault-dir")?.value?.trim();
      const steamDir = inputSteam || appConfig.steam_dir;
      const vaultDir = inputVault || appConfig.vault_dir;

      const res = await invokeBackend("uninstall_chronokeep", {
        restoreToSteam: restoreSaves,
        steamDir: steamDir || null,
        vaultDir: vaultDir || null,
      });

      closeModal();
      if (res && res.success) {
        clearDisclaimerAcceptance();
        showToast(res.message, 8000);
        await reloadSystemState();
      } else {
        showToast(t("toast.uninstall_failed", { error: res ? res.message : t("common.unknown_error") }));
      }
    } catch (e) {
      closeModal();
      showToast(t("toast.uninstall_exception", { error: e }));
    }
  };
}

function setupUploadLimitHelpModal() {
  const btnHelp = document.getElementById("btn-upload-limit-help");
  const modal = document.getElementById("upload-limit-modal");
  const btnClose = document.getElementById("btn-upload-limit-close");

  if (!btnHelp || !modal || !btnClose) return;

  const openModal = () => {
    modal.style.display = "flex";
  };

  const closeModal = () => {
    modal.style.display = "none";
  };

  btnHelp.addEventListener("click", (e) => {
    e.preventDefault();
    e.stopPropagation();
    openModal();
  });

  btnClose.addEventListener("click", closeModal);

  modal.addEventListener("click", (e) => {
    if (e.target === modal) {
      closeModal();
    }
  });

  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && modal.style.display === "flex") {
      closeModal();
    }
  });
}

window.openExternalUrl = (url) => {
  if (url) {
    invokeBackend("open_url", { url }).catch(() => {});
  }
};

window.triggerRepairBridgeFromModal = () => {
  document.getElementById("btn-dep-cancel")?.click();
  document.getElementById("btn-repair-legacy-bridge")?.click();
};

let currentDependenciesReport = null;

async function checkAndShowDependenciesModal(onProceed = null, options = {}) {
  const modal = document.getElementById("dependencies-modal");
  const listEl = document.getElementById("dep-items-list");
  const btnRefresh = document.getElementById("btn-dep-refresh");
  const btnCancel = document.getElementById("btn-dep-cancel");
  const btnProceed = document.getElementById("btn-dep-proceed");
  const bannerCallout = document.getElementById("dep-banner-callout");
  const bannerIcon = document.getElementById("dep-banner-icon");
  const bannerTitle = document.getElementById("dep-banner-title");
  const bannerDesc = document.getElementById("dep-banner-desc");

  if (!modal || !listEl) return false;

  const showProceed = options.showProceed !== undefined ? Boolean(options.showProceed) : Boolean(onProceed);

  return new Promise((resolve) => {
    let settled = false;
    currentDependenciesReport = null;

    if (btnProceed) {
      btnProceed.style.display = showProceed ? "inline-flex" : "none";
      btnProceed.disabled = true;
      btnProceed.title = "";
    }

    const onKeydown = (e) => {
      if (e.key === "Escape") {
        closeModal(false);
      }
    };

    const closeModal = (proceeded = false) => {
      if (settled) return;
      settled = true;
      window.removeEventListener("keydown", onKeydown);
      modal.style.display = "none";
      if (btnRefresh) btnRefresh.onclick = null;
      if (btnCancel) btnCancel.onclick = null;
      if (btnProceed) btnProceed.onclick = null;
      modal.onclick = null;
      resolve(Boolean(proceeded));
    };

    const renderReport = (report) => {
      if (report.has_missing_required) {
        bannerCallout.className = "dialog-callout warning";
        bannerIcon.textContent = "❌";
        bannerTitle.textContent = t("modal.dep_banner_missing_req_title");
        bannerDesc.textContent = t("modal.dep_banner_missing_req_desc");
      } else if (report.has_missing_third_party) {
        bannerCallout.className = "dialog-callout warning";
        bannerIcon.textContent = "⚠️";
        bannerTitle.textContent = t("modal.dep_banner_tp_warn_title");
        bannerDesc.textContent = t("modal.dep_banner_tp_warn_desc");
      } else {
        bannerCallout.className = "dialog-callout safe";
        bannerIcon.textContent = "✓";
        bannerTitle.textContent = t("modal.dep_banner_all_ok_title");
        bannerDesc.textContent = t("modal.dep_banner_all_ok_desc");
      }

      listEl.innerHTML = report.items.map((item) => {
        const iconColor = item.is_installed ? "green" : (item.is_required ? "orange" : "cyan");
        const pillClass = item.is_installed ? "active" : (item.is_required ? "error" : "warning");
        let actionBtn = "";

        if (item.action_type === "download" || item.action_type === "search") {
          const btnStyle = item.action_type === "download" ? "btn-primary" : "btn-secondary";
          actionBtn = `
            <button type="button" class="btn ${btnStyle} btn-sm" style="margin-top: 8px; font-size: 11.5px; padding: 5px 12px;" onclick="window.openExternalUrl('${item.action_target}')">
              ${item.action_label}
            </button>
          `;
        } else if (item.action_type === "repair_bridge") {
          actionBtn = `
            <button type="button" class="btn btn-primary btn-sm" style="margin-top: 8px; font-size: 11.5px; padding: 5px 12px; background: #D97706; border-color: #F59E0B;" onclick="window.triggerRepairBridgeFromModal()">
              ${item.action_label}
            </button>
          `;
        }

        const iconPath = item.is_installed
          ? '<polyline points="20 6 9 17 4 12"></polyline>'
          : (item.is_required
            ? '<circle cx="12" cy="12" r="10"></circle><line x1="15" y1="9" x2="9" y2="15"></line><line x1="9" y1="9" x2="15" y2="15"></line>'
            : '<circle cx="12" cy="12" r="10"></circle><line x1="12" y1="8" x2="12" y2="12"></line><line x1="12" y1="16" x2="12.01" y2="16"></line>');

        return `
          <div class="settings-card" style="padding: 12px 14px; margin: 0; background: var(--bg-subtle); border-radius: var(--radius-sm); border: 1px solid var(--card-border);">
            <div class="card-left" style="gap: 12px; align-items: flex-start; width: 100%;">
              <div class="card-icon-box ${iconColor}" style="margin-top: 2px;">
                <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                  ${iconPath}
                </svg>
              </div>
              <div class="card-text" style="flex: 1;">
                <div style="display: flex; align-items: center; justify-content: space-between; gap: 8px; flex-wrap: wrap;">
                  <span class="card-name" style="font-weight: 600;">${item.name}</span>
                  <span class="status-pill ${pillClass}">
                    ${item.status_text}
                  </span>
                </div>
                <div class="card-desc" style="margin-top: 4px; line-height: 1.45;">${item.description}</div>
                ${actionBtn}
              </div>
            </div>
          </div>
        `;
      }).join("");

      if (btnProceed) {
        if (showProceed) {
          btnProceed.style.display = "inline-flex";
          if (!report.can_install) {
            btnProceed.disabled = true;
            btnProceed.title = t("modal.dep_banner_missing_req_desc");
          } else {
            btnProceed.disabled = false;
            btnProceed.title = "";
          }
        } else {
          btnProceed.style.display = "none";
        }
      }
    };

    const loadReport = async () => {
      listEl.innerHTML = `<div style="text-align: center; padding: 24px; color: var(--text-secondary);">${t("common.command_sent")}</div>`;
      try {
        const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
        const steamDir = inputSteam || appConfig.steam_dir;
        const report = await invokeBackend("check_system_dependencies", { steamDir: steamDir || null });
        if (settled) return;
        currentDependenciesReport = report;
        renderReport(report);
      } catch (e) {
        if (settled) return;
        listEl.innerHTML = `<div style="color: var(--error-color); padding: 12px;">${escapeHtml(t("modal.dep_check_error", { error: String(e) }))}</div>`;
      }
    };

    if (btnRefresh) btnRefresh.onclick = () => loadReport();
    if (btnCancel) btnCancel.onclick = () => closeModal(false);

    if (btnProceed) {
      btnProceed.onclick = () => {
        if (currentDependenciesReport && currentDependenciesReport.can_install) {
          closeModal(true);
          if (typeof onProceed === "function") {
            onProceed();
          }
        }
      };
    }

    modal.onclick = (e) => {
      if (e.target === modal) closeModal(false);
    };
    window.addEventListener("keydown", onKeydown);

    modal.style.display = "flex";
    loadReport();
  });
}

let isInstallingChronoKeep = false;

async function executeChronoKeepInstall({
  forceDisclaimer = true,
  steamDir = null,
  vaultDir = null,
  onStageChange = null,
} = {}) {
  const emitStage = (stage, payload) => {
    if (typeof onStageChange === "function") {
      try {
        onStageChange(stage, payload);
      } catch (_) {}
    }
  };

  if (isInstallingChronoKeep) {
    return { status: "busy" };
  }

  emitStage("disclaimer");
  const accepted = await confirmDisclaimer({ force: forceDisclaimer });
  if (!accepted) {
    emitStage("cancelled");
    return { status: "cancelled", stage: "disclaimer" };
  }

  if (isInstallingChronoKeep) {
    return { status: "busy" };
  }

  isInstallingChronoKeep = true;
  emitStage("installing");
  showToast(t("toast.installing_steam"));
  const tileInstall = document.getElementById("tile-install");
  if (tileInstall) {
    tileInstall.style.pointerEvents = "none";
    tileInstall.style.opacity = "0.65";
  }

  try {
    const resolvedSteamDir =
      (steamDir && steamDir.trim()) ||
      document.getElementById("input-steam-dir")?.value?.trim() ||
      appConfig.steam_dir;
    const resolvedVaultDir =
      (vaultDir && vaultDir.trim()) ||
      document.getElementById("input-vault-dir")?.value?.trim() ||
      appConfig.vault_dir;

    const res = await invokeBackend("install_chronokeep", {
      steamDir: resolvedSteamDir,
      vaultDir: resolvedVaultDir,
    });
    if (res && res.success) {
      showToast(res.message);
      await reloadSystemState();
      emitStage("installed", res);
      return { status: "installed", result: res };
    } else {
      showToast(res ? res.message : t("toast.install_failed"));
      emitStage("failed", res);
      return { status: "failed", result: res };
    }
  } catch (e) {
    showToast(t("toast.install_error", { error: e }));
    emitStage("failed", e);
    return { status: "failed", error: e };
  } finally {
    isInstallingChronoKeep = false;
    if (tileInstall) {
      tileInstall.style.pointerEvents = "auto";
      tileInstall.style.opacity = "1";
    }
  }
}

async function startChronoKeepInstallFlow({
  showDependenciesIfNeeded = true,
  alwaysShowDependencies = false,
  forceDisclaimer = true,
  steamDir = null,
  vaultDir = null,
} = {}) {
  if (alwaysShowDependencies) {
    const proceeded = await checkAndShowDependenciesModal(null, { showProceed: true });
    if (!proceeded) {
      return { status: "cancelled", stage: "dependencies" };
    }
    return await executeChronoKeepInstall({ forceDisclaimer, steamDir, vaultDir });
  }

  if (showDependenciesIfNeeded) {
    const resolvedSteamDir =
      (steamDir && steamDir.trim()) ||
      document.getElementById("input-steam-dir")?.value?.trim() ||
      appConfig.steam_dir;
    let allOk = false;
    try {
      const report = await invokeBackend("check_system_dependencies", {
        steamDir: resolvedSteamDir || null,
      });
      allOk = Boolean(report && report.all_ok);
    } catch (_) {
      allOk = false;
    }

    if (allOk) {
      return await executeChronoKeepInstall({ forceDisclaimer, steamDir, vaultDir });
    }

    const proceeded = await checkAndShowDependenciesModal(null, { showProceed: true });
    if (!proceeded) {
      return { status: "cancelled", stage: "dependencies" };
    }
    return await executeChronoKeepInstall({ forceDisclaimer, steamDir, vaultDir });
  }

  return await executeChronoKeepInstall({ forceDisclaimer, steamDir, vaultDir });
}

window.executeChronoKeepInstall = executeChronoKeepInstall;
window.startChronoKeepInstallFlow = startChronoKeepInstallFlow;

// --------------------------------------------------------------------------
// Navigation (NavigationView)
// --------------------------------------------------------------------------
function navigateToPage(pageId, targetElementId = null) {
  const navItems = document.querySelectorAll(".nav-item[data-page]");
  const pages = document.querySelectorAll(".page");
  const targetBtn = document.querySelector(`.nav-item[data-page="${pageId}"]`);

  navItems.forEach((i) => i.classList.remove("active"));
  if (targetBtn) {
    targetBtn.classList.add("active");
    const badge = targetBtn.querySelector(".badge-pill");
    if (badge) {
      badge.remove();
      try {
        localStorage.setItem(`seen_badge_${pageId}`, "true");
      } catch (_) {}
    }
  }

  pages.forEach((p) => {
    if (p.id === `page-${pageId}`) {
      p.classList.add("active");
    } else {
      p.classList.remove("active");
    }
  });

  if (pageId === "logs") {
    loadLogs();
  } else if (pageId === "settings") {
    refreshWindowsAutostartState();
  } else if (pageId === "cloud-saves") {
    scanSaves();
  } else if (pageId === "games") {
    if (gameCatalogStore.hasLoadedOnce()) {
      updateGamesCounts();
      renderGamesCloudBanner();
      renderGamesCatalog();
      updateCloudRateLimitActionControls();
    } else {
      loadGamesCatalog({ force: false, silent: false });
    }
    if (appConfig.gdrive_connected) {
      syncCloudRateLimitFromBackend().catch(() => {});
    }
  } else if (pageId === "achievements") {
    if (typeof onEnterAchievementsPage === "function") {
      onEnterAchievementsPage();
    }
  } else if (pageId === "about") {
    if (!lastUpdateCheckResult) {
      checkForUpdates(false);
    }
  }

  if (targetElementId) {
    setTimeout(() => {
      const target = document.getElementById(targetElementId);
      if (target) {
        target.scrollIntoView({ behavior: "smooth", block: "start" });
        target.classList.add("highlight-card");
        setTimeout(() => target.classList.remove("highlight-card"), 2000);
      }
    }, 120);
  }
}

function setupNavigation() {
  const navItems = document.querySelectorAll(".nav-item[data-page]");

  const activatePage = (btn, pageId) => {
    const activeAchPage = document.getElementById("page-achievements");
    if (
      activeAchPage &&
      activeAchPage.classList.contains("active") &&
      pageId !== "achievements" &&
      typeof confirmDiscardUnsavedAchievements === "function" &&
      pageAchievementsController &&
      pageAchievementsController.hasUnsavedChanges()
    ) {
      confirmDiscardUnsavedAchievements(pageAchievementsController, () => {
        navigateToPage(pageId);
      });
      return;
    }
    navigateToPage(pageId);
  };

  navItems.forEach((btn) => {
    const pageId = btn.getAttribute("data-page");
    try {
      if (localStorage.getItem(`seen_badge_${pageId}`)) {
        const badge = btn.querySelector(".badge-pill");
        if (badge) badge.remove();
      }
    } catch (_) {}

    btn.addEventListener("click", () => {
      if (pageId === "cloud-saves" && !isDisclaimerAccepted()) {
        ensureDisclaimerAccepted(() => {
          activatePage(btn, pageId);
        });
        return;
      }
      activatePage(btn, pageId);
    });
  });

  // Global search navigation (bilingual PT-BR & EN-US)
  const searchInput = document.getElementById("global-search");
  if (searchInput) {
    searchInput.addEventListener("input", (e) => {
      const q = e.target.value.toLowerCase().trim();
      if (!q) return;
      if (q.includes("log")) {
        document.querySelector("[data-page='logs']")?.click();
      } else if (
        q.includes("save") ||
        q.includes("nuvem") ||
        q.includes("cloud") ||
        q.includes("orfao") ||
        q.includes("órfao") ||
        q.includes("orphan")
      ) {
        document.querySelector("[data-page='cloud-saves']")?.click();
      } else if (
        q.includes("provedor") ||
        q.includes("provider") ||
        q.includes("backup") ||
        q.includes("drive") ||
        q.includes("gdrive") ||
        q.includes("cofre") ||
        q.includes("vault")
      ) {
        document.querySelector("[data-page='providers']")?.click();
      } else if (
        q.includes("steam") ||
        q.includes("porta") ||
        q.includes("port") ||
        q.includes("tema") ||
        q.includes("theme") ||
        q.includes("idioma") ||
        q.includes("lang") ||
        q.includes("config") ||
        q.includes("setting") ||
        q.includes("update") ||
        q.includes("atualiza")
      ) {
        document.querySelector("[data-page='settings']")?.click();
      } else if (q.includes("sobre") || q.includes("about")) {
        document.querySelector("[data-page='about']")?.click();
      } else if (q.includes("inicio") || q.includes("início") || q.includes("home") || q.includes("daemon")) {
        document.querySelector("[data-page='home']")?.click();
      }
    });
  }
}

function updateProviderPanel(provider) {
  const panelGdrive = document.getElementById("panel-provider-gdrive");
  const panelLocal = document.getElementById("panel-provider-local");
  if (provider === "local") {
    if (panelGdrive) panelGdrive.style.display = "none";
    if (panelLocal) panelLocal.style.display = "flex";
  } else {
    if (panelGdrive) panelGdrive.style.display = "flex";
    if (panelLocal) panelLocal.style.display = "none";
  }
}

// --------------------------------------------------------------------------
// Status Updates
// --------------------------------------------------------------------------
function updateDaemonStatusUI(online, port) {
  daemonOnline = online;
  const dot = document.getElementById("global-status-dot");
  const text = document.getElementById("global-status-text");
  const heroBadge = document.getElementById("hero-daemon-badge");
  const toggle = document.getElementById("toggle-daemon");
  const tileLabel = document.getElementById("tile-daemon-label");
  const cardDesc = document.getElementById("card-desc-daemon");

  if (online) {
    if (dot) dot.className = "status-dot online";
    if (text) text.textContent = t("status.daemon_active");
    if (heroBadge) {
      heroBadge.innerHTML = `<span class="badge-dot online"></span><span class="badge-text">${escapeHtml(t("status.daemon_active"))}</span>`;
    }
    if (toggle) toggle.checked = true;
    if (tileLabel) tileLabel.textContent = t("home.tile_stop_daemon");
    if (cardDesc) cardDesc.textContent = t("home.daemon_desc_online");
  } else {
    if (dot) dot.className = "status-dot offline";
    if (text) text.textContent = t("status.daemon_inactive");
    if (heroBadge) {
      heroBadge.innerHTML = `<span class="badge-dot offline"></span><span class="badge-text">${escapeHtml(t("status.daemon_offline"))}</span>`;
    }
    if (toggle) toggle.checked = false;
    if (tileLabel) tileLabel.textContent = t("home.tile_start_daemon");
    if (cardDesc) cardDesc.textContent = t("home.daemon_desc_offline");
  }
}

function updateGDriveStatusUI(connected) {
  appConfig.gdrive_connected = connected;
  const heroBadge = document.getElementById("hero-gdrive-badge");
  const btnAction = document.getElementById("btn-gdrive-action");
  const tileLabel = document.getElementById("tile-gdrive-label");
  const cardDesc = document.getElementById("card-desc-gdrive");

  // Backup Providers page elements
  const providerPill = document.getElementById("provider-gdrive-status-pill");
  const providerBtnAction = document.getElementById("btn-provider-gdrive-action");
  const providerCardDesc = document.getElementById("provider-card-desc-gdrive");

  if (connected) {
    if (heroBadge) {
      heroBadge.innerHTML = `<span class="badge-dot online"></span><span class="badge-text">${escapeHtml(t("status.gdrive_connected_badge"))}</span>`;
    }
    if (btnAction) {
      btnAction.textContent = t("home.btn_disconnect");
      btnAction.className = "btn btn-secondary";
    }
    if (tileLabel) tileLabel.textContent = t("home.tile_drive_connected");
    if (cardDesc) cardDesc.textContent = t("home.gdrive_desc_connected");

    if (providerPill) {
      providerPill.textContent = t("status.connected");
      providerPill.className = "status-pill active";
    }
    if (providerBtnAction) {
      providerBtnAction.textContent = t("providers.btn_google_disconnect");
      providerBtnAction.className = "btn btn-secondary";
    }
    if (providerCardDesc) {
      providerCardDesc.textContent = t("providers.gdrive_auth_desc_connected");
    }
  } else {
    if (heroBadge) {
      heroBadge.innerHTML = `<span class="badge-dot offline"></span><span class="badge-text">${escapeHtml(t("status.gdrive_disconnected_badge"))}</span>`;
    }
    if (btnAction) {
      btnAction.textContent = t("home.btn_connect");
      btnAction.className = "btn btn-primary";
    }
    if (tileLabel) tileLabel.textContent = t("home.tile_connect_drive");
    if (cardDesc) cardDesc.textContent = t("home.gdrive_desc_disconnected");

    if (providerPill) {
      providerPill.textContent = t("status.disconnected");
      providerPill.className = "status-pill";
    }
    if (providerBtnAction) {
      providerBtnAction.textContent = t("providers.btn_google_login");
      providerBtnAction.className = "btn btn-primary";
    }
    if (providerCardDesc) {
      providerCardDesc.textContent = t("providers.gdrive_auth_desc_disconnected");
    }
  }
}

// --------------------------------------------------------------------------
// Core Data Loading
// --------------------------------------------------------------------------
async function loadInitialData() {
  try {
    const sysInfo = await invokeBackend("get_system_info");
    if (sysInfo) {
      sysInfoCache = sysInfo;
      if (sysInfo.os_locale) {
        osLocale = sysInfo.os_locale;
      }
      appConfig.steam_dir = sysInfo.steam_dir;
      defaultVaultDir = sysInfo.vault_dir;
      appConfig.vault_dir = sysInfo.vault_dir;
      if (sysInfo.update_channel) {
        appConfig.update_channel = sysInfo.update_channel === "beta" ? "beta" : "stable";
      }
    }

    const cfg = await invokeBackend("get_config");
    if (cfg) {
      appConfig = { ...appConfig, ...cfg };
      appConfig.update_channel = appConfig.update_channel === "beta" ? "beta" : "stable";
      if (!appConfig.vault_dir) {
        appConfig.vault_dir = defaultVaultDir;
      }
      document.getElementById("input-steam-dir").value = appConfig.steam_dir;
      document.getElementById("input-vault-dir").value = appConfig.vault_dir;
      if (document.getElementById("input-port")) {
        document.getElementById("input-port").value = appConfig.port;
      }
      document.getElementById("select-max-upload").value = String(appConfig.max_upload_mb);
      document.getElementById("select-theme").value = appConfig.theme;
      applyTheme(appConfig.theme);

      // Apply saved or auto-detected OS language immediately
      applyLanguage(appConfig.language || "system", true);

      // Sync backup provider dropdown & panel
      const providerSelect = document.getElementById("select-backup-provider");
      if (providerSelect) {
        providerSelect.value = appConfig.backup_provider || "gdrive";
        updateProviderPanel(providerSelect.value);
      }

      // Sync log debug mode and auto-refresh switches
      const checkLogDebug = document.getElementById("check-log-debug-mode");
      if (checkLogDebug) {
        checkLogDebug.checked = !!appConfig.debug_mode;
      }
      const checkLogAuto = document.getElementById("check-log-auto-refresh");
      if (checkLogAuto) {
        let stored = null;
        try {
          stored = localStorage.getItem("chronokeep_log_autorefresh");
        } catch (_) {}
        checkLogAuto.checked = stored !== "false";
        updateLogAutoRefreshState();
      }

      // Sync notifications, tray, steam auto-launch, guardian, and autostart toggles
      syncBehaviorSettingsUI();

      // Load Steam Web API Key
      try {
        const apiKey = await invokeBackend("get_steam_api_key", { steamDir: appConfig.steam_dir });
        if (apiKey) {
          const keyInput = document.getElementById("input-settings-steam-api-key");
          if (keyInput) keyInput.value = apiKey;
        }
      } catch (_) {}
    } else {
      applyLanguage(appConfig.language || "system", true);
    }

    refreshBetaIndicators();

    loadHiddenGames().catch((err) => console.debug("[ChronoKeep Hidden] startup load error:", err));

    await checkDaemon();

    // Proactive background update check after UI startup
    setTimeout(() => {
      checkForUpdates(false).catch((e) => console.warn("Auto-check updates on startup:", e));
    }, 400);
  } catch (err) {
    console.error("Failed to load initial data:", err);
  }
}

async function checkDaemon() {
  try {
    const res = await invokeBackend("get_service_status", { steamDir: appConfig.steam_dir });
    if (res) {
      updateDaemonStatusUI(res.online, res.port);
    }
  } catch (e) {
    console.error("Failed to query daemon status:", e);
  }
}

function applyTheme(theme) {
  const html = document.documentElement;
  if (theme === "light") {
    html.setAttribute("data-theme", "light");
  } else if (theme === "dark") {
    html.setAttribute("data-theme", "dark");
  } else {
    const isDark = window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches;
    html.setAttribute("data-theme", isDark ? "dark" : "light");
  }
}

// --------------------------------------------------------------------------
// Actions & Handlers
// --------------------------------------------------------------------------
function setupActionHandlers() {
  // Tile: Install to Steam with Pre-flight Dependencies Check
  document.getElementById("tile-install")?.addEventListener("click", async () => {
    await startChronoKeepInstallFlow({ showDependenciesIfNeeded: true, forceDisclaimer: true });
  });

  // Home Banner: Repair Legacy Bridge Button
  document.getElementById("btn-repair-legacy-bridge")?.addEventListener("click", async () => {
    const btnRepair = document.getElementById("btn-repair-legacy-bridge");
    if (btnRepair && btnRepair.disabled) return;

    const accepted = await confirmDisclaimer({ force: false });
    if (!accepted) return;

    let isSteamOpen = false;
    try {
      isSteamOpen = await invokeBackend("is_steam_running");
    } catch (_) {}

    if (isSteamOpen) {
      const confirmed = await confirmSteamRestart(t("modal.steam_restart_comp_bridge"));
      if (!confirmed) return;
    }

    if (btnRepair) {
      btnRepair.disabled = true;
      btnRepair.style.opacity = "0.65";
    }
    showToast(t("toast.repairing_bridge"));
    try {
      const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
      const steamDir = inputSteam || appConfig.steam_dir;
      const res = await invokeBackend("repair_bridge", { steamDir });
      if (res && res.success) {
        showToast(res.message);
        await reloadSystemState();
      } else {
        showToast(res ? res.message : t("toast.repair_failed"));
      }
    } catch (e) {
      showToast(t("toast.repair_error", { error: e }));
    } finally {
      if (btnRepair) {
        btnRepair.disabled = false;
        btnRepair.style.opacity = "1";
      }
    }
  });

  // Home Card: Check Dependencies Button
  document.getElementById("btn-home-check-deps")?.addEventListener("click", async () => {
    await startChronoKeepInstallFlow({ alwaysShowDependencies: true, forceDisclaimer: true });
  });

  // Home Card: Enable OST Cloud Button
  document.getElementById("btn-home-enable-ost")?.addEventListener("click", async () => {
    try {
      showToast(t("toast.enabling_ost_cloud"));
      const res = await invokeBackend("enable_opensteamtool_cloud", {
        steamDir: appConfig.steam_dir || null,
      });
      if (res && res.success) {
        showToast(res.message);
        await reloadSystemState();
      } else {
        showToast((res && res.message) ? res.message : t("common.unknown_error"), 4000);
      }
    } catch (e) {
      showToast(String(e), 4000);
    }
  });

  // Toggle Daemon
  document.getElementById("toggle-daemon")?.addEventListener("change", async (e) => {
    const toggle = e.target;
    toggle.disabled = true;
    try {
      if (toggle.checked) {
        showToast(t("toast.starting_daemon"));
        const res = await invokeBackend("start_service", { steamDir: appConfig.steam_dir });
        showToast(res ? res.message : t("common.command_sent"));
      } else {
        showToast(t("toast.stopping_daemon"));
        const res = await invokeBackend("stop_service", { steamDir: appConfig.steam_dir });
        showToast(res ? res.message : t("common.command_sent"));
      }
    } finally {
      await checkDaemon();
      toggle.disabled = false;
    }
  });

  // Tile Daemon Button
  document.getElementById("tile-daemon")?.addEventListener("click", async () => {
    const tile = document.getElementById("tile-daemon");
    if (!tile || tile.dataset.busy === "true") return;
    tile.dataset.busy = "true";
    tile.style.pointerEvents = "none";
    try {
      if (daemonOnline) {
        showToast(t("toast.stopping_daemon"));
        await invokeBackend("stop_service", { steamDir: appConfig.steam_dir });
      } else {
        showToast(t("toast.starting_daemon"));
        await invokeBackend("start_service", { steamDir: appConfig.steam_dir });
      }
    } finally {
      await checkDaemon();
      tile.dataset.busy = "false";
      tile.style.pointerEvents = "auto";
    }
  });

  // Restart Daemon Button
  document.getElementById("btn-restart-daemon")?.addEventListener("click", async () => {
    const btn = document.getElementById("btn-restart-daemon");
    if (!btn || btn.disabled) return;
    btn.disabled = true;
    try {
      showToast(t("toast.restarting_daemon"));
      await invokeBackend("stop_service", { steamDir: appConfig.steam_dir });
      await invokeBackend("start_service", { steamDir: appConfig.steam_dir });
    } finally {
      await checkDaemon();
      btn.disabled = false;
    }
  });

  // Open Vault Explorer
  document.getElementById("tile-open-vault")?.addEventListener("click", async () => {
    await invokeBackend("open_directory", { path: appConfig.vault_dir });
  });
  document.getElementById("btn-explore-vault")?.addEventListener("click", async () => {
    const p = document.getElementById("input-vault-dir").value;
    await invokeBackend("open_directory", { path: p });
  });

  // Open Steam Explorer
  document.getElementById("tile-open-steam")?.addEventListener("click", async () => {
    await invokeBackend("open_directory", { path: appConfig.steam_dir });
  });
  document.getElementById("btn-explore-steam")?.addEventListener("click", async () => {
    const p = document.getElementById("input-steam-dir").value;
    await invokeBackend("open_directory", { path: p });
  });

  // Logs Quick Access Tile
  document.getElementById("tile-view-logs")?.addEventListener("click", () => {
    document.querySelector("[data-page='logs']")?.click();
  });

  // Google Drive Action (Connect / Disconnect)
  const gdriveAction = async () => {
    if (appConfig.gdrive_connected) {
      const confirmed = await confirmGDriveDisconnect();
      if (!confirmed) return;

      const res = await invokeBackend("disconnect_google", { steamDir: appConfig.steam_dir });
      showToast(res ? res.message : t("toast.gdrive_disconnected"));
      updateGDriveStatusUI(false);
      clearCloudGamesFromCatalog({ keepStatus: "not_connected" });
    } else {
      if (isGDriveConnectInFlight) {
        return;
      }
      showToast(t("toast.gdrive_opening_browser"));
      const outcome = await connectGDriveAndDiscover({ silent: false });
      if (!outcome.connected) {
        if (outcome.error) {
          showToast(t("toast.gdrive_login_error", { error: outcome.error }), 5000);
        } else {
          showToast(outcome.message || t("toast.gdrive_auth_failed"), 4500);
        }
        return;
      }

      if (outcome.status === "found") {
        showToast(
          t("gdrive.discovered_found", {
            count: outcome.gamesCount,
            saves: outcome.savesCount,
            size: outcome.totalSizeFormatted,
          }),
          5000
        );
      } else if (outcome.status === "empty") {
        showToast(t("gdrive.discovered_empty"), 4500);
      } else if (outcome.status === "auth_expired") {
        showToast(t("gdrive.discovered_auth_expired"), 5000);
      } else if (outcome.status === "error") {
        showToast(
          t("gdrive.discovered_error", { error: outcome.error || t("common.unknown_error") }),
          5000
        );
      }
    }
  };
  document.getElementById("tile-gdrive-login")?.addEventListener("click", gdriveAction);
  document.getElementById("btn-gdrive-action")?.addEventListener("click", gdriveAction);
  document.getElementById("btn-provider-gdrive-action")?.addEventListener("click", gdriveAction);

  // Backup Providers Handlers
  const providerSelect = document.getElementById("select-backup-provider");
  if (providerSelect) {
    providerSelect.addEventListener("change", (e) => {
      updateProviderPanel(e.target.value);
    });
  }

  // Reset Vault Path to Default
  document.getElementById("btn-reset-vault-default")?.addEventListener("click", () => {
    const input = document.getElementById("input-vault-dir");
    if (input && defaultVaultDir) {
      input.value = defaultVaultDir;
      showToast(t("toast.vault_default_restored", { path: defaultVaultDir }));
    }
  });

  // Save Settings Function (General & Providers)
  const saveSettings = async (feedbackElId = "config-feedback") => {
    const portEl = document.getElementById("input-port");
    const providerEl = document.getElementById("select-backup-provider");
    const maxUploadEl = document.getElementById("select-max-upload");
    const steamDirEl = document.getElementById("input-steam-dir");
    const vaultDirEl = document.getElementById("input-vault-dir");
    const themeEl = document.getElementById("select-theme");
    const langEl = document.getElementById("select-language");
    const channelEl = document.getElementById("select-update-channel");

    const checkMinimizeTray = document.getElementById("check-minimize-to-tray");
    const checkNotifyClose = document.getElementById("check-notify-close-to-tray");
    const checkLaunchSteam = document.getElementById("check-launch-gui-with-steam");

    const newCfg = {
      steam_dir: steamDirEl ? steamDirEl.value.trim() : appConfig.steam_dir,
      vault_dir: vaultDirEl ? vaultDirEl.value.trim() : appConfig.vault_dir,
      port: (portEl ? parseInt(portEl.value, 10) : appConfig.port) || 39771,
      gdrive_connected: appConfig.gdrive_connected,
      max_upload_mb: maxUploadEl ? parseInt(maxUploadEl.value, 10) : 512,
      theme: themeEl ? themeEl.value : appConfig.theme,
      language: langEl ? langEl.value : (appConfig.language || "system"),
      backup_provider: providerEl ? providerEl.value : (appConfig.backup_provider || "gdrive"),
      debug_mode: !!appConfig.debug_mode,
      notifications: document.getElementById("check-notifications") ? document.getElementById("check-notifications").checked : (appConfig.notifications !== false),
      guardian: document.getElementById("check-guardian") ? document.getElementById("check-guardian").checked : (appConfig.guardian !== false),
      minimize_to_tray: checkMinimizeTray ? checkMinimizeTray.checked : (appConfig.minimize_to_tray !== false),
      notify_close_to_tray: checkNotifyClose ? checkNotifyClose.checked : (appConfig.notify_close_to_tray !== false),
      launch_gui_with_steam: checkLaunchSteam ? checkLaunchSteam.checked : (appConfig.launch_gui_with_steam !== false),
      autostart: document.getElementById("check-autostart") ? document.getElementById("check-autostart").checked : !!appConfig.autostart,
      update_channel: channelEl ? channelEl.value : (appConfig.update_channel || "stable"),
    };

    const res = await invokeBackend("save_config", { cfg: newCfg });
    if (res && res.success) {
      // Also persist Steam Web API key if changed
      const apiKeyInput = document.getElementById("input-settings-steam-api-key");
      if (apiKeyInput) {
        try {
          const sanitizedKey = apiKeyInput.value.trim().replace(/['"]/g, "");
          await invokeBackend("set_steam_api_key", {
            steamDir: newCfg.steam_dir || appConfig.steam_dir,
            key: sanitizedKey,
          });
        } catch (_) {}
      }

      appConfig = { ...appConfig, ...newCfg };
      syncBehaviorSettingsUI();
      applyTheme(newCfg.theme);
      applyLanguage(newCfg.language, true);
      refreshBetaIndicators();
      showToast(res.message || t("toast.settings_saved"));
      const fb = document.getElementById(feedbackElId);
      if (fb) {
        fb.textContent = t("common.saved_check");
        setTimeout(() => { fb.textContent = ""; }, 2500);
      }
    } else {
      showToast(res ? res.message : t("common.save_error"));
      await refreshWindowsAutostartState();
    }
  };

  document.getElementById("btn-save-config")?.addEventListener("click", () => saveSettings("config-feedback"));
  document.getElementById("btn-save-providers")?.addEventListener("click", () => saveSettings("providers-feedback"));

  // Windows Notifications & Behavior/Startup toggles: immediate persistence
  document.getElementById("check-notifications")?.addEventListener("change", (e) => {
    appConfig.notifications = e.target.checked;
    saveSettings("config-feedback");
  });
  document.getElementById("check-minimize-to-tray")?.addEventListener("change", (e) => {
    appConfig.minimize_to_tray = e.target.checked;
    syncBehaviorSettingsUI();
    saveSettings("config-feedback");
  });
  document.getElementById("check-notify-close-to-tray")?.addEventListener("change", (e) => {
    appConfig.notify_close_to_tray = e.target.checked;
    saveSettings("config-feedback");
  });
  document.getElementById("check-launch-gui-with-steam")?.addEventListener("change", (e) => {
    appConfig.launch_gui_with_steam = e.target.checked;
    saveSettings("config-feedback");
  });
  document.getElementById("check-guardian")?.addEventListener("change", (e) => {
    appConfig.guardian = e.target.checked;
    saveSettings("config-feedback");
  });
  document.getElementById("check-autostart")?.addEventListener("change", (e) => {
    appConfig.autostart = e.target.checked;
    saveSettings("config-feedback");
  });

  // Language selector: immediate live GUI hot-reload + instant persistence
  document.getElementById("select-language")?.addEventListener("change", async (e) => {
    const newLangPref = e.target.value || "system";
    applyLanguage(newLangPref, true);
    const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
    const steamDir = inputSteam || appConfig.steam_dir;
    try {
      await invokeBackend("set_language", {
        language: newLangPref,
        steamDir: steamDir || null,
      });
    } catch (err) {
      console.warn("Failed to persist language preference:", err);
    }
  });

  // Update channel selector: immediate cache invalidation, persistence, and re-check
  document.getElementById("select-update-channel")?.addEventListener("change", async (e) => {
    await handleUpdateChannelChange(e.target.value);
  });

  // Theme selector live preview
  document.getElementById("select-theme")?.addEventListener("change", (e) => {
    applyTheme(e.target.value);
  });

  // Scan Saves & Batch Sync
  document.getElementById("btn-scan-saves")?.addEventListener("click", scanSaves);
  document.getElementById("btn-sync-selected")?.addEventListener("click", syncSelectedSaves);

  // Saves filter tabs
  const setupTab = (tabId, tabKey) => {
    document.getElementById(tabId)?.addEventListener("click", () => {
      document.querySelectorAll(".saves-tab-btn").forEach((b) => b.classList.remove("active"));
      document.getElementById(tabId)?.classList.add("active");
      currentSavesTab = tabKey;
      renderSavesTable();
    });
  };
  setupTab("tab-btn-all", "all");
  setupTab("tab-btn-uninstalled", "uninstalled");
  setupTab("tab-btn-tools", "tools");
  setupTab("tab-btn-official", "official");

  // Saves search input
  document.getElementById("input-search-saves")?.addEventListener("input", (e) => {
    savesSearchQuery = e.target.value.trim().toLowerCase();
    renderSavesTable();
  });

  // GitHub External Links (including delegated listener for dynamically translated disclaimer link)
  const openGitHub = (e) => {
    e?.preventDefault();
    invokeBackend("open_url", { url: "https://github.com/leufrasiojunior/ChronoKeep" });
  };
  document.getElementById("nav-github-link")?.addEventListener("click", openGitHub);
  document.getElementById("btn-about-github")?.addEventListener("click", openGitHub);
  document.addEventListener("click", (e) => {
    const issueLink = e.target && e.target.closest ? e.target.closest("#link-disclaimer-issue") : null;
    if (issueLink) {
      e.preventDefault();
      invokeBackend("open_url", { url: "https://github.com/leufrasiojunior/ChronoKeep/issues" });
    }
  });

  // Logs actions
  const selectLogTarget = document.getElementById("select-log-target");
  const checkLogDebug = document.getElementById("check-log-debug-mode");
  const checkLogAuto = document.getElementById("check-log-auto-refresh");
  const btnRefreshLog = document.getElementById("btn-refresh-log");
  const btnClearLog = document.getElementById("btn-clear-log");
  const btnCopyLog = document.getElementById("btn-copy-log");

  btnRefreshLog?.addEventListener("click", () => loadLogs(false));
  selectLogTarget?.addEventListener("change", () => {
    clearLogLineSelection();
    loadLogs(false);
  });

  checkLogDebug?.addEventListener("change", async () => {
    const enabled = checkLogDebug.checked;
    const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
    const steamDir = inputSteam || appConfig.steam_dir;
    try {
      const res = await invokeBackend("set_debug_mode", { enabled, steamDir: steamDir || null });
      appConfig.debug_mode = enabled;
      showToast(res ? res.message : (enabled ? t("logs.toast_debug_enabled") : t("logs.toast_debug_disabled")));
      loadLogs(false);
    } catch (e) {
      showToast(e.toString());
    }
  });

  checkLogAuto?.addEventListener("change", () => {
    updateLogAutoRefreshState();
  });

  btnCopyLog?.addEventListener("click", async () => {
    if (!currentRawLogText) return;
    await copyTextToClipboard(currentRawLogText, t("logs.toast_copied"));
    btnCopyLog.textContent = t("logs.btn_copied");
    setTimeout(() => {
      btnCopyLog.textContent = t("logs.btn_copy");
    }, 2000);
  });

  btnClearLog?.addEventListener("click", async () => {
    const target = selectLogTarget ? selectLogTarget.value : "daemon";
    const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
    const steamDir = inputSteam || appConfig.steam_dir;
    const res = await invokeBackend("clear_log", { logName: target, steamDir: steamDir || null });
    showToast(res ? res.message : t("logs.toast_cleared"));
    clearLogLineSelection();
    loadLogs(false);
  });

  setupLogSelectionHandlers();

  // Updates actions
  document.getElementById("btn-home-check-updates")?.addEventListener("click", () => {
    navigateToPage("settings", "card-updates");
    if (!lastUpdateCheckResult) {
      checkForUpdates(true);
    }
  });
  document.getElementById("btn-check-updates")?.addEventListener("click", () => checkForUpdates(true));
  document.getElementById("btn-update-all")?.addEventListener("click", updateAllComponents);
  document.getElementById("btn-update-gui")?.addEventListener("click", () => updateComponent("gui"));
  document.getElementById("btn-update-daemon")?.addEventListener("click", () => updateComponent("daemon"));
  document.getElementById("btn-update-bridge")?.addEventListener("click", () => updateComponent("bridge"));

  // Uninstall Action
  document.getElementById("btn-open-uninstall-modal")?.addEventListener("click", openUninstallModal);

  // Manual Upload Limit Help Modal
  setupUploadLimitHelpModal();

  // Steam API Key helper handlers
  document.getElementById("btn-toggle-key-visibility")?.addEventListener("click", () => {
    const input = document.getElementById("input-settings-steam-api-key");
    if (input) {
      input.type = input.type === "password" ? "text" : "password";
    }
  });

  document.getElementById("btn-test-settings-steam-api-key")?.addEventListener("click", async () => {
    const input = document.getElementById("input-settings-steam-api-key");
    const rawKey = input?.value?.trim()?.replace(/['"]/g, "") || "";
    if (!rawKey) {
      showToast(t("settings.steam_api_key_desc"), "warning");
      return;
    }
    const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
    showToast(t("settings.steam_api_key_testing"), "info");
    try {
      const res = await invokeBackend("test_steam_api_key", {
        key: rawKey,
        steamDir: inputSteam || appConfig.steam_dir || null,
      });
      if (res && res.success) {
        showToast(res.message, "success");
      } else {
        showToast(res ? res.message : t("common.unknown_error"), "error");
      }
    } catch (e) {
      showToast(String(e), "error");
    }
  });

  document.getElementById("btn-clear-settings-steam-api-key")?.addEventListener("click", async () => {
    const input = document.getElementById("input-settings-steam-api-key");
    if (input) input.value = "";
    try {
      const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
      await invokeBackend("set_steam_api_key", {
        steamDir: inputSteam || appConfig.steam_dir || null,
        key: "",
      });
      showToast(t("settings.steam_api_key_cleared"));
    } catch (e) {
      console.warn("Failed to clear steam api key:", e);
    }
  });

  document.getElementById("link-settings-get-key")?.addEventListener("click", (e) => {
    e.preventDefault();
    invokeBackend("open_url", { url: "https://steamcommunity.com/dev/apikey" });
  });

  document.getElementById("link-open-apikey")?.addEventListener("click", (e) => {
    e.preventDefault();
    invokeBackend("open_url", { url: "https://steamcommunity.com/dev/apikey" });
  });

  // First-Run Onboarding Wizard manual reopen (Settings)
  document.getElementById("btn-reopen-onboarding-wizard")?.addEventListener("click", () => {
    if (onboardingWizard) {
      onboardingWizard.open({ mode: "manual" });
    }
  });

  // Games tab toolbar & modals setup
  setupGamesToolbarAndModals();
}

// --------------------------------------------------------------------------
// Saves Scanner & Renderer (All vs Not Installed vs Tools vs Official Steam)
// --------------------------------------------------------------------------
let cachedSavesList = [];
let hasScannedSavesOnce = false;
let currentSavesTab = "all";
let savesSearchQuery = "";

const ORIGINAL_SAVE_FOLDER_ICON_SVG = `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"></path><circle cx="12" cy="13" r="2.5"></circle></svg>`;

function isOrphanItemUninstalled(item) {
  return Boolean(item && (item.orphan_reason === "uninstalled_game" || item.is_installed === false));
}

function getOrphanStatusLabel(item) {
  return isOrphanItemUninstalled(item)
    ? t("saves.status_uninstalled")
    : t("saves.status_pending_migration");
}

function getOriginLabel(item) {
  if (item.origin === "tools") {
    return item.origin_label || "Tools";
  }
  if (item.origin === "official") {
    return t("saves.origin_official");
  }
  return t("saves.origin_archived");
}

function getBadgeHtml(item) {
  const label = escapeHtml(getOriginLabel(item));
  if (item.origin === "tools") {
    return `<span class="badge badge-tools">${label}</span>`;
  }
  if (item.origin === "official") {
    return `<span class="badge badge-official">${label}</span>`;
  }
  return `<span class="badge badge-vault">${label}</span>`;
}

function updateSavesCounts() {
  const uninstalledCount = cachedSavesList.filter((i) => isOrphanItemUninstalled(i)).length;
  const toolsCount = cachedSavesList.filter((i) => i.origin === "tools").length;
  const officialCount = cachedSavesList.filter((i) => i.origin === "official").length;
  const allCount = cachedSavesList.length;

  const countUninstalledEl = document.getElementById("count-uninstalled");
  const countToolsEl = document.getElementById("count-tools");
  const countOfficialEl = document.getElementById("count-official");
  const countAllEl = document.getElementById("count-all");

  if (countUninstalledEl) countUninstalledEl.textContent = uninstalledCount;
  if (countToolsEl) countToolsEl.textContent = toolsCount;
  if (countOfficialEl) countOfficialEl.textContent = officialCount;
  if (countAllEl) countAllEl.textContent = allCount;
}
window.updateSavesCounts = updateSavesCounts;

async function openOriginalSaveLocation(appId, accountId = null, options = {}) {
  const numericAppId = Number(appId) || 0;
  const numericAcctId = accountId != null && Number(accountId) > 0 ? Number(accountId) : null;
  const strictAccount = Boolean(options && options.strictAccount);
  const triggerBtn = options && options.triggerBtn ? options.triggerBtn : null;

  const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
  const inputVault = document.getElementById("input-vault-dir")?.value?.trim();
  const steamDir = inputSteam || appConfig.steam_dir || null;
  const vaultDir = inputVault || appConfig.vault_dir || null;

  try {
    const res = await invokeBackend("open_original_save_location", {
      appId: numericAppId,
      accountId: numericAcctId,
      steamDir,
      vaultDir,
      strictAccount,
    });

    if (!res || !res.success) {
      const msg = (res && res.message) || t("games.toast_original_save_not_found");
      showToast(msg, 4500);

      if (triggerBtn) {
        triggerBtn.disabled = true;
        if (triggerBtn.classList && typeof triggerBtn.classList.add === "function") {
          triggerBtn.classList.add("btn-save-location-unavailable");
        }
        triggerBtn.title =
          (res && res.message) ||
          (strictAccount
            ? t("saves.btn_open_original_unavailable")
            : t("games.btn_open_original_save_unavailable"));
      }

      // Sync cachedSavesList row state if folder disappeared after scan
      if (Array.isArray(cachedSavesList)) {
        for (const item of cachedSavesList) {
          if (
            item.app_id === numericAppId &&
            (!strictAccount || numericAcctId == null || item.account_id === numericAcctId)
          ) {
            item.original_save_exists = false;
            item.original_save_path = null;
          }
        }
      }

      // Sync store & detail modal state if applicable
      if (typeof gameCatalogStore !== "undefined" && gameCatalogStore) {
        const entry = gameCatalogStore.getGame(numericAppId);
        if (entry) {
          entry.original_save_exists = false;
          entry.original_save_path = null;
        }
      }
      if (selectedGame && selectedGame.app_id === numericAppId) {
        selectedGame.original_save_exists = false;
        selectedGame.original_save_path = null;
        detailOriginalSaveLastResult = {
          app_id: numericAppId,
          account_id: numericAcctId || 0,
          exists: false,
          path: null,
          kind: "unknown",
          status: "not_found",
          message: msg,
        };
      }
    }
    return res;
  } catch (err) {
    const msg = String(err || t("games.toast_original_save_not_found"));
    showToast(msg, 4500);
    return { success: false, message: msg };
  }
}
window.openOriginalSaveLocation = openOriginalSaveLocation;

function renderSavesTable() {
  const tbody = document.getElementById("tbody-saves");
  if (!tbody) return;

  if (!cachedSavesList || cachedSavesList.length === 0) {
    const emptyMsg = hasScannedSavesOnce ? t("saves.empty_none_found") : t("saves.empty_initial");
    tbody.innerHTML = `<tr><td colspan="9" class="empty-state">${escapeHtml(emptyMsg)}</td></tr>`;
    bindOrphanCheckboxes();
    updateSelectionUI();
    return;
  }

  // 1. Filter by active tab
  let filtered = cachedSavesList.filter((item) => {
    if (currentSavesTab === "uninstalled") return isOrphanItemUninstalled(item);
    if (currentSavesTab === "tools") return item.origin === "tools";
    if (currentSavesTab === "official") return item.origin === "official";
    return true; // 'all'
  });

  // 2. Filter by search query
  if (savesSearchQuery) {
    const q = savesSearchQuery.toLowerCase();
    filtered = filtered.filter((item) => {
      const originLbl = getOriginLabel(item).toLowerCase();
      const statusLbl = getOrphanStatusLabel(item).toLowerCase();
      return (
        (item.name && item.name.toLowerCase().includes(q)) ||
        (item.app_id && item.app_id.toString().includes(q)) ||
        (item.account_id && item.account_id.toString().includes(q)) ||
        originLbl.includes(q) ||
        statusLbl.includes(q)
      );
    });
  }

  if (filtered.length === 0) {
    let msg = escapeHtml(t("saves.empty_filter"));
    if (savesSearchQuery) {
      msg = escapeHtml(t("saves.empty_search", { query: savesSearchQuery }));
    } else if (currentSavesTab === "uninstalled") {
      msg = escapeHtml(t("saves.empty_uninstalled"));
    } else if (currentSavesTab === "tools") {
      msg = escapeHtml(t("saves.empty_tools"));
    } else if (currentSavesTab === "official") {
      msg = escapeHtml(t("saves.empty_official"));
    }
    tbody.innerHTML = `<tr><td colspan="9" class="empty-state">${msg}</td></tr>`;
    bindOrphanCheckboxes();
    updateSelectionUI();
    return;
  }

  tbody.innerHTML = filtered
    .map((item) => {
      const uninstalled = isOrphanItemUninstalled(item);
      const statusBadgeClass = uninstalled ? "badge-orphan-uninstalled" : "badge-orphan-migration";
      const statusLabel = getOrphanStatusLabel(item);
      const accountText = t("saves.account_label", { account: item.account_id });
      const hasOriginalSave = Boolean(item.original_save_exists);
      const origBtnHtml = hasOriginalSave
        ? `<button type="button" class="btn-open-original-save" data-action="open-original-save" aria-label="${escapeHtml(t("saves.btn_open_original_aria"))}" title="${escapeHtml(t("saves.btn_open_original_title", { path: item.original_save_path || "" }))}" onclick="openOriginalSaveLocation(${item.app_id}, ${item.account_id}, { strictAccount: true, triggerBtn: this })">${ORIGINAL_SAVE_FOLDER_ICON_SVG}</button>`
        : `<button type="button" class="btn-open-original-save btn-save-location-unavailable" data-action="open-original-save" disabled aria-label="${escapeHtml(t("saves.btn_open_original_aria"))}" title="${escapeHtml(t("saves.btn_open_original_unavailable"))}">${ORIGINAL_SAVE_FOLDER_ICON_SVG}</button>`;

      return `
      <tr data-appid="${item.app_id}" data-accountid="${item.account_id}">
        <td style="text-align: center;">
          <input type="checkbox" class="orphan-checkbox" 
                 data-appid="${item.app_id}" 
                 data-accountid="${item.account_id}"
                 data-name="${escapeHtml(item.name)}"
                 data-bytes="${item.total_bytes}"
                 data-files="${item.file_count}">
        </td>
        <td><strong>${item.app_id}</strong></td>
        <td>
          <div class="orphan-game-cell">
            <span class="game-title">${escapeHtml(item.name)}</span>
            <div class="orphan-meta-row">
              <span class="${statusBadgeClass}">${escapeHtml(statusLabel)}</span>
              <span class="orphan-account-tag">${escapeHtml(accountText)}</span>
            </div>
          </div>
        </td>
        <td>${getBadgeHtml(item)}</td>
        <td>${escapeHtml(t("saves.files_count", { count: item.file_count }))}</td>
        <td>${item.total_size_formatted}</td>
        <td>
          <span class="status-pill active">✓ ${escapeHtml(formatSaveSource(item.source))}</span>
        </td>
        <td>
          ${
            item.in_cloud
              ? `<span class="status-pill active">${escapeHtml(t("saves.pill_in_cloud"))}</span>`
              : `<span class="status-pill warning">${escapeHtml(t("saves.pill_pending"))}</span>`
          }
        </td>
        <td style="text-align: center;">
          <div class="orphan-actions-cell">
            ${origBtnHtml}
            <button class="btn btn-secondary btn-sm" onclick="syncGameSave(${item.app_id}, ${item.account_id}, this, ${item.total_bytes}, '${escapeHtml(item.name).replace(/'/g, "\\'")}')">
              ${escapeHtml(t("saves.btn_sync"))}
            </button>
          </div>
        </td>
      </tr>
    `;
    })
    .join("");

  bindOrphanCheckboxes();
  updateSelectionUI();
}
window.renderSavesTable = renderSavesTable;

function getScanBtnDefaultHtml() {
  return `<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="11" cy="11" r="8"></circle><line x1="21" y1="21" x2="16.65" y2="16.65"></line></svg> <span data-i18n="saves.btn_scan">${escapeHtml(t("saves.btn_scan"))}</span>`;
}

function getSyncSelectedBtnDefaultHtml() {
  return `<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"></path><polyline points="17 8 12 3 7 8"></polyline><line x1="12" y1="3" x2="12" y2="15"></line></svg> <span data-i18n="saves.btn_sync_selected">${escapeHtml(t("saves.btn_sync_selected"))}</span> (<span id="selected-count">0</span>)`;
}

async function scanSaves() {
  if (!isDisclaimerAccepted()) {
    ensureDisclaimerAccepted(() => scanSaves());
    return;
  }

  const tbody = document.getElementById("tbody-saves");
  const scanBtn = document.getElementById("btn-scan-saves");
  if (scanBtn) {
    scanBtn.disabled = true;
    scanBtn.innerHTML = `<span class="fluent-spinner-sm"></span> ${escapeHtml(t("saves.btn_scanning"))}`;
  }
  if (!tbody) return;
  tbody.innerHTML = `<tr><td colspan="9" class="empty-state"><div class="fluent-spinner" style="margin: 0 auto 12px auto;"></div>${escapeHtml(t("saves.empty_scanning"))}</td></tr>`;

  try {
    const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
    const inputVault = document.getElementById("input-vault-dir")?.value?.trim();
    const steamDir = inputSteam || appConfig.steam_dir;
    const vaultDir = inputVault || appConfig.vault_dir;

    const items = await invokeBackend("scan_saves", {
      steamDir: steamDir || null,
      vaultDir: vaultDir || null,
    });

    cachedSavesList = items || [];
    hasScannedSavesOnce = true;
    updateSavesCounts();
    renderSavesTable();
  } catch (e) {
    tbody.innerHTML = `<tr><td colspan="9" class="empty-state" style="color:var(--error-color);">${escapeHtml(t("saves.empty_scan_error", { error: e }))}</td></tr>`;
  } finally {
    if (scanBtn) {
      scanBtn.disabled = false;
      scanBtn.innerHTML = getScanBtnDefaultHtml();
    }
  }
}
window.scanSaves = scanSaves;

function escapeHtml(text) {
  if (!text) return "";
  return String(text)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#039;");
}

function bindOrphanCheckboxes() {
  const master = document.getElementById("check-all-orphans");
  const checks = document.querySelectorAll(".orphan-checkbox");

  if (master) {
    master.checked = false;
    master.onchange = () => {
      checks.forEach((c) => (c.checked = master.checked));
      updateSelectionUI();
    };
  }

  checks.forEach((c) => {
    c.onchange = () => {
      if (master) {
        master.checked = Array.from(checks).length > 0 && Array.from(checks).every((ch) => ch.checked);
      }
      updateSelectionUI();
    };
  });
}

function formatBytes(bytes) {
  if (!bytes || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB"];
  const i = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  const val = (bytes / Math.pow(1024, i)).toFixed(i === 0 ? 0 : 1);
  return `${val} ${units[i]}`;
}

let syncProgressTimeout = null;

function yieldToUI(delayMs = 30) {
  return new Promise((resolve) => setTimeout(resolve, delayMs));
}

function showSyncProgress(title, detail, percent) {
  const card = document.getElementById("sync-progress-card");
  const titleEl = document.getElementById("progress-status-title");
  const detailEl = document.getElementById("progress-status-detail");
  const percentEl = document.getElementById("progress-percent-text");
  const barEl = document.getElementById("fluent-progress-bar");
  const spinnerEl = document.getElementById("sync-spinner");

  if (!card) return;
  card.style.display = "flex";
  if (syncProgressTimeout) {
    clearTimeout(syncProgressTimeout);
    syncProgressTimeout = null;
  }
  if (titleEl && title) titleEl.textContent = title;
  if (detailEl && detail) detailEl.textContent = detail;
  const pct = Math.min(100, Math.max(0, Math.round(percent || 0)));
  if (percentEl) percentEl.textContent = `${pct}%`;
  if (barEl) barEl.style.width = `${pct}%`;

  if (spinnerEl) {
    if (pct >= 100) {
      spinnerEl.style.display = "none";
    } else {
      spinnerEl.style.display = "inline-block";
    }
  }
}

function hideSyncProgress(delayMs = 3500) {
  if (syncProgressTimeout) clearTimeout(syncProgressTimeout);
  syncProgressTimeout = setTimeout(() => {
    const card = document.getElementById("sync-progress-card");
    if (card) card.style.display = "none";
  }, delayMs);
}

function updateSelectionUI() {
  const checked = Array.from(document.querySelectorAll(".orphan-checkbox:checked"));
  const count = checked.length;
  const btnSyncSelected = document.getElementById("btn-sync-selected");
  const countSpan = document.getElementById("selected-count");

  const totalSelectedBytes = checked.reduce(
    (acc, el) => acc + (parseInt(el.getAttribute("data-bytes"), 10) || 0),
    0
  );

  if (countSpan) {
    countSpan.textContent = count > 0 ? `${count} • ${formatBytes(totalSelectedBytes)}` : "0";
  }
  if (btnSyncSelected) {
    btnSyncSelected.disabled = count === 0;
  }
}

async function syncSelectedSaves() {
  const checked = Array.from(document.querySelectorAll(".orphan-checkbox:checked"));
  if (checked.length === 0) return;

  const btnSyncSelected = document.getElementById("btn-sync-selected");

  const totalGames = checked.length;
  const totalBytes = checked.reduce(
    (acc, el) => acc + (parseInt(el.getAttribute("data-bytes"), 10) || 0),
    0
  );

  let processedBytes = 0;
  let successCount = 0;
  const failedList = [];

  showSyncProgress(
    t("saves.batch_starting"),
    t("saves.batch_starting_detail", { total: totalGames, bytes: formatBytes(totalBytes) }),
    0
  );

  if (btnSyncSelected) {
    btnSyncSelected.disabled = true;
    btnSyncSelected.innerHTML = `<span class="fluent-spinner-sm"></span> ${escapeHtml(t("saves.batch_btn_progress", { current: 0, total: totalGames }))}`;
  }

  for (let i = 0; i < totalGames; i++) {
    const el = checked[i];
    const appId = parseInt(el.getAttribute("data-appid"), 10);
    const accountId = parseInt(el.getAttribute("data-accountid"), 10);
    const gameName = el.getAttribute("data-name") || `AppID ${appId}`;
    const gameBytes = parseInt(el.getAttribute("data-bytes"), 10) || 0;
    const row = el.closest("tr");

    const currentPercent = totalBytes > 0 ? (processedBytes / totalBytes) * 100 : (i / totalGames) * 100;
    showSyncProgress(
      t("saves.batch_item_title", { name: gameName, current: i + 1, total: totalGames }),
      t("saves.batch_item_detail", {
        doneBytes: formatBytes(processedBytes),
        totalBytes: formatBytes(totalBytes),
        current: i + 1,
        total: totalGames,
      }),
      currentPercent
    );

    if (btnSyncSelected) {
      btnSyncSelected.innerHTML = `<span class="fluent-spinner-sm"></span> ${escapeHtml(t("saves.batch_btn_progress", { current: i + 1, total: totalGames }))}`;
    }

    if (row) {
      const cells = row.querySelectorAll("td");
      if (cells.length >= 8) {
        cells[7].innerHTML = `<span class="status-pill warning"><span class="fluent-spinner-sm"></span> ${escapeHtml(t("saves.pill_uploading"))}</span>`;
      }
    }

    await yieldToUI(35);

    try {
      const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
      const inputVault = document.getElementById("input-vault-dir")?.value?.trim();
      const steamDir = inputSteam || appConfig.steam_dir;
      const vaultDir = inputVault || appConfig.vault_dir;

      const res = await invokeBackend("upload_game_save", {
        appId,
        accountId,
        steamDir: steamDir || null,
        vaultDir: vaultDir || null,
      });

      if (res && res.success) {
        successCount++;
        const cachedItem = cachedSavesList.find((it) => it.app_id === appId && it.account_id === accountId);
        if (cachedItem) cachedItem.in_cloud = true;
        if (row) {
          const cells = row.querySelectorAll("td");
          if (cells.length >= 8) {
            cells[7].innerHTML = `<span class="status-pill active">${escapeHtml(t("saves.pill_in_cloud"))}</span>`;
          }
        }
      } else {
        const errorMsg = (res && res.message) ? res.message : t("common.unknown_error");
        failedList.push({ appId, error: errorMsg });
        if (row) {
          const cells = row.querySelectorAll("td");
          if (cells.length >= 8) {
            cells[7].innerHTML = `<span class="status-pill offline" title="${escapeHtml(errorMsg)}">${escapeHtml(t("saves.pill_failed"))}</span>`;
          }
        }
      }
    } catch (e) {
      console.error(`Error syncing AppID ${appId}:`, e);
      failedList.push({ appId, error: e.message || String(e) });
      if (row) {
        const cells = row.querySelectorAll("td");
        if (cells.length >= 8) {
          cells[7].innerHTML = `<span class="status-pill offline">${escapeHtml(t("saves.pill_error"))}</span>`;
        }
      }
    }

    processedBytes += gameBytes;
    const progressAfterGame = totalBytes > 0 ? (processedBytes / totalBytes) * 100 : ((i + 1) / totalGames) * 100;
    showSyncProgress(
      t("saves.batch_done_item_title", { name: gameName }),
      t("saves.batch_done_item_detail", {
        doneBytes: formatBytes(processedBytes),
        totalBytes: formatBytes(totalBytes),
        current: i + 1,
        total: totalGames,
      }),
      progressAfterGame
    );

    await yieldToUI(20);
  }

  showSyncProgress(
    t("saves.batch_finished_title"),
    t("saves.batch_finished_detail", {
      success: successCount,
      total: totalGames,
      bytes: formatBytes(processedBytes),
    }),
    100
  );
  hideSyncProgress(4000);

  if (failedList.length === 0) {
    showToast(t("saves.toast_batch_all_ok", { success: successCount }), 4000);
  } else if (successCount === 0) {
    showToast(t("saves.toast_batch_all_fail", { failed: failedList.length, error: failedList[0].error }), 6000);
  } else {
    showToast(
      t("saves.toast_batch_partial", {
        success: successCount,
        failed: failedList.length,
        error: failedList[0].error,
      }),
      6000
    );
  }
  if (btnSyncSelected) {
    btnSyncSelected.disabled = false;
    btnSyncSelected.innerHTML = getSyncSelectedBtnDefaultHtml();
  }
  updateSelectionUI();
}
window.syncSelectedSaves = syncSelectedSaves;

// --------------------------------------------------------------------------
// Manual Game Save Sync
// --------------------------------------------------------------------------
async function syncGameSave(appId, accountId, btn, totalBytes = 0, gameName = "") {
  const displayName = gameName || `AppID ${appId}`;
  const row = btn ? btn.closest("tr") : null;

  if (btn) {
    btn.disabled = true;
    btn.innerHTML = `<span class="fluent-spinner-sm"></span> ${escapeHtml(t("saves.pill_uploading"))}`;
  }
  if (row) {
    const cells = row.querySelectorAll("td");
    if (cells.length >= 8) {
      cells[7].innerHTML = `<span class="status-pill warning"><span class="fluent-spinner-sm"></span> ${escapeHtml(t("saves.pill_uploading"))}</span>`;
    }
  }

  showSyncProgress(
    t("saves.single_syncing_title", { name: displayName }),
    totalBytes > 0
      ? t("saves.single_syncing_bytes", { bytes: formatBytes(totalBytes) })
      : t("saves.single_syncing_fallback"),
    30
  );
  showToast(t("saves.toast_single_syncing", { name: displayName }));

  await yieldToUI(35);

  try {
    const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
    const inputVault = document.getElementById("input-vault-dir")?.value?.trim();
    const steamDir = inputSteam || appConfig.steam_dir;
    const vaultDir = inputVault || appConfig.vault_dir;
    const res = await invokeBackend("upload_game_save", {
      appId,
      accountId,
      steamDir: steamDir || null,
      vaultDir: vaultDir || null,
    });
    if (res && res.success) {
      const cachedItem = cachedSavesList.find((it) => it.app_id === appId && it.account_id === accountId);
      if (cachedItem) cachedItem.in_cloud = true;

      showSyncProgress(
        t("saves.single_done_title", { name: displayName }),
        totalBytes > 0
          ? t("saves.single_done_bytes", { bytes: formatBytes(totalBytes) })
          : t("saves.single_done_fallback"),
        100
      );
      hideSyncProgress(3000);
      showToast(res.message, 4000);
      if (row) {
        const cells = row.querySelectorAll("td");
        if (cells.length >= 8) {
          cells[7].innerHTML = `<span class="status-pill active">${escapeHtml(t("saves.pill_in_cloud"))}</span>`;
        }
      }
      if (btn) {
        btn.textContent = t("saves.btn_synced");
        setTimeout(() => {
          btn.disabled = false;
          btn.textContent = t("saves.btn_sync");
        }, 4000);
      }
    } else {
      const errorMsg = res ? res.message : t("saves.single_fail_fallback");
      showSyncProgress(t("saves.single_fail_title", { name: displayName }), errorMsg, 0);
      hideSyncProgress(4000);
      showToast(errorMsg, 5000);
      if (row) {
        const cells = row.querySelectorAll("td");
        if (cells.length >= 8) {
          cells[7].innerHTML = `<span class="status-pill offline" title="${escapeHtml(errorMsg)}">${escapeHtml(t("saves.pill_failed"))}</span>`;
        }
      }
      if (btn) {
        btn.disabled = false;
        btn.textContent = t("saves.btn_sync");
      }
    }
  } catch (err) {
    showSyncProgress(t("saves.single_err_title", { name: displayName }), String(err), 0);
    hideSyncProgress(4000);
    showToast(t("saves.toast_single_err", { error: err }), 5000);
    if (row) {
      const cells = row.querySelectorAll("td");
      if (cells.length >= 8) {
        cells[7].innerHTML = `<span class="status-pill offline">${escapeHtml(t("saves.pill_error"))}</span>`;
      }
    }
    if (btn) {
      btn.disabled = false;
      btn.textContent = t("saves.btn_sync");
    }
  }
}
window.syncGameSave = syncGameSave;

// --------------------------------------------------------------------------
// Clipboard & Copy Helpers
// --------------------------------------------------------------------------
async function copyTextToClipboard(text, successMsg = null) {
  if (!text) return;
  try {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(String(text));
    } else {
      const textarea = document.createElement("textarea");
      textarea.value = String(text);
      textarea.style.position = "fixed";
      textarea.style.opacity = "0";
      document.body.appendChild(textarea);
      textarea.select();
      document.execCommand("copy");
      document.body.removeChild(textarea);
    }
    if (successMsg) {
      showToast(successMsg);
    }
  } catch (err) {
    console.warn("Clipboard copy failed:", err);
  }
}
window.copyTextToClipboard = copyTextToClipboard;

// --------------------------------------------------------------------------
// Games Catalog, Details & Achievements Controller
// --------------------------------------------------------------------------
const gameCatalogStore = window.createGameCatalogStore();
window.gameCatalogStore = gameCatalogStore;

const MAX_CONCURRENT_ENRICH = 4;
let gamesCatalog = [];
let activeGameFilter = "tools"; // "tools" | "official" | "cloud" | "all"
let gamesSearchQuery = "";
let currentGamesViewMode = "grid"; // "grid" | "list"
let selectedGame = null;
let currentAchievementsGame = null;
let activeEnrichWorkers = 0;
let isDiscoveryInFlight = false;
let currentEnrichGenId = 0;
const inFlightEnrichKeys = new Set();

// Cloud Discovery (2-phase progressive), Persistent Cache & Anti-Rate-Limit state
const CLOUD_DISCOVERY_TTL_MS = 45_000;
const CLOUD_INSPECT_PACING_MS = 350;
const CLOUD_RATE_LIMIT_BASE_MS = 15_000;
const CLOUD_RATE_LIMIT_MAX_MS = 300_000;
const CLOUD_RATE_LIMIT_POLL_MS = 3_000;
const MAX_CLOUD_INSPECT_RETRIES = 3;

const cloudRateLimitCtrl =
  typeof window !== "undefined" &&
  window.ChronoCloudRateLimit &&
  typeof window.ChronoCloudRateLimit.createCloudRateLimitController === "function"
    ? window.ChronoCloudRateLimit.createCloudRateLimitController()
    : null;

let cloudCatalogHydrated = false;
let cloudDiscoveryGenId = 0;
let isCloudDiscoveryInFlight = false;
let activeCloudDiscoveryPromise = null;
let activeCloudDiscoveryContextKey = "";
let cloudDiscoveryLastSuccessAt = 0;
let cloudDiscoveryLastContextKey = "";
let isGDriveConnectInFlight = false;
let activeGDriveConnectPromise = null;

let cloudInspectGenId = 0;
let isCloudInspectWorkerRunning = false;
let isForceCloudInspectCycle = false;
const forcedCloudInspectKeys = new Set();
let cloudRateLimitStreak = 0;
let cloudRateLimitUntilMs = 0;
let cloudRateLimitPendingCount = 0;
let cloudRateLimitReason = "";
let cloudRateLimitTimerId = null;
let cloudRateLimitCountdownInterval = null;
let cloudRateLimitPollInterval = null;
let cloudRateLimitPollInFlight = false;
let cloudRateLimitResumeCallback = null;
const cloudInspectRetryCounts = new Map();

let detailHeroLoadGenId = 0;
let lastLoadedDetailHeroKey = "";

let activeLocalSteamAccount = 0;
let selectedCloudAccountFilter = "all"; // "all" | String(accountId)
let cloudAccountFilterUserSelected = false;
let isMetadataRefreshInFlight = false;

let showAllGames = false;
const hiddenGamesMap = new Map(); // app_id (number) -> { app_id, name, hidden_at_ts }
let hiddenGamesLoaded = false;
let hiddenGamesLoadPromise = null;

const HIDE_GAME_ICON_SVG = `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M17.94 17.94A10.07 10.07 0 0 1 12 20c-7 0-11-8-11-8a18.45 18.45 0 0 1 5.06-5.94"></path><path d="M9.9 4.24A9.12 9.12 0 0 1 12 4c7 0 11 8 11 8a18.5 18.5 0 0 1-2.16 3.19"></path><line x1="1" y1="1" x2="23" y2="23"></line></svg>`;

function isHiddenPlaceholderName(appId, name) {
  if (typeof name !== "string") return true;
  const trimmed = name.trim();
  if (!trimmed) return true;
  return trimmed.toLowerCase() === "appid " + appId;
}

function getShowAllGames() {
  return Boolean(showAllGames);
}
window.getShowAllGames = getShowAllGames;

function isGameHidden(appId) {
  const id = Number(appId);
  return Number.isFinite(id) && id > 0 && hiddenGamesMap.has(id);
}
window.isGameHidden = isGameHidden;

function getHiddenAppIdsSet() {
  return new Set(hiddenGamesMap.keys());
}

function getHiddenGamesList() {
  const list = [];
  for (const entry of hiddenGamesMap.values()) {
    const id = Number(entry.app_id);
    const storeEntry = gameCatalogStore.getGame(id);
    const resolvedName =
      (storeEntry && !isHiddenPlaceholderName(id, storeEntry.name) ? storeEntry.name.trim() : null) ||
      (!isHiddenPlaceholderName(id, entry.name) ? entry.name.trim() : null) ||
      "AppID " + id;
    list.push({
      app_id: id,
      name: resolvedName,
      hidden_at_ts: Number(entry.hidden_at_ts) || 0,
      in_catalog: Boolean(storeEntry),
      is_installed: Boolean(storeEntry && storeEntry.is_installed),
      has_remote_cloud: Boolean(storeEntry && storeEntry.sources && storeEntry.sources.has("gdrive_cloud")),
    });
  }
  list.sort((a, b) => {
    if (b.hidden_at_ts !== a.hidden_at_ts) return b.hidden_at_ts - a.hidden_at_ts;
    return a.app_id - b.app_id;
  });
  return list;
}
window.getHiddenGamesList = getHiddenGamesList;

function isGameEligibleForEnrichment(game) {
  if (!game || !game.app_id) return false;
  const id = Number(game.app_id);
  if (typeof isSystemAppId === "function" && isSystemAppId(id)) return false;
  if (isGameHidden(id)) return false;
  if (showAllGames) return true;
  return Boolean(game.is_installed || (game.sources && game.sources.has("gdrive_cloud")));
}
window.isGameEligibleForEnrichment = isGameEligibleForEnrichment;

function applyHiddenGamesResponse(list) {
  if (!Array.isArray(list)) return;
  hiddenGamesMap.clear();
  for (const item of list) {
    if (!item || typeof item !== "object") continue;
    const id = Number(item.app_id);
    if (!Number.isFinite(id) || id <= 0) continue;
    if (typeof isSystemAppId === "function" && isSystemAppId(id)) continue;
    const cleanName = !isHiddenPlaceholderName(id, item.name) ? item.name.trim() : null;
    hiddenGamesMap.set(id, {
      app_id: id,
      name: cleanName,
      hidden_at_ts: Number(item.hidden_at_ts) || 0,
    });
  }
  hiddenGamesLoaded = true;
}

function updateHiddenGamesButtonBadge() {
  const count = hiddenGamesMap.size;
  const btn = document.getElementById("btn-manage-hidden-games");
  const badge = document.getElementById("games-hidden-count-badge");
  if (btn) {
    btn.classList.toggle("has-hidden", count > 0);
  }
  if (badge) {
    badge.textContent = String(count);
    badge.style.display = count > 0 ? "inline-flex" : "none";
  }
}

function isHiddenGamesModalOpen() {
  const modal = document.getElementById("modal-hidden-games");
  return Boolean(modal && modal.style.display !== "none" && modal.style.display !== "");
}

function renderHiddenGamesModal() {
  const listEl = document.getElementById("hidden-games-list");
  const emptyEl = document.getElementById("hidden-games-empty");
  const btnRestoreAll = document.getElementById("btn-restore-all-hidden-games");
  const items = getHiddenGamesList();

  if (items.length === 0) {
    if (emptyEl) emptyEl.style.display = "block";
    if (listEl) {
      listEl.style.display = "none";
      listEl.innerHTML = "";
    }
    if (btnRestoreAll) {
      btnRestoreAll.style.display = "none";
      btnRestoreAll.disabled = true;
    }
    return;
  }

  if (emptyEl) emptyEl.style.display = "none";
  if (btnRestoreAll) {
    btnRestoreAll.style.display = "inline-flex";
    btnRestoreAll.disabled = false;
  }

  if (listEl) {
    listEl.style.display = "flex";
    listEl.innerHTML = "";
    for (const item of items) {
      const row = document.createElement("div");
      row.className = "hidden-game-row";
      row.dataset.appId = String(item.app_id);

      const statusPillHtml = item.in_catalog
        ? `<span class="game-not-installed-pill">${escapeHtml(
            item.is_installed ? t("games.badge_installed") : t("games.badge_not_installed")
          )}</span>`
        : "";

      row.innerHTML = `
        <div class="hidden-game-info">
          <span class="hidden-game-name select-text" title="${escapeHtml(item.name)}">${escapeHtml(item.name)}</span>
          <div class="hidden-game-meta">
            <span class="select-text">AppID ${item.app_id}</span>
            ${statusPillHtml}
          </div>
        </div>
        <button type="button" class="btn btn-secondary btn-sm" data-restore-appid="${item.app_id}" onclick="unhideGameFromCatalog(${item.app_id})">
          ${escapeHtml(t("games.btn_restore_game"))}
        </button>
      `;
      listEl.appendChild(row);
    }
  }
}

let hiddenGamesEscapeBound = false;
function bindHiddenGamesModalEscapeListener() {
  if (hiddenGamesEscapeBound) return;
  hiddenGamesEscapeBound = true;
  document.addEventListener("keydown", (e) => {
    if (e && e.key === "Escape" && !contextMenuGame && isHiddenGamesModalOpen()) {
      closeHiddenGamesModal();
    }
  });
}

function openHiddenGamesModal() {
  const modal = document.getElementById("modal-hidden-games");
  if (!modal) return;
  bindHiddenGamesModalEscapeListener();
  renderHiddenGamesModal();
  modal.style.display = "flex";
  if (!hiddenGamesLoaded) {
    loadHiddenGames()
      .then(() => {
        if (isHiddenGamesModalOpen()) {
          renderHiddenGamesModal();
        }
      })
      .catch(() => {});
  }
}
window.openHiddenGamesModal = openHiddenGamesModal;

function closeHiddenGamesModal() {
  const modal = document.getElementById("modal-hidden-games");
  if (modal) modal.style.display = "none";
}
window.closeHiddenGamesModal = closeHiddenGamesModal;

async function loadHiddenGames({ force = false } = {}) {
  if (hiddenGamesLoaded && !force) {
    return getHiddenGamesList();
  }
  if (hiddenGamesLoadPromise && !force) {
    return hiddenGamesLoadPromise;
  }

  const run = (async () => {
    try {
      const res = await invokeBackend("get_hidden_games");
      if (Array.isArray(res)) {
        applyHiddenGamesResponse(res);
      }
      updateHiddenGamesButtonBadge();
      if (isHiddenGamesModalOpen()) {
        renderHiddenGamesModal();
      }
    } catch (err) {
      console.debug("[ChronoKeep Hidden] get_hidden_games error:", err);
    } finally {
      if (hiddenGamesLoadPromise === run) {
        hiddenGamesLoadPromise = null;
      }
    }
    return getHiddenGamesList();
  })();

  hiddenGamesLoadPromise = run;
  return run;
}
window.loadHiddenGames = loadHiddenGames;

function triggerOnDemandEnrichmentForEligibleGames() {
  const all = gameCatalogStore.getAllGames();
  const pendingIds = [];
  for (const g of all) {
    if (!isGameEligibleForEnrichment(g)) continue;
    if (!g.saves_loaded || !g.name_resolved) {
      pendingIds.push(g.app_id);
    }
  }
  if (pendingIds.length > 0) {
    requestGamesEnrichment(Array.from(new Set(pendingIds)), { priority: "normal" });
  }
  resolveSteamMediaForCatalog({ forceRefresh: false }).catch((err) => {
    console.debug("[ChronoKeep Media] on-demand resolve error:", err);
  });
}

function syncShowAllGamesToggleUI() {
  const checkbox = document.getElementById("check-games-show-all");
  const wrap = document.getElementById("games-show-all-wrap");
  if (checkbox) {
    checkbox.checked = Boolean(showAllGames);
  }
  if (wrap) {
    wrap.classList.toggle("is-active", Boolean(showAllGames));
  }
}

function setShowAllGames(enabled) {
  const next = Boolean(enabled);
  showAllGames = next;
  syncShowAllGamesToggleUI();
  updateGamesCounts();
  renderGamesCatalog();

  if (next) {
    triggerOnDemandEnrichmentForEligibleGames();
  } else {
    gameCatalogStore.pruneEnrichmentQueue((id) => {
      const list = gameCatalogStore.getGamesByAppId(id);
      return list.some(isGameEligibleForEnrichment);
    });
    updateGamesRefreshIndicator();
  }
  return showAllGames;
}
window.setShowAllGames = setShowAllGames;

async function hideGameFromCatalog(appId, optionsOrName = {}) {
  const opts =
    optionsOrName && typeof optionsOrName === "object"
      ? optionsOrName
      : { nameOverride: typeof optionsOrName === "string" ? optionsOrName : null };
  const closeDetailModal = Boolean(opts.closeDetailModal);
  const id = Number(appId);
  if (!Number.isFinite(id) || id <= 0) return false;
  if (typeof isSystemAppId === "function" && isSystemAppId(id)) return false;

  const snapshot = Array.from(hiddenGamesMap.entries());
  const storeGame = gameCatalogStore.getGame(id);
  const candidateName =
    (storeGame && !isHiddenPlaceholderName(id, storeGame.name) ? storeGame.name.trim() : null) ||
    (opts.nameOverride && !isHiddenPlaceholderName(id, opts.nameOverride)
      ? opts.nameOverride.trim()
      : null);
  const nonPlaceholderName = candidateName;
  const displayName = nonPlaceholderName || "AppID " + id;

  hiddenGamesMap.set(id, {
    app_id: id,
    name: nonPlaceholderName,
    hidden_at_ts: Math.floor(Date.now() / 1000),
  });

  gameCatalogStore.pruneEnrichmentQueue((queuedId) => queuedId !== id);

  if (closeDetailModal || (isGameDetailModalOpen() && selectedGame?.app_id === id)) {
    const detailModal = document.getElementById("modal-game-detail");
    if (detailModal) detailModal.style.display = "none";
  }

  updateHiddenGamesButtonBadge();
  updateGamesCounts();
  renderGamesCatalog();
  updateGamesRefreshIndicator();
  if (isHiddenGamesModalOpen()) {
    renderHiddenGamesModal();
  }

  showToast(t("games.toast_game_hidden", { name: displayName }));

  try {
    const res = await invokeBackend("hide_game", {
      appId: id,
      name: nonPlaceholderName,
    });
    if (Array.isArray(res)) {
      applyHiddenGamesResponse(res);
      updateHiddenGamesButtonBadge();
      if (isHiddenGamesModalOpen()) {
        renderHiddenGamesModal();
      }
    }
    return true;
  } catch (err) {
    hiddenGamesMap.clear();
    for (const [k, v] of snapshot) {
      hiddenGamesMap.set(k, v);
    }
    updateHiddenGamesButtonBadge();
    updateGamesCounts();
    renderGamesCatalog();
    if (isHiddenGamesModalOpen()) {
      renderHiddenGamesModal();
    }
    showToast(t("games.toast_hide_error", { error: String(err?.message || err || "") }), 5000);
    return false;
  }
}
window.hideGameFromCatalog = hideGameFromCatalog;

async function unhideGameFromCatalog(appId) {
  const id = Number(appId);
  if (!Number.isFinite(id) || id <= 0 || !hiddenGamesMap.has(id)) return false;

  const snapshot = Array.from(hiddenGamesMap.entries());
  const prevEntry = hiddenGamesMap.get(id);
  const storeGame = gameCatalogStore.getGame(id);
  const displayName =
    (storeGame && !isHiddenPlaceholderName(id, storeGame.name) ? storeGame.name.trim() : null) ||
    (prevEntry && !isHiddenPlaceholderName(id, prevEntry.name) ? prevEntry.name.trim() : null) ||
    "AppID " + id;

  hiddenGamesMap.delete(id);
  updateHiddenGamesButtonBadge();
  updateGamesCounts();
  renderGamesCatalog();
  if (isHiddenGamesModalOpen()) {
    renderHiddenGamesModal();
  }

  try {
    const res = await invokeBackend("unhide_game", { appId: id });
    if (Array.isArray(res)) {
      applyHiddenGamesResponse(res);
      updateHiddenGamesButtonBadge();
      if (isHiddenGamesModalOpen()) {
        renderHiddenGamesModal();
      }
    }
  } catch (err) {
    hiddenGamesMap.clear();
    for (const [k, v] of snapshot) {
      hiddenGamesMap.set(k, v);
    }
    updateHiddenGamesButtonBadge();
    updateGamesCounts();
    renderGamesCatalog();
    if (isHiddenGamesModalOpen()) {
      renderHiddenGamesModal();
    }
    showToast(t("games.toast_hide_error", { error: String(err?.message || err || "") }), 5000);
    return false;
  }

  if (!showAllGames && storeGame && !storeGame.is_installed) {
    const hasCloud = Boolean(storeGame.sources && storeGame.sources.has("gdrive_cloud"));
    showToast(
      t(
        hasCloud
          ? "games.toast_game_restored_uninstalled_cloud"
          : "games.toast_game_restored_uninstalled",
        { name: displayName }
      ),
      4500
    );
  } else {
    showToast(t("games.toast_game_restored", { name: displayName }));
  }

  if (storeGame && isGameEligibleForEnrichment(storeGame)) {
    triggerOnDemandEnrichmentForEligibleGames();
  }
  return true;
}
window.unhideGameFromCatalog = unhideGameFromCatalog;

async function unhideAllGamesFromCatalog() {
  const count = hiddenGamesMap.size;
  if (count === 0) return false;

  const snapshot = Array.from(hiddenGamesMap.entries());
  hiddenGamesMap.clear();
  updateHiddenGamesButtonBadge();
  updateGamesCounts();
  renderGamesCatalog();
  if (isHiddenGamesModalOpen()) {
    renderHiddenGamesModal();
  }

  try {
    const res = await invokeBackend("unhide_all_games");
    if (Array.isArray(res)) {
      applyHiddenGamesResponse(res);
      updateHiddenGamesButtonBadge();
      if (isHiddenGamesModalOpen()) {
        renderHiddenGamesModal();
      }
    }
  } catch (err) {
    hiddenGamesMap.clear();
    for (const [k, v] of snapshot) {
      hiddenGamesMap.set(k, v);
    }
    updateHiddenGamesButtonBadge();
    updateGamesCounts();
    renderGamesCatalog();
    if (isHiddenGamesModalOpen()) {
      renderHiddenGamesModal();
    }
    showToast(t("games.toast_hide_error", { error: String(err?.message || err || "") }), 5000);
    return false;
  }

  showToast(t("games.toast_all_restored", { count }));
  triggerOnDemandEnrichmentForEligibleGames();
  return true;
}
window.unhideAllGamesFromCatalog = unhideAllGamesFromCatalog;

// --------------------------------------------------------------------------
// Custom Fluent Win11 Context Menu for Game Cards & List Rows
// --------------------------------------------------------------------------
let contextMenuGame = null;
let contextMenuReqId = 0;
let gameContextMenuListenersBound = false;

async function openGameVaultFolder(game) {
  if (!game) return;
  const { vaultDir } = getEffectiveSteamAndVaultDirs();
  if (!vaultDir) return;

  const cleanVault = String(vaultDir).replace(/[\\/]+$/, "");
  const sep = cleanVault.includes("\\") ? "\\" : "/";
  const acctId = Number(game.account_id || game.cloud_account_id || activeLocalSteamAccount) || 0;

  if (acctId > 0 && Number(game.app_id) > 0) {
    const gameVaultPath = `${cleanVault}${sep}${acctId}${sep}${Number(game.app_id)}`;
    const res = await invokeBackend("open_directory", { path: gameVaultPath });
    if (res && res.success === false) {
      await invokeBackend("open_directory", { path: cleanVault });
    }
    return;
  }

  await invokeBackend("open_directory", { path: cleanVault });
}

function closeGameContextMenu() {
  contextMenuReqId += 1;
  const menu = document.getElementById("game-context-menu");
  if (menu) {
    menu.style.display = "none";
    if (typeof menu.setAttribute === "function") {
      menu.setAttribute("aria-hidden", "true");
    }
    menu.innerHTML = "";
  }
  contextMenuGame = null;
}
window.closeGameContextMenu = closeGameContextMenu;

function createContextMenuButton(item) {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = item.danger ? "context-menu-item danger" : "context-menu-item";
  btn.dataset.ctxAction = item.action;
  if (typeof btn.setAttribute === "function") {
    btn.setAttribute("role", "menuitem");
  }
  btn.innerHTML = `${item.icon}<span>${escapeHtml(item.label)}</span>`;
  btn.onclick = (e) => {
    if (e && typeof e.stopPropagation === "function") e.stopPropagation();
    closeGameContextMenu();
    item.handler();
  };
  return btn;
}

function bindGameContextMenuGlobalListeners() {
  if (gameContextMenuListenersBound) return;
  gameContextMenuListenersBound = true;

  document.addEventListener("click", (e) => {
    if (!contextMenuGame) return;
    const menu = document.getElementById("game-context-menu");
    if (menu && typeof menu.contains === "function" && e?.target && menu.contains(e.target)) {
      return;
    }
    closeGameContextMenu();
  });

  document.addEventListener("keydown", (e) => {
    if (contextMenuGame && e && e.key === "Escape") {
      closeGameContextMenu();
    }
  });

  window.addEventListener("resize", () => {
    if (contextMenuGame) closeGameContextMenu();
  });

  window.addEventListener("blur", () => {
    if (contextMenuGame) closeGameContextMenu();
  });

  const viewport = document.querySelector(".content-viewport");
  if (viewport && typeof viewport.addEventListener === "function") {
    viewport.addEventListener(
      "scroll",
      () => {
        if (contextMenuGame) closeGameContextMenu();
      },
      { passive: true }
    );
  }
}

function openGameContextMenu(event, gameOrKey) {
  if (event) {
    if (typeof event.preventDefault === "function") event.preventDefault();
    if (typeof event.stopPropagation === "function") event.stopPropagation();
  }

  const game =
    typeof gameOrKey === "string" || typeof gameOrKey === "number"
      ? gameCatalogStore.getGame(gameOrKey)
      : gameCatalogStore.getGame(gameOrKey?.catalog_key || gameOrKey?.app_id) || gameOrKey;
  if (!game) return;

  const menu = document.getElementById("game-context-menu");
  if (!menu) return;

  bindGameContextMenuGlobalListeners();
  contextMenuGame = game;
  const reqId = ++contextMenuReqId;

  const { steamDir, vaultDir } = getEffectiveSteamAndVaultDirs();
  const hasVaultOption = Boolean(
    vaultDir ||
      game.local_file_count > 0 ||
      game.has_save_hint ||
      (game.sources && (game.sources.has("local_vault") || game.sources.has("local")))
  ) && Boolean(vaultDir);

  const buildOriginalSaveItem = () => ({
    action: "open-original-save",
    label: t("games.ctx_open_original_save"),
    icon: ORIGINAL_SAVE_FOLDER_ICON_SVG,
    handler: () =>
      openOriginalSaveLocation(
        game.app_id,
        game.cloud_account_id || game.account_id || null,
        { strictAccount: false }
      ),
  });

  const items = [
    {
      action: "details",
      label: t("games.ctx_view_details"),
      icon: `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="10"></circle><line x1="12" y1="16" x2="12" y2="12"></line><line x1="12" y1="8" x2="12.01" y2="8"></line></svg>`,
      handler: () => openGameDetailModal(game.catalog_key || game.app_id),
    },
    {
      action: "steam",
      label: t("games.ctx_open_steam"),
      icon: `<svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M11.979 0C5.678 0 .511 4.86.022 11.037l6.432 2.658c.545-.371 1.203-.59 1.912-.59.063 0 .125.004.188.006l2.861-4.142V8.91c0-2.495 2.028-4.524 4.524-4.524 2.494 0 4.524 2.031 4.524 4.527s-2.03 4.525-4.524 4.525h-.105l-4.076 2.911c0 .052.005.105.005.159 0 1.875-1.515 3.396-3.39 3.396-1.635 0-3.016-1.173-3.331-2.727L.436 15.27C1.862 20.307 6.486 24 11.979 24c6.627 0 12-5.373 12-12s-5.373-12-12-12z"/></svg>`,
      handler: () => invokeBackend("open_steam_store", { appId: game.app_id }),
    },
    {
      action: "copy-appid",
      label: t("games.ctx_copy_appid"),
      icon: `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><rect x="9" y="9" width="13" height="13" rx="2" ry="2"></rect><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"></path></svg>`,
      handler: () =>
        copyTextToClipboard(
          String(game.app_id),
          t("games.ctx_appid_copied", { appid: game.app_id })
        ),
    },
  ];

  if (game.original_save_exists === true) {
    items.push(buildOriginalSaveItem());
  }

  if (hasVaultOption) {
    items.push({
      action: "open-vault",
      label: t("games.ctx_open_vault"),
      icon: `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"></path></svg>`,
      handler: () => openGameVaultFolder(game),
    });
  }

  items.push({ divider: true });
  items.push({
    action: "hide",
    label: t("games.ctx_hide_game"),
    icon: HIDE_GAME_ICON_SVG,
    danger: true,
    handler: () => hideGameFromCatalog(game.app_id, game.name),
  });

  menu.innerHTML = "";
  for (const item of items) {
    if (item.divider) {
      const div = document.createElement("div");
      div.className = "context-menu-divider";
      menu.appendChild(div);
      continue;
    }
    menu.appendChild(createContextMenuButton(item));
  }

  menu.style.display = "flex";
  if (typeof menu.setAttribute === "function") {
    menu.setAttribute("aria-hidden", "false");
  }

  // If original_save_exists is still unknown (null/undefined), resolve asynchronously
  // without blocking menu open, and insert the option dynamically if it exists.
  if (game.original_save_exists == null) {
    invokeBackend("resolve_original_save_location", {
      appId: game.app_id,
      accountId: game.cloud_account_id || game.account_id || null,
      steamDir: steamDir || null,
      vaultDir: vaultDir || null,
      strictAccount: false,
    })
      .then((loc) => {
        if (!loc || typeof loc !== "object") return;
        game.original_save_exists = Boolean(loc.exists);
        game.original_save_path = loc.path || null;
        game.original_save_kind = loc.kind || null;
        if (
          !loc.exists ||
          reqId !== contextMenuReqId ||
          contextMenuGame !== game ||
          menu.style.display === "none"
        ) {
          return;
        }
        const alreadyHas = Array.from(menu.children || []).some(
          (c) => c.dataset && c.dataset.ctxAction === "open-original-save"
        );
        if (alreadyHas) return;

        const origBtn = createContextMenuButton(buildOriginalSaveItem());
        const childrenArr = Array.from(menu.children || []);
        const anchor =
          childrenArr.find((c) => c.dataset && c.dataset.ctxAction === "open-vault") ||
          childrenArr.find((c) => c.classList && c.classList.contains("context-menu-divider")) ||
          null;
        if (typeof menu.insertBefore === "function") {
          menu.insertBefore(origBtn, anchor);
        } else if (Array.isArray(menu.children)) {
          origBtn.parentElement = menu;
          const idx = anchor ? menu.children.indexOf(anchor) : -1;
          if (idx >= 0) {
            menu.children.splice(idx, 0, origBtn);
          } else {
            menu.children.push(origBtn);
          }
        } else {
          menu.appendChild(origBtn);
        }
      })
      .catch(() => {});
  }

  const vw = Number(window.innerWidth) || 1024;
  const vh = Number(window.innerHeight) || 768;
  const rect = typeof menu.getBoundingClientRect === "function" ? menu.getBoundingClientRect() : null;
  const menuW = (rect && rect.width) || 224;
  const menuH = (rect && rect.height) || 210;
  const rawX = Number(event?.clientX) || 0;
  const rawY = Number(event?.clientY) || 0;
  const clampedX = Math.max(8, Math.min(rawX, vw - menuW - 8));
  const clampedY = Math.max(8, Math.min(rawY, vh - menuH - 8));
  menu.style.left = `${clampedX}px`;
  menu.style.top = `${clampedY}px`;
}
window.openGameContextMenu = openGameContextMenu;

let cloudDiscoveryState = {
  status: "idle",
  gamesCount: 0,
  readyCount: 0,
  pendingCount: 0,
  savesCount: 0,
  totalBytes: 0,
  totalSizeFormatted: "0 B",
  accountMode: "none",
  activeLocalAccount: 0,
  accountsFound: [],
  multipleAccounts: false,
  fromCache: false,
  rateLimited: false,
  games: [],
  message: "",
  error: null,
};

function safeSetAttr(el, name, value) {
  if (el && typeof el.setAttribute === "function") {
    el.setAttribute(name, value);
  }
}

function safeRemoveAttr(el, name) {
  if (el && typeof el.removeAttribute === "function") {
    el.removeAttribute(name);
  }
}

function isRateLimitedCloudErrorText(errText) {
  const lower = String(errText || "").toLowerCase();
  return (
    lower.includes("rate_limit_cooldown") ||
    lower.includes("ratelimitexceeded") ||
    lower.includes("userratelimitexceeded") ||
    lower.includes("sharingratelimitexceeded") ||
    lower.includes("quotaexceeded") ||
    lower.includes("http=429")
  );
}

function parseRetryAfterMsFromDiagnostic(errText) {
  const m = String(errText || "").match(/retry_after=(\d+)s/i);
  if (!m) return 0;
  const secs = Number(m[1]);
  return Number.isFinite(secs) && secs > 0 ? secs * 1000 : 0;
}

function getCloudRateLimitSnapshot() {
  if (!appConfig.gdrive_connected) {
    return {
      paused: false,
      resumeAtMs: 0,
      remainingSecs: 0,
      remainingMs: 0,
      streak: 0,
      reason: "",
      source: "",
      pendingCount: 0,
      daemonOnline: false,
    };
  }
  if (cloudRateLimitCtrl) {
    const snap = cloudRateLimitCtrl.getSnapshot();
    if (snap.paused) {
      cloudRateLimitUntilMs = snap.resumeAtMs;
      cloudRateLimitPendingCount = snap.pendingCount;
      cloudRateLimitReason = snap.reason;
      return snap;
    }
    if (cloudRateLimitUntilMs > Date.now()) {
      const remMs = Math.min(cloudRateLimitUntilMs - Date.now(), CLOUD_RATE_LIMIT_MAX_MS);
      return {
        ...snap,
        paused: true,
        resumeAtMs: cloudRateLimitUntilMs,
        remainingMs: remMs,
        remainingSecs: Math.max(1, Math.ceil(remMs / 1000)),
        streak: Math.max(1, cloudRateLimitStreak),
        reason: cloudRateLimitReason || "rateLimitExceeded",
        pendingCount: Math.max(snap.pendingCount || 0, cloudRateLimitPendingCount),
      };
    }
    return snap;
  }
  const now = Date.now();
  const remainingMs = cloudRateLimitUntilMs > now ? cloudRateLimitUntilMs - now : 0;
  const paused = remainingMs > 0;
  return {
    paused,
    resumeAtMs: paused ? cloudRateLimitUntilMs : 0,
    remainingSecs: paused ? Math.max(1, Math.ceil(remainingMs / 1000)) : 0,
    remainingMs,
    streak: paused ? cloudRateLimitStreak : 0,
    reason: paused ? cloudRateLimitReason || "rateLimitExceeded" : "",
    source: "",
    pendingCount: cloudRateLimitPendingCount,
    daemonOnline: daemonOnline,
  };
}

function isCloudRateLimitActive() {
  return Boolean(appConfig.gdrive_connected && getCloudRateLimitSnapshot().paused);
}

function hasCachedCloudGamesForBanner() {
  if (!gameCatalogStore || typeof gameCatalogStore.getAllGames !== "function") {
    return false;
  }
  return gameCatalogStore
    .getAllGames()
    .some((g) => Boolean(g && (g.has_cloud_backup || g.origin === "cloud")));
}

function clearCloudRateLimitTimers() {
  if (cloudRateLimitTimerId != null) {
    clearTimeout(cloudRateLimitTimerId);
    cloudRateLimitTimerId = null;
  }
  if (cloudRateLimitCountdownInterval != null) {
    clearInterval(cloudRateLimitCountdownInterval);
    cloudRateLimitCountdownInterval = null;
  }
}

function updateCloudRateLimitActionControls() {
  const snap = getCloudRateLimitSnapshot();
  const paused = Boolean(appConfig.gdrive_connected && snap.paused);
  const seconds = Math.max(1, snap.remainingSecs || 1);

  const disableRefresh = cloudRateLimitCtrl
    ? cloudRateLimitCtrl.shouldDisableCloudRefresh({ paused, activeGameFilter })
    : paused && activeGameFilter === "cloud";

  const refreshBtn = document.getElementById("btn-refresh-games");
  if (refreshBtn) {
    refreshBtn.disabled = disableRefresh;
    if (disableRefresh) {
      safeSetAttr(refreshBtn, "aria-disabled", "true");
      refreshBtn.classList.add("is-rate-limit-disabled");
      const waitingLabel = t("games.btn_refresh_cloud_waiting", { seconds });
      refreshBtn.title = waitingLabel;
      const span =
        typeof refreshBtn.querySelector === "function"
          ? refreshBtn.querySelector("span[data-i18n]") || refreshBtn.querySelector("span")
          : null;
      if (span) {
        span.textContent = waitingLabel;
      }
    } else {
      safeRemoveAttr(refreshBtn, "aria-disabled");
      refreshBtn.classList.remove("is-rate-limit-disabled");
      refreshBtn.title = t("games.btn_refresh_cloud_title");
      const span =
        typeof refreshBtn.querySelector === "function"
          ? refreshBtn.querySelector("span[data-i18n]") || refreshBtn.querySelector("span")
          : null;
      if (span) {
        span.textContent = t("games.btn_refresh_cloud");
      }
    }
  }

  const disableRetry = cloudRateLimitCtrl
    ? cloudRateLimitCtrl.shouldDisableCloudRetry({ paused })
    : paused;

  const detailRefreshBtn = document.getElementById("btn-detail-refresh-saves");
  if (detailRefreshBtn) {
    if (detailRefreshBtn.dataset && detailRefreshBtn.dataset.origTitle === undefined) {
      detailRefreshBtn.dataset.origTitle = detailRefreshBtn.title || "";
    }
    detailRefreshBtn.disabled = disableRetry;
    if (disableRetry) {
      safeSetAttr(detailRefreshBtn, "aria-disabled", "true");
      if (detailRefreshBtn.classList) {
        detailRefreshBtn.classList.add("btn-cloud-rate-limit-disabled");
      }
      detailRefreshBtn.title = t("games.btn_refresh_cloud_waiting", { seconds });
    } else {
      safeRemoveAttr(detailRefreshBtn, "aria-disabled");
      if (detailRefreshBtn.classList) {
        detailRefreshBtn.classList.remove("btn-cloud-rate-limit-disabled");
      }
      detailRefreshBtn.title =
        (detailRefreshBtn.dataset && detailRefreshBtn.dataset.origTitle) || "";
    }
  }

  const retrySelectors = [
    '[data-games-cloud-action="retry"]',
    '[data-detail-saves-action="retry"]',
    '[data-cloud-banner-action="retry"]',
  ];
  const visitedBtns = new Set();
  const collectBtn = (btn) => {
    if (btn && !visitedBtns.has(btn)) visitedBtns.add(btn);
  };
  for (const sel of retrySelectors) {
    const nodes =
      typeof document.querySelectorAll === "function" ? document.querySelectorAll(sel) : [];
    for (const btn of nodes) collectBtn(btn);
  }
  const detailStatusEl = document.getElementById("detail-saves-status");
  if (detailStatusEl && typeof detailStatusEl.querySelector === "function") {
    collectBtn(detailStatusEl.querySelector('[data-detail-saves-action="retry"]'));
  }
  for (const btn of visitedBtns) {
    btn.disabled = disableRetry;
    if (disableRetry) {
      safeSetAttr(btn, "aria-disabled", "true");
      if (btn.classList) btn.classList.add("btn-cloud-rate-limit-disabled");
      const waitText = t("games.btn_retry_waiting", { seconds });
      btn.title = waitText;
      btn.textContent = waitText;
    } else {
      safeRemoveAttr(btn, "aria-disabled");
      if (btn.classList) btn.classList.remove("btn-cloud-rate-limit-disabled");
      btn.title = "";
      btn.textContent = t("games.btn_retry_cloud");
    }
  }

  // Sync cloud-only Achievements workspace refresh/retry buttons with rate-limit state
  const achPageWs = document.getElementById("ach-page-workspace");
  if (achPageWs && typeof achPageWs.querySelectorAll === "function") {
    const achState =
      typeof pageAchievementsController !== "undefined" &&
      pageAchievementsController &&
      typeof pageAchievementsController.getState === "function"
        ? pageAchievementsController.getState()
        : null;
    const achIsCloud = Boolean(
      (achState && (achState.cloudOnly || achState.origin === "cloud")) ||
        (typeof achPageSelectedGame !== "undefined" &&
          achPageSelectedGame &&
          typeof isCloudOnlyGameHelper === "function" &&
          isCloudOnlyGameHelper(achPageSelectedGame))
    );
    if (achIsCloud) {
      const achBusy = Boolean(achState && achState.busy);
      const achDisable = achBusy || disableRetry;
      achPageWs.querySelectorAll(".ach-act-refresh").forEach((btn) => {
        btn.disabled = achDisable;
        if (disableRetry) {
          safeSetAttr(btn, "aria-disabled", "true");
        } else {
          safeRemoveAttr(btn, "aria-disabled");
        }
      });
    }
  }
}
window.updateCloudRateLimitActionControls = updateCloudRateLimitActionControls;

function handleCloudRateLimitExpired() {
  const pendingResume = cloudRateLimitResumeCallback;
  cloudRateLimitResumeCallback = null;
  clearCloudRateLimitTimers();
  cloudRateLimitUntilMs = 0;
  cloudRateLimitReason = "";
  if (cloudRateLimitCtrl) {
    const prevPending = cloudRateLimitPendingCount;
    cloudRateLimitCtrl.reset();
    cloudRateLimitPendingCount = prevPending;
  }
  cloudDiscoveryState = {
    ...cloudDiscoveryState,
    rateLimited: false,
  };
  renderGamesCloudBanner();
  updateGamesRefreshIndicator();
  updateCloudRateLimitActionControls();
  renderGamesCatalog();

  // Re-render cloud-only Achievements workspace if it was displaying rate_limited state so buttons re-enable
  if (
    typeof pageAchievementsController !== "undefined" &&
    pageAchievementsController &&
    typeof pageAchievementsController.getState === "function" &&
    typeof renderAchievementsWorkspace === "function"
  ) {
    const achState = pageAchievementsController.getState();
    const achWs = document.getElementById("ach-page-workspace");
    if (
      achWs &&
      achState &&
      achState.game &&
      (achState.schemaStatus === "rate_limited" || achState.rateLimited)
    ) {
      const targetGame = achPageSelectedGame || achState.game;
      const ctx = {
        mode: "page",
        isCloudOnly: true,
        onReload: (force) =>
          loadAchievementsIntoWorkspace(targetGame, pageAchievementsController, achWs, ctx, force),
      };
      renderAchievementsWorkspace(achWs, pageAchievementsController, { ...ctx, loading: false });
    }
  }

  // Never trigger auto-resume if another signal re-armed pause
  if (isCloudRateLimitActive()) {
    return;
  }

  if (typeof pendingResume === "function") {
    if (!isCloudInspectWorkerRunning) {
      pendingResume();
    }
  } else if (
    appConfig.gdrive_connected &&
    activeGameFilter === "cloud" &&
    !isCloudDiscoveryInFlight &&
    !isCloudInspectWorkerRunning &&
    !hasCachedCloudGamesForBanner() &&
    (cloudDiscoveryState.status === "error" || cloudDiscoveryState.status === "idle")
  ) {
    discoverCloudGamesAfterConnect({ force: false, silent: true }).catch(() => {});
  }
}

function armCloudRateLimitTimers(delayMs, onResume) {
  clearCloudRateLimitTimers();
  if (typeof onResume === "function") {
    cloudRateLimitResumeCallback = onResume;
  }
  if (typeof setInterval === "function") {
    cloudRateLimitCountdownInterval = setInterval(() => {
      const snap = getCloudRateLimitSnapshot();
      if (!snap.paused) {
        handleCloudRateLimitExpired();
        return;
      }
      renderGamesCloudBanner();
      updateGamesRefreshIndicator();
      updateCloudRateLimitActionControls();
    }, 1000);
  }
  cloudRateLimitTimerId = setTimeout(() => {
    handleCloudRateLimitExpired();
  }, Math.max(1, Number(delayMs) || 1));
}

function scheduleCloudRateLimitCooldown(retryAfterMs, onResume, opts = {}) {
  if (!appConfig.gdrive_connected) {
    return;
  }
  let delay = 0;
  if (cloudRateLimitCtrl) {
    const res = cloudRateLimitCtrl.applyLocalRateLimit(retryAfterMs, opts);
    cloudRateLimitStreak = res.snapshot.streak;
    cloudRateLimitUntilMs = res.snapshot.resumeAtMs;
    cloudRateLimitReason = res.snapshot.reason;
    cloudRateLimitPendingCount = res.snapshot.pendingCount;
    delay = res.snapshot.remainingMs;
  } else {
    cloudRateLimitStreak += 1;
    const expDelay = Math.min(
      CLOUD_RATE_LIMIT_BASE_MS * Math.pow(2, cloudRateLimitStreak - 1),
      CLOUD_RATE_LIMIT_MAX_MS
    );
    delay = Math.min(Math.max(Number(retryAfterMs) || 0, expDelay), CLOUD_RATE_LIMIT_MAX_MS);
    cloudRateLimitUntilMs = Date.now() + delay;
    cloudRateLimitReason = String(opts.reason || "rateLimitExceeded");
  }

  cloudDiscoveryState = {
    ...cloudDiscoveryState,
    rateLimited: true,
  };
  renderGamesCloudBanner();
  updateGamesRefreshIndicator();
  updateCloudRateLimitActionControls();
  renderGamesCatalog();

  armCloudRateLimitTimers(delay, onResume);
}

async function syncCloudRateLimitFromBackend() {
  if (!appConfig.gdrive_connected) {
    clearCloudRateLimitTimers();
    cloudRateLimitUntilMs = 0;
    cloudRateLimitStreak = 0;
    cloudRateLimitPendingCount = 0;
    cloudRateLimitReason = "";
    if (cloudRateLimitCtrl) {
      cloudRateLimitCtrl.reset();
    }
    updateCloudRateLimitActionControls();
    return null;
  }
  if (cloudRateLimitPollInFlight) {
    return null;
  }
  cloudRateLimitPollInFlight = true;
  try {
    const { steamDir, vaultDir } = getEffectiveSteamAndVaultDirs();
    const dto = await invokeBackend("get_gdrive_rate_limit_status", {
      steamDir,
      vaultDir,
    });
    if (!dto || typeof dto !== "object") {
      return null;
    }
    const wasPaused = isCloudRateLimitActive();
    let snap;
    let becameUnpaused = false;

    if (cloudRateLimitCtrl) {
      const res = cloudRateLimitCtrl.applyBackendStatus(dto, {
        gdriveConnected: appConfig.gdrive_connected,
      });
      snap = res.snapshot;
      becameUnpaused = res.becameUnpaused;
      cloudRateLimitUntilMs = snap.resumeAtMs;
      cloudRateLimitStreak = snap.streak;
      cloudRateLimitPendingCount = snap.pendingCount;
      cloudRateLimitReason = snap.reason;
    } else {
      const remMs = dto.paused
        ? Math.min(
            Number(dto.remaining_ms) ||
              (Number(dto.remaining_secs) || 0) * 1000 ||
              Math.max(0, (Number(dto.resume_at_unix) || 0) * 1000 - Date.now()),
            CLOUD_RATE_LIMIT_MAX_MS
          )
        : 0;
      cloudRateLimitUntilMs = remMs > 0 ? Date.now() + remMs : 0;
      cloudRateLimitStreak = remMs > 0 ? Math.max(1, Number(dto.streak) || 1) : 0;
      cloudRateLimitPendingCount = Math.max(0, Number(dto.pending_count) || 0);
      cloudRateLimitReason = remMs > 0 ? String(dto.reason || "rateLimitExceeded") : "";
      snap = getCloudRateLimitSnapshot();
      becameUnpaused = wasPaused && !snap.paused;
    }

    if (snap.paused) {
      cloudDiscoveryState = {
        ...cloudDiscoveryState,
        rateLimited: true,
      };
      armCloudRateLimitTimers(snap.remainingMs, null);
      renderGamesCloudBanner();
      updateGamesRefreshIndicator();
      updateCloudRateLimitActionControls();
      renderGamesCatalog();
    } else if (becameUnpaused) {
      handleCloudRateLimitExpired();
    } else {
      renderGamesCloudBanner();
      updateCloudRateLimitActionControls();
    }

    return snap;
  } catch (_) {
    return null;
  } finally {
    cloudRateLimitPollInFlight = false;
  }
}
window.syncCloudRateLimitFromBackend = syncCloudRateLimitFromBackend;

function startCloudRateLimitPolling() {
  if (cloudRateLimitPollInterval != null) return;
  if (typeof setInterval !== "function") return;
  cloudRateLimitPollInterval = setInterval(() => {
    if (!appConfig.gdrive_connected) return;
    if (document.visibilityState && document.visibilityState !== "visible") return;
    const pageGames = document.getElementById("page-games");
    const gamesActive = Boolean(pageGames && pageGames.classList && pageGames.classList.contains("active"));
    if (gamesActive || isCloudRateLimitActive()) {
      syncCloudRateLimitFromBackend().catch(() => {});
    }
  }, CLOUD_RATE_LIMIT_POLL_MS);
}

function invalidateCloudDiscoveryCache() {
  cloudDiscoveryLastSuccessAt = 0;
  cloudDiscoveryLastContextKey = "";
  clearCloudRateLimitTimers();
  cloudRateLimitResumeCallback = null;
  cloudRateLimitStreak = 0;
  cloudRateLimitUntilMs = 0;
  cloudRateLimitPendingCount = 0;
  cloudRateLimitReason = "";
  if (cloudRateLimitCtrl) {
    cloudRateLimitCtrl.reset();
  }
  cloudInspectRetryCounts.clear();
  forcedCloudInspectKeys.clear();
  cloudInspectGenId += 1;
  isCloudInspectWorkerRunning = false;
  isForceCloudInspectCycle = false;
  gameCatalogStore.clearCloudInspectQueue();
  updateCloudRateLimitActionControls();
}
const inFlightCloudDownloads = new Set();
let detailSavesFetchGenId = 0;
let currentDetailSaveDetails = null;

try {
  currentGamesViewMode = localStorage.getItem("chronokeep_games_view_mode") || "grid";
} catch (_) {}

function isGameDetailModalOpen() {
  const modal = document.getElementById("modal-game-detail");
  return Boolean(modal && modal.style.display && modal.style.display !== "none");
}

function isAchievementsModalOpen() {
  const modal = document.getElementById("modal-achievements");
  return Boolean(modal && modal.style.display && modal.style.display !== "none");
}

function isTitleStillPending(game) {
  return Boolean(
    game &&
    !game.name_resolved &&
    game.enrichment_state !== "ready" &&
    game.enrichment_state !== "fallback"
  );
}

function handleCoverLoad(img) {
  if (!img) return;
  const wrap = img.parentElement;
  if (!wrap) return;
  const skeleton = wrap.querySelector(".game-cover-skeleton");
  if (skeleton) {
    skeleton.classList.add("is-hidden");
  }
}
window.handleCoverLoad = handleCoverLoad;

async function handleCoverError(img, appId) {
  if (!img) return;
  const numericAppId = Number(appId);
  const isListThumb =
    img.classList.contains("game-list-thumb") ||
    Boolean(img.parentElement?.classList?.contains("game-list-thumb-wrap"));

  if (!isListThumb) {
    // Strictly 2:3 vertical chain for grid cards (AC-10) — NEVER header.jpg / capsule_616x353.jpg
    if (!img.dataset.triedVertical2x) {
      img.dataset.triedVertical2x = "1";
      img.src = `https://cdn.cloudflare.steamstatic.com/steam/apps/${numericAppId}/library_600x900_2x.jpg`;
      return;
    }
    if (!img.dataset.triedVerticalCapsule) {
      img.dataset.triedVerticalCapsule = "1";
      img.src = `https://cdn.cloudflare.steamstatic.com/steam/apps/${numericAppId}/library_capsule.jpg`;
      return;
    }
    if (!img.dataset.triedResolved) {
      img.dataset.triedResolved = "1";
      try {
        const resolved = await invokeBackend("resolve_game_cover_url", {
          appId: numericAppId,
          kind: "vertical",
        });
        if (resolved) {
          img.classList.remove("fallback-header");
          img.style.display = "block";
          const art = img.parentElement?.querySelector(".fluent-art-cover");
          if (art) art.style.display = "none";
          if (img.dataset) {
            img.dataset.appliedCoverUrl = resolved;
          }
          img.src = resolved;
          gameCatalogStore.patchGameMedia(numericAppId, { cover_url: resolved });
          return;
        }
      } catch (e) {
        console.debug("[ChronoKeep Cover] resolve_game_cover_url(vertical) error:", e);
      }
    }
  } else {
    // Horizontal chain for list-view thumbnails
    if (!img.dataset.triedHeader) {
      img.dataset.triedHeader = "1";
      img.src = `https://cdn.cloudflare.steamstatic.com/steam/apps/${numericAppId}/header.jpg`;
      return;
    }
    if (!img.dataset.triedCapsule) {
      img.dataset.triedCapsule = "1";
      img.src = `https://cdn.cloudflare.steamstatic.com/steam/apps/${numericAppId}/capsule_616x353.jpg`;
      return;
    }
    if (!img.dataset.triedResolved) {
      img.dataset.triedResolved = "1";
      try {
        const resolved = await invokeBackend("resolve_game_cover_url", {
          appId: numericAppId,
          kind: "horizontal",
        });
        if (resolved) {
          img.style.display = "block";
          const artThumb = img.parentElement?.querySelector(".fluent-art-thumb");
          if (artThumb) artThumb.style.display = "none";
          if (img.dataset) {
            img.dataset.appliedHeaderUrl = resolved;
          }
          img.src = resolved;
          gameCatalogStore.patchGameMedia(numericAppId, { header_url: resolved });
          return;
        }
      } catch (e) {
        console.debug("[ChronoKeep Cover] resolve_game_cover_url(horizontal) error:", e);
      }
    }
  }

  // Stage 4: All CDN/local images failed -> Fluent fallback
  const resolvedTitle = gameCatalogStore.getGame(numericAppId)?.name || `AppID ${numericAppId}`;
  console.debug(`[ChronoKeep Cover] AppID ${numericAppId} (${resolvedTitle}) has no store CDN images.`);
  const wrap = img.parentElement;
  if (!wrap) return;
  img.style.display = "none";

  const skeleton = wrap.querySelector(".game-cover-skeleton");
  if (skeleton) {
    skeleton.classList.add("is-hidden");
  }

  if (isListThumb) {
    let thumb = wrap.querySelector(".fluent-art-thumb");
    if (!thumb) {
      thumb = document.createElement("div");
      thumb.className = "fluent-art-thumb";
      const hue = (Number(appId) * 137) % 360;
      thumb.style.background = `radial-gradient(circle at 50% 30%, hsl(${hue}, 55%, 24%) 0%, hsl(${(hue + 45) % 360}, 50%, 10%) 100%)`;
      thumb.innerHTML = `<span style="font-size: 16px;">🎮</span>`;
      wrap.appendChild(thumb);
    } else {
      thumb.style.display = "flex";
    }
    return;
  }

  let art = wrap.querySelector(".fluent-art-cover");
  if (!art) {
    art = document.createElement("div");
    art.className = "fluent-art-cover";
    const hue = (Number(appId) * 137) % 360;
    art.style.background = `radial-gradient(circle at 50% 30%, hsl(${hue}, 55%, 24%) 0%, hsl(${(hue + 45) % 360}, 50%, 10%) 100%)`;
    art.innerHTML = `
      <div class="art-icon-circle">🎮</div>
      <div class="art-game-title select-text">${escapeHtml(resolvedTitle)}</div>
      <div class="art-game-appid">AppID ${appId}</div>
    `;
    wrap.appendChild(art);
  } else {
    const artTitle = art.querySelector(".art-game-title");
    if (artTitle) artTitle.textContent = resolvedTitle;
    art.style.display = "flex";
  }
}
window.handleCoverError = handleCoverError;

function updateGamesRefreshIndicator() {
  const indicatorEl = document.getElementById("games-refresh-indicator");
  const textEl = document.getElementById("games-refresh-indicator-text");
  const refreshBtn = document.getElementById("btn-refresh-games");
  const metadataBtn = document.getElementById("btn-refresh-games-metadata");
  const progress = gameCatalogStore.getEnrichmentProgress();
  const cloudProgress = gameCatalogStore.getCloudInspectProgress();

  if (isMetadataRefreshInFlight) {
    if (indicatorEl) indicatorEl.style.display = "inline-flex";
    if (textEl) textEl.textContent = t("games.refreshing_metadata_status");
    if (metadataBtn) metadataBtn.classList.add("btn-refresh-spinning");
    if (refreshBtn) refreshBtn.classList.remove("btn-refresh-spinning");
    return;
  }

  if (metadataBtn) metadataBtn.classList.remove("btn-refresh-spinning");

  if (isDiscoveryInFlight) {
    if (indicatorEl) indicatorEl.style.display = "inline-flex";
    if (textEl) textEl.textContent = t("games.refreshing_status");
    if (refreshBtn) refreshBtn.classList.add("btn-refresh-spinning");
    return;
  }

  if (isCloudDiscoveryInFlight) {
    if (indicatorEl) indicatorEl.style.display = "inline-flex";
    if (textEl) textEl.textContent = t("games.cloud_discovering_folders");
    if (refreshBtn) refreshBtn.classList.add("btn-refresh-spinning");
    return;
  }

  if (isCloudRateLimitActive()) {
    const snap = getCloudRateLimitSnapshot();
    const seconds = Math.max(1, snap.remainingSecs || 1);
    if (indicatorEl) indicatorEl.style.display = "inline-flex";
    if (textEl) textEl.textContent = t("games.cloud_rate_limit_wait", { seconds });
    if (refreshBtn) refreshBtn.classList.remove("btn-refresh-spinning");
    updateCloudRateLimitActionControls();
    return;
  }

  updateCloudRateLimitActionControls();

  if (cloudProgress.pending > 0 || cloudProgress.inFlight > 0) {
    if (indicatorEl) indicatorEl.style.display = "inline-flex";
    if (textEl) {
      textEl.textContent = t("games.cloud_inspecting_progress", {
        done: cloudProgress.done,
        total: cloudProgress.total,
      });
    }
    if (refreshBtn) refreshBtn.classList.add("btn-refresh-spinning");
    return;
  }

  if (progress.pending > 0 || progress.inFlight > 0) {
    if (indicatorEl) indicatorEl.style.display = "inline-flex";
    if (textEl) {
      textEl.textContent = t("games.enriching_status", {
        done: progress.done,
        total: progress.total,
      });
    }
    if (refreshBtn) refreshBtn.classList.add("btn-refresh-spinning");
    return;
  }

  if (indicatorEl) indicatorEl.style.display = "none";
  if (refreshBtn) refreshBtn.classList.remove("btn-refresh-spinning");
}

function syncCloudAccountFilterDefault(accountsFound, activeLocalAccount) {
  const accounts = Array.isArray(accountsFound)
    ? accountsFound.map(Number).filter((n) => Number.isFinite(n) && n > 0)
    : [];
  const incomingLocal = Number(activeLocalAccount) || 0;
  if (incomingLocal > 0) {
    activeLocalSteamAccount = incomingLocal;
  }
  const effLocal =
    incomingLocal ||
    activeLocalSteamAccount ||
    Number(cloudDiscoveryState.activeLocalAccount) ||
    0;

  if (accounts.length <= 1) {
    selectedCloudAccountFilter = "all";
    cloudAccountFilterUserSelected = false;
    return selectedCloudAccountFilter;
  }

  const isCurrentValid =
    selectedCloudAccountFilter === "all" ||
    accounts.includes(Number(selectedCloudAccountFilter));

  if (!cloudAccountFilterUserSelected || !isCurrentValid) {
    selectedCloudAccountFilter =
      effLocal > 0 && accounts.includes(effLocal) ? String(effLocal) : "all";
  }

  return selectedCloudAccountFilter;
}

function renderCloudAccountFilterSelect() {
  const wrap = document.getElementById("games-cloud-account-filter-wrap");
  const select = document.getElementById("games-cloud-account-select");
  if (!wrap || !select) return;

  const accounts = Array.isArray(cloudDiscoveryState.accountsFound)
    ? cloudDiscoveryState.accountsFound.map(Number).filter((n) => Number.isFinite(n) && n > 0)
    : [];

  if (accounts.length > 1 && activeGameFilter === "cloud") {
    const effLocal =
      activeLocalSteamAccount || Number(cloudDiscoveryState.activeLocalAccount) || 0;
    const optionsHtml = [
      `<option value="all">${escapeHtml(t("games.cloud_account_all"))}</option>`,
      ...accounts.map((acct) => {
        const label =
          effLocal > 0 && acct === effLocal
            ? t("games.cloud_account_current", { account: acct })
            : t("games.account_badge", { account: acct });
        return `<option value="${acct}">${escapeHtml(label)}</option>`;
      }),
    ].join("");
    select.innerHTML = optionsHtml;
    select.value = selectedCloudAccountFilter;
    wrap.style.display = "inline-flex";
  } else {
    wrap.style.display = "none";
  }
}

function enqueuePendingCloudInspectForActiveAccount() {
  const pendingKeys = gameCatalogStore.getPendingCloudInspectKeys({
    cloudAccountFilter: selectedCloudAccountFilter,
  });
  if (pendingKeys.length > 0) {
    gameCatalogStore.enqueueCloudInspect(pendingKeys, { priority: "normal" });
    if (
      isGameDetailModalOpen() &&
      selectedGame &&
      pendingKeys.includes(selectedGame.catalog_key)
    ) {
      gameCatalogStore.enqueueCloudInspect([selectedGame.catalog_key], { priority: "high" });
    }
    updateGamesRefreshIndicator();
    pumpCloudInspectQueue(cloudInspectGenId);
  }
}

function setCloudAccountFilter(value, { userInitiated = true } = {}) {
  const raw = value != null ? String(value) : "all";
  const nextVal = raw === "all" ? "all" : (Number(raw) > 0 ? String(Number(raw)) : "all");
  selectedCloudAccountFilter = nextVal;
  if (userInitiated) {
    cloudAccountFilterUserSelected = true;
  }
  updateGamesCounts();
  renderGamesCloudBanner();
  renderCloudAccountFilterSelect();
  renderGamesCatalog();
  enqueuePendingCloudInspectForActiveAccount();
  const achPageEl = document.getElementById("page-achievements");
  if (achPageEl && achPageEl.classList.contains("active")) {
    if (typeof renderAchPageCloudAccountFilterSelect === "function") {
      renderAchPageCloudAccountFilterSelect();
    }
    if (typeof renderAchievementsPageGamesList === "function") {
      renderAchievementsPageGamesList();
    }
  }
  return selectedCloudAccountFilter;
}
window.setCloudAccountFilter = setCloudAccountFilter;

function getEffectiveSteamAndVaultDirs() {
  const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
  const inputVault = document.getElementById("input-vault-dir")?.value?.trim();
  return {
    steamDir: inputSteam || appConfig.steam_dir || null,
    vaultDir: inputVault || appConfig.vault_dir || null,
  };
}

function matchesActiveGameFilters(game) {
  if (!game) return false;
  if (typeof isSystemAppId === "function" && isSystemAppId(game.app_id)) return false;
  if (isGameHidden(game.app_id)) return false;

  const hasCloudSource = Boolean(game.sources && game.sources.has("gdrive_cloud"));
  const hasLocalSource = Boolean(
    game.sources && (game.sources.has("local") || game.sources.has("local_vault"))
  );
  const matchesSelectedAccount =
    selectedCloudAccountFilter === "all" ||
    (Number(game.cloud_account_id || game.account_id) || 0) === Number(selectedCloudAccountFilter);

  const isLocalTab =
    activeGameFilter === "tools" ||
    activeGameFilter === "official" ||
    activeGameFilter === "all";
  if (isLocalTab && !showAllGames && !game.is_installed) {
    return false;
  }

  if (activeGameFilter === "tools" && game.origin !== "tools") return false;
  if (activeGameFilter === "official" && game.origin !== "official") return false;
  if (activeGameFilter === "cloud") {
    if (!hasCloudSource) return false;
    if (!matchesSelectedAccount) return false;
  }
  if (activeGameFilter === "all" && !hasLocalSource && hasCloudSource) {
    if (!matchesSelectedAccount) return false;
  }
  if (gamesSearchQuery) {
    const q = gamesSearchQuery.toLowerCase();
    const matchName = Boolean(game.name && game.name.toLowerCase().includes(q));
    const matchId = String(game.app_id).includes(q);
    if (!matchName && !matchId) return false;
  }
  return true;
}

function openGamesCloudTab() {
  activeGameFilter = "cloud";
  const chips = document.querySelectorAll(".filter-chip[data-filter]");
  chips.forEach((chip) => {
    chip.classList.toggle("active", chip.getAttribute("data-filter") === "cloud");
  });
  navigateToPage("games");
  updateGamesCounts();
  renderCloudAccountFilterSelect();
  renderGamesCloudBanner();
  renderGamesCatalog();
}
window.openGamesCloudTab = openGamesCloudTab;

function formatUnixTimestampShort(ts) {
  if (!ts || Number(ts) <= 0) return "";
  try {
    return new Date(Number(ts) * 1000).toLocaleString(undefined, {
      dateStyle: "short",
      timeStyle: "short",
    });
  } catch (_) {
    return "";
  }
}

function formatUnixTimestampMedium(ts) {
  if (!ts || Number(ts) <= 0) return "";
  try {
    return new Date(Number(ts) * 1000).toLocaleString(undefined, {
      dateStyle: "medium",
      timeStyle: "short",
    });
  } catch (_) {
    return "";
  }
}

function getCloudDiscoveryState() {
  return {
    ...cloudDiscoveryState,
    accountsFound: Array.isArray(cloudDiscoveryState.accountsFound)
      ? [...cloudDiscoveryState.accountsFound]
      : [],
    games: Array.isArray(cloudDiscoveryState.games) ? [...cloudDiscoveryState.games] : [],
  };
}
window.getCloudDiscoveryState = getCloudDiscoveryState;

function renderPostConnectDiscoveryBanners(summary) {
  const targets = [
    document.getElementById("home-gdrive-discovery-banner"),
    document.getElementById("provider-gdrive-discovery-banner"),
  ].filter(Boolean);

  if (targets.length === 0) return;

  if (!summary || summary.status === "idle" || summary.status === "not_connected") {
    for (const el of targets) {
      el.style.display = "none";
      el.innerHTML = "";
    }
    return;
  }

  let variantClass = "info";
  let leftHtml = "";
  let actionHtml = "";

  if (summary.status === "loading") {
    variantClass = "info";
    leftHtml = `
      <span class="fluent-spinner-sm"></span>
      <span>${escapeHtml(t("gdrive.discovering_after_connect"))}</span>
    `;
  } else if (summary.status === "found") {
    variantClass = "safe";
    const text =
      Number(summary.pendingCount) > 0 && Number(summary.savesCount) === 0
        ? t("gdrive.discovered_folders_found", {
            count: summary.gamesCount,
          })
        : t("gdrive.discovered_found", {
            count: summary.gamesCount,
            saves: summary.savesCount,
            size: summary.totalSizeFormatted,
          });
    leftHtml = `
      <span class="callout-icon">☁️</span>
      <span>${escapeHtml(text)}</span>
    `;
    actionHtml = `
      <button type="button" class="btn btn-primary btn-sm" data-cloud-banner-action="open-cloud-tab">
        ${escapeHtml(t("games.btn_open_cloud_tab"))}
      </button>
    `;
  } else if (summary.status === "empty") {
    variantClass = "info";
    leftHtml = `
      <span class="callout-icon">ℹ️</span>
      <span>${escapeHtml(t("gdrive.discovered_empty"))}</span>
    `;
  } else if (summary.status === "auth_expired") {
    variantClass = "warning";
    leftHtml = `
      <span class="callout-icon">⚠️</span>
      <span>${escapeHtml(t("gdrive.discovered_auth_expired"))}</span>
    `;
    actionHtml = `
      <button type="button" class="btn btn-primary btn-sm" data-cloud-banner-action="reconnect">
        ${escapeHtml(t("games.btn_reconnect_gdrive"))}
      </button>
    `;
  } else if (summary.status === "error") {
    variantClass = "warning";
    leftHtml = `
      <span class="callout-icon">⚠️</span>
      <span>${escapeHtml(t("gdrive.discovered_error", { error: summary.error || t("common.unknown_error") }))}</span>
    `;
    actionHtml = `
      <button type="button" class="btn btn-secondary btn-sm" data-cloud-banner-action="retry">
        ${escapeHtml(t("games.btn_retry_cloud"))}
      </button>
    `;
  } else {
    for (const el of targets) {
      el.style.display = "none";
      el.innerHTML = "";
    }
    return;
  }

  for (const el of targets) {
    el.className = `dialog-callout ${variantClass} gdrive-discovery-banner`;
    el.style.display = "flex";
    el.innerHTML = `
      <div class="gdrive-discovery-banner-left">${leftHtml}</div>
      ${actionHtml ? `<div class="games-cloud-banner-actions">${actionHtml}</div>` : ""}
    `;
    const btnOpen = el.querySelector('[data-cloud-banner-action="open-cloud-tab"]');
    if (btnOpen) btnOpen.onclick = () => openGamesCloudTab();
    const btnRetry = el.querySelector('[data-cloud-banner-action="retry"]');
    if (btnRetry) btnRetry.onclick = () => discoverCloudGamesAfterConnect({ force: true, silent: false });
    const btnReconnect = el.querySelector('[data-cloud-banner-action="reconnect"]');
    if (btnReconnect) {
      btnReconnect.onclick = async () => {
        showToast(t("toast.gdrive_opening_browser"));
        await connectGDriveAndDiscover({ silent: false });
      };
    }
  }
}

function renderGamesCloudBanner() {
  const banner = document.getElementById("games-cloud-status-banner");
  if (!banner) return;

  if (activeGameFilter !== "cloud") {
    banner.style.display = "none";
    banner.innerHTML = "";
    updateCloudRateLimitActionControls();
    return;
  }

  const bindBannerActions = () => {
    const btnConnect = banner.querySelector('[data-games-cloud-action="connect"]');
    if (btnConnect) {
      btnConnect.onclick = async () => {
        showToast(t("toast.gdrive_opening_browser"));
        await connectGDriveAndDiscover({ silent: false });
      };
    }
    const btnRetry = banner.querySelector('[data-games-cloud-action="retry"]');
    if (btnRetry) {
      btnRetry.onclick = () => {
        if (isCloudRateLimitActive()) return;
        discoverCloudGamesAfterConnect({ force: true, silent: true });
      };
    }
    updateCloudRateLimitActionControls();
  };

  if (!appConfig.gdrive_connected || cloudDiscoveryState.status === "not_connected") {
    banner.className = "games-cloud-banner is-info";
    banner.style.display = "flex";
    banner.innerHTML = `
      <div class="games-cloud-banner-left">
        <span style="font-size: 18px;">☁️</span>
        <div class="games-cloud-banner-texts">
          <span class="games-cloud-banner-title">${escapeHtml(t("games.cloud_disconnected_title"))}</span>
          <span class="games-cloud-banner-desc">${escapeHtml(t("games.cloud_disconnected_desc"))}</span>
        </div>
      </div>
      <div class="games-cloud-banner-actions">
        <button type="button" class="btn btn-primary btn-sm" data-games-cloud-action="connect">
          ${escapeHtml(t("games.btn_connect_gdrive"))}
        </button>
      </div>
    `;
    bindBannerActions();
    return;
  }

  if (isCloudRateLimitActive()) {
    const snap = getCloudRateLimitSnapshot();
    const hasCached = hasCachedCloudGamesForBanner();
    const activeLocale =
      window.ChronoI18n && typeof window.ChronoI18n.getLocale === "function"
        ? window.ChronoI18n.getLocale()
        : "en-US";
    const model = cloudRateLimitCtrl
      ? cloudRateLimitCtrl.buildBannerModel({
          snapshot: snap,
          t,
          locale: activeLocale,
          hasCachedCloudGames: hasCached,
          gdriveConnected: appConfig.gdrive_connected,
        })
      : {
          visible: true,
          title: t("games.cloud_rate_limit_title"),
          description: t("games.cloud_rate_limit_wait", {
            seconds: Math.max(1, snap.remainingSecs || 1),
          }),
          pendingText:
            snap.pendingCount > 0
              ? t("games.cloud_rate_limit_pending_suffix", { count: snap.pendingCount })
              : "",
          emptyHint: !hasCached ? t("games.cloud_rate_limit_empty_hint") : "",
        };

    const pendingHtml = model.pendingText
      ? `<span class="games-cloud-banner-pending-pill">${escapeHtml(model.pendingText)}</span>`
      : "";
    const emptyHintHtml = model.emptyHint
      ? `<span class="games-cloud-banner-empty-hint">${escapeHtml(model.emptyHint)}</span>`
      : "";
    const metaHtml =
      pendingHtml || emptyHintHtml
        ? `<div class="games-cloud-banner-meta">${pendingHtml}${emptyHintHtml}</div>`
        : "";

    banner.className = "games-cloud-banner is-rate-limited";
    banner.style.display = "flex";
    banner.innerHTML = `
      <div class="games-cloud-banner-left">
        <span class="fluent-spinner-sm"></span>
        <div class="games-cloud-banner-texts">
          <span class="games-cloud-banner-title">${escapeHtml(model.title)}</span>
          <span class="games-cloud-banner-desc">${escapeHtml(model.description)}</span>
          ${metaHtml}
        </div>
      </div>
    `;
    updateCloudRateLimitActionControls();
    return;
  }

  if (isCloudDiscoveryInFlight || cloudDiscoveryState.status === "loading") {
    banner.className = "games-cloud-banner is-info";
    banner.style.display = "flex";
    banner.innerHTML = `
      <div class="games-cloud-banner-left">
        <span class="fluent-spinner-sm"></span>
        <div class="games-cloud-banner-texts">
          <span class="games-cloud-banner-title">${escapeHtml(t("games.cloud_discovering_folders"))}</span>
        </div>
      </div>
    `;
    return;
  }

  if (cloudDiscoveryState.status === "auth_expired") {
    banner.className = "games-cloud-banner is-warning";
    banner.style.display = "flex";
    banner.innerHTML = `
      <div class="games-cloud-banner-left">
        <span style="font-size: 18px;">🔑</span>
        <div class="games-cloud-banner-texts">
          <span class="games-cloud-banner-title">${escapeHtml(t("games.cloud_auth_expired_title"))}</span>
          <span class="games-cloud-banner-desc">${escapeHtml(t("games.cloud_auth_expired_desc"))}</span>
        </div>
      </div>
      <div class="games-cloud-banner-actions">
        <button type="button" class="btn btn-primary btn-sm" data-games-cloud-action="connect">
          ${escapeHtml(t("games.btn_reconnect_gdrive"))}
        </button>
      </div>
    `;
    bindBannerActions();
    return;
  }

  if (cloudDiscoveryState.status === "error") {
    banner.className = "games-cloud-banner is-error";
    banner.style.display = "flex";
    banner.innerHTML = `
      <div class="games-cloud-banner-left">
        <span style="font-size: 18px;">⚠️</span>
        <div class="games-cloud-banner-texts">
          <span class="games-cloud-banner-title">${escapeHtml(t("games.cloud_error_title"))}</span>
          <span class="games-cloud-banner-desc">${escapeHtml(t("games.cloud_error_desc", { error: cloudDiscoveryState.error || t("common.unknown_error") }))}</span>
        </div>
      </div>
      <div class="games-cloud-banner-actions">
        <button type="button" class="btn btn-secondary btn-sm" data-games-cloud-action="retry">
          ${escapeHtml(t("games.btn_retry_cloud"))}
        </button>
      </div>
    `;
    bindBannerActions();
    return;
  }

  if (
    cloudDiscoveryState.status === "found" &&
    cloudDiscoveryState.accountMode === "all_accounts_fallback" &&
    cloudDiscoveryState.multipleAccounts &&
    selectedCloudAccountFilter === "all"
  ) {
    banner.className = "games-cloud-banner is-info";
    banner.style.display = "flex";
    banner.innerHTML = `
      <div class="games-cloud-banner-left">
        <span style="font-size: 16px;">👥</span>
        <div class="games-cloud-banner-texts">
          <span class="games-cloud-banner-desc">${escapeHtml(t("games.cloud_fallback_accounts_hint", { count: cloudDiscoveryState.accountsFound.length }))}</span>
        </div>
      </div>
    `;
    return;
  }

  banner.style.display = "none";
  banner.innerHTML = "";
}

function clearCloudGamesFromCatalog({ keepStatus = "not_connected" } = {}) {
  cloudDiscoveryGenId += 1;
  isCloudDiscoveryInFlight = false;
  activeCloudDiscoveryPromise = null;
  activeCloudDiscoveryContextKey = "";
  cloudCatalogHydrated = false;
  selectedCloudAccountFilter = "all";
  cloudAccountFilterUserSelected = false;
  invalidateCloudDiscoveryCache();
  cloudDiscoveryState = {
    status: keepStatus,
    gamesCount: 0,
    readyCount: 0,
    pendingCount: 0,
    savesCount: 0,
    totalBytes: 0,
    totalSizeFormatted: "0 B",
    accountMode: "none",
    activeLocalAccount: activeLocalSteamAccount,
    accountsFound: [],
    multipleAccounts: false,
    fromCache: false,
    rateLimited: false,
    games: [],
    message: "",
    error: null,
  };

  const res = gameCatalogStore.clearCloudSource();
  gamesCatalog = gameCatalogStore.getAllGames();
  renderCloudAccountFilterSelect();
  reconcileGamesCatalogAfterUpsert(res);
  renderPostConnectDiscoveryBanners(cloudDiscoveryState);
  updateGamesRefreshIndicator();

  if (isGameDetailModalOpen() && selectedGame) {
    const refreshed = gameCatalogStore.getGame(selectedGame.catalog_key || selectedGame.app_id);
    if (refreshed) {
      refreshOpenGameDetailModal(refreshed);
    } else {
      const modal = document.getElementById("modal-game-detail");
      if (modal) modal.style.display = "none";
      selectedGame = null;
    }
  }

  return res;
}
window.clearCloudGamesFromCatalog = clearCloudGamesFromCatalog;

function mapCloudFolderDtosToCatalogItems(rawGames) {
  return rawGames.map((g) => ({
    account_id: g.account_id,
    app_id: g.app_id,
    folder_id: g.folder_id || "",
    details_state: g.details_state || "ready",
    name: g.name,
    name_resolved: Boolean(g.name_resolved),
    origin: "cloud",
    origin_label: t("games.origin_cloud"),
    file_count: Number(g.file_count) || 0,
    total_bytes: Number(g.total_bytes) || 0,
    total_size_formatted: g.total_size_formatted || formatBytes(Number(g.total_bytes) || 0),
    last_sync_ts: g.last_sync_ts != null ? Number(g.last_sync_ts) : null,
    change_number: Number(g.change_number) || 0,
    in_cloud: true,
    saves_loaded: true,
    cover_url: g.cover_url,
    hero_url: g.hero_url,
    header_url: g.header_url,
    sources: ["gdrive_cloud"],
  }));
}

function recomputeCloudDiscoveryTotalsFromStore() {
  const all = gameCatalogStore.getAllGames();
  let gamesCount = 0;
  let readyCount = 0;
  let pendingCount = 0;
  let savesCount = 0;
  let totalBytes = 0;
  for (const g of all) {
    if (!(g.sources && g.sources.has("gdrive_cloud"))) continue;
    gamesCount += 1;
    if (g.cloud_details_state === "ready" || g.cloud_has_cached_details) {
      readyCount += 1;
      savesCount += Number(g.cloud_file_count) || 0;
      totalBytes += Number(g.cloud_total_bytes) || 0;
    } else if (g.cloud_details_state === "pending" || g.cloud_details_state === "loading") {
      pendingCount += 1;
    }
  }
  cloudDiscoveryState = {
    ...cloudDiscoveryState,
    gamesCount,
    readyCount,
    pendingCount,
    savesCount,
    totalBytes,
    totalSizeFormatted: formatBytes(totalBytes),
  };
}

function renderModalCloudInspectErrorState(game, errText, { isRateLimited = false, isAuthExpired = false } = {}) {
  const statusEl = document.getElementById("detail-saves-status");
  const listWrap = document.getElementById("detail-saves-list-wrap");
  if (listWrap) listWrap.style.display = "none";
  if (!statusEl) return;

  const effectiveRateLimited = Boolean(isRateLimited || isRateLimitedCloudErrorText(errText));
  statusEl.className = effectiveRateLimited
    ? "detail-saves-status is-error is-rate-limited"
    : "detail-saves-status is-error";
  statusEl.style.display = "flex";

  if (isAuthExpired) {
    statusEl.innerHTML = `
      <div class="detail-saves-status-left">
        <span>🔑</span>
        <span>${escapeHtml(t("games.cloud_auth_expired_desc"))}</span>
      </div>
      <button type="button" class="btn btn-primary btn-sm" data-detail-saves-action="reconnect">
        ${escapeHtml(t("games.btn_reconnect_gdrive"))}
      </button>
    `;
    const btnRec = statusEl.querySelector('[data-detail-saves-action="reconnect"]');
    if (btnRec) {
      btnRec.onclick = async () => {
        showToast(t("toast.gdrive_opening_browser"));
        await connectGDriveAndDiscover({ silent: false });
      };
    }
    return;
  }

  const msg = effectiveRateLimited
    ? t("games.detail_saves_rate_limited")
    : `${t("games.detail_saves_error_title")}${errText ? ` (${errText})` : ""}`;

  statusEl.innerHTML = `
    <div class="detail-saves-status-left">
      <span>⚠️</span>
      <span>${escapeHtml(msg)}</span>
    </div>
    <button type="button" class="btn btn-secondary btn-sm" data-detail-saves-action="retry">
      ${escapeHtml(t("games.btn_retry_item"))}
    </button>
  `;
  const btnRetry = statusEl.querySelector('[data-detail-saves-action="retry"]');
  if (btnRetry) {
    btnRetry.onclick = () => {
      if (isCloudRateLimitActive()) {
        updateCloudRateLimitActionControls();
        return;
      }
      retryCloudGameItem(game.catalog_key);
    };
  }
  updateCloudRateLimitActionControls();
}

async function pumpCloudInspectQueue(genId) {
  if (isCloudInspectWorkerRunning) return;
  if (genId !== cloudInspectGenId) return;
  if (cloudRateLimitUntilMs > Date.now()) return;

  isCloudInspectWorkerRunning = true;
  updateGamesRefreshIndicator();

  try {
    while (genId === cloudInspectGenId) {
      if (cloudRateLimitUntilMs > Date.now()) {
        break;
      }

      const catalogKey = gameCatalogStore.dequeueNextCloudInspect({
        activeFilter: activeGameFilter,
        priorityKey: isGameDetailModalOpen() ? selectedGame?.catalog_key : null,
        cloudAccountFilter: selectedCloudAccountFilter,
      });

      if (!catalogKey) {
        break;
      }

      const game = gameCatalogStore.getGame(catalogKey);
      if (!game) {
        gameCatalogStore.markCloudInspectInFlight(catalogKey, false);
        continue;
      }

      const effAcct = game.cloud_account_id || game.account_id || 0;
      const shouldForceItem = isForceCloudInspectCycle || forcedCloudInspectKeys.has(catalogKey);
      forcedCloudInspectKeys.delete(catalogKey);

      gameCatalogStore.patchCloudGameDetails(catalogKey, effAcct, { status: "loading" });
      patchGameDomInPlace(game);
      if (isGameDetailModalOpen() && selectedGame?.catalog_key === catalogKey) {
        refreshOpenGameDetailModal(game);
      }
      updateGamesRefreshIndicator();

      const { steamDir, vaultDir } = getEffectiveSteamAndVaultDirs();
      let res = null;
      let thrownErr = null;
      try {
        res = await invokeBackend("inspect_cloud_game_item", {
          appId: game.app_id,
          accountId: effAcct,
          folderId: game.cloud_folder_id || null,
          steamDir,
          vaultDir,
          forceRefresh: Boolean(shouldForceItem),
        });
      } catch (err) {
        thrownErr = String(err || t("common.unknown_error"));
      }

      if (genId !== cloudInspectGenId) {
        break;
      }

      const status = res?.status || "error";

      if (status === "ready") {
        cloudRateLimitStreak = 0;
        cloudInspectRetryCounts.delete(catalogKey);
        const patched = gameCatalogStore.patchCloudGameDetails(catalogKey, effAcct, res);
        gameCatalogStore.markCloudInspectInFlight(catalogKey, false);
        gamesCatalog = gameCatalogStore.getAllGames();
        recomputeCloudDiscoveryTotalsFromStore();

        const updatedGame = patched.game || gameCatalogStore.getGame(catalogKey);
        if (updatedGame) {
          patchGameDomInPlace(updatedGame);
          if (isGameDetailModalOpen() && selectedGame?.catalog_key === catalogKey) {
            refreshOpenGameDetailModal(updatedGame);
            loadGameSaveDetailsInModal(updatedGame, { forceRefresh: false });
          }
        }
      } else if (status === "no_cloud_backup") {
        cloudRateLimitStreak = 0;
        cloudInspectRetryCounts.delete(catalogKey);
        const patched = gameCatalogStore.patchCloudGameDetails(catalogKey, effAcct, {
          status: "ready",
          file_count: 0,
          total_bytes: 0,
          total_size_formatted: "0 B",
          last_sync_ts: null,
          change_number: 0,
        });
        gameCatalogStore.markCloudInspectInFlight(catalogKey, false);
        gamesCatalog = gameCatalogStore.getAllGames();
        recomputeCloudDiscoveryTotalsFromStore();

        const updatedGame = patched.game || gameCatalogStore.getGame(catalogKey);
        if (updatedGame) {
          patchGameDomInPlace(updatedGame);
          if (isGameDetailModalOpen() && selectedGame?.catalog_key === catalogKey) {
            refreshOpenGameDetailModal(updatedGame);
            loadGameSaveDetailsInModal(updatedGame, { forceRefresh: false });
          }
        }
      } else if (status === "auth_expired") {
        gameCatalogStore.markCloudInspectInFlight(catalogKey, false);
        gameCatalogStore.clearCloudInspectQueue();
        cloudDiscoveryState = {
          ...cloudDiscoveryState,
          status: "auth_expired",
          error: "auth_expired",
        };
        renderGamesCloudBanner();
        if (isGameDetailModalOpen() && selectedGame?.catalog_key === catalogKey) {
          renderModalCloudInspectErrorState(game, "auth_expired", { isAuthExpired: true });
        }
        break;
      } else {
        const isRateLimited = Boolean(res?.rate_limited);
        const errDetail = thrownErr || res?.error || t("common.unknown_error");

        if (isRateLimited) {
          const retries = (cloudInspectRetryCounts.get(catalogKey) || 0) + 1;
          cloudInspectRetryCounts.set(catalogKey, retries);
          if (retries <= MAX_CLOUD_INSPECT_RETRIES) {
            gameCatalogStore.markCloudInspectInFlight(catalogKey, false);
            gameCatalogStore.patchCloudGameDetails(catalogKey, effAcct, { status: "pending" });
            if (shouldForceItem) {
              forcedCloudInspectKeys.add(catalogKey);
            }
            gameCatalogStore.enqueueCloudInspect([catalogKey], { priority: "high" });
            const requeuedGame = gameCatalogStore.getGame(catalogKey);
            if (requeuedGame) {
              patchGameDomInPlace(requeuedGame);
              if (isGameDetailModalOpen() && selectedGame?.catalog_key === catalogKey) {
                renderModalCloudInspectErrorState(requeuedGame, errDetail, { isRateLimited: true });
              }
            }
            scheduleCloudRateLimitCooldown(res?.retry_after_ms, () => {
              pumpCloudInspectQueue(genId);
            });
            break;
          }
        }

        const patched = gameCatalogStore.patchCloudGameDetails(catalogKey, effAcct, {
          status: "error",
          error: errDetail,
        });
        gameCatalogStore.markCloudInspectInFlight(catalogKey, false);
        gamesCatalog = gameCatalogStore.getAllGames();
        recomputeCloudDiscoveryTotalsFromStore();

        const updatedErrGame = patched.game || gameCatalogStore.getGame(catalogKey);
        if (updatedErrGame) {
          patchGameDomInPlace(updatedErrGame);
          if (isGameDetailModalOpen() && selectedGame?.catalog_key === catalogKey) {
            refreshOpenGameDetailModal(updatedErrGame);
            renderModalCloudInspectErrorState(updatedErrGame, errDetail, {
              isRateLimited,
            });
          }
        }
      }

      updateGamesRefreshIndicator();
      renderGamesCloudBanner();

      const remaining = gameCatalogStore.getCloudInspectProgress();
      if (
        remaining.pending > 0 &&
        genId === cloudInspectGenId &&
        cloudRateLimitUntilMs <= Date.now()
      ) {
        await new Promise((resolve) => setTimeout(resolve, CLOUD_INSPECT_PACING_MS));
      }
    }
  } finally {
    isCloudInspectWorkerRunning = false;
    updateGamesRefreshIndicator();
    renderGamesCloudBanner();
  }
}

function prioritizeCloudGameInspection(catalogKey) {
  if (!catalogKey) return;
  const game = gameCatalogStore.getGame(catalogKey);
  if (!game || !(game.sources && game.sources.has("gdrive_cloud"))) return;
  if (game.cloud_details_state !== "pending" && game.cloud_details_state !== "error") return;
  gameCatalogStore.enqueueCloudInspect([game.catalog_key], { priority: "high" });
  updateGamesRefreshIndicator();
  if (!isCloudRateLimitActive()) {
    pumpCloudInspectQueue(cloudInspectGenId);
  }
}
window.prioritizeCloudGameInspection = prioritizeCloudGameInspection;

function retryCloudGameItem(catalogKey) {
  if (!catalogKey) return;
  if (isCloudRateLimitActive()) {
    updateCloudRateLimitActionControls();
    return;
  }
  const game = gameCatalogStore.getGame(catalogKey);
  if (!game) return;
  const key = game.catalog_key;
  const effAcct = game.cloud_account_id || game.account_id || 0;

  clearCloudRateLimitTimers();
  cloudRateLimitUntilMs = 0;
  cloudRateLimitStreak = 0;
  cloudInspectRetryCounts.delete(key);
  forcedCloudInspectKeys.add(key);

  gameCatalogStore.patchCloudGameDetails(key, effAcct, { status: "pending" });
  patchGameDomInPlace(game);

  if (isGameDetailModalOpen() && selectedGame?.catalog_key === key) {
    refreshOpenGameDetailModal(game);
    const statusEl = document.getElementById("detail-saves-status");
    const listWrap = document.getElementById("detail-saves-list-wrap");
    if (listWrap) listWrap.style.display = "none";
    if (statusEl) {
      statusEl.className = "detail-saves-status is-loading";
      statusEl.style.display = "flex";
      statusEl.innerHTML = `<span class="fluent-spinner-sm"></span> <span>${escapeHtml(t("games.cloud_details_pending"))}</span>`;
    }
  }

  gameCatalogStore.enqueueCloudInspect([key], { priority: "high" });
  updateGamesRefreshIndicator();
  renderGamesCloudBanner();
  pumpCloudInspectQueue(cloudInspectGenId);
}
window.retryCloudGameItem = retryCloudGameItem;

async function loadCloudCatalogFromCache({ silent = true } = {}) {
  const { steamDir, vaultDir } = getEffectiveSteamAndVaultDirs();
  try {
    const res = await invokeBackend("load_cached_cloud_catalog", {
      steamDir,
      vaultDir,
      accountId: null,
    });

    if (!res || res.status === "not_connected") {
      cloudCatalogHydrated = false;
      return { hit: false, status: "not_connected" };
    }

    if (res.status !== "cached") {
      return { hit: false, status: "miss" };
    }

    const rawGames = Array.isArray(res.games) ? res.games : [];
    const activeLocalFromRes = Number(res.active_local_account) || activeLocalSteamAccount || 0;
    const summary = {
      status: rawGames.length > 0 ? "found" : "empty",
      gamesCount: Number(res.games_count) || rawGames.length,
      readyCount: Number(res.ready_count) || 0,
      pendingCount: Number(res.pending_count) || 0,
      savesCount: Number(res.saves_count) || 0,
      totalBytes: Number(res.total_bytes) || 0,
      totalSizeFormatted: res.total_size_formatted || formatBytes(Number(res.total_bytes) || 0),
      accountMode: res.account_mode || "none",
      activeLocalAccount: activeLocalFromRes,
      accountsFound: Array.isArray(res.accounts_found) ? res.accounts_found : [],
      multipleAccounts: Boolean(res.multiple_accounts),
      fromCache: true,
      rateLimited: false,
      games: rawGames,
      message: res.message || "",
      error: null,
    };

    cloudDiscoveryState = summary;
    cloudCatalogHydrated = true;
    syncCloudAccountFilterDefault(summary.accountsFound, summary.activeLocalAccount);
    renderCloudAccountFilterSelect();

    const cloudItems = mapCloudFolderDtosToCatalogItems(rawGames);
    upsertExternalGamesToCatalog(cloudItems, {
      source: "gdrive_cloud",
      replaceSource: true,
      enrichNew: true,
      multipleAccounts: summary.multipleAccounts,
    });

    const pendingKeys = gameCatalogStore.getPendingCloudInspectKeys({
      cloudAccountFilter: selectedCloudAccountFilter,
    });
    if (pendingKeys.length > 0) {
      isForceCloudInspectCycle = false;
      gameCatalogStore.enqueueCloudInspect(pendingKeys, { priority: "normal" });
      if (isGameDetailModalOpen() && selectedGame && pendingKeys.includes(selectedGame.catalog_key)) {
        gameCatalogStore.enqueueCloudInspect([selectedGame.catalog_key], { priority: "high" });
      }
      pumpCloudInspectQueue(cloudInspectGenId);
    }

    const cloudAppIds = cloudItems.map((item) => item.app_id);
    if (cloudAppIds.length > 0) {
      resolveSteamMediaForCatalog({ appIds: cloudAppIds, forceRefresh: false }).catch((err) => {
        console.debug("[ChronoKeep Media] cloud cache media resolve error:", err);
      });
    }

    if (!silent) {
      renderPostConnectDiscoveryBanners(summary);
    }
    updateGamesRefreshIndicator();
    renderGamesCloudBanner();

    return { hit: true, status: summary.status, summary };
  } catch (err) {
    console.debug("[ChronoKeep Cloud] load_cached_cloud_catalog error:", err);
    return { hit: false, status: "miss" };
  }
}
window.loadCloudCatalogFromCache = loadCloudCatalogFromCache;

async function discoverCloudGamesAfterConnect({
  force = false,
  silent = false,
  accountId = null,
  onProgress = null,
} = {}) {
  const { steamDir, vaultDir } = getEffectiveSteamAndVaultDirs();
  const contextKey = `${steamDir || ""}|${vaultDir || ""}|${accountId != null ? Number(accountId) : ""}`;

  // Coalesce concurrent Phase 1 calls (including repeated Refresh clicks while Phase 1 is active)
  if (
    isCloudDiscoveryInFlight &&
    activeCloudDiscoveryPromise &&
    activeCloudDiscoveryContextKey === contextKey
  ) {
    if (typeof onProgress === "function") {
      try {
        onProgress({ status: "loading" });
      } catch (_) {}
    }
    renderGamesCloudBanner();
    if (!silent) {
      renderPostConnectDiscoveryBanners(cloudDiscoveryState);
    }
    const shared = await activeCloudDiscoveryPromise;
    if (!silent && shared && shared.status !== "stale") {
      renderPostConnectDiscoveryBanners(shared);
    }
    if (typeof onProgress === "function") {
      try {
        onProgress(shared);
      } catch (_) {}
    }
    return shared;
  }

  if (isCloudRateLimitActive()) {
    const pausedSummary = {
      ...getCloudDiscoveryState(),
      rateLimited: true,
    };
    renderGamesCloudBanner();
    updateGamesRefreshIndicator();
    updateCloudRateLimitActionControls();
    return pausedSummary;
  }

  if (force) {
    invalidateCloudDiscoveryCache();
  } else if (
    !isCloudDiscoveryInFlight &&
    cloudDiscoveryLastSuccessAt > 0 &&
    Date.now() - cloudDiscoveryLastSuccessAt < CLOUD_DISCOVERY_TTL_MS &&
    cloudDiscoveryLastContextKey === contextKey &&
    (cloudDiscoveryState.status === "found" || cloudDiscoveryState.status === "empty")
  ) {
    const cachedSummary = getCloudDiscoveryState();
    renderGamesCloudBanner();
    if (!silent) {
      renderPostConnectDiscoveryBanners(cachedSummary);
    }
    if (typeof onProgress === "function") {
      try {
        onProgress(cachedSummary);
      } catch (_) {}
    }
    return cachedSummary;
  }

  const genId = ++cloudDiscoveryGenId;
  isCloudDiscoveryInFlight = true;
  activeCloudDiscoveryContextKey = contextKey;
  cloudDiscoveryState = {
    ...cloudDiscoveryState,
    status: "loading",
    error: null,
  };

  if (typeof onProgress === "function") {
    try {
      onProgress({ status: "loading" });
    } catch (_) {}
  }

  updateGamesRefreshIndicator();
  renderGamesCloudBanner();
  if (!silent) {
    renderPostConnectDiscoveryBanners(cloudDiscoveryState);
  }

  const runPromise = (async () => {
    try {
      const res = await invokeBackend("discover_cloud_game_folders", {
        steamDir,
        vaultDir,
        accountId: accountId != null ? Number(accountId) : null,
        forceRefresh: Boolean(force),
      });

      if (genId !== cloudDiscoveryGenId) {
        return { ...getCloudDiscoveryState(), status: "stale" };
      }

      const rawGames = Array.isArray(res?.games) ? res.games : [];
      const status = res?.status || "error";
      const activeLocalFromRes = Number(res?.active_local_account) || activeLocalSteamAccount || 0;
      const summary = {
        status,
        gamesCount: Number(res?.games_count) || rawGames.length,
        readyCount: Number(res?.ready_count) || 0,
        pendingCount: Number(res?.pending_count) || 0,
        savesCount: Number(res?.saves_count) || 0,
        totalBytes: Number(res?.total_bytes) || 0,
        totalSizeFormatted: res?.total_size_formatted || formatBytes(Number(res?.total_bytes) || 0),
        accountMode: res?.account_mode || "none",
        activeLocalAccount: activeLocalFromRes,
        accountsFound: Array.isArray(res?.accounts_found) ? res.accounts_found : [],
        multipleAccounts: Boolean(res?.multiple_accounts),
        fromCache: Boolean(res?.from_cache),
        rateLimited: Boolean(res?.rate_limited),
        games: rawGames,
        message: res?.message || "",
        error: res?.error || null,
      };

      cloudDiscoveryState = summary;

      if (status === "found" || status === "empty") {
        cloudDiscoveryLastSuccessAt = Date.now();
        cloudDiscoveryLastContextKey = contextKey;
        cloudCatalogHydrated = true;
        cloudRateLimitStreak = 0;

        syncCloudAccountFilterDefault(summary.accountsFound, summary.activeLocalAccount);
        renderCloudAccountFilterSelect();

        const cloudItems = mapCloudFolderDtosToCatalogItems(rawGames);
        upsertExternalGamesToCatalog(cloudItems, {
          source: "gdrive_cloud",
          replaceSource: true,
          enrichNew: true,
          multipleAccounts: summary.multipleAccounts,
        });

        // Start Phase 2 progressive inspection only for pending games of the selected account
        cloudInspectGenId += 1;
        const inspectGen = cloudInspectGenId;
        gameCatalogStore.clearCloudInspectQueue();
        cloudInspectRetryCounts.clear();
        forcedCloudInspectKeys.clear();
        isForceCloudInspectCycle = Boolean(force);

        const pendingKeys = gameCatalogStore.getPendingCloudInspectKeys({
          cloudAccountFilter: selectedCloudAccountFilter,
        });
        if (pendingKeys.length > 0) {
          gameCatalogStore.enqueueCloudInspect(pendingKeys, { priority: "normal" });
          if (
            isGameDetailModalOpen() &&
            selectedGame &&
            pendingKeys.includes(selectedGame.catalog_key)
          ) {
            gameCatalogStore.enqueueCloudInspect([selectedGame.catalog_key], { priority: "high" });
          }
          pumpCloudInspectQueue(inspectGen);
        }

        const cloudAppIds = cloudItems.map((item) => item.app_id);
        if (cloudAppIds.length > 0) {
          resolveSteamMediaForCatalog({ appIds: cloudAppIds, forceRefresh: false }).catch((err) => {
            console.debug("[ChronoKeep Media] cloud discovery media resolve error:", err);
          });
        }
      } else if (status === "not_connected") {
        clearCloudGamesFromCatalog({ keepStatus: "not_connected" });
      } else if (status === "auth_expired" || status === "error") {
        cloudDiscoveryLastSuccessAt = 0;
        cloudDiscoveryLastContextKey = "";
        console.warn("[ChronoKeep Cloud] discovery failed:", {
          status: summary.status,
          error: summary.error,
          accountMode: summary.accountMode,
        });
        if (status === "error" && res?.rate_limited) {
          scheduleCloudRateLimitCooldown(res.retry_after_ms);
        }
        // Preserve already cached/visible games while reporting cloud error/auth state
        renderGamesCloudBanner();
      }

      if (!silent) {
        renderPostConnectDiscoveryBanners(summary);
      }

      if (typeof onProgress === "function") {
        try {
          onProgress(summary);
        } catch (_) {}
      }

      return summary;
    } catch (err) {
      if (genId !== cloudDiscoveryGenId) {
        return { ...getCloudDiscoveryState(), status: "stale" };
      }
      const errText = String(err || t("common.unknown_error"));
      const summary = {
        status: "error",
        gamesCount: 0,
        readyCount: 0,
        pendingCount: 0,
        savesCount: 0,
        totalBytes: 0,
        totalSizeFormatted: "0 B",
        accountMode: "none",
        accountsFound: [],
        multipleAccounts: false,
        fromCache: false,
        rateLimited: false,
        games: [],
        message: t("gdrive.discovered_error", { error: errText }),
        error: errText,
      };
      cloudDiscoveryLastSuccessAt = 0;
      cloudDiscoveryLastContextKey = "";
      cloudDiscoveryState = summary;
      console.warn("[ChronoKeep Cloud] discovery failed:", {
        status: summary.status,
        error: summary.error,
        accountMode: summary.accountMode,
      });
      renderGamesCloudBanner();
      if (!silent) {
        renderPostConnectDiscoveryBanners(summary);
      }
      if (typeof onProgress === "function") {
        try {
          onProgress(summary);
        } catch (_) {}
      }
      return summary;
    } finally {
      if (genId === cloudDiscoveryGenId) {
        isCloudDiscoveryInFlight = false;
        activeCloudDiscoveryPromise = null;
        activeCloudDiscoveryContextKey = "";
        updateGamesRefreshIndicator();
        renderGamesCloudBanner();
      }
    }
  })();

  activeCloudDiscoveryPromise = runPromise;
  return runPromise;
}
window.discoverCloudGamesAfterConnect = discoverCloudGamesAfterConnect;

async function connectGDriveAndDiscover({ silent = false, onStateChange = null } = {}) {
  const notify = (payload) => {
    if (typeof onStateChange === "function") {
      try {
        onStateChange(payload);
      } catch (_) {}
    }
  };

  if (isGDriveConnectInFlight && activeGDriveConnectPromise) {
    notify({ phase: "connecting" });
    return activeGDriveConnectPromise;
  }

  isGDriveConnectInFlight = true;
  invalidateCloudDiscoveryCache();
  notify({ phase: "connecting" });

  const run = (async () => {
    try {
      const res = await invokeBackend("start_google_login", { steamDir: appConfig.steam_dir });
      if (!res || !res.success) {
        const msg = (res && res.message) || t("toast.gdrive_auth_failed");
        notify({ phase: "auth_failed", error: msg });
        return {
          connected: false,
          status: "auth_failed",
          gamesCount: 0,
          savesCount: 0,
          totalBytes: 0,
          totalSizeFormatted: "0 B",
          accountMode: "none",
          accountsFound: [],
          multipleAccounts: false,
          games: [],
          message: msg,
          error: msg,
        };
      }

      updateGDriveStatusUI(true);
      notify({ phase: "discovering" });

      const result = await discoverCloudGamesAfterConnect({ force: true, silent });
      notify({ phase: "done", result });
      return { connected: true, ...result };
    } catch (err) {
      const errStr = String(err || t("toast.gdrive_auth_failed"));
      notify({ phase: "auth_failed", error: errStr });
      return {
        connected: false,
        status: "auth_failed",
        gamesCount: 0,
        savesCount: 0,
        totalBytes: 0,
        totalSizeFormatted: "0 B",
        accountMode: "none",
        accountsFound: [],
        multipleAccounts: false,
        games: [],
        message: errStr,
        error: errStr,
      };
    } finally {
      isGDriveConnectInFlight = false;
      activeGDriveConnectPromise = null;
    }
  })();

  activeGDriveConnectPromise = run;
  return run;
}
window.connectGDriveAndDiscover = connectGDriveAndDiscover;

async function resolveSteamMediaForCatalog({ appIds = null, forceRefresh = false } = {}) {
  const idSet = new Set();
  if (Array.isArray(appIds)) {
    for (const raw of appIds) {
      const id = Number(raw);
      if (Number.isFinite(id) && id > 0 && !(typeof isSystemAppId === "function" && isSystemAppId(id))) {
        idSet.add(id);
      }
    }
  } else {
    const all = gameCatalogStore.getAllGames();
    for (const g of all) {
      if (!g || !g.app_id) continue;
      if (typeof isSystemAppId === "function" && isSystemAppId(g.app_id)) continue;
      if (!isGameEligibleForEnrichment(g)) continue;
      if (forceRefresh) {
        idSet.add(g.app_id);
      } else {
        const hasResolvedArt =
          typeof g.cover_url === "string" &&
          (g.cover_url.startsWith("data:image/") || g.cover_url.includes("store_item_assets"));
        if (!hasResolvedArt || !g.name_resolved) {
          idSet.add(g.app_id);
        }
      }
    }
  }

  const targetIds = Array.from(idSet);
  if (targetIds.length === 0) return {};

  try {
    const resolvedMap = await invokeBackend("resolve_steam_media_batch", {
      appIds: targetIds,
      forceRefresh: Boolean(forceRefresh),
    });
    if (!resolvedMap || typeof resolvedMap !== "object") {
      return {};
    }

    for (const [rawId, entry] of Object.entries(resolvedMap)) {
      const id = Number(rawId);
      if (!Number.isFinite(id) || id <= 0 || !entry || typeof entry !== "object") continue;
      const patched = gameCatalogStore.patchGameMedia(id, entry);
      if (patched && Array.isArray(patched.games) && patched.games.length > 0) {
        for (const g of patched.games) {
          patchGameDomInPlace(g);
          if (isGameDetailModalOpen() && selectedGame?.catalog_key === g.catalog_key) {
            refreshOpenGameDetailModal(g);
          }
        }
      }
    }

    gamesCatalog = gameCatalogStore.getAllGames();
    return resolvedMap;
  } catch (err) {
    console.debug("[ChronoKeep Media] resolve_steam_media_batch error:", err);
    return {};
  }
}
window.resolveSteamMediaForCatalog = resolveSteamMediaForCatalog;

async function refreshGamesMetadataOnly() {
  if (isMetadataRefreshInFlight) return;
  isMetadataRefreshInFlight = true;
  updateGamesRefreshIndicator();
  try {
    await loadGamesCatalog({
      force: true,
      silent: gameCatalogStore.getAllGames().length > 0,
      includeCloud: false,
      forceMedia: true,
    });
  } finally {
    isMetadataRefreshInFlight = false;
    updateGamesRefreshIndicator();
  }
}
window.refreshGamesMetadataOnly = refreshGamesMetadataOnly;

async function loadGamesCatalog({ force = false, silent = false, includeCloud = true, forceMedia = false } = {}) {
  const loadingEl = document.getElementById("games-loading-state");
  const emptyEl = document.getElementById("games-empty-state");
  const gridEl = document.getElementById("games-grid");
  const listEl = document.getElementById("games-list-view");

  const genId = gameCatalogStore.beginRefresh();
  currentEnrichGenId = genId;
  isDiscoveryInFlight = true;

  if (!silent && gameCatalogStore.getAllGames().length === 0) {
    if (loadingEl) loadingEl.style.display = "flex";
    if (emptyEl) emptyEl.style.display = "none";
    if (gridEl) gridEl.style.display = "none";
    if (listEl) listEl.style.display = "none";
  }

  updateGamesRefreshIndicator();

  // Trigger cache-first cloud hydration (0 HTTP) or on-demand Phase 1+2 refresh (AC-01, AC-04)
  if (includeCloud) {
    if (appConfig.gdrive_connected) {
      if (isCloudRateLimitActive()) {
        // AC-11: Local tabs continue refreshing local games without hitting Google Drive during pause
        renderGamesCloudBanner();
        updateCloudRateLimitActionControls();
      } else if (force) {
        discoverCloudGamesAfterConnect({ force: true, silent: true }).catch((err) => {
          console.debug("[ChronoKeep Cloud] background force discovery error:", err);
        });
      } else if (!cloudCatalogHydrated) {
        loadCloudCatalogFromCache({ silent: true })
          .then((cacheRes) => {
            if (!cacheRes?.hit && cacheRes?.status !== "not_connected" && !isCloudRateLimitActive()) {
              return discoverCloudGamesAfterConnect({ force: false, silent: true });
            }
          })
          .catch((err) => {
            console.debug("[ChronoKeep Cloud] cache hydration error:", err);
          });
      }
    } else {
      cloudDiscoveryState = {
        ...cloudDiscoveryState,
        status: "not_connected",
        error: null,
      };
      renderGamesCloudBanner();
    }
  }

  try {
    await loadHiddenGames().catch(() => {});

    const { steamDir, vaultDir } = getEffectiveSteamAndVaultDirs();
    const res = await invokeBackend("discover_games_fast", {
      steamDir,
      vaultDir,
    });

    if (!gameCatalogStore.isGenerationCurrent(genId)) {
      return;
    }

    if (Number(res?.account_id) > 0) {
      activeLocalSteamAccount = Number(res.account_id);
      if (cloudDiscoveryState.accountsFound.length > 1 && !cloudAccountFilterUserSelected) {
        syncCloudAccountFilterDefault(cloudDiscoveryState.accountsFound, activeLocalSteamAccount);
        renderCloudAccountFilterSelect();
      }
    }

    const discovered = Array.isArray(res?.games) ? res.games : [];
    gameCatalogStore.upsertGames(discovered, {
      source: "local",
      replaceSource: true,
      generationId: genId,
    });
    gameCatalogStore.markLoadedOnce();
    gamesCatalog = gameCatalogStore.getAllGames();

    if (loadingEl) loadingEl.style.display = "none";
    updateHiddenGamesButtonBadge();
    updateGamesCounts();
    renderCloudAccountFilterSelect();
    renderGamesCloudBanner();
    renderGamesCatalog();

    if (forceMedia) {
      await resolveSteamMediaForCatalog({ forceRefresh: true });
    } else {
      resolveSteamMediaForCatalog({ forceRefresh: false }).catch((err) => {
        console.debug("[ChronoKeep Media] background resolve error:", err);
      });
    }

    const idsToEnrich = gamesCatalog
      .filter((game) => isGameEligibleForEnrichment(game) && (force || !game.saves_loaded || !game.name_resolved))
      .map((game) => game.app_id);

    if (idsToEnrich.length > 0) {
      gameCatalogStore.enqueueEnrichment(idsToEnrich, { priority: "normal" });
    }

    if (isGameDetailModalOpen() && selectedGame) {
      const openGame = gameCatalogStore.getGame(selectedGame.catalog_key || selectedGame.app_id);
      if (openGame) {
        if (force || !openGame.saves_loaded || !openGame.name_resolved || !openGame.hero_loaded) {
          gameCatalogStore.enqueueEnrichment([openGame.app_id], { priority: "high" });
        }
        refreshOpenGameDetailModal(openGame);
      }
    }
  } catch (err) {
    console.error("Failed to discover games catalog:", err);
    if (loadingEl) loadingEl.style.display = "none";
    gamesCatalog = gameCatalogStore.getAllGames();
    updateGamesCounts();
    renderGamesCloudBanner();
    renderGamesCatalog();
  } finally {
    if (gameCatalogStore.isGenerationCurrent(genId)) {
      isDiscoveryInFlight = false;
      updateGamesRefreshIndicator();
      pumpEnrichmentPool(genId);
    }
  }
}
window.loadGamesCatalog = loadGamesCatalog;

function pumpEnrichmentPool(genId) {
  while (
    activeEnrichWorkers < MAX_CONCURRENT_ENRICH &&
    gameCatalogStore.isGenerationCurrent(genId)
  ) {
    const nextAppId = gameCatalogStore.dequeueNextEnrichment({
      activeFilter: activeGameFilter,
      priorityAppId: isGameDetailModalOpen() ? selectedGame?.app_id : null,
    });
    if (nextAppId == null) break;
    inFlightEnrichKeys.add(`${genId}:${nextAppId}`);
    activeEnrichWorkers++;
    enrichSingleGameWorker(nextAppId, genId);
  }

  if (activeEnrichWorkers === 0) {
    updateGamesRefreshIndicator();
  }
}

function prioritizeGameEnrichment(appId, { includeHero = false } = {}) {
  const id = Number(appId);
  const game = gameCatalogStore.getGame(id);
  if (!game) return;
  const genId = gameCatalogStore.getGenerationId();
  currentEnrichGenId = genId;

  const key = `${genId}:${id}`;
  if (inFlightEnrichKeys.has(key)) return;

  inFlightEnrichKeys.add(key);
  gameCatalogStore.markEnrichmentInFlight(id, true);
  activeEnrichWorkers++;
  updateGamesRefreshIndicator();
  enrichSingleGameWorker(id, genId, { forceIncludeHero: includeHero });
}

async function enrichSingleGameWorker(appId, genId, { forceIncludeHero = false } = {}) {
  try {
    if (!gameCatalogStore.isGenerationCurrent(genId)) return;
    const game = gameCatalogStore.getGame(appId);
    if (!game) return;
    if (!forceIncludeHero && !isGameEligibleForEnrichment(game)) return;

    const includeHero = Boolean(
      forceIncludeHero || (isGameDetailModalOpen() && selectedGame?.app_id === appId)
    );
    const { steamDir, vaultDir } = getEffectiveSteamAndVaultDirs();

    let patch;
    try {
      patch = await invokeBackend("enrich_game_item", {
        appId,
        accountId: game.account_id || 0,
        resolveName: !game.name_resolved,
        includeHero,
        steamDir,
        vaultDir,
      });
    } catch (err) {
      console.debug(`[ChronoKeep Enrich] fallback for AppID ${appId}:`, err);
      patch = null;
    }

    if (!patch || typeof patch !== "object") {
      patch = {
        app_id: appId,
        name: null,
        name_resolved: game.name_resolved,
        in_cloud: game.in_cloud,
        cloud_status: game.in_cloud
          ? "synced"
          : (game.file_count > 0 ? "local_only" : "none"),
        last_sync_ts: game.last_sync_ts,
        file_count: game.file_count,
        total_bytes: game.total_bytes,
        total_size_formatted: game.total_size_formatted || "0 B",
        cover_url: null,
        header_url: null,
        hero_url: null,
        saves_loaded: true,
        metadata_fallback: true,
      };
    }

    if (!gameCatalogStore.isGenerationCurrent(genId)) return;

    const result = gameCatalogStore.patchGame(
      appId,
      { ...patch, account_id: game.account_id || 0, _heroRequested: includeHero },
      { generationId: genId, gdriveConnected: Boolean(appConfig.gdrive_connected) }
    );

    if (result.applied && result.game) {
      gamesCatalog = gameCatalogStore.getAllGames();
      if (result.originChanged) {
        updateGamesCounts();
      }

      const updatedEntries = Array.isArray(result.games) && result.games.length > 0
        ? result.games
        : [result.game];

      let needsFullRender = false;
      for (const entry of updatedEntries) {
        if (gamesSearchQuery) {
          const existsInDom = Boolean(
            document.querySelector(`#games-grid .game-card[data-catalog-key="${CSS.escape(entry.catalog_key)}"]`) ||
            document.querySelector(`#games-table-tbody tr.game-list-row[data-catalog-key="${CSS.escape(entry.catalog_key)}"]`)
          );
          const shouldBeVisible = matchesActiveGameFilters(entry);
          if (existsInDom !== shouldBeVisible) {
            needsFullRender = true;
          }
        }
      }

      if (needsFullRender) {
        renderGamesCatalog();
      } else {
        for (const entry of updatedEntries) {
          patchGameDomInPlace(entry);
        }
      }

      if (isGameDetailModalOpen() && selectedGame?.app_id === appId) {
        const matchedSelected = updatedEntries.find((e) => e.catalog_key === selectedGame.catalog_key) || result.game;
        refreshOpenGameDetailModal(matchedSelected);
      }

      if (isAchievementsModalOpen() && currentAchievementsGame?.app_id === appId) {
        currentAchievementsGame = result.game;
        const achNameEl = document.getElementById("modal-ach-game-name");
        if (achNameEl) achNameEl.textContent = result.game.name;
      }
    }
  } finally {
    inFlightEnrichKeys.delete(`${genId}:${appId}`);
    activeEnrichWorkers = Math.max(0, activeEnrichWorkers - 1);
    if (gameCatalogStore.isGenerationCurrent(genId)) {
      gameCatalogStore.markEnrichmentInFlight(appId, false);
      updateGamesRefreshIndicator();
      pumpEnrichmentPool(genId);
    } else if (gameCatalogStore.isGenerationCurrent(currentEnrichGenId)) {
      updateGamesRefreshIndicator();
      pumpEnrichmentPool(currentEnrichGenId);
    }
  }
}

function reconcileGamesCatalogAfterUpsert(res) {
  updateGamesCounts();
  renderGamesCloudBanner();

  const gamesPageActive = Boolean(
    document.getElementById("page-games")?.classList.contains("active")
  );
  if (!gamesPageActive) {
    return;
  }

  const addedKeys = Array.isArray(res?.addedKeys) ? res.addedKeys : [];
  const removedKeys = Array.isArray(res?.removedKeys) ? res.removedKeys : [];
  const updatedKeys = Array.isArray(res?.updatedKeys) ? res.updatedKeys : [];
  const cloudChangedKeys = Array.isArray(res?.cloudChangedKeys) ? res.cloudChangedKeys : [];
  const originChangedKeys = Array.isArray(res?.originChangedKeys) ? res.originChangedKeys : [];

  let membershipChanged = addedKeys.length > 0 || removedKeys.length > 0 || originChangedKeys.length > 0;
  if (!membershipChanged && cloudChangedKeys.length > 0) {
    for (const key of cloudChangedKeys) {
      const entry = gameCatalogStore.getGame(key);
      const existsInDom = Boolean(
        document.querySelector(`#games-grid .game-card[data-catalog-key="${CSS.escape(key)}"]`) ||
        document.querySelector(`#games-table-tbody tr.game-list-row[data-catalog-key="${CSS.escape(key)}"]`)
      );
      const shouldBeVisible = Boolean(entry && matchesActiveGameFilters(entry));
      if (existsInDom !== shouldBeVisible) {
        membershipChanged = true;
        break;
      }
    }
  }

  if (membershipChanged) {
    const viewport = document.querySelector(".content-viewport");
    const savedScroll = viewport ? viewport.scrollTop : 0;
    renderGamesCatalog();
    if (viewport) viewport.scrollTop = savedScroll;
  } else {
    for (const key of updatedKeys) {
      const updated = gameCatalogStore.getGame(key);
      if (!updated) continue;
      patchGameDomInPlace(updated);
      if (isGameDetailModalOpen() && selectedGame?.catalog_key === key) {
        refreshOpenGameDetailModal(updated);
      }
    }
  }
}

function upsertExternalGamesToCatalog(
  items,
  { source = "gdrive_cloud", replaceSource = false, enrichNew = true, multipleAccounts = false } = {}
) {
  const res = gameCatalogStore.upsertGames(items, { source, replaceSource, multipleAccounts });
  gamesCatalog = gameCatalogStore.getAllGames();
  reconcileGamesCatalogAfterUpsert(res);

  if (isGameDetailModalOpen() && selectedGame) {
    const refreshed = gameCatalogStore.getGame(selectedGame.catalog_key || selectedGame.app_id);
    if (refreshed) {
      refreshOpenGameDetailModal(refreshed);
    }
  }

  if (enrichNew) {
    const keysToCheck = [...(res.addedKeys || []), ...(res.updatedKeys || [])];
    const pendingIds = [];
    for (const key of keysToCheck) {
      const g = gameCatalogStore.getGame(key);
      if (g && isGameEligibleForEnrichment(g) && (!g.name_resolved || !g.saves_loaded)) {
        pendingIds.push(g.app_id);
      }
    }
    if (pendingIds.length > 0) {
      requestGamesEnrichment(Array.from(new Set(pendingIds)), { priority: "normal" });
    }
  }

  return res;
}
window.upsertExternalGamesToCatalog = upsertExternalGamesToCatalog;

function requestGamesEnrichment(appIds, { priority = "normal" } = {}) {
  gameCatalogStore.enqueueEnrichment(appIds, { priority });
  const genId = gameCatalogStore.getGenerationId();
  currentEnrichGenId = genId;
  updateGamesRefreshIndicator();
  pumpEnrichmentPool(genId);
}
window.requestGamesEnrichment = requestGamesEnrichment;

function updateGamesCounts() {
  const counts = gameCatalogStore.getCounts({
    cloudAccountFilter: selectedCloudAccountFilter,
    showAllGames,
    ignoredAppIds: getHiddenAppIdsSet(),
  });

  const countToolsEl = document.getElementById("games-count-tools");
  const countOfficialEl = document.getElementById("games-count-official");
  const countCloudEl = document.getElementById("games-count-cloud");
  const countAllEl = document.getElementById("games-count-all");

  if (countToolsEl) countToolsEl.textContent = counts.tools;
  if (countOfficialEl) countOfficialEl.textContent = counts.official;
  if (countCloudEl) countCloudEl.textContent = counts.cloud;
  if (countAllEl) countAllEl.textContent = counts.all;
}

function buildGridOriginBadgeHtml(game) {
  if (game.origin === "cloud" && game.cloud_status === "cloud_only") {
    return "";
  }
  const originClass =
    game.origin === "tools"
      ? "origin-tools"
      : (game.origin === "cloud" ? "origin-cloud" : "origin-official");
  const originText = game.origin === "cloud" ? t("games.origin_cloud") : game.origin_label;
  return `<span class="game-badge ${originClass}">${escapeHtml(originText)}</span>`;
}

function buildGridCloudBadgeHtml(game) {
  if (game.cloud_status === "cloud_only") {
    return `<span class="game-badge cloud-only" title="${escapeHtml(t("games.cloud_only"))}">
      <svg width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5">
        <path d="M18 10h-1.26A8 8 0 1 0 9 20h9a5 5 0 0 0 0-10z"></path>
      </svg> ${escapeHtml(t("games.cloud_only_short"))}
    </span>`;
  }
  if (!game.saves_loaded) {
    return `<span class="game-badge cloud-loading" title="${escapeHtml(t("games.status_loading"))}">
      <span class="fluent-spinner-sm" style="width: 9px; height: 9px; border-width: 1.5px;"></span>
      ${escapeHtml(t("games.status_loading"))}
    </span>`;
  }
  if (game.cloud_status === "synced") {
    return `<span class="game-badge cloud-synced" title="${escapeHtml(t("games.cloud_synced"))}">
      <svg width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5">
        <path d="M18 10h-1.26A8 8 0 1 0 9 20h9a5 5 0 0 0 0-10z"></path>
      </svg> Cloud
    </span>`;
  }
  if (game.cloud_status === "local_only") {
    return `<span class="game-badge cloud-local" title="${escapeHtml(t("games.cloud_local"))}">Local</span>`;
  }
  return "";
}

function buildListCloudBadgeHtml(game) {
  if (game.cloud_status === "cloud_only") {
    return `<span class="status-pill cloud-only" title="${escapeHtml(t("games.cloud_only"))}">
      <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5"><path d="M18 10h-1.26A8 8 0 1 0 9 20h9a5 5 0 0 0 0-10z"></path></svg>
      ${escapeHtml(t("games.cloud_only"))}
    </span>`;
  }
  if (!game.saves_loaded) {
    return `<span class="status-pill loading" title="${escapeHtml(t("games.status_loading"))}">
      <span class="fluent-spinner-sm" style="width: 10px; height: 10px; border-width: 1.5px;"></span>
      ${escapeHtml(t("games.status_loading"))}
    </span>`;
  }
  if (game.cloud_status === "synced") {
    return `<span class="status-pill active" title="${escapeHtml(t("games.cloud_synced"))}">
      <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5"><path d="M18 10h-1.26A8 8 0 1 0 9 20h9a5 5 0 0 0 0-10z"></path></svg>
      ${escapeHtml(t("games.cloud_synced"))}
    </span>`;
  }
  if (game.cloud_status === "local_only") {
    return `<span class="status-pill warning" title="${escapeHtml(t("games.cloud_local"))}">
      ${escapeHtml(t("games.cloud_local"))}
    </span>`;
  }
  return `<span class="status-pill offline">${escapeHtml(t("games.cloud_none"))}</span>`;
}

function buildGridCloudMetaHtml(game) {
  if (!(game.sources && game.sources.has("gdrive_cloud"))) {
    return "";
  }
  const catalogKey = game.catalog_key || String(game.app_id);
  const safeJsKey = catalogKey.replace(/\\/g, "\\\\").replace(/'/g, "\\'");
  const acctHtml =
    selectedCloudAccountFilter === "all" &&
    game.multiple_accounts_entry &&
    (game.cloud_account_id || game.account_id)
      ? `<span class="game-account-pill">${escapeHtml(t("games.account_badge", { account: game.cloud_account_id || game.account_id }))}</span>`
      : "";

  const detailsState = game.cloud_details_state || "ready";

  if ((detailsState === "pending" || detailsState === "loading") && !game.cloud_has_cached_details) {
    return `<div class="game-card-cloud-meta is-pending"><span><span class="fluent-spinner-sm" style="width: 10px; height: 10px; border-width: 1.5px; margin-right: 4px;"></span>${escapeHtml(t("games.cloud_details_pending"))}</span>${acctHtml}</div>`;
  }

  if (detailsState === "error") {
    const errLabel = game.cloud_has_cached_details && (Number(game.cloud_file_count) || 0) > 0
      ? `${t("games.cloud_saves_summary", { count: game.cloud_file_count, size: game.cloud_total_size_formatted || formatBytes(game.cloud_total_bytes || 0) })} • ${t("games.cloud_details_error_short")}`
      : t("games.cloud_details_error_short");
    return `<div class="game-card-cloud-meta is-error"><span>⚠️ ${escapeHtml(errLabel)}</span><button type="button" class="btn-card-retry" onclick="event.stopPropagation(); retryCloudGameItem('${safeJsKey}')">${escapeHtml(t("games.btn_retry_item"))}</button>${acctHtml}</div>`;
  }

  const parts = [];
  if ((Number(game.cloud_file_count) || 0) > 0) {
    const sizeStr = game.cloud_total_size_formatted || formatBytes(game.cloud_total_bytes || 0);
    parts.push(escapeHtml(t("games.cloud_saves_summary", { count: game.cloud_file_count, size: sizeStr })));
  } else {
    parts.push(escapeHtml(t("games.cloud_zero_saves")));
  }
  const syncStr = formatUnixTimestampShort(game.cloud_last_sync_ts || game.last_sync_ts);
  if (syncStr) {
    parts.push(escapeHtml(syncStr));
  }
  return `<div class="game-card-cloud-meta"><span>☁️ ${parts.join(" • ")}</span>${acctHtml}</div>`;
}

function buildListSavesCellHtml(game) {
  const hasCloud = Boolean(game.sources && game.sources.has("gdrive_cloud"));
  if (!game.saves_loaded && !hasCloud) {
    return `<span class="game-skeleton-inline" aria-hidden="true"></span><span class="game-saves-loading-text">${escapeHtml(t("games.saves_loading"))}</span>`;
  }
  if (hasCloud) {
    const detailsState = game.cloud_details_state || "ready";
    const catalogKey = game.catalog_key || String(game.app_id);
    const safeJsKey = catalogKey.replace(/\\/g, "\\\\").replace(/'/g, "\\'");

    if ((detailsState === "pending" || detailsState === "loading") && !game.cloud_has_cached_details) {
      return `<span class="fluent-spinner-sm" style="width: 10px; height: 10px; border-width: 1.5px; margin-right: 5px;"></span><span class="game-saves-loading-text">${escapeHtml(t("games.cloud_details_pending"))}</span>`;
    }
    if (detailsState === "error") {
      return `<div style="display: flex; align-items: center; gap: 6px; flex-wrap: wrap;"><span style="color: var(--error-color, #f87171); font-size: 11.5px;">⚠️ ${escapeHtml(t("games.cloud_details_error_short"))}</span><button type="button" class="btn-card-retry" onclick="event.stopPropagation(); retryCloudGameItem('${safeJsKey}')">${escapeHtml(t("games.btn_retry_item"))}</button></div>`;
    }

    const count = Number(game.cloud_file_count) || 0;
    const sizeStr = game.cloud_total_size_formatted || formatBytes(game.cloud_total_bytes || 0);
    const syncStr = formatUnixTimestampShort(game.cloud_last_sync_ts || game.last_sync_ts);
    const mainText = count > 0
      ? t("games.cloud_saves_summary", { count, size: sizeStr })
      : t("games.cloud_zero_saves");
    return `<div class="select-text"><div>${escapeHtml(mainText)}</div>${syncStr ? `<div style="font-size: 10.5px; color: var(--text-secondary);">${escapeHtml(syncStr)}</div>` : ""}</div>`;
  }
  const sizeStr = game.total_size_formatted || formatBytes(game.total_bytes || 0);
  return `<span class="select-text">${game.file_count > 0 ? `${game.file_count} (${escapeHtml(sizeStr)})` : "-"}</span>`;
}

function buildTitleInnerHtml(game) {
  const escapedName = escapeHtml(game.name);
  if (isTitleStillPending(game)) {
    return `${escapedName}<span class="game-title-loading-dot" title="${escapeHtml(t("games.title_loading"))}"></span>`;
  }
  return escapedName;
}

function patchGameDomInPlace(game) {
  if (!game) return;
  const keySelector = `[data-catalog-key="${CSS.escape(game.catalog_key || String(game.app_id))}"]`;

  // 1. Patch Grid card in-place
  const card = document.querySelector(`#games-grid .game-card${keySelector}`);
  if (card) {
    const titleEl = card.querySelector(".game-card-title");
    if (titleEl) {
      titleEl.title = game.name;
      titleEl.innerHTML = buildTitleInnerHtml(game);
    }

    const artTitle = card.querySelector(".art-game-title");
    if (artTitle) {
      artTitle.textContent = game.name;
    }

    const originSlot = card.querySelector(".game-origin-badge-slot");
    if (originSlot) {
      originSlot.innerHTML = buildGridOriginBadgeHtml(game);
    }

    const cloudSlot = card.querySelector(".game-cloud-badge-slot");
    if (cloudSlot) {
      cloudSlot.innerHTML = buildGridCloudBadgeHtml(game);
    }

    const metaSlot = card.querySelector(".game-card-cloud-meta-slot");
    if (metaSlot) {
      metaSlot.innerHTML = buildGridCloudMetaHtml(game);
    }

    const imgEl = card.querySelector("img.game-card-cover");
    if (imgEl) {
      imgEl.alt = game.name;
      const nextCoverUrl = typeof game.cover_url === "string" ? game.cover_url.trim() : "";
      const appliedCoverUrl =
        imgEl.dataset && "appliedCoverUrl" in imgEl.dataset
          ? imgEl.dataset.appliedCoverUrl
          : (imgEl.src || "");
      if (nextCoverUrl && appliedCoverUrl !== nextCoverUrl) {
        imgEl.style.display = "block";
        imgEl.classList.remove("fallback-header");
        if (imgEl.dataset) {
          delete imgEl.dataset.triedVertical2x;
          delete imgEl.dataset.triedVerticalCapsule;
          delete imgEl.dataset.triedResolved;
          imgEl.dataset.appliedCoverUrl = nextCoverUrl;
        }
        const artCover = card.querySelector(".fluent-art-cover");
        if (artCover) artCover.style.display = "none";
        imgEl.src = nextCoverUrl;
      }
    }
  }

  // 2. Patch List row in-place
  const row = document.querySelector(`#games-table-tbody tr.game-list-row${keySelector}`);
  if (row) {
    const nameEl = row.querySelector(".game-list-name");
    if (nameEl) {
      nameEl.innerHTML = buildTitleInnerHtml(game);
    }

    const statusCell = row.querySelector(".game-list-status-cell");
    if (statusCell) {
      statusCell.innerHTML = buildListCloudBadgeHtml(game);
    }

    const savesCell = row.querySelector(".game-list-saves-cell");
    if (savesCell) {
      savesCell.innerHTML = buildListSavesCellHtml(game);
    }

    const thumbEl = row.querySelector("img.game-list-thumb");
    if (thumbEl) {
      thumbEl.alt = game.name;
      const nextHeaderUrl = typeof game.header_url === "string" ? game.header_url.trim() : "";
      const appliedHeaderUrl =
        thumbEl.dataset && "appliedHeaderUrl" in thumbEl.dataset
          ? thumbEl.dataset.appliedHeaderUrl
          : (thumbEl.src || "");
      if (nextHeaderUrl && appliedHeaderUrl !== nextHeaderUrl) {
        thumbEl.style.display = "block";
        if (thumbEl.dataset) {
          delete thumbEl.dataset.triedHeader;
          delete thumbEl.dataset.triedCapsule;
          delete thumbEl.dataset.triedResolved;
          thumbEl.dataset.appliedHeaderUrl = nextHeaderUrl;
        }
        const artThumb = row.querySelector(".fluent-art-thumb");
        if (artThumb) artThumb.style.display = "none";
        thumbEl.src = nextHeaderUrl;
      }
    }
  }
}

function renderGamesCatalog() {
  const achPageEl = document.getElementById("page-achievements");
  if (achPageEl && achPageEl.classList.contains("active") && typeof renderAchievementsPageGamesList === "function") {
    renderAchievementsPageGamesList();
  }
  const gridEl = document.getElementById("games-grid");
  const listViewEl = document.getElementById("games-list-view");
  const tableBody = document.getElementById("games-table-tbody");
  const emptyEl = document.getElementById("games-empty-state");
  const emptyTitleEl = emptyEl ? emptyEl.querySelector("h3") : null;
  const emptyDescEl = document.getElementById("games-empty-desc");
  const emptyActionsEl = document.getElementById("games-empty-actions");

  // Sync active view switcher buttons
  const btnGrid = document.getElementById("btn-view-grid");
  const btnList = document.getElementById("btn-view-list");
  if (btnGrid) btnGrid.classList.toggle("active", currentGamesViewMode === "grid");
  if (btnList) btnList.classList.toggle("active", currentGamesViewMode === "list");

  const allGames = gameCatalogStore.getAllGames();
  gamesCatalog = allGames;

  // Filter by active tab and search query
  const filtered = allGames.filter(matchesActiveGameFilters);

  if (filtered.length === 0) {
    if (emptyEl) {
      const showCloudEmpty =
        activeGameFilter === "cloud" &&
        !gamesSearchQuery &&
        appConfig.gdrive_connected &&
        !isCloudDiscoveryInFlight &&
        cloudDiscoveryState.status === "empty";
      const hideEmptyBecauseCloudBanner =
        activeGameFilter === "cloud" &&
        !gamesSearchQuery &&
        (
          !appConfig.gdrive_connected ||
          isCloudDiscoveryInFlight ||
          isCloudRateLimitActive() ||
          cloudDiscoveryState.status === "loading" ||
          cloudDiscoveryState.status === "auth_expired" ||
          cloudDiscoveryState.status === "error" ||
          cloudDiscoveryState.status === "not_connected"
        );

      if (hideEmptyBecauseCloudBanner) {
        emptyEl.style.display = "none";
        if (emptyActionsEl) {
          emptyActionsEl.style.display = "none";
          emptyActionsEl.innerHTML = "";
        }
      } else {
        emptyEl.style.display = "flex";
        const isLocalTab =
          activeGameFilter === "tools" ||
          activeGameFilter === "official" ||
          activeGameFilter === "all";
        const summary = gameCatalogStore.getHiddenSummary({
          activeFilter: activeGameFilter,
          cloudAccountFilter: selectedCloudAccountFilter,
          showAllGames,
          ignoredAppIds: getHiddenAppIdsSet(),
          searchQuery: gamesSearchQuery,
        });

        if (isLocalTab && !showAllGames && summary.uninstalledCountForTab > 0) {
          if (emptyTitleEl) {
            emptyTitleEl.textContent = t("games.empty_installed_title");
          }
          if (emptyDescEl) {
            emptyDescEl.textContent =
              summary.ignoredCountForTab > 0
                ? t("games.empty_installed_and_ignored_desc", {
                    uninstalled: summary.uninstalledCountForTab,
                    ignored: summary.ignoredCountForTab,
                  })
                : t("games.empty_installed_desc", {
                    count: summary.uninstalledCountForTab,
                  });
          }
          if (emptyActionsEl) {
            const manageBtnHtml =
              summary.ignoredCountForTab > 0
                ? `<button type="button" class="btn btn-secondary btn-sm" data-empty-action="manage-hidden">${escapeHtml(
                    t("games.empty_action_manage_hidden", { count: summary.ignoredCountForTab })
                  )}</button>`
                : "";
            emptyActionsEl.innerHTML = `
              <button type="button" class="btn btn-primary btn-sm" data-empty-action="show-all">${escapeHtml(
                t("games.empty_action_show_all")
              )}</button>
              ${manageBtnHtml}
            `;
            const btnShowAll = emptyActionsEl.querySelector('[data-empty-action="show-all"]');
            if (btnShowAll) btnShowAll.onclick = () => setShowAllGames(true);
            const btnManage = emptyActionsEl.querySelector('[data-empty-action="manage-hidden"]');
            if (btnManage) btnManage.onclick = () => openHiddenGamesModal();
            emptyActionsEl.style.display = "flex";
          }
        } else if (summary.ignoredCountForTab > 0) {
          if (emptyTitleEl) {
            emptyTitleEl.textContent = t("games.empty_all_ignored_title");
          }
          if (emptyDescEl) {
            emptyDescEl.textContent = t("games.empty_all_ignored_desc", {
              count: summary.ignoredCountForTab,
            });
          }
          if (emptyActionsEl) {
            emptyActionsEl.innerHTML = `
              <button type="button" class="btn btn-primary btn-sm" data-empty-action="manage-hidden">${escapeHtml(
                t("games.empty_action_manage_hidden", { count: summary.ignoredCountForTab })
              )}</button>
            `;
            const btnManage = emptyActionsEl.querySelector('[data-empty-action="manage-hidden"]');
            if (btnManage) btnManage.onclick = () => openHiddenGamesModal();
            emptyActionsEl.style.display = "flex";
          }
        } else {
          if (emptyTitleEl) {
            emptyTitleEl.textContent = showCloudEmpty ? t("games.cloud_empty_title") : t("games.empty_title");
          }
          if (emptyDescEl) {
            emptyDescEl.textContent = showCloudEmpty ? t("games.cloud_empty_desc") : t("games.empty_desc");
          }
          if (emptyActionsEl) {
            emptyActionsEl.style.display = "none";
            emptyActionsEl.innerHTML = "";
          }
        }
      }
    }
    if (gridEl) gridEl.style.display = "none";
    if (listViewEl) listViewEl.style.display = "none";
    return;
  }

  if (emptyEl) emptyEl.style.display = "none";
  if (emptyActionsEl) {
    emptyActionsEl.style.display = "none";
    emptyActionsEl.innerHTML = "";
  }

  if (currentGamesViewMode === "grid") {
    if (gridEl) gridEl.style.display = "grid";
    if (listViewEl) listViewEl.style.display = "none";
    renderGamesGridView(filtered, gridEl);
  } else {
    if (gridEl) gridEl.style.display = "none";
    if (listViewEl) listViewEl.style.display = "block";
    renderGamesListView(filtered, tableBody);
  }
}

function renderGamesGridView(filtered, gridEl) {
  if (!gridEl) return;
  gridEl.innerHTML = "";

  for (const game of filtered) {
    let playtimeStr = "";
    if (game.playtime_minutes > 0) {
      const h = Math.floor(game.playtime_minutes / 60);
      const m = game.playtime_minutes % 60;
      playtimeStr = h > 0
        ? t("games.playtime_hours", { hours: h, minutes: m })
        : t("games.playtime_minutes_only", { minutes: m });
    }

    const originBadgeHtml = buildGridOriginBadgeHtml(game);
    const cloudBadgeHtml = buildGridCloudBadgeHtml(game);
    const cloudMetaHtml = buildGridCloudMetaHtml(game);

    const escapedName = escapeHtml(game.name);
    const catalogKey = game.catalog_key || String(game.app_id);

    const card = document.createElement("div");
    card.className = "game-card";
    card.dataset.catalogKey = catalogKey;
    card.dataset.appId = String(game.app_id);
    card.innerHTML = `
      <div class="game-card-cover-wrap">
        <div class="game-cover-skeleton"></div>
        <div class="game-card-badges">
          <span class="game-origin-badge-slot">${originBadgeHtml}</span>
          <span class="game-cloud-badge-slot">${cloudBadgeHtml}</span>
        </div>
        <img class="game-card-cover" src="${escapeHtml(game.cover_url)}" data-applied-cover-url="${escapeHtml(game.cover_url || "")}" alt="${escapedName}" loading="lazy"
             onload="handleCoverLoad(this)"
             onerror="handleCoverError(this, ${Number(game.app_id)})" />
      </div>
      <div class="game-card-info">
        <div class="game-card-title-row">
          <span class="game-card-title select-text" title="${escapedName}">${buildTitleInnerHtml(game)}</span>
          <button type="button" class="game-card-hide-btn"
                  onclick="event.stopPropagation(); hideGameFromCatalog(${Number(game.app_id)})"
                  title="${escapeHtml(t("games.btn_hide_game_title"))}"
                  aria-label="${escapeHtml(t("games.btn_hide_game"))}">
            ${HIDE_GAME_ICON_SVG}
          </button>
        </div>
        <div class="game-card-sub">
          <button class="copy-badge-pill appid-badge" style="padding: 1px 6px; font-size: 10px;"
                  onclick="event.stopPropagation(); copyTextToClipboard('${game.app_id}', t('games.toast_appid_copied', { id: '${game.app_id}' }))"
                  title="${escapeHtml(t("common.copy_appid"))}">
            AppID ${game.app_id}
          </button>
          ${playtimeStr ? `<span class="game-card-playtime select-text">${escapeHtml(playtimeStr)}</span>` : ""}
        </div>
        ${showAllGames && !game.is_installed && activeGameFilter !== "cloud" ? `<div class="game-card-status-row"><span class="game-not-installed-pill game-status-not-installed">${escapeHtml(t("games.badge_not_installed"))}</span></div>` : ""}
        <div class="game-card-cloud-meta-slot">${cloudMetaHtml}</div>
      </div>
    `;

    card.addEventListener("click", () => openGameDetailModal(catalogKey));
    card.addEventListener("contextmenu", (e) => openGameContextMenu(e, catalogKey));
    gridEl.appendChild(card);

    const imgEl = card.querySelector("img.game-card-cover");
    if (imgEl && imgEl.complete && imgEl.naturalWidth > 0) {
      handleCoverLoad(imgEl);
    }
  }
}

function renderGamesListView(filtered, tableBody) {
  if (!tableBody) return;
  tableBody.innerHTML = "";

  for (const game of filtered) {
    let playtimeStr = "";
    if (game.playtime_minutes > 0) {
      const h = Math.floor(game.playtime_minutes / 60);
      const m = game.playtime_minutes % 60;
      playtimeStr = h > 0
        ? t("games.playtime_hours", { hours: h, minutes: m })
        : t("games.playtime_minutes_only", { minutes: m });
    }

    const originClass =
      game.origin === "tools"
        ? "badge-tools"
        : (game.origin === "cloud" ? "badge-cloud" : "badge-official");
    const originText = game.origin === "cloud" ? t("games.origin_cloud") : game.origin_label;
    const originBadgeHtml = `<span class="badge ${originClass}">${escapeHtml(originText)}</span>`;
    const cloudBadgeHtml = buildListCloudBadgeHtml(game);
    const savesCellHtml = buildListSavesCellHtml(game);
    const acctBadgeHtml =
      selectedCloudAccountFilter === "all" &&
      game.multiple_accounts_entry &&
      (game.cloud_account_id || game.account_id)
        ? `<span class="game-account-pill">${escapeHtml(t("games.account_badge", { account: game.cloud_account_id || game.account_id }))}</span>`
        : "";

    const escapedName = escapeHtml(game.name);
    const catalogKey = game.catalog_key || String(game.app_id);
    const safeJsKey = catalogKey.replace(/\\/g, "\\\\").replace(/'/g, "\\'");

    const tr = document.createElement("tr");
    tr.className = "game-list-row";
    tr.dataset.catalogKey = catalogKey;
    tr.dataset.appId = String(game.app_id);
    tr.innerHTML = `
      <td>
        <div class="game-list-thumb-wrap">
          <div class="game-cover-skeleton"></div>
          <img class="game-list-thumb" src="${escapeHtml(game.header_url)}" data-applied-header-url="${escapeHtml(game.header_url || "")}" alt="${escapedName}" loading="lazy"
               onload="handleCoverLoad(this)"
               onerror="handleCoverError(this, ${Number(game.app_id)})" />
        </div>
      </td>
      <td>
        <div class="game-list-title-cell">
          <span class="game-list-name select-text">${buildTitleInnerHtml(game)}</span>
          <div style="display: flex; align-items: center; gap: 6px; flex-wrap: wrap;">
            <button class="copy-badge-pill btn-copy-appid-cell"
                    onclick="event.stopPropagation(); copyTextToClipboard('${game.app_id}', t('games.toast_appid_copied', { id: '${game.app_id}' }))"
                    title="${escapeHtml(t("common.copy_appid"))}">
              AppID ${game.app_id}
              <svg class="copy-pill-icon" width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2">
                <rect x="9" y="9" width="13" height="13" rx="2" ry="2"></rect>
                <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"></path>
              </svg>
            </button>
            ${acctBadgeHtml}
          </div>
        </div>
      </td>
      <td>${originBadgeHtml}</td>
      <td class="game-list-status-cell">${cloudBadgeHtml}</td>
      <td><span class="select-text">${playtimeStr || "-"}</span></td>
      <td class="game-list-saves-cell">${savesCellHtml}</td>
      <td style="text-align: right;">
        <div class="row-actions" onclick="event.stopPropagation();" style="display: flex; gap: 6px; justify-content: flex-end;">
          <button class="btn btn-secondary btn-sm" onclick="openGameDetailModal('${safeJsKey}')">
            ${escapeHtml(t("common.view_details"))}
          </button>
          <button class="btn btn-icon btn-sm" onclick="invokeBackend('open_steam_store', { appId: ${game.app_id} })" title="${escapeHtml(t("games.btn_steam_store"))}">
            <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor">
              <path d="M11.979 0C5.678 0 .511 4.86.022 11.037l6.432 2.658c.545-.371 1.203-.59 1.912-.59.063 0 .125.004.188.006l2.861-4.142V8.91c0-2.495 2.028-4.524 4.524-4.524 2.494 0 4.524 2.031 4.524 4.527s-2.03 4.525-4.524 4.525h-.105l-4.076 2.911c0 .052.005.105.005.159 0 1.875-1.515 3.396-3.39 3.396-1.635 0-3.016-1.173-3.331-2.727L.436 15.27C1.862 20.307 6.486 24 11.979 24c6.627 0 12-5.373 12-12s-5.373-12-12-12zM8.54 18.067c-.266.907-1.099 1.567-2.086 1.567-1.206 0-2.184-.979-2.184-2.184 0-.356.087-.691.239-.988l3.606 1.491c.14.041.282.079.425.114zm7.4-6.848c-1.261 0-2.284-1.023-2.284-2.284 0-1.261 1.023-2.284 2.284-2.284 1.261 0 2.284 1.023 2.284 2.284 0 1.261-1.023 2.284-2.284 2.284zm-7.398 6.095c-.804 0-1.455-.651-1.455-1.455 0-.804.651-1.455 1.455-1.455.19 0 .368.037.534.103l-1.029 1.492c-.035.051-.06.108-.073.169l.568.235v-.544zm7.398-7.551c-.804 0-1.455-.651-1.455-1.455 0-.804.651-1.455 1.455-1.455.804 0 1.455.651 1.455 1.455 0 .804-.651 1.455-1.455 1.455z"/>
            </svg>
          </button>
          <button type="button" class="btn btn-icon btn-sm btn-hide-game" onclick="event.stopPropagation(); hideGameFromCatalog(${Number(game.app_id)})" title="${escapeHtml(t("games.btn_hide_game_title"))}" aria-label="${escapeHtml(t("games.btn_hide_game"))}">
            ${HIDE_GAME_ICON_SVG}
          </button>
        </div>
      </td>
    `;

    tr.addEventListener("click", () => openGameDetailModal(catalogKey));
    tr.addEventListener("contextmenu", (e) => openGameContextMenu(e, catalogKey));
    tableBody.appendChild(tr);

    const thumbEl = tr.querySelector("img.game-list-thumb");
    if (thumbEl && thumbEl.complete && thumbEl.naturalWidth > 0) {
      handleCoverLoad(thumbEl);
    }
  }
}

async function executeGameSync(game, mode, btnEl, origBtnHtml, bannerEl, onSuccess) {
  if (!game || !btnEl) return;
  btnEl.disabled = true;
  btnEl.innerHTML = `<span class="fluent-spinner-sm"></span> <span>${escapeHtml(t("saves.pill_uploading"))}</span>`;

  if (bannerEl) {
    bannerEl.className = "dialog-callout info";
    bannerEl.style.display = "flex";
    bannerEl.innerHTML = `<span class="fluent-spinner-sm"></span> <span>${escapeHtml(t("games.syncing_banner"))}</span>`;
  }

  if (mode === "achievements") {
    showToast(t("toast.syncing_achievements"), 4000);
  } else if (mode === "saves") {
    showToast(t("toast.syncing_saves"), 4000);
  } else {
    showToast(t("games.syncing_banner"), 4000);
  }

  try {
    const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
    const inputVault = document.getElementById("input-vault-dir")?.value?.trim();
    const steamDir = inputSteam || appConfig.steam_dir || null;
    const vaultDir = inputVault || appConfig.vault_dir || null;

    let res;
    if (mode === "achievements") {
      res = await invokeBackend("sync_game_stats", {
        appId: game.app_id,
        accountId: game.account_id || 0,
        steamDir,
        vaultDir,
      });
    } else if (mode === "saves") {
      res = await invokeBackend("upload_game_save", {
        appId: game.app_id,
        accountId: game.account_id || 0,
        steamDir,
        vaultDir,
        syncStats: false,
      });
    } else {
      res = await invokeBackend("upload_game_save", {
        appId: game.app_id,
        accountId: game.account_id || 0,
        steamDir,
        vaultDir,
        syncStats: true,
      });
    }

    if (res && res.success) {
      btnEl.innerHTML = `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2"><polyline points="20 6 9 17 4 12"></polyline></svg> <span>${escapeHtml(t("games.synced_label"))}</span>`;

      if (bannerEl) {
        bannerEl.className = "dialog-callout safe";
        bannerEl.innerHTML = `<div class="callout-text"><strong>✓ ${escapeHtml(t("games.sync_done_banner"))}</strong><p style="margin: 4px 0 0 0;">${escapeHtml(res.message || t("games.toast_sync_done"))}</p></div>`;
      }

      showToast(res.message || t("games.toast_sync_done"), 4000);
      loadGamesCatalog({ force: true, silent: true });
      if (onSuccess) {
        await onSuccess();
      }

      setTimeout(() => {
        btnEl.innerHTML = origBtnHtml;
        btnEl.disabled = false;
        if (bannerEl) bannerEl.style.display = "none";
      }, 2500);
    } else {
      const errMsg = (res && res.message) ? res.message : t("common.unknown_error");
      if (bannerEl) {
        bannerEl.className = "dialog-callout warning";
        bannerEl.innerHTML = `<div class="callout-text"><strong>${escapeHtml(t("common.unknown_error"))}</strong><p style="margin: 4px 0 0 0;">${escapeHtml(errMsg)}</p></div>`;
      }
      showToast(errMsg, 5000);
      btnEl.innerHTML = origBtnHtml;
      btnEl.disabled = false;
    }
  } catch (err) {
    if (bannerEl) {
      bannerEl.className = "dialog-callout warning";
      bannerEl.innerHTML = `<div class="callout-text"><strong>Erro</strong><p style="margin: 4px 0 0 0;">${escapeHtml(String(err))}</p></div>`;
    }
    showToast(String(err), 5000);
    btnEl.innerHTML = origBtnHtml;
    btnEl.disabled = false;
  }
}

function loadDetailHeroImage(game) {
  const heroBanner = document.getElementById("detail-hero-banner");
  const heroImg = document.getElementById("detail-hero-img");
  if (!heroBanner || !game) return;

  const genId = ++detailHeroLoadGenId;
  const numericAppId = Number(game.app_id) || 0;
  const hue = (numericAppId * 137) % 360;
  if (heroBanner.style && typeof heroBanner.style.setProperty === "function") {
    heroBanner.style.setProperty("--hero-hue", String(hue));
  } else if (heroBanner.style) {
    heroBanner.style["--hero-hue"] = String(hue);
  }
  heroBanner.style.backgroundImage = "";

  const applyFallback = () => {
    if (genId !== detailHeroLoadGenId) return;
    if (heroImg) {
      heroImg.onload = null;
      heroImg.onerror = null;
      heroImg.style.display = "none";
    }
    heroBanner.classList.add("is-fallback");
  };

  if (!heroImg) {
    applyFallback();
    return;
  }

  heroBanner.classList.remove("is-fallback");
  heroImg.style.display = "block";
  heroImg.alt = game.name || `AppID ${numericAppId}`;

  const candidates = [];
  if (typeof game.hero_url === "string" && game.hero_url.trim()) {
    candidates.push(game.hero_url.trim());
  }
  if (
    typeof game.header_url === "string" &&
    game.header_url.trim() &&
    !candidates.includes(game.header_url.trim())
  ) {
    candidates.push(game.header_url.trim());
  }

  let triedBackend = false;

  const tryCandidateAt = (idx) => {
    if (genId !== detailHeroLoadGenId) return;

    if (idx < candidates.length) {
      const url = candidates[idx];
      heroImg.onload = () => {
        if (genId !== detailHeroLoadGenId) return;
        if (heroImg.naturalWidth === 0) {
          tryCandidateAt(idx + 1);
          return;
        }
        heroBanner.classList.remove("is-fallback");
        heroImg.style.display = "block";
      };
      heroImg.onerror = () => {
        if (genId !== detailHeroLoadGenId) return;
        tryCandidateAt(idx + 1);
      };
      heroImg.src = url;
      return;
    }

    if (!triedBackend && numericAppId > 0) {
      triedBackend = true;
      invokeBackend("resolve_game_cover_url", { appId: numericAppId, kind: "hero" })
        .then((resolved) => {
          if (genId !== detailHeroLoadGenId) return;
          if (resolved && typeof resolved === "string" && resolved.trim()) {
            const cleanHero = resolved.trim();
            gameCatalogStore.patchGameMedia(numericAppId, { hero_url: cleanHero });
            heroImg.onload = () => {
              if (genId !== detailHeroLoadGenId) return;
              if (heroImg.naturalWidth === 0) {
                applyFallback();
                return;
              }
              heroBanner.classList.remove("is-fallback");
              heroImg.style.display = "block";
            };
            heroImg.onerror = () => {
              applyFallback();
            };
            heroImg.src = cleanHero;
          } else {
            applyFallback();
          }
        })
        .catch(() => {
          applyFallback();
        });
      return;
    }

    applyFallback();
  };

  tryCandidateAt(0);
}
window.loadDetailHeroImage = loadDetailHeroImage;

function refreshOpenGameDetailModal(game) {
  if (!game) return;
  selectedGame = game;

  // Real Hero Image with stylized fallback (AC-11)
  const heroKey = `${game.catalog_key || game.app_id}|${game.hero_url || ""}|${game.header_url || ""}`;
  if (lastLoadedDetailHeroKey !== heroKey) {
    lastLoadedDetailHeroKey = heroKey;
    loadDetailHeroImage(game);
  }

  // Titles & Badges
  const titleEl = document.getElementById("modal-detail-title");
  if (titleEl) titleEl.textContent = game.name;
  const appIdBadge = document.getElementById("detail-badge-appid");
  if (appIdBadge) appIdBadge.textContent = `AppID ${game.app_id}`;

  const originBadge = document.getElementById("detail-badge-origin");
  if (originBadge) {
    originBadge.textContent = game.origin === "cloud" ? t("games.origin_cloud") : game.origin_label;
    originBadge.className = `badge-pill ${game.origin === "tools" ? "badge-origin" : ""}`;
  }

  const acctBadge = document.getElementById("detail-badge-account");
  if (acctBadge) {
    const effAcct = game.cloud_account_id || game.account_id || 0;
    if ((game.multiple_accounts_entry || game.origin === "cloud") && effAcct > 0) {
      acctBadge.textContent = t("games.account_badge", { account: effAcct });
      acctBadge.style.display = "inline-flex";
    } else {
      acctBadge.style.display = "none";
    }
  }

  // Copy buttons in modal
  const btnCopyAppId = document.getElementById("btn-copy-detail-appid");
  if (btnCopyAppId) {
    btnCopyAppId.onclick = (e) => {
      e.stopPropagation();
      copyTextToClipboard(game.app_id, t("games.toast_appid_copied", { id: game.app_id }));
    };
  }

  const btnCopyTitle = document.getElementById("btn-copy-detail-title");
  if (btnCopyTitle) {
    btnCopyTitle.onclick = (e) => {
      e.stopPropagation();
      copyTextToClipboard(game.name, t("games.toast_title_copied"));
    };
  }

  // Cloud status, last sync & saves
  const cloudStatusEl = document.getElementById("detail-cloud-status");
  const cloudSyncEl = document.getElementById("detail-cloud-last-sync");
  const cloudIconBox = document.getElementById("detail-cloud-icon-box");
  const savesCountEl = document.getElementById("detail-saves-count");
  const savesSizeEl = document.getElementById("detail-saves-size");
  const detailSyncWrapper = document.getElementById("detail-sync-dropdown-wrapper");
  if (detailSyncWrapper) {
    const isOff = String(game.origin || "").toLowerCase() === "official";
    detailSyncWrapper.style.display = isOff ? "none" : "inline-flex";
  }

  const btnSyncDetail = document.getElementById("btn-detail-sync-stats");
  const menuSyncDetail = document.getElementById("menu-detail-sync");
  const detailBanner = document.getElementById("detail-sync-banner");

  if (btnSyncDetail && !btnSyncDetail.dataset.origHtml) {
    btnSyncDetail.dataset.origHtml = btnSyncDetail.innerHTML;
  }

  const hasCloudSource = Boolean(game.sources && game.sources.has("gdrive_cloud"));
  if (!game.saves_loaded && !hasCloudSource) {
    if (cloudStatusEl) cloudStatusEl.textContent = t("games.status_loading");
    if (cloudIconBox) cloudIconBox.className = "detail-stat-icon-box";
    if (cloudSyncEl) cloudSyncEl.textContent = t("games.saves_loading");
    if (savesCountEl) savesCountEl.textContent = t("games.saves_loading");
    if (savesSizeEl) savesSizeEl.textContent = "...";

    if (btnSyncDetail) {
      btnSyncDetail.dataset.waitingEnrich = "1";
      btnSyncDetail.innerHTML = `<span class="fluent-spinner-sm"></span> <span>${escapeHtml(t("games.btn_sync_loading"))}</span>`;
    }
    if (menuSyncDetail) {
      menuSyncDetail.style.display = "none";
    }
  } else {
    if (game.cloud_status === "cloud_only") {
      if (cloudStatusEl) cloudStatusEl.textContent = t("games.cloud_only");
      if (cloudIconBox) cloudIconBox.className = "detail-stat-icon-box cyan";
    } else if (game.cloud_status === "synced") {
      if (cloudStatusEl) cloudStatusEl.textContent = t("games.cloud_synced");
      if (cloudIconBox) cloudIconBox.className = "detail-stat-icon-box emerald";
    } else if (game.cloud_status === "local_only") {
      if (cloudStatusEl) cloudStatusEl.textContent = t("games.cloud_local");
      if (cloudIconBox) cloudIconBox.className = "detail-stat-icon-box amber";
    } else {
      if (cloudStatusEl) cloudStatusEl.textContent = t("games.cloud_none");
      if (cloudIconBox) cloudIconBox.className = "detail-stat-icon-box";
    }

    const cloudDetailsState = game.cloud_details_state || "ready";
    const isCloudPending =
      hasCloudSource &&
      (cloudDetailsState === "pending" || cloudDetailsState === "loading") &&
      !game.cloud_has_cached_details;
    const isCloudError =
      hasCloudSource &&
      cloudDetailsState === "error" &&
      !game.cloud_has_cached_details;

    if (isCloudPending) {
      if (cloudSyncEl) cloudSyncEl.textContent = t("games.cloud_details_pending");
      if (savesCountEl) savesCountEl.textContent = t("games.saves_loading");
      if (savesSizeEl) savesSizeEl.textContent = "...";
    } else if (isCloudError) {
      if (cloudSyncEl) cloudSyncEl.textContent = t("games.cloud_details_error_short");
      if (savesCountEl) savesCountEl.textContent = t("games.cloud_details_error_short");
      if (savesSizeEl) savesSizeEl.textContent = "-";
    } else {
      const effectiveSyncTs = game.cloud_last_sync_ts || game.last_sync_ts;
      if (effectiveSyncTs && effectiveSyncTs > 0) {
        const dateStr = formatUnixTimestampMedium(effectiveSyncTs);
        if (cloudSyncEl) cloudSyncEl.textContent = t("games.detail_last_sync", { date: dateStr });
      } else {
        if (cloudSyncEl) cloudSyncEl.textContent = t("games.detail_never_synced");
      }

      const displayCount = hasCloudSource
        ? Math.max(Number(game.cloud_file_count) || 0, Number(game.local_file_count) || 0)
        : (Number(game.file_count) || 0);
      const displayBytes = hasCloudSource
        ? Math.max(Number(game.cloud_total_bytes) || 0, Number(game.local_total_bytes) || 0)
        : (Number(game.total_bytes) || 0);

      if (savesCountEl) {
        savesCountEl.textContent = t("games.detail_files_fmt", {
          count: displayCount,
          size: formatBytes(displayBytes),
        });
      }
      if (savesSizeEl) {
        savesSizeEl.textContent = displayBytes > 0 ? formatBytes(displayBytes) : "-";
      }
    }

    if (btnSyncDetail && btnSyncDetail.dataset.waitingEnrich === "1") {
      if (btnSyncDetail.dataset.origHtml) {
        btnSyncDetail.innerHTML = btnSyncDetail.dataset.origHtml;
      }
      const syncLabelEl = btnSyncDetail.querySelector("#btn-detail-sync-label");
      if (syncLabelEl) syncLabelEl.textContent = t("games.btn_sync_game");
      delete btnSyncDetail.dataset.waitingEnrich;
      if (detailBanner && detailBanner.dataset.enrichWaitBanner === "1") {
        detailBanner.style.display = "none";
        delete detailBanner.dataset.enrichWaitBanner;
      }
    }
  }

  // Playtime & Last Played
  const playtimeValEl = document.getElementById("detail-playtime-val");
  const lastPlayedEl = document.getElementById("detail-last-played");

  if (game.playtime_minutes > 0) {
    const h = Math.floor(game.playtime_minutes / 60);
    const m = game.playtime_minutes % 60;
    if (playtimeValEl) {
      playtimeValEl.textContent = h > 0
        ? t("games.playtime_hours", { hours: h, minutes: m })
        : t("games.playtime_minutes_only", { minutes: m });
    }
  } else {
    if (playtimeValEl) playtimeValEl.textContent = t("games.playtime_zero");
  }

  if (game.last_played_ts && game.last_played_ts > 0) {
    const dateStr = formatUnixTimestampMedium(game.last_played_ts);
    if (lastPlayedEl) lastPlayedEl.textContent = t("games.detail_last_played", { date: dateStr });
  } else {
    if (lastPlayedEl) lastPlayedEl.textContent = t("games.detail_never_played");
  }

  updateDownloadCloudButtonState(game, currentDetailSaveDetails);
}

function getDownloadInFlightKey(game) {
  if (!game) return "";
  const acct = game.cloud_account_id || game.account_id || 0;
  return `${acct}:${game.app_id}`;
}

function updateDownloadCloudButtonState(game, details) {
  const btn = document.getElementById("btn-detail-download-cloud");
  const label = document.getElementById("btn-detail-download-cloud-label");
  if (!btn) return;

  const hasCloud = Boolean(
    (game && game.sources && game.sources.has("gdrive_cloud")) ||
    (details && Number(details.cloud_file_count) > 0)
  );

  if (!hasCloud) {
    btn.style.display = "none";
    return;
  }

  btn.style.display = "inline-flex";
  const key = getDownloadInFlightKey(game);
  const inProgress = inFlightCloudDownloads.has(key);

  if (inProgress) {
    btn.disabled = true;
    btn.title = t("games.download_in_progress");
    if (label) label.textContent = t("games.btn_downloading_cloud");
    return;
  }

  const detailsState = game?.cloud_details_state || "ready";
  const detailsReadyWithFiles =
    details && details.cloud_fetch_status === "ready" && Number(details.cloud_file_count) > 0;

  if (!detailsReadyWithFiles && (detailsState === "pending" || detailsState === "loading")) {
    btn.disabled = true;
    btn.title = t("games.cloud_details_pending");
    if (label) label.textContent = t("games.btn_download_cloud");
    return;
  }

  if (
    !detailsReadyWithFiles &&
    (detailsState === "error" ||
      (details && (details.cloud_fetch_status === "error" || details.cloud_fetch_status === "auth_expired")))
  ) {
    btn.disabled = true;
    btn.title = t("games.detail_saves_error_title");
    if (label) label.textContent = t("games.btn_download_cloud");
    return;
  }

  const cloudFilesZero =
    (details &&
      (details.cloud_fetch_status === "ready" || details.cloud_fetch_status === "no_cloud_backup") &&
      Number(details.cloud_file_count) === 0) ||
    (!details &&
      game &&
      game.sources?.has("gdrive_cloud") &&
      detailsState === "ready" &&
      Number(game.cloud_file_count) === 0);

  if (cloudFilesZero) {
    btn.disabled = true;
    btn.title = t("games.download_disabled_no_files");
    if (label) label.textContent = t("games.btn_download_cloud");
    return;
  }

  btn.disabled = false;
  btn.title = "";
  if (label) label.textContent = t("games.btn_download_cloud");
}

function renderGameSaveDetailsSection(game, details) {
  const cloudPill = document.getElementById("detail-saves-cloud-pill");
  const localPill = document.getElementById("detail-saves-local-pill");
  const statusEl = document.getElementById("detail-saves-status");
  const listWrap = document.getElementById("detail-saves-list-wrap");
  const tbody = document.getElementById("detail-saves-tbody");

  if (!details) return;

  const cloudCount = Number(details.cloud_file_count) || 0;
  const cloudSize = details.cloud_total_size_formatted || formatBytes(Number(details.cloud_total_bytes) || 0);
  const localCount = Number(details.local_file_count) || 0;
  const localSize = details.local_total_size_formatted || formatBytes(Number(details.local_total_bytes) || 0);

  const isCloudRateLimited =
    details.cloud_fetch_status === "rate_limited" ||
    (details.cloud_fetch_status === "error" && isRateLimitedCloudErrorText(details.cloud_error));
  const isCloudError = details.cloud_fetch_status === "error" && !isCloudRateLimited;
  const isCloudAuthExpired = details.cloud_fetch_status === "auth_expired";

  if (cloudPill) {
    if (isCloudRateLimited) {
      cloudPill.className = "status-pill warning";
      cloudPill.textContent = t("games.cloud_rate_limit_title");
    } else if (isCloudError || isCloudAuthExpired) {
      cloudPill.className = "status-pill warning";
      cloudPill.textContent = t("games.cloud_details_error_short");
    } else {
      cloudPill.className = cloudCount > 0 ? "status-pill cloud-only" : "status-pill offline";
      cloudPill.textContent = t("games.detail_cloud_saves_pill", { count: cloudCount, size: cloudSize });
    }
  }
  if (localPill) {
    localPill.className = localCount > 0 ? "status-pill active" : "status-pill offline";
    localPill.textContent = t("games.detail_local_saves_pill", { count: localCount, size: localSize });
  }

  // Merge cloud_files and local_files by sanitized filename
  const merged = new Map();
  const cloudList = Array.isArray(details.cloud_files) ? details.cloud_files : [];
  const localList = Array.isArray(details.local_files) ? details.local_files : [];

  for (const cf of cloudList) {
    merged.set(cf.filename, {
      filename: cf.filename,
      root_token: cf.root_token || "",
      size: Number(cf.size) || 0,
      size_formatted: cf.size_formatted || formatBytes(Number(cf.size) || 0),
      timestamp: cf.timestamp != null ? Number(cf.timestamp) : null,
      inCloud: true,
      inLocal: false,
    });
  }
  for (const lf of localList) {
    const existing = merged.get(lf.filename);
    if (existing) {
      existing.inLocal = true;
      if (!existing.root_token && lf.root_token) existing.root_token = lf.root_token;
      if (lf.timestamp != null && (existing.timestamp == null || Number(lf.timestamp) > existing.timestamp)) {
        existing.timestamp = Number(lf.timestamp);
      }
      if (!existing.size && lf.size) {
        existing.size = Number(lf.size);
        existing.size_formatted = lf.size_formatted || formatBytes(existing.size);
      }
    } else {
      merged.set(lf.filename, {
        filename: lf.filename,
        root_token: lf.root_token || "",
        size: Number(lf.size) || 0,
        size_formatted: lf.size_formatted || formatBytes(Number(lf.size) || 0),
        timestamp: lf.timestamp != null ? Number(lf.timestamp) : null,
        inCloud: false,
        inLocal: true,
      });
    }
  }

  const rows = Array.from(merged.values()).sort((a, b) => a.filename.localeCompare(b.filename));

  const renderStatusErrorOrAuth = () => {
    if (!statusEl) return;
    statusEl.className = isCloudRateLimited
      ? "detail-saves-status is-error is-rate-limited"
      : "detail-saves-status is-error";
    statusEl.style.display = "flex";
    if (isCloudAuthExpired) {
      statusEl.innerHTML = `
        <div class="detail-saves-status-left">
          <span>🔑</span>
          <span>${escapeHtml(t("games.cloud_auth_expired_desc"))}</span>
        </div>
        <button type="button" class="btn btn-primary btn-sm" data-detail-saves-action="reconnect">
          ${escapeHtml(t("games.btn_reconnect_gdrive"))}
        </button>
      `;
      const btnRec = statusEl.querySelector('[data-detail-saves-action="reconnect"]');
      if (btnRec) {
        btnRec.onclick = async () => {
          showToast(t("toast.gdrive_opening_browser"));
          await connectGDriveAndDiscover({ silent: false });
        };
      }
    } else if (isCloudRateLimited) {
      statusEl.innerHTML = `
        <div class="detail-saves-status-left">
          <span>⚠️</span>
          <span>${escapeHtml(t("games.detail_saves_rate_limited"))}</span>
        </div>
        <button type="button" class="btn btn-secondary btn-sm" data-detail-saves-action="retry">
          ${escapeHtml(t("games.btn_retry_item"))}
        </button>
      `;
      const btnRetry = statusEl.querySelector('[data-detail-saves-action="retry"]');
      if (btnRetry) {
        btnRetry.onclick = () => {
          if (isCloudRateLimitActive()) {
            updateCloudRateLimitActionControls();
            return;
          }
          loadGameSaveDetailsInModal(selectedGame || game, { forceRefresh: true });
        };
      }
    } else {
      const errDetail = details.cloud_error || t("common.unknown_error");
      statusEl.innerHTML = `
        <div class="detail-saves-status-left">
          <span>⚠️</span>
          <span>${escapeHtml(t("games.detail_saves_error_title"))} (${escapeHtml(errDetail)})</span>
        </div>
        <button type="button" class="btn btn-secondary btn-sm" data-detail-saves-action="retry">
          ${escapeHtml(t("games.btn_retry_item"))}
        </button>
      `;
      const btnRetry = statusEl.querySelector('[data-detail-saves-action="retry"]');
      if (btnRetry) {
        btnRetry.onclick = () => {
          if (isCloudRateLimitActive()) {
            updateCloudRateLimitActionControls();
            return;
          }
          loadGameSaveDetailsInModal(selectedGame || game, { forceRefresh: true });
        };
      }
    }
  };

  if (rows.length === 0) {
    if (listWrap) listWrap.style.display = "none";
    if (tbody) tbody.innerHTML = "";
    if (isCloudRateLimited || isCloudError || isCloudAuthExpired) {
      // State 4: Recoverable error / rate limit / auth expired (NEVER display "0 saves"!)
      renderStatusErrorOrAuth();
    } else if (statusEl) {
      // State 3: Confirmed empty without error
      const msg =
        (details.cloud_fetch_status === "ready" || details.cloud_fetch_status === "no_cloud_backup") &&
        cloudCount === 0 &&
        localCount === 0
          ? t("games.detail_saves_empty_cloud")
          : t("games.detail_saves_empty_both");
      statusEl.className = "detail-saves-status";
      statusEl.style.display = "flex";
      statusEl.innerHTML = `<span>${escapeHtml(msg)}</span>`;
    }
  } else {
    // State 2: Ready with files (and optional warning if cloud fetch errored while local files exist)
    if (isCloudRateLimited || isCloudError || isCloudAuthExpired) {
      renderStatusErrorOrAuth();
    } else if (statusEl) {
      statusEl.className = "detail-saves-status";
      statusEl.style.display = "none";
    }
    if (listWrap) listWrap.style.display = "block";
    if (tbody) {
      tbody.innerHTML = rows
        .map((row) => {
          const tokenHtml = row.root_token
            ? `<span class="detail-save-token-tag">${escapeHtml(row.root_token)}</span>`
            : "";
          const dateStr = row.timestamp ? formatUnixTimestampShort(row.timestamp) : "-";
          let locClass = "loc-local";
          let locLabel = t("games.loc_local_only");
          if (row.inCloud && row.inLocal) {
            locClass = "loc-both";
            locLabel = t("games.loc_both");
          } else if (row.inCloud) {
            locClass = "loc-cloud";
            locLabel = t("games.loc_cloud_only");
          }
          return `
            <tr>
              <td>
                <div class="detail-save-file-cell">
                  <span class="select-text">${escapeHtml(row.filename)}</span>
                  ${tokenHtml}
                </div>
              </td>
              <td>${escapeHtml(row.size_formatted)}</td>
              <td>${escapeHtml(dateStr)}</td>
              <td style="text-align: right;">
                <span class="detail-save-loc-badge ${locClass}">${escapeHtml(locLabel)}</span>
              </td>
            </tr>
          `;
        })
        .join("");
    }
  }

  // Update summary stat cards with fresh counts if available
  const savesCountEl = document.getElementById("detail-saves-count");
  const savesSizeEl = document.getElementById("detail-saves-size");
  const totalUniqueFiles = rows.length;
  const maxBytes = Math.max(Number(details.cloud_total_bytes) || 0, Number(details.local_total_bytes) || 0);
  if (savesCountEl && totalUniqueFiles > 0) {
    savesCountEl.textContent = t("games.detail_files_fmt", {
      count: totalUniqueFiles,
      size: formatBytes(maxBytes),
    });
  }
  if (savesSizeEl && maxBytes > 0) {
    savesSizeEl.textContent = formatBytes(maxBytes);
  }

  updateDownloadCloudButtonState(game, details);
  updateCloudRateLimitActionControls();
}

async function loadGameSaveDetailsInModal(game, { forceRefresh = false, skipCloudLookup = false } = {}) {
  if (!game) return;
  if (forceRefresh && isCloudRateLimitActive()) {
    updateCloudRateLimitActionControls();
    return;
  }
  const fetchId = ++detailSavesFetchGenId;
  currentDetailSaveDetails = null;

  const statusEl = document.getElementById("detail-saves-status");
  const listWrap = document.getElementById("detail-saves-list-wrap");
  const cloudPill = document.getElementById("detail-saves-cloud-pill");
  const localPill = document.getElementById("detail-saves-local-pill");

  if (statusEl) {
    statusEl.className = "detail-saves-status is-loading";
    statusEl.style.display = "flex";
    statusEl.innerHTML = `<span class="fluent-spinner-sm"></span> <span>${escapeHtml(t("games.detail_saves_loading"))}</span>`;
  }
  if (listWrap) listWrap.style.display = "none";
  if (cloudPill) {
    cloudPill.className = "status-pill loading";
    cloudPill.textContent = t("games.status_loading");
  }
  if (localPill) {
    localPill.className = "status-pill loading";
    localPill.textContent = t("games.status_loading");
  }

  try {
    const { steamDir, vaultDir } = getEffectiveSteamAndVaultDirs();
    const invokePayload = {
      appId: game.app_id,
      accountId: game.cloud_account_id || game.account_id || 0,
      steamDir,
      vaultDir,
      forceRefresh: Boolean(forceRefresh),
    };
    if (skipCloudLookup) {
      invokePayload.skipCloudLookup = true;
    }
    const details = await invokeBackend("get_game_save_details", invokePayload);

    if (
      fetchId !== detailSavesFetchGenId ||
      !isGameDetailModalOpen() ||
      !selectedGame ||
      selectedGame.catalog_key !== game.catalog_key
    ) {
      return;
    }

    const detailsRateLimited =
      details &&
      (details.cloud_fetch_status === "rate_limited" ||
        (details.cloud_fetch_status === "error" && isRateLimitedCloudErrorText(details.cloud_error)));

    if (detailsRateLimited && appConfig.gdrive_connected) {
      if (!isCloudRateLimitActive()) {
        const retryMs = parseRetryAfterMsFromDiagnostic(details.cloud_error);
        scheduleCloudRateLimitCooldown(retryMs || CLOUD_RATE_LIMIT_BASE_MS, null, {
          reason: "rateLimitExceeded",
        });
      }
      syncCloudRateLimitFromBackend().catch(() => {});
    }

    if (details && details.cloud_fetch_status === "ready" && game.sources?.has("gdrive_cloud")) {
      const patched = gameCatalogStore.patchCloudGameDetails(
        game.catalog_key,
        details.account_id || game.cloud_account_id || game.account_id || 0,
        {
          status: "ready",
          file_count: details.cloud_file_count,
          total_bytes: details.cloud_total_bytes,
          total_size_formatted: details.cloud_total_size_formatted,
          last_sync_ts: details.cloud_last_sync_ts,
          change_number: details.cloud_change_number,
        }
      );
      if (patched.applied && patched.game) {
        selectedGame = patched.game;
        patchGameDomInPlace(patched.game);
        refreshOpenGameDetailModal(patched.game);
      }
    }

    currentDetailSaveDetails = details;
    renderGameSaveDetailsSection(selectedGame, details);
    updateCloudRateLimitActionControls();
  } catch (err) {
    if (fetchId !== detailSavesFetchGenId || !isGameDetailModalOpen()) {
      return;
    }
    if (statusEl) {
      statusEl.className = "detail-saves-status is-error";
      statusEl.style.display = "flex";
      statusEl.innerHTML = `
        <div class="detail-saves-status-left">
          <span>⚠️</span>
          <span>${escapeHtml(t("games.detail_saves_error_title"))} (${escapeHtml(String(err))})</span>
        </div>
        <button type="button" class="btn btn-secondary btn-sm" data-detail-saves-action="retry">
          ${escapeHtml(t("games.btn_retry_item"))}
        </button>
      `;
      const btnRetry = statusEl.querySelector('[data-detail-saves-action="retry"]');
      if (btnRetry) {
        btnRetry.onclick = () => loadGameSaveDetailsInModal(selectedGame || game, { forceRefresh: true });
      }
    }
  }
}

async function executeCloudGameDownload(game) {
  if (!game) return;
  const targetKey = game.catalog_key || String(game.app_id);
  const effAcct = game.cloud_account_id || game.account_id || 0;
  const dlKey = getDownloadInFlightKey(game);
  const detailBanner = document.getElementById("detail-sync-banner");

  if (inFlightCloudDownloads.has(dlKey)) {
    showToast(t("games.download_already_running"), 3500);
    return;
  }

  inFlightCloudDownloads.add(dlKey);
  updateDownloadCloudButtonState(game, currentDetailSaveDetails);

  const isSameModalOpen = () =>
    isGameDetailModalOpen() && selectedGame && selectedGame.catalog_key === targetKey;

  if (isSameModalOpen() && detailBanner) {
    detailBanner.className = "dialog-callout info";
    detailBanner.style.display = "flex";
    detailBanner.innerHTML = `<span class="fluent-spinner-sm"></span> <span>${escapeHtml(t("games.download_in_progress"))}</span>`;
  }
  showToast(t("games.download_in_progress"), 3500);

  try {
    const { steamDir, vaultDir } = getEffectiveSteamAndVaultDirs();
    const res = await invokeBackend("download_cloud_game_saves", {
      appId: game.app_id,
      accountId: effAcct,
      steamDir,
      vaultDir,
    });

    const status = res?.status || "error";

    if (status === "downloaded") {
      invalidateCloudDiscoveryCache();
      const applied = gameCatalogStore.applyCloudDownloadResult(targetKey, effAcct, res);
      gamesCatalog = gameCatalogStore.getAllGames();
      updateGamesCounts();
      if (applied.applied && applied.game) {
        patchGameDomInPlace(applied.game);
      }

      const successMsg = t("games.download_success_banner", {
        count: res.downloaded_files,
        size: res.total_size_formatted || formatBytes(res.total_bytes || 0),
      });
      showToast(successMsg, 4500);

      if (isSameModalOpen()) {
        const updatedGame = gameCatalogStore.getGame(targetKey) || game;
        refreshOpenGameDetailModal(updatedGame);
        if (detailBanner) {
          detailBanner.className = "dialog-callout safe";
          detailBanner.style.display = "flex";
          detailBanner.innerHTML = `<div class="callout-text"><strong>✓ ${escapeHtml(successMsg)}</strong></div>`;
        }
        loadGameSaveDetailsInModal(updatedGame, { forceRefresh: false });
      }
    } else if (status === "local_up_to_date") {
      const msg = t("games.download_up_to_date_banner", { cn: res.local_cn ?? res.cloud_cn ?? 0 });
      showToast(msg, 4500);
      if (isSameModalOpen() && detailBanner) {
        detailBanner.className = "dialog-callout info";
        detailBanner.style.display = "flex";
        detailBanner.innerHTML = `<div class="callout-text"><strong>ℹ️ ${escapeHtml(msg)}</strong></div>`;
      }
    } else if (status === "local_newer") {
      const msg = t("games.download_local_newer_banner", {
        localCn: res.local_cn ?? 0,
        cloudCn: res.cloud_cn ?? 0,
      });
      showToast(msg, 5000);
      if (isSameModalOpen() && detailBanner) {
        detailBanner.className = "dialog-callout warning";
        detailBanner.style.display = "flex";
        detailBanner.innerHTML = `<div class="callout-text"><strong>🛡️ ${escapeHtml(msg)}</strong></div>`;
      }
    } else if (status === "already_in_progress") {
      const msg = t("games.download_already_running");
      showToast(msg, 3500);
      if (isSameModalOpen() && detailBanner) {
        detailBanner.className = "dialog-callout info";
        detailBanner.style.display = "flex";
        detailBanner.innerHTML = `<span class="fluent-spinner-sm"></span> <span>${escapeHtml(msg)}</span>`;
      }
    } else if (status === "auth_expired") {
      const msg = t("games.cloud_auth_expired_desc");
      showToast(msg, 5000);
      if (isSameModalOpen() && detailBanner) {
        detailBanner.className = "dialog-callout warning";
        detailBanner.style.display = "flex";
        detailBanner.innerHTML = `
          <div class="callout-text" style="flex: 1;">
            <strong>${escapeHtml(t("games.cloud_auth_expired_title"))}</strong>
            <p style="margin: 4px 0 0 0;">${escapeHtml(msg)}</p>
          </div>
          <button type="button" class="btn btn-primary btn-sm" id="btn-detail-banner-reconnect">
            ${escapeHtml(t("games.btn_reconnect_gdrive"))}
          </button>
        `;
        const btnRec = document.getElementById("btn-detail-banner-reconnect");
        if (btnRec) {
          btnRec.onclick = async () => {
            showToast(t("toast.gdrive_opening_browser"));
            await connectGDriveAndDiscover({ silent: false });
          };
        }
      }
    } else if (status === "empty") {
      const msg = t("games.download_disabled_no_files");
      showToast(msg, 4000);
      if (isSameModalOpen() && detailBanner) {
        detailBanner.className = "dialog-callout info";
        detailBanner.style.display = "flex";
        detailBanner.innerHTML = `<div class="callout-text"><span>${escapeHtml(msg)}</span></div>`;
      }
    } else {
      const errMsg = t("games.download_error_banner", {
        error: res?.error || res?.message || t("common.unknown_error"),
      });
      showToast(errMsg, 5500);
      if (isSameModalOpen() && detailBanner) {
        detailBanner.className = "dialog-callout warning";
        detailBanner.style.display = "flex";
        detailBanner.innerHTML = `
          <div class="callout-text" style="flex: 1;">
            <strong>${escapeHtml(errMsg)}</strong>
          </div>
          <button type="button" class="btn btn-secondary btn-sm" id="btn-detail-banner-retry-dl">
            ${escapeHtml(t("games.btn_retry_download"))}
          </button>
        `;
        const btnRetryDl = document.getElementById("btn-detail-banner-retry-dl");
        if (btnRetryDl) {
          btnRetryDl.onclick = () => executeCloudGameDownload(selectedGame || game);
        }
      }
    }
  } catch (err) {
    const errMsg = t("games.download_error_banner", { error: String(err) });
    showToast(errMsg, 5500);
    if (isSameModalOpen() && detailBanner) {
      detailBanner.className = "dialog-callout warning";
      detailBanner.style.display = "flex";
      detailBanner.innerHTML = `
        <div class="callout-text" style="flex: 1;">
          <strong>${escapeHtml(errMsg)}</strong>
        </div>
        <button type="button" class="btn btn-secondary btn-sm" id="btn-detail-banner-retry-dl">
          ${escapeHtml(t("games.btn_retry_download"))}
        </button>
      `;
      const btnRetryDl = document.getElementById("btn-detail-banner-retry-dl");
      if (btnRetryDl) {
        btnRetryDl.onclick = () => executeCloudGameDownload(selectedGame || game);
      }
    }
  } finally {
    inFlightCloudDownloads.delete(dlKey);
    if (isSameModalOpen()) {
      const latest = gameCatalogStore.getGame(targetKey) || game;
      updateDownloadCloudButtonState(latest, currentDetailSaveDetails);
    }
  }
}

let detailOriginalSaveReqId = 0;
let detailOriginalSaveLastResult = null;

function updateDetailOriginalSaveButton(btn, locResult) {
  if (!btn) return;
  if (locResult && locResult.exists) {
    btn.disabled = false;
    if (btn.classList && typeof btn.classList.remove === "function") {
      btn.classList.remove("btn-save-location-unavailable");
    }
    btn.title = locResult.path
      ? t("games.btn_open_original_save_path_title", { path: locResult.path })
      : t("games.btn_open_original_save_title");
  } else if (locResult && locResult.exists === false) {
    btn.disabled = true;
    if (btn.classList && typeof btn.classList.add === "function") {
      btn.classList.add("btn-save-location-unavailable");
    }
    btn.title = locResult.message || t("games.btn_open_original_save_unavailable");
  } else {
    btn.disabled = false;
    if (btn.classList && typeof btn.classList.remove === "function") {
      btn.classList.remove("btn-save-location-unavailable");
    }
    btn.title = t("games.btn_open_original_save_title");
  }
}

function openGameDetailModal(gameOrKey) {
  const game = (typeof gameOrKey === "string" || typeof gameOrKey === "number")
    ? gameCatalogStore.getGame(gameOrKey)
    : (gameCatalogStore.getGame(gameOrKey?.catalog_key || gameOrKey?.app_id) || gameOrKey);
  if (!game) return;

  selectedGame = game;
  currentDetailSaveDetails = null;
  detailOriginalSaveLastResult = null;
  lastLoadedDetailHeroKey = "";
  const modal = document.getElementById("modal-game-detail");
  if (!modal) return;

  const detailBanner = document.getElementById("detail-sync-banner");
  if (detailBanner) {
    detailBanner.style.display = "none";
    delete detailBanner.dataset.enrichWaitBanner;
  }

  refreshOpenGameDetailModal(game);

  // Actions: Original Save Location & Local Vault (explicitly separate)
  const btnOrigSave = document.getElementById("btn-detail-open-original-save");
  if (btnOrigSave) {
    if (typeof game.original_save_exists === "boolean") {
      detailOriginalSaveLastResult = {
        exists: game.original_save_exists,
        path: game.original_save_path || null,
        kind: game.original_save_kind || "unknown",
        message: "",
      };
      updateDetailOriginalSaveButton(btnOrigSave, detailOriginalSaveLastResult);
    } else {
      updateDetailOriginalSaveButton(btnOrigSave, null);
    }

    btnOrigSave.onclick = () => {
      if (btnOrigSave.disabled) return;
      const cur = selectedGame || game;
      openOriginalSaveLocation(
        cur.app_id,
        cur.cloud_account_id || cur.account_id || null,
        { strictAccount: false, triggerBtn: btnOrigSave }
      );
    };

    const origReqId = ++detailOriginalSaveReqId;
    const { steamDir, vaultDir } = getEffectiveSteamAndVaultDirs();
    invokeBackend("resolve_original_save_location", {
      appId: game.app_id,
      accountId: game.cloud_account_id || game.account_id || null,
      steamDir: steamDir || null,
      vaultDir: vaultDir || null,
      strictAccount: false,
    })
      .then((loc) => {
        if (origReqId !== detailOriginalSaveReqId) return;
        if (!isGameDetailModalOpen() || !selectedGame || selectedGame.catalog_key !== game.catalog_key) {
          return;
        }
        if (!loc || typeof loc !== "object") return;
        detailOriginalSaveLastResult = loc;
        updateDetailOriginalSaveButton(btnOrigSave, loc);
        game.original_save_exists = Boolean(loc.exists);
        game.original_save_path = loc.path || null;
        game.original_save_kind = loc.kind || null;
      })
      .catch(() => {});
  }

  const btnOpenVault = document.getElementById("btn-detail-open-vault");
  if (btnOpenVault) {
    btnOpenVault.onclick = () => {
      openGameVaultFolder(selectedGame || game);
    };
  }

  // Actions
  const btnSteam = document.getElementById("btn-detail-open-steam");
  if (btnSteam) {
    btnSteam.onclick = () => {
      invokeBackend("open_steam_store", { appId: (selectedGame || game).app_id });
    };
  }

  const btnSteamDb = document.getElementById("btn-detail-open-steamdb");
  if (btnSteamDb) {
    btnSteamDb.onclick = () => {
      invokeBackend("open_url", { url: `https://steamdb.info/app/${(selectedGame || game).app_id}/` });
    };
  }

  const btnHideGame = document.getElementById("btn-detail-hide-game");
  if (btnHideGame) {
    btnHideGame.onclick = () => {
      hideGameFromCatalog((selectedGame || game).app_id, { closeDetailModal: true });
    };
  }

  const btnAch = document.getElementById("btn-detail-open-achievements");
  if (btnAch) {
    const initialTarget = selectedGame || game;
    const initialIsCloudOnly = isCloudOnlyGameHelper(initialTarget);
    const achBtnLabel = initialIsCloudOnly
      ? t("achievements.btn_view_cloud_achievements")
      : t("games.btn_view_achievements");
    const achBtnSpan = btnAch.querySelector ? btnAch.querySelector("span") : null;
    if (achBtnSpan) {
      achBtnSpan.textContent = achBtnLabel;
    }
    btnAch.title = achBtnLabel;
    btnAch.onclick = () => {
      const target = selectedGame || game;
      modal.style.display = "none";
      if (isCloudOnlyGameHelper(target)) {
        openCloudOnlyGameInAchievementsPage(target);
      } else {
        openAchievementsModal(target);
      }
    };
  }

  const btnRefreshSaves = document.getElementById("btn-detail-refresh-saves");
  if (btnRefreshSaves) {
    btnRefreshSaves.onclick = (e) => {
      e.stopPropagation();
      if (isCloudRateLimitActive()) {
        updateCloudRateLimitActionControls();
        return;
      }
      loadGameSaveDetailsInModal(selectedGame || game, { forceRefresh: true });
    };
  }

  const btnDownloadCloud = document.getElementById("btn-detail-download-cloud");
  if (btnDownloadCloud) {
    btnDownloadCloud.onclick = (e) => {
      e.stopPropagation();
      executeCloudGameDownload(selectedGame || game);
    };
  }

  const detailSyncWrapper = document.getElementById("detail-sync-dropdown-wrapper");
  if (detailSyncWrapper) {
    const isOff = String(game.origin || "").toLowerCase() === "official";
    detailSyncWrapper.style.display = isOff ? "none" : "inline-flex";
  }

  const btnSyncDetail = document.getElementById("btn-detail-sync-stats");
  const menuSyncDetail = document.getElementById("menu-detail-sync");
  if (btnSyncDetail && menuSyncDetail) {
    if (!btnSyncDetail.dataset.origHtml) {
      btnSyncDetail.dataset.origHtml = btnSyncDetail.innerHTML;
    }
    const origBtnHtml = btnSyncDetail.dataset.origHtml;
    menuSyncDetail.style.display = "none";

    btnSyncDetail.onclick = (e) => {
      e.stopPropagation();
      if (btnSyncDetail.disabled) return;
      if (btnSyncDetail.dataset.waitingEnrich === "1") {
        if (detailBanner) {
          detailBanner.className = "dialog-callout info";
          detailBanner.dataset.enrichWaitBanner = "1";
          detailBanner.style.display = "flex";
          detailBanner.innerHTML = `<span class="fluent-spinner-sm"></span> <span>${escapeHtml(t("games.detail_loading_wait"))}</span>`;
        }
        return;
      }
      menuSyncDetail.style.display = menuSyncDetail.style.display === "none" ? "flex" : "none";
    };

    const updateCloudDetailLabels = () => {
      const cloudStatusEl = document.getElementById("detail-cloud-status");
      const cloudSyncEl = document.getElementById("detail-cloud-last-sync");
      const cloudIconBox = document.getElementById("detail-cloud-icon-box");
      if (cloudStatusEl) cloudStatusEl.textContent = t("games.cloud_synced");
      if (cloudIconBox) cloudIconBox.className = "detail-stat-icon-box emerald";
      if (cloudSyncEl) {
        const nowStr = new Date().toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
        cloudSyncEl.textContent = t("games.detail_last_sync", { date: nowStr });
      }
    };

    document.getElementById("opt-detail-sync-achievements").onclick = (e) => {
      e.stopPropagation();
      menuSyncDetail.style.display = "none";
      executeGameSync(selectedGame || game, "achievements", btnSyncDetail, origBtnHtml, detailBanner, updateCloudDetailLabels);
    };

    document.getElementById("opt-detail-sync-saves").onclick = (e) => {
      e.stopPropagation();
      menuSyncDetail.style.display = "none";
      executeGameSync(selectedGame || game, "saves", btnSyncDetail, origBtnHtml, detailBanner, updateCloudDetailLabels);
    };

    document.getElementById("opt-detail-sync-all").onclick = (e) => {
      e.stopPropagation();
      menuSyncDetail.style.display = "none";
      executeGameSync(selectedGame || game, "all", btnSyncDetail, origBtnHtml, detailBanner, updateCloudDetailLabels);
    };
  }

  modal.style.display = "flex";

  const hasCloudSource = Boolean(game.sources && game.sources.has("gdrive_cloud"));
  const cloudDetailsState = game.cloud_details_state || "ready";

  if (
    hasCloudSource &&
    (cloudDetailsState === "pending" || cloudDetailsState === "loading")
  ) {
    const cloudPill = document.getElementById("detail-saves-cloud-pill");
    const localPill = document.getElementById("detail-saves-local-pill");
    if (localPill) {
      localPill.className = "status-pill offline";
      localPill.textContent = t("games.detail_local_saves_pill", {
        count: Number(game.local_file_count) || 0,
        size: game.local_total_size_formatted || "0 B",
      });
    }
    if (isCloudRateLimitActive()) {
      // Under active rate-limit pause: show friendly localized pause notice, lock controls,
      // and prioritize in queue without firing a remote request while paused.
      if (cloudPill) {
        cloudPill.className = "status-pill warning";
        cloudPill.textContent = t("games.cloud_rate_limit_title");
      }
      gameCatalogStore.enqueueCloudInspect([game.catalog_key], { priority: "high" });
      renderModalCloudInspectErrorState(game, "", { isRateLimited: true });
    } else {
      // State 1: Loading via Phase 2 — prioritize immediately without redundant get_game_save_details
      const statusEl = document.getElementById("detail-saves-status");
      const listWrap = document.getElementById("detail-saves-list-wrap");
      if (listWrap) listWrap.style.display = "none";
      if (statusEl) {
        statusEl.className = "detail-saves-status is-loading";
        statusEl.style.display = "flex";
        statusEl.innerHTML = `<span class="fluent-spinner-sm"></span> <span>${escapeHtml(t("games.cloud_details_pending"))}</span>`;
      }
      if (cloudPill) {
        cloudPill.className = "status-pill loading";
        cloudPill.textContent = t("games.status_loading");
      }
      prioritizeCloudGameInspection(game.catalog_key);
    }
  } else if (hasCloudSource && cloudDetailsState === "error") {
    // State 4: Recoverable error (or friendly rate-limit notice) with explicit Try Again button
    const isRlErr =
      isCloudRateLimitActive() || isRateLimitedCloudErrorText(game.cloud_details_error);
    const cloudPill = document.getElementById("detail-saves-cloud-pill");
    if (cloudPill) {
      cloudPill.className = "status-pill warning";
      cloudPill.textContent = isRlErr
        ? t("games.cloud_rate_limit_title")
        : t("games.cloud_details_error_short");
    }
    renderModalCloudInspectErrorState(game, game.cloud_details_error || "", {
      isRateLimited: isRlErr,
    });
  } else {
    const cloudCatalogKnown =
      hasCachedCloudGamesForBanner() ||
      cloudDiscoveryState.status === "found" ||
      cloudDiscoveryState.status === "ready" ||
      cloudDiscoveryState.status === "empty";
    loadGameSaveDetailsInModal(game, {
      forceRefresh: false,
      skipCloudLookup: !hasCloudSource && cloudCatalogKnown,
    });
  }

  updateCloudRateLimitActionControls();

  if (!game.saves_loaded || !game.hero_loaded || !game.name_resolved) {
    prioritizeGameEnrichment(game.app_id, { includeHero: true });
  }
}
window.openGameDetailModal = openGameDetailModal;

let currentAchievementsList = [];
let activeAchievementsFilter = "all"; // "all" | "unlocked" | "locked"
const revealedSpoilers = new Set();

function renderAchievementsList() {
  const listContainer = document.getElementById("ach-list-container");
  if (!listContainer) return;
  listContainer.innerHTML = "";

  const filtered = currentAchievementsList.filter((ach) => {
    if (activeAchievementsFilter === "unlocked") return ach.unlocked;
    if (activeAchievementsFilter === "locked") return !ach.unlocked;
    return true;
  });

  if (filtered.length === 0) {
    listContainer.innerHTML = `<div class="empty-state" style="padding: 24px 0; color: var(--text-secondary); text-align: center;">${escapeHtml(t("games.empty_desc"))}</div>`;
    return;
  }

  for (const ach of filtered) {
    const itemEl = document.createElement("div");
    itemEl.className = `achievement-item ${ach.unlocked ? "unlocked" : "locked"}`;

    const baseIcon = (ach.icon || "").trim();
    const grayIcon = (ach.icon_gray || "").trim();

    const primaryIcon = ach.unlocked
      ? (baseIcon || grayIcon)
      : (grayIcon || baseIcon);
    const fallbackIcon = ach.unlocked ? grayIcon : baseIcon;

    let unlockDateStr = "";
    if (ach.unlocked && ach.unlock_time) {
      const d = new Date(ach.unlock_time * 1000);
      const dateStr = d.toLocaleString(undefined, {
        dateStyle: "medium",
        timeStyle: "short",
      });
      unlockDateStr = t("achievements.unlocked_at", { date: dateStr });
    }

    const isHiddenLocked = !ach.unlocked && ach.hidden;
    const isRevealed = revealedSpoilers.has(ach.name);

    const displayName = isHiddenLocked && !isRevealed
      ? t("achievements.hidden_title")
      : (ach.display_name || ach.name);

    let description = "";
    if (isHiddenLocked && !isRevealed) {
      description = t("achievements.hidden_desc");
    } else if (ach.description && ach.description.trim()) {
      description = ach.description.trim();
    } else if (isHiddenLocked && isRevealed) {
      description = t("achievements.hidden_revealed_no_desc");
    } else {
      description = ach.description || "";
    }

    let spoilerBtnHtml = "";
    if (isHiddenLocked) {
      spoilerBtnHtml = `
        <button class="btn-reveal-spoiler" onclick="event.stopPropagation(); toggleAchievementSpoiler('${escapeHtml(ach.name).replace(/'/g, "\\'")}')">
          ${isRevealed ? "🔒 " + escapeHtml(t("achievements.btn_hide_spoiler")) : "👁️ " + escapeHtml(t("achievements.btn_reveal_spoiler"))}
        </button>
      `;
    }

    itemEl.innerHTML = `
      <div class="ach-icon-box">
        ${primaryIcon ? `
          <img src="${escapeHtml(primaryIcon)}"
               alt="${escapeHtml(displayName)}"
               loading="lazy"
               ${fallbackIcon && fallbackIcon !== primaryIcon ? `data-fallback="${escapeHtml(fallbackIcon)}"` : ""}
               onerror="handleAchImgError(this)" />
          <span class="ach-icon-fallback" style="display:none;">🏆</span>
        ` : `
          <span class="ach-icon-fallback">🏆</span>
        `}
      </div>
      <div class="ach-texts">
        <span class="ach-name select-text ${isHiddenLocked && !isRevealed ? "spoiler-hidden-mask" : "spoiler-revealed"}">${escapeHtml(displayName)}</span>
        ${description ? `<span class="ach-desc select-text ${isHiddenLocked && !isRevealed ? "spoiler-hidden-mask" : "spoiler-revealed"}">${escapeHtml(description)}</span>` : ""}
        ${unlockDateStr ? `<span class="ach-unlock-date select-text">${escapeHtml(unlockDateStr)}</span>` : ""}
        ${spoilerBtnHtml}
      </div>
      <span class="ach-status-badge ${ach.unlocked ? "unlocked" : "locked"}">
        ${ach.unlocked ? escapeHtml(t("achievements.status_unlocked")) : escapeHtml(t("achievements.status_locked"))}
      </span>
    `;
    listContainer.appendChild(itemEl);
  }
}

function handleAchImgError(img) {
  img.onerror = null;
  const fallback = img.getAttribute("data-fallback");
  if (fallback && img.src !== fallback) {
    img.removeAttribute("data-fallback");
    img.src = fallback;
    img.classList.add("ach-img-grayscale");
    img.onerror = function() {
      img.onerror = null;
      img.style.display = "none";
      if (img.nextElementSibling) {
        img.nextElementSibling.style.display = "flex";
      }
    };
    return;
  }
  img.style.display = "none";
  if (img.nextElementSibling) {
    img.nextElementSibling.style.display = "flex";
  }
}
window.handleAchImgError = handleAchImgError;

function toggleAchievementSpoiler(name) {
  if (revealedSpoilers.has(name)) {
    revealedSpoilers.delete(name);
  } else {
    revealedSpoilers.add(name);
  }
  renderAchievementsList();
}
window.toggleAchievementSpoiler = toggleAchievementSpoiler;

// --------------------------------------------------------------------------
// Unified Editable Achievements Manager (Eixo 1 — Modal + Dedicated Page)
// --------------------------------------------------------------------------
const modalAchievementsController =
  window.ChronoAchievementsManager &&
  typeof window.ChronoAchievementsManager.createAchievementsManagerController === "function"
    ? window.ChronoAchievementsManager.createAchievementsManagerController()
    : null;

const pageAchievementsController =
  window.ChronoAchievementsManager &&
  typeof window.ChronoAchievementsManager.createAchievementsManagerController === "function"
    ? window.ChronoAchievementsManager.createAchievementsManagerController()
    : null;

let achPageOriginFilter = "tools";
let achPageGameSearch = "";
let achPageShowAllGames = false;
let achPageSelectedGame = null;
let achModalLoading = false;
let achPageLoading = false;
let achPageLoadSeq = 0;
let achModalLoadSeq = 0;
let achPagePendingLangReload = false;
let activeOfficialConfirmHandlers = null;

function isCloudOnlyGameHelper(game) {
  if (!game || typeof game !== "object") return false;
  if (
    window.ChronoAchievementsManager &&
    typeof window.ChronoAchievementsManager.isCloudOnlyGame === "function"
  ) {
    return window.ChronoAchievementsManager.isCloudOnlyGame(game);
  }
  if (Boolean(game.is_installed)) return false;
  const origin = String(game.origin || "").toLowerCase();
  const cloudStatus = String(game.cloud_status || "").toLowerCase();
  return origin === "cloud" || cloudStatus === "cloud_only";
}
let activeUnsavedConfirmHandlers = null;
let activeResetStatsConfirmHandlers = null;
let activeResetStatsModalState = null;

function formatStatDisplayNumber(statType, value) {
  const num = Number(value);
  if (!Number.isFinite(num)) return "0";
  const norm = String(statType || "integer").toLowerCase();
  if (norm === "integer" || norm === "int") {
    return String(Math.round(num));
  }
  if (Number.isInteger(num)) return String(num);
  return String(Number(num.toFixed(4)));
}

function formatStatValidationError(err) {
  if (!err || !err.errorCode) return "";
  switch (err.errorCode) {
    case "empty":
      return t("stats.err_empty");
    case "invalid_integer":
      return t("stats.err_invalid_integer");
    case "invalid_decimal":
      return t("stats.err_invalid_decimal");
    case "overflow_int32":
      return t("stats.err_overflow_int32");
    case "overflow_float32":
      return t("stats.err_overflow_float32");
    case "below_min":
      return t("stats.err_below_min", { min: err.min });
    case "above_max":
      return t("stats.err_above_max", { max: err.max });
    case "increment_only_decrease":
      return t("stats.err_increment_only_decrease", { current: err.current });
    case "official_protected":
      return t("stats.err_official_protected");
    default:
      return t("stats.err_invalid_decimal");
  }
}

function formatFillTargetDisabledReason(fillTarget) {
  if (!fillTarget || fillTarget.eligible) return "";
  switch (fillTarget.reason) {
    case "official_protected":
      return t("stats.fill_target_disabled_official_protected");
    case "already_met":
      return t("stats.fill_target_disabled_already_met");
    case "increment_only":
      return t("stats.fill_target_disabled_increment_only");
    case "out_of_bounds":
      return t("stats.fill_target_disabled_out_of_bounds");
    case "not_found":
      return t("stats.fill_target_disabled_not_found");
    default:
      return "";
  }
}

function openOfficialStatsConfirmModal(options = {}) {
  const modal = document.getElementById("modal-official-ach-confirm");
  if (!modal) {
    if (typeof options.onCancel === "function") options.onCancel();
    return;
  }

  const titleEl = document.getElementById("official-ach-confirm-title");
  const descEl = document.getElementById("official-ach-confirm-desc");
  const warningEl = document.getElementById("official-ach-confirm-warning");
  const summaryEl = document.getElementById("official-ach-confirm-summary");
  const confirmBtnEl = document.getElementById("btn-official-ach-confirm");
  const gameName = String(options.gameName || "Steam Game");
  const toUnlock = Number(options.toUnlock || 0);
  const toLock = Number(options.toLock || 0);

  if (titleEl) {
    titleEl.textContent = options.title || t("achievements.official_confirm_title");
  }
  if (descEl) {
    descEl.textContent =
      options.description ||
      t("achievements.official_confirm_desc", { game: gameName });
  }
  if (warningEl) {
    warningEl.textContent = options.warning || t("achievements.official_confirm_warning");
  }
  if (summaryEl) {
    if (Array.isArray(options.summaryLines) && options.summaryLines.length > 0) {
      summaryEl.textContent = "";
      if (options.summaryHeader) {
        const headerDiv = document.createElement("div");
        headerDiv.textContent = String(options.summaryHeader);
        summaryEl.appendChild(headerDiv);
      }
      const ul = document.createElement("ul");
      ul.className = "ach-confirm-summary-list";
      for (const line of options.summaryLines) {
        const li = document.createElement("li");
        li.textContent = String(line);
        ul.appendChild(li);
      }
      summaryEl.appendChild(ul);
    } else {
      summaryEl.textContent =
        options.summaryText ||
        t("achievements.official_confirm_summary", { unlock: toUnlock, lock: toLock });
    }
  }
  if (confirmBtnEl) {
    confirmBtnEl.textContent =
      options.confirmLabel || t("achievements.official_confirm_btn");
  }

  activeOfficialConfirmHandlers = {
    onConfirm: typeof options.onConfirm === "function" ? options.onConfirm : null,
    onCancel: typeof options.onCancel === "function" ? options.onCancel : null,
  };
  modal.style.display = "flex";
}
window.openOfficialStatsConfirmModal = openOfficialStatsConfirmModal;

function renderResetAllStatsModalContent(modalState) {
  if (!modalState) return;
  const gameNameEl = document.getElementById("reset-stats-game-name");
  const warningContainer = document.getElementById("reset-stats-warning");
  if (gameNameEl) {
    gameNameEl.textContent = t("reset_stats.desc_game", {
      game: modalState.gameName || "Steam Game",
    });
  }
  if (warningContainer) {
    warningContainer.textContent = "";
    const lines = [t("reset_stats.warning_irreversible")];
    if (modalState.isOfficial) {
      lines.push(t("reset_stats.warning_official_profile"));
    } else if (modalState.steamRunning) {
      lines.push(t("reset_stats.warning_public_profile"));
    } else {
      lines.push(t("reset_stats.warning_offline_tools"));
    }
    if (modalState.hasUnsaved) {
      lines.push(t("reset_stats.warning_unsaved_discard"));
    }
    if (modalState.isGameRunning) {
      lines.push(t("reset_stats.warning_game_running"));
    }
    for (const line of lines) {
      const p = document.createElement("p");
      p.textContent = line;
      warningContainer.appendChild(p);
    }
  }
}

function openResetAllStatsModal(options = {}) {
  const modal = document.getElementById("modal-reset-all-stats");
  if (!modal) {
    if (typeof options.onCancel === "function") options.onCancel();
    return;
  }

  const chkAch = document.getElementById("chk-reset-achievements-too");
  const chkAck = document.getElementById("chk-reset-acknowledge");
  const confirmBtn = document.getElementById("btn-reset-stats-confirm");

  // Always start with both checkboxes unchecked and confirm button disabled
  if (chkAch) chkAch.checked = false;
  if (chkAck) chkAck.checked = false;
  if (confirmBtn) confirmBtn.disabled = true;

  activeResetStatsModalState = {
    gameName: String(options.gameName || "Steam Game"),
    isOfficial: Boolean(options.isOfficial),
    steamRunning: Boolean(options.steamRunning),
    isGameRunning: Boolean(options.isGameRunning),
    hasUnsaved: Boolean(options.hasUnsaved),
  };
  renderResetAllStatsModalContent(activeResetStatsModalState);

  activeResetStatsConfirmHandlers = {
    onConfirm: typeof options.onConfirm === "function" ? options.onConfirm : null,
    onCancel: typeof options.onCancel === "function" ? options.onCancel : null,
  };
  modal.style.display = "flex";
}

function closeResetAllStatsModal(result = null) {
  const modal = document.getElementById("modal-reset-all-stats");
  if (modal) modal.style.display = "none";
  const handlers = activeResetStatsConfirmHandlers;
  activeResetStatsConfirmHandlers = null;
  activeResetStatsModalState = null;
  if (!handlers) return;
  if (result && result.confirmed) {
    if (handlers.onConfirm) handlers.onConfirm(result);
  } else if (handlers.onCancel) {
    handlers.onCancel();
  }
}

function closeOfficialStatsConfirmModal(confirmed = false) {
  const modal = document.getElementById("modal-official-ach-confirm");
  if (modal) modal.style.display = "none";
  const handlers = activeOfficialConfirmHandlers;
  activeOfficialConfirmHandlers = null;
  if (!handlers) return;
  if (confirmed) {
    if (handlers.onConfirm) handlers.onConfirm();
  } else if (handlers.onCancel) {
    handlers.onCancel();
  }
}

function confirmDiscardUnsavedAchievements(controller, onProceed) {
  if (!controller || !controller.hasUnsavedChanges()) {
    if (typeof onProceed === "function") onProceed();
    return;
  }
  const modal = document.getElementById("modal-unsaved-ach-confirm");
  const discardAll = () => {
    if (typeof controller.discardAllPendingChanges === "function") {
      controller.discardAllPendingChanges();
    } else {
      controller.discardPendingChanges();
    }
  };
  if (!modal) {
    discardAll();
    if (typeof onProceed === "function") onProceed();
    return;
  }

  const descEl = document.getElementById("unsaved-ach-confirm-desc");
  const achPending = controller.getPendingPayload();
  const statsPending =
    typeof controller.getPendingStatsPayload === "function"
      ? controller.getPendingStatsPayload()
      : { total: 0, errorCount: 0 };
  const statsCount = (statsPending.total || 0) + (statsPending.errorCount || 0);
  const totalUnsaved =
    typeof controller.getTotalUnsavedCount === "function"
      ? controller.getTotalUnsavedCount()
      : achPending.total + statsCount;

  if (descEl) {
    if (statsCount > 0) {
      descEl.textContent = t("achievements.unsaved_desc_both", {
        total: totalUnsaved,
        achievements: achPending.total,
        stats: statsCount,
      });
    } else {
      descEl.textContent = t("achievements.unsaved_desc", { total: totalUnsaved });
    }
  }

  activeUnsavedConfirmHandlers = {
    onDiscard: () => {
      discardAll();
      if (typeof onProceed === "function") onProceed();
    },
    onStay: () => {},
  };
  modal.style.display = "flex";
}

function closeUnsavedAchievementsModal(discard = false) {
  const modal = document.getElementById("modal-unsaved-ach-confirm");
  if (modal) modal.style.display = "none";
  const handlers = activeUnsavedConfirmHandlers;
  activeUnsavedConfirmHandlers = null;
  if (!handlers) return;
  if (discard) {
    if (handlers.onDiscard) handlers.onDiscard();
  } else if (handlers.onStay) {
    handlers.onStay();
  }
}

function formatAchievementUnlockDate(ts) {
  if (!ts || Number(ts) <= 0) return "";
  try {
    const locale = typeof getLocale === "function" ? getLocale() : "pt-BR";
    const dt = new Date(Number(ts) * 1000);
    return t("achievements.unlocked_at_fmt", { date: dt.toLocaleString(locale) });
  } catch (_) {
    return "";
  }
}

function buildAchievementFallbackIconSvg(unlocked) {
  const opacity = unlocked ? "1" : "0.45";
  return `<div class="ach-icon-fallback" style="opacity:${opacity};" aria-hidden="true">🏆</div>`;
}

function renderAchievementsWorkspace(hostEl, controller, context = {}) {
  if (!hostEl) return;
  const isLoading = Boolean(context.loading);

  if (isLoading) {
    const loadingText = context.isCloudOnly
      ? t("achievements.cloud_loading")
      : t("achievements.loading_manager");
    hostEl.innerHTML = `
      <div class="state-placeholder">
        <div class="spinner"></div>
        <p>${escapeHtml(loadingText)}</p>
      </div>
    `;
    return;
  }

  if (!controller) {
    hostEl.innerHTML = "";
    return;
  }

  // Preserve search focus & caret across re-renders (both Achievements and Stats search inputs)
  const activeEl = document.activeElement;
  const wasAchSearchFocused =
    activeEl &&
    activeEl.classList &&
    activeEl.classList.contains("ach-workspace-search-input") &&
    hostEl.contains(activeEl);
  const wasStatsSearchFocused =
    activeEl &&
    activeEl.classList &&
    activeEl.classList.contains("stats-workspace-search-input") &&
    hostEl.contains(activeEl);
  const prevSelStart = wasAchSearchFocused || wasStatsSearchFocused ? activeEl.selectionStart : null;
  const prevSelEnd = wasAchSearchFocused || wasStatsSearchFocused ? activeEl.selectionEnd : null;

  const state = controller.getState();
  const game = state.game;
  if (!game) {
    hostEl.innerHTML = "";
    return;
  }

  const isCloudOnly = Boolean(state.cloudOnly || state.origin === "cloud" || context.isCloudOnly);
  const isReadOnly = Boolean(state.readOnly || isCloudOnly);
  const rateLimitPaused =
    typeof isCloudRateLimitActive === "function" ? isCloudRateLimitActive() : false;

  const originBadgeClass = isCloudOnly ? "cloud" : state.isOfficial ? "official" : "tools";
  const originBadgeLabel = isCloudOnly
    ? t("achievements.badge_cloud")
    : state.isOfficial
    ? t("achievements.badge_official")
    : t("achievements.badge_tools");
  const modeBadgeClass = isReadOnly
    ? "readonly-cloud"
    : state.steamRunning
    ? "live"
    : "offline";
  const modeBadgeLabel = isReadOnly
    ? t("achievements.badge_cloud_readonly")
    : state.steamRunning
    ? t("achievements.mode_badge_live")
    : t("achievements.mode_badge_offline");
  const canResetStats = !isReadOnly && !state.busy && state.schemaStatus === "ok";
  const refreshDisabled = state.busy || (isCloudOnly && rateLimitPaused);

  let headerHtml = `
    <div class="ach-workspace-header">
      <div class="ach-workspace-header-left">
        ${context.mode === "page" ? `<span class="ach-workspace-game-title select-text">${escapeHtml(game.name || `AppID ${game.app_id}`)}</span>` : ""}
        <span class="ach-badge-origin ${originBadgeClass}">${escapeHtml(originBadgeLabel)}</span>
        <span class="ach-mode-badge ${modeBadgeClass}">${escapeHtml(modeBadgeLabel)}</span>
      </div>
      <div class="ach-toolbar-actions">
        ${
          isReadOnly
            ? ""
            : `<button type="button" class="btn btn-secondary btn-sm btn-reset-stats-trigger ach-act-reset-stats" ${canResetStats ? "" : "disabled"}>${escapeHtml(t("achievements.btn_reset_all_stats"))}</button>`
        }
        <button type="button" class="btn btn-secondary btn-sm ach-act-refresh" ${refreshDisabled ? "disabled" : ""}>${escapeHtml(t("achievements.btn_refresh"))}</button>
      </div>
    </div>
  `;

  const bindRefreshButtons = () => {
    hostEl.querySelectorAll(".ach-act-refresh").forEach((btn) => {
      btn.addEventListener("click", () => {
        if (isCloudOnly && typeof isCloudRateLimitActive === "function" && isCloudRateLimitActive()) {
          if (typeof updateCloudRateLimitActionControls === "function") {
            updateCloudRateLimitActionControls();
          }
          return;
        }
        if (typeof context.onReload === "function") context.onReload(true);
      });
    });
  };

  // Special schema states
  if (state.schemaStatus === "cloud_saves_only") {
    hostEl.innerHTML = `
      ${headerHtml}
      <div class="ach-cloud-saves-only-state">
        <div class="ach-cloud-state-icon" aria-hidden="true">☁️</div>
        <h4>${escapeHtml(t("achievements.cloud_saves_only_title"))}</h4>
        <p>${escapeHtml(t("achievements.cloud_saves_only_desc"))}</p>
      </div>
    `;
    bindRefreshButtons();
    return;
  }

  if (state.schemaStatus === "rate_limited") {
    hostEl.innerHTML = `
      ${headerHtml}
      <div class="ach-cloud-rate-limit-state">
        <div class="ach-cloud-state-icon" aria-hidden="true">⏳</div>
        <h4>${escapeHtml(t("achievements.cloud_rate_limit_title"))}</h4>
        <p class="select-text">${escapeHtml(state.error || t("achievements.cloud_rate_limit_desc"))}</p>
        <button type="button" class="btn btn-secondary btn-sm ach-act-refresh" ${rateLimitPaused ? "disabled" : ""}>${escapeHtml(t("achievements.cloud_retry_btn"))}</button>
      </div>
    `;
    bindRefreshButtons();
    return;
  }

  if (state.schemaStatus === "missing_steam_closed") {
    hostEl.innerHTML = `
      ${headerHtml}
      <div class="ach-workspace-callout warning">
        <div class="callout-icon">⚠️</div>
        <div class="callout-text">
          <strong>${escapeHtml(t("achievements.missing_schema_steam_closed_title"))}</strong>
          <p>${escapeHtml(t("achievements.missing_schema_steam_closed_desc"))}</p>
        </div>
      </div>
    `;
    bindRefreshButtons();
    return;
  }

  if (state.schemaStatus === "error") {
    const errTitle = isCloudOnly
      ? t("achievements.cloud_error_title")
      : t("achievements.error_title");
    hostEl.innerHTML = `
      ${headerHtml}
      <div class="ach-workspace-callout error">
        <div class="callout-icon">⚠️</div>
        <div class="callout-text">
          <strong>${escapeHtml(errTitle)}</strong>
          <p class="select-text">${escapeHtml(state.error || t("common.unknown_error"))}</p>
          ${
            isCloudOnly
              ? `<div style="margin-top: 8px;"><button type="button" class="btn btn-secondary btn-sm ach-act-refresh" ${refreshDisabled ? "disabled" : ""}>${escapeHtml(t("achievements.cloud_retry_btn"))}</button></div>`
              : ""
          }
        </div>
      </div>
    `;
    bindRefreshButtons();
    return;
  }

  const statCounts = state.statCounts || { all: 0, modified: 0, protected: 0, increment_only: 0 };
  if (state.schemaStatus === "no_achievements" || (state.counts.all === 0 && statCounts.all === 0)) {
    hostEl.innerHTML = `
      ${headerHtml}
      <div class="state-placeholder">
        <div class="empty-icon">🎮</div>
        <h3>${escapeHtml(t("achievements.no_achievements_title"))}</h3>
        <p>${escapeHtml(t("achievements.no_achievements_desc"))}</p>
      </div>
    `;
    bindRefreshButtons();
    return;
  }

  let bannersHtml = '<div class="ach-workspace-banners">';
  if (isReadOnly) {
    bannersHtml += `
      <div class="ach-workspace-callout info ach-cloud-readonly-banner">
        <span>☁️</span>
        <div>
          <strong>${escapeHtml(t("achievements.cloud_readonly_banner_title"))}</strong>
          <p>${escapeHtml(t("achievements.cloud_readonly_banner_desc"))}</p>
        </div>
      </div>
    `;
    if (state.schemaStatus === "cloud_partial" || state.cloudBackupKind === "partial") {
      bannersHtml += `
        <div class="ach-cloud-partial-banner">
          <span>ℹ️</span>
          <div>
            <strong>${escapeHtml(t("achievements.cloud_partial_banner_title"))}</strong>
            <p>${escapeHtml(t("achievements.cloud_partial_banner_desc"))}</p>
          </div>
        </div>
      `;
    }
  }
  if (!isReadOnly && state.isGameRunning) {
    bannersHtml += `
      <div class="ach-workspace-callout warning">
        <span>🎮</span>
        <span>${escapeHtml(t("achievements.game_running_warning"))}</span>
      </div>
    `;
  }
  if (!isReadOnly && state.isOfficial) {
    bannersHtml += `
      <div class="ach-workspace-callout info">
        <span>🛡️</span>
        <span>${escapeHtml(t("achievements.official_no_vault_note"))}</span>
      </div>
    `;
    if (!state.steamRunning) {
      bannersHtml += `
        <div class="ach-workspace-callout warning">
          <span>🔒</span>
          <div>
            <strong>${escapeHtml(t("achievements.official_offline_title"))}</strong>
            <p>${escapeHtml(t("achievements.official_offline_desc"))}</p>
          </div>
        </div>
      `;
    }
  }
  bannersHtml += "</div>";

  const activeTab = state.activeTab || "achievements";
  const pending = state.pendingSummary;
  const statsPending = state.statsPendingSummary || {
    total: 0,
    errorCount: 0,
    hasErrors: false,
    items: [],
  };
  const statsPendingBadgeCount = statsPending.total + statsPending.errorCount;

  const subtabsHtml = `
    <div class="ach-workspace-subtabs" role="tablist">
      <button type="button" role="tab" aria-selected="${activeTab === "achievements"}" class="ach-subtab-btn ${activeTab === "achievements" ? "active" : ""}" data-workspace-tab="achievements">
        <span>${escapeHtml(t("achievements.workspace_tab_achievements"))}</span>
        <span class="ach-tab-badge">${state.counts.all}</span>
        ${
          pending.total > 0
            ? `<span class="ach-subtab-pending-dot">${pending.total}</span>`
            : ""
        }
      </button>
      <button type="button" role="tab" aria-selected="${activeTab === "stats"}" class="ach-subtab-btn ${activeTab === "stats" ? "active" : ""}" data-workspace-tab="stats">
        <span>${escapeHtml(t("achievements.workspace_tab_stats"))}</span>
        <span class="ach-tab-badge">${statCounts.all}</span>
        <span class="ach-subtab-pending-dot stats-subtab-pending-dot ${statsPending.hasErrors ? "has-error" : ""}" style="${statsPendingBadgeCount > 0 ? "" : "display:none;"}">${statsPendingBadgeCount}</span>
      </button>
    </div>
  `;

  let tabContentHtml = "";

  if (activeTab === "stats") {
    if (statCounts.all === 0) {
      tabContentHtml = `
        <div class="state-placeholder">
          <div class="empty-icon">📊</div>
          <h3>${escapeHtml(t("stats.empty_title"))}</h3>
          <p>${escapeHtml(t("stats.empty_desc"))}</p>
        </div>
      `;
    } else {
      const hasStatsPending = statsPending.total > 0;
      const hasStatsChangesOrErrors = statsPending.total > 0 || statsPending.errorCount > 0;
      const statsPendingText = statsPending.hasErrors
        ? t("stats.pending_summary_with_errors", {
            total: statsPending.total,
            errors: statsPending.errorCount,
          })
        : hasStatsPending
        ? t("stats.pending_summary", { total: statsPending.total })
        : t("stats.pending_none");
      const statsApplyLabel = state.busy
        ? t("stats.applying_changes")
        : t("stats.btn_apply_changes");

      const statsPendingBarHtml = isReadOnly
        ? ""
        : `
        <div class="ach-pending-bar stats-pending-bar ${hasStatsChangesOrErrors ? "has-changes" : ""}">
          <span class="ach-pending-summary-text stats-pending-summary-text">${escapeHtml(statsPendingText)}</span>
          <div class="ach-pending-bar-actions">
            <button type="button" class="btn btn-secondary btn-sm stats-act-discard" ${!hasStatsChangesOrErrors || state.busy ? "disabled" : ""}>${escapeHtml(t("stats.btn_discard_changes"))}</button>
            <button type="button" class="btn btn-primary btn-sm stats-act-apply" ${!hasStatsPending || statsPending.hasErrors || state.busy ? "disabled" : ""}>${escapeHtml(statsApplyLabel)}</button>
          </div>
        </div>
      `;

      const statsToolbarHtml = `
        <div class="ach-toolbar-row">
          <input type="text" class="text-input ach-toolbar-search stats-workspace-search-input" value="${escapeHtml(state.statSearchQuery || "")}" placeholder="${escapeHtml(t("stats.search_placeholder"))}" />
        </div>
      `;

      const statFilterDefs = isReadOnly
        ? [
            { id: "all", label: t("stats.tab_all"), count: statCounts.all },
            { id: "protected", label: t("stats.tab_protected"), count: statCounts.protected },
            { id: "increment_only", label: t("stats.tab_increment_only"), count: statCounts.increment_only },
          ]
        : [
            { id: "all", label: t("stats.tab_all"), count: statCounts.all },
            { id: "modified", label: t("stats.tab_modified"), count: statCounts.modified },
            { id: "protected", label: t("stats.tab_protected"), count: statCounts.protected },
            { id: "increment_only", label: t("stats.tab_increment_only"), count: statCounts.increment_only },
          ];

      const statTabsHtml = `
        <div class="ach-filter-tabs stats-filter-tabs">
          ${statFilterDefs
            .map(
              (f) => `
              <button type="button" class="ach-tab-btn ${state.statFilter === f.id ? "active" : ""}" data-stat-filter="${f.id}">
                <span>${escapeHtml(f.label)}</span>
                <span class="ach-tab-badge">${f.count}</span>
              </button>
            `
            )
            .join("")}
        </div>
      `;

      const visibleStats = Array.isArray(state.visibleStats) ? state.visibleStats : [];
      let statsListHtml = '<div class="stats-items-list">';
      if (visibleStats.length === 0) {
        statsListHtml += `<div class="state-placeholder"><p>${escapeHtml(t("stats.no_matching_filter"))}</p></div>`;
      } else {
        for (const st of visibleStats) {
          const normType = st.statTypeNormalized || "integer";
          const typeLabel =
            normType === "float"
              ? t("stats.type_float")
              : normType === "average_rate"
              ? t("stats.type_average_rate")
              : t("stats.type_integer");

          const hasMin = st.min_val !== null && st.min_val !== undefined;
          const hasMax = st.max_val !== null && st.max_val !== undefined;
          let boundsBadgeHtml = "";
          if (hasMin && hasMax) {
            boundsBadgeHtml = `<span class="stat-bounds-badge">${escapeHtml(
              t("stats.bounds_min_max", {
                min: formatStatDisplayNumber(normType, st.min_val),
                max: formatStatDisplayNumber(normType, st.max_val),
              })
            )}</span>`;
          } else if (hasMin) {
            boundsBadgeHtml = `<span class="stat-bounds-badge">${escapeHtml(
              t("stats.bounds_min_only", {
                min: formatStatDisplayNumber(normType, st.min_val),
              })
            )}</span>`;
          } else if (hasMax) {
            boundsBadgeHtml = `<span class="stat-bounds-badge">${escapeHtml(
              t("stats.bounds_max_only", {
                max: formatStatDisplayNumber(normType, st.max_val),
              })
            )}</span>`;
          }

          const statProtTooltip = state.isOfficial
            ? t("stats.protected_tooltip_official")
            : t("stats.protected_tooltip_tools");

          const cardClasses = [
            "stat-item-card",
            st.isModified ? "is-modified" : "",
            st.validationError ? "is-invalid" : "",
            st.isFocused ? "is-focused-highlight" : "",
            st.isReadOnly ? "is-readonly" : "",
          ]
            .filter(Boolean)
            .join(" ");

          const inputMode = normType === "integer" ? "numeric" : "decimal";
          const currentFmt = formatStatDisplayNumber(normType, st.current_value);
          const inlineFeedbackHtml = st.validationError
            ? `<div class="stat-inline-error">${escapeHtml(formatStatValidationError(st.validationError))}</div>`
            : !state.isOfficial && st.protected
            ? `<div class="stat-inline-warning">${escapeHtml(t("stats.protected_tools_inline_warning"))}</div>`
            : "";

          const friendlyTitle =
            st.display_name && String(st.display_name).trim().length > 0
              ? st.display_name
              : st.api_name;

          statsListHtml += `
            <div class="${cardClasses}" data-stat-api="${escapeHtml(st.api_name)}" data-stat-protected="${st.protected ? "1" : "0"}">
              <div class="stat-item-main">
                <div class="stat-item-title select-text">${escapeHtml(friendlyTitle)}</div>
                <div class="stat-item-api select-text">${escapeHtml(t("stats.api_name_label", { name: st.api_name }))}</div>
                <div class="stat-item-badges">
                  <span class="stat-type-badge">${escapeHtml(typeLabel)}</span>
                  ${boundsBadgeHtml}
                  ${
                    st.increment_only
                      ? `<span class="stat-inc-badge">↑ ${escapeHtml(t("stats.badge_increment_only"))}</span>`
                      : ""
                  }
                  ${
                    st.protected
                      ? `<span class="ach-badge-protected" title="${escapeHtml(statProtTooltip)}">🛡️ ${escapeHtml(t("stats.badge_protected"))}</span>`
                      : ""
                  }
                  <span class="stat-modified-badge" style="${st.isModified ? "" : "display:none;"}">${escapeHtml(t("stats.badge_modified"))}</span>
                </div>
              </div>
              <div class="stat-item-editor">
                ${
                  isReadOnly
                    ? `<div class="stat-readonly-value-box select-text">${escapeHtml(currentFmt)}</div>`
                    : `
                <span class="stat-current-label">${escapeHtml(t("stats.current_value_label", { value: currentFmt }))}</span>
                <input
                  type="text"
                  inputmode="${inputMode}"
                  class="text-input stat-value-input"
                  data-stat-api="${escapeHtml(st.api_name)}"
                  value="${escapeHtml(st.rawValue)}"
                  aria-label="${escapeHtml(friendlyTitle)}"
                  ${st.isReadOnly ? "readonly disabled" : state.busy ? "disabled" : ""}
                />
                <div class="stat-inline-feedback">${inlineFeedbackHtml}</div>
                `
                }
              </div>
            </div>
          `;
        }
      }
      statsListHtml += "</div>";

      tabContentHtml = `
        ${statsPendingBarHtml}
        ${statsToolbarHtml}
        ${statTabsHtml}
        ${statsListHtml}
      `;
    }
  } else if (state.counts.all === 0) {
    tabContentHtml = `
      <div class="state-placeholder">
        <div class="empty-icon">🏆</div>
        <h3>${escapeHtml(t("achievements.no_achievements_title"))}</h3>
        <p>${escapeHtml(t("achievements.no_achievements_desc"))}</p>
      </div>
    `;
  } else {
    const totalCount = state.counts.all;
    const unlockedCount = state.counts.unlocked;
    const percent = totalCount > 0 ? Math.round((unlockedCount / totalCount) * 100) : 0;

    const hasPending = pending.total > 0;
    const pendingSummaryText = hasPending
      ? t("achievements.pending_summary", {
          total: pending.total,
          unlock: pending.toUnlock,
          lock: pending.toLock,
        })
      : t("achievements.pending_none");

    const applyBtnText = state.busy
      ? t("achievements.applying_changes")
      : t("achievements.btn_apply_changes");

    const revealGlobalLabel = state.globalRevealHidden
      ? t("achievements.btn_hide_spoilers")
      : t("achievements.btn_reveal_hidden");

    const progressBoxHtml = `
      <div class="ach-progress-box">
        <div class="ach-progress-labels">
          <span class="ach-progress-text">${escapeHtml(
            t("achievements.progress_fmt", {
              unlocked: unlockedCount,
              total: totalCount,
              percent,
            })
          )}</span>
          <span class="ach-progress-percent">${percent}%</span>
        </div>
        <div class="ach-progress-bar-bg">
          <div class="ach-progress-bar-fill" style="width: ${percent}%;"></div>
        </div>
      </div>
    `;

    const pendingBarHtml = isReadOnly
      ? ""
      : `
      <div class="ach-pending-bar ${hasPending ? "has-changes" : ""}">
        <span class="ach-pending-summary-text">${escapeHtml(pendingSummaryText)}</span>
        <div class="ach-pending-bar-actions">
          <button type="button" class="btn btn-secondary btn-sm ach-act-discard" ${!hasPending || state.busy ? "disabled" : ""}>${escapeHtml(t("achievements.btn_discard_changes"))}</button>
          <button type="button" class="btn btn-primary btn-sm ach-act-apply" ${!hasPending || state.busy ? "disabled" : ""}>${escapeHtml(applyBtnText)}</button>
        </div>
      </div>
    `;

    const toolbarHtml = `
      <div class="ach-toolbar-row">
        <input type="text" class="text-input ach-toolbar-search ach-workspace-search-input" value="${escapeHtml(state.searchQuery)}" placeholder="${escapeHtml(t("achievements.search_placeholder"))}" />
        <div class="ach-toolbar-actions">
          <button type="button" class="btn btn-secondary btn-sm ach-act-reveal-global">${escapeHtml(revealGlobalLabel)}</button>
          ${
            isReadOnly
              ? ""
              : `
          <button type="button" class="btn btn-secondary btn-sm ach-act-select-visible" ${state.busy ? "disabled" : ""}>${escapeHtml(t("achievements.btn_select_all_visible"))}</button>
          <button type="button" class="btn btn-secondary btn-sm ach-act-deselect-visible" ${state.busy ? "disabled" : ""}>${escapeHtml(t("achievements.btn_deselect_all_visible"))}</button>
          `
          }
        </div>
      </div>
    `;

    const filterDefs = [
      { id: "all", label: t("achievements.tab_all"), count: state.counts.all },
      { id: "unlocked", label: t("achievements.tab_unlocked"), count: state.counts.unlocked, cls: "success" },
      { id: "locked", label: t("achievements.tab_locked"), count: state.counts.locked },
      { id: "hidden", label: t("achievements.tab_hidden"), count: state.counts.hidden },
      { id: "protected", label: t("achievements.tab_protected"), count: state.counts.protected },
    ];

    const tabsHtml = `
      <div class="ach-filter-tabs">
        ${filterDefs
          .map(
            (f) => `
            <button type="button" class="ach-tab-btn ${state.filter === f.id ? "active" : ""}" data-ach-filter="${f.id}">
              <span>${escapeHtml(f.label)}</span>
              <span class="ach-tab-badge ${f.cls || ""}">${f.count}</span>
            </button>
          `
          )
          .join("")}
      </div>
    `;

    let listHtml = '<div class="ach-items-list">';
    if (state.visibleItems.length === 0) {
      listHtml += `<div class="state-placeholder"><p>${escapeHtml(t("achievements.no_matching_filter"))}</p></div>`;
    } else {
      for (const item of state.visibleItems) {
        const isOfficialProtected = state.isOfficial && item.protected;
        const checkboxDisabled = state.busy || isOfficialProtected;
        const pendingClass = item.isPending
          ? item.pendingTarget
            ? "is-pending-unlock"
            : "is-pending-lock"
          : "";
        const rowClasses = [
          "ach-item-editable",
          isReadOnly ? "ach-item-readonly" : "",
          item.effectiveUnlocked ? "unlocked" : "locked",
          pendingClass,
          isOfficialProtected ? "is-official-protected" : "",
        ]
          .filter(Boolean)
          .join(" ");

        const iconUrl = item.effectiveUnlocked
          ? item.icon || item.icon_gray
          : item.icon_gray || item.icon;
        const iconHtml = iconUrl
          ? `<img src="${escapeHtml(iconUrl)}" alt="" class="${item.effectiveUnlocked ? "" : "ach-img-grayscale"}" loading="lazy" />`
          : buildAchievementFallbackIconSvg(item.effectiveUnlocked);

        const protectedTooltip = state.isOfficial
          ? t("achievements.protected_tooltip_official")
          : t("achievements.protected_tooltip_tools");

        const badges = [];
        if (item.hidden) {
          badges.push(`<span class="ach-badge-hidden">${escapeHtml(t("achievements.badge_hidden"))}</span>`);
        }
        if (item.protected) {
          badges.push(
            `<span class="ach-badge-protected" title="${escapeHtml(protectedTooltip)}">🛡️ ${escapeHtml(t("achievements.badge_protected"))}</span>`
          );
        }
        if (item.isPending) {
          badges.push(
            item.pendingTarget
              ? `<span class="ach-badge-pending-unlock">+ ${escapeHtml(t("achievements.badge_pending_unlock"))}</span>`
              : `<span class="ach-badge-pending-lock">- ${escapeHtml(t("achievements.badge_pending_lock"))}</span>`
          );
        }

        const titleAndDescHtml = item.spoilerMasked
          ? `
            <div class="ach-spoiler-box">
              <div class="ach-name">${escapeHtml(t("achievements.spoiler_hidden_title"))}</div>
              <div class="ach-desc">${escapeHtml(t("achievements.spoiler_hidden_desc"))}</div>
              <button type="button" class="ach-spoiler-btn" data-spoiler-api="${escapeHtml(item.name)}">${escapeHtml(t("achievements.btn_reveal_one"))}</button>
            </div>
          `
          : `
            <div class="ach-name select-text">${escapeHtml(item.display_name || item.name)}</div>
            <div class="ach-desc select-text">${escapeHtml(item.description || (item.hidden ? t("achievements.hidden_revealed_no_desc") : ""))}</div>
            ${
              item.hidden && !item.unlocked && !state.globalRevealHidden
                ? `<button type="button" class="ach-spoiler-btn" data-spoiler-api="${escapeHtml(item.name)}">${escapeHtml(t("achievements.btn_hide_one"))}</button>`
                : ""
            }
          `;

        const unlockDateStr =
          item.unlocked && item.unlock_time ? formatAchievementUnlockDate(item.unlock_time) : "";

        let progressActionsHtml = "";
        if (item.progressBar && item.progress && item.progress.stat_name) {
          if (isReadOnly) {
            progressActionsHtml = `
              <div class="ach-progress-actions">
                <button type="button" class="ach-progress-action-btn ach-act-focus-stat" data-focus-stat="${escapeHtml(item.progress.stat_name)}">${escapeHtml(t("stats.btn_view_stat"))}</button>
              </div>
            `;
          } else {
            const ft = item.fillTarget || { eligible: false, reason: "not_found" };
            const fillDisabled = state.busy || !ft.eligible;
            const disabledTitle = fillDisabled ? formatFillTargetDisabledReason(ft) : "";
            progressActionsHtml = `
              <div class="ach-progress-actions">
                <button type="button" class="ach-progress-action-btn ach-act-fill-target" data-fill-target-ach="${escapeHtml(item.name)}" ${fillDisabled ? "disabled" : ""} ${disabledTitle ? `title="${escapeHtml(disabledTitle)}"` : ""}>${escapeHtml(t("stats.btn_fill_target"))}</button>
                <button type="button" class="ach-progress-action-btn ach-act-focus-stat" data-focus-stat="${escapeHtml(item.progress.stat_name)}">${escapeHtml(t("stats.btn_view_stat"))}</button>
              </div>
            `;
          }
        }

        const progressHtml = item.progressBar
          ? `
            <div class="ach-item-progress-wrap">
              <div class="ach-item-progress-header">
                <span>${escapeHtml(
                  t("achievements.progress_stat_label", {
                    current: item.progressBar.current,
                    max: item.progressBar.max,
                  })
                )}</span>
                <span>${item.progressBar.percent}%</span>
              </div>
              <div class="ach-item-progress-track">
                <div class="ach-item-progress-fill" style="width: ${item.progressBar.percent}%;"></div>
              </div>
              ${progressActionsHtml}
            </div>
          `
          : "";

        const leadControlHtml = isReadOnly
          ? `<span class="ach-readonly-status-pill ${item.unlocked ? "unlocked" : "locked"}">${escapeHtml(item.unlocked ? t("achievements.status_unlocked") : t("achievements.status_locked"))}</span>`
          : `<div class="ach-item-checkbox-wrap">
              <input type="checkbox" class="ach-item-checkbox" data-toggle-api="${escapeHtml(item.name)}" ${item.effectiveUnlocked ? "checked" : ""} ${checkboxDisabled ? "disabled" : ""} aria-label="${escapeHtml(item.spoilerMasked ? t("achievements.spoiler_hidden_title") : item.display_name || item.name)}" />
            </div>`;

        listHtml += `
          <div class="${rowClasses}" data-ach-api="${escapeHtml(item.name)}">
            ${leadControlHtml}
            <div class="ach-icon-box">${iconHtml}</div>
            <div class="ach-item-body">
              <div class="ach-item-top-line">
                ${badges.join("")}
              </div>
              ${titleAndDescHtml}
              ${progressHtml}
              ${
                unlockDateStr
                  ? `<div class="ach-item-meta-row"><span class="ach-unlock-date">${escapeHtml(unlockDateStr)}</span></div>`
                  : ""
              }
            </div>
          </div>
        `;
      }
    }
    listHtml += "</div>";

    tabContentHtml = `
      ${progressBoxHtml}
      ${pendingBarHtml}
      ${toolbarHtml}
      ${tabsHtml}
      ${listHtml}
    `;
  }

  hostEl.innerHTML = `
    ${headerHtml}
    ${bannersHtml}
    ${subtabsHtml}
    ${tabContentHtml}
  `;

  // Bind safe image fallbacks without inline JS string interpolation
  hostEl.querySelectorAll(".ach-icon-box img").forEach((img) => {
    img.addEventListener("error", () => {
      const box = img.parentElement;
      if (box) {
        const isUnlocked = !img.classList.contains("ach-img-grayscale");
        box.innerHTML = buildAchievementFallbackIconSvg(isUnlocked);
      }
    });
  });

  // Header events
  bindRefreshButtons();

  hostEl.querySelector(".ach-act-reset-stats")?.addEventListener("click", () => {
    executeResetAllStats(controller, hostEl, context);
  });

  // Workspace sub-tab switcher
  hostEl.querySelectorAll("[data-workspace-tab]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const tab = btn.getAttribute("data-workspace-tab") || "achievements";
      if (typeof controller.setActiveTab === "function") {
        controller.setActiveTab(tab);
        renderAchievementsWorkspace(hostEl, controller, context);
      }
    });
  });

  // Achievements sub-tab events
  const searchInput = hostEl.querySelector(".ach-workspace-search-input");
  if (searchInput) {
    searchInput.addEventListener("input", (e) => {
      controller.setSearchQuery(e.target.value);
      renderAchievementsWorkspace(hostEl, controller, context);
    });
    if (wasAchSearchFocused) {
      searchInput.focus();
      if (prevSelStart !== null && prevSelEnd !== null && typeof searchInput.setSelectionRange === "function") {
        searchInput.setSelectionRange(prevSelStart, prevSelEnd);
      }
    }
  }

  hostEl.querySelector(".ach-act-reveal-global")?.addEventListener("click", () => {
    controller.toggleGlobalRevealHidden();
    renderAchievementsWorkspace(hostEl, controller, context);
  });

  hostEl.querySelector(".ach-act-select-visible")?.addEventListener("click", () => {
    controller.selectAllVisible();
    renderAchievementsWorkspace(hostEl, controller, context);
  });

  hostEl.querySelector(".ach-act-deselect-visible")?.addEventListener("click", () => {
    controller.deselectAllVisible();
    renderAchievementsWorkspace(hostEl, controller, context);
  });

  hostEl.querySelector(".ach-act-discard")?.addEventListener("click", () => {
    controller.discardPendingChanges();
    renderAchievementsWorkspace(hostEl, controller, context);
  });

  hostEl.querySelector(".ach-act-apply")?.addEventListener("click", () => {
    executeApplyAchievements(controller, hostEl, context);
  });

  hostEl.querySelectorAll("[data-ach-filter]").forEach((btn) => {
    btn.addEventListener("click", () => {
      controller.setFilter(btn.getAttribute("data-ach-filter") || "all");
      renderAchievementsWorkspace(hostEl, controller, context);
    });
  });

  hostEl.querySelectorAll("[data-spoiler-api]").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      const apiName = btn.getAttribute("data-spoiler-api");
      controller.toggleAchievementSpoiler(apiName);
      renderAchievementsWorkspace(hostEl, controller, context);
    });
  });

  hostEl.querySelectorAll("[data-toggle-api]").forEach((checkbox) => {
    checkbox.addEventListener("change", () => {
      const apiName = checkbox.getAttribute("data-toggle-api");
      const res = controller.toggleAchievement(apiName);
      if (res && res.warning === "tools_protected_live_may_reject") {
        showToast(t("achievements.protected_tools_warning_toast"), "warning");
      }
      renderAchievementsWorkspace(hostEl, controller, context);
    });
  });

  // Progress bar integration buttons
  hostEl.querySelectorAll("[data-fill-target-ach]").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      const achApi = btn.getAttribute("data-fill-target-ach");
      if (typeof controller.prepareFillTargetForAchievement !== "function") return;
      const res = controller.prepareFillTargetForAchievement(achApi);
      if (res && res.prepared) {
        const stItem = controller.getState().stats.find((s) => s.api_name === res.statName);
        const statLabel = (stItem && stItem.display_name) || res.statName;
        showToast(
          t("stats.fill_target_prepared_toast", {
            stat: statLabel,
            target: res.targetValue,
          }),
          "info"
        );
        if (res.warning === "tools_protected_live_may_reject") {
          showToast(t("stats.protected_tools_warning_toast"), "warning");
        }
        renderAchievementsWorkspace(hostEl, controller, context);
      }
    });
  });

  hostEl.querySelectorAll("[data-focus-stat]").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      const statApi = btn.getAttribute("data-focus-stat");
      if (typeof controller.focusStatInStatsTab !== "function") return;
      controller.focusStatInStatsTab(statApi);
      renderAchievementsWorkspace(hostEl, controller, context);
    });
  });

  // Stats sub-tab events
  const statsSearchInput = hostEl.querySelector(".stats-workspace-search-input");
  if (statsSearchInput) {
    statsSearchInput.addEventListener("input", (e) => {
      controller.setStatSearchQuery(e.target.value);
      renderAchievementsWorkspace(hostEl, controller, context);
    });
    if (wasStatsSearchFocused) {
      statsSearchInput.focus();
      if (
        prevSelStart !== null &&
        prevSelEnd !== null &&
        typeof statsSearchInput.setSelectionRange === "function"
      ) {
        statsSearchInput.setSelectionRange(prevSelStart, prevSelEnd);
      }
    }
  }

  hostEl.querySelectorAll("[data-stat-filter]").forEach((btn) => {
    btn.addEventListener("click", () => {
      controller.setStatFilter(btn.getAttribute("data-stat-filter") || "all");
      renderAchievementsWorkspace(hostEl, controller, context);
    });
  });

  hostEl.querySelector(".stats-act-discard")?.addEventListener("click", () => {
    controller.discardPendingStatChanges();
    renderAchievementsWorkspace(hostEl, controller, context);
  });

  hostEl.querySelector(".stats-act-apply")?.addEventListener("click", () => {
    executeApplyStats(controller, hostEl, context);
  });

  // In-place stat input updates (NEVER destroy focused input while user types)
  hostEl.querySelectorAll(".stat-value-input").forEach((inputEl) => {
    inputEl.addEventListener("input", (e) => {
      const apiName = inputEl.getAttribute("data-stat-api");
      if (!apiName || typeof controller.setStatValue !== "function") return;
      const res = controller.setStatValue(apiName, e.target.value);
      const cardEl = inputEl.closest(".stat-item-card");
      const nextState = controller.getState();

      if (cardEl) {
        const isInvalid = !res.ok;
        const isModified = Boolean(res.ok && !res.neutralized);
        cardEl.classList.toggle("is-invalid", isInvalid);
        cardEl.classList.toggle("is-modified", isModified);

        const modBadge = cardEl.querySelector(".stat-modified-badge");
        if (modBadge) {
          modBadge.style.display = isModified ? "" : "none";
        }

        const feedbackEl = cardEl.querySelector(".stat-inline-feedback");
        if (feedbackEl) {
          feedbackEl.textContent = "";
          if (isInvalid) {
            const errDiv = document.createElement("div");
            errDiv.className = "stat-inline-error";
            errDiv.textContent = formatStatValidationError(res);
            feedbackEl.appendChild(errDiv);
          } else if (!nextState.isOfficial && cardEl.getAttribute("data-stat-protected") === "1") {
            const warnDiv = document.createElement("div");
            warnDiv.className = "stat-inline-warning";
            warnDiv.textContent = t("stats.protected_tools_inline_warning");
            feedbackEl.appendChild(warnDiv);
          }
        }

        if (
          res.ok &&
          res.warning === "tools_protected_live_may_reject" &&
          !cardEl.dataset.protectedWarned
        ) {
          cardEl.dataset.protectedWarned = "1";
          showToast(t("stats.protected_tools_warning_toast"), "warning");
        }
      }

      // Update sticky Stats pending bar in-place
      const ps = nextState.statsPendingSummary || { total: 0, errorCount: 0, hasErrors: false };
      const barEl = hostEl.querySelector(".stats-pending-bar");
      const sumEl = hostEl.querySelector(".stats-pending-summary-text");
      const discardBtn = hostEl.querySelector(".stats-act-discard");
      const applyBtn = hostEl.querySelector(".stats-act-apply");
      const hasAny = ps.total > 0 || ps.errorCount > 0;

      if (barEl) barEl.classList.toggle("has-changes", hasAny);
      if (sumEl) {
        sumEl.textContent = ps.hasErrors
          ? t("stats.pending_summary_with_errors", { total: ps.total, errors: ps.errorCount })
          : ps.total > 0
          ? t("stats.pending_summary", { total: ps.total })
          : t("stats.pending_none");
      }
      if (discardBtn) discardBtn.disabled = !hasAny || nextState.busy;
      if (applyBtn) applyBtn.disabled = ps.total === 0 || ps.hasErrors || nextState.busy;

      // Update Stats sub-tab badge in-place
      const subDot = hostEl.querySelector(".stats-subtab-pending-dot");
      if (subDot) {
        const badgeCount = ps.total + ps.errorCount;
        subDot.textContent = String(badgeCount);
        subDot.style.display = badgeCount > 0 ? "" : "none";
        subDot.classList.toggle("has-error", ps.hasErrors);
      }

      // Update Modified filter counter in-place
      const modCountBadge = hostEl.querySelector('[data-stat-filter="modified"] .ach-tab-badge');
      if (modCountBadge && nextState.statCounts) {
        modCountBadge.textContent = String(nextState.statCounts.modified);
      }
    });
  });

  // Auto-scroll and focus stat navigated from Achievements progress bar
  if (activeTab === "stats" && state.focusedStatName) {
    const targetCard = Array.from(hostEl.querySelectorAll(".stat-item-card")).find(
      (el) => el.getAttribute("data-stat-api") === state.focusedStatName
    );
    if (targetCard) {
      if (typeof targetCard.scrollIntoView === "function") {
        targetCard.scrollIntoView({ behavior: "smooth", block: "center" });
      }
      const targetInput = targetCard.querySelector(".stat-value-input");
      if (targetInput && !targetInput.disabled && !targetInput.readOnly) {
        targetInput.focus();
      }
    }
    if (typeof controller.clearFocusedStat === "function") {
      controller.clearFocusedStat();
    }
  }
}

async function executeApplyStats(controller, hostEl, context = {}) {
  if (!controller || typeof controller.getPendingStatsPayload !== "function") return;
  const st = controller.getState();
  const statsPending = controller.getPendingStatsPayload();
  if (st.busy || !st.game || statsPending.total === 0 || statsPending.hasErrors) return;

  // Re-check live Steam status at save time (edge case: Steam opened/closed during edit)
  let runtimeStatus = {
    steam_running: st.steamRunning,
    is_game_running: st.isGameRunning,
  };
  try {
    const rt = await invokeBackend("check_achievements_runtime_status", {
      appId: st.game.app_id,
    });
    if (rt && typeof rt === "object") {
      runtimeStatus = rt;
      controller.setRuntimeStatus(rt);
    }
  } catch (_) {}

  const pre = controller.evaluateStatsSavePreconditions({
    steamRunning: runtimeStatus.steam_running,
    confirmed: false,
  });

  if (pre.action === "noop" || pre.action === "validation_error") return;

  if (pre.action === "block_official_offline") {
    showToast(t("achievements.official_offline_desc"), "warning");
    renderAchievementsWorkspace(hostEl, controller, context);
    return;
  }

  const doCommit = async (officialConfirmed) => {
    const current = controller.getState();
    const payload = controller.getPendingStatsPayload();
    if (!current.game || payload.total === 0 || payload.hasErrors) return;

    controller.setBusy(true);
    renderAchievementsWorkspace(hostEl, controller, context);

    try {
      const { steamDir, vaultDir } = getEffectiveSteamAndVaultDirs();
      const currentLang = typeof getLocale === "function" ? getLocale() : "pt-BR";
      const res = await invokeBackend("apply_game_stats", {
        req: {
          app_id: current.game.app_id,
          changes: payload.changes,
          official_confirmed: Boolean(officialConfirmed),
          steam_dir: steamDir || null,
          vault_dir: vaultDir || null,
          lang: currentLang,
        },
      });

      controller.applyStatsSaveResult(res);
      renderAchievementsWorkspace(hostEl, controller, context);

      if (!res) {
        showToast(t("common.unknown_error"), "error");
        return;
      }

      if (res.outcome === "SavedLive") {
        let msg = t("stats.result_saved_live");
        if (res.cloud_sync_status === "synced") {
          msg += ` ${t("achievements.result_cloud_synced")}`;
        } else if (res.cloud_sync_status === "failed") {
          msg = `${msg} ${t("achievements.result_cloud_failed", { error: res.cloud_sync_error || "" })}`;
          showToast(msg, "warning");
          return;
        } else if (res.cloud_sync_status === "not_connected" && res.vault_synced) {
          msg += ` ${t("achievements.result_vault_only")}`;
        }
        showToast(msg, "success");
      } else if (res.outcome === "SavedToFile") {
        let msg = t("stats.result_saved_offline");
        if (res.cloud_sync_status === "synced") {
          msg += ` ${t("achievements.result_cloud_synced")}`;
        } else if (res.cloud_sync_status === "failed") {
          msg = `${msg} ${t("achievements.result_cloud_failed", { error: res.cloud_sync_error || "" })}`;
          showToast(msg, "warning");
          return;
        } else if (res.cloud_sync_status === "not_connected" && res.vault_synced) {
          msg += ` ${t("achievements.result_vault_only")}`;
        }
        showToast(msg, "success");
      } else if (res.outcome === "LivePartialReject") {
        const msg = t("stats.result_partial_reject", {
          applied: res.applied_count || 0,
          rejected: (res.rejected_stats || []).length,
        });
        showToast(msg, "warning");
      } else if (res.outcome === "LiveRejected") {
        showToast(res.message || t("stats.result_live_rejected"), "error");
      } else if (res.outcome === "OfficialOfflineBlocked") {
        showToast(t("achievements.official_offline_desc"), "warning");
      } else {
        showToast(res.error || res.message || t("common.unknown_error"), "error");
      }
    } catch (err) {
      controller.setBusy(false);
      renderAchievementsWorkspace(hostEl, controller, context);
      showToast(String(err), "error");
    }
  };

  const gameName = st.game.name || `AppID ${st.game.app_id}`;
  const summaryLines = pre.summary.items.map((item) =>
    t("stats.confirm_change_line", {
      name: item.display_name || item.api_name,
      before: formatStatDisplayNumber(item.stat_type, item.previous_value),
      after: formatStatDisplayNumber(item.stat_type, item.new_value),
    })
  );
  const summaryHeader = t("stats.confirm_summary_header", { count: pre.summary.total });
  const runningNote = runtimeStatus.is_game_running
    ? ` ${t("achievements.game_running_warning")}`
    : "";

  if (pre.action === "require_official_confirm") {
    openOfficialStatsConfirmModal({
      title: t("stats.confirm_title_official"),
      gameName,
      description: t("stats.confirm_desc_official", { game: gameName }),
      warning: `${t("stats.confirm_warning_official")}${runningNote}`,
      summaryHeader,
      summaryLines,
      confirmLabel: t("stats.confirm_btn_official"),
      onConfirm: () => {
        doCommit(true);
      },
      onCancel: () => {},
    });
    return;
  }

  if (pre.action === "require_tools_confirm") {
    const isLive = pre.mode === "live";
    openOfficialStatsConfirmModal({
      title: t("stats.confirm_title_tools"),
      gameName,
      description: isLive
        ? t("stats.confirm_desc_tools_live", { game: gameName })
        : t("stats.confirm_desc_tools_offline", { game: gameName }),
      warning: `${isLive ? t("stats.confirm_warning_tools_live") : t("stats.confirm_warning_tools_offline")}${runningNote}`,
      summaryHeader,
      summaryLines,
      confirmLabel: t("stats.confirm_btn_tools"),
      onConfirm: () => {
        doCommit(false);
      },
      onCancel: () => {},
    });
    return;
  }

  await doCommit(false);
}

async function executeResetAllStats(controller, hostEl, context = {}) {
  if (!controller || typeof controller.evaluateResetPreconditions !== "function") return;
  const st = controller.getState();
  if (st.busy || !st.game) return;

  // Re-check Steam status at trigger time
  let runtimeStatus = {
    steam_running: st.steamRunning,
    is_game_running: st.isGameRunning,
  };
  try {
    const rt = await invokeBackend("check_achievements_runtime_status", {
      appId: st.game.app_id,
    });
    if (rt && typeof rt === "object") {
      runtimeStatus = rt;
      controller.setRuntimeStatus(rt);
    }
  } catch (_) {}

  const pre = controller.evaluateResetPreconditions({
    steamRunning: runtimeStatus.steam_running,
    confirmed: false,
  });

  if (pre.action === "block_official_offline") {
    showToast(t("reset_stats.official_offline_blocked"), "warning");
    renderAchievementsWorkspace(hostEl, controller, context);
    return;
  }

  const gameName = st.game.name || `AppID ${st.game.app_id}`;
  openResetAllStatsModal({
    gameName,
    isOfficial: st.isOfficial,
    steamRunning: runtimeStatus.steam_running,
    isGameRunning: runtimeStatus.is_game_running,
    hasUnsaved: controller.hasUnsavedChanges(),
    onConfirm: async ({ achievementsToo }) => {
      // Re-validate Steam status right before invoking (edge case: Steam closed while modal was open)
      let latestRt = runtimeStatus;
      try {
        const rt2 = await invokeBackend("check_achievements_runtime_status", {
          appId: st.game.app_id,
        });
        if (rt2 && typeof rt2 === "object") {
          latestRt = rt2;
          controller.setRuntimeStatus(rt2);
        }
      } catch (_) {}

      const finalPre = controller.evaluateResetPreconditions({
        steamRunning: latestRt.steam_running,
        confirmed: true,
        achievementsToo: Boolean(achievementsToo),
      });
      if (finalPre.action === "block_official_offline") {
        showToast(t("reset_stats.official_offline_blocked"), "warning");
        renderAchievementsWorkspace(hostEl, controller, context);
        return;
      }

      controller.setBusy(true);
      renderAchievementsWorkspace(hostEl, controller, context);

      try {
        const { steamDir, vaultDir } = getEffectiveSteamAndVaultDirs();
        const currentLang = typeof getLocale === "function" ? getLocale() : "pt-BR";
        const res = await invokeBackend("reset_game_stats", {
          req: {
            app_id: st.game.app_id,
            achievements_too: Boolean(achievementsToo),
            official_confirmed: Boolean(st.isOfficial),
            steam_dir: steamDir || null,
            vault_dir: vaultDir || null,
            lang: currentLang,
          },
        });

        controller.applyResetResult(res);
        renderAchievementsWorkspace(hostEl, controller, context);

        if (!res) {
          showToast(t("common.unknown_error"), "error");
          return;
        }

        if (res.outcome === "SavedLive") {
          let msg = achievementsToo
            ? t("reset_stats.result_live_with_achs")
            : t("reset_stats.result_live_stats_only");
          if (res.cloud_sync_status === "synced") {
            msg += ` ${t("achievements.result_cloud_synced")}`;
          } else if (res.cloud_sync_status === "failed") {
            msg = `${msg} ${t("achievements.result_cloud_failed", { error: res.cloud_sync_error || "" })}`;
            showToast(msg, "warning");
            return;
          } else if (res.cloud_sync_status === "not_connected" && res.vault_synced) {
            msg += ` ${t("achievements.result_vault_only")}`;
          }
          showToast(msg, "success");
        } else if (res.outcome === "SavedToFile") {
          let msg = achievementsToo
            ? t("reset_stats.result_offline_with_achs")
            : t("reset_stats.result_offline_stats_only");
          if (res.cloud_sync_status === "synced") {
            msg += ` ${t("achievements.result_cloud_synced")}`;
          } else if (res.cloud_sync_status === "failed") {
            msg = `${msg} ${t("achievements.result_cloud_failed", { error: res.cloud_sync_error || "" })}`;
            showToast(msg, "warning");
            return;
          } else if (res.cloud_sync_status === "not_connected" && res.vault_synced) {
            msg += ` ${t("achievements.result_vault_only")}`;
          }
          showToast(msg, "success");
        } else if (res.outcome === "LiveRejected") {
          showToast(res.message || t("reset_stats.result_rejected"), "error");
        } else if (res.outcome === "OfficialOfflineBlocked") {
          showToast(t("reset_stats.official_offline_blocked"), "warning");
        } else {
          showToast(res.error || res.message || t("common.unknown_error"), "error");
        }
      } catch (err) {
        controller.setBusy(false);
        renderAchievementsWorkspace(hostEl, controller, context);
        showToast(String(err), "error");
      }
    },
    onCancel: () => {},
  });
}

async function executeApplyAchievements(controller, hostEl, context = {}) {
  if (!controller) return;
  const st = controller.getState();
  if (st.busy || !st.game || !controller.hasUnsavedAchievementChanges()) return;

  // Re-check live Steam status at save time (edge case: Steam opened/closed during edit)
  let runtimeStatus = {
    steam_running: st.steamRunning,
    is_game_running: st.isGameRunning,
  };
  try {
    const rt = await invokeBackend("check_achievements_runtime_status", {
      appId: st.game.app_id,
    });
    if (rt && typeof rt === "object") {
      runtimeStatus = rt;
      controller.setRuntimeStatus(rt);
    }
  } catch (_) {}

  const pre = controller.evaluateSavePreconditions({
    steamRunning: runtimeStatus.steam_running,
    officialConfirmed: false,
  });

  if (pre.action === "noop") return;

  if (pre.action === "block_official_offline") {
    showToast(t("achievements.official_offline_desc"), "warning");
    renderAchievementsWorkspace(hostEl, controller, context);
    return;
  }

  const doCommit = async (officialConfirmed) => {
    const current = controller.getState();
    const payload = controller.getPendingPayload();
    if (!current.game || payload.total === 0) return;

    controller.setBusy(true);
    renderAchievementsWorkspace(hostEl, controller, context);

    try {
      const { steamDir, vaultDir } = getEffectiveSteamAndVaultDirs();
      const currentLang = typeof getLocale === "function" ? getLocale() : "pt-BR";
      const res = await invokeBackend("apply_game_achievements", {
        req: {
          app_id: current.game.app_id,
          changes: payload.changes,
          official_confirmed: Boolean(officialConfirmed),
          steam_dir: steamDir || null,
          vault_dir: vaultDir || null,
          lang: currentLang,
        },
      });

      controller.applySaveResult(res);
      renderAchievementsWorkspace(hostEl, controller, context);

      if (!res) {
        showToast(t("common.unknown_error"), "error");
        return;
      }

      if (res.outcome === "SavedLive") {
        let msg = t("achievements.result_saved_live");
        if (res.cloud_sync_status === "synced") {
          msg += ` ${t("achievements.result_cloud_synced")}`;
        } else if (res.cloud_sync_status === "failed") {
          msg = `${msg} ${t("achievements.result_cloud_failed", { error: res.cloud_sync_error || "" })}`;
          showToast(msg, "warning");
          return;
        } else if (res.cloud_sync_status === "not_connected" && res.vault_synced) {
          msg += ` ${t("achievements.result_vault_only")}`;
        }
        showToast(msg, "success");
      } else if (res.outcome === "SavedToFile") {
        let msg = t("achievements.result_saved_offline");
        if (res.cloud_sync_status === "synced") {
          msg += ` ${t("achievements.result_cloud_synced")}`;
        } else if (res.cloud_sync_status === "failed") {
          msg = `${msg} ${t("achievements.result_cloud_failed", { error: res.cloud_sync_error || "" })}`;
          showToast(msg, "warning");
          return;
        } else if (res.cloud_sync_status === "not_connected" && res.vault_synced) {
          msg += ` ${t("achievements.result_vault_only")}`;
        }
        showToast(msg, "success");
      } else if (res.outcome === "LivePartialReject") {
        const msg = t("achievements.result_partial_reject", {
          applied: res.applied_count || 0,
          rejected: (res.rejected_achievements || []).length,
        });
        showToast(msg, "warning");
      } else if (res.outcome === "LiveRejected") {
        showToast(res.message || t("achievements.result_live_rejected"), "error");
      } else if (res.outcome === "OfficialOfflineBlocked") {
        showToast(t("achievements.official_offline_desc"), "warning");
      } else {
        showToast(res.error || res.message || t("common.unknown_error"), "error");
      }
    } catch (err) {
      controller.setBusy(false);
      renderAchievementsWorkspace(hostEl, controller, context);
      showToast(String(err), "error");
    }
  };

  if (pre.action === "require_official_confirm") {
    openOfficialStatsConfirmModal({
      gameName: st.game.name || `AppID ${st.game.app_id}`,
      toUnlock: pre.summary.toUnlock,
      toLock: pre.summary.toLock,
      onConfirm: () => {
        doCommit(true);
      },
      onCancel: () => {},
    });
    return;
  }

  if (pre.action === "require_tools_confirm") {
    const gameName = st.game.name || `AppID ${st.game.app_id}`;
    const isLive = pre.mode === "live";
    openOfficialStatsConfirmModal({
      title: t("achievements.tools_confirm_title"),
      gameName,
      description: isLive
        ? t("achievements.tools_confirm_desc_live", { game: gameName })
        : t("achievements.tools_confirm_desc_offline", { game: gameName }),
      warning: isLive
        ? t("achievements.tools_confirm_warning_live")
        : t("achievements.tools_confirm_warning_offline"),
      toUnlock: pre.summary.toUnlock,
      toLock: pre.summary.toLock,
      confirmLabel: t("achievements.tools_confirm_btn"),
      onConfirm: () => {
        doCommit(false);
      },
      onCancel: () => {},
    });
    return;
  }

  await doCommit(false);
}

function renderAchPageCloudAccountFilterSelect() {
  const wrap = document.getElementById("ach-page-cloud-account-wrap");
  const select = document.getElementById("ach-page-cloud-account-select");
  if (!wrap || !select) return;

  const accounts = Array.isArray(cloudDiscoveryState && cloudDiscoveryState.accountsFound)
    ? cloudDiscoveryState.accountsFound.map(Number).filter((n) => Number.isFinite(n) && n > 0)
    : [];

  const shouldShow =
    accounts.length > 1 && (achPageOriginFilter === "cloud" || achPageShowAllGames === true);

  if (shouldShow) {
    const effLocal =
      activeLocalSteamAccount || Number(cloudDiscoveryState.activeLocalAccount) || 0;
    const optionsHtml = [
      `<option value="all">${escapeHtml(t("games.cloud_account_all"))}</option>`,
      ...accounts.map((acct) => {
        const label =
          effLocal > 0 && acct === effLocal
            ? t("games.cloud_account_current", { account: acct })
            : t("games.account_badge", { account: acct });
        return `<option value="${acct}">${escapeHtml(label)}</option>`;
      }),
    ].join("");
    select.innerHTML = optionsHtml;
    select.value = selectedCloudAccountFilter;
    wrap.style.display = "flex";
  } else {
    wrap.style.display = "none";
  }
}

function openCloudOnlyGameInAchievementsPage(game) {
  if (!game) return;

  const gameAcct = Number(game.cloud_account_id || game.account_id) || 0;
  const accounts = Array.isArray(cloudDiscoveryState && cloudDiscoveryState.accountsFound)
    ? cloudDiscoveryState.accountsFound.map(Number).filter((n) => Number.isFinite(n) && n > 0)
    : [];
  if (
    gameAcct > 0 &&
    accounts.length > 1 &&
    selectedCloudAccountFilter !== "all" &&
    String(selectedCloudAccountFilter) !== String(gameAcct)
  ) {
    selectedCloudAccountFilter = String(gameAcct);
  }

  // Activate dedicated "Na Nuvem" filter without modifying achPageShowAllGames (AC-02 / AC-03)
  achPageOriginFilter = "cloud";
  const originBtns = document.querySelectorAll("#ach-page-origin-toggle .ach-origin-toggle-btn");
  originBtns.forEach((b) => {
    const isCloudBtn = b.getAttribute("data-origin") === "cloud";
    b.classList.toggle("active", isCloudBtn);
  });

  // Clear sidebar search if current text would filter out the target game
  const trimmedSearch = String(achPageGameSearch || "").trim().toLowerCase();
  if (trimmedSearch) {
    const gName = String(game.name || "").toLowerCase();
    const gId = String(game.app_id || "").toLowerCase();
    if (!gName.includes(trimmedSearch) && !gId.includes(trimmedSearch)) {
      achPageGameSearch = "";
      const searchInput = document.getElementById("ach-page-game-search");
      if (searchInput) searchInput.value = "";
    }
  }

  if (typeof navigateToPage === "function") {
    navigateToPage("achievements");
  }

  achPageSelectedGame = game;
  renderAchPageCloudAccountFilterSelect();
  renderAchievementsPageGamesList();

  const emptyEl = document.getElementById("ach-page-empty-selection");
  const wsEl = document.getElementById("ach-page-workspace");
  if (emptyEl) emptyEl.style.display = "none";
  if (wsEl) wsEl.style.display = "flex";

  const ctx = {
    mode: "page",
    isCloudOnly: true,
    onReload: (force) =>
      loadAchievementsIntoWorkspace(game, pageAchievementsController, wsEl, ctx, force),
  };
  loadAchievementsIntoWorkspace(game, pageAchievementsController, wsEl, ctx, false);
}
window.openCloudOnlyGameInAchievementsPage = openCloudOnlyGameInAchievementsPage;

async function loadAchievementsIntoWorkspace(game, controller, hostEl, context = {}, forceLiveFetch = false) {
  if (!game || !hostEl || !controller) return;

  const reqSeq = context.mode === "modal" ? ++achModalLoadSeq : ++achPageLoadSeq;
  if (context.mode === "page") {
    achPagePendingLangReload = false;
  }
  const isCloudOnly = isCloudOnlyGameHelper(game);
  const effectiveContext = { ...context, isCloudOnly };

  if (context.mode === "modal") achModalLoading = true;
  else achPageLoading = true;
  renderAchievementsWorkspace(hostEl, controller, { ...effectiveContext, loading: true });

  try {
    const { steamDir, vaultDir } = getEffectiveSteamAndVaultDirs();
    const currentLang = typeof getLocale === "function" ? getLocale() : "pt-BR";
    let res;
    if (isCloudOnly) {
      const acctId = Number(game.cloud_account_id || game.account_id) || 0;
      res = await invokeBackend("get_cloud_only_achievements", {
        appId: game.app_id,
        accountId: acctId > 0 ? acctId : null,
        steamDir: steamDir || null,
        vaultDir: vaultDir || null,
        lang: currentLang,
        forceRefresh: Boolean(forceLiveFetch),
      });
    } else {
      res = await invokeBackend("get_game_achievements_manager", {
        appId: game.app_id,
        steamDir: steamDir || null,
        vaultDir: vaultDir || null,
        lang: currentLang,
        forceLiveFetch: Boolean(forceLiveFetch),
      });
    }

    const activeSeq = context.mode === "modal" ? achModalLoadSeq : achPageLoadSeq;
    if (reqSeq !== activeSeq) return;

    if (context.mode === "modal") achModalLoading = false;
    else achPageLoading = false;

    if (isCloudOnly && res && res.rate_limited && res.retry_after_ms) {
      if (typeof scheduleCloudRateLimitCooldown === "function") {
        scheduleCloudRateLimitCooldown(res.retry_after_ms, null, {
          reason: "rateLimitExceeded",
        });
      } else if (
        typeof cloudRateLimitCtrl !== "undefined" &&
        cloudRateLimitCtrl &&
        typeof cloudRateLimitCtrl.applyLocalRateLimit === "function"
      ) {
        cloudRateLimitCtrl.applyLocalRateLimit(res.retry_after_ms, {
          reason: "rateLimitExceeded",
        });
      }
      if (typeof updateCloudRateLimitActionControls === "function") {
        updateCloudRateLimitActionControls();
      }
    }

    controller.loadGame(
      game,
      res || {
        schema_status: "error",
        error: t("common.unknown_error"),
        read_only: isCloudOnly,
        cloud_only: isCloudOnly,
      }
    );

    if (context.mode === "modal") {
      const originBadge = document.getElementById("modal-ach-origin-badge");
      const st = controller.getState();
      const isOfficial = st.isOfficial;
      const stCloud = Boolean(st.cloudOnly);
      if (originBadge) {
        originBadge.style.display = "inline-flex";
        originBadge.className = `ach-badge-origin ${stCloud ? "cloud" : isOfficial ? "official" : "tools"}`;
        originBadge.textContent = stCloud
          ? t("achievements.badge_cloud")
          : isOfficial
          ? t("achievements.badge_official")
          : t("achievements.badge_tools");
      }
      const syncWrap = document.getElementById("sync-ach-dropdown-wrapper");
      if (syncWrap) {
        syncWrap.style.display = isOfficial || stCloud ? "none" : "inline-flex";
      }
    }

    renderAchievementsWorkspace(hostEl, controller, { ...effectiveContext, loading: false });
  } catch (err) {
    const activeSeq = context.mode === "modal" ? achModalLoadSeq : achPageLoadSeq;
    if (reqSeq !== activeSeq) return;

    if (context.mode === "modal") achModalLoading = false;
    else achPageLoading = false;
    controller.loadGame(game, {
      schema_status: "error",
      error: String(err),
      read_only: isCloudOnly,
      cloud_only: isCloudOnly,
    });
    renderAchievementsWorkspace(hostEl, controller, { ...effectiveContext, loading: false });
  }
}

function isSameAchievementsGameSelection(a, b) {
  if (!a || !b) return false;
  if (a.catalog_key && b.catalog_key) {
    return String(a.catalog_key) === String(b.catalog_key);
  }
  const sameApp = Number(a.app_id) === Number(b.app_id);
  const aAcct = Number(a.cloud_account_id || a.account_id) || 0;
  const bAcct = Number(b.cloud_account_id || b.account_id) || 0;
  return sameApp && aAcct === bAcct;
}

function reconcileAchievementsSelectedGame(allGames) {
  if (!achPageSelectedGame || !Array.isArray(allGames) || allGames.length === 0) return;
  const prevWasCloud = isCloudOnlyGameHelper(achPageSelectedGame);
  const updatedEntry =
    allGames.find((g) => isSameAchievementsGameSelection(g, achPageSelectedGame)) ||
    allGames.find((g) => Number(g.app_id) === Number(achPageSelectedGame.app_id));
  if (updatedEntry && updatedEntry !== achPageSelectedGame) {
    achPageSelectedGame = updatedEntry;
    const nowIsCloud = isCloudOnlyGameHelper(updatedEntry);
    if (prevWasCloud && !nowIsCloud) {
      const wsEl = document.getElementById("ach-page-workspace");
      if (wsEl && pageAchievementsController) {
        const ctx = {
          mode: "page",
          isCloudOnly: false,
          onReload: (force) =>
            loadAchievementsIntoWorkspace(updatedEntry, pageAchievementsController, wsEl, ctx, force),
        };
        loadAchievementsIntoWorkspace(updatedEntry, pageAchievementsController, wsEl, ctx, false);
      }
    }
  }
}

function getFilteredAchievementsPageGames(allGames) {
  const hiddenAppIds =
    typeof getHiddenAppIdsSet === "function" ? getHiddenAppIdsSet() : null;
  const activeAcct =
    activeLocalSteamAccount ||
    Number((cloudDiscoveryState && cloudDiscoveryState.activeLocalAccount) || 0) ||
    0;
  if (
    window.ChronoAchievementsManager &&
    typeof window.ChronoAchievementsManager.filterCatalogGamesForAchievements === "function"
  ) {
    return window.ChronoAchievementsManager.filterCatalogGamesForAchievements(allGames, {
      originFilter: achPageOriginFilter,
      searchQuery: achPageGameSearch,
      showAllGames: achPageShowAllGames,
      hiddenAppIds,
      cloudAccountFilter: selectedCloudAccountFilter,
      activeAccountId: activeAcct,
    });
  }
  return allGames;
}

function getAchievementsPageEmptyListMessage() {
  if (achPageOriginFilter === "cloud") {
    return appConfig && appConfig.gdrive_connected
      ? t("achievements.cloud_empty_no_games")
      : t("achievements.cloud_empty_not_connected");
  }
  return t("achievements.no_games_matching");
}

function renderAchievementsPageGamesList() {
  renderAchPageCloudAccountFilterSelect();

  const listEl = document.getElementById("ach-page-games-list");
  if (!listEl) return;

  const allGames = gameCatalogStore ? gameCatalogStore.getAllGames() : [];
  reconcileAchievementsSelectedGame(allGames);

  const filtered = getFilteredAchievementsPageGames(allGames);
  if (filtered.length === 0) {
    listEl.innerHTML = `<div class="state-placeholder"><p>${escapeHtml(getAchievementsPageEmptyListMessage())}</p></div>`;
    return;
  }

  listEl.innerHTML = filtered
    .map((g) => {
      const isCloud = isCloudOnlyGameHelper(g);
      const isOff = !isCloud && String(g.origin || "").toLowerCase() === "official";
      const isSelected = isSameAchievementsGameSelection(achPageSelectedGame, g);
      const badgeCls = isCloud ? "cloud" : isOff ? "official" : "tools";
      const badgeText = isCloud
        ? t("achievements.badge_cloud")
        : isOff
        ? t("achievements.badge_official")
        : t("achievements.badge_tools");
      const notInstalledHtml =
        !g.is_installed && !isCloud
          ? `<span class="ach-badge-not-installed">${escapeHtml(t("games.badge_not_installed"))}</span>`
          : "";
      const thumbHtml = g.cover_url
        ? `<img class="ach-page-game-thumb" src="${escapeHtml(g.cover_url)}" alt="" loading="lazy" />`
        : `<div class="ach-page-game-thumb-fallback" aria-hidden="true">🎮</div>`;
      const rowKey = g.catalog_key ? String(g.catalog_key) : String(g.app_id);

      return `
        <button type="button" class="ach-page-game-row ${isSelected ? "selected" : ""}" data-ach-game-appid="${g.app_id}" data-ach-game-key="${escapeHtml(rowKey)}">
          ${thumbHtml}
          <div class="ach-page-game-info">
            <span class="ach-page-game-name">${escapeHtml(g.name || `AppID ${g.app_id}`)}</span>
            <div class="ach-page-game-meta">
              <span class="ach-page-game-appid">AppID ${g.app_id}</span>
              <span class="ach-badge-origin ${badgeCls}">${escapeHtml(badgeText)}</span>
              ${notInstalledHtml}
            </div>
          </div>
        </button>
      `;
    })
    .join("");

  listEl.querySelectorAll(".ach-page-game-row").forEach((row) => {
    row.addEventListener("click", () => {
      const rowKey = row.getAttribute("data-ach-game-key") || "";
      const appId = Number(row.getAttribute("data-ach-game-appid"));
      const targetGame =
        filtered.find((g) => g.catalog_key && String(g.catalog_key) === rowKey) ||
        filtered.find((g) => Number(g.app_id) === appId);
      if (!targetGame) return;
      if (isSameAchievementsGameSelection(achPageSelectedGame, targetGame)) return;

      confirmDiscardUnsavedAchievements(pageAchievementsController, () => {
        achPageSelectedGame = targetGame;
        renderAchievementsPageGamesList();
        const emptyEl = document.getElementById("ach-page-empty-selection");
        const wsEl = document.getElementById("ach-page-workspace");
        if (emptyEl) emptyEl.style.display = "none";
        if (wsEl) wsEl.style.display = "flex";
        const ctx = {
          mode: "page",
          isCloudOnly: isCloudOnlyGameHelper(targetGame),
          onReload: (force) =>
            loadAchievementsIntoWorkspace(targetGame, pageAchievementsController, wsEl, ctx, force),
        };
        loadAchievementsIntoWorkspace(targetGame, pageAchievementsController, wsEl, ctx, false);
      });
    });
  });
}

function onEnterAchievementsPage() {
  renderAchPageCloudAccountFilterSelect();
  renderAchievementsPageGamesList();

  if (
    achPagePendingLangReload &&
    achPageSelectedGame &&
    isCloudOnlyGameHelper(achPageSelectedGame) &&
    pageAchievementsController
  ) {
    achPagePendingLangReload = false;
    const pageWs = document.getElementById("ach-page-workspace");
    if (pageWs) {
      const targetGame = achPageSelectedGame;
      const ctx = {
        mode: "page",
        isCloudOnly: true,
        onReload: (force) =>
          loadAchievementsIntoWorkspace(targetGame, pageAchievementsController, pageWs, ctx, force),
      };
      loadAchievementsIntoWorkspace(targetGame, pageAchievementsController, pageWs, ctx, false);
    }
  }

  const tasks = [];
  if (typeof loadHiddenGames === "function" && !hiddenGamesLoaded) {
    tasks.push(loadHiddenGames());
  }
  if (gameCatalogStore && !gameCatalogStore.hasLoadedOnce()) {
    tasks.push(loadGamesCatalog({ force: false, silent: false }));
  }
  if (tasks.length > 0) {
    Promise.all(tasks).then(() => {
      renderAchPageCloudAccountFilterSelect();
      renderAchievementsPageGamesList();
    });
  }
}

function refreshAchievementsManagerLanguageUI() {
  const modal = document.getElementById("modal-achievements");
  const modalWs = document.getElementById("ach-modal-workspace");
  if (modal && modal.style.display !== "none" && modalAchievementsController && modalWs) {
    const st = modalAchievementsController.getState();
    const originBadge = document.getElementById("modal-ach-origin-badge");
    if (originBadge && st.game) {
      originBadge.textContent = st.cloudOnly
        ? t("achievements.badge_cloud")
        : st.isOfficial
        ? t("achievements.badge_official")
        : t("achievements.badge_tools");
    }
    const ctx = {
      mode: "modal",
      loading: achModalLoading,
      isCloudOnly: Boolean(st.cloudOnly),
      onReload: (force) =>
        st.game &&
        loadAchievementsIntoWorkspace(st.game, modalAchievementsController, modalWs, ctx, force),
    };
    renderAchievementsWorkspace(modalWs, modalAchievementsController, ctx);
  }

  const pageEl = document.getElementById("page-achievements");
  if (pageEl && pageEl.classList.contains("active")) {
    renderAchPageCloudAccountFilterSelect();
    renderAchievementsPageGamesList();
    const pageWs = document.getElementById("ach-page-workspace");
    if (pageAchievementsController && pageWs && achPageSelectedGame) {
      const selectedIsCloud = isCloudOnlyGameHelper(achPageSelectedGame);
      const ctx = {
        mode: "page",
        loading: achPageLoading,
        isCloudOnly: selectedIsCloud,
        onReload: (force) =>
          loadAchievementsIntoWorkspace(achPageSelectedGame, pageAchievementsController, pageWs, ctx, force),
      };
      if (selectedIsCloud) {
        // Re-parse schema_b64 from local cache in the newly active language (0 HTTP — AC-13)
        achPagePendingLangReload = false;
        loadAchievementsIntoWorkspace(achPageSelectedGame, pageAchievementsController, pageWs, ctx, false);
      } else {
        renderAchievementsWorkspace(pageWs, pageAchievementsController, ctx);
      }
    }
  } else if (achPageSelectedGame && isCloudOnlyGameHelper(achPageSelectedGame)) {
    // Language changed while on Settings page; re-parse cached schema_b64 on returning to Achievements (0 HTTP — AC-13)
    achPagePendingLangReload = true;
  }

  const resetModal = document.getElementById("modal-reset-all-stats");
  if (resetModal && resetModal.style.display !== "none" && activeResetStatsModalState) {
    renderResetAllStatsModalContent(activeResetStatsModalState);
  }
}

function setupAchievementsManagerModalsAndPage() {
  // ResetAllStats Destructive Modal bindings (Eixo 2)
  document.getElementById("chk-reset-acknowledge")?.addEventListener("change", (e) => {
    const confirmBtn = document.getElementById("btn-reset-stats-confirm");
    if (confirmBtn) confirmBtn.disabled = !Boolean(e.target.checked);
  });
  document.getElementById("btn-reset-stats-confirm")?.addEventListener("click", () => {
    const chkAck = document.getElementById("chk-reset-acknowledge");
    const chkAch = document.getElementById("chk-reset-achievements-too");
    if (!chkAck || !chkAck.checked) return;
    closeResetAllStatsModal({
      confirmed: true,
      achievementsToo: Boolean(chkAch && chkAch.checked),
    });
  });
  document.getElementById("btn-reset-stats-cancel")?.addEventListener("click", () => {
    closeResetAllStatsModal(null);
  });
  document.getElementById("btn-close-reset-stats-modal")?.addEventListener("click", () => {
    closeResetAllStatsModal(null);
  });
  document.getElementById("modal-reset-all-stats")?.addEventListener("click", (e) => {
    if (e.target.id === "modal-reset-all-stats") closeResetAllStatsModal(null);
  });

  // Official Confirmation Modal bindings
  document.getElementById("btn-official-ach-confirm")?.addEventListener("click", () => {
    closeOfficialStatsConfirmModal(true);
  });
  document.getElementById("btn-official-ach-cancel")?.addEventListener("click", () => {
    closeOfficialStatsConfirmModal(false);
  });
  document.getElementById("btn-close-official-ach-modal")?.addEventListener("click", () => {
    closeOfficialStatsConfirmModal(false);
  });
  document.getElementById("modal-official-ach-confirm")?.addEventListener("click", (e) => {
    if (e.target.id === "modal-official-ach-confirm") closeOfficialStatsConfirmModal(false);
  });

  // Unsaved Changes Confirmation Modal bindings
  document.getElementById("btn-unsaved-ach-stay")?.addEventListener("click", () => {
    closeUnsavedAchievementsModal(false);
  });
  document.getElementById("btn-unsaved-ach-discard")?.addEventListener("click", () => {
    closeUnsavedAchievementsModal(true);
  });
  document.getElementById("btn-close-unsaved-ach-modal")?.addEventListener("click", () => {
    closeUnsavedAchievementsModal(false);
  });
  document.getElementById("modal-unsaved-ach-confirm")?.addEventListener("click", (e) => {
    if (e.target.id === "modal-unsaved-ach-confirm") closeUnsavedAchievementsModal(false);
  });

  // Dedicated Achievements Page origin toggle (Tools / Official / All)
  const originBtns = document.querySelectorAll("#ach-page-origin-toggle .ach-origin-toggle-btn");
  originBtns.forEach((btn) => {
    btn.addEventListener("click", () => {
      originBtns.forEach((b) => b.classList.remove("active"));
      btn.classList.add("active");
      achPageOriginFilter = btn.getAttribute("data-origin") || "tools";
      renderAchievementsPageGamesList();
    });
  });

  // Dedicated Achievements Page game search
  document.getElementById("ach-page-game-search")?.addEventListener("input", (e) => {
    achPageGameSearch = e.target.value || "";
    renderAchievementsPageGamesList();
  });

  // Dedicated Achievements Page show-all (uninstalled) toggle — defaults to OFF
  const achShowAllEl = document.getElementById("ach-page-show-all");
  if (achShowAllEl) {
    achShowAllEl.checked = achPageShowAllGames;
    achShowAllEl.addEventListener("change", (e) => {
      achPageShowAllGames = Boolean(e.target.checked);
      renderAchievementsPageGamesList();
    });
  }

  // Dedicated Achievements Page Steam profile selector (Cloud-only multi-account)
  const achCloudAcctSelect = document.getElementById("ach-page-cloud-account-select");
  if (achCloudAcctSelect) {
    achCloudAcctSelect.addEventListener("change", (e) => {
      setCloudAccountFilter(e.target.value, { userInitiated: true });
      if (achPageSelectedGame && isCloudOnlyGameHelper(achPageSelectedGame)) {
        const allGames = gameCatalogStore ? gameCatalogStore.getAllGames() : [];
        const hiddenAppIds =
          typeof getHiddenAppIdsSet === "function" ? getHiddenAppIdsSet() : null;
        const activeAcct =
          activeLocalSteamAccount ||
          Number((cloudDiscoveryState && cloudDiscoveryState.activeLocalAccount) || 0) ||
          0;
        const filtered =
          window.ChronoAchievementsManager &&
          typeof window.ChronoAchievementsManager.filterCatalogGamesForAchievements === "function"
            ? window.ChronoAchievementsManager.filterCatalogGamesForAchievements(allGames, {
                originFilter: achPageOriginFilter,
                searchQuery: achPageGameSearch,
                showAllGames: achPageShowAllGames,
                hiddenAppIds,
                cloudAccountFilter: selectedCloudAccountFilter,
                activeAccountId: activeAcct,
              })
            : allGames;
        if (!filtered.some((g) => isSameAchievementsGameSelection(g, achPageSelectedGame))) {
          achPageSelectedGame = null;
          const emptyEl = document.getElementById("ach-page-empty-selection");
          const wsEl = document.getElementById("ach-page-workspace");
          if (wsEl) {
            wsEl.style.display = "none";
            wsEl.innerHTML = "";
          }
          if (emptyEl) emptyEl.style.display = "flex";
        }
      }
      renderAchievementsPageGamesList();
    });
  }

  // Dedicated Achievements Page refresh games list
  document.getElementById("btn-refresh-ach-page-games")?.addEventListener("click", () => {
    loadGamesCatalog({ force: true, silent: true }).then(() => {
      renderAchievementsPageGamesList();
    });
  });

  // Global Escape key priority for Achievements & Stats modals
  document.addEventListener("keydown", (e) => {
    if (!e || e.key !== "Escape") return;

    const resetStatsModal = document.getElementById("modal-reset-all-stats");
    if (resetStatsModal && resetStatsModal.style.display !== "none") {
      e.preventDefault();
      e.stopPropagation();
      closeResetAllStatsModal(null);
      return;
    }

    const officialModal = document.getElementById("modal-official-ach-confirm");
    if (officialModal && officialModal.style.display !== "none") {
      e.preventDefault();
      e.stopPropagation();
      closeOfficialStatsConfirmModal(false);
      return;
    }

    const unsavedModal = document.getElementById("modal-unsaved-ach-confirm");
    if (unsavedModal && unsavedModal.style.display !== "none") {
      e.preventDefault();
      e.stopPropagation();
      closeUnsavedAchievementsModal(false);
      return;
    }

    const achModal = document.getElementById("modal-achievements");
    if (achModal && achModal.style.display !== "none") {
      e.preventDefault();
      e.stopPropagation();
      confirmDiscardUnsavedAchievements(modalAchievementsController, () => {
        achModal.style.display = "none";
      });
    }
  });
}

async function openAchievementsModal(game) {
  if (!game) return;
  currentAchievementsGame = game;
  const modal = document.getElementById("modal-achievements");
  if (!modal) return;

  const isOfficialInitial = String(game.origin || "").toLowerCase() === "official";

  const gameNameEl = document.getElementById("modal-ach-game-name");
  if (gameNameEl) gameNameEl.textContent = `${game.name}`;

  const originBadge = document.getElementById("modal-ach-origin-badge");
  if (originBadge) {
    originBadge.style.display = "inline-flex";
    originBadge.className = `ach-badge-origin ${isOfficialInitial ? "official" : "tools"}`;
    originBadge.textContent = isOfficialInitial
      ? t("achievements.badge_official")
      : t("achievements.badge_tools");
  }

  const achBadgeAppId = document.getElementById("ach-badge-appid");
  if (achBadgeAppId) {
    achBadgeAppId.textContent = `AppID ${game.app_id}`;
  }
  const btnCopyAchAppId = document.getElementById("btn-copy-ach-appid");
  if (btnCopyAchAppId) {
    btnCopyAchAppId.style.display = "inline-flex";
    btnCopyAchAppId.onclick = (e) => {
      e.stopPropagation();
      copyTextToClipboard(game.app_id, t("games.toast_appid_copied", { id: game.app_id }));
    };
  }

  // Hide Vault/Drive sync controls for Official Steam games (R02)
  const syncWrap = document.getElementById("sync-ach-dropdown-wrapper");
  if (syncWrap) {
    syncWrap.style.display = isOfficialInitial ? "none" : "inline-flex";
  }

  const btnSyncAch = document.getElementById("btn-sync-achievements");
  const menuSyncAch = document.getElementById("menu-sync-achievements");
  if (btnSyncAch && menuSyncAch) {
    const origBtnHtml = btnSyncAch.innerHTML;
    menuSyncAch.style.display = "none";

    btnSyncAch.onclick = (e) => {
      e.stopPropagation();
      if (btnSyncAch.disabled) return;
      menuSyncAch.style.display = menuSyncAch.style.display === "none" ? "flex" : "none";
    };

    const optAch = document.getElementById("opt-sync-achievements");
    if (optAch) {
      optAch.onclick = (e) => {
        e.stopPropagation();
        menuSyncAch.style.display = "none";
        executeGameSync(game, "achievements", btnSyncAch, origBtnHtml, null, async () => {
          await openAchievementsModal(game);
        });
      };
    }

    const optSaves = document.getElementById("opt-sync-saves");
    if (optSaves) {
      optSaves.onclick = (e) => {
        e.stopPropagation();
        menuSyncAch.style.display = "none";
        executeGameSync(game, "saves", btnSyncAch, origBtnHtml, null, async () => {
          await openAchievementsModal(game);
        });
      };
    }

    const optAll = document.getElementById("opt-sync-all");
    if (optAll) {
      optAll.onclick = (e) => {
        e.stopPropagation();
        menuSyncAch.style.display = "none";
        executeGameSync(game, "all", btnSyncAch, origBtnHtml, null, async () => {
          await openAchievementsModal(game);
        });
      };
    }
  }

  // Hide legacy read-only placeholders; use unified workspace
  ["ach-progress-container", "ach-tabs-row", "ach-key-missing-card", "ach-loading-state", "ach-error-state", "ach-empty-state"].forEach((id) => {
    const el = document.getElementById(id);
    if (el) el.style.display = "none";
  });
  const legacyList = document.getElementById("ach-list-container");
  if (legacyList) legacyList.innerHTML = "";

  modal.style.display = "flex";

  const wsHost = document.getElementById("ach-modal-workspace");
  if (wsHost && modalAchievementsController) {
    const ctx = {
      mode: "modal",
      onReload: (force) => loadAchievementsIntoWorkspace(game, modalAchievementsController, wsHost, ctx, force),
    };
    await loadAchievementsIntoWorkspace(game, modalAchievementsController, wsHost, ctx, false);
  }
}
window.openAchievementsModal = openAchievementsModal;

function setupGamesToolbarAndModals() {
  // Filter chips (Tools, Official, Cloud, All)
  const chips = document.querySelectorAll(".filter-chip[data-filter]");
  chips.forEach((chip) => {
    chip.addEventListener("click", () => {
      chips.forEach((c) => c.classList.remove("active"));
      chip.classList.add("active");
      activeGameFilter = chip.getAttribute("data-filter") || "tools";
      renderCloudAccountFilterSelect();
      renderGamesCloudBanner();
      renderGamesCatalog();
      updateCloudRateLimitActionControls();
    });
  });

  // Cloud Steam account selector
  const cloudAccountSelect = document.getElementById("games-cloud-account-select");
  if (cloudAccountSelect) {
    cloudAccountSelect.addEventListener("change", (e) => {
      setCloudAccountFilter(e.target.value, { userInitiated: true });
    });
  }

  // Show all games toggle (always starts OFF per session)
  const checkShowAll = document.getElementById("check-games-show-all");
  if (checkShowAll) {
    checkShowAll.addEventListener("change", (e) => {
      setShowAllGames(e.target.checked);
    });
  }
  syncShowAllGamesToggleUI();

  // Hidden games management button & modal
  document.getElementById("btn-manage-hidden-games")?.addEventListener("click", () => {
    openHiddenGamesModal();
  });
  document.getElementById("btn-close-hidden-games-modal")?.addEventListener("click", closeHiddenGamesModal);
  document.getElementById("btn-close-hidden-games-footer")?.addEventListener("click", closeHiddenGamesModal);
  document.getElementById("modal-hidden-games")?.addEventListener("click", (e) => {
    if (e.target.id === "modal-hidden-games") closeHiddenGamesModal();
  });
  bindHiddenGamesModalEscapeListener();
  document.getElementById("btn-restore-all-hidden-games")?.addEventListener("click", () => {
    unhideAllGamesFromCatalog();
  });
  updateHiddenGamesButtonBadge();
  bindGameContextMenuGlobalListeners();

  // View mode switcher (Grid vs List)
  const btnGrid = document.getElementById("btn-view-grid");
  const btnList = document.getElementById("btn-view-list");

  if (btnGrid) {
    btnGrid.addEventListener("click", () => {
      currentGamesViewMode = "grid";
      try {
        localStorage.setItem("chronokeep_games_view_mode", "grid");
      } catch (_) {}
      renderGamesCatalog();
    });
  }

  if (btnList) {
    btnList.addEventListener("click", () => {
      currentGamesViewMode = "list";
      try {
        localStorage.setItem("chronokeep_games_view_mode", "list");
      } catch (_) {}
      renderGamesCatalog();
    });
  }

  // Search input
  const searchInput = document.getElementById("games-search-input");
  const clearBtn = document.getElementById("btn-clear-games-search");
  if (searchInput) {
    searchInput.addEventListener("input", (e) => {
      gamesSearchQuery = e.target.value.trim();
      if (clearBtn) clearBtn.style.display = gamesSearchQuery ? "block" : "none";
      renderGamesCatalog();
    });
  }
  if (clearBtn) {
    clearBtn.addEventListener("click", () => {
      if (searchInput) searchInput.value = "";
      gamesSearchQuery = "";
      clearBtn.style.display = "none";
      renderGamesCatalog();
    });
  }

  // Refresh metadata only (zero Google Drive calls)
  document.getElementById("btn-refresh-games-metadata")?.addEventListener("click", () => {
    refreshGamesMetadataOnly();
  });

  // Refresh button (full local + Google Drive cloud refresh)
  document.getElementById("btn-refresh-games")?.addEventListener("click", () => {
    if (activeGameFilter === "cloud" && isCloudRateLimitActive()) {
      updateCloudRateLimitActionControls();
      return;
    }
    loadGamesCatalog({
      force: true,
      silent: gameCatalogStore.getAllGames().length > 0,
    });
  });

  // Game Detail Modal Close
  const closeDetail = () => {
    const m = document.getElementById("modal-game-detail");
    if (m) m.style.display = "none";
  };
  document.getElementById("btn-close-detail-modal")?.addEventListener("click", closeDetail);
  document.getElementById("btn-detail-close")?.addEventListener("click", closeDetail);
  document.getElementById("modal-game-detail")?.addEventListener("click", (e) => {
    if (e.target.id === "modal-game-detail") closeDetail();
  });

  // Achievements Modal Close (respects unsaved changes confirmation)
  const closeAch = () => {
    const m = document.getElementById("modal-achievements");
    if (!m) return;
    confirmDiscardUnsavedAchievements(modalAchievementsController, () => {
      m.style.display = "none";
    });
  };
  document.getElementById("btn-close-ach-modal")?.addEventListener("click", closeAch);
  document.getElementById("btn-ach-close")?.addEventListener("click", closeAch);
  document.getElementById("modal-achievements")?.addEventListener("click", (e) => {
    if (e.target.id === "modal-achievements") closeAch();
  });

  // Achievements Filter Tabs (Todas, Conquistadas, Bloqueadas)
  const achTabs = document.querySelectorAll(".ach-tab-btn[data-filter]");
  achTabs.forEach((tab) => {
    tab.addEventListener("click", () => {
      achTabs.forEach((t) => t.classList.remove("active"));
      tab.classList.add("active");
      activeAchievementsFilter = tab.getAttribute("data-filter") || "all";
      renderAchievementsList();
    });
  });

  // Manage API Key button in modal header
  document.getElementById("btn-ach-manage-key")?.addEventListener("click", async () => {
    const keyCard = document.getElementById("ach-key-missing-card");
    if (!keyCard) return;
    if (keyCard.style.display === "flex") {
      keyCard.style.display = "none";
    } else {
      keyCard.style.display = "flex";
      try {
        const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
        const currentKey = await invokeBackend("get_steam_api_key", {
          steamDir: inputSteam || appConfig.steam_dir || null,
        });
        const inputModalKey = document.getElementById("input-modal-api-key");
        const btnClearModalKey = document.getElementById("btn-clear-modal-api-key");
        if (inputModalKey) inputModalKey.value = currentKey || "";
        if (btnClearModalKey) {
          btnClearModalKey.style.display = currentKey ? "inline-flex" : "none";
        }
      } catch (_) {}
    }
  });

  // Clear / Delete Key from Achievements Modal Tutorial
  document.getElementById("btn-clear-modal-api-key")?.addEventListener("click", async () => {
    const input = document.getElementById("input-modal-api-key");
    if (input) input.value = "";
    try {
      const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
      await invokeBackend("set_steam_api_key", {
        steamDir: inputSteam || appConfig.steam_dir || null,
        key: "",
      });
      showToast(t("achievements.toast_key_cleared"));
      const settingsInput = document.getElementById("input-settings-steam-api-key");
      if (settingsInput) settingsInput.value = "";
      if (currentAchievementsGame) {
        openAchievementsModal(currentAchievementsGame);
      }
    } catch (err) {
      showToast(String(err));
    }
  });

  // Edit Key button from error state
  document.getElementById("btn-ach-edit-key")?.addEventListener("click", async () => {
    document.getElementById("ach-error-state").style.display = "none";
    const keyCard = document.getElementById("ach-key-missing-card");
    if (keyCard) {
      keyCard.style.display = "flex";
      try {
        const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
        const currentKey = await invokeBackend("get_steam_api_key", {
          steamDir: inputSteam || appConfig.steam_dir || null,
        });
        const inputModalKey = document.getElementById("input-modal-api-key");
        const btnClearModalKey = document.getElementById("btn-clear-modal-api-key");
        if (inputModalKey) inputModalKey.value = currentKey || "";
        if (btnClearModalKey) {
          btnClearModalKey.style.display = currentKey ? "inline-flex" : "none";
        }
      } catch (_) {}
    }
  });

  // Retry loading achievements
  document.getElementById("btn-ach-retry")?.addEventListener("click", () => {
    if (currentAchievementsGame) {
      openAchievementsModal(currentAchievementsGame);
    }
  });

  // Test Key from Achievements Modal Tutorial
  document.getElementById("btn-test-modal-api-key")?.addEventListener("click", async () => {
    const input = document.getElementById("input-modal-api-key");
    const rawKey = input ? input.value.trim().replace(/['"]/g, "") : "";
    if (!rawKey) {
      showToast(t("settings.steam_api_key_desc"), "warning");
      return;
    }
    const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
    showToast(t("achievements.testing_key"), "info");
    try {
      const res = await invokeBackend("test_steam_api_key", {
        key: rawKey,
        steamDir: inputSteam || appConfig.steam_dir || null,
      });
      if (res && res.success) {
        showToast(res.message, "success");
      } else {
        showToast(res ? res.message : t("common.unknown_error"), "error");
      }
    } catch (e) {
      showToast(String(e), "error");
    }
  });

  // Save Key from Achievements Modal Tutorial
  document.getElementById("btn-save-modal-api-key")?.addEventListener("click", async () => {
    const input = document.getElementById("input-modal-api-key");
    const key = input ? input.value.trim().replace(/['"]/g, "") : "";
    if (!key) return;

    try {
      const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
      const res = await invokeBackend("set_steam_api_key", {
        steamDir: inputSteam || appConfig.steam_dir || null,
        key: key,
      });
      if (res && res.success) {
        showToast(t("achievements.key_saved"));
        // Sync settings input as well
        const settingsInput = document.getElementById("input-settings-steam-api-key");
        if (settingsInput) settingsInput.value = key;

        if (currentAchievementsGame) {
          openAchievementsModal(currentAchievementsGame);
        }
      } else {
        showToast(res ? res.message : "Error saving key");
      }
    } catch (err) {
      showToast(String(err));
    }
  });
}

// --------------------------------------------------------------------------
// Component Updater Controller
// --------------------------------------------------------------------------
let lastUpdateCheckResult = null;
let isUpdatingComponent = false;
let isBatchUpdatingComponents = false;
let isChangingUpdateChannel = false;
let channelChangeGeneration = 0;

function syncUpdateChannelSelectDisabled() {
  const channelSelect = document.getElementById("select-update-channel");
  if (channelSelect) {
    channelSelect.disabled = isUpdatingComponent || isBatchUpdatingComponents || isChangingUpdateChannel;
  }
}

function resetUpdateCheckUIForChannelSwitch() {
  ++updateCheckRequestId;
  lastUpdateCheckResult = null;

  const btnCheck = document.getElementById("btn-check-updates");
  const iconCheck = document.getElementById("icon-check-updates");
  const textCheck = document.getElementById("text-check-updates");
  if (btnCheck) btnCheck.disabled = false;
  if (iconCheck) iconCheck.classList.remove("spin-icon");
  if (textCheck) textCheck.textContent = t("settings.updates_btn_check");

  const btnUpdateAll = document.getElementById("btn-update-all");
  if (btnUpdateAll) btnUpdateAll.style.display = "none";

  const homeBanner = document.getElementById("home-update-banner");
  if (homeBanner) homeBanner.style.display = "none";

  const statusBanner = document.getElementById("update-status-banner");
  if (statusBanner) statusBanner.style.display = "none";

  const waitingBanner = document.getElementById("update-beta-waiting-banner");
  if (waitingBanner) waitingBanner.style.display = "none";

  for (const id of ["gui", "daemon", "bridge"]) {
    const latestEl = document.getElementById(`meta-${id}-latest`);
    if (latestEl) latestEl.textContent = "-";

    const badgeEl = document.getElementById(`badge-${id}`);
    if (badgeEl) {
      badgeEl.className = "badge-tag neutral";
      badgeEl.textContent = t("settings.badge_not_checked");
    }

    const updateBtn = document.getElementById(`btn-update-${id}`);
    if (updateBtn) updateBtn.style.display = "none";
  }
}

async function handleUpdateChannelChange(newChannel) {
  if (isUpdatingComponent || isBatchUpdatingComponents) {
    refreshBetaIndicators();
    syncUpdateChannelSelectDisabled();
    return;
  }

  const gen = ++channelChangeGeneration;
  isChangingUpdateChannel = true;
  syncUpdateChannelSelectDisabled();

  const normalized = newChannel === "beta" ? "beta" : "stable";
  appConfig.update_channel = normalized;
  resetUpdateCheckUIForChannelSwitch();
  refreshBetaIndicators();

  const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
  const steamDir = inputSteam || appConfig.steam_dir;

  try {
    const res = await invokeBackend("set_update_channel", {
      channel: normalized,
      steamDir: steamDir || null,
    });
    if (gen !== channelChangeGeneration) {
      return;
    }
    if (res && res.success === false) {
      showToast(t("toast.update_channel_error", { error: res.message || t("common.unknown_error") }));
      return;
    }
    showToast(
      normalized === "beta"
        ? t("toast.update_channel_changed_beta")
        : t("toast.update_channel_changed_stable")
    );
    await checkForUpdates(false);
  } catch (err) {
    if (gen !== channelChangeGeneration) {
      return;
    }
    console.warn("Failed to persist update channel:", err);
    showToast(t("toast.update_channel_error", { error: err }));
  } finally {
    if (gen === channelChangeGeneration) {
      isChangingUpdateChannel = false;
      syncUpdateChannelSelectDisabled();
    }
  }
}

function renderUpdateBadge(badgeEl, status, latestIsBeta = false) {
  if (!badgeEl) return;
  badgeEl.className = "badge-tag";
  if (status === "up_to_date") {
    badgeEl.classList.add("up-to-date");
    badgeEl.textContent = t("settings.badge_up_to_date");
  } else if (status === "update_available") {
    if (latestIsBeta) {
      badgeEl.classList.add("update-available-beta");
      badgeEl.textContent = t("settings.badge_available_beta");
    } else {
      badgeEl.classList.add("update-available");
      badgeEl.textContent = t("settings.badge_available");
    }
  } else if (status === "not_installed") {
    badgeEl.classList.add("not-installed");
    badgeEl.textContent = t("settings.badge_not_installed");
  } else if (status === "error") {
    badgeEl.classList.add("error");
    badgeEl.textContent = t("settings.badge_error");
  } else {
    badgeEl.classList.add("neutral");
    badgeEl.textContent = t("settings.badge_not_checked");
  }
}

function renderUpdateCheckResultUI(res) {
  const banner = document.getElementById("update-status-banner");
  const btnUpdateAll = document.getElementById("btn-update-all");

  if (!res || !res.success) {
    if (banner) {
      banner.className = "update-banner error";
      banner.style.display = "flex";
      banner.innerHTML = `<span>⚠️</span><span>${escapeHtml((res && res.message) ? res.message : t("settings.banner_check_failed"))}</span>`;
    }
    refreshBetaIndicators();
    return;
  }

  if (res.components && Array.isArray(res.components)) {
    for (const comp of res.components) {
      const id = comp.id;
      const curEl = document.getElementById(`meta-${id}-cur`);
      const latestEl = document.getElementById(`meta-${id}-latest`);
      const badgeEl = document.getElementById(`badge-${id}`);
      const updateBtn = document.getElementById(`btn-update-${id}`);
      const displayCurVer = formatVersionLabel(comp.current_version);

      if (curEl) curEl.textContent = displayCurVer;
      if (latestEl) {
        const latestStr = comp.latest_version || "-";
        if (comp.latest_is_beta) {
          latestEl.innerHTML = `${escapeHtml(latestStr)} <span class="beta-chip">${escapeHtml(t("common.beta_badge"))}</span>`;
        } else {
          latestEl.textContent = latestStr;
        }
      }
      if (badgeEl) renderUpdateBadge(badgeEl, comp.status, !!comp.latest_is_beta);

      if (id === "gui") {
        const el = document.getElementById("sidebar-ver-gui");
        if (el && comp.current_version) el.textContent = displayCurVer;
      } else if (id === "bridge") {
        const el = document.getElementById("sidebar-ver-dll");
        if (el && comp.current_version) el.textContent = displayCurVer;
      } else if (id === "daemon") {
        const el = document.getElementById("sidebar-ver-daemon");
        if (el && comp.current_version) el.textContent = displayCurVer;
      }

      if (updateBtn) {
        if (comp.status === "update_available") {
          updateBtn.style.display = "inline-flex";
          updateBtn.disabled = false;
          updateBtn.textContent = t("settings.updates_btn_update");
        } else {
          updateBtn.style.display = "none";
        }
      }
    }
  }

  if (banner) {
    const tag = res.release_tag || t("settings.banner_latest_fallback");
    if (res.has_updates && res.has_beta_updates) {
      banner.className = "update-banner info";
      banner.style.display = "flex";
      banner.innerHTML = `<span>🧪</span><span>${escapeHtml(t("settings.banner_updates_available_beta", { tag }))}</span><span class="beta-chip">${escapeHtml(t("common.beta_badge"))}</span>`;
      if (btnUpdateAll) btnUpdateAll.style.display = "inline-flex";
    } else if (res.has_updates) {
      banner.className = "update-banner info";
      banner.style.display = "flex";
      banner.innerHTML = `<span>🚀</span><span>${escapeHtml(t("settings.banner_updates_available"))}</span>`;
      if (btnUpdateAll) btnUpdateAll.style.display = "inline-flex";
    } else {
      banner.className = "update-banner success";
      banner.style.display = "flex";
      banner.innerHTML = `<span>✓</span><span>${escapeHtml(t("settings.banner_all_up_to_date", { tag }))}</span>`;
      if (btnUpdateAll) btnUpdateAll.style.display = "none";
    }
  }

  const homeBanner = document.getElementById("home-update-banner");
  const homeTitle = document.getElementById("home-update-title");
  const homeBetaChip = document.getElementById("home-update-beta-chip");
  const homeDesc = document.getElementById("home-update-desc");
  if (homeBanner) {
    if (res.has_updates) {
      homeBanner.style.display = "flex";
      const compCount = res.components?.filter((c) => c.status === "update_available").length || 1;
      const tag = res.release_tag || t("settings.banner_latest_fallback");
      const isBetaUpdate = res.has_beta_updates === true;
      if (homeTitle) {
        homeTitle.textContent = isBetaUpdate
          ? t("home.update_banner_title_beta")
          : t("home.update_banner_title");
      }
      if (homeBetaChip) {
        homeBetaChip.style.display = isBetaUpdate ? "inline-flex" : "none";
        homeBetaChip.textContent = t("common.beta_badge");
      }
      if (homeDesc) {
        homeDesc.textContent = isBetaUpdate
          ? t("home.update_banner_desc_count_beta", { count: compCount, tag })
          : t("home.update_banner_desc_count", { count: compCount, tag });
      }
    } else {
      homeBanner.style.display = "none";
      if (homeBetaChip) homeBetaChip.style.display = "none";
    }
  }

  refreshBetaIndicators();
}

async function checkForUpdates(showUserToast = false) {
  const reqId = ++updateCheckRequestId;
  const btn = document.getElementById("btn-check-updates");
  const icon = document.getElementById("icon-check-updates");
  const text = document.getElementById("text-check-updates");
  const banner = document.getElementById("update-status-banner");

  if (btn) btn.disabled = true;
  if (icon) icon.classList.add("spin-icon");
  if (text) text.textContent = t("settings.updates_btn_checking");

  try {
    const res = await invokeBackend("check_for_updates");
    if (reqId !== updateCheckRequestId) {
      return;
    }
    lastUpdateCheckResult = res;
    renderUpdateCheckResultUI(res);

    if (showUserToast) {
      showToast((res && res.message) ? res.message : t("settings.banner_check_failed"));
    }
  } catch (err) {
    if (reqId !== updateCheckRequestId) {
      return;
    }
    if (banner) {
      banner.className = "update-banner error";
      banner.style.display = "flex";
      banner.innerHTML = `<span>⚠️</span><span>${escapeHtml(t("settings.banner_check_error", { error: err }))}</span>`;
    }
    if (showUserToast) {
      showToast(t("settings.banner_check_error", { error: err }));
    }
  } finally {
    if (reqId === updateCheckRequestId) {
      if (btn) btn.disabled = false;
      if (icon) icon.classList.remove("spin-icon");
      if (text) text.textContent = t("settings.updates_btn_check");
    }
  }
}

function confirmSteamRestart(componentLabel = "") {
  return new Promise((resolve) => {
    const modal = document.getElementById("steam-restart-modal");
    const btnCancel = document.getElementById("btn-steam-restart-cancel");
    const btnConfirm = document.getElementById("btn-steam-restart-confirm");
    const compName = document.getElementById("steam-restart-component-name");

    if (!modal || !btnCancel || !btnConfirm) {
      resolve(true);
      return;
    }

    if (compName) {
      compName.textContent = componentLabel;
    }

    modal.style.display = "flex";

    const onKeydown = (e) => {
      if (e.key === "Escape") {
        cleanup(false);
      }
    };

    const onOverlayClick = (e) => {
      if (e.target === modal) {
        cleanup(false);
      }
    };

    const cleanup = (result) => {
      window.removeEventListener("keydown", onKeydown);
      modal.removeEventListener("click", onOverlayClick);
      modal.style.display = "none";
      btnCancel.onclick = null;
      btnConfirm.onclick = null;
      resolve(result);
    };

    btnCancel.onclick = () => cleanup(false);
    btnConfirm.onclick = () => cleanup(true);
    modal.addEventListener("click", onOverlayClick);
    window.addEventListener("keydown", onKeydown);
  });
}

function confirmGDriveDisconnect() {
  return new Promise((resolve) => {
    const modal = document.getElementById("gdrive-disconnect-modal");
    const btnCancel = document.getElementById("btn-gdrive-disconnect-cancel");
    const btnConfirm = document.getElementById("btn-gdrive-disconnect-confirm");

    if (!modal || !btnCancel || !btnConfirm) {
      resolve(true);
      return;
    }

    modal.style.display = "flex";

    const onKeydown = (e) => {
      if (e.key === "Escape") {
        cleanup(false);
      }
    };

    const onOverlayClick = (e) => {
      if (e.target === modal) {
        cleanup(false);
      }
    };

    const cleanup = (result) => {
      window.removeEventListener("keydown", onKeydown);
      modal.removeEventListener("click", onOverlayClick);
      modal.style.display = "none";
      btnCancel.onclick = null;
      btnConfirm.onclick = null;
      resolve(result);
    };

    btnCancel.onclick = () => cleanup(false);
    btnConfirm.onclick = () => cleanup(true);
    modal.addEventListener("click", onOverlayClick);
    window.addEventListener("keydown", onKeydown);
  });
}

async function updateComponent(componentId, reopenSteam = true, steamWasRunning = null) {
  if (isUpdatingComponent) return;

  const btn = document.getElementById(`btn-update-${componentId}`);

  let isSteamOpen = steamWasRunning;
  if ((componentId === "daemon" || componentId === "bridge") && steamWasRunning === null) {
    try {
      isSteamOpen = await invokeBackend("is_steam_running");
    } catch (_) {
      isSteamOpen = false;
    }

    if (isSteamOpen) {
      const compLabel =
        componentId === "bridge"
          ? t("modal.steam_restart_comp_bridge")
          : t("modal.steam_restart_comp_daemon");
      const confirmed = await confirmSteamRestart(compLabel);
      if (!confirmed) {
        showToast(t("toast.update_cancelled"), 3000);
        return;
      }
    }
  }

  isUpdatingComponent = true;
  syncUpdateChannelSelectDisabled();
  if (btn) {
    btn.disabled = true;
    btn.textContent = t("settings.updates_btn_updating");
  }

  showToast(t("toast.updating_component", { component: componentId }), 5000);

  try {
    const res = await invokeBackend("update_component", {
      component: componentId,
      reopenSteam: reopenSteam !== false,
      steamWasRunning: isSteamOpen !== null ? isSteamOpen : null,
    });
    if (res && res.success) {
      showToast(res.message, 6000);
      if (res.restart_required && componentId === "gui") {
        const banner = document.getElementById("update-status-banner");
        if (banner) {
          banner.className = "update-banner success";
          banner.style.display = "flex";
          banner.innerHTML = `<span>🔄</span><span>${escapeHtml(t("settings.banner_restarting_gui"))}</span>`;
        }
      } else {
        await reloadSystemState();
        await checkForUpdates(false);
      }
    } else {
      showToast(t("toast.update_error", { error: (res && res.message) ? res.message : t("common.unknown_error") }));
      if (btn) {
        btn.disabled = false;
        btn.textContent = t("settings.updates_btn_update");
      }
    }
  } catch (err) {
    showToast(t("toast.update_comp_error", { error: err }));
    if (btn) {
      btn.disabled = false;
      btn.textContent = t("settings.updates_btn_update");
    }
  } finally {
    isUpdatingComponent = false;
    syncUpdateChannelSelectDisabled();
  }
}

async function updateAllComponents() {
  if (isUpdatingComponent || isBatchUpdatingComponents || !lastUpdateCheckResult) return;
  const available = (lastUpdateCheckResult.components || []).filter((c) => c.status === "update_available");
  if (available.length === 0) {
    showToast(t("toast.no_pending_updates"));
    return;
  }

  const order = ["daemon", "bridge", "gui"];
  const sorted = available.sort((a, b) => order.indexOf(a.id) - order.indexOf(b.id));

  const hasSteamComponent = sorted.some((c) => c.id === "daemon" || c.id === "bridge");
  let steamWasRunning = false;
  if (hasSteamComponent) {
    try {
      steamWasRunning = await invokeBackend("is_steam_running");
      if (steamWasRunning) {
        const confirmed = await confirmSteamRestart(t("modal.steam_restart_comp_all"));
        if (!confirmed) {
          showToast(t("toast.update_cancelled"), 3000);
          return;
        }
      }
    } catch (_) {}
  }

  isBatchUpdatingComponents = true;
  syncUpdateChannelSelectDisabled();

  const btnAll = document.getElementById("btn-update-all");
  const btnAllSpan = btnAll ? btnAll.querySelector("span") : null;
  if (btnAll) {
    btnAll.disabled = true;
    if (btnAllSpan) btnAllSpan.textContent = t("settings.updates_btn_updating_batch");
    else btnAll.textContent = t("settings.updates_btn_updating_batch");
  }

  try {
    for (let i = 0; i < sorted.length; i++) {
      const comp = sorted[i];
      const nextHasSteam = sorted.slice(i + 1).some((c) => c.id === "daemon" || c.id === "bridge");
      const shouldReopen = steamWasRunning && !nextHasSteam;
      await updateComponent(comp.id, shouldReopen, steamWasRunning);
    }
  } catch (err) {
    showToast(t("toast.batch_update_error", { error: err }));
    if (steamWasRunning) {
      try {
        const stillRunning = await invokeBackend("is_steam_running");
        if (!stillRunning) {
          await invokeBackend("launch_steam");
        }
      } catch (_) {}
    }
  } finally {
    isBatchUpdatingComponents = false;
    syncUpdateChannelSelectDisabled();
    if (btnAll) {
      btnAll.disabled = false;
      if (btnAllSpan) btnAllSpan.textContent = t("settings.updates_btn_all");
      else btnAll.textContent = t("settings.updates_btn_all");
    }
  }
}

// --------------------------------------------------------------------------
// Logs Loader & Syntax Highlighter
// --------------------------------------------------------------------------
let currentRawLogText = "";
let currentLogTarget = "";
let currentLogLines = [];
const selectedLogLineIndices = new Set();
let lastSelectedLogLineIndex = null;
let copySelectedLogFeedbackTimer = null;
let logSelectionHandlersBound = false;

function updateLogAutoRefreshState() {
  const checkLogAuto = document.getElementById("check-log-auto-refresh");
  const liveDot = document.getElementById("log-live-dot");
  if (!checkLogAuto) return;
  const isAuto = checkLogAuto.checked;
  try {
    localStorage.setItem("chronokeep_log_autorefresh", isAuto ? "true" : "false");
  } catch (_) {}
  if (liveDot) {
    liveDot.style.display = isAuto ? "inline-block" : "none";
  }
}

function splitLogLines(rawText) {
  if (!rawText) return [];
  const normalized = String(rawText).replace(/\r\n/g, "\n").replace(/\r/g, "\n");
  const lines = normalized.split("\n");
  if (normalized.endsWith("\n")) {
    lines.pop();
  }
  return lines;
}

function formatLogSyntax(rawText, selectedIndices = null) {
  if (!rawText) return "";
  const lines = splitLogLines(rawText);
  const selectedSet =
    selectedIndices instanceof Set
      ? selectedIndices
      : Array.isArray(selectedIndices)
        ? new Set(selectedIndices)
        : null;
  return lines
    .map((line, idx) => {
      let escaped = escapeHtml(line);
      // Format timestamp: [YYYY-MM-DD HH:MM:SS]
      escaped = escaped.replace(
        /^(\[\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}\])/,
        '<span class="log-ts">$1</span>'
      );
      // Format tags
      escaped = escaped.replace(/(\[DEBUG\])/g, '<span class="log-tag-debug">[DEBUG]</span>');
      escaped = escaped.replace(/(\[INFO\])/g, '<span class="log-tag-info">[INFO]</span>');
      escaped = escaped.replace(/(\[WARN(?:ING)?\])/g, '<span class="log-tag-warn">$1</span>');
      escaped = escaped.replace(/(\[(?:ERROR|ERRO|FALHA)\])/g, '<span class="log-tag-error">$1</span>');
      // Highlight parameters: app=123, acct=456, port=789
      escaped = escaped.replace(
        /\b(app|acct|port|req|resp)=(\d+)\b/g,
        '<span class="log-param-key">$1=</span><span class="log-param-val">$2</span>'
      );
      const isSelected = Boolean(selectedSet && selectedSet.has(idx));
      return `<span class="log-line${isSelected ? " selected" : ""}" data-line-index="${idx}" aria-selected="${isSelected ? "true" : "false"}">${escaped}</span>`;
    })
    .join("");
}

function getActiveLogNativeSelectionText() {
  if (typeof window.getSelection !== "function") return "";
  const sel = window.getSelection();
  if (!sel || sel.isCollapsed) return "";
  const text = typeof sel.toString === "function" ? sel.toString() : String(sel || "");
  if (!text) return "";
  const output = document.getElementById("log-output");
  if (output && typeof output.contains === "function" && (sel.anchorNode || sel.focusNode)) {
    const anchorInside = sel.anchorNode ? output.contains(sel.anchorNode) : false;
    const focusInside = sel.focusNode ? output.contains(sel.focusNode) : false;
    if (!anchorInside && !focusInside) return "";
  }
  return text;
}

function syncLogLineSelectionDom() {
  const output = document.getElementById("log-output");
  if (!output || typeof output.querySelectorAll !== "function") return;
  const lineEls = output.querySelectorAll(".log-line");
  for (const el of lineEls) {
    const rawIdx =
      el.dataset && el.dataset.lineIndex !== undefined
        ? el.dataset.lineIndex
        : typeof el.getAttribute === "function"
          ? el.getAttribute("data-line-index")
          : null;
    const idx = Number(rawIdx);
    const isSelected = Number.isInteger(idx) && selectedLogLineIndices.has(idx);
    if (el.classList && typeof el.classList.toggle === "function") {
      el.classList.toggle("selected", isSelected);
    }
    if (typeof el.setAttribute === "function") {
      el.setAttribute("aria-selected", isSelected ? "true" : "false");
    }
  }
}

function updateLogSelectionUI() {
  const count = selectedLogLineIndices.size;
  if (copySelectedLogFeedbackTimer) {
    clearTimeout(copySelectedLogFeedbackTimer);
    copySelectedLogFeedbackTimer = null;
  }

  const btnCopySelected = document.getElementById("btn-copy-selected-log");
  if (btnCopySelected) {
    btnCopySelected.disabled = count === 0;
    btnCopySelected.classList.toggle("has-selection", count > 0);
    btnCopySelected.textContent =
      count > 0
        ? t("logs.btn_copy_selected_count", { count })
        : t("logs.btn_copy_selected");
  }

  const btnClearSelection = document.getElementById("btn-clear-log-selection");
  if (btnClearSelection) {
    btnClearSelection.style.display = count > 0 ? "inline-flex" : "none";
    btnClearSelection.textContent = t("logs.btn_clear_selection");
  }

  const hintEl = document.getElementById("log-selection-hint");
  if (hintEl) {
    hintEl.style.display = count > 0 ? "none" : "inline";
    hintEl.textContent = t("logs.selection_hint");
  }
}

function clearLogLineSelection() {
  selectedLogLineIndices.clear();
  lastSelectedLogLineIndex = null;
  syncLogLineSelectionDom();
  updateLogSelectionUI();
}

function handleLogLineClick(lineIndex, modifiers = {}) {
  if (!Number.isInteger(lineIndex) || lineIndex < 0 || lineIndex >= currentLogLines.length) {
    return;
  }

  const shiftKey = Boolean(modifiers && modifiers.shiftKey);
  const ctrlOrMeta = Boolean(modifiers && (modifiers.ctrlKey || modifiers.metaKey));

  if (shiftKey) {
    if (
      lastSelectedLogLineIndex !== null &&
      lastSelectedLogLineIndex >= 0 &&
      lastSelectedLogLineIndex < currentLogLines.length
    ) {
      const start = Math.min(lastSelectedLogLineIndex, lineIndex);
      const end = Math.max(lastSelectedLogLineIndex, lineIndex);
      if (!ctrlOrMeta) {
        selectedLogLineIndices.clear();
      }
      for (let i = start; i <= end; i++) {
        selectedLogLineIndices.add(i);
      }
    } else {
      selectedLogLineIndices.clear();
      selectedLogLineIndices.add(lineIndex);
      lastSelectedLogLineIndex = lineIndex;
    }
  } else if (ctrlOrMeta) {
    if (selectedLogLineIndices.has(lineIndex)) {
      selectedLogLineIndices.delete(lineIndex);
    } else {
      selectedLogLineIndices.add(lineIndex);
    }
    lastSelectedLogLineIndex = selectedLogLineIndices.size > 0 ? lineIndex : null;
  } else {
    if (selectedLogLineIndices.size === 1 && selectedLogLineIndices.has(lineIndex)) {
      selectedLogLineIndices.clear();
      lastSelectedLogLineIndex = null;
    } else {
      selectedLogLineIndices.clear();
      selectedLogLineIndices.add(lineIndex);
      lastSelectedLogLineIndex = lineIndex;
    }
  }

  syncLogLineSelectionDom();
  updateLogSelectionUI();
}

function getSelectedLogLinesPayload() {
  const indices = Array.from(selectedLogLineIndices)
    .filter((idx) => Number.isInteger(idx) && idx >= 0 && idx < currentLogLines.length)
    .sort((a, b) => a - b);
  const lines = indices.map((idx) => currentLogLines[idx]);
  return {
    indices,
    lines,
    count: lines.length,
    text: lines.join("\n"),
  };
}

async function copySelectedLogLines() {
  const payload = getSelectedLogLinesPayload();
  if (payload.count === 0) return false;

  const toastMsg =
    payload.count === 1
      ? t("logs.toast_copied_line_one")
      : t("logs.toast_copied_lines_many", { count: payload.count });

  if (payload.text.length > 0) {
    await copyTextToClipboard(payload.text, toastMsg);
  } else {
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText("");
      }
    } catch (_) {}
    showToast(toastMsg);
  }

  const btnCopySelected = document.getElementById("btn-copy-selected-log");
  if (btnCopySelected) {
    btnCopySelected.textContent = t("logs.btn_copied");
    if (copySelectedLogFeedbackTimer) {
      clearTimeout(copySelectedLogFeedbackTimer);
    }
    copySelectedLogFeedbackTimer = setTimeout(() => {
      copySelectedLogFeedbackTimer = null;
      updateLogSelectionUI();
    }, 1800);
  }

  return true;
}

function getSelectedLogLinesState() {
  return {
    target: currentLogTarget,
    lineCount: currentLogLines.length,
    selectedIndices: Array.from(selectedLogLineIndices).sort((a, b) => a - b),
    anchorIndex: lastSelectedLogLineIndex,
  };
}

function setupLogSelectionHandlers() {
  if (logSelectionHandlersBound) return;
  logSelectionHandlersBound = true;

  const output = document.getElementById("log-output");
  const btnCopySelected = document.getElementById("btn-copy-selected-log");
  const btnClearSelection = document.getElementById("btn-clear-log-selection");

  output?.addEventListener("mousedown", (e) => {
    if (!e || !e.shiftKey) return;
    const lineEl =
      e.target && typeof e.target.closest === "function" ? e.target.closest(".log-line") : null;
    if (lineEl) {
      e.preventDefault();
    }
  });

  output?.addEventListener("click", (e) => {
    if (!e) return;
    const lineEl =
      e.target && typeof e.target.closest === "function" ? e.target.closest(".log-line") : null;
    if (!lineEl) return;
    if (!e.shiftKey && getActiveLogNativeSelectionText().length > 0) {
      return;
    }
    const rawIdx =
      lineEl.dataset && lineEl.dataset.lineIndex !== undefined
        ? lineEl.dataset.lineIndex
        : typeof lineEl.getAttribute === "function"
          ? lineEl.getAttribute("data-line-index")
          : null;
    const idx = Number(rawIdx);
    handleLogLineClick(idx, {
      shiftKey: Boolean(e.shiftKey),
      ctrlKey: Boolean(e.ctrlKey),
      metaKey: Boolean(e.metaKey),
    });
  });

  btnCopySelected?.addEventListener("click", () => {
    copySelectedLogLines();
  });

  btnClearSelection?.addEventListener("click", () => {
    clearLogLineSelection();
  });

  document.addEventListener("keydown", (e) => {
    if (!e) return;
    const pageLogs = document.getElementById("page-logs");
    if (!pageLogs || !pageLogs.classList.contains("active")) return;
    if (isHigherModalOpen()) return;
    if (onboardingWizard && onboardingWizard.getState().isOpen) return;

    const activeEl = document.activeElement;
    if (activeEl && activeEl !== output) {
      const tag = String(activeEl.tagName || "").toUpperCase();
      if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || activeEl.isContentEditable) {
        return;
      }
    }

    const keyLower = String(e.key || "").toLowerCase();
    if ((e.ctrlKey || e.metaKey) && !e.altKey && keyLower === "c") {
      const nativeSelText =
        typeof window.getSelection === "function"
          ? String(window.getSelection()?.toString() || "")
          : "";
      if (nativeSelText.length > 0) {
        return;
      }
      if (selectedLogLineIndices.size > 0) {
        e.preventDefault();
        copySelectedLogLines();
      }
      return;
    }

    if (e.key === "Escape" && selectedLogLineIndices.size > 0) {
      e.preventDefault();
      clearLogLineSelection();
    }
  });
}

async function loadLogs(isSilentAutoRefresh = false) {
  const output = document.getElementById("log-output");
  const target = document.getElementById("select-log-target")?.value || "daemon";
  const badge = document.getElementById("terminal-target-badge");
  const statLines = document.getElementById("terminal-lines-count");
  const statUpdated = document.getElementById("terminal-last-updated");

  if (!output) return;

  if (target !== currentLogTarget) {
    clearLogLineSelection();
    currentLogTarget = target;
  }

  const fileName = target === "bridge" ? "chronokeep_bridge.log" : "chrono_daemon.log";
  if (badge) badge.textContent = fileName;

  if (!isSilentAutoRefresh) {
    output.textContent = t("logs.loading_file", { file: fileName });
  }

  try {
    const inputSteam = document.getElementById("input-steam-dir")?.value?.trim();
    const steamDir = inputSteam || appConfig.steam_dir;
    const content = await invokeBackend("get_logs", {
      logName: target,
      maxLines: 400,
      steamDir: steamDir || null,
    });

    const normalizedContent = content || "";
    const newLines = splitLogLines(normalizedContent);
    const nonEmptyCount = newLines.filter((l) => l.trim().length > 0).length;

    if (statLines) {
      statLines.textContent = t("logs.lines_count", { count: nonEmptyCount });
    }
    if (statUpdated) {
      const now = new Date();
      statUpdated.textContent = t("logs.updated_at", { time: now.toLocaleTimeString() });
    }

    if (!normalizedContent || normalizedContent.trim().length === 0) {
      currentRawLogText = "";
      currentLogLines = [];
      clearLogLineSelection();
      output.textContent = t("logs.empty_file");
      return;
    }

    if (
      isSilentAutoRefresh &&
      normalizedContent === currentRawLogText &&
      currentLogLines.length > 0 &&
      output.innerHTML.includes("log-line")
    ) {
      return;
    }

    const previousLines = currentLogLines;
    if (selectedLogLineIndices.size > 0) {
      let allPreserved = true;
      for (const idx of selectedLogLineIndices) {
        if (idx < 0 || idx >= newLines.length || newLines[idx] !== previousLines[idx]) {
          allPreserved = false;
          break;
        }
      }
      if (!allPreserved) {
        selectedLogLineIndices.clear();
        lastSelectedLogLineIndex = null;
      }
    }

    currentRawLogText = normalizedContent;
    currentLogLines = newLines;

    const isNearBottom = output.scrollHeight - output.scrollTop - output.clientHeight < 60;
    output.innerHTML = formatLogSyntax(normalizedContent, selectedLogLineIndices);
    updateLogSelectionUI();

    if (!isSilentAutoRefresh || isNearBottom) {
      output.scrollTop = output.scrollHeight;
    }
  } catch (e) {
    output.textContent = t("logs.error_loading", { error: e });
  }
}

window.formatLogSyntax = formatLogSyntax;
window.loadLogs = loadLogs;
window.handleLogLineClick = handleLogLineClick;
window.clearLogLineSelection = clearLogLineSelection;
window.copySelectedLogLines = copySelectedLogLines;
window.getSelectedLogLinesState = getSelectedLogLinesState;
window.getSelectedLogLinesPayload = getSelectedLogLinesPayload;

// --------------------------------------------------------------------------
// First-Run Onboarding Wizard Integration
// --------------------------------------------------------------------------
let onboardingWizard = null;
let pendingMinimizedOnboardingCheck = false;
let windowRevealListenerRegistered = false;
let windowRevealEventReceived = false;

function isLocalOnboardingCompleted() {
  try {
    return localStorage.getItem("chronokeep_onboarding_completed") === "true";
  } catch (_) {
    return false;
  }
}

async function persistOnboardingCompleted(completed) {
  const value = Boolean(completed);
  try {
    localStorage.setItem("chronokeep_onboarding_completed", value ? "true" : "false");
  } catch (_) {}
  if (sysInfoCache) {
    sysInfoCache.onboarding_completed = value;
  }
  try {
    await invokeBackend("set_onboarding_completed", { completed: value });
  } catch (err) {
    console.warn("Failed to persist onboarding_completed:", err);
  }
}

function isHigherModalOpen() {
  const overlays = document.querySelectorAll(".fluent-dialog-overlay");
  for (const el of overlays) {
    if (!el) continue;
    const inlineDisplay = el.style ? el.style.display : "";
    if (inlineDisplay && inlineDisplay !== "none") {
      return true;
    }
    try {
      const computed = window.getComputedStyle(el);
      if (computed && computed.display !== "none") {
        return true;
      }
    } catch (_) {}
  }
  return false;
}

function renderWizardWelcomeBody() {
  return `
    <div class="wizard-welcome-hero">
      <img src="app-logo.png" alt="ChronoKeep" class="wizard-welcome-logo">
      <h2 id="wizard-step-heading" class="wizard-step-title">${escapeHtml(t("wizard.welcome_title"))}</h2>
      <p class="wizard-step-subtitle">${escapeHtml(t("wizard.welcome_subtitle"))}</p>
      <p class="wizard-welcome-desc">${escapeHtml(t("wizard.welcome_desc"))}</p>
    </div>

    <div class="wizard-overview-cards">
      <div class="wizard-overview-card">
        <div class="wizard-overview-card-head">
          <div class="card-icon-box orange">
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
              <path d="M18 10h-1.26A8 8 0 1 0 9 20h9a5 5 0 0 0 0-10z"></path>
            </svg>
          </div>
          <span class="wizard-overview-card-title">${escapeHtml(t("wizard.welcome_step1_title"))}</span>
        </div>
        <p class="wizard-overview-card-desc">${escapeHtml(t("wizard.welcome_step1_desc"))}</p>
      </div>

      <div class="wizard-overview-card">
        <div class="wizard-overview-card-head">
          <div class="card-icon-box blue">
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
              <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"></path>
              <polyline points="7 10 12 15 17 10"></polyline>
              <line x1="12" y1="15" x2="12" y2="3"></line>
            </svg>
          </div>
          <span class="wizard-overview-card-title">${escapeHtml(t("wizard.welcome_step2_title"))}</span>
        </div>
        <p class="wizard-overview-card-desc">${escapeHtml(t("wizard.welcome_step2_desc"))}</p>
      </div>
    </div>

    <div class="wizard-note-box">${escapeHtml(t("wizard.welcome_safe_note"))}</div>
  `;
}

function renderWizardGDriveBody(state) {
  const headerHtml = `
    <div class="wizard-step-header">
      <h2 id="wizard-step-heading" class="wizard-step-title">${escapeHtml(t("wizard.gdrive_title"))}</h2>
      <p class="wizard-step-subtitle">${escapeHtml(t("wizard.gdrive_subtitle"))}</p>
    </div>
  `;

  if (state.gdriveBusy && state.gdrivePhase === "connecting") {
    return `
      ${headerHtml}
      <div class="wizard-loading-box">
        <span class="fluent-spinner"></span>
        <div>
          <div class="wizard-status-title">${escapeHtml(t("wizard.gdrive_connecting_title"))}</div>
          <div class="wizard-status-desc">${escapeHtml(t("wizard.gdrive_connecting_desc"))}</div>
        </div>
      </div>
    `;
  }

  if (state.gdriveBusy && state.gdrivePhase === "discovering") {
    return `
      ${headerHtml}
      <div class="wizard-loading-box">
        <span class="fluent-spinner"></span>
        <div>
          <div class="wizard-status-title">${escapeHtml(t("wizard.gdrive_discovering_title"))}</div>
          <div class="wizard-status-desc">${escapeHtml(t("wizard.gdrive_discovering_desc"))}</div>
        </div>
      </div>
    `;
  }

  if (state.gdriveConnected) {
    const disc = state.cloudDiscovery || {};
    const discStatus = disc.status || "idle";

    if (state.gdrivePhase === "error" || discStatus === "error" || discStatus === "auth_expired") {
      const errDetail = state.gdriveError || disc.error || disc.message || t("common.unknown_error");
      return `
        ${headerHtml}
        <div class="wizard-status-card is-warning">
          <div class="wizard-status-card-top">
            <div class="wizard-status-card-info">
              <div class="card-icon-box orange">
                <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                  <path d="M10.29 3.86L1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z"></path>
                  <line x1="12" y1="9" x2="12" y2="13"></line>
                  <line x1="12" y1="17" x2="12.01" y2="17"></line>
                </svg>
              </div>
              <div>
                <div class="wizard-status-title">${escapeHtml(t("wizard.gdrive_error_title"))}</div>
                <div class="wizard-status-desc">${escapeHtml(errDetail)}</div>
              </div>
            </div>
            <span class="status-pill active">${escapeHtml(t("wizard.gdrive_connected_badge"))}</span>
          </div>
          <div class="wizard-status-actions">
            <button type="button" class="btn btn-primary btn-sm" data-wizard-action="retry-discovery">${escapeHtml(t("wizard.gdrive_btn_retry"))}</button>
            ${discStatus === "auth_expired" ? `<button type="button" class="btn btn-secondary btn-sm" data-wizard-action="connect-gdrive">${escapeHtml(t("wizard.gdrive_btn_connect"))}</button>` : ""}
          </div>
        </div>
      `;
    }

    if (discStatus === "found" && Number(disc.gamesCount) > 0) {
      const foundTitle = t("wizard.gdrive_found_title", { games: disc.gamesCount });
      const foundDesc = t("wizard.gdrive_found_desc", {
        saves: disc.savesCount || 0,
        size: disc.totalSizeFormatted || "0 B",
      });
      return `
        ${headerHtml}
        <div class="wizard-status-card is-success">
          <div class="wizard-status-card-top">
            <div class="wizard-status-card-info">
              <div class="card-icon-box green">
                <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                  <polyline points="20 6 9 17 4 12"></polyline>
                </svg>
              </div>
              <div>
                <div class="wizard-status-title">${escapeHtml(foundTitle)}</div>
                <div class="wizard-status-desc">${escapeHtml(foundDesc)}</div>
              </div>
            </div>
            <span class="status-pill active">${escapeHtml(t("wizard.status_completed"))}</span>
          </div>
          <div class="wizard-status-actions">
            <button type="button" class="btn btn-secondary btn-sm" data-wizard-action="retry-discovery">${escapeHtml(t("wizard.gdrive_btn_rescan"))}</button>
          </div>
        </div>
      `;
    }

    return `
      ${headerHtml}
      <div class="wizard-status-card is-success">
        <div class="wizard-status-card-top">
          <div class="wizard-status-card-info">
            <div class="card-icon-box green">
              <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                <polyline points="20 6 9 17 4 12"></polyline>
              </svg>
            </div>
            <div>
              <div class="wizard-status-title">${escapeHtml(t("wizard.gdrive_empty_title"))}</div>
              <div class="wizard-status-desc">${escapeHtml(t("wizard.gdrive_empty_desc"))}</div>
            </div>
          </div>
          <span class="status-pill active">${escapeHtml(t("wizard.status_completed"))}</span>
        </div>
        <div class="wizard-status-actions">
          <button type="button" class="btn btn-secondary btn-sm" data-wizard-action="retry-discovery">${escapeHtml(t("wizard.gdrive_btn_rescan"))}</button>
        </div>
      </div>
    `;
  }

  if (state.gdrivePhase === "error" && state.gdriveError) {
    return `
      ${headerHtml}
      <div class="wizard-status-card is-error">
        <div class="wizard-status-card-top">
          <div class="wizard-status-card-info">
            <div class="card-icon-box orange">
              <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                <circle cx="12" cy="12" r="10"></circle>
                <line x1="15" y1="9" x2="9" y2="15"></line>
                <line x1="9" y1="9" x2="15" y2="15"></line>
              </svg>
            </div>
            <div>
              <div class="wizard-status-title">${escapeHtml(t("wizard.gdrive_auth_error_title"))}</div>
              <div class="wizard-status-desc">${escapeHtml(state.gdriveError)}</div>
            </div>
          </div>
        </div>
        <div class="wizard-status-actions">
          <button type="button" class="btn btn-primary" data-wizard-action="connect-gdrive">${escapeHtml(t("wizard.gdrive_btn_retry"))}</button>
        </div>
      </div>
    `;
  }

  return `
    ${headerHtml}
    <div class="wizard-status-card">
      <div class="wizard-status-card-top">
        <div class="wizard-status-card-info">
          <div class="card-icon-box orange">
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
              <path d="M18 10h-1.26A8 8 0 1 0 9 20h9a5 5 0 0 0 0-10z"></path>
            </svg>
          </div>
          <div>
            <div class="wizard-status-title">${escapeHtml(t("wizard.gdrive_disconnected_title"))}</div>
            <div class="wizard-status-desc">${escapeHtml(t("wizard.gdrive_disconnected_desc"))}</div>
          </div>
        </div>
        <span class="status-pill">${escapeHtml(t("wizard.status_pending"))}</span>
      </div>
      <div class="wizard-status-actions">
        <button type="button" class="btn btn-primary" data-wizard-action="connect-gdrive">${escapeHtml(t("wizard.gdrive_btn_connect"))}</button>
      </div>
    </div>
  `;
}

function renderWizardDependenciesBody(state) {
  const view = state.depsView || {};
  const headerHtml = `
    <div class="wizard-step-header">
      <h2 id="wizard-step-heading" class="wizard-step-title">${escapeHtml(t("wizard.deps_title"))}</h2>
      <p class="wizard-step-subtitle">${escapeHtml(t("wizard.deps_subtitle"))}</p>
    </div>
  `;

  if (view.status === "installing") {
    return `
      ${headerHtml}
      <div class="wizard-loading-box">
        <span class="fluent-spinner"></span>
        <div>
          <div class="wizard-status-title">${escapeHtml(t("wizard.deps_installing_title"))}</div>
          <div class="wizard-status-desc">${escapeHtml(t("wizard.deps_installing_desc"))}</div>
        </div>
      </div>
    `;
  }

  if (view.status === "loading") {
    return `
      ${headerHtml}
      <div class="wizard-loading-box">
        <span class="fluent-spinner"></span>
        <div>
          <div class="wizard-status-title">${escapeHtml(t("wizard.deps_checking"))}</div>
        </div>
      </div>
    `;
  }

  if (view.status === "error") {
    return `
      ${headerHtml}
      <div class="wizard-status-card is-error">
        <div class="wizard-status-card-top">
          <div class="wizard-status-card-info">
            <div>
              <div class="wizard-status-title">${escapeHtml(t("wizard.deps_check_error_title"))}</div>
              <div class="wizard-status-desc">${escapeHtml(state.depsError || t("common.unknown_error"))}</div>
            </div>
          </div>
        </div>
        <div class="wizard-status-actions">
          <button type="button" class="btn btn-secondary btn-sm" data-wizard-action="refresh-deps">${escapeHtml(t("wizard.deps_btn_refresh"))}</button>
        </div>
      </div>
    `;
  }

  let statusCardHtml = "";
  if (view.status === "completed") {
    statusCardHtml = `
      <div class="wizard-status-card is-success">
        <div class="wizard-status-card-top">
          <div class="wizard-status-card-info">
            <div class="card-icon-box green">
              <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                <polyline points="20 6 9 17 4 12"></polyline>
              </svg>
            </div>
            <div>
              <div class="wizard-status-title">${escapeHtml(t("wizard.deps_completed_title"))}</div>
              <div class="wizard-status-desc">${escapeHtml(t("wizard.deps_completed_desc"))}</div>
            </div>
          </div>
          <span class="status-pill active">${escapeHtml(t("wizard.status_completed"))}</span>
        </div>
      </div>
    `;
  } else if (view.status === "missing_required") {
    statusCardHtml = `
      <div class="wizard-status-card is-error">
        <div class="wizard-status-card-top">
          <div class="wizard-status-card-info">
            <div class="card-icon-box orange">
              <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                <circle cx="12" cy="12" r="10"></circle>
                <line x1="15" y1="9" x2="9" y2="15"></line>
                <line x1="9" y1="9" x2="15" y2="15"></line>
              </svg>
            </div>
            <div>
              <div class="wizard-status-title">${escapeHtml(t("wizard.deps_missing_req_title"))}</div>
              <div class="wizard-status-desc">${escapeHtml(t("wizard.deps_missing_req_desc"))}</div>
            </div>
          </div>
          <span class="status-pill error">${escapeHtml(t("wizard.status_pending"))}</span>
        </div>
        <div class="wizard-status-actions">
          <button type="button" class="btn btn-secondary btn-sm" data-wizard-action="refresh-deps">${escapeHtml(t("wizard.deps_btn_refresh"))}</button>
        </div>
      </div>
    `;
  } else if (view.status === "legacy_repair") {
    statusCardHtml = `
      <div class="wizard-status-card is-warning">
        <div class="wizard-status-card-top">
          <div class="wizard-status-card-info">
            <div class="card-icon-box orange">
              <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                <path d="M10.29 3.86L1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z"></path>
                <line x1="12" y1="9" x2="12" y2="13"></line>
                <line x1="12" y1="17" x2="12.01" y2="17"></line>
              </svg>
            </div>
            <div>
              <div class="wizard-status-title">${escapeHtml(t("wizard.deps_legacy_title"))}</div>
              <div class="wizard-status-desc">${escapeHtml(t("wizard.deps_legacy_desc"))}</div>
            </div>
          </div>
          <span class="status-pill warning">${escapeHtml(t("wizard.status_pending"))}</span>
        </div>
        <div class="wizard-status-actions">
          ${view.canInstall ? `<button type="button" class="btn btn-primary btn-sm" data-wizard-action="install-deps">${escapeHtml(t("wizard.deps_btn_repair_install"))}</button>` : ""}
          <button type="button" class="btn btn-secondary btn-sm" data-wizard-action="refresh-deps">${escapeHtml(t("wizard.deps_btn_refresh"))}</button>
        </div>
      </div>
    `;
  } else {
    statusCardHtml = `
      <div class="wizard-status-card">
        <div class="wizard-status-card-top">
          <div class="wizard-status-card-info">
            <div class="card-icon-box blue">
              <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"></path>
                <polyline points="7 10 12 15 17 10"></polyline>
                <line x1="12" y1="15" x2="12" y2="3"></line>
              </svg>
            </div>
            <div>
              <div class="wizard-status-title">${escapeHtml(t("wizard.deps_ready_title"))}</div>
              <div class="wizard-status-desc">${escapeHtml(t("wizard.deps_ready_desc"))}</div>
            </div>
          </div>
          <span class="status-pill">${escapeHtml(t("wizard.status_pending"))}</span>
        </div>
        <div class="wizard-status-actions">
          ${view.canInstall ? `<button type="button" class="btn btn-primary btn-sm" data-wizard-action="install-deps">${escapeHtml(t("wizard.deps_btn_install"))}</button>` : ""}
          <button type="button" class="btn btn-secondary btn-sm" data-wizard-action="refresh-deps">${escapeHtml(t("wizard.deps_btn_refresh"))}</button>
        </div>
      </div>
    `;
  }

  let feedbackHtml = "";
  if (state.depsInstallStage === "cancelled") {
    feedbackHtml += `<div class="wizard-note-box is-warning">${escapeHtml(t("wizard.deps_cancelled_note"))}</div>`;
  } else if (state.depsInstallStage === "failed") {
    feedbackHtml += `
      <div class="wizard-note-box is-error">
        <strong>${escapeHtml(t("wizard.deps_install_error_title"))}:</strong> ${escapeHtml(state.depsInstallError || t("common.unknown_error"))}
      </div>
    `;
  }

  if (view.canInstall && !view.isCompleted) {
    feedbackHtml += `<div class="wizard-note-box">${escapeHtml(t("wizard.deps_disclaimer_note"))}</div>`;
  }

  if (view.hasMissingThirdParty && !view.hasMissingRequired && !view.isCompleted) {
    feedbackHtml += `<div class="wizard-note-box">${escapeHtml(t("wizard.deps_tp_note"))}</div>`;
  }

  // ChronoKeep Steam component status item
  const ckStatusText = view.legacyBridge
    ? t("wizard.deps_steam_component_legacy")
    : view.isInstalled
      ? t("wizard.deps_steam_component_installed")
      : t("wizard.deps_steam_component_pending");
  const ckPillClass = view.legacyBridge
    ? "warning"
    : view.isInstalled
      ? "active"
      : "";

  const itemsHtml = [
    `
      <div class="wizard-dep-item">
        <div class="wizard-dep-item-main">
          <div style="flex: 1; min-width: 0;">
            <div class="wizard-dep-item-title-row">
              <span class="wizard-dep-item-name">${escapeHtml(t("wizard.deps_steam_component_name"))}</span>
              <span class="status-pill ${ckPillClass}">${escapeHtml(ckStatusText)}</span>
            </div>
          </div>
        </div>
      </div>
    `,
    ...(view.items || []).map((item) => {
      const pillClass = item.is_installed ? "active" : item.is_required ? "error" : "warning";
      let actionBtnHtml = "";
      if (item.action_type === "download" || item.action_type === "search") {
        const btnStyle = item.action_type === "download" ? "btn-primary" : "btn-secondary";
        actionBtnHtml = `
          <div style="margin-top: 8px;">
            <button type="button" class="btn ${btnStyle} btn-sm" data-wizard-external-url="${escapeHtml(item.action_target || "")}">
              ${escapeHtml(item.action_label || "")}
            </button>
          </div>
        `;
      } else if (item.action_type === "repair_bridge" && view.canInstall) {
        actionBtnHtml = `
          <div style="margin-top: 8px;">
            <button type="button" class="btn btn-primary btn-sm" data-wizard-action="install-deps">
              ${escapeHtml(item.action_label || t("wizard.deps_btn_repair_install"))}
            </button>
          </div>
        `;
      }
      return `
        <div class="wizard-dep-item">
          <div class="wizard-dep-item-main">
            <div style="flex: 1; min-width: 0;">
              <div class="wizard-dep-item-title-row">
                <span class="wizard-dep-item-name">${escapeHtml(item.name || "")}</span>
                <span class="status-pill ${pillClass}">${escapeHtml(item.status_text || "")}</span>
              </div>
              <div class="wizard-dep-item-desc">${escapeHtml(item.description || "")}</div>
              ${actionBtnHtml}
            </div>
          </div>
        </div>
      `;
    }),
  ].join("");

  return `
    ${headerHtml}
    ${statusCardHtml}
    ${feedbackHtml}
    <div class="wizard-deps-list">${itemsHtml}</div>
  `;
}

function renderWizardSummaryBody(state) {
  const summary = state.summary || {};
  const allDone = summary.gdriveStatus === "connected" && summary.depsStatus === "installed";
  const subtitle = allDone
    ? t("wizard.summary_subtitle_complete")
    : t("wizard.summary_subtitle_partial");

  let gdriveDesc = t("wizard.summary_gdrive_pending");
  if (summary.gdriveStatus === "connected") {
    if (summary.cloudDiscoveryStatus === "found" && summary.cloudGamesCount > 0) {
      gdriveDesc = t("wizard.summary_gdrive_connected_found", {
        games: summary.cloudGamesCount,
        saves: summary.cloudSavesCount,
        size: summary.cloudTotalSizeFormatted,
      });
    } else if (summary.cloudDiscoveryStatus === "empty") {
      gdriveDesc = t("wizard.summary_gdrive_connected_empty");
    } else {
      gdriveDesc = t("wizard.summary_gdrive_connected_basic");
    }
  }

  const depsDesc =
    summary.depsStatus === "installed"
      ? t("wizard.summary_deps_installed")
      : t("wizard.summary_deps_pending");

  const cloudShortcutHtml = summary.showCloudGamesShortcut
    ? `
      <div class="wizard-cloud-shortcut-card">
        <div class="wizard-cloud-shortcut-text">
          <span class="wizard-cloud-shortcut-title">${escapeHtml(t("wizard.summary_cloud_callout_title", { games: summary.cloudGamesCount }))}</span>
          <span class="wizard-cloud-shortcut-desc">${escapeHtml(t("wizard.summary_cloud_callout_desc", { saves: summary.cloudSavesCount, size: summary.cloudTotalSizeFormatted }))}</span>
        </div>
        <button type="button" class="btn btn-primary btn-sm" data-wizard-action="finish-open-cloud">${escapeHtml(t("wizard.btn_view_cloud_games"))}</button>
      </div>
    `
    : "";

  return `
    <div class="wizard-step-header">
      <h2 id="wizard-step-heading" class="wizard-step-title">${escapeHtml(t("wizard.summary_title"))}</h2>
      <p class="wizard-step-subtitle">${escapeHtml(subtitle)}</p>
    </div>

    <div class="wizard-summary-grid">
      <div class="wizard-summary-card">
        <div class="wizard-summary-card-head">
          <span class="wizard-summary-card-title">${escapeHtml(t("wizard.summary_gdrive_title"))}</span>
          <span class="status-pill ${summary.gdriveStatus === "connected" ? "active" : "warning"}">
            ${escapeHtml(summary.gdriveStatus === "connected" ? t("wizard.status_completed") : t("wizard.status_pending"))}
          </span>
        </div>
        <p class="wizard-summary-card-desc">${escapeHtml(gdriveDesc)}</p>
      </div>

      <div class="wizard-summary-card">
        <div class="wizard-summary-card-head">
          <span class="wizard-summary-card-title">${escapeHtml(t("wizard.summary_deps_title"))}</span>
          <span class="status-pill ${summary.depsStatus === "installed" ? "active" : "warning"}">
            ${escapeHtml(summary.depsStatus === "installed" ? t("wizard.status_completed") : t("wizard.status_pending"))}
          </span>
        </div>
        <p class="wizard-summary-card-desc">${escapeHtml(depsDesc)}</p>
      </div>
    </div>

    ${cloudShortcutHtml}
  `;
}

function renderOnboardingWizard(state) {
  const overlay = document.getElementById("onboarding-wizard-overlay");
  if (!overlay) return;

  if (!state || !state.isOpen) {
    overlay.style.display = "none";
    return;
  }

  overlay.style.display = "flex";

  const stepperEl = document.getElementById("wizard-stepper");
  const progressTextEl = document.getElementById("wizard-progress-text");
  const dot1 = document.getElementById("wizard-step-dot-1");
  const dot2 = document.getElementById("wizard-step-dot-2");
  const btnClose = document.getElementById("btn-wizard-close");
  const bodyEl = document.getElementById("wizard-body");
  const btnLater = document.getElementById("btn-wizard-later");
  const btnBack = document.getElementById("btn-wizard-back");
  const btnSkip = document.getElementById("btn-wizard-skip");
  const btnSecondary = document.getElementById("btn-wizard-secondary-action");
  const btnPrimary = document.getElementById("btn-wizard-primary");

  if (btnClose) {
    const closeLabel = t("wizard.close_aria");
    btnClose.setAttribute("aria-label", closeLabel);
    btnClose.setAttribute("title", closeLabel);
    btnClose.disabled = Boolean(state.depsInstalling);
  }

  const showStepper = state.step === "gdrive" || state.step === "dependencies";
  if (stepperEl) {
    stepperEl.style.display = showStepper ? "flex" : "none";
  }
  if (progressTextEl && showStepper) {
    progressTextEl.textContent = t("wizard.progress_step", {
      current: state.stepIndex,
      total: state.totalSteps,
    });
  }
  if (dot1) {
    dot1.className = "wizard-step-pill";
    if (state.step === "gdrive") dot1.classList.add("active");
    else if (state.step === "dependencies" || state.step === "summary" || state.gdriveConnected) {
      dot1.classList.add("completed");
    }
  }
  if (dot2) {
    dot2.className = "wizard-step-pill";
    if (state.step === "dependencies") dot2.classList.add("active");
    else if (state.step === "summary" || (state.depsView && state.depsView.isCompleted)) {
      dot2.classList.add("completed");
    }
  }

  if (bodyEl) {
    if (state.step === "welcome") {
      bodyEl.innerHTML = renderWizardWelcomeBody();
    } else if (state.step === "gdrive") {
      bodyEl.innerHTML = renderWizardGDriveBody(state);
    } else if (state.step === "dependencies") {
      bodyEl.innerHTML = renderWizardDependenciesBody(state);
    } else if (state.step === "summary") {
      bodyEl.innerHTML = renderWizardSummaryBody(state);
    }

    bodyEl.querySelectorAll("[data-wizard-action]").forEach((btn) => {
      const action = btn.getAttribute("data-wizard-action");
      btn.onclick = () => {
        if (!onboardingWizard) return;
        if (action === "connect-gdrive") onboardingWizard.connectGDrive();
        else if (action === "retry-discovery") onboardingWizard.retryCloudDiscovery({ force: true });
        else if (action === "refresh-deps") onboardingWizard.refreshDependencies();
        else if (action === "install-deps") onboardingWizard.installDependencies();
        else if (action === "finish-open-cloud") onboardingWizard.finish({ openCloudTab: true });
      };
    });

    bodyEl.querySelectorAll("[data-wizard-external-url]").forEach((btn) => {
      const url = btn.getAttribute("data-wizard-external-url");
      btn.onclick = () => {
        if (url) window.openExternalUrl(url);
      };
    });
  }

  // Footer controls per step
  if (btnLater) {
    btnLater.textContent = t("wizard.btn_configure_later");
    btnLater.style.display = state.step === "summary" ? "none" : "inline-flex";
    btnLater.disabled = Boolean(state.depsInstalling);
    btnLater.onclick = () => onboardingWizard && onboardingWizard.dismiss();
  }

  if (btnBack) {
    btnBack.textContent = t("wizard.btn_back");
    btnBack.style.display = state.step === "welcome" ? "none" : "inline-flex";
    btnBack.disabled = Boolean(state.depsInstalling);
    btnBack.onclick = () => onboardingWizard && onboardingWizard.goBack();
  }

  if (btnSkip) {
    btnSkip.textContent = t("wizard.btn_skip");
    const showSkip =
      (state.step === "gdrive" && !state.gdriveConnected) ||
      (state.step === "dependencies" && !(state.depsView && state.depsView.isCompleted));
    btnSkip.style.display = showSkip ? "inline-flex" : "none";
    btnSkip.disabled = Boolean(state.depsInstalling);
    btnSkip.onclick = () => onboardingWizard && onboardingWizard.skipCurrentStep();
  }

  if (btnSecondary) {
    if (state.step === "summary" && state.summary && state.summary.showCloudGamesShortcut) {
      btnSecondary.textContent = t("wizard.btn_view_cloud_games");
      btnSecondary.style.display = "inline-flex";
      btnSecondary.disabled = false;
      btnSecondary.onclick = () => onboardingWizard && onboardingWizard.finish({ openCloudTab: true });
    } else {
      btnSecondary.style.display = "none";
      btnSecondary.onclick = null;
    }
  }

  if (btnPrimary) {
    if (state.step === "welcome") {
      btnPrimary.style.display = "inline-flex";
      btnPrimary.disabled = false;
      btnPrimary.textContent = t("wizard.btn_start");
      btnPrimary.onclick = () => onboardingWizard && onboardingWizard.startFromWelcome();
    } else if (state.step === "gdrive") {
      if (state.gdriveConnected) {
        btnPrimary.style.display = "inline-flex";
        btnPrimary.disabled = false;
        btnPrimary.textContent = t("wizard.btn_next");
        btnPrimary.onclick = () => onboardingWizard && onboardingWizard.goNext();
      } else {
        btnPrimary.style.display = "none";
        btnPrimary.onclick = null;
      }
    } else if (state.step === "dependencies") {
      const view = state.depsView || {};
      if (view.isCompleted) {
        btnPrimary.style.display = "inline-flex";
        btnPrimary.disabled = false;
        btnPrimary.textContent = t("wizard.btn_next");
        btnPrimary.onclick = () => onboardingWizard && onboardingWizard.goNext();
      } else if (view.canInstall && !state.depsLoading && !state.depsInstalling) {
        btnPrimary.style.display = "inline-flex";
        btnPrimary.disabled = false;
        btnPrimary.textContent = view.legacyBridge
          ? t("wizard.deps_btn_repair_install")
          : t("wizard.deps_btn_install");
        btnPrimary.onclick = () => onboardingWizard && onboardingWizard.installDependencies();
      } else {
        btnPrimary.style.display = "none";
        btnPrimary.onclick = null;
      }
    } else if (state.step === "summary") {
      btnPrimary.style.display = "inline-flex";
      btnPrimary.disabled = false;
      btnPrimary.textContent = t("wizard.btn_finish");
      btnPrimary.onclick = () => onboardingWizard && onboardingWizard.finish({ openCloudTab: false });
    }
  }
}

function setupOnboardingWizard() {
  if (typeof window.createOnboardingWizardController !== "function") {
    return;
  }

  onboardingWizard = window.createOnboardingWizardController({
    getSystemInfo: async () => {
      const info = await invokeBackend("get_system_info");
      if (info) {
        sysInfoCache = info;
        refreshSystemInfoUI();
      }
      return sysInfoCache;
    },
    getConfig: async () => {
      const cfg = await invokeBackend("get_config");
      if (cfg) {
        appConfig = { ...appConfig, ...cfg };
        updateGDriveStatusUI(appConfig.gdrive_connected);
      }
      return appConfig;
    },
    getCloudDiscoveryState: () => getCloudDiscoveryState(),
    connectGDriveAndDiscover: (opts) => connectGDriveAndDiscover(opts),
    discoverCloudGamesAfterConnect: (opts) => discoverCloudGamesAfterConnect(opts),
    checkSystemDependencies: () => {
      const { steamDir } = getEffectiveSteamAndVaultDirs();
      return invokeBackend("check_system_dependencies", { steamDir });
    },
    executeChronoKeepInstall: (opts) => executeChronoKeepInstall(opts),
    persistOnboardingCompleted: (val) => persistOnboardingCompleted(val),
    openGamesCloudTab: () => openGamesCloudTab(),
    navigateToHome: () => navigateToPage("home"),
    isOverlayBlockedByHigherModal: () => isHigherModalOpen(),
  });

  onboardingWizard.subscribe(renderOnboardingWizard);

  const overlay = document.getElementById("onboarding-wizard-overlay");
  if (overlay) {
    overlay.addEventListener("click", (e) => {
      if (e.target === overlay && onboardingWizard && onboardingWizard.getState().isOpen) {
        onboardingWizard.dismiss();
      }
    });
  }

  const btnClose = document.getElementById("btn-wizard-close");
  if (btnClose) {
    btnClose.addEventListener("click", () => {
      if (onboardingWizard && onboardingWizard.getState().isOpen) {
        onboardingWizard.dismiss();
      }
    });
  }

  window.addEventListener("keydown", (e) => {
    if (
      e.key === "Escape" &&
      onboardingWizard &&
      onboardingWizard.getState().isOpen &&
      !isHigherModalOpen()
    ) {
      onboardingWizard.dismiss();
    }
  });

  window.openOnboardingWizard = (opts = { mode: "manual" }) => {
    if (onboardingWizard) {
      return onboardingWizard.open(opts);
    }
    return null;
  };

  window.getOnboardingWizardState = () => (onboardingWizard ? onboardingWizard.getState() : null);
}

function registerWindowRevealListeners() {
  if (windowRevealListenerRegistered) return;
  windowRevealListenerRegistered = true;

  const onWindowRevealed = async () => {
    windowRevealEventReceived = true;
    if (!pendingMinimizedOnboardingCheck) return;
    pendingMinimizedOnboardingCheck = false;
    try {
      await reloadSystemState();
    } catch (_) {}
    await evaluateAutoOnboarding({ launchMode: "normal", forceRevealed: true });
  };

  if (window.__TAURI__ && window.__TAURI__.event && typeof window.__TAURI__.event.listen === "function") {
    window.__TAURI__.event
      .listen("chronokeep://window-revealed", () => {
        onWindowRevealed();
      })
      .catch(() => {});

    window.__TAURI__.event
      .listen("chronokeep://already-running", () => {
        showToast(t("toast.already_running"), 3500);
      })
      .catch(() => {});

    window.__TAURI__.event
      .listen("chronokeep://tray-notice-consumed", () => {
        appConfig.notify_close_to_tray = false;
        const checkNotifyClose = document.getElementById("check-notify-close-to-tray");
        if (checkNotifyClose) {
          checkNotifyClose.checked = false;
        }
      })
      .catch(() => {});
  }

  document.addEventListener("visibilitychange", () => {
    if (pendingMinimizedOnboardingCheck && document.visibilityState === "visible") {
      onWindowRevealed();
    }
  });

  window.addEventListener("focus", () => {
    if (pendingMinimizedOnboardingCheck && document.visibilityState === "visible") {
      onWindowRevealed();
    }
    const pageSettings = document.getElementById("page-settings");
    if (pageSettings && pageSettings.classList && pageSettings.classList.contains("active")) {
      refreshWindowsAutostartState();
    }
  });
}

async function evaluateAutoOnboarding({ launchMode = "normal", forceRevealed = false } = {}) {
  if (typeof window.evaluateOnboardingAutoStart !== "function" || !onboardingWizard) {
    return;
  }

  const decision = window.evaluateOnboardingAutoStart({
    launchMode,
    startedMinimized: Boolean(sysInfoCache && sysInfoCache.started_minimized),
    windowRevealed: Boolean(
      forceRevealed || windowRevealEventReceived || (sysInfoCache && sysInfoCache.window_revealed)
    ),
    onboardingCompleted: Boolean(
      (sysInfoCache && sysInfoCache.onboarding_completed) || isLocalOnboardingCompleted()
    ),
    isInstalled: Boolean(sysInfoCache && sysInfoCache.is_installed),
    gdriveConnected: Boolean(appConfig && appConfig.gdrive_connected),
  });

  if (decision.action === "auto_complete_existing") {
    await persistOnboardingCompleted(true);
  } else if (decision.action === "open") {
    onboardingWizard.open({ mode: "auto" });
  } else if (decision.action === "defer_minimized") {
    if (windowRevealEventReceived) {
      await evaluateAutoOnboarding({ launchMode, forceRevealed: true });
      return;
    }
    pendingMinimizedOnboardingCheck = true;
    registerWindowRevealListeners();
  }
}

// --------------------------------------------------------------------------
// Lifecycle Startup
// --------------------------------------------------------------------------
document.addEventListener("DOMContentLoaded", () => {
  // Register window-reveal listener immediately before async startup loads
  // so tray reveals during boot cannot be missed (AC-14 race condition guard).
  registerWindowRevealListeners();

  // Zero-flash initial pass using cached user preference or browser OS language
  let cachedPref = "system";
  try {
    cachedPref = localStorage.getItem("chronokeep_lang_pref") || "system";
  } catch (_) {}
  applyLanguage(cachedPref, false);

  setupNavigation();
  setupOnboardingWizard();
  setupAchievementsManagerModalsAndPage();
  setupActionHandlers();

  // Dismiss dropdown menus when clicking outside
  document.addEventListener("click", (e) => {
    if (!e.target.closest("#sync-ach-dropdown-wrapper")) {
      const menu = document.getElementById("menu-sync-achievements");
      if (menu) menu.style.display = "none";
    }
    if (!e.target.closest("#detail-sync-dropdown-wrapper")) {
      const menu = document.getElementById("menu-detail-sync");
      if (menu) menu.style.display = "none";
    }
  });

  // Coordinate initial data loading with launch mode before evaluating First-Run Wizard
  Promise.all([
    loadInitialData(),
    invokeBackend("get_launch_mode").catch(() => "normal"),
  ])
    .then(([, mode]) => {
      const launchMode = mode || "normal";
      if (launchMode === "uninstall") {
        navigateToPage("settings");
        openUninstallModal();
        return;
      }
      return evaluateAutoOnboarding({ launchMode });
    })
    .catch(() => {});

  // Background daemon poller every 3.5 seconds
  setInterval(() => {
    if (document.visibilityState === "visible") {
      checkDaemon();
    }
  }, 3500);

  // Lightweight local rate-limit status poller (0 Google Drive calls)
  startCloudRateLimitPolling();

  // Background log auto-refresh poller every 2.5 seconds
  setInterval(() => {
    const checkLogAuto = document.getElementById("check-log-auto-refresh");
    const pageLogs = document.getElementById("page-logs");
    if (
      checkLogAuto &&
      checkLogAuto.checked &&
      pageLogs &&
      pageLogs.classList.contains("active") &&
      document.visibilityState === "visible"
    ) {
      loadLogs(true);
    }
  }, 2500);
});
