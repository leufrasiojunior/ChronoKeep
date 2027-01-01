//! Native Google Drive Synchronization Engine for `chrono-daemon.exe`.
//! Implements fast manifest-only singleflight probes, 3s serve cache, circuit breaker,
//! BFS deep folder preparation with leaf pre-listing, on-demand SHA-1 verified downloads,
//! resilient `manifest.tsv` publishing with atomic `pending_manifest.tsv` recovery,
//! and unified graceful shutdown draining.

use crate::vault::{now_unix, AppManifest, PendingUploadIntent, VaultStorage};
use cr_common::gdrive::{
    get_cached_folder_entry, invalidate_cached_file_entry, invalidate_cached_folder_by_id,
    invalidate_cached_folder_entry, DriveClient, DriveError, DriveFileItem, DriveRequestOptions,
};
use cr_common::gdrive_rate_limit::{
    self, GdriveRateLimitStatusDto,
};
use cr_proto::sha1::{sha1_digest, to_hex};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

static ACTIVE_PULLS: Mutex<Option<HashSet<(u32, u32)>>> = Mutex::new(None);
static PULL_ALL_ACTIVE: AtomicBool = AtomicBool::new(false);
static APP_UPLOAD_LOCKS: Mutex<Option<HashMap<(u32, u32), Arc<Mutex<()>>>>> = Mutex::new(None);
static LAST_UPLOADED_MANIFEST: Mutex<Option<HashMap<(u32, u32), [u8; 20]>>> = Mutex::new(None);
static LAST_PULLED_AT: Mutex<Option<HashMap<(u32, u32), Instant>>> = Mutex::new(None);

struct ProbeWaiter {
    state: Mutex<Option<CloudManifestFetch>>,
    cv: Condvar,
}

static INFLIGHT_PROBES: Mutex<Option<HashMap<(u32, u32), Arc<ProbeWaiter>>>> = Mutex::new(None);
static PENDING_MANIFEST_PUBLISH: Mutex<Option<HashSet<(u32, u32)>>> = Mutex::new(None);
static DRAIN_CONTEXT: Mutex<Option<(PathBuf, VaultStorage)>> = Mutex::new(None);
static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

struct PendingWorkerState {
    running: bool,
    steam_dir: Option<PathBuf>,
    vault: Option<VaultStorage>,
    log_path: Option<PathBuf>,
}

static PENDING_SYNC_WORKER: (Mutex<PendingWorkerState>, Condvar) = (
    Mutex::new(PendingWorkerState {
        running: false,
        steam_dir: None,
        vault: None,
        log_path: None,
    }),
    Condvar::new(),
);

const PULL_COOLDOWN: Duration = Duration::from_secs(300);
const SERVE_CACHE_TTL: Duration = Duration::from_secs(3);
const CIRCUIT_BREAKER_THRESHOLD: u32 = 2;
const CIRCUIT_BREAKER_COOLDOWN: Duration = Duration::from_secs(8);
const MAX_BATCH_WORKERS: usize = 2;
const MAX_INFLIGHT_UPLOAD_BYTES: usize = 24 * 1024 * 1024;

fn is_system_app_id_local(app_id: u32) -> bool {
    matches!(app_id, 0 | 7 | 760 | 241100 | 241300)
}

fn is_invalid_sync_target(account_id: u32, app_id: u32) -> bool {
    account_id == 0 || is_system_app_id_local(app_id)
}

#[derive(Default)]
struct UploadTracker {
    total_active: usize,
    per_app_active: HashMap<(u32, u32), usize>,
}

static UPLOAD_TRACKER: (Mutex<Option<UploadTracker>>, Condvar) = (Mutex::new(None), Condvar::new());

struct ActiveUploadGuard {
    key: (u32, u32),
}

impl ActiveUploadGuard {
    fn acquire(account_id: u32, app_id: u32) -> Self {
        let key = (account_id, app_id);
        let mut guard = UPLOAD_TRACKER.0.lock().unwrap_or_else(|e| e.into_inner());
        let tracker = guard.get_or_insert_with(UploadTracker::default);
        tracker.total_active += 1;
        *tracker.per_app_active.entry(key).or_insert(0) += 1;
        Self { key }
    }
}

impl Drop for ActiveUploadGuard {
    fn drop(&mut self) {
        let mut guard = UPLOAD_TRACKER.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut tracker) = *guard {
            tracker.total_active = tracker.total_active.saturating_sub(1);
            if let Some(cnt) = tracker.per_app_active.get_mut(&self.key) {
                *cnt = cnt.saturating_sub(1);
                if *cnt == 0 {
                    tracker.per_app_active.remove(&self.key);
                }
            }
        }
        UPLOAD_TRACKER.1.notify_all();
    }
}

pub fn register_drain_context(steam_dir: PathBuf, vault: VaultStorage) {
    gdrive_rate_limit::set_process_source("daemon");
    let pending = count_pending_sync_items(&vault);
    gdrive_rate_limit::update_shared_pending_count(pending, "daemon");
    let mut guard = DRAIN_CONTEXT.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some((steam_dir, vault));
}

pub fn request_shutdown_signal() {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
    PENDING_SYNC_WORKER.1.notify_all();
}

pub fn count_pending_sync_items(vault: &VaultStorage) -> usize {
    let manifests = collect_pending_manifest_targets(vault).len();
    let uploads = vault.list_pending_upload_apps(None).len();
    let stats = vault.list_pending_stats_apps(None).len();
    manifests + uploads + stats
}

pub fn current_daemon_gdrive_status(vault: &VaultStorage) -> GdriveRateLimitStatusDto {
    let mut status = gdrive_rate_limit::current_rate_limit_status(true);
    status.pending_count = count_pending_sync_items(vault);
    status.daemon_online = true;
    status
}

pub fn is_app_pull_active(account_id: u32, app_id: u32) -> bool {
    let guard = ACTIVE_PULLS.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .map(|set| set.contains(&(account_id, app_id)))
        .unwrap_or(false)
}

pub fn has_active_upload_for_app(account_id: u32, app_id: u32) -> bool {
    let guard = UPLOAD_TRACKER.0.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .and_then(|t| t.per_app_active.get(&(account_id, app_id)).copied())
        .unwrap_or(0)
        > 0
}

/// Waits up to `timeout` for any in-flight Google Drive upload batch on `(account_id, app_id)` to finish.
pub fn wait_for_app_upload(account_id: u32, app_id: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let mut guard = UPLOAD_TRACKER.0.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let active = guard
            .as_ref()
            .and_then(|t| t.per_app_active.get(&(account_id, app_id)).copied())
            .unwrap_or(0);
        if active == 0 {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let (next_guard, _) = UPLOAD_TRACKER
            .1
            .wait_timeout(guard, deadline - now)
            .unwrap_or_else(|e| e.into_inner());
        guard = next_guard;
    }
}

/// Drains in-flight Google Drive uploads and pending items before daemon shutdown.
/// When global Google Drive rate-limit cooldown is active, caps shutdown wait to `<= 5s`,
/// skips new Google Drive calls, and preserves all pending items in the Local Vault for
/// automatic resumption on the next Steam session (`AC-14`).
pub fn wait_for_all_uploads(timeout: Duration, log_path: Option<&PathBuf>) {
    request_shutdown_signal();

    let rate_limited_at_start = gdrive_rate_limit::is_rate_limited_now();
    let effective_timeout = if rate_limited_at_start {
        timeout.min(Duration::from_secs(5))
    } else {
        timeout
    };
    let deadline = Instant::now() + effective_timeout;

    if rate_limited_at_start {
        if let Some(lp) = log_path {
            crate::log_msg(
                lp,
                &format!(
                    "[Lifecycle] Pausa de rate limit do Google Drive ativa no encerramento; limitando drenagem a {}s e preservando pendencias no Cofre Local.",
                    effective_timeout.as_secs()
                ),
            );
        }
    }

    {
        let mut guard = UPLOAD_TRACKER.0.lock().unwrap_or_else(|e| e.into_inner());
        let initial = guard.as_ref().map(|t| t.total_active).unwrap_or(0);
        if initial > 0 {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Lifecycle] Aguardando conclusao de {} upload(s) ativo(s) para o Google Drive (limite {}s)...",
                        initial,
                        effective_timeout.as_secs()
                    ),
                );
            }

            loop {
                let active = guard.as_ref().map(|t| t.total_active).unwrap_or(0);
                if active == 0 {
                    if let Some(lp) = log_path {
                        crate::log_msg(
                            lp,
                            "[Lifecycle] Todos os uploads ativos foram concluidos com seguranca.",
                        );
                    }
                    break;
                }
                let now = Instant::now();
                if now >= deadline {
                    if let Some(lp) = log_path {
                        crate::log_msg(
                            lp,
                            &format!(
                                "[Lifecycle] AVISO: Tempo limite de drenagem esgotado com {} upload(s) ainda ativo(s).",
                                active
                            ),
                        );
                    }
                    return;
                }
                let (next_guard, _) = UPLOAD_TRACKER
                    .1
                    .wait_timeout(guard, deadline - now)
                    .unwrap_or_else(|e| e.into_inner());
                guard = next_guard;
            }
        }
    }

    let drain_ctx = {
        let guard = DRAIN_CONTEXT.lock().unwrap_or_else(|e| e.into_inner());
        guard.clone()
    };

    if gdrive_rate_limit::is_rate_limited_now() {
        if let Some((_, ref vault)) = drain_ctx {
            let pending_total = count_pending_sync_items(vault);
            gdrive_rate_limit::update_shared_pending_count(pending_total, "daemon");
            if pending_total > 0 {
                if let Some(lp) = log_path {
                    crate::log_msg(
                        lp,
                        &format!(
                            "[Lifecycle] Encerramento limpo sob pausa do Google Drive: {} pendencia(s) preservada(s) no Cofre Local para a proxima sessao.",
                            pending_total
                        ),
                    );
                }
            }
        }
        return;
    }

    if Instant::now() >= deadline {
        return;
    }

    if let Some((steam_dir, vault)) = drain_ctx {
        let pending_count = collect_pending_manifest_targets(&vault).len();
        if pending_count > 0 {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Lifecycle] Drenando {} manifesto(s) pendente(s) antes do encerramento...",
                        pending_count
                    ),
                );
            }
            let flushed = flush_all_pending_manifests(&steam_dir, &vault, deadline, log_path);
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Lifecycle] Drenagem de manifestos pendentes finalizada: {}/{} publicado(s).",
                        flushed, pending_count
                    ),
                );
            }
        }

        // Flush pending stats ONLY after saves/manifests if still within deadline and not rate-limited
        if Instant::now() < deadline
            && !gdrive_rate_limit::is_rate_limited_now()
            && collect_pending_manifest_targets(&vault).is_empty()
            && vault.list_pending_upload_apps(None).is_empty()
        {
            let client = DriveClient::with_source("daemon");
            for (acct, app) in vault.list_pending_stats_apps(None) {
                if Instant::now() >= deadline || gdrive_rate_limit::is_rate_limited_now() {
                    break;
                }
                let _ = sync_game_stats_to_gdrive_with_client(
                    &client,
                    &steam_dir,
                    acct,
                    app,
                    &vault,
                    log_path,
                );
            }
        }

        gdrive_rate_limit::update_shared_pending_count(count_pending_sync_items(&vault), "daemon");
    }
}

#[derive(Debug, Clone)]
pub enum CloudManifestFetch {
    Manifest(AppManifest),
    NoCloudData,
    NotConfigured,
    Inconclusive,
}

static SERVE_CACHE: Mutex<Option<HashMap<(u32, u32), (CloudManifestFetch, Instant)>>> =
    Mutex::new(None);
static CIRCUIT_BREAKER: Mutex<(u32, Option<Instant>)> = Mutex::new((0, None));

pub fn invalidate_serve_cache(account_id: u32, app_id: u32) {
    if let Ok(mut guard) = SERVE_CACHE.lock() {
        if let Some(ref mut map) = *guard {
            map.remove(&(account_id, app_id));
        }
    }
}

fn put_serve_cache(account_id: u32, app_id: u32, val: CloudManifestFetch) {
    if matches!(
        val,
        CloudManifestFetch::Manifest(_) | CloudManifestFetch::NoCloudData
    ) {
        if let Ok(mut guard) = SERVE_CACHE.lock() {
            let map = guard.get_or_insert_with(HashMap::new);
            map.insert((account_id, app_id), (val, Instant::now()));
        }
    }
}

fn get_serve_cache(account_id: u32, app_id: u32) -> Option<CloudManifestFetch> {
    if let Ok(guard) = SERVE_CACHE.lock() {
        if let Some(ref map) = *guard {
            if let Some((ref val, ref ts)) = map.get(&(account_id, app_id)) {
                if ts.elapsed() < SERVE_CACHE_TTL {
                    return Some(val.clone());
                }
            }
        }
    }
    None
}

fn circuit_breaker_is_open() -> bool {
    if let Ok(guard) = CIRCUIT_BREAKER.lock() {
        if let Some(until) = guard.1 {
            return Instant::now() < until;
        }
    }
    false
}

fn record_cloud_probe_result(ok: bool) {
    if let Ok(mut guard) = CIRCUIT_BREAKER.lock() {
        if ok {
            guard.0 = 0;
            guard.1 = None;
        } else {
            guard.0 = guard.0.saturating_add(1);
            if guard.0 >= CIRCUIT_BREAKER_THRESHOLD {
                guard.1 = Some(Instant::now() + CIRCUIT_BREAKER_COOLDOWN);
            }
        }
    }
}

fn mark_pending_manifest_in_memory(account_id: u32, app_id: u32) {
    let mut guard = PENDING_MANIFEST_PUBLISH
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard
        .get_or_insert_with(HashSet::new)
        .insert((account_id, app_id));
}

fn clear_pending_manifest_in_memory(account_id: u32, app_id: u32) {
    let mut guard = PENDING_MANIFEST_PUBLISH
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(ref mut set) = *guard {
        set.remove(&(account_id, app_id));
    }
}

fn collect_pending_manifest_targets(vault: &VaultStorage) -> Vec<(u32, u32)> {
    let mut targets = BTreeSet::new();
    if let Ok(guard) = PENDING_MANIFEST_PUBLISH.lock() {
        if let Some(ref set) = *guard {
            for &(acct, app) in set {
                if !is_invalid_sync_target(acct, app) {
                    targets.insert((acct, app));
                }
            }
        }
    }
    for (acct, app) in vault.list_pending_manifest_apps(None) {
        if !is_invalid_sync_target(acct, app) {
            targets.insert((acct, app));
        }
    }
    targets.into_iter().collect()
}

pub fn resolve_token_path(exe_dir: &Path) -> Option<PathBuf> {
    let cand1 = exe_dir.join("chronokeep_gdrive.json");
    if cand1.exists() {
        return Some(cand1);
    }
    if let Ok(cur) = std::env::current_exe() {
        if let Some(parent) = cur.parent() {
            let cand2 = parent.join("chronokeep_gdrive.json");
            if cand2.exists() {
                return Some(cand2);
            }
        }
    }
    None
}

pub fn is_gdrive_configured(exe_dir: &Path) -> bool {
    resolve_token_path(exe_dir).is_some()
}

fn get_app_upload_lock(account_id: u32, app_id: u32) -> Arc<Mutex<()>> {
    let mut guard = APP_UPLOAD_LOCKS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    Arc::clone(
        map.entry((account_id, app_id))
            .or_insert_with(|| Arc::new(Mutex::new(()))),
    )
}

/// Bounded synchronous manifest-only probe of the app's remote `manifest.tsv` on Google Drive.
/// Uses singleflight coalescing (`INFLIGHT_PROBES`), active upload/pull guards, 3s serve-cache,
/// and an 8s cooldown circuit breaker after 2 consecutive failures.
pub fn fetch_cloud_manifest_bounded(
    steam_dir: &Path,
    account_id: u32,
    app_id: u32,
    vault: &VaultStorage,
    log_path: Option<&PathBuf>,
    timeout: Duration,
) -> CloudManifestFetch {
    let client = DriveClient::new_default();
    fetch_cloud_manifest_bounded_with_client(
        &client, steam_dir, account_id, app_id, vault, log_path, timeout,
    )
}

pub(crate) fn fetch_cloud_manifest_bounded_with_client(
    client: &DriveClient,
    steam_dir: &Path,
    account_id: u32,
    app_id: u32,
    vault: &VaultStorage,
    log_path: Option<&PathBuf>,
    timeout: Duration,
) -> CloudManifestFetch {
    if is_invalid_sync_target(account_id, app_id) {
        return CloudManifestFetch::NoCloudData;
    }

    if let Some(cached) = get_serve_cache(account_id, app_id) {
        return cached;
    }

    if has_active_upload_for_app(account_id, app_id) || is_app_pull_active(account_id, app_id) {
        if let Some(lp) = log_path {
            crate::log_msg(
                lp,
                &format!(
                    "[Google Drive] Upload ou pull ja ativo para app={} acct={}; pulando sonda rapida sem abrir circuit breaker.",
                    app_id, account_id
                ),
            );
        }
        return CloudManifestFetch::Inconclusive;
    }

    if vault.pending_manifest_path(account_id, app_id).is_file() {
        schedule_pending_sync_sweep(
            steam_dir.to_path_buf(),
            account_id,
            vault.clone(),
            log_path.cloned(),
        );
    }

    if gdrive_rate_limit::is_rate_limited_now() {
        return CloudManifestFetch::Inconclusive;
    }

    let Some(token_path) = resolve_token_path(steam_dir) else {
        return CloudManifestFetch::NotConfigured;
    };

    if circuit_breaker_is_open() {
        if let Some(lp) = log_path {
            crate::log_msg(
                lp,
                &format!(
                    "[Google Drive] Circuit breaker ativo; pulando bloqueio sincrono para app={}",
                    app_id
                ),
            );
        }
        return CloudManifestFetch::Inconclusive;
    }

    let key = (account_id, app_id);
    let (waiter, is_leader) = {
        let mut guard = INFLIGHT_PROBES.lock().unwrap_or_else(|e| e.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        if let Some(existing) = map.get(&key) {
            (Arc::clone(existing), false)
        } else {
            let w = Arc::new(ProbeWaiter {
                state: Mutex::new(None),
                cv: Condvar::new(),
            });
            map.insert(key, Arc::clone(&w));
            (w, true)
        }
    };

    if is_leader {
        let client_clone = client.clone();
        let vault_clone = vault.clone();
        let lp_clone = log_path.cloned();
        let waiter_clone = Arc::clone(&waiter);
        let probe_timeout_ms = timeout.as_millis().min(u32::MAX as u128) as u32;

        std::thread::spawn(move || {
            let outcome = fetch_cloud_manifest_worker_with_client(
                &client_clone,
                &token_path,
                account_id,
                app_id,
                &vault_clone,
                lp_clone.as_ref(),
                probe_timeout_ms,
            );

            let ok = !matches!(outcome, CloudManifestFetch::Inconclusive);
            record_cloud_probe_result(ok);
            put_serve_cache(account_id, app_id, outcome.clone());

            {
                let mut state = waiter_clone.state.lock().unwrap_or_else(|e| e.into_inner());
                *state = Some(outcome);
                waiter_clone.cv.notify_all();
            }

            let mut guard = INFLIGHT_PROBES.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut map) = *guard {
                if let Some(cur) = map.get(&key) {
                    if Arc::ptr_eq(cur, &waiter_clone) {
                        map.remove(&key);
                    }
                }
            }
        });
    }

    let deadline = Instant::now() + timeout;
    let mut state = waiter.state.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(ref res) = *state {
            return res.clone();
        }
        let now = Instant::now();
        if now >= deadline {
            if is_leader {
                record_cloud_probe_result(false);
                if let Some(lp) = log_path {
                    crate::log_msg(
                        lp,
                        &format!(
                            "[Google Drive] Timeout ({}s) ao consultar manifest.tsv na nuvem para app={} acct={}",
                            timeout.as_secs(),
                            app_id,
                            account_id
                        ),
                    );
                }
            }
            return CloudManifestFetch::Inconclusive;
        }
        let (next_state, _) = waiter
            .cv
            .wait_timeout(state, deadline - now)
            .unwrap_or_else(|e| e.into_inner());
        state = next_state;
    }
}

/// Strictly manifest-only probe: NEVER recurses into subfolders or downloads save files when
/// `manifest.tsv` is absent in a partially populated remote folder (`AC-01`).
pub(crate) fn fetch_cloud_manifest_worker_with_client(
    client: &DriveClient,
    token_path: &Path,
    account_id: u32,
    app_id: u32,
    vault: &VaultStorage,
    log_path: Option<&PathBuf>,
    probe_timeout_ms: u32,
) -> CloudManifestFetch {
    if is_invalid_sync_target(account_id, app_id) {
        return CloudManifestFetch::NoCloudData;
    }

    let probe_opts = DriveRequestOptions::probe(probe_timeout_ms);

    let root_id = match client.run_with_auth_retry(token_path, probe_opts, |tok| {
        client.find_drive_folder_detailed(tok, "ChronoKeep", None, probe_opts)
    }) {
        Ok(Some(id)) => id,
        Ok(None) => return CloudManifestFetch::NoCloudData,
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive] Falha ao consultar manifest.tsv para app={} acct={}: {}",
                        app_id,
                        account_id,
                        e.diagnostic()
                    ),
                );
            }
            return CloudManifestFetch::Inconclusive;
        }
    };

    let acct_str = account_id.to_string();
    let acct_id = match client.run_with_auth_retry(token_path, probe_opts, |tok| {
        client.find_drive_folder_detailed(tok, &acct_str, Some(&root_id), probe_opts)
    }) {
        Ok(Some(id)) => id,
        Ok(None) => return CloudManifestFetch::NoCloudData,
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive] Falha ao consultar manifest.tsv para app={} acct={}: {}",
                        app_id,
                        account_id,
                        e.diagnostic()
                    ),
                );
            }
            return CloudManifestFetch::Inconclusive;
        }
    };

    let app_str = app_id.to_string();
    let app_folder_id = match client.run_with_auth_retry(token_path, probe_opts, |tok| {
        client.find_drive_folder_detailed(tok, &app_str, Some(&acct_id), probe_opts)
    }) {
        Ok(Some(id)) => id,
        Ok(None) => return CloudManifestFetch::NoCloudData,
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive] Falha ao consultar manifest.tsv para app={} acct={}: {}",
                        app_id,
                        account_id,
                        e.diagnostic()
                    ),
                );
            }
            return CloudManifestFetch::Inconclusive;
        }
    };

    let manifest_lookup = match client.run_with_auth_retry(token_path, probe_opts, |tok| {
        client.find_drive_file_in_folder_detailed(
            tok,
            &app_folder_id,
            "manifest.tsv",
            probe_opts,
            false,
        )
    }) {
        Ok(Some(found)) => found,
        Ok(None) => return CloudManifestFetch::NoCloudData,
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive] Falha ao consultar manifest.tsv para app={} acct={}: {}",
                        app_id,
                        account_id,
                        e.diagnostic()
                    ),
                );
            }
            return CloudManifestFetch::Inconclusive;
        }
    };

    let (manifest_item, from_cache) = manifest_lookup;
    let bytes = match client.run_with_auth_retry(token_path, probe_opts, |tok| {
        client.download_drive_file_detailed(tok, &manifest_item.id, probe_opts)
    }) {
        Ok(b) => b,
        Err(DriveError::NotFound { .. }) if from_cache => {
            invalidate_cached_file_entry(&app_folder_id, "manifest.tsv");
            match client.run_with_auth_retry(token_path, probe_opts, |tok| {
                client.find_drive_file_in_folder_detailed(
                    tok,
                    &app_folder_id,
                    "manifest.tsv",
                    probe_opts,
                    false,
                )
            }) {
                Ok(None) => return CloudManifestFetch::NoCloudData,
                Ok(Some((fresh_item, _))) => {
                    match client.run_with_auth_retry(token_path, probe_opts, |tok| {
                        client.download_drive_file_detailed(tok, &fresh_item.id, probe_opts)
                    }) {
                        Ok(b) => b,
                        Err(e) => {
                            if let Some(lp) = log_path {
                                crate::log_msg(
                                    lp,
                                    &format!(
                                        "[Google Drive] Falha ao consultar manifest.tsv para app={} acct={}: {}",
                                        app_id,
                                        account_id,
                                        e.diagnostic()
                                    ),
                                );
                            }
                            return CloudManifestFetch::Inconclusive;
                        }
                    }
                }
                Err(e) => {
                    if let Some(lp) = log_path {
                        crate::log_msg(
                            lp,
                            &format!(
                                "[Google Drive] Falha ao consultar manifest.tsv para app={} acct={}: {}",
                                app_id,
                                account_id,
                                e.diagnostic()
                            ),
                        );
                    }
                    return CloudManifestFetch::Inconclusive;
                }
            }
        }
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive] Falha ao consultar manifest.tsv para app={} acct={}: {}",
                        app_id,
                        account_id,
                        e.diagnostic()
                    ),
                );
            }
            return CloudManifestFetch::Inconclusive;
        }
    };

    if let Ok(mut guard) = LAST_UPLOADED_MANIFEST.lock() {
        let map = guard.get_or_insert_with(HashMap::new);
        map.insert((account_id, app_id), sha1_digest(&bytes));
    }
    let cloud_str = String::from_utf8_lossy(&bytes);
    let cloud_manifest = VaultStorage::parse_app_manifest_str(&cloud_str);
    let _ = vault.save_cloud_manifest(account_id, app_id, &cloud_manifest);
    let _ = vault.try_promote_cloud_manifest_if_complete(account_id, app_id);
    CloudManifestFetch::Manifest(cloud_manifest)
}

/// Downloads a single save file on-demand from `ChronoKeep/<account_id>/<app_id>/<rel_filename>`,
/// verifies its SHA-1 against `expected_sha1` (if provided), caches it in the local Vault,
/// and mirrors to `userdata/remote` ONLY when `root_token` is empty.
#[allow(clippy::too_many_arguments)]
pub fn download_app_file_on_demand(
    steam_dir: &Path,
    account_id: u32,
    app_id: u32,
    rel_filename: &str,
    expected_sha1: Option<[u8; 20]>,
    root_token: &str,
    vault: &VaultStorage,
    log_path: Option<&PathBuf>,
) -> Option<Vec<u8>> {
    if is_invalid_sync_target(account_id, app_id) {
        return None;
    }

    let token_path = resolve_token_path(steam_dir)?;
    let client = DriveClient::new_default();
    let meta_opts = DriveRequestOptions::background(20_000);
    let dl_opts = DriveRequestOptions::background(120_000);

    let root_id = match client.run_with_auth_retry(&token_path, meta_opts, |tok| {
        client.find_drive_folder_detailed(tok, "ChronoKeep", None, meta_opts)
    }) {
        Ok(Some(id)) => id,
        Ok(None) => return None,
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive Download] ERRO ao resolver pasta ChronoKeep para app={} file='{}': {}",
                        app_id, rel_filename, e.diagnostic()
                    ),
                );
            }
            return None;
        }
    };

    let acct_str = account_id.to_string();
    let acct_id = match client.run_with_auth_retry(&token_path, meta_opts, |tok| {
        client.find_drive_folder_detailed(tok, &acct_str, Some(&root_id), meta_opts)
    }) {
        Ok(Some(id)) => id,
        Ok(None) => return None,
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive Download] ERRO ao resolver conta acct={} para app={} file='{}': {}",
                        account_id, app_id, rel_filename, e.diagnostic()
                    ),
                );
            }
            return None;
        }
    };

    let app_str = app_id.to_string();
    let mut parent_id = match client.run_with_auth_retry(&token_path, meta_opts, |tok| {
        client.find_drive_folder_detailed(tok, &app_str, Some(&acct_id), meta_opts)
    }) {
        Ok(Some(id)) => id,
        Ok(None) => return None,
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive Download] ERRO ao resolver pasta do app={} file='{}': {}",
                        app_id, rel_filename, e.diagnostic()
                    ),
                );
            }
            return None;
        }
    };

    let normalized = rel_filename.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }
    for sub in &parts[..parts.len() - 1] {
        parent_id = match client.run_with_auth_retry(&token_path, meta_opts, |tok| {
            client.find_drive_folder_detailed(tok, sub, Some(&parent_id), meta_opts)
        }) {
            Ok(Some(id)) => id,
            Ok(None) => return None,
            Err(e) => {
                if let Some(lp) = log_path {
                    crate::log_msg(
                        lp,
                        &format!(
                            "[Google Drive Download] ERRO ao resolver subpasta '{}' para app={} file='{}': {}",
                            sub, app_id, rel_filename, e.diagnostic()
                        ),
                    );
                }
                return None;
            }
        };
    }
    let leaf = parts[parts.len() - 1];

    let meta = match client.run_with_auth_retry(&token_path, meta_opts, |tok| {
        client.find_drive_file_in_folder_detailed(tok, &parent_id, leaf, meta_opts, false)
    }) {
        Ok(Some((m, _))) => m,
        Ok(None) => return None,
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive Download] ERRO ao localizar app={} file='{}': {}",
                        app_id,
                        rel_filename,
                        e.diagnostic()
                    ),
                );
            }
            return None;
        }
    };

    let bytes = match client.run_with_auth_retry(&token_path, dl_opts, |tok| {
        client.download_drive_file_detailed(tok, &meta.id, dl_opts)
    }) {
        Ok(b) => b,
        Err(e) => {
            if e.is_not_found() {
                invalidate_cached_file_entry(&parent_id, leaf);
            }
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive Download] ERRO ao baixar app={} file='{}': {}",
                        app_id,
                        rel_filename,
                        e.diagnostic()
                    ),
                );
            }
            return None;
        }
    };

    if let Some(exp) = expected_sha1 {
        let got = sha1_digest(&bytes);
        if got != exp {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive Download] ERRO DE INTEGRIDADE SHA-1: app={} file='{}' esperado={} recebido={} -> rejeitando!",
                        app_id,
                        rel_filename,
                        to_hex(&exp),
                        to_hex(&got)
                    ),
                );
            }
            return None;
        }
    }

    let _ = vault.write_save_file(account_id, app_id, rel_filename, &bytes);
    if root_token.is_empty() {
        if let Some(ref sp) = vault.steam_path {
            let user_dest = sp
                .join("userdata")
                .join(account_id.to_string())
                .join(app_id.to_string())
                .join("remote")
                .join(rel_filename);
            if let Some(p) = user_dest.parent() {
                let _ = fs::create_dir_all(p);
            }
            let _ = fs::write(&user_dest, &bytes);
        }
    }
    let _ = vault.try_promote_cloud_manifest_if_complete(account_id, app_id);

    if let Some(lp) = log_path {
        crate::log_msg(
            lp,
            &format!(
                "[Google Drive Download] Sob demanda concluido e verificado: app={} file='{}' ({}B)",
                app_id,
                rel_filename,
                bytes.len()
            ),
        );
    }

    Some(bytes)
}

#[derive(Debug, Clone)]
pub enum BatchUploadOutcome {
    Succeeded(AppManifest),
    PendingManifest(AppManifest),
    Deferred,
    Failed,
    StillInProgress,
}

struct InflightBudget {
    used: Mutex<usize>,
    cv: Condvar,
}

impl InflightBudget {
    fn new() -> Self {
        Self {
            used: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    fn acquire(&self, bytes: usize) {
        let mut guard = self.used.lock().unwrap_or_else(|e| e.into_inner());
        while *guard > 0 && guard.saturating_add(bytes) > MAX_INFLIGHT_UPLOAD_BYTES {
            guard = self.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        *guard = guard.saturating_add(bytes);
    }

    fn release(&self, bytes: usize) {
        let mut guard = self.used.lock().unwrap_or_else(|e| e.into_inner());
        *guard = guard.saturating_sub(bytes);
        self.cv.notify_all();
    }
}

/// Executes an atomic batch upload to Google Drive:
/// - Prepares deep directory trees via deduplicated BFS + pre-lists leaf folders;
/// - Uploads all `committed_files` across up to 4 parallel workers (capped at 24 MiB in-flight) with OAuth 401 singleflight retry;
/// - Deletes `deleted_files` on Google Drive;
/// - Publishes `manifest.tsv` resiliently, falling back to atomic `pending_manifest.tsv` if publication still fails after retries;
/// - Waits up to `wait_timeout` for completion before returning `StillInProgress` (preventing Steam's 15s watchdog).
#[allow(clippy::too_many_arguments)]
pub fn execute_batch_upload_bounded(
    steam_dir: PathBuf,
    account_id: u32,
    app_id: u32,
    base_cn: u64,
    assigned_cn: u64,
    app_build_id: u64,
    committed_files: Vec<(String, Vec<u8>)>,
    deleted_files: Vec<String>,
    vault: VaultStorage,
    log_path: Option<PathBuf>,
    wait_timeout: Duration,
) -> BatchUploadOutcome {
    if is_invalid_sync_target(account_id, app_id) {
        return BatchUploadOutcome::Failed;
    }

    invalidate_serve_cache(account_id, app_id);
    let upload_guard = ActiveUploadGuard::acquire(account_id, app_id);
    let (done_tx, done_rx) = mpsc::sync_channel::<BatchUploadOutcome>(1);
    let lp_for_timeout = log_path.clone();

    std::thread::spawn(move || {
        let _active = upload_guard;
        let app_lock = get_app_upload_lock(account_id, app_id);
        let _lock_guard = app_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(_xproc_lease) = gdrive_rate_limit::try_acquire_cross_process_transfer_lease(
            account_id,
            app_id,
            "upload",
            "daemon",
        ) else {
            let pending_files: Vec<String> = committed_files.iter().map(|(n, _)| n.clone()).collect();
            persist_pending_upload_intent(
                &vault,
                &steam_dir,
                account_id,
                app_id,
                base_cn,
                assigned_cn,
                app_build_id,
                pending_files,
                deleted_files,
                log_path.as_ref(),
                true,
            );
            if let Some(ref lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[BatchUpload] Transferencia cross-process ja ativa na GUI para app={} acct={}; lote enfileirado em pending_upload.json.",
                        app_id, account_id
                    ),
                );
            }
            let _ = done_tx.send(BatchUploadOutcome::Deferred);
            return;
        };
        let client = DriveClient::with_source("daemon");

        let result = run_batch_upload_locked_with_client(
            &client,
            &steam_dir,
            account_id,
            app_id,
            base_cn,
            assigned_cn,
            app_build_id,
            committed_files,
            deleted_files,
            &vault,
            log_path.as_ref(),
            true,
        );
        let _ = done_tx.send(result);
    });

    match done_rx.recv_timeout(wait_timeout) {
        Ok(outcome) => outcome,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            if let Some(ref lp) = lp_for_timeout {
                crate::log_msg(
                    lp,
                    &format!(
                        "[BatchUpload] Upload de lote grande ainda em andamento apos {}s (app={}); concluindo em segundo plano com protecao de shutdown.",
                        wait_timeout.as_secs(),
                        app_id
                    ),
                );
            }
            BatchUploadOutcome::StillInProgress
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => BatchUploadOutcome::Failed,
    }
}

fn ensure_app_drive_folder_detailed(
    client: &DriveClient,
    token_path: &Path,
    account_id: u32,
    app_id: u32,
    opts: DriveRequestOptions,
) -> Result<String, DriveError> {
    let root_id = client.run_with_auth_retry(token_path, opts, |tok| {
        client.find_or_create_drive_folder_detailed(tok, "ChronoKeep", None, opts)
    })?;
    let acct_str = account_id.to_string();
    let acct_id = match client.run_with_auth_retry(token_path, opts, |tok| {
        client.find_or_create_drive_folder_detailed(tok, &acct_str, Some(&root_id), opts)
    }) {
        Ok(id) => id,
        Err(DriveError::NotFound { .. }) => {
            invalidate_cached_folder_by_id(&root_id);
            let fresh_root = client.run_with_auth_retry(token_path, opts, |tok| {
                client.find_or_create_drive_folder_detailed(tok, "ChronoKeep", None, opts)
            })?;
            client.run_with_auth_retry(token_path, opts, |tok| {
                client.find_or_create_drive_folder_detailed(
                    tok,
                    &acct_str,
                    Some(&fresh_root),
                    opts,
                )
            })?
        }
        Err(e) => return Err(e),
    };
    let app_str = app_id.to_string();
    match client.run_with_auth_retry(token_path, opts, |tok| {
        client.find_or_create_drive_folder_detailed(tok, &app_str, Some(&acct_id), opts)
    }) {
        Ok(id) => Ok(id),
        Err(DriveError::NotFound { .. }) => {
            invalidate_cached_folder_by_id(&acct_id);
            let fresh_acct = client.run_with_auth_retry(token_path, opts, |tok| {
                client.find_or_create_drive_folder_detailed(tok, &acct_str, Some(&root_id), opts)
            })?;
            client.run_with_auth_retry(token_path, opts, |tok| {
                client.find_or_create_drive_folder_detailed(
                    tok,
                    &app_str,
                    Some(&fresh_acct),
                    opts,
                )
            })
        }
        Err(e) => Err(e),
    }
}

/// Prepares all unique subfolders needed by `committed_files` breadth-first (level by level),
/// listing each parent folder at most once to warm `FOLDER_CACHE` for siblings and pre-listing
/// leaf folders that receive `>= 2` files to eliminate per-file metadata GET bursts (`AC-04`).
#[allow(clippy::type_complexity)]
fn prepare_batch_directories_and_snapshots(
    client: &DriveClient,
    token_path: &Path,
    app_folder_id: &str,
    committed_files: &[(String, Vec<u8>)],
    initial_root_snapshot: Option<HashMap<String, DriveFileItem>>,
    opts: DriveRequestOptions,
) -> Result<(HashMap<String, String>, HashMap<String, HashMap<String, DriveFileItem>>), DriveError>
{
    let mut dir_ids: HashMap<String, String> = HashMap::new();
    dir_ids.insert(String::new(), app_folder_id.to_string());

    // level_idx (0-based) -> parent_rel -> set of child segment names
    let mut levels: BTreeMap<usize, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();
    let mut dir_file_counts: HashMap<String, usize> = HashMap::new();

    for (rel_name, _) in committed_files {
        let normalized = rel_name.replace('\\', "/");
        let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let dir_segs = &parts[..parts.len() - 1];
        let leaf_dir_rel = dir_segs.join("/");
        *dir_file_counts.entry(leaf_dir_rel).or_insert(0) += 1;

        for depth in 0..dir_segs.len() {
            let parent_rel = if depth == 0 {
                String::new()
            } else {
                dir_segs[..depth].join("/")
            };
            let child_seg = dir_segs[depth].to_string();
            levels
                .entry(depth)
                .or_default()
                .entry(parent_rel)
                .or_default()
                .insert(child_seg);
        }
    }

    for (_depth, parent_map) in levels {
        for (parent_rel, child_names) in parent_map {
            let Some(parent_id) = dir_ids.get(&parent_rel).cloned() else {
                continue;
            };

            let mut missing_children: Vec<String> = Vec::new();
            for child in &child_names {
                let child_rel = if parent_rel.is_empty() {
                    child.clone()
                } else {
                    format!("{}/{}", parent_rel, child)
                };
                if let Some(cached_id) = get_cached_folder_entry(Some(&parent_id), child) {
                    dir_ids.insert(child_rel, cached_id);
                } else {
                    missing_children.push(child.clone());
                }
            }

            if !missing_children.is_empty() {
                // Single lightweight subfolder listing warms FOLDER_CACHE for all existing siblings at once
                let existing_subs = client.run_with_auth_retry(token_path, opts, |tok| {
                    client.list_drive_folders_detailed(tok, &parent_id, opts)
                })?;
                let mut existing_by_name: HashMap<String, String> =
                    HashMap::with_capacity(existing_subs.len());
                for sub in existing_subs {
                    existing_by_name.entry(sub.name).or_insert(sub.id);
                }

                for child in missing_children {
                    let child_rel = if parent_rel.is_empty() {
                        child.clone()
                    } else {
                        format!("{}/{}", parent_rel, child)
                    };
                    if let Some(found_id) = existing_by_name.get(&child) {
                        dir_ids.insert(child_rel, found_id.clone());
                    } else {
                        let created_id = client.run_with_auth_retry(token_path, opts, |tok| {
                            client.find_or_create_drive_folder_detailed(
                                tok,
                                &child,
                                Some(&parent_id),
                                opts,
                            )
                        })?;
                        dir_ids.insert(child_rel, created_id);
                    }
                }
            }
        }
    }

    let mut leaf_snapshots: HashMap<String, HashMap<String, DriveFileItem>> = HashMap::new();
    if let Some(root_snap) = initial_root_snapshot {
        leaf_snapshots.insert(app_folder_id.to_string(), root_snap);
    }

    for (dir_rel, count) in dir_file_counts {
        if count >= 2 {
            if let Some(folder_id) = dir_ids.get(&dir_rel) {
                if !leaf_snapshots.contains_key(folder_id) {
                    let items = client.run_with_auth_retry(token_path, opts, |tok| {
                        client.list_drive_files_detailed(tok, folder_id, opts, false)
                    })?;
                    let mut snap = HashMap::new();
                    for it in items {
                        if it.mime_type != "application/vnd.google-apps.folder" {
                            snap.insert(it.name.clone(), it);
                        }
                    }
                    leaf_snapshots.insert(folder_id.clone(), snap);
                }
            }
        }
    }

    Ok((dir_ids, leaf_snapshots))
}

#[allow(clippy::too_many_arguments)]
fn publish_manifest_resilient(
    client: &DriveClient,
    token_path: &Path,
    account_id: u32,
    app_id: u32,
    app_folder_id: &str,
    manifest_bytes: &[u8],
    opts: DriveRequestOptions,
) -> Result<DriveFileItem, DriveError> {
    let first = client.run_with_auth_retry(token_path, opts, |tok| {
        client.upload_file_detailed_with_options(
            tok,
            app_folder_id,
            "manifest.tsv",
            manifest_bytes,
            None,
            opts,
        )
    });
    match first {
        Ok(item) => Ok(item),
        Err(DriveError::NotFound { .. }) => {
            invalidate_cached_file_entry(app_folder_id, "manifest.tsv");
            invalidate_cached_folder_by_id(app_folder_id);
            let fresh_folder =
                ensure_app_drive_folder_detailed(client, token_path, account_id, app_id, opts)?;
            client.run_with_auth_retry(token_path, opts, |tok| {
                client.upload_file_detailed_with_options(
                    tok,
                    &fresh_folder,
                    "manifest.tsv",
                    manifest_bytes,
                    None,
                    opts,
                )
            })
        }
        Err(e) => Err(e),
    }
}

#[allow(clippy::too_many_arguments)]
fn persist_pending_upload_intent(
    vault: &VaultStorage,
    steam_dir: &Path,
    account_id: u32,
    app_id: u32,
    base_cn: u64,
    assigned_cn: u64,
    app_build_id: u64,
    pending_files: Vec<String>,
    deleted_files: Vec<String>,
    log_path: Option<&PathBuf>,
    schedule_bg_retry: bool,
) {
    persist_pending_upload_intent_excluding(
        vault,
        steam_dir,
        account_id,
        app_id,
        base_cn,
        assigned_cn,
        app_build_id,
        pending_files,
        deleted_files,
        &HashSet::new(),
        log_path,
        schedule_bg_retry,
    );
}

#[allow(clippy::too_many_arguments)]
fn persist_pending_upload_intent_excluding(
    vault: &VaultStorage,
    steam_dir: &Path,
    account_id: u32,
    app_id: u32,
    base_cn: u64,
    assigned_cn: u64,
    app_build_id: u64,
    pending_files: Vec<String>,
    deleted_files: Vec<String>,
    completed_files: &HashSet<String>,
    log_path: Option<&PathBuf>,
    schedule_bg_retry: bool,
) {
    if pending_files.is_empty() && deleted_files.is_empty() {
        return;
    }
    let intent = PendingUploadIntent {
        base_cn,
        assigned_cn,
        app_build_id,
        pending_files,
        deleted_files,
        created_at_unix: now_unix(),
    };
    if let Err(err) =
        vault.save_pending_upload_excluding(account_id, app_id, &intent, completed_files)
    {
        if let Some(lp) = log_path {
            crate::log_msg(
                lp,
                &format!(
                    "[BatchUpload] [WARN] Falha ao gravar pending_upload.json para app={} acct={}: {}",
                    app_id, account_id, err
                ),
            );
        }
    }
    let total_pending = count_pending_sync_items(vault);
    gdrive_rate_limit::update_shared_pending_count(total_pending, "daemon");
    if schedule_bg_retry {
        schedule_pending_sync_worker(
            steam_dir.to_path_buf(),
            vault.clone(),
            log_path.cloned(),
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_batch_upload_locked_with_client(
    client: &DriveClient,
    steam_dir: &Path,
    account_id: u32,
    app_id: u32,
    base_cn: u64,
    assigned_cn: u64,
    app_build_id: u64,
    committed_files: Vec<(String, Vec<u8>)>,
    deleted_files: Vec<String>,
    vault: &VaultStorage,
    log_path: Option<&PathBuf>,
    schedule_bg_retry: bool,
) -> BatchUploadOutcome {
    if is_invalid_sync_target(account_id, app_id) {
        return BatchUploadOutcome::Failed;
    }

    let Some(token_path) = resolve_token_path(steam_dir) else {
        if let Some(lp) = log_path {
            crate::log_msg(
                lp,
                &format!(
                    "[BatchUpload] Abortado: chronokeep_gdrive.json ausente em {:?}",
                    steam_dir
                ),
            );
        }
        return BatchUploadOutcome::Failed;
    };

    // Short-circuit immediately when global Google Drive rate-limit cooldown is active (0 HTTP calls)
    if gdrive_rate_limit::is_rate_limited_now() {
        let pending_names: Vec<String> = committed_files.iter().map(|(n, _)| n.clone()).collect();
        persist_pending_upload_intent(
            vault,
            steam_dir,
            account_id,
            app_id,
            base_cn,
            assigned_cn,
            app_build_id,
            pending_names,
            deleted_files,
            log_path,
            schedule_bg_retry,
        );
        if let Some(lp) = log_path {
            crate::log_msg(
                lp,
                &format!(
                    "[BatchUpload] Pausa global de rate limit ativa para app={} acct={}; lote enfileirado sem abrir rede.",
                    app_id, account_id
                ),
            );
        }
        return BatchUploadOutcome::Deferred;
    }

    let all_committed_names: Vec<String> = committed_files.iter().map(|(n, _)| n.clone()).collect();
    let meta_opts = DriveRequestOptions::background(25_000);
    let app_folder_id = match ensure_app_drive_folder_detailed(
        client,
        &token_path,
        account_id,
        app_id,
        meta_opts,
    ) {
        Ok(id) => id,
        Err(e) => {
            if e.is_rate_limited() {
                persist_pending_upload_intent(
                    vault,
                    steam_dir,
                    account_id,
                    app_id,
                    base_cn,
                    assigned_cn,
                    app_build_id,
                    all_committed_names,
                    deleted_files,
                    log_path,
                    schedule_bg_retry,
                );
                return BatchUploadOutcome::Deferred;
            }
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[BatchUpload] ERRO: Falha ao resolver pasta ChronoKeep/{}/{} no Google Drive: {}",
                        account_id,
                        app_id,
                        e.diagnostic()
                    ),
                );
            }
            return BatchUploadOutcome::Failed;
        }
    };

    // Pré-aquece o cache da pasta raiz do jogo em 1 única listagem e lê o manifest.tsv remoto atual (para merge de delta)
    let mut remote_manifest: Option<AppManifest> = None;
    let mut root_snapshot: Option<HashMap<String, DriveFileItem>> = None;
    match client.run_with_auth_retry(&token_path, meta_opts, |tok| {
        client.list_drive_files_detailed(tok, &app_folder_id, meta_opts, false)
    }) {
        Ok(root_items) => {
            let mut snap = HashMap::new();
            let mut manifest_item_id: Option<String> = None;
            for it in root_items {
                if it.mime_type != "application/vnd.google-apps.folder" {
                    if it.name.eq_ignore_ascii_case("manifest.tsv") {
                        manifest_item_id = Some(it.id.clone());
                    }
                    snap.insert(it.name.clone(), it);
                }
            }
            root_snapshot = Some(snap);
            if let Some(m_id) = manifest_item_id {
                match client.run_with_auth_retry(&token_path, meta_opts, |tok| {
                    client.download_drive_file_detailed(tok, &m_id, meta_opts)
                }) {
                    Ok(m_bytes) => {
                        let s = String::from_utf8_lossy(&m_bytes);
                        remote_manifest = Some(VaultStorage::parse_app_manifest_str(&s));
                    }
                    Err(e) => {
                        if e.is_rate_limited() {
                            persist_pending_upload_intent(
                                vault,
                                steam_dir,
                                account_id,
                                app_id,
                                base_cn,
                                assigned_cn,
                                app_build_id,
                                all_committed_names,
                                deleted_files,
                                log_path,
                                schedule_bg_retry,
                            );
                            return BatchUploadOutcome::Deferred;
                        }
                        if let Some(lp) = log_path {
                            crate::log_msg(
                                lp,
                                &format!(
                                    "[BatchUpload] AVISO: Falha ao ler manifest.tsv remoto para merge (app={}): {}",
                                    app_id,
                                    e.diagnostic()
                                ),
                            );
                        }
                    }
                }
            }
        }
        Err(e) => {
            if e.is_rate_limited() {
                persist_pending_upload_intent(
                    vault,
                    steam_dir,
                    account_id,
                    app_id,
                    base_cn,
                    assigned_cn,
                    app_build_id,
                    all_committed_names,
                    deleted_files,
                    log_path,
                    schedule_bg_retry,
                );
                return BatchUploadOutcome::Deferred;
            }
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[BatchUpload] AVISO: Falha ao listar pasta raiz de app={} antes do lote: {}",
                        app_id,
                        e.diagnostic()
                    ),
                );
            }
        }
    }

    // AC-03: Filtrar arquivos inalterados que já existem no manifest.tsv remoto com mesmo tamanho e SHA-1
    let deleted_lookup: HashSet<&str> = deleted_files.iter().map(|s| s.as_str()).collect();
    let files_to_upload: Vec<(String, Vec<u8>)> = if let Some(ref rem) = remote_manifest {
        committed_files
            .into_iter()
            .filter(|(rel_name, bytes)| {
                if deleted_lookup.contains(rel_name.as_str()) {
                    return true;
                }
                match rem.files.get(rel_name) {
                    Some(rem_rec) => {
                        !(rem_rec.raw_size == bytes.len() as u64
                            && rem_rec.sha1 == sha1_digest(bytes))
                    }
                    None => true,
                }
            })
            .collect()
    } else {
        committed_files
    };

    // Se delta efetivo for vazio e o manifest remoto já contiver todos os arquivos locais idênticos, 0 uploads!
    if files_to_upload.is_empty() && deleted_files.is_empty() {
        if let Some(ref rem) = remote_manifest {
            let local_m = vault.load_and_reconcile_manifest(account_id, app_id);
            let all_local_match_remote = local_m.files.iter().all(|(k, v)| {
                rem.files
                    .get(k)
                    .map(|rv| rv.raw_size == v.raw_size && rv.sha1 == v.sha1)
                    .unwrap_or(false)
            });
            if all_local_match_remote {
                let mut synced_m = rem.clone();
                if local_m.change_number > synced_m.change_number {
                    synced_m.change_number = local_m.change_number;
                }
                let _ = vault.save_cloud_manifest(account_id, app_id, &synced_m);
                vault.clear_pending_upload(account_id, app_id);
                gdrive_rate_limit::update_shared_pending_count(
                    count_pending_sync_items(vault),
                    "daemon",
                );
                put_serve_cache(
                    account_id,
                    app_id,
                    CloudManifestFetch::Manifest(synced_m.clone()),
                );
                if let Some(lp) = log_path {
                    crate::log_msg(
                        lp,
                        &format!(
                            "[BatchUpload] Delta vazio (todos os saves ja identicos na nuvem): app={} CN={} (0 uploads)",
                            app_id, synced_m.change_number
                        ),
                    );
                }
                return BatchUploadOutcome::Succeeded(synced_m);
            }
        }
    }

    let remaining_names_before_bfs: Vec<String> =
        files_to_upload.iter().map(|(n, _)| n.clone()).collect();

    // Preparação BFS deduplicada de subpastas profundas + pré-listagem de folhas
    let (dir_ids, leaf_snapshots) = match prepare_batch_directories_and_snapshots(
        client,
        &token_path,
        &app_folder_id,
        &files_to_upload,
        root_snapshot,
        meta_opts,
    ) {
        Ok(res) => res,
        Err(e) => {
            if e.is_rate_limited() {
                persist_pending_upload_intent(
                    vault,
                    steam_dir,
                    account_id,
                    app_id,
                    base_cn,
                    assigned_cn,
                    app_build_id,
                    remaining_names_before_bfs,
                    deleted_files,
                    log_path,
                    schedule_bg_retry,
                );
                return BatchUploadOutcome::Deferred;
            }
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[BatchUpload] ERRO ao preparar estrutura de subpastas para app={}: {}",
                        app_id,
                        e.diagnostic()
                    ),
                );
            }
            return BatchUploadOutcome::Failed;
        }
    };

    let mut prepared_uploads: VecDeque<(String, String, String, Vec<u8>, Option<Option<DriveFileItem>>)> =
        VecDeque::with_capacity(files_to_upload.len());
    for (rel_name, bytes) in files_to_upload {
        let normalized = rel_name.replace('\\', "/");
        let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let dir_rel = parts[..parts.len() - 1].join("/");
        let leaf = parts[parts.len() - 1].to_string();
        let Some(parent_id) = dir_ids.get(&dir_rel).cloned() else {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[BatchUpload] ERRO: Diretorio pai '{}' ausente apos preparacao BFS para app={} file='{}'",
                        dir_rel, app_id, rel_name
                    ),
                );
            }
            return BatchUploadOutcome::Failed;
        };
        let known_existing = leaf_snapshots
            .get(&parent_id)
            .map(|snap| snap.get(&leaf).cloned());
        prepared_uploads.push_back((rel_name, parent_id, leaf, bytes, known_existing));
    }

    let any_failed = AtomicBool::new(false);
    let rate_limited_hit = AtomicBool::new(false);
    let uploaded_ok: Mutex<HashSet<String>> = Mutex::new(HashSet::new());

    if !prepared_uploads.is_empty() {
        let worker_count = prepared_uploads.len().min(MAX_BATCH_WORKERS).max(1);
        let queue = Mutex::new(prepared_uploads);
        let budget = InflightBudget::new();

        std::thread::scope(|s| {
            for _ in 0..worker_count {
                let q_ref = &queue;
                let b_ref = &budget;
                let failed_ref = &any_failed;
                let rl_ref = &rate_limited_hit;
                let ok_ref = &uploaded_ok;
                let tp_ref = token_path.as_path();
                s.spawn(move || loop {
                    if failed_ref.load(Ordering::Acquire) || gdrive_rate_limit::is_rate_limited_now()
                    {
                        if gdrive_rate_limit::is_rate_limited_now() {
                            rl_ref.store(true, Ordering::Release);
                            failed_ref.store(true, Ordering::Release);
                        }
                        break;
                    }
                    let next_item = {
                        let mut g = q_ref.lock().unwrap_or_else(|e| e.into_inner());
                        g.pop_front()
                    };
                    let Some((rel_name, parent_id, leaf, bytes, known_existing)) = next_item else {
                        break;
                    };

                    let byte_len = bytes.len();
                    b_ref.acquire(byte_len);
                    let upload_res = client.run_with_auth_retry(
                        tp_ref,
                        DriveRequestOptions::background(20_000),
                        |tok| {
                            client.upload_file_detailed(
                                tok,
                                &parent_id,
                                &leaf,
                                &bytes,
                                known_existing.clone(),
                            )
                        },
                    );
                    b_ref.release(byte_len);

                    match upload_res {
                        Ok(_) => {
                            ok_ref
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(rel_name.clone());
                            if let Some(lp) = log_path {
                                crate::log_msg(
                                    lp,
                                    &format!(
                                        "[BatchUpload] OK: app={} file='{}' ({}B)",
                                        app_id, rel_name, byte_len
                                    ),
                                );
                            }
                        }
                        Err(err) => {
                            if err.is_rate_limited() {
                                rl_ref.store(true, Ordering::Release);
                            }
                            failed_ref.store(true, Ordering::Release);
                            if let Some(lp) = log_path {
                                crate::log_msg(
                                    lp,
                                    &format!(
                                        "[BatchUpload] ERRO: Falha ao enviar app={} file='{}' ({}B): {}",
                                        app_id,
                                        rel_name,
                                        byte_len,
                                        err.diagnostic()
                                    ),
                                );
                            }
                            break;
                        }
                    }
                });
            }
        });
    }

    if !any_failed.load(Ordering::Acquire) {
        for del_rel in &deleted_files {
            if let Err(err) =
                delete_rel_path_on_drive_detailed(client, &token_path, &app_folder_id, del_rel)
            {
                if err.is_rate_limited() {
                    rate_limited_hit.store(true, Ordering::Release);
                }
                any_failed.store(true, Ordering::Release);
                if let Some(lp) = log_path {
                    crate::log_msg(
                        lp,
                        &format!(
                            "[BatchUpload] ERRO: Falha ao remover arquivo deletado no Drive app={} file='{}': {}",
                            app_id,
                            del_rel,
                            err.diagnostic()
                        ),
                    );
                }
                break;
            }
        }
    }

    if any_failed.load(Ordering::Acquire) {
        if rate_limited_hit.load(Ordering::Acquire) {
            let done_set: HashSet<String> = uploaded_ok
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let still_pending: Vec<String> = remaining_names_before_bfs
                .into_iter()
                .filter(|n| !done_set.contains(n))
                .collect();
            persist_pending_upload_intent_excluding(
                vault,
                steam_dir,
                account_id,
                app_id,
                base_cn,
                assigned_cn,
                app_build_id,
                still_pending,
                deleted_files,
                &done_set,
                log_path,
                schedule_bg_retry,
            );
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[BatchUpload] PAUSADO POR RATE LIMIT: Lote de app={} salvo em pending_upload.json; manifest.tsv NAO publicado (CN permanece {}).",
                        app_id, base_cn
                    ),
                );
            }
            return BatchUploadOutcome::Deferred;
        }
        if let Some(lp) = log_path {
            crate::log_msg(
                lp,
                &format!(
                    "[BatchUpload] ABORTADO: Lote de app={} teve falha; manifest.tsv NAO foi publicado e CN permanece em {}.",
                    app_id, base_cn
                ),
            );
        }
        return BatchUploadOutcome::Failed;
    }

    // Todos os arquivos do lote subiram com 100% de sucesso!
    // Faz merge seguro com entradas remotas não deletadas e promove o CN.
    let deleted_set: HashSet<String> = deleted_files.into_iter().collect();
    let mut final_manifest = vault.load_and_reconcile_manifest(account_id, app_id);
    if let Some(rem) = remote_manifest.or_else(|| vault.load_cloud_manifest(account_id, app_id)) {
        if final_manifest.default_root_token.is_empty() && !rem.default_root_token.is_empty() {
            final_manifest.default_root_token = rem.default_root_token;
        }
        for (k, v) in rem.files {
            if !deleted_set.contains(&k) && !final_manifest.files.contains_key(&k) {
                final_manifest.files.insert(k, v);
            }
        }
    }
    for del_k in &deleted_set {
        final_manifest.files.remove(del_k);
    }

    let final_cn = assigned_cn.max(final_manifest.change_number);
    final_manifest.change_number = final_cn;
    if app_build_id != 0 {
        final_manifest.app_build_id = app_build_id;
    }

    let manifest_str = VaultStorage::serialize_app_manifest(&final_manifest);
    let manifest_bytes = manifest_str.as_bytes();
    let manifest_hash = sha1_digest(manifest_bytes);

    let publish_opts = DriveRequestOptions::background(30_000);
    if let Err(err) = publish_manifest_resilient(
        client,
        &token_path,
        account_id,
        app_id,
        &app_folder_id,
        manifest_bytes,
        publish_opts,
    ) {
        if let Some(lp) = log_path {
            crate::log_msg(
                lp,
                &format!(
                    "[BatchUpload] ERRO: Saves enviados, mas falhou ao publicar manifest.tsv para app={} CN={} ({}); gravando pending_manifest.tsv para recuperacao automatica.",
                    app_id,
                    final_cn,
                    err.diagnostic()
                ),
            );
        }
        let _ = vault.save_manifest(account_id, app_id, &final_manifest);
        vault.clear_pending_upload(account_id, app_id);
        if let Err(save_err) = vault.save_pending_manifest(account_id, app_id, &final_manifest) {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[BatchUpload] [WARN] Falha ao gravar pending_manifest.tsv em disco para app={} CN={}: {} (recuperacao mantida apenas em memoria).",
                        app_id, final_cn, save_err
                    ),
                );
            }
        }
        mark_pending_manifest_in_memory(account_id, app_id);
        gdrive_rate_limit::update_shared_pending_count(count_pending_sync_items(vault), "daemon");
        if schedule_bg_retry {
            schedule_pending_sync_worker(
                steam_dir.to_path_buf(),
                vault.clone(),
                log_path.cloned(),
            );
        }
        return BatchUploadOutcome::PendingManifest(final_manifest);
    }

    let _ = vault.save_manifest(account_id, app_id, &final_manifest);
    let _ = vault.save_cloud_manifest(account_id, app_id, &final_manifest);
    vault.clear_pending_manifest(account_id, app_id);
    vault.clear_pending_upload(account_id, app_id);
    clear_pending_manifest_in_memory(account_id, app_id);
    gdrive_rate_limit::update_shared_pending_count(count_pending_sync_items(vault), "daemon");

    // AC-04: stats.json NÃO é enviado durante gameplay / BatchUpload; apenas ao encerrar jogo/Steam ou ação manual.

    if let Ok(mut guard) = LAST_UPLOADED_MANIFEST.lock() {
        let map = guard.get_or_insert_with(HashMap::new);
        map.insert((account_id, app_id), manifest_hash);
    }
    put_serve_cache(
        account_id,
        app_id,
        CloudManifestFetch::Manifest(final_manifest.clone()),
    );

    if let Some(lp) = log_path {
        crate::log_msg(
            lp,
            &format!(
                "[BatchUpload] Lote concluido com SUCESSO: app={} CN={} ({} arquivos no manifesto)",
                app_id,
                final_cn,
                final_manifest.files.len()
            ),
        );
    }

    BatchUploadOutcome::Succeeded(final_manifest)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatsSyncOutcome {
    Uploaded,
    SkippedUnchanged,
    DeferredRateLimited,
    NotConfiguredOrEmpty,
    Failed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PendingCycleReport {
    pub manifests_flushed: usize,
    pub uploads_flushed: usize,
    pub stats_flushed: usize,
    pub stopped_by_rate_limit: bool,
    pub remaining_pending: usize,
    pub order_trace: Vec<String>,
}

fn schedule_pending_sync_worker(
    steam_dir: PathBuf,
    vault: VaultStorage,
    log_path: Option<PathBuf>,
) {
    if SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
        return;
    }

    let should_spawn = {
        let mut st = PENDING_SYNC_WORKER
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        st.steam_dir = Some(steam_dir);
        st.vault = Some(vault);
        if log_path.is_some() {
            st.log_path = log_path;
        }
        if st.running {
            PENDING_SYNC_WORKER.1.notify_all();
            false
        } else {
            st.running = true;
            true
        }
    };

    if !should_spawn {
        return;
    }

    std::thread::spawn(move || {
        struct WorkerRunningGuard;
        impl Drop for WorkerRunningGuard {
            fn drop(&mut self) {
                let mut st = PENDING_SYNC_WORKER
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                st.running = false;
            }
        }
        let _guard = WorkerRunningGuard;
        let client = DriveClient::with_source("daemon");

        loop {
            if SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
                break;
            }

            let (sd, vault, lp) = {
                let st = PENDING_SYNC_WORKER
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                match (st.steam_dir.clone(), st.vault.clone()) {
                    (Some(sd), Some(v)) => (sd, v, st.log_path.clone()),
                    _ => break,
                }
            };

            let pending_now = count_pending_sync_items(&vault);
            gdrive_rate_limit::update_shared_pending_count(pending_now, "daemon");
            if pending_now == 0 {
                break;
            }

            let rem_ms = gdrive_rate_limit::remaining_pause_ms();
            if rem_ms > 0 {
                let wait_slice = Duration::from_millis(rem_ms.min(5_000));
                let st = PENDING_SYNC_WORKER
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let _ = PENDING_SYNC_WORKER
                    .1
                    .wait_timeout(st, wait_slice)
                    .unwrap_or_else(|e| e.into_inner());
                continue;
            }

            let report = process_pending_sync_cycle_with_client(
                &client,
                &sd,
                &vault,
                None,
                lp.as_ref(),
            );

            if SHUTDOWN_REQUESTED.load(Ordering::Acquire) || report.remaining_pending == 0 {
                break;
            }

            if report.stopped_by_rate_limit {
                continue;
            }

            if report.manifests_flushed == 0
                && report.uploads_flushed == 0
                && report.stats_flushed == 0
            {
                // Transient non-rate-limit error (e.g. offline/503): back off gently
                let st = PENDING_SYNC_WORKER
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let _ = PENDING_SYNC_WORKER
                    .1
                    .wait_timeout(st, Duration::from_secs(10))
                    .unwrap_or_else(|e| e.into_inner());
            }
        }
    });
}

pub(crate) fn process_pending_sync_cycle_with_client(
    client: &DriveClient,
    steam_dir: &Path,
    vault: &VaultStorage,
    filter_account: Option<u32>,
    log_path: Option<&PathBuf>,
) -> PendingCycleReport {
    let mut report = PendingCycleReport::default();

    if SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
        report.remaining_pending = count_pending_sync_items(vault);
        return report;
    }

    if gdrive_rate_limit::is_rate_limited_now() {
        report.stopped_by_rate_limit = true;
        report.remaining_pending = count_pending_sync_items(vault);
        gdrive_rate_limit::update_shared_pending_count(report.remaining_pending, "daemon");
        return report;
    }

    // Priority 1: Pending manifests (`pending_manifest.tsv`) — closes CN quickly & monotonically
    let manifest_targets: Vec<(u32, u32)> = collect_pending_manifest_targets(vault)
        .into_iter()
        .filter(|(acct, _)| filter_account.map(|fa| fa == *acct).unwrap_or(true))
        .collect();
    for (acct, app) in manifest_targets {
        if SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
            break;
        }
        if gdrive_rate_limit::is_rate_limited_now() {
            report.stopped_by_rate_limit = true;
            break;
        }
        if flush_pending_manifest_for_app_with_client(
            client,
            steam_dir,
            acct,
            app,
            vault,
            DriveRequestOptions::background(20_000),
            log_path,
        ) {
            report.manifests_flushed += 1;
            report.order_trace.push(format!("manifest:{}:{}", acct, app));
        } else if gdrive_rate_limit::is_rate_limited_now() {
            report.stopped_by_rate_limit = true;
            break;
        }
    }

    // Priority 2: Pending save batch uploads (`pending_upload.json`)
    if !report.stopped_by_rate_limit && !SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
        for (acct, app) in vault.list_pending_upload_apps(filter_account) {
            if SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
                break;
            }
            if gdrive_rate_limit::is_rate_limited_now() {
                report.stopped_by_rate_limit = true;
                break;
            }
            let Some(intent) = vault.load_pending_upload(acct, app) else {
                continue;
            };
            let app_lock = get_app_upload_lock(acct, app);
            let _lock_guard = app_lock.lock().unwrap_or_else(|e| e.into_inner());
            let Some(_xproc_lease) =
                gdrive_rate_limit::try_acquire_cross_process_transfer_lease(
                    acct,
                    app,
                    "upload",
                    "daemon",
                )
            else {
                continue;
            };

            let mut committed_files = Vec::new();
            for rel in &intent.pending_files {
                if let Some(bytes) = vault.read_save_file(acct, app, rel) {
                    committed_files.push((rel.clone(), bytes));
                }
            }
            if committed_files.is_empty() && intent.deleted_files.is_empty() {
                vault.clear_pending_upload(acct, app);
                continue;
            }

            let outcome = run_batch_upload_locked_with_client(
                client,
                steam_dir,
                acct,
                app,
                intent.base_cn,
                intent.assigned_cn,
                intent.app_build_id,
                committed_files,
                intent.deleted_files.clone(),
                vault,
                log_path,
                false,
            );
            match outcome {
                BatchUploadOutcome::Succeeded(_) | BatchUploadOutcome::PendingManifest(_) => {
                    vault.clear_pending_upload(acct, app);
                    report.uploads_flushed += 1;
                    report.order_trace.push(format!("upload:{}:{}", acct, app));
                }
                BatchUploadOutcome::Deferred => {
                    report.stopped_by_rate_limit = true;
                    break;
                }
                BatchUploadOutcome::Failed | BatchUploadOutcome::StillInProgress => {
                    if gdrive_rate_limit::is_rate_limited_now() {
                        report.stopped_by_rate_limit = true;
                        break;
                    }
                }
            }
        }
    }

    // Priority 3: Pending stats (`pending_stats.flag`) — STRICTLY ONLY when all saves & manifests are clear!
    let has_any_pending_saves = !collect_pending_manifest_targets(vault)
        .into_iter()
        .filter(|(acct, _)| filter_account.map(|fa| fa == *acct).unwrap_or(true))
        .collect::<Vec<_>>()
        .is_empty()
        || !vault.list_pending_upload_apps(filter_account).is_empty();

    if !report.stopped_by_rate_limit
        && !SHUTDOWN_REQUESTED.load(Ordering::Acquire)
        && !has_any_pending_saves
    {
        for (acct, app) in vault.list_pending_stats_apps(filter_account) {
            if SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
                break;
            }
            if gdrive_rate_limit::is_rate_limited_now() {
                report.stopped_by_rate_limit = true;
                break;
            }
            // G5: Never overtake an in-flight background save upload for this app
            let app_lock = get_app_upload_lock(acct, app);
            let Ok(_lock_guard) = app_lock.try_lock() else {
                continue;
            };
            match sync_game_stats_to_gdrive_with_client(client, steam_dir, acct, app, vault, log_path)
            {
                StatsSyncOutcome::Uploaded => {
                    report.stats_flushed += 1;
                    report.order_trace.push(format!("stats:{}:{}", acct, app));
                }
                StatsSyncOutcome::SkippedUnchanged | StatsSyncOutcome::NotConfiguredOrEmpty => {
                    vault.clear_pending_stats(acct, app);
                }
                StatsSyncOutcome::DeferredRateLimited => {
                    report.stopped_by_rate_limit = true;
                    break;
                }
                StatsSyncOutcome::Failed => {}
            }
        }
    }

    report.remaining_pending = count_pending_sync_items(vault);
    gdrive_rate_limit::update_shared_pending_count(report.remaining_pending, "daemon");
    report
}

pub fn schedule_pending_sync_sweep(
    steam_dir: PathBuf,
    account_id: u32,
    vault: VaultStorage,
    log_path: Option<PathBuf>,
) {
    if account_id == 0 {
        return;
    }
    let total = count_pending_sync_items(&vault);
    gdrive_rate_limit::update_shared_pending_count(total, "daemon");
    if total == 0 {
        return;
    }
    schedule_pending_sync_worker(steam_dir, vault, log_path);
}

pub fn enqueue_pending_stats_sync(
    steam_dir: PathBuf,
    account_id: u32,
    app_id: u32,
    vault: VaultStorage,
    log_path: Option<PathBuf>,
) {
    if is_invalid_sync_target(account_id, app_id) || !is_gdrive_configured(&steam_dir) {
        return;
    }
    let _ = vault.mark_pending_stats(account_id, app_id);
    gdrive_rate_limit::update_shared_pending_count(count_pending_sync_items(&vault), "daemon");
    schedule_pending_sync_worker(steam_dir, vault, log_path);
}

#[allow(dead_code)]
pub fn flush_pending_manifest_for_app(
    steam_dir: &Path,
    account_id: u32,
    app_id: u32,
    vault: &VaultStorage,
    log_path: Option<&PathBuf>,
) -> bool {
    let client = DriveClient::new_default();
    flush_pending_manifest_for_app_with_client(
        &client,
        steam_dir,
        account_id,
        app_id,
        vault,
        DriveRequestOptions::background(20_000),
        log_path,
    )
}

pub(crate) fn flush_pending_manifest_for_app_with_client(
    client: &DriveClient,
    steam_dir: &Path,
    account_id: u32,
    app_id: u32,
    vault: &VaultStorage,
    opts: DriveRequestOptions,
    log_path: Option<&PathBuf>,
) -> bool {
    if is_invalid_sync_target(account_id, app_id) {
        return false;
    }

    let app_lock = get_app_upload_lock(account_id, app_id);
    let _lock_guard = app_lock.lock().unwrap_or_else(|e| e.into_inner());

    let Some(pending) = vault.load_pending_manifest(account_id, app_id) else {
        clear_pending_manifest_in_memory(account_id, app_id);
        return true;
    };

    let Some(token_path) = resolve_token_path(steam_dir) else {
        return false;
    };

    let app_folder_id = match ensure_app_drive_folder_detailed(
        client,
        &token_path,
        account_id,
        app_id,
        opts,
    ) {
        Ok(id) => id,
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[PendingManifest] ERRO: Falha ao resolver pasta para app={} acct={}: {}",
                        app_id,
                        account_id,
                        e.diagnostic()
                    ),
                );
            }
            return false;
        }
    };

    // Monotonicidade estrita de CN (R03): nunca sobrescrever manifest.tsv remoto com CN superior!
    match client.run_with_auth_retry(&token_path, opts, |tok| {
        client.find_drive_file_in_folder_detailed(tok, &app_folder_id, "manifest.tsv", opts, false)
    }) {
        Ok(Some((m_item, _))) => {
            match client.run_with_auth_retry(&token_path, opts, |tok| {
                client.download_drive_file_detailed(tok, &m_item.id, opts)
            }) {
                Ok(remote_bytes) => {
                    let remote_m = VaultStorage::parse_app_manifest_str(&String::from_utf8_lossy(
                        &remote_bytes,
                    ));
                    if remote_m.change_number > pending.change_number {
                        if let Some(lp) = log_path {
                            crate::log_msg(
                                lp,
                                &format!(
                                    "[PendingManifest] Descartando pending_manifest.tsv obsoleto para app={} acct={} (pending_cn={} < remote_cn={}) por monotonicidade.",
                                    app_id, account_id, pending.change_number, remote_m.change_number
                                ),
                            );
                        }
                        vault.clear_pending_manifest(account_id, app_id);
                        clear_pending_manifest_in_memory(account_id, app_id);
                        return true;
                    }
                }
                Err(e) if e.is_not_found() => {
                    invalidate_cached_file_entry(&app_folder_id, "manifest.tsv");
                }
                Err(e) => {
                    if let Some(lp) = log_path {
                        crate::log_msg(
                            lp,
                            &format!(
                                "[PendingManifest] AVISO: Nao foi possivel baixar manifest.tsv remoto para verificar monotonicidade (app={}): {}",
                                app_id,
                                e.diagnostic()
                            ),
                        );
                    }
                    return false;
                }
            }
        }
        Ok(None) => {}
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[PendingManifest] AVISO: Nao foi possivel verificar manifest.tsv remoto antes do flush (app={}): {}",
                        app_id,
                        e.diagnostic()
                    ),
                );
            }
            return false;
        }
    }

    let manifest_str = VaultStorage::serialize_app_manifest(&pending);
    let manifest_bytes = manifest_str.as_bytes();
    let manifest_hash = sha1_digest(manifest_bytes);

    match publish_manifest_resilient(
        client,
        &token_path,
        account_id,
        app_id,
        &app_folder_id,
        manifest_bytes,
        opts,
    ) {
        Ok(_) => {
            let _ = vault.save_cloud_manifest(account_id, app_id, &pending);
            if let Ok(mut guard) = LAST_UPLOADED_MANIFEST.lock() {
                let map = guard.get_or_insert_with(HashMap::new);
                map.insert((account_id, app_id), manifest_hash);
            }
            put_serve_cache(
                account_id,
                app_id,
                CloudManifestFetch::Manifest(pending.clone()),
            );
            vault.clear_pending_manifest(account_id, app_id);
            clear_pending_manifest_in_memory(account_id, app_id);
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[PendingManifest] SUCESSO: manifest.tsv pendente publicado para app={} acct={} CN={}",
                        app_id, account_id, pending.change_number
                    ),
                );
            }
            true
        }
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[PendingManifest] ERRO: Falha ao publicar manifest.tsv pendente para app={} acct={} CN={}: {}",
                        app_id,
                        account_id,
                        pending.change_number,
                        e.diagnostic()
                    ),
                );
            }
            false
        }
    }
}

pub fn flush_all_pending_manifests(
    steam_dir: &Path,
    vault: &VaultStorage,
    deadline: Instant,
    log_path: Option<&PathBuf>,
) -> usize {
    let client = DriveClient::new_default();
    flush_all_pending_manifests_with_client(&client, steam_dir, vault, deadline, log_path)
}

pub(crate) fn flush_all_pending_manifests_with_client(
    client: &DriveClient,
    steam_dir: &Path,
    vault: &VaultStorage,
    deadline: Instant,
    log_path: Option<&PathBuf>,
) -> usize {
    let targets = collect_pending_manifest_targets(vault);
    let mut flushed = 0usize;
    for (acct, app) in targets {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining_ms = deadline
            .saturating_duration_since(now)
            .as_millis()
            .min(u32::MAX as u128) as u32;
        let opts = DriveRequestOptions {
            timeout_ms: remaining_ms.clamp(1_000, 5_000),
            max_attempts: 2,
            base_backoff_ms: 400,
        };
        if flush_pending_manifest_for_app_with_client(
            client, steam_dir, acct, app, vault, opts, log_path,
        ) {
            flushed += 1;
        }
    }
    flushed
}

#[allow(dead_code)]
pub fn schedule_pending_manifest_sweep(
    steam_dir: PathBuf,
    account_id: u32,
    vault: VaultStorage,
    log_path: Option<PathBuf>,
) {
    schedule_pending_sync_sweep(steam_dir, account_id, vault, log_path);
}

#[allow(dead_code)]
pub fn sync_game_stats_to_gdrive(
    steam_dir: &Path,
    account_id: u32,
    app_id: u32,
    vault: &VaultStorage,
    log_path: Option<&PathBuf>,
) -> bool {
    let client = DriveClient::with_source("daemon");
    matches!(
        sync_game_stats_to_gdrive_with_client(
            &client,
            steam_dir,
            account_id,
            app_id,
            vault,
            log_path,
        ),
        StatsSyncOutcome::Uploaded | StatsSyncOutcome::SkippedUnchanged
    )
}

pub(crate) fn sync_game_stats_to_gdrive_with_client(
    client: &DriveClient,
    steam_dir: &Path,
    account_id: u32,
    app_id: u32,
    vault: &VaultStorage,
    log_path: Option<&PathBuf>,
) -> StatsSyncOutcome {
    if is_invalid_sync_target(account_id, app_id) {
        return StatsSyncOutcome::NotConfiguredOrEmpty;
    }

    let Some(local_stats) =
        cr_common::stats::capture_local_game_stats(steam_dir, account_id, app_id)
    else {
        vault.clear_pending_stats(account_id, app_id);
        return StatsSyncOutcome::NotConfiguredOrEmpty;
    };

    let existing_vault = vault.load_stats(account_id, app_id);
    let final_stats = match existing_vault {
        Some(ex) => {
            let mut merged = ex.clone();
            merged.merge_with(&local_stats);
            // Preserve previous updated_at when canonical content is unchanged to avoid churning MD5/disk
            if ex.has_same_canonical_content(&merged) {
                merged.updated_at = ex.updated_at;
            }
            merged
        }
        None => local_stats,
    };

    let _ = vault.save_stats(account_id, app_id, &final_stats);

    let canonical_digest = final_stats.canonical_content_sha256();
    if vault
        .load_stats_synced_digest(account_id, app_id)
        .as_deref()
        == Some(canonical_digest.as_str())
    {
        vault.clear_pending_stats(account_id, app_id);
        gdrive_rate_limit::update_shared_pending_count(count_pending_sync_items(vault), "daemon");
        return StatsSyncOutcome::SkippedUnchanged;
    }

    let Some(token_path) = resolve_token_path(steam_dir) else {
        return StatsSyncOutcome::NotConfiguredOrEmpty;
    };

    if gdrive_rate_limit::is_rate_limited_now() {
        let _ = vault.mark_pending_stats(account_id, app_id);
        gdrive_rate_limit::update_shared_pending_count(count_pending_sync_items(vault), "daemon");
        return StatsSyncOutcome::DeferredRateLimited;
    }

    let opts = DriveRequestOptions::background(25_000);
    let app_folder_id = match ensure_app_drive_folder_detailed(
        client,
        &token_path,
        account_id,
        app_id,
        opts,
    ) {
        Ok(id) => id,
        Err(e) => {
            if e.is_rate_limited() {
                let _ = vault.mark_pending_stats(account_id, app_id);
                gdrive_rate_limit::update_shared_pending_count(
                    count_pending_sync_items(vault),
                    "daemon",
                );
                return StatsSyncOutcome::DeferredRateLimited;
            }
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive] ERRO ao resolver pasta para stats.json (app={}): {}",
                        app_id,
                        e.diagnostic()
                    ),
                );
            }
            return StatsSyncOutcome::Failed;
        }
    };

    let Ok(stats_bytes) = serde_json::to_vec_pretty(&final_stats) else {
        return StatsSyncOutcome::Failed;
    };

    match client.run_with_auth_retry(&token_path, opts, |tok| {
        client.upload_file_detailed(tok, &app_folder_id, "stats.json", &stats_bytes, None)
    }) {
        Ok(_) => {
            let _ = vault.save_stats_synced_digest(account_id, app_id, &canonical_digest);
            vault.clear_pending_stats(account_id, app_id);
            gdrive_rate_limit::update_shared_pending_count(
                count_pending_sync_items(vault),
                "daemon",
            );
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive] stats.json sincronizado com sucesso: app={} (tempo={}m, {} conquistas)",
                        app_id,
                        final_stats.playtime_minutes,
                        final_stats.achievements.len()
                    ),
                );
            }
            StatsSyncOutcome::Uploaded
        }
        Err(e) => {
            if e.is_rate_limited() {
                let _ = vault.mark_pending_stats(account_id, app_id);
                gdrive_rate_limit::update_shared_pending_count(
                    count_pending_sync_items(vault),
                    "daemon",
                );
                return StatsSyncOutcome::DeferredRateLimited;
            }
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive] ERRO ao enviar stats.json (app={}): {}",
                        app_id,
                        e.diagnostic()
                    ),
                );
            }
            StatsSyncOutcome::Failed
        }
    }
}

fn resolve_or_create_subpath_detailed(
    client: &DriveClient,
    token_path: &Path,
    app_folder_id: &str,
    rel_filename: &str,
    opts: DriveRequestOptions,
) -> Result<(String, String), DriveError> {
    let normalized = rel_filename.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return Err(DriveError::InvalidResponse(
            "empty relative filename".to_string(),
        ));
    }
    let mut parent_id = app_folder_id.to_string();
    for sub in &parts[..parts.len() - 1] {
        parent_id = client.run_with_auth_retry(token_path, opts, |tok| {
            client.find_or_create_drive_folder_detailed(tok, sub, Some(&parent_id), opts)
        })?;
    }
    Ok((parent_id, parts[parts.len() - 1].to_string()))
}

fn delete_rel_path_on_drive_detailed(
    client: &DriveClient,
    token_path: &Path,
    app_folder_id: &str,
    rel_filename: &str,
) -> Result<(), DriveError> {
    let normalized = rel_filename.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return Ok(());
    }
    let opts = DriveRequestOptions::background(20_000);
    let mut parent_id = app_folder_id.to_string();
    for sub in &parts[..parts.len() - 1] {
        match client.run_with_auth_retry(token_path, opts, |tok| {
            client.find_drive_folder_detailed(tok, sub, Some(&parent_id), opts)
        })? {
            Some(id) => parent_id = id,
            None => return Ok(()),
        }
    }
    let leaf = parts[parts.len() - 1];
    client.run_with_auth_retry(token_path, opts, |tok| {
        client.delete_drive_file_in_folder_detailed(tok, &parent_id, leaf)
    })
}

/// Asynchronous-safe helper to upload a single file into `ChronoKeep/<account_id>/<app_id>/<rel_path>` on Google Drive.
pub fn sync_file_to_gdrive(
    exe_dir: &Path,
    account_id: u32,
    app_id: u32,
    rel_filename: &str,
    data: &[u8],
    log_path: Option<&PathBuf>,
) -> bool {
    if is_invalid_sync_target(account_id, app_id) {
        return false;
    }

    let _active = ActiveUploadGuard::acquire(account_id, app_id);
    let client = DriveClient::new_default();
    let Some(token_path) = resolve_token_path(exe_dir) else {
        if let Some(lp) = log_path {
            crate::log_msg(
                lp,
                &format!(
                    "[Google Drive Upload] Abortado: chronokeep_gdrive.json nao encontrado em {:?}",
                    exe_dir
                ),
            );
        }
        return false;
    };

    let opts = DriveRequestOptions::background(25_000);
    let app_folder_id = match ensure_app_drive_folder_detailed(
        &client,
        &token_path,
        account_id,
        app_id,
        opts,
    ) {
        Ok(id) => id,
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive Upload] ERRO: Falha ao encontrar ou criar pasta do app {}: {}",
                        app_id,
                        e.diagnostic()
                    ),
                );
            }
            return false;
        }
    };

    let (parent_id, leaf_name) = match resolve_or_create_subpath_detailed(
        &client,
        &token_path,
        &app_folder_id,
        rel_filename,
        opts,
    ) {
        Ok(pair) => pair,
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive Upload] ERRO ao resolver subpasta para app={} file='{}': {}",
                        app_id,
                        rel_filename,
                        e.diagnostic()
                    ),
                );
            }
            return false;
        }
    };

    match client.run_with_auth_retry(&token_path, opts, |tok| {
        client.upload_file_detailed(tok, &parent_id, &leaf_name, data, None)
    }) {
        Ok(_) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive Upload] SUCESSO: app={} file='{}' ({}B) enviado com sucesso",
                        app_id,
                        rel_filename,
                        data.len()
                    ),
                );
            }
            true
        }
        Err(DriveError::NotFound { .. }) => {
            invalidate_cached_folder_entry(Some(&app_folder_id), &leaf_name);
            invalidate_cached_folder_by_id(&parent_id);
            let retry_res = ensure_app_drive_folder_detailed(
                &client,
                &token_path,
                account_id,
                app_id,
                opts,
            )
            .and_then(|fresh_app| {
                resolve_or_create_subpath_detailed(
                    &client,
                    &token_path,
                    &fresh_app,
                    rel_filename,
                    opts,
                )
            })
            .and_then(|(fresh_parent, fresh_leaf)| {
                client.run_with_auth_retry(&token_path, opts, |tok| {
                    client.upload_file_detailed(tok, &fresh_parent, &fresh_leaf, data, None)
                })
            });
            match retry_res {
                Ok(_) => {
                    if let Some(lp) = log_path {
                        crate::log_msg(
                            lp,
                            &format!(
                                "[Google Drive Upload] SUCESSO apos recuperacao escopada: app={} file='{}' ({}B)",
                                app_id,
                                rel_filename,
                                data.len()
                            ),
                        );
                    }
                    true
                }
                Err(e2) => {
                    if let Some(lp) = log_path {
                        crate::log_msg(
                            lp,
                            &format!(
                                "[Google Drive Upload] ERRO: Falha ao enviar app={} file='{}': {}",
                                app_id,
                                rel_filename,
                                e2.diagnostic()
                            ),
                        );
                    }
                    false
                }
            }
        }
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive Upload] ERRO: Falha ao enviar app={} file='{}': {}",
                        app_id,
                        rel_filename,
                        e.diagnostic()
                    ),
                );
            }
            false
        }
    }
}

fn file_matches_remote(path: &Path, expected_size: u64, expected_md5: Option<&str>) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if meta.len() != expected_size {
        return false;
    }
    if let Some(remote_md5) = expected_md5 {
        if remote_md5.is_empty() {
            return true;
        }
        let Ok(local_md5) = cr_proto::md5::md5_file(path) else {
            return false;
        };
        local_md5.eq_ignore_ascii_case(remote_md5)
    } else {
        true
    }
}

fn compute_needed_pull_dirs_and_ensure_local_mirrors(
    vault: &VaultStorage,
    account_id: u32,
    app_id: u32,
    cloud_manifest: &AppManifest,
    cloud_is_newer: bool,
) -> (bool, HashSet<String>, HashSet<String>) {
    let mut missing_files = HashSet::new();
    let mut needed_dirs = HashSet::new();

    for (rel_key, rec) in &cloud_manifest.files {
        let vault_path = vault.resolve_file_disk_path(account_id, app_id, rel_key);
        let vault_exists = vault_path.as_ref().map(|p| p.exists()).unwrap_or(false);
        let vault_matches_sha = vault
            .read_save_file(account_id, app_id, rel_key)
            .map(|b| b.len() as u64 == rec.raw_size && sha1_digest(&b) == rec.sha1)
            .unwrap_or(false);

        if vault_matches_sha {
            // R04: Mirror from Vault to userdata/remote ONLY when root_token is empty
            if rec.root_token.is_empty() {
                if let (Some(sp), Some(vf)) = (vault.steam_path.as_ref(), vault_path.as_ref()) {
                    let user_dest = sp
                        .join("userdata")
                        .join(account_id.to_string())
                        .join(app_id.to_string())
                        .join("remote")
                        .join(rel_key);
                    if !user_dest.exists() {
                        if let Some(p) = user_dest.parent() {
                            let _ = fs::create_dir_all(p);
                        }
                        let _ = fs::copy(vf, &user_dest);
                    }
                }
            }
            continue;
        }

        // Seed Vault from local game path if identical SHA-1 already exists locally (0 Drive calls)
        let seeded_from_local = vault
            .resolve_autocloud_local_path(account_id, app_id, &rec.root_token, rel_key)
            .and_then(|lp| fs::read(lp).ok())
            .filter(|b| b.len() as u64 == rec.raw_size && sha1_digest(b) == rec.sha1)
            .and_then(|b| vault.write_save_file(account_id, app_id, rel_key, &b).ok())
            .is_some();
        if seeded_from_local {
            continue;
        }

        // R03: Never overwrite existing local vault file when cloud_cn <= local_cn
        if vault_exists && !cloud_is_newer {
            continue;
        }

        missing_files.insert(rel_key.clone());
        let norm = rel_key.replace('\\', "/");
        let segs: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
        if segs.len() > 1 {
            for depth in 1..segs.len() {
                needed_dirs.insert(segs[..depth].join("/"));
            }
        }
    }

    let all_up_to_date = missing_files.is_empty();
    (all_up_to_date, missing_files, needed_dirs)
}

#[allow(clippy::too_many_arguments)]
fn pull_stats_item_if_needed(
    client: &DriveClient,
    token_path: &Path,
    item: &DriveFileItem,
    account_id: u32,
    app_id: u32,
    vault: &VaultStorage,
    cloud_is_newer: bool,
    dl_opts: DriveRequestOptions,
    rate_limited: &mut bool,
    log_path: Option<&PathBuf>,
) -> usize {
    let vault_stats_path = vault.stats_path(account_id, app_id);
    let matches = file_matches_remote(&vault_stats_path, item.size, item.md5_checksum.as_deref());
    if !matches || cloud_is_newer {
        match client.run_with_auth_retry(token_path, dl_opts, |tok| {
            client.download_drive_file_detailed(tok, &item.id, dl_opts)
        }) {
            Ok(bytes) => {
                if let Ok(cloud_stats) =
                    serde_json::from_slice::<cr_common::stats::GameStatsData>(&bytes)
                {
                    let cloud_digest = cloud_stats.canonical_content_sha256();
                    let final_stats = if let Some(ref sp) = vault.steam_path {
                        if let Some(local_stats) =
                            cr_common::stats::capture_local_game_stats(sp, account_id, app_id)
                        {
                            let mut merged = local_stats;
                            merged.merge_with(&cloud_stats);
                            merged
                        } else {
                            cloud_stats
                        }
                    } else {
                        cloud_stats
                    };

                    let _ = vault.save_stats(account_id, app_id, &final_stats);
                    if final_stats.canonical_content_sha256() == cloud_digest {
                        let _ = vault.save_stats_synced_digest(account_id, app_id, &cloud_digest);
                    }

                    if let Some(ref sp) = vault.steam_path {
                        if cr_common::stats::restore_local_game_stats(
                            sp,
                            account_id,
                            app_id,
                            &final_stats,
                        )
                        .is_ok()
                        {
                            if let Some(lp) = log_path {
                                crate::log_msg(
                                    lp,
                                    &format!(
                                        "[Google Drive] Conquistas e tempo de jogo restaurados com sucesso para app={}",
                                        app_id
                                    ),
                                );
                            }
                            return 1;
                        }
                    }
                }
            }
            Err(e) => {
                if e.is_rate_limited() {
                    *rate_limited = true;
                }
                if let Some(lp) = log_path {
                    crate::log_msg(
                        lp,
                        &format!(
                            "[Google Drive] AVISO: Falha ao baixar stats.json para app={}: {}",
                            app_id,
                            e.diagnostic()
                        ),
                    );
                }
            }
        }
    } else {
        if let Some(vault_stats) = vault.load_stats(account_id, app_id) {
            if vault.load_stats_synced_digest(account_id, app_id).is_none() {
                let _ = vault.save_stats_synced_digest(
                    account_id,
                    app_id,
                    &vault_stats.canonical_content_sha256(),
                );
            }
            if let Some(ref sp) = vault.steam_path {
                let bkv_path = sp
                    .join("appcache")
                    .join("stats")
                    .join(format!("UserGameStats_{}_{}.bin", account_id, app_id));
                if !bkv_path.exists() {
                    let _ = cr_common::stats::restore_local_game_stats(
                        sp,
                        account_id,
                        app_id,
                        &vault_stats,
                    );
                }
            }
        }
    }
    0
}

#[allow(clippy::too_many_arguments)]
fn pull_drive_folder_recursive(
    client: &DriveClient,
    token_path: &Path,
    folder_id: &str,
    rel_prefix: &str,
    account_id: u32,
    app_id: u32,
    vault: &VaultStorage,
    cloud_manifest_ref: Option<&AppManifest>,
    needed_dirs_ref: Option<&HashSet<String>>,
    needed_files_ref: Option<&HashSet<String>>,
    cloud_is_newer: &mut bool,
    all_files_ok: &mut bool,
    rate_limited: &mut bool,
    log_path: Option<&PathBuf>,
) -> usize {
    if *rate_limited || gdrive_rate_limit::is_rate_limited_now() {
        *rate_limited = true;
        *all_files_ok = false;
        return 0;
    }

    let list_opts = DriveRequestOptions::background(30_000);
    let dl_opts = DriveRequestOptions::background(120_000);
    let items = match client.run_with_auth_retry(token_path, list_opts, |tok| {
        client.list_drive_files_detailed(tok, folder_id, list_opts, false)
    }) {
        Ok(it) => it,
        Err(e) => {
            if e.is_rate_limited() {
                *rate_limited = true;
            }
            *all_files_ok = false;
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive] ERRO ao listar pasta '{}' de app={}: {}",
                        if rel_prefix.is_empty() { "/" } else { rel_prefix },
                        app_id,
                        e.diagnostic()
                    ),
                );
            }
            return 0;
        }
    };

    let mut synced_count = 0;
    let mut owned_cloud_manifest: Option<AppManifest> = None;
    let mut owned_needed_dirs: Option<HashSet<String>> = None;
    let mut owned_needed_files: Option<HashSet<String>> = None;

    // Na raiz do app, lê manifest.tsv primeiro (reaproveitando cloud_manifest.tsv local se o MD5 bater!)
    // para fazer short-circuit (0 listagens N+1) ou delta seletivo apenas nas subpastas modificadas.
    if rel_prefix.is_empty() {
        let mut parsed_opt = None;
        for item in &items {
            if item.mime_type != "application/vnd.google-apps.folder"
                && item.name.eq_ignore_ascii_case("manifest.tsv")
            {
                let cloud_m_path = vault.cloud_manifest_path(account_id, app_id);
                let reuse_local_cloud_m = file_matches_remote(
                    &cloud_m_path,
                    item.size,
                    item.md5_checksum.as_deref(),
                )
                .then(|| vault.load_cloud_manifest(account_id, app_id))
                .flatten();

                if let Some(cached_parsed) = reuse_local_cloud_m {
                    let current_manifest = vault.load_and_reconcile_manifest(account_id, app_id);
                    if cached_parsed.change_number > current_manifest.change_number
                        || !vault.manifest_path(account_id, app_id).exists()
                    {
                        *cloud_is_newer =
                            cached_parsed.change_number > current_manifest.change_number;
                    }
                    parsed_opt = Some(cached_parsed);
                } else {
                    match client.run_with_auth_retry(token_path, dl_opts, |tok| {
                        client.download_drive_file_detailed(tok, &item.id, dl_opts)
                    }) {
                        Ok(bytes) => {
                            let cloud_str = String::from_utf8_lossy(&bytes);
                            let parsed = VaultStorage::parse_app_manifest_str(&cloud_str);
                            let current_manifest =
                                vault.load_and_reconcile_manifest(account_id, app_id);
                            if parsed.change_number > current_manifest.change_number
                                || !vault.manifest_path(account_id, app_id).exists()
                            {
                                *cloud_is_newer =
                                    parsed.change_number > current_manifest.change_number;
                            }
                            let _ = vault.save_cloud_manifest(account_id, app_id, &parsed);
                            if let Ok(mut guard) = LAST_UPLOADED_MANIFEST.lock() {
                                let map = guard.get_or_insert_with(HashMap::new);
                                map.insert((account_id, app_id), sha1_digest(&bytes));
                            }
                            parsed_opt = Some(parsed);
                        }
                        Err(e) => {
                            if e.is_rate_limited() {
                                *rate_limited = true;
                            }
                            *all_files_ok = false;
                            if let Some(lp) = log_path {
                                crate::log_msg(
                                    lp,
                                    &format!(
                                        "[Google Drive] ERRO ao baixar manifest.tsv no pull de app={}: {}",
                                        app_id,
                                        e.diagnostic()
                                    ),
                                );
                            }
                            if *rate_limited {
                                return 0;
                            }
                        }
                    }
                }
            }
        }

        if let Some(parsed) = parsed_opt {
            let (all_up_to_date, missing_files, needed_dirs) =
                compute_needed_pull_dirs_and_ensure_local_mirrors(
                    vault,
                    account_id,
                    app_id,
                    &parsed,
                    *cloud_is_newer,
                );
            if all_up_to_date {
                // Short-circuit: 0 subfolder listings, 0 save downloads! Process stats.json only if in root items.
                for item in &items {
                    if item.mime_type != "application/vnd.google-apps.folder"
                        && item.name.eq_ignore_ascii_case("stats.json")
                    {
                        synced_count += pull_stats_item_if_needed(
                            client,
                            token_path,
                            item,
                            account_id,
                            app_id,
                            vault,
                            *cloud_is_newer,
                            dl_opts,
                            rate_limited,
                            log_path,
                        );
                    }
                }
                return synced_count;
            }
            owned_needed_dirs = Some(needed_dirs);
            owned_needed_files = Some(missing_files);
            owned_cloud_manifest = Some(parsed);
        }
    }

    let active_cloud_manifest = owned_cloud_manifest.as_ref().or(cloud_manifest_ref);
    let active_needed_dirs = owned_needed_dirs.as_ref().or(needed_dirs_ref);
    let active_needed_files = owned_needed_files.as_ref().or(needed_files_ref);

    for item in items {
        if *rate_limited || gdrive_rate_limit::is_rate_limited_now() {
            *rate_limited = true;
            *all_files_ok = false;
            break;
        }

        if item.mime_type == "application/vnd.google-apps.folder" {
            // Ignora pastas na nuvem cujo nome seja um token de raiz (ex: %WinMyDocuments%)
            if item.name.starts_with('%') && item.name.ends_with('%') {
                continue;
            }
            let next_prefix = if rel_prefix.is_empty() {
                item.name.clone()
            } else {
                format!("{}/{}", rel_prefix, item.name)
            };
            // Delta seletivo: se temos manifest.tsv, só descemos nas subpastas com arquivos faltantes/alterados!
            if let Some(needed) = active_needed_dirs {
                if !needed.contains(&next_prefix) {
                    continue;
                }
            }
            synced_count += pull_drive_folder_recursive(
                client,
                token_path,
                &item.id,
                &next_prefix,
                account_id,
                app_id,
                vault,
                active_cloud_manifest,
                active_needed_dirs,
                active_needed_files,
                cloud_is_newer,
                all_files_ok,
                rate_limited,
                log_path,
            );
        } else {
            let raw_rel_file = if rel_prefix.is_empty() {
                item.name.clone()
            } else {
                format!("{}/{}", rel_prefix, item.name)
            };
            let (_, clean_file) = cr_proto::cloud_messages::split_root_token(&raw_rel_file);
            let rel_file = if !clean_file.is_empty() {
                clean_file
            } else {
                raw_rel_file
            };

            if rel_file.eq_ignore_ascii_case("manifest.tsv") {
                continue;
            }

            if rel_file.eq_ignore_ascii_case("stats.json") {
                synced_count += pull_stats_item_if_needed(
                    client,
                    token_path,
                    &item,
                    account_id,
                    app_id,
                    vault,
                    *cloud_is_newer,
                    dl_opts,
                    rate_limited,
                    log_path,
                );
                continue;
            }

            if let Some(needed_files) = active_needed_files {
                if !needed_files.contains(&rel_file) {
                    continue;
                }
            }

            // Apenas arquivos sem root_token (root=0) pertencem a Steam\userdata\<acct>\<app>\remote.
            let file_root_tok = vault.effective_root_token_for_file(account_id, app_id, &rel_file);
            let uses_userdata_remote = file_root_tok.is_empty();

            let vault_file_path = vault.resolve_file_disk_path(account_id, app_id, &rel_file);
            let user_dest_path = if uses_userdata_remote {
                vault.steam_path.as_ref().map(|sp| {
                    sp.join("userdata")
                        .join(account_id.to_string())
                        .join(app_id.to_string())
                        .join("remote")
                        .join(&rel_file)
                })
            } else {
                None
            };

            let vault_matches = vault_file_path
                .as_ref()
                .map(|p| file_matches_remote(p, item.size, item.md5_checksum.as_deref()))
                .unwrap_or(false);

            let user_dest_matches = user_dest_path
                .as_ref()
                .map(|p| file_matches_remote(p, item.size, item.md5_checksum.as_deref()))
                .unwrap_or(false);

            if vault_matches {
                if let Some(ref user_dest) = user_dest_path {
                    if !user_dest.exists() {
                        if let Some(ref vf) = vault_file_path {
                            if let Some(p) = user_dest.parent() {
                                let _ = fs::create_dir_all(p);
                            }
                            if fs::copy(vf, user_dest).is_ok() {
                                synced_count += 1;
                                if let Some(lp) = log_path {
                                    crate::log_msg(
                                        lp,
                                        &format!(
                                            "[Google Drive] userdata restaurado a partir do Vault: app={} file='{}'",
                                            app_id, rel_file
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
                continue;
            }

            if user_dest_matches {
                if let Some(ref user_dest) = user_dest_path {
                    if let Some(ref vf) = vault_file_path {
                        if let Some(p) = vf.parent() {
                            let _ = fs::create_dir_all(p);
                        }
                        if fs::copy(user_dest, vf).is_ok() {
                            synced_count += 1;
                            if let Some(lp) = log_path {
                                crate::log_msg(
                                    lp,
                                    &format!(
                                        "[Google Drive] Vault semeado a partir de userdata: app={} file='{}'",
                                        app_id, rel_file
                                    ),
                                );
                            }
                        }
                    }
                }
                continue;
            }

            let local_exists_in_vault = vault_file_path
                .as_ref()
                .map(|p| p.exists())
                .unwrap_or(false);
            if local_exists_in_vault && !*cloud_is_newer {
                continue;
            }

            match client.run_with_auth_retry(token_path, dl_opts, |tok| {
                client.download_drive_file_detailed(tok, &item.id, dl_opts)
            }) {
                Ok(bytes) => {
                    if let Some(cm) = active_cloud_manifest {
                        if let Some(exp_rec) = cm.files.get(&rel_file) {
                            if sha1_digest(&bytes) != exp_rec.sha1 {
                                *all_files_ok = false;
                                if let Some(lp) = log_path {
                                    crate::log_msg(
                                        lp,
                                        &format!(
                                            "[Google Drive] SHA-1 divergente no pre-warm de app={} file='{}'; arquivo ignorado.",
                                            app_id, rel_file
                                        ),
                                    );
                                }
                                continue;
                            }
                        }
                    }

                    if vault
                        .write_save_file(account_id, app_id, &rel_file, &bytes)
                        .is_ok()
                    {
                        synced_count += 1;
                        if let Some(ref user_dest) = user_dest_path {
                            if !user_dest.exists() || *cloud_is_newer {
                                if let Some(p) = user_dest.parent() {
                                    let _ = fs::create_dir_all(p);
                                }
                                let _ = fs::write(user_dest, &bytes);
                            }
                        }
                        if let Some(lp) = log_path {
                            crate::log_msg(
                                lp,
                                &format!(
                                    "[Google Drive] Download concluido: app={} file='{}' ({}B)",
                                    app_id,
                                    rel_file,
                                    bytes.len()
                                ),
                            );
                        }
                    } else {
                        *all_files_ok = false;
                    }
                }
                Err(e) => {
                    if e.is_rate_limited() {
                        *rate_limited = true;
                    }
                    *all_files_ok = false;
                    if let Some(lp) = log_path {
                        crate::log_msg(
                            lp,
                            &format!(
                                "[Google Drive] ERRO ao baixar app={} file='{}': {}",
                                app_id,
                                rel_file,
                                e.diagnostic()
                            ),
                        );
                    }
                    if *rate_limited {
                        break;
                    }
                }
            }
        }
    }

    synced_count
}

pub fn pull_app_from_gdrive(
    steam_dir: &Path,
    account_id: u32,
    app_id: u32,
    vault: &VaultStorage,
    log_path: Option<&PathBuf>,
) -> bool {
    let client = DriveClient::with_source("daemon");
    pull_app_from_gdrive_with_client(&client, steam_dir, account_id, app_id, vault, log_path)
}

pub(crate) fn pull_app_from_gdrive_with_client(
    client: &DriveClient,
    steam_dir: &Path,
    account_id: u32,
    app_id: u32,
    vault: &VaultStorage,
    log_path: Option<&PathBuf>,
) -> bool {
    if is_invalid_sync_target(account_id, app_id) {
        return false;
    }

    if has_active_upload_for_app(account_id, app_id) {
        return false;
    }

    if gdrive_rate_limit::is_rate_limited_now() {
        return false;
    }

    let Some(_xproc_lease) = gdrive_rate_limit::try_acquire_cross_process_transfer_lease(
        account_id,
        app_id,
        "pull",
        "daemon",
    ) else {
        return false;
    };

    if vault.pending_manifest_path(account_id, app_id).is_file() {
        let _ = flush_pending_manifest_for_app_with_client(
            client,
            steam_dir,
            account_id,
            app_id,
            vault,
            DriveRequestOptions::background(20_000),
            log_path,
        );
    }

    let key = (account_id, app_id);
    {
        let mut guard = match ACTIVE_PULLS.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        let set = guard.get_or_insert_with(HashSet::new);
        if !set.insert(key) {
            return false;
        }
    }

    struct PullGuard((u32, u32));
    impl Drop for PullGuard {
        fn drop(&mut self) {
            if let Ok(mut guard) = ACTIVE_PULLS.lock() {
                if let Some(ref mut set) = *guard {
                    set.remove(&self.0);
                }
            }
        }
    }
    let _guard = PullGuard(key);

    let Some(token_path) = resolve_token_path(steam_dir) else {
        return false;
    };
    let opts = DriveRequestOptions::background(20_000);

    let root_id = match client.run_with_auth_retry(&token_path, opts, |tok| {
        client.find_drive_folder_detailed(tok, "ChronoKeep", None, opts)
    }) {
        Ok(Some(id)) => id,
        Ok(None) => return false,
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive] ERRO ao consultar pasta ChronoKeep no pull (app={}): {}",
                        app_id,
                        e.diagnostic()
                    ),
                );
            }
            return false;
        }
    };
    let acct_str = account_id.to_string();
    let acct_id = match client.run_with_auth_retry(&token_path, opts, |tok| {
        client.find_drive_folder_detailed(tok, &acct_str, Some(&root_id), opts)
    }) {
        Ok(Some(id)) => id,
        Ok(None) => return false,
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive] ERRO ao consultar pasta da conta {} no pull (app={}): {}",
                        account_id,
                        app_id,
                        e.diagnostic()
                    ),
                );
            }
            return false;
        }
    };
    let app_str = app_id.to_string();
    let app_folder_id = match client.run_with_auth_retry(&token_path, opts, |tok| {
        client.find_drive_folder_detailed(tok, &app_str, Some(&acct_id), opts)
    }) {
        Ok(Some(id)) => id,
        Ok(None) => return false,
        Err(e) => {
            if let Some(lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive] ERRO ao consultar pasta do app {} no pull: {}",
                        app_id,
                        e.diagnostic()
                    ),
                );
            }
            return false;
        }
    };

    if let Some(lp) = log_path {
        crate::log_msg(
            lp,
            &format!(
                "[Google Drive] Sincronizando saves da nuvem para o Vault local (app={})",
                app_id
            ),
        );
    }

    let mut cloud_is_newer = false;
    let mut all_files_ok = true;
    let mut rate_limited = false;
    let count = pull_drive_folder_recursive(
        client,
        &token_path,
        &app_folder_id,
        "",
        account_id,
        app_id,
        vault,
        None,
        None,
        None,
        &mut cloud_is_newer,
        &mut all_files_ok,
        &mut rate_limited,
        log_path,
    );

    // Promove cloud_manifest.tsv para manifest.tsv somente quando todos os saves estiverem íntegros no Vault
    if !vault.try_promote_cloud_manifest_if_complete(account_id, app_id) && all_files_ok {
        let manifest = vault.load_and_reconcile_manifest(account_id, app_id);
        let _ = vault.save_manifest(account_id, app_id, &manifest);
    }

    if all_files_ok {
        if let Some(ref sp) = vault.steam_path {
            if let Some(vault_stats) = vault.load_stats(account_id, app_id) {
                let _ =
                    cr_common::stats::restore_local_game_stats(sp, account_id, app_id, &vault_stats);
            }
        }
        if let Ok(mut guard) = LAST_PULLED_AT.lock() {
            let map = guard.get_or_insert_with(HashMap::new);
            map.insert((account_id, app_id), Instant::now());
        }
    }

    if let Some(lp) = log_path {
        crate::log_msg(
            lp,
            &format!(
                "[Google Drive] Sincronizacao concluida: {} arquivos novos/atualizados para app={} (completo={})",
                count, app_id, all_files_ok
            ),
        );
    }

    all_files_ok
}

pub fn start_background_pull_all(
    steam_dir: PathBuf,
    account_id: u32,
    apps: Vec<u32>,
    vault: VaultStorage,
    log_path: Option<PathBuf>,
) {
    if account_id == 0 {
        return;
    }

    let managed_set: HashSet<u32> = apps
        .into_iter()
        .filter(|&id| !is_system_app_id_local(id))
        .collect();
    if managed_set.is_empty() {
        return;
    }

    let has_pending_apps = {
        if let Ok(guard) = LAST_PULLED_AT.lock() {
            if let Some(ref map) = *guard {
                managed_set.iter().any(|&app_id| {
                    map.get(&(account_id, app_id))
                        .map(|t| t.elapsed() >= PULL_COOLDOWN)
                        .unwrap_or(true)
                })
            } else {
                true
            }
        } else {
            true
        }
    };
    if !has_pending_apps {
        return;
    }

    if PULL_ALL_ACTIVE.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        struct PullAllGuard;
        impl Drop for PullAllGuard {
            fn drop(&mut self) {
                PULL_ALL_ACTIVE.store(false, Ordering::SeqCst);
            }
        }
        let _all_guard = PullAllGuard;
        let Some(token_path) = resolve_token_path(&steam_dir) else {
            return;
        };

        if gdrive_rate_limit::is_rate_limited_now() || SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
            return;
        }

        let client = DriveClient::with_source("daemon");
        let opts = DriveRequestOptions::background(25_000);

        let root_id = match client.run_with_auth_retry(&token_path, opts, |tok| {
            client.find_drive_folder_detailed(tok, "ChronoKeep", None, opts)
        }) {
            Ok(Some(id)) => id,
            Ok(None) => return,
            Err(e) => {
                if let Some(ref lp) = log_path {
                    crate::log_msg(
                        lp,
                        &format!(
                            "[Google Drive] ERRO no pull em background ao buscar ChronoKeep: {}",
                            e.diagnostic()
                        ),
                    );
                }
                return;
            }
        };

        let acct_str = account_id.to_string();
        let acct_id = match client.run_with_auth_retry(&token_path, opts, |tok| {
            client.find_drive_folder_detailed(tok, &acct_str, Some(&root_id), opts)
        }) {
            Ok(Some(id)) => id,
            Ok(None) => return,
            Err(e) => {
                if let Some(ref lp) = log_path {
                    crate::log_msg(
                        lp,
                        &format!(
                            "[Google Drive] ERRO no pull em background ao buscar conta {}: {}",
                            account_id,
                            e.diagnostic()
                        ),
                    );
                }
                return;
            }
        };

        if let Some(ref lp) = log_path {
            crate::log_msg(
                lp,
                &format!(
                    "[Google Drive] Descobrindo jogos gerenciados com saves no Drive para account_id={}",
                    account_id
                ),
            );
        }

        let app_folders = match client.run_with_auth_retry(&token_path, opts, |tok| {
            client.list_drive_folders_detailed(tok, &acct_id, opts)
        }) {
            Ok(f) => f,
            Err(e) => {
                if let Some(ref lp) = log_path {
                    crate::log_msg(
                        lp,
                        &format!(
                            "[Google Drive] ERRO ao listar apps da conta {} no pull em background: {}",
                            account_id,
                            e.diagnostic()
                        ),
                    );
                }
                return;
            }
        };
        let now = Instant::now();

        for item in app_folders {
            if SHUTDOWN_REQUESTED.load(Ordering::Acquire)
                || gdrive_rate_limit::is_rate_limited_now()
            {
                break;
            }
            if item.mime_type != "application/vnd.google-apps.folder" {
                continue;
            }
            let Ok(app_id) = item.name.parse::<u32>() else {
                continue;
            };
            if is_system_app_id_local(app_id)
                || !managed_set.contains(&app_id)
                || has_active_upload_for_app(account_id, app_id)
                || gdrive_rate_limit::is_cross_process_transfer_active(
                    account_id,
                    app_id,
                    Some("daemon"),
                )
            {
                continue;
            }

            let recently_pulled = {
                if let Ok(guard) = LAST_PULLED_AT.lock() {
                    guard
                        .as_ref()
                        .and_then(|m| m.get(&(account_id, app_id)))
                        .map(|t| t.elapsed() < PULL_COOLDOWN)
                        .unwrap_or(false)
                } else {
                    false
                }
            };
            if recently_pulled {
                continue;
            }

            let Some(_xproc_lease) = gdrive_rate_limit::try_acquire_cross_process_transfer_lease(
                account_id,
                app_id,
                "pull",
                "daemon",
            ) else {
                continue;
            };

            let key = (account_id, app_id);
            let acquired = {
                if let Ok(mut guard) = ACTIVE_PULLS.lock() {
                    guard.get_or_insert_with(HashSet::new).insert(key)
                } else {
                    false
                }
            };
            if !acquired {
                continue;
            }

            struct ScopedAppPullGuard((u32, u32));
            impl Drop for ScopedAppPullGuard {
                fn drop(&mut self) {
                    if let Ok(mut guard) = ACTIVE_PULLS.lock() {
                        if let Some(ref mut set) = *guard {
                            set.remove(&self.0);
                        }
                    }
                }
            }
            let _app_guard = ScopedAppPullGuard(key);

            if let Some(ref lp) = log_path {
                crate::log_msg(
                    lp,
                    &format!(
                        "[Google Drive] Sincronizando saves da nuvem para app={}",
                        app_id
                    ),
                );
            }

            let mut cloud_is_newer = false;
            let mut all_files_ok = true;
            let mut rate_limited = false;
            let count = pull_drive_folder_recursive(
                &client,
                &token_path,
                &item.id,
                "",
                account_id,
                app_id,
                &vault,
                None,
                None,
                None,
                &mut cloud_is_newer,
                &mut all_files_ok,
                &mut rate_limited,
                log_path.as_ref(),
            );

            if rate_limited {
                break;
            }

            if !vault.try_promote_cloud_manifest_if_complete(account_id, app_id) && all_files_ok {
                let manifest = vault.load_and_reconcile_manifest(account_id, app_id);
                let _ = vault.save_manifest(account_id, app_id, &manifest);
            }

            if all_files_ok {
                if let Ok(mut guard) = LAST_PULLED_AT.lock() {
                    guard
                        .get_or_insert_with(HashMap::new)
                        .insert((account_id, app_id), Instant::now());
                }
            }

            if count > 0 {
                if let Some(ref lp) = log_path {
                    crate::log_msg(
                        lp,
                        &format!(
                            "[Google Drive] Sincronizacao concluida: {} arquivos novos/atualizados para app={}",
                            count, app_id
                        ),
                    );
                }
            }
        }

        if let Ok(mut guard) = LAST_PULLED_AT.lock() {
            let map = guard.get_or_insert_with(HashMap::new);
            for &app_id in &managed_set {
                map.entry((account_id, app_id)).or_insert(now);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use cr_common::http::{extract_json_str, url_decode, HttpResponse, HttpTransport, HttpTransportError};
    use cr_proto::md5::md5_hex;
    use std::sync::atomic::AtomicUsize;

    static MOCK_INSTANCE_COUNTER: AtomicUsize = AtomicUsize::new(1);

    #[derive(Clone)]
    struct MockEntry {
        id: String,
        parent: String,
        name: String,
        is_folder: bool,
        content: Vec<u8>,
    }

    #[derive(Default)]
    struct MockDriveState {
        instance_id: usize,
        next_id: usize,
        entries: HashMap<String, MockEntry>,
        folder_create_counts: HashMap<(String, String), usize>,
        folder_listings: usize,
        file_listings: usize,
        individual_file_searches: usize,
        downloads: usize,
        http_calls: usize,
        oauth_calls: usize,
        fail_manifest_upload_503: bool,
        offline: bool,
        slow_delay_ms: u64,
        // Mid-batch 401 simulation
        active_token: String,
        expire_token_after_uploads: Option<usize>,
        uploads_completed: usize,
        // Rate-limit & telemetry fields for S-10..S-14
        rate_limit_after_uploads: Option<usize>,
        uploaded_file_names: Vec<String>,
        listed_folder_ids: Vec<String>,
    }

    struct MockDriveTransport {
        state: Mutex<MockDriveState>,
    }

    impl MockDriveTransport {
        fn new() -> Self {
            let instance_id = MOCK_INSTANCE_COUNTER.fetch_add(1, Ordering::SeqCst);
            Self {
                state: Mutex::new(MockDriveState {
                    instance_id,
                    next_id: 1,
                    active_token: "tok_v1".to_string(),
                    ..Default::default()
                }),
            }
        }

        fn add_folder(&self, parent: &str, name: &str) -> String {
            let mut st = self.state.lock().unwrap();
            let id = format!("fld_{}_{}", st.instance_id, st.next_id);
            st.next_id += 1;
            st.entries.insert(
                id.clone(),
                MockEntry {
                    id: id.clone(),
                    parent: parent.to_string(),
                    name: name.to_string(),
                    is_folder: true,
                    content: Vec::new(),
                },
            );
            id
        }

        fn add_file(&self, parent: &str, name: &str, content: &[u8]) -> String {
            let mut st = self.state.lock().unwrap();
            let id = format!("fil_{}_{}", st.instance_id, st.next_id);
            st.next_id += 1;
            st.entries.insert(
                id.clone(),
                MockEntry {
                    id: id.clone(),
                    parent: parent.to_string(),
                    name: name.to_string(),
                    is_folder: false,
                    content: content.to_vec(),
                },
            );
            id
        }

        fn get_file_by_name(&self, parent: &str, name: &str) -> Option<Vec<u8>> {
            let st = self.state.lock().unwrap();
            st.entries
                .values()
                .find(|e| !e.is_folder && e.parent == parent && e.name == name)
                .map(|e| e.content.clone())
        }
    }

    fn parse_query_param(path: &str, key: &str) -> Option<String> {
        let query = path.split_once('?')?.1;
        for part in query.split('&') {
            if let Some((k, v)) = part.split_once('=') {
                if k == key {
                    return Some(url_decode(v));
                }
            }
        }
        None
    }

    fn extract_quoted_value(q: &str, prefix: &str) -> Option<String> {
        let idx = q.find(prefix)?;
        let rest = &q[idx + prefix.len()..];
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(esc) = chars.next() {
                    out.push(esc);
                }
            } else if c == '\'' {
                return Some(out);
            } else {
                out.push(c);
            }
        }
        None
    }

    fn extract_parent_in_query(q: &str) -> Option<String> {
        let idx = q.find("' in parents")?;
        let before = &q[..idx];
        let start = before.rfind('\'')?;
        Some(before[start + 1..].to_string())
    }

    fn parse_multipart_upload(body: &[u8]) -> (String, Option<String>, Vec<u8>) {
        let marker = b"\r\n\r\n";
        let pos1 = body
            .windows(4)
            .position(|w| w == marker)
            .unwrap_or(0);
        let after1 = &body[pos1 + 4..];
        let sep = b"\r\n--chronokeep_multipart_boundary_99182";
        let meta_end = after1
            .windows(sep.len())
            .position(|w| w == sep)
            .unwrap_or(after1.len());
        let meta_str = String::from_utf8_lossy(&after1[..meta_end]).into_owned();
        let name = extract_json_str(&meta_str, "name").unwrap_or_default();
        let parent = meta_str
            .find("\"parents\":[\"")
            .and_then(|i| {
                let r = &meta_str[i + 12..];
                r.find('"').map(|e| r[..e].to_string())
            });

        let rest_part = &after1[meta_end + sep.len()..];
        let pos2 = rest_part
            .windows(4)
            .position(|w| w == marker)
            .map(|p| p + 4)
            .unwrap_or(rest_part.len());
        let data_slice = &rest_part[pos2..];
        let data_end = data_slice
            .windows(sep.len())
            .position(|w| w == sep)
            .unwrap_or(data_slice.len());
        (name, parent, data_slice[..data_end].to_vec())
    }

    fn format_entry_json(e: &MockEntry) -> String {
        if e.is_folder {
            format!(
                r#"{{"id":"{}","name":"{}","mimeType":"application/vnd.google-apps.folder"}}"#,
                e.id, e.name
            )
        } else {
            format!(
                r#"{{"id":"{}","name":"{}","mimeType":"application/octet-stream","size":"{}","md5Checksum":"{}"}}"#,
                e.id,
                e.name,
                e.content.len(),
                md5_hex(&e.content)
            )
        }
    }

    impl HttpTransport for MockDriveTransport {
        fn send(
            &self,
            method: &str,
            host: &str,
            path: &str,
            headers: &[String],
            body: &[u8],
            _timeout_ms: u32,
        ) -> Result<HttpResponse, HttpTransportError> {
            let delay = {
                let mut st = self.state.lock().unwrap();
                st.http_calls += 1;
                if st.offline {
                    return Err(HttpTransportError {
                        stage: "connect",
                        code: 12007,
                    });
                }
                st.slow_delay_ms
            };
            if delay > 0 {
                std::thread::sleep(Duration::from_millis(delay));
            }

            if host == "oauth2.googleapis.com" {
                let mut st = self.state.lock().unwrap();
                st.oauth_calls += 1;
                if st.oauth_calls == 1 {
                    st.active_token = "tok_v1".to_string();
                } else {
                    st.active_token = format!("tok_v{}", st.oauth_calls);
                }
                let tok = st.active_token.clone();
                return Ok(HttpResponse {
                    status: 200,
                    location: None,
                    retry_after_secs: None,
                    body: format!(r#"{{"access_token":"{}"}}"#, tok).into_bytes(),
                });
            }

            // Auth check
            let auth_tok = headers
                .iter()
                .find_map(|h| h.strip_prefix("Authorization: Bearer "))
                .unwrap_or("");
            {
                let st = self.state.lock().unwrap();
                if auth_tok != st.active_token {
                    return Ok(HttpResponse {
                        status: 401,
                        location: None,
                        retry_after_secs: None,
                        body: br#"{"error":{"code":401,"errors":[{"reason":"authError"}]}}"#
                            .to_vec(),
                    });
                }
            }

            if method == "GET" && path.starts_with("/drive/v3/files?") {
                let q = parse_query_param(path, "q").unwrap_or_default();
                let parent = extract_parent_in_query(&q).unwrap_or_else(|| "root".to_string());
                let name_filter = extract_quoted_value(&q, "name='");
                let only_folders = q.contains("mimeType='application/vnd.google-apps.folder'");
                let only_files = q.contains("mimeType!='application/vnd.google-apps.folder'");

                let mut st = self.state.lock().unwrap();
                if name_filter.is_none() && only_folders {
                    st.folder_listings += 1;
                    st.listed_folder_ids.push(parent.clone());
                } else if name_filter.is_none() {
                    st.file_listings += 1;
                    st.listed_folder_ids.push(parent.clone());
                } else if only_files {
                    st.individual_file_searches += 1;
                }

                let mut matches: Vec<String> = st
                    .entries
                    .values()
                    .filter(|e| {
                        e.parent == parent
                            && (!only_folders || e.is_folder)
                            && (!only_files || !e.is_folder)
                            && name_filter
                                .as_ref()
                                .map(|n| e.name == *n)
                                .unwrap_or(true)
                    })
                    .map(format_entry_json)
                    .collect();
                matches.sort();
                let json = format!(r#"{{"files":[{}]}}"#, matches.join(","));
                return Ok(HttpResponse {
                    status: 200,
                    location: None,
                    retry_after_secs: None,
                    body: json.into_bytes(),
                });
            }

            if method == "GET" && path.starts_with("/drive/v3/files/") && path.contains("alt=media")
            {
                let rest = path.strip_prefix("/drive/v3/files/").unwrap();
                let file_id = rest.split('?').next().unwrap_or("");
                let mut st = self.state.lock().unwrap();
                st.downloads += 1;
                if let Some(entry) = st.entries.get(file_id) {
                    return Ok(HttpResponse {
                        status: 200,
                        location: None,
                        retry_after_secs: None,
                        body: entry.content.clone(),
                    });
                }
                return Ok(HttpResponse {
                    status: 404,
                    location: None,
                    retry_after_secs: None,
                    body: br#"{"error":{"code":404,"errors":[{"reason":"notFound"}]}}"#.to_vec(),
                });
            }

            if method == "POST" && path.starts_with("/drive/v3/files?fields=id") {
                let s = String::from_utf8_lossy(body);
                let name = extract_json_str(&s, "name").unwrap_or_default();
                let parent = s
                    .find("\"parents\":[\"")
                    .and_then(|i| {
                        let r = &s[i + 12..];
                        r.find('"').map(|e| r[..e].to_string())
                    })
                    .unwrap_or_else(|| "root".to_string());
                let mut st = self.state.lock().unwrap();
                *st.folder_create_counts
                    .entry((parent.clone(), name.clone()))
                    .or_insert(0) += 1;
                let id = format!("fld_{}_{}", st.instance_id, st.next_id);
                st.next_id += 1;
                st.entries.insert(
                    id.clone(),
                    MockEntry {
                        id: id.clone(),
                        parent,
                        name,
                        is_folder: true,
                        content: Vec::new(),
                    },
                );
                return Ok(HttpResponse {
                    status: 200,
                    location: None,
                    retry_after_secs: None,
                    body: format!(r#"{{"id":"{}"}}"#, id).into_bytes(),
                });
            }

            if (method == "POST" || method == "PATCH")
                && path.starts_with("/upload/drive/v3/files")
            {
                let (name, parent_opt, payload) = parse_multipart_upload(body);
                let mut st = self.state.lock().unwrap();
                if let Some(rl_after) = st.rate_limit_after_uploads {
                    if st.uploads_completed >= rl_after {
                        return Ok(HttpResponse {
                            status: 403,
                            location: None,
                            retry_after_secs: None,
                            body: br#"{"error":{"code":403,"errors":[{"reason":"rateLimitExceeded"}]}}"#
                                .to_vec(),
                        });
                    }
                }
                if name == "manifest.tsv" && st.fail_manifest_upload_503 {
                    return Ok(HttpResponse {
                        status: 503,
                        location: None,
                        retry_after_secs: None,
                        body: br#"{"error":{"code":503,"errors":[{"reason":"backendError"}]}}"#
                            .to_vec(),
                    });
                }

                // Trigger mid-batch token expiration if configured
                if let Some(threshold) = st.expire_token_after_uploads {
                    if st.uploads_completed >= threshold && st.active_token == "tok_v1" {
                        st.active_token = "tok_expired_server_side".to_string();
                        return Ok(HttpResponse {
                            status: 401,
                            location: None,
                            retry_after_secs: None,
                            body: br#"{"error":{"code":401,"errors":[{"reason":"authError"}]}}"#
                                .to_vec(),
                        });
                    }
                }

                let uploaded_name = name.clone();
                let file_id = if method == "PATCH" {
                    let rest = path.strip_prefix("/upload/drive/v3/files/").unwrap();
                    let fid = rest.split('?').next().unwrap_or("").to_string();
                    if let Some(existing) = st.entries.get_mut(&fid) {
                        existing.content = payload.clone();
                        fid
                    } else {
                        return Ok(HttpResponse {
                            status: 404,
                            location: None,
                            retry_after_secs: None,
                            body: br#"{"error":{"code":404,"errors":[{"reason":"notFound"}]}}"#
                                .to_vec(),
                        });
                    }
                } else {
                    let parent = parent_opt.unwrap_or_else(|| "root".to_string());
                    let id = format!("fil_{}_{}", st.instance_id, st.next_id);
                    st.next_id += 1;
                    st.entries.insert(
                        id.clone(),
                        MockEntry {
                            id: id.clone(),
                            parent,
                            name,
                            is_folder: false,
                            content: payload.clone(),
                        },
                    );
                    id
                };
                st.uploads_completed += 1;
                st.uploaded_file_names.push(uploaded_name);
                let md5 = md5_hex(&payload);
                return Ok(HttpResponse {
                    status: 200,
                    location: None,
                    retry_after_secs: None,
                    body: format!(
                        r#"{{"id":"{}","size":"{}","md5Checksum":"{}"}}"#,
                        file_id,
                        payload.len(),
                        md5
                    )
                    .into_bytes(),
                });
            }

            Ok(HttpResponse {
                status: 404,
                location: None,
                retry_after_secs: None,
                body: br#"{"error":{"code":404,"errors":[{"reason":"notFound"}]}}"#.to_vec(),
            })
        }
    }

    fn setup_test_env(tag: &str) -> (PathBuf, PathBuf, VaultStorage, PathBuf) {
        SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
        cr_common::gdrive::clear_folder_cache();
        cr_common::gdrive::clear_token_cache();
        gdrive_rate_limit::set_shared_state_path_override(Some(
            std::env::temp_dir().join(format!(
                "ck_svc_rl_{}_{}.json",
                tag,
                std::process::id()
            )),
        ));
        gdrive_rate_limit::reset_rate_limit_state_for_tests();
        record_cloud_probe_result(true);
        let base = std::env::temp_dir().join(format!(
            "ck_gdrive_svc_{}_{}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let steam_dir = base.join("steam");
        let vault_dir = base.join("vault");
        let log_path = base.join("daemon.log");
        fs::create_dir_all(&steam_dir).unwrap();
        fs::write(
            steam_dir.join("chronokeep_gdrive.json"),
            r#"{"refresh_token":"mock_refresh"}"#,
        )
        .unwrap();
        let vault = VaultStorage::new(vault_dir, Some(steam_dir.clone()));
        (base, steam_dir, vault, log_path)
    }

    #[test]
    fn test_probe_partially_populated_folder_without_manifest_does_not_recurse() {
        let _lock = gdrive_rate_limit::RATE_LIMIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (base, steam_dir, vault, log_path) = setup_test_env("probe_partial_s1");
        let acct = 510001u32;
        let app = 610001u32;

        let mock = Arc::new(MockDriveTransport::new());
        let root_id = mock.add_folder("root", "ChronoKeep");
        let acct_id = mock.add_folder(&root_id, &acct.to_string());
        let app_id_fld = mock.add_folder(&acct_id, &app.to_string());
        // Partially populated folder: 5 subfolders + files, NO manifest.tsv!
        for i in 0..5 {
            let sub = mock.add_folder(&app_id_fld, &format!("sub_{}", i));
            mock.add_file(&sub, &format!("save_{}.sav", i), b"PARTIAL_DATA");
        }

        let client = DriveClient::with_transport_and_sleeper(mock.clone(), Arc::new(|_| {}));
        let token_path = steam_dir.join("chronokeep_gdrive.json");

        let res = fetch_cloud_manifest_worker_with_client(
            &client,
            &token_path,
            acct,
            app,
            &vault,
            Some(&log_path),
            4_000,
        );

        assert!(
            matches!(res, CloudManifestFetch::NoCloudData),
            "must return NoCloudData when manifest.tsv is absent, got {:?}",
            res
        );
        let st = mock.state.lock().unwrap();
        assert_eq!(st.downloads, 0, "must perform ZERO file downloads");
        assert_eq!(st.file_listings, 0, "must perform ZERO recursive listings");
        assert_eq!(st.folder_listings, 0, "must perform ZERO subfolder listings");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_probe_respects_active_upload_and_coalesces_retries() {
        let _lock = gdrive_rate_limit::RATE_LIMIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (base, steam_dir, vault, log_path) = setup_test_env("probe_coalesce_s2");
        let acct = 510002u32;
        let app = 610002u32;

        let mock = Arc::new(MockDriveTransport::new());
        let root_id = mock.add_folder("root", "ChronoKeep");
        let acct_id = mock.add_folder(&root_id, &acct.to_string());
        let app_id_fld = mock.add_folder(&acct_id, &app.to_string());
        mock.add_file(&app_id_fld, "manifest.tsv", b"META\t9\t100\t\n");
        let client = DriveClient::with_transport_and_sleeper(mock.clone(), Arc::new(|_| {}));

        // (a) ActiveUploadGuard blocks probe immediately with 0 HTTP calls and without opening circuit breaker
        {
            let _upload_guard = ActiveUploadGuard::acquire(acct, app);
            for _ in 0..4 {
                let res = fetch_cloud_manifest_bounded_with_client(
                    &client,
                    &steam_dir,
                    acct,
                    app,
                    &vault,
                    Some(&log_path),
                    Duration::from_secs(3),
                );
                assert!(matches!(res, CloudManifestFetch::Inconclusive));
            }
            assert_eq!(mock.state.lock().unwrap().http_calls, 0);
            assert!(
                !circuit_breaker_is_open(),
                "active upload guard must NOT open circuit breaker"
            );
        }

        // (b) Without active upload, 4 concurrent threads coalesce into 1 singleflight probe
        invalidate_serve_cache(acct, app);
        mock.state.lock().unwrap().slow_delay_ms = 50;

        let barrier = Arc::new(std::sync::Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let c = client.clone();
            let sd = steam_dir.clone();
            let v = vault.clone();
            let lp = log_path.clone();
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                fetch_cloud_manifest_bounded_with_client(
                    &c,
                    &sd,
                    acct,
                    app,
                    &v,
                    Some(&lp),
                    Duration::from_secs(5),
                )
            }));
        }

        for h in handles {
            match h.join().unwrap() {
                CloudManifestFetch::Manifest(m) => assert_eq!(m.change_number, 9),
                other => panic!("expected coalesced Manifest(CN=9), got {:?}", other),
            }
        }

        // Only 1 download of manifest.tsv across all 4 concurrent callers!
        assert_eq!(mock.state.lock().unwrap().downloads, 1);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_batch_upload_deep_6_level_folders_hundreds_of_files_no_bursts() {
        let _lock = gdrive_rate_limit::RATE_LIMIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (base, steam_dir, vault, log_path) = setup_test_env("deep_batch_s3");
        let acct = 510003u32;
        let app = 610003u32;

        let mock = Arc::new(MockDriveTransport::new());
        let client = DriveClient::with_transport_and_sleeper(mock.clone(), Arc::new(|_| {}));

        // 120 files across 6 levels of nested subfolders (2 branches x 60 files)
        let mut committed_files = Vec::with_capacity(120);
        for i in 0..60 {
            let rel = format!("l1/l2/l3/l4/l5/l6/slot_{:03}.sav", i);
            let data = format!("SAVE_A_{}", i).into_bytes();
            vault.write_save_file(acct, app, &rel, &data).unwrap();
            committed_files.push((rel, data));
        }
        for i in 0..60 {
            let rel = format!("l1/l2/alt/d4/d5/d6/slot_{:03}.sav", i);
            let data = format!("SAVE_B_{}", i).into_bytes();
            vault.write_save_file(acct, app, &rel, &data).unwrap();
            committed_files.push((rel, data));
        }

        let outcome = run_batch_upload_locked_with_client(
            &client,
            &steam_dir,
            acct,
            app,
            0,
            1,
            19482711,
            committed_files,
            Vec::new(),
            &vault,
            Some(&log_path),
            false,
        );

        let final_m = match outcome {
            BatchUploadOutcome::Succeeded(m) => m,
            other => panic!("expected Succeeded, got {:?}", other),
        };
        assert_eq!(final_m.change_number, 1);
        assert_eq!(final_m.files.len(), 120);

        let st = mock.state.lock().unwrap();
        // Every folder created EXACTLY once (zero duplicate folder creations!)
        for ((parent, name), &count) in &st.folder_create_counts {
            assert_eq!(
                count, 1,
                "folder ({}, {}) created {} times (duplicate burst!)",
                parent, name, count
            );
        }
        // Leaf pre-listing eliminated per-file individual searches (only manifest.tsv does a lookup!)
        assert!(
            st.individual_file_searches <= 2,
            "leaf pre-listing should avoid 120 individual GET searches, got {}",
            st.individual_file_searches
        );
        // 120 save files + 1 manifest.tsv uploaded
        assert_eq!(st.uploads_completed, 121);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_batch_upload_manifest_failure_queues_pending_and_recovers_with_diagnostics() {
        let _lock = gdrive_rate_limit::RATE_LIMIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (base, steam_dir, vault, log_path) = setup_test_env("pending_recover_s4");
        let acct = 510004u32;
        let app = 610004u32;

        let mock = Arc::new(MockDriveTransport::new());
        mock.state.lock().unwrap().fail_manifest_upload_503 = true;
        let client = DriveClient::with_transport_and_sleeper(mock.clone(), Arc::new(|_| {}));

        vault
            .write_save_file(acct, app, "save01.sav", b"GOOD_SAVE_DATA")
            .unwrap();

        let outcome = run_batch_upload_locked_with_client(
            &client,
            &steam_dir,
            acct,
            app,
            2,
            3,
            1000,
            vec![("save01.sav".to_string(), b"GOOD_SAVE_DATA".to_vec())],
            Vec::new(),
            &vault,
            Some(&log_path),
            false,
        );

        match outcome {
            BatchUploadOutcome::PendingManifest(m) => assert_eq!(m.change_number, 3),
            other => panic!("expected PendingManifest, got {:?}", other),
        }

        // pending_manifest.tsv created in Vault
        assert!(vault.pending_manifest_path(acct, app).is_file());
        // Diagnostic log contains concrete HTTP 503 + reason=backendError
        let log_content = fs::read_to_string(&log_path).unwrap();
        assert!(
            log_content.contains("http=503") && log_content.contains("reason=backendError"),
            "log must contain concrete diagnostic, got:\n{}",
            log_content
        );

        // Now Drive recovers -> flush publishes manifest.tsv and clears pending_manifest.tsv
        mock.state.lock().unwrap().fail_manifest_upload_503 = false;
        let flushed = flush_pending_manifest_for_app_with_client(
            &client,
            &steam_dir,
            acct,
            app,
            &vault,
            DriveRequestOptions::background(10_000),
            Some(&log_path),
        );
        assert!(flushed);
        assert!(!vault.pending_manifest_path(acct, app).exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_pending_manifest_flush_respects_cn_monotonicity() {
        let _lock = gdrive_rate_limit::RATE_LIMIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (base, steam_dir, vault, log_path) = setup_test_env("pending_mono_s5");
        let acct = 510005u32;
        let app = 610005u32;

        let mock = Arc::new(MockDriveTransport::new());
        let root_id = mock.add_folder("root", "ChronoKeep");
        let acct_id = mock.add_folder(&root_id, &acct.to_string());
        let app_id_fld = mock.add_folder(&acct_id, &app.to_string());
        let remote_content = b"META\t7\t200\t\n";
        mock.add_file(&app_id_fld, "manifest.tsv", remote_content);

        // Save stale pending manifest CN=5 locally
        let pending = AppManifest {
            change_number: 5,
            app_build_id: 100,
            default_root_token: String::new(),
            files: HashMap::new(),
        };
        vault.save_pending_manifest(acct, app, &pending).unwrap();

        let client = DriveClient::with_transport_and_sleeper(mock.clone(), Arc::new(|_| {}));
        let ok = flush_pending_manifest_for_app_with_client(
            &client,
            &steam_dir,
            acct,
            app,
            &vault,
            DriveRequestOptions::background(10_000),
            Some(&log_path),
        );
        assert!(ok);
        // Obsolete pending_manifest.tsv discarded
        assert!(!vault.pending_manifest_path(acct, app).exists());
        // Remote manifest CN=7 was NOT overwritten!
        assert_eq!(
            mock.get_file_by_name(&app_id_fld, "manifest.tsv").unwrap(),
            remote_content.to_vec()
        );
        assert_eq!(mock.state.lock().unwrap().uploads_completed, 0);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_shutdown_drain_flushes_pending_manifest_within_deadline() {
        let _lock = gdrive_rate_limit::RATE_LIMIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (base, steam_dir, vault, log_path) = setup_test_env("shutdown_drain_s6");
        let acct = 510006u32;
        let app = 610006u32;

        let pending = AppManifest {
            change_number: 12,
            app_build_id: 300,
            default_root_token: String::new(),
            files: HashMap::new(),
        };
        vault.save_pending_manifest(acct, app, &pending).unwrap();

        // Scenario 1: Operational mock -> drained before return and cleared
        let mock_ok = Arc::new(MockDriveTransport::new());
        let client_ok = DriveClient::with_transport_and_sleeper(mock_ok.clone(), Arc::new(|_| {}));
        let flushed = flush_all_pending_manifests_with_client(
            &client_ok,
            &steam_dir,
            &vault,
            Instant::now() + Duration::from_secs(5),
            Some(&log_path),
        );
        assert!(flushed >= 1);
        assert!(!vault.pending_manifest_path(acct, app).exists());

        // Scenario 2: Offline mock -> respects deadline without hanging, preserves pending_manifest.tsv
        vault.save_pending_manifest(acct, app, &pending).unwrap();
        let mock_off = Arc::new(MockDriveTransport::new());
        mock_off.state.lock().unwrap().offline = true;
        let client_off =
            DriveClient::with_transport_and_sleeper(mock_off.clone(), Arc::new(|_| {}));
        let start = Instant::now();
        let flushed_off = flush_all_pending_manifests_with_client(
            &client_off,
            &steam_dir,
            &vault,
            Instant::now() + Duration::from_millis(500),
            Some(&log_path),
        );
        assert_eq!(flushed_off, 0);
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(vault.pending_manifest_path(acct, app).is_file());

        // Cleanup so other tests don't see this temp pending entry
        vault.clear_pending_manifest(acct, app);
        clear_pending_manifest_in_memory(acct, app);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_gdrive_rejects_account_id_zero_and_system_app_ids() {
        let _lock = gdrive_rate_limit::RATE_LIMIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (base, steam_dir, vault, log_path) = setup_test_env("reject_zero_sys_s7");
        let mock = Arc::new(MockDriveTransport::new());
        let client = DriveClient::with_transport_and_sleeper(mock.clone(), Arc::new(|_| {}));

        // account_id = 0
        assert!(matches!(
            fetch_cloud_manifest_bounded_with_client(
                &client,
                &steam_dir,
                0,
                3010850,
                &vault,
                Some(&log_path),
                Duration::from_secs(2),
            ),
            CloudManifestFetch::NoCloudData
        ));
        assert!(matches!(
            run_batch_upload_locked_with_client(
                &client,
                &steam_dir,
                0,
                3010850,
                0,
                1,
                0,
                vec![("a.sav".to_string(), b"x".to_vec())],
                Vec::new(),
                &vault,
                Some(&log_path),
                false,
            ),
            BatchUploadOutcome::Failed
        ));
        assert!(!flush_pending_manifest_for_app_with_client(
            &client,
            &steam_dir,
            0,
            3010850,
            &vault,
            DriveRequestOptions::probe(2_000),
            Some(&log_path),
        ));

        // System AppIDs 241100 and 760
        for sys_app in [241100u32, 760u32] {
            assert!(matches!(
                fetch_cloud_manifest_bounded_with_client(
                    &client,
                    &steam_dir,
                    182447275,
                    sys_app,
                    &vault,
                    Some(&log_path),
                    Duration::from_secs(2),
                ),
                CloudManifestFetch::NoCloudData
            ));
            assert!(matches!(
                run_batch_upload_locked_with_client(
                    &client,
                    &steam_dir,
                    182447275,
                    sys_app,
                    0,
                    1,
                    0,
                    vec![("a.sav".to_string(), b"x".to_vec())],
                    Vec::new(),
                    &vault,
                    Some(&log_path),
                    false,
                ),
                BatchUploadOutcome::Failed
            ));
            assert!(!flush_pending_manifest_for_app_with_client(
                &client,
                &steam_dir,
                182447275,
                sys_app,
                &vault,
                DriveRequestOptions::probe(2_000),
                Some(&log_path),
            ));
        }

        assert_eq!(mock.state.lock().unwrap().http_calls, 0);
        assert!(!vault.vault_root.join("0").exists());
        assert!(!vault.vault_root.join("1").exists());
        assert!(!vault.vault_root.join("182447275").join("241100").exists());
        assert!(!vault.vault_root.join("182447275").join("760").exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_batch_upload_mid_batch_401_refreshes_and_completes_all_files() {
        let _lock = gdrive_rate_limit::RATE_LIMIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (base, steam_dir, vault, log_path) = setup_test_env("mid_batch_401_s8");
        let acct = 510008u32;
        let app = 610008u32;

        let mock = Arc::new(MockDriveTransport::new());
        mock.state.lock().unwrap().expire_token_after_uploads = Some(5);
        let client = DriveClient::with_transport_and_sleeper(mock.clone(), Arc::new(|_| {}));

        let mut files = Vec::with_capacity(12);
        for i in 0..12 {
            let rel = format!("saves/file_{:02}.sav", i);
            let data = format!("MID_BATCH_PAYLOAD_{}", i).into_bytes();
            vault.write_save_file(acct, app, &rel, &data).unwrap();
            files.push((rel, data));
        }

        let outcome = run_batch_upload_locked_with_client(
            &client,
            &steam_dir,
            acct,
            app,
            0,
            1,
            999,
            files,
            Vec::new(),
            &vault,
            Some(&log_path),
            false,
        );

        let final_m = match outcome {
            BatchUploadOutcome::Succeeded(m) => m,
            other => panic!("expected Succeeded after mid-batch 401 refresh, got {:?}", other),
        };
        assert_eq!(final_m.files.len(), 12);

        let st = mock.state.lock().unwrap();
        // 1 initial token + 1 singleflight refresh = 2 OAuth calls total!
        assert_eq!(st.oauth_calls, 2, "must refresh OAuth token exactly once");
        // All 12 save files + manifest.tsv uploaded
        assert_eq!(st.uploads_completed, 13);

        let _ = fs::remove_dir_all(&base);
    }

    // S-14: Daemon stats.json merge preserves authoritative manual achievement locks
    #[test]
    fn test_daemon_stats_merge_preserves_manual_achievement_lock() {
        let (base, _steam_dir, vault, _log_path) = setup_test_env("daemon_stats_manual_lock_s14");
        let acct = 510014u32;
        let app = 232090u32;

        // Cloud/Vault has an authoritative manual lock (ACH_1 locked at t=2000)
        let cloud_stats = cr_common::stats::GameStatsData {
            app_id: app,
            account_id: acct,
            playtime_minutes: 90,
            manual_revision: 2000,
            achievements: vec![
                cr_common::stats::AchievementUnlockRecord {
                    id: "ACH_1".into(),
                    stat_id: 80,
                    bit: 0,
                    unlocked: false,
                    unlock_time: 0,
                    manual_override: true,
                    manual_updated_at: 2000,
                },
                cr_common::stats::AchievementUnlockRecord {
                    id: "ACH_2".into(),
                    stat_id: 80,
                    bit: 1,
                    unlocked: true,
                    unlock_time: 1800,
                    manual_override: false,
                    manual_updated_at: 0,
                },
            ],
            ..Default::default()
        };

        // Stale local snapshot still has ACH_1 unlocked from earlier gameplay (t=1000)
        let mut local_stats = cr_common::stats::GameStatsData {
            app_id: app,
            account_id: acct,
            playtime_minutes: 60,
            achievements: vec![cr_common::stats::AchievementUnlockRecord {
                id: "ACH_1".into(),
                stat_id: 80,
                bit: 0,
                unlocked: true,
                unlock_time: 1000,
                manual_override: false,
                manual_updated_at: 0,
            }],
            ..Default::default()
        };

        // Daemon pull flow merges local + cloud_stats and persists to vault
        local_stats.merge_with(&cloud_stats);
        vault.save_stats(acct, app, &local_stats).expect("save merged stats");

        let reloaded = vault.load_stats(acct, app).expect("reload stats from vault");
        let ach1 = reloaded.achievements.iter().find(|a| a.id == "ACH_1").unwrap();
        let ach2 = reloaded.achievements.iter().find(|a| a.id == "ACH_2").unwrap();
        assert!(!ach1.unlocked, "daemon merge must preserve authoritative manual lock");
        assert!(ach1.manual_override);
        assert_eq!(ach1.manual_updated_at, 2000);
        assert!(ach2.unlocked);
        assert_eq!(reloaded.playtime_minutes, 90);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_s10_pull_short_circuits_35_subfolders_and_fetches_only_changed_delta() {
        let _lock = gdrive_rate_limit::RATE_LIMIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (base, steam_dir, vault, log_path) = setup_test_env("s10_oni_35_dirs");
        let acct = 510010u32;
        let app = 457140u32;

        let mock = Arc::new(MockDriveTransport::new());
        let root_id = mock.add_folder("root", "ChronoKeep");
        let acct_id = mock.add_folder(&root_id, &acct.to_string());
        let app_fld = mock.add_folder(&acct_id, &app.to_string());

        // Populate 35 subfolders x 3 files = 105 files in both Drive (v1.0.x-v1.2.0 layout) and local Vault
        let mut cloud_manifest = AppManifest {
            change_number: 10,
            app_build_id: 500,
            default_root_token: String::new(),
            files: HashMap::new(),
        };
        let mut sub_folder_ids = Vec::new();
        let mut target_sub_file_ids = Vec::new();
        for d in 0..35 {
            let sub_name = format!("colony_{:02}", d);
            let sub_id = mock.add_folder(&app_fld, &sub_name);
            sub_folder_ids.push((sub_name.clone(), sub_id.clone()));
            for f in 0..3 {
                let fname = format!("cycle_{}.sav", f);
                let rel = format!("{}/{}", sub_name, fname);
                let payload = format!("ONI_SAVE_D{}_F{}_V1", d, f).into_bytes();
                let fid = mock.add_file(&sub_id, &fname, &payload);
                if d == 17 && f < 2 {
                    target_sub_file_ids.push((rel.clone(), fid));
                }
                let sha = vault.write_save_file(acct, app, &rel, &payload).unwrap();
                cloud_manifest.files.insert(
                    rel.clone(),
                    cr_proto::cloud_messages::CloudFileRecord {
                        filename: rel,
                        root_token: String::new(),
                        sha1: sha,
                        timestamp: 1_700_000_000,
                        raw_size: payload.len() as u64,
                        persist_state: 0,
                        platforms_to_sync: 0xFFFF_FFFF,
                    },
                );
            }
        }
        let m_bytes = VaultStorage::serialize_app_manifest(&cloud_manifest).into_bytes();
        let manifest_fid = mock.add_file(&app_fld, "manifest.tsv", &m_bytes);
        vault.save_manifest(acct, app, &cloud_manifest).unwrap();
        vault.save_cloud_manifest(acct, app, &cloud_manifest).unwrap();

        let client = DriveClient::with_transport_and_sleeper(mock.clone(), Arc::new(|_| {}));

        // 1) Up-to-date pull (cloud_cn == local_cn, all 105 files intact): 0 subfolder listings, 0 file downloads!
        assert!(pull_app_from_gdrive_with_client(
            &client,
            &steam_dir,
            acct,
            app,
            &vault,
            Some(&log_path)
        ));
        {
            let st = mock.state.lock().unwrap();
            assert_eq!(
                st.file_listings, 1,
                "must list ONLY app root folder, 0 subfolder listings! listed={:?}",
                st.listed_folder_ids
            );
            assert_eq!(
                st.downloads, 0,
                "manifest.tsv MD5 matches local cloud_manifest.tsv -> 0 downloads!"
            );
        }

        // 2) Remote advances CN=11 modifying 2 files inside colony_17 only -> selective delta lists ONLY colony_17 and downloads ONLY those 2 files!
        let mut updated_manifest = cloud_manifest.clone();
        updated_manifest.change_number = 11;
        {
            let mut st = mock.state.lock().unwrap();
            st.file_listings = 0;
            st.downloads = 0;
            st.listed_folder_ids.clear();
            for (idx, (rel, fid)) in target_sub_file_ids.iter().enumerate() {
                let new_bytes = format!("ONI_SAVE_COLONY17_UPDATED_{}", idx).into_bytes();
                st.entries.get_mut(fid).unwrap().content = new_bytes.clone();
                let rec = updated_manifest.files.get_mut(rel).unwrap();
                rec.sha1 = sha1_digest(&new_bytes);
                rec.raw_size = new_bytes.len() as u64;
            }
            let new_m_bytes = VaultStorage::serialize_app_manifest(&updated_manifest).into_bytes();
            st.entries.get_mut(&manifest_fid).unwrap().content = new_m_bytes;
        }

        assert!(pull_app_from_gdrive_with_client(
            &client,
            &steam_dir,
            acct,
            app,
            &vault,
            Some(&log_path)
        ));
        {
            let st = mock.state.lock().unwrap();
            // Root listing + ONLY colony_17 listing = 2 total (NOT 36!)
            assert_eq!(
                st.file_listings, 2,
                "selective delta must list ONLY root + 1 changed subfolder, got {}",
                st.file_listings
            );
            // manifest.tsv + 2 modified files = 3 downloads (NOT 106!)
            assert_eq!(
                st.downloads, 3,
                "selective delta must download ONLY manifest.tsv + 2 changed saves, got {}",
                st.downloads
            );
        }
        assert_eq!(
            vault.read_save_file(acct, app, "colony_17/cycle_0.sav").unwrap(),
            b"ONI_SAVE_COLONY17_UPDATED_0".to_vec()
        );
        assert_eq!(
            vault.read_save_file(acct, app, "colony_17/cycle_1.sav").unwrap(),
            b"ONI_SAVE_COLONY17_UPDATED_1".to_vec()
        );
        assert_eq!(vault.load_manifest_raw(acct, app).change_number, 11);

        let _ = fs::remove_dir_all(&base);
    }

    // E2-S6: Daemon stats.json merge preserves authoritative manual stat reductions and ResetAllStats
    #[test]
    fn test_daemon_stats_merge_preserves_manual_stat_reduction_and_reset() {
        let (base, _steam_dir, vault, _log_path) =
            setup_test_env("daemon_stats_manual_stat_reduction_e2s6");
        let acct = 510026u32;
        let app = 232090u32;

        // Authoritative manual reduction (stat 1: 500 -> 10, stat 2: 99.0 -> 1.5)
        let manual_reduced = cr_common::stats::GameStatsData {
            app_id: app,
            account_id: acct,
            playtime_minutes: 120,
            manual_revision: 3000,
            stats: vec![
                cr_common::stats::StatRecord {
                    stat_id: 1,
                    value: 10,
                    is_float: false,
                    manual_override: true,
                    manual_updated_at: 3000,
                },
                cr_common::stats::StatRecord {
                    stat_id: 2,
                    value: 1.5_f32.to_bits(),
                    is_float: true,
                    manual_override: true,
                    manual_updated_at: 3000,
                },
            ],
            ..Default::default()
        };

        // Older snapshot with higher values from prior gameplay
        let mut stale_snapshot = cr_common::stats::GameStatsData {
            app_id: app,
            account_id: acct,
            playtime_minutes: 100,
            stats: vec![
                cr_common::stats::StatRecord {
                    stat_id: 1,
                    value: 500,
                    is_float: false,
                    manual_override: false,
                    manual_updated_at: 0,
                },
                cr_common::stats::StatRecord {
                    stat_id: 2,
                    value: 99.0_f32.to_bits(),
                    is_float: true,
                    manual_override: false,
                    manual_updated_at: 0,
                },
            ],
            ..Default::default()
        };

        // Daemon pull/push merge must preserve reduced manual values
        stale_snapshot.merge_with(&manual_reduced);
        vault
            .save_stats(acct, app, &stale_snapshot)
            .expect("save reduced stats");

        let reloaded = vault.load_stats(acct, app).expect("reload reduced stats");
        let s1 = reloaded.stats.iter().find(|s| s.stat_id == 1).unwrap();
        let s2 = reloaded.stats.iter().find(|s| s.stat_id == 2).unwrap();
        assert_eq!(s1.value, 10, "manual integer reduction must survive daemon merge");
        assert!(s1.manual_override);
        assert!((f32::from_bits(s2.value) - 1.5).abs() < 1e-5, "manual float reduction must survive daemon merge");
        assert!(s2.manual_override);

        // Now simulate ResetAllStats (both stats reset to 0 with newer manual_updated_at = 4000)
        let reset_all = cr_common::stats::GameStatsData {
            app_id: app,
            account_id: acct,
            playtime_minutes: 120,
            manual_revision: 4000,
            stats: vec![
                cr_common::stats::StatRecord {
                    stat_id: 1,
                    value: 0,
                    is_float: false,
                    manual_override: true,
                    manual_updated_at: 4000,
                },
                cr_common::stats::StatRecord {
                    stat_id: 2,
                    value: 0.0_f32.to_bits(),
                    is_float: true,
                    manual_override: true,
                    manual_updated_at: 4000,
                },
            ],
            ..Default::default()
        };

        let mut merged_after_reset = reloaded;
        merged_after_reset.merge_with(&reset_all);
        // Merge again against stale higher snapshot to verify reset does not bounce back
        merged_after_reset.merge_with(&cr_common::stats::GameStatsData {
            app_id: app,
            account_id: acct,
            stats: vec![
                cr_common::stats::StatRecord {
                    stat_id: 1,
                    value: 500,
                    ..Default::default()
                },
                cr_common::stats::StatRecord {
                    stat_id: 2,
                    value: 99.0_f32.to_bits(),
                    is_float: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        vault
            .save_stats(acct, app, &merged_after_reset)
            .expect("save reset stats");

        let reloaded_reset = vault.load_stats(acct, app).expect("reload reset stats");
        assert_eq!(reloaded_reset.stats.iter().find(|s| s.stat_id == 1).unwrap().value, 0);
        assert_eq!(
            f32::from_bits(reloaded_reset.stats.iter().find(|s| s.stat_id == 2).unwrap().value),
            0.0
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_s11_batch_upload_never_uploads_stats_and_skips_unchanged_saves() {
        let _lock = gdrive_rate_limit::RATE_LIMIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (base, steam_dir, vault, log_path) = setup_test_env("s11_no_stats_dedup");
        let acct = 510011u32;
        let app = 610011u32;

        // Seed real local Steam playtime/stats so capture_local_game_stats would find data if called
        let lc_path = steam_dir
            .join("userdata")
            .join(acct.to_string())
            .join("config")
            .join("localconfig.vdf");
        fs::create_dir_all(lc_path.parent().unwrap()).unwrap();
        let vdf = cr_common::stats::update_localconfig_playtime("", app, 120, 1_730_000_000);
        fs::write(&lc_path, vdf).unwrap();

        let mock = Arc::new(MockDriveTransport::new());
        let client = DriveClient::with_transport_and_sleeper(mock.clone(), Arc::new(|_| {}));

        let save_bytes = b"GAMEPLAY_AUTOSAVE_V1".to_vec();
        vault
            .write_save_file(acct, app, "slot0.sav", &save_bytes)
            .unwrap();

        // 1st batch upload during gameplay: uploads slot0.sav + manifest.tsv, NEVER stats.json!
        let out1 = run_batch_upload_locked_with_client(
            &client,
            &steam_dir,
            acct,
            app,
            0,
            1,
            100,
            vec![("slot0.sav".to_string(), save_bytes.clone())],
            Vec::new(),
            &vault,
            Some(&log_path),
            false,
        );
        assert!(matches!(out1, BatchUploadOutcome::Succeeded(_)));
        {
            let st = mock.state.lock().unwrap();
            assert!(
                !st.uploaded_file_names.iter().any(|n| n == "stats.json"),
                "AC-04 violated: stats.json must NEVER be uploaded during gameplay batch! names={:?}",
                st.uploaded_file_names
            );
            assert_eq!(st.uploads_completed, 2); // slot0.sav + manifest.tsv
        }

        // 2nd batch upload with identical save content -> 0 file uploads!
        {
            let mut st = mock.state.lock().unwrap();
            st.uploads_completed = 0;
            st.uploaded_file_names.clear();
        }
        let out2 = run_batch_upload_locked_with_client(
            &client,
            &steam_dir,
            acct,
            app,
            1,
            2,
            100,
            vec![("slot0.sav".to_string(), save_bytes)],
            Vec::new(),
            &vault,
            Some(&log_path),
            false,
        );
        assert!(matches!(out2, BatchUploadOutcome::Succeeded(_)));
        assert_eq!(
            mock.state.lock().unwrap().uploads_completed,
            0,
            "AC-03 violated: re-uploading identical save must perform 0 uploads"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_s12_stats_canonical_dedup_and_strict_saves_before_stats_priority() {
        let _lock = gdrive_rate_limit::RATE_LIMIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (base, steam_dir, vault, log_path) = setup_test_env("s12_stats_priority");
        let acct = 510012u32;
        let app = 610012u32;

        // Seed localconfig.vdf with playtime
        let lc_path = steam_dir
            .join("userdata")
            .join(acct.to_string())
            .join("config")
            .join("localconfig.vdf");
        fs::create_dir_all(lc_path.parent().unwrap()).unwrap();
        fs::write(
            &lc_path,
            cr_common::stats::update_localconfig_playtime("", app, 240, 1_730_500_000),
        )
        .unwrap();

        let mock = Arc::new(MockDriveTransport::new());
        let client = DriveClient::with_transport_and_sleeper(mock.clone(), Arc::new(|_| {}));

        // 1st sync_game_stats_to_gdrive_with_client uploads stats.json and saves stats.synced.sha256
        let res1 = sync_game_stats_to_gdrive_with_client(
            &client,
            &steam_dir,
            acct,
            app,
            &vault,
            Some(&log_path),
        );
        assert_eq!(res1, StatsSyncOutcome::Uploaded);
        assert!(vault.load_stats_synced_digest(acct, app).is_some());

        // 2nd call with identical stats (even if updated_at ticks) performs 0 HTTP calls!
        let calls_before = mock.state.lock().unwrap().http_calls;
        let res2 = sync_game_stats_to_gdrive_with_client(
            &client,
            &steam_dir,
            acct,
            app,
            &vault,
            Some(&log_path),
        );
        assert_eq!(res2, StatsSyncOutcome::SkippedUnchanged);
        assert_eq!(
            mock.state.lock().unwrap().http_calls,
            calls_before,
            "AC-05 violated: unchanged stats must perform 0 HTTP calls"
        );

        // Priority test (AC-06): simultaneously queue pending_upload.json + pending_stats.flag (with real change)
        fs::write(
            &lc_path,
            cr_common::stats::update_localconfig_playtime("", app, 300, 1_730_600_000),
        )
        .unwrap();
        vault
            .write_save_file(acct, app, "priority.sav", b"PRIORITY_SAVE_BYTES")
            .unwrap();
        vault
            .save_pending_upload(
                acct,
                app,
                &PendingUploadIntent {
                    base_cn: 0,
                    assigned_cn: 1,
                    app_build_id: 1,
                    pending_files: vec!["priority.sav".into()],
                    deleted_files: Vec::new(),
                    created_at_unix: now_unix(),
                },
            )
            .unwrap();
        vault.mark_pending_stats(acct, app).unwrap();

        let report = process_pending_sync_cycle_with_client(
            &client,
            &steam_dir,
            &vault,
            Some(acct),
            Some(&log_path),
        );
        assert_eq!(report.uploads_flushed, 1);
        assert_eq!(report.stats_flushed, 1);
        assert_eq!(report.remaining_pending, 0);
        assert_eq!(
            report.order_trace,
            vec![
                format!("upload:{}:{}", acct, app),
                format!("stats:{}:{}", acct, app)
            ],
            "AC-06 violated: saves MUST be processed strictly before stats!"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_s13_rate_limit_mid_batch_defers_cleanly_and_recovers_without_data_loss() {
        let _lock = gdrive_rate_limit::RATE_LIMIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (base, steam_dir, vault, log_path) = setup_test_env("s13_rl_recovery");
        let acct = 510013u32;
        let app = 610013u32;

        let mock = Arc::new(MockDriveTransport::new());
        // Trigger 403 rateLimitExceeded after 1 upload completes
        mock.state.lock().unwrap().rate_limit_after_uploads = Some(1);
        let client = DriveClient::with_transport_and_sleeper(mock.clone(), Arc::new(|_| {}));

        let mut files = Vec::new();
        for i in 0..6 {
            let rel = format!("dir/save_{}.sav", i);
            let data = format!("IMPORTANT_SAVE_{}", i).into_bytes();
            vault.write_save_file(acct, app, &rel, &data).unwrap();
            files.push((rel, data));
        }

        // Batch upload hits 403 rateLimitExceeded mid-way -> aborts immediately, activates global pause, saves pending_upload.json, does NOT publish manifest.tsv
        let outcome = run_batch_upload_locked_with_client(
            &client,
            &steam_dir,
            acct,
            app,
            0,
            1,
            777,
            files,
            Vec::new(),
            &vault,
            Some(&log_path),
            false,
        );
        assert!(matches!(outcome, BatchUploadOutcome::Deferred));
        assert!(gdrive_rate_limit::is_rate_limited_now());
        assert!(vault.load_pending_upload(acct, app).is_some());
        assert!(
            !mock
                .state
                .lock()
                .unwrap()
                .uploaded_file_names
                .iter()
                .any(|n| n == "manifest.tsv"),
            "manifest.tsv must NOT be published on partial rate-limited batch"
        );

        // Running pending cycle while still paused makes 0 HTTP calls
        let calls_paused = mock.state.lock().unwrap().http_calls;
        let paused_rep = process_pending_sync_cycle_with_client(
            &client,
            &steam_dir,
            &vault,
            Some(acct),
            Some(&log_path),
        );
        assert!(paused_rep.stopped_by_rate_limit);
        assert_eq!(mock.state.lock().unwrap().http_calls, calls_paused);

        // Pause expires & Drive recovers -> worker resumes and finishes 100% of saves + manifest.tsv
        mock.state.lock().unwrap().rate_limit_after_uploads = None;
        gdrive_rate_limit::reset_rate_limit_state_for_tests();

        let rec_rep = process_pending_sync_cycle_with_client(
            &client,
            &steam_dir,
            &vault,
            Some(acct),
            Some(&log_path),
        );
        assert_eq!(rec_rep.uploads_flushed, 1);
        assert_eq!(rec_rep.remaining_pending, 0);
        assert!(vault.load_pending_upload(acct, app).is_none());
        assert_eq!(vault.load_manifest_raw(acct, app).change_number, 1);
        assert_eq!(vault.load_manifest_raw(acct, app).files.len(), 6);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_s14_shutdown_under_active_rate_limit_returns_fast_and_preserves_pending() {
        let _lock = gdrive_rate_limit::RATE_LIMIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (base, steam_dir, vault, log_path) = setup_test_env("s14_shutdown_rl");
        let acct = 510014u32;
        let app = 610014u32;

        // Register drain context with pending upload + pending manifest
        let pending_m = AppManifest {
            change_number: 5,
            app_build_id: 1,
            default_root_token: String::new(),
            files: HashMap::new(),
        };
        vault.save_pending_manifest(acct, app, &pending_m).unwrap();
        vault
            .save_pending_upload(
                acct,
                app,
                &PendingUploadIntent {
                    base_cn: 5,
                    assigned_cn: 6,
                    app_build_id: 1,
                    pending_files: vec!["save.sav".into()],
                    deleted_files: Vec::new(),
                    created_at_unix: now_unix(),
                },
            )
            .unwrap();
        register_drain_context(steam_dir.clone(), vault.clone());

        // Activate a 120s global rate limit pause
        let dto = gdrive_rate_limit::record_rate_limit_hit(
            Some("rateLimitExceeded"),
            Some(120),
            "daemon",
        );
        assert!(dto.paused && dto.remaining_secs >= 119);

        // wait_for_all_uploads(25s) must return cleanly in < 2s (not hang 120s or 25s!)
        let start = Instant::now();
        wait_for_all_uploads(Duration::from_secs(25), Some(&log_path));
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "AC-14 violated: shutdown under rate limit took {:?}",
            elapsed
        );

        // Pending items remain safely persisted on disk for next Steam session!
        assert!(vault.pending_manifest_path(acct, app).is_file());
        assert!(vault.pending_upload_path(acct, app).is_file());

        // Cleanup global state
        SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
        vault.clear_pending_manifest(acct, app);
        vault.clear_pending_upload(acct, app);
        clear_pending_manifest_in_memory(acct, app);
        gdrive_rate_limit::reset_rate_limit_state_for_tests();
        let _ = fs::remove_dir_all(&base);
    }
}
