//! Centralized Google Drive rate-limit coordination, pacing, and cross-process transfer leases.
//!
//! Pure Rust (zero Win32 FFI) so all tests run deterministically in `unit-core` (Linux/WSL2)
//! and `unit-gui-win64` (Windows).

use crate::gdrive::DriveError;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MAX_RATE_LIMIT_PAUSE_SECS: u64 = 300;
pub const BASE_RATE_LIMIT_PAUSE_SECS: u64 = 15;

const SHARED_STATE_SCHEMA_VERSION: u32 = 1;
const DISK_REFRESH_INTERVAL_MS: u64 = 500;
const DEFAULT_LEASE_TTL_MS: u64 = 120_000;

const READ_BUCKET_CAPACITY: f64 = 2.0;
const READ_BUCKET_REFILL_PER_SEC: f64 = 1.5;
const WRITE_BUCKET_CAPACITY: f64 = 2.0;
const WRITE_BUCKET_REFILL_PER_SEC: f64 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveOpClass {
    Read,
    Write,
    Auth,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct GdriveRateLimitStatusDto {
    pub paused: bool,
    pub resume_at_unix: u64,
    pub remaining_secs: u64,
    pub remaining_ms: u64,
    pub streak: u32,
    pub reason: String,
    pub source: String,
    pub pending_count: usize,
    pub daemon_online: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct ActiveOpLeaseRecord {
    account_id: u32,
    app_id: u32,
    kind: String,
    owner: String,
    pid: u32,
    expires_at_unix_ms: u64,
    #[serde(default)]
    lease_id: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct SharedRateLimitFile {
    #[serde(default = "default_schema_version")]
    schema_version: u32,
    #[serde(default)]
    paused_until_unix_ms: u64,
    #[serde(default)]
    streak: u32,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    updated_at_unix_ms: u64,
    #[serde(default)]
    pending_count: usize,
    #[serde(default)]
    active_ops: Vec<ActiveOpLeaseRecord>,
}

fn default_schema_version() -> u32 {
    SHARED_STATE_SCHEMA_VERSION
}

impl Default for SharedRateLimitFile {
    fn default() -> Self {
        Self {
            schema_version: SHARED_STATE_SCHEMA_VERSION,
            paused_until_unix_ms: 0,
            streak: 0,
            reason: String::new(),
            source: String::new(),
            updated_at_unix_ms: 0,
            pending_count: 0,
            active_ops: Vec::new(),
        }
    }
}

struct TokenBucket {
    capacity: f64,
    tokens: f64,
    refill_per_sec: f64,
    last_refill: Instant,
}

impl TokenBucket {
    fn new(capacity: f64, refill_per_sec: f64) -> Self {
        Self {
            capacity,
            tokens: capacity,
            refill_per_sec,
            last_refill: Instant::now(),
        }
    }

    fn take(&mut self, now: Instant) -> Duration {
        if now > self.last_refill {
            let elapsed = now.duration_since(self.last_refill).as_secs_f64();
            self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
            self.last_refill = now;
        }

        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Duration::ZERO
        } else {
            let deficit = 1.0 - self.tokens;
            let wait_secs = deficit / self.refill_per_sec;
            let wait_ms = (wait_secs * 1000.0).ceil().max(1.0) as u64;
            let wait_dur = Duration::from_millis(wait_ms);
            self.tokens = 0.0;
            self.last_refill = self.last_refill + wait_dur;
            self.last_refill.saturating_duration_since(now)
        }
    }

    fn reset(&mut self) {
        self.tokens = self.capacity;
        self.last_refill = Instant::now();
    }
}

struct Pacers {
    read: TokenBucket,
    write: TokenBucket,
}

impl Pacers {
    fn new() -> Self {
        Self {
            read: TokenBucket::new(READ_BUCKET_CAPACITY, READ_BUCKET_REFILL_PER_SEC),
            write: TokenBucket::new(WRITE_BUCKET_CAPACITY, WRITE_BUCKET_REFILL_PER_SEC),
        }
    }
}

struct CoordinatedState {
    data: SharedRateLimitFile,
    last_disk_read: Option<Instant>,
}

impl CoordinatedState {
    fn new() -> Self {
        Self {
            data: SharedRateLimitFile::default(),
            last_disk_read: None,
        }
    }
}

static PROCESS_SOURCE: Mutex<&'static str> = Mutex::new("daemon");
static PATH_OVERRIDE: Mutex<Option<PathBuf>> = Mutex::new(None);
static PACER_ENABLED: AtomicBool = AtomicBool::new(true);
static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);
static LEASE_ID_SEQ: AtomicU64 = AtomicU64::new(1);
static PACERS: Mutex<Option<Pacers>> = Mutex::new(None);
static STATE: Mutex<Option<CoordinatedState>> = Mutex::new(None);

#[doc(hidden)]
pub static RATE_LIMIT_TEST_LOCK: Mutex<()> = Mutex::new(());

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn clamp_paused_until_ms(paused_until_unix_ms: u64, now_ms: u64) -> u64 {
    if paused_until_unix_ms <= now_ms {
        return 0;
    }
    let max_until = now_ms.saturating_add(MAX_RATE_LIMIT_PAUSE_SECS.saturating_mul(1_000));
    paused_until_unix_ms.min(max_until)
}

pub fn default_shared_state_path() -> PathBuf {
    if let Ok(guard) = PATH_OVERRIDE.lock() {
        if let Some(ref custom) = *guard {
            return custom.clone();
        }
    }

    if cfg!(test) {
        return std::env::temp_dir().join(format!("ck_test_rl_{}.json", std::process::id()));
    }

    if let Ok(appdata) = std::env::var("APPDATA") {
        let trimmed = appdata.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed)
                .join("ChronoKeep")
                .join("gdrive_rate_limit.json");
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            return parent.join("gdrive_rate_limit.json");
        }
    }

    std::env::temp_dir().join("chronokeep_gdrive_rate_limit.json")
}

pub fn set_process_source(source: &'static str) {
    if let Ok(mut guard) = PROCESS_SOURCE.lock() {
        *guard = source;
    }
}

pub fn current_process_source() -> &'static str {
    PROCESS_SOURCE
        .lock()
        .map(|g| *g)
        .unwrap_or("daemon")
}

pub fn set_shared_state_path_override(path: Option<PathBuf>) {
    if let Ok(mut guard) = PATH_OVERRIDE.lock() {
        *guard = path;
    }
    if let Ok(mut st) = STATE.lock() {
        if let Some(ref mut inner) = *st {
            inner.last_disk_read = None;
        }
    }
}

pub fn set_pacer_enabled_for_tests(enabled: bool) {
    PACER_ENABLED.store(enabled, Ordering::SeqCst);
}

pub fn reset_rate_limit_state_for_tests() {
    let path = default_shared_state_path();
    let _ = fs::remove_file(&path);
    if let Ok(mut st) = STATE.lock() {
        *st = Some(CoordinatedState::new());
    }
    if let Ok(mut p) = PACERS.lock() {
        if let Some(ref mut pacers) = *p {
            pacers.read.reset();
            pacers.write.reset();
        } else {
            *p = Some(Pacers::new());
        }
    }
}

fn read_shared_file(path: &Path) -> Option<SharedRateLimitFile> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str::<SharedRateLimitFile>(&raw).ok()
}

fn write_shared_file_atomic(path: &Path, data: &SharedRateLimitFile) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let Ok(bytes) = serde_json::to_vec(data) else {
        return;
    };

    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        "gdrive_rate_limit.{}.{}.tmp",
        std::process::id(),
        seq
    );
    let tmp_path = path
        .parent()
        .map(|p| p.join(&tmp_name))
        .unwrap_or_else(|| PathBuf::from(&tmp_name));

    if fs::write(&tmp_path, &bytes).is_err() {
        let _ = fs::remove_file(&tmp_path);
        let _ = fs::write(path, &bytes);
        return;
    }

    for attempt in 0..3 {
        match fs::rename(&tmp_path, path) {
            Ok(()) => return,
            Err(_) if attempt < 2 => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = fs::remove_file(path);
                if fs::rename(&tmp_path, path).is_ok() {
                    return;
                }
            }
        }
    }

    let _ = fs::write(path, &bytes);
    let _ = fs::remove_file(&tmp_path);
}

fn merge_disk_into_state(state: &mut CoordinatedState, now_ms: u64, force_read: bool) {
    let should_read = force_read
        || state
            .last_disk_read
            .map(|t| t.elapsed() >= Duration::from_millis(DISK_REFRESH_INTERVAL_MS))
            .unwrap_or(true);

    if should_read {
        let path = default_shared_state_path();
        if let Some(mut disk) = read_shared_file(&path) {
            disk.paused_until_unix_ms = clamp_paused_until_ms(disk.paused_until_unix_ms, now_ms);
            disk.active_ops.retain(|op| op.expires_at_unix_ms > now_ms);

            // If disk is newer or has a longer active pause, adopt disk values
            let mem_until = clamp_paused_until_ms(state.data.paused_until_unix_ms, now_ms);
            if disk.updated_at_unix_ms >= state.data.updated_at_unix_ms {
                let merged_until = disk.paused_until_unix_ms.max(mem_until);
                state.data.paused_until_unix_ms = merged_until;
                state.data.streak = if merged_until > now_ms {
                    disk.streak.max(state.data.streak)
                } else {
                    disk.streak
                };
                if !disk.reason.is_empty() || merged_until <= now_ms {
                    state.data.reason = disk.reason;
                }
                if !disk.source.is_empty() {
                    state.data.source = disk.source;
                }
                state.data.pending_count = disk.pending_count;
                state.data.updated_at_unix_ms = disk.updated_at_unix_ms;
            } else if disk.paused_until_unix_ms > mem_until {
                state.data.paused_until_unix_ms = disk.paused_until_unix_ms;
                state.data.streak = state.data.streak.max(disk.streak);
                if !disk.reason.is_empty() {
                    state.data.reason = disk.reason;
                }
                if !disk.source.is_empty() {
                    state.data.source = disk.source;
                }
            }

            // Always use disk's active_ops as the cross-process source of truth
            state.data.active_ops = disk.active_ops;
        }
        state.last_disk_read = Some(Instant::now());
    }

    // Clamp & expire in-memory view as well
    state.data.paused_until_unix_ms = clamp_paused_until_ms(state.data.paused_until_unix_ms, now_ms);
    state.data.active_ops.retain(|op| op.expires_at_unix_ms > now_ms);
}

fn build_status_dto(data: &SharedRateLimitFile, now_ms: u64, daemon_online: bool) -> GdriveRateLimitStatusDto {
    let clamped_until = clamp_paused_until_ms(data.paused_until_unix_ms, now_ms);
    let remaining_ms = clamped_until.saturating_sub(now_ms);
    let paused = remaining_ms > 0;
    let remaining_secs = if paused {
        remaining_ms.div_ceil(1_000).max(1)
    } else {
        0
    };
    let resume_at_unix = if paused {
        clamped_until.div_ceil(1_000)
    } else {
        0
    };

    GdriveRateLimitStatusDto {
        paused,
        resume_at_unix,
        remaining_secs,
        remaining_ms,
        streak: if paused { data.streak } else { 0 },
        reason: if paused {
            data.reason.clone()
        } else {
            String::new()
        },
        source: data.source.clone(),
        pending_count: data.pending_count,
        daemon_online,
    }
}

fn check_global_pause_err(force_read: bool) -> Result<(), DriveError> {
    let now_ms = now_unix_ms();
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(CoordinatedState::new);
    merge_disk_into_state(state, now_ms, force_read);

    let clamped_until = clamp_paused_until_ms(state.data.paused_until_unix_ms, now_ms);
    if clamped_until > now_ms {
        let remaining_ms = clamped_until - now_ms;
        let remaining_secs = remaining_ms.div_ceil(1_000).max(1);
        let reason_str = if state.data.reason.is_empty() {
            "rateLimitExceeded".to_string()
        } else {
            state.data.reason.clone()
        };
        return Err(DriveError::RateLimited {
            status: 429,
            reason: Some(reason_str.clone()),
            retry_after_secs: Some(remaining_secs),
            attempts: 0,
            detail: format!(
                "http=429 reason={} cooldown_active=true retry_after={}s attempts=0",
                reason_str, remaining_secs
            ),
        });
    }
    Ok(())
}

pub fn acquire_pacing_slot_with_sleeper<F: Fn(Duration)>(
    op: DriveOpClass,
    sleeper: F,
) -> Result<(), DriveError> {
    // 1. Short-circuit immediately if global pause is active
    check_global_pause_err(false)?;

    if matches!(op, DriveOpClass::Auth) || !PACER_ENABLED.load(Ordering::SeqCst) {
        return Ok(());
    }

    // 2. Acquire token from Read or Write bucket
    let wait_dur = {
        let mut guard = PACERS.lock().unwrap_or_else(|e| e.into_inner());
        let pacers = guard.get_or_insert_with(Pacers::new);
        let now = Instant::now();
        match op {
            DriveOpClass::Read => pacers.read.take(now),
            DriveOpClass::Write => pacers.write.take(now),
            DriveOpClass::Auth => Duration::ZERO,
        }
    };

    if !wait_dur.is_zero() {
        sleeper(wait_dur);
        // Re-check global pause after waking up in case another thread/process hit 403/429
        check_global_pause_err(false)?;
    }

    Ok(())
}

pub fn acquire_pacing_slot(op: DriveOpClass) -> Result<(), DriveError> {
    acquire_pacing_slot_with_sleeper(op, std::thread::sleep)
}

pub fn record_rate_limit_hit(
    reason: Option<&str>,
    retry_after_secs: Option<u64>,
    source: &str,
) -> GdriveRateLimitStatusDto {
    let now_ms = now_unix_ms();
    let path = default_shared_state_path();

    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(CoordinatedState::new);
    merge_disk_into_state(state, now_ms, true);

    let new_streak = state.data.streak.saturating_add(1);
    let shift = new_streak.saturating_sub(1).min(5);
    let exp_secs = BASE_RATE_LIMIT_PAUSE_SECS
        .saturating_mul(1u64 << shift)
        .min(MAX_RATE_LIMIT_PAUSE_SECS);
    let chosen_secs = retry_after_secs
        .unwrap_or(0)
        .max(exp_secs)
        .min(MAX_RATE_LIMIT_PAUSE_SECS);

    let candidate_until_ms = now_ms.saturating_add(chosen_secs.saturating_mul(1_000));
    let merged_until_ms = clamp_paused_until_ms(
        candidate_until_ms.max(state.data.paused_until_unix_ms),
        now_ms,
    );

    state.data.schema_version = SHARED_STATE_SCHEMA_VERSION;
    state.data.paused_until_unix_ms = merged_until_ms;
    state.data.streak = new_streak;
    state.data.reason = reason
        .filter(|r| !r.trim().is_empty())
        .unwrap_or("rateLimitExceeded")
        .to_string();
    state.data.source = if source.trim().is_empty() {
        current_process_source().to_string()
    } else {
        source.to_string()
    };
    state.data.updated_at_unix_ms = now_ms;
    state.last_disk_read = Some(Instant::now());

    write_shared_file_atomic(&path, &state.data);
    build_status_dto(&state.data, now_ms, state.data.source == "daemon")
}

pub fn record_drive_success(source: &str) {
    let now_ms = now_unix_ms();
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(CoordinatedState::new);
    merge_disk_into_state(state, now_ms, false);

    // Fast path: avoid unnecessary disk writes when already healthy in memory and on disk
    if state.data.streak == 0
        && state.data.paused_until_unix_ms == 0
        && state.data.reason.is_empty()
    {
        return;
    }

    let path = default_shared_state_path();
    merge_disk_into_state(state, now_ms, true);

    if state.data.paused_until_unix_ms <= now_ms {
        state.data.paused_until_unix_ms = 0;
        state.data.streak = 0;
        state.data.reason.clear();
        if !source.trim().is_empty() {
            state.data.source = source.to_string();
        }
        state.data.updated_at_unix_ms = now_ms;
        state.last_disk_read = Some(Instant::now());
        write_shared_file_atomic(&path, &state.data);
    }
}

pub fn current_rate_limit_status(daemon_online: bool) -> GdriveRateLimitStatusDto {
    let now_ms = now_unix_ms();
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(CoordinatedState::new);
    merge_disk_into_state(state, now_ms, true);
    build_status_dto(&state.data, now_ms, daemon_online)
}

pub fn remaining_pause_ms() -> u64 {
    let now_ms = now_unix_ms();
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(CoordinatedState::new);
    merge_disk_into_state(state, now_ms, false);
    clamp_paused_until_ms(state.data.paused_until_unix_ms, now_ms).saturating_sub(now_ms)
}

pub fn is_rate_limited_now() -> bool {
    remaining_pause_ms() > 0
}

pub fn update_shared_pending_count(pending_count: usize, source: &str) {
    let now_ms = now_unix_ms();
    let path = default_shared_state_path();
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(CoordinatedState::new);
    merge_disk_into_state(state, now_ms, true);

    if state.data.pending_count == pending_count && path.exists() {
        return;
    }

    state.data.pending_count = pending_count;
    if !source.trim().is_empty() {
        state.data.source = source.to_string();
    }
    state.data.updated_at_unix_ms = now_ms;
    state.last_disk_read = Some(Instant::now());
    write_shared_file_atomic(&path, &state.data);
}

#[derive(Debug)]
pub struct CrossProcessTransferLease {
    account_id: u32,
    app_id: u32,
    owner: String,
    pid: u32,
    lease_id: u64,
    released: bool,
}

impl Drop for CrossProcessTransferLease {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        let now_ms = now_unix_ms();
        let path = default_shared_state_path();
        if let Ok(mut guard) = STATE.lock() {
            let state = guard.get_or_insert_with(CoordinatedState::new);
            merge_disk_into_state(state, now_ms, true);
            let before = state.data.active_ops.len();
            state.data.active_ops.retain(|op| {
                !(op.account_id == self.account_id
                    && op.app_id == self.app_id
                    && op.owner == self.owner
                    && op.pid == self.pid
                    && op.lease_id == self.lease_id)
            });
            if state.data.active_ops.len() != before {
                state.data.updated_at_unix_ms = now_ms;
                state.last_disk_read = Some(Instant::now());
                write_shared_file_atomic(&path, &state.data);
            }
        }
    }
}

pub fn try_acquire_cross_process_transfer_lease(
    account_id: u32,
    app_id: u32,
    kind: &str,
    owner: &str,
) -> Option<CrossProcessTransferLease> {
    try_acquire_cross_process_transfer_lease_with_ttl(
        account_id,
        app_id,
        kind,
        owner,
        DEFAULT_LEASE_TTL_MS,
    )
}

fn try_acquire_cross_process_transfer_lease_with_ttl(
    account_id: u32,
    app_id: u32,
    kind: &str,
    owner: &str,
    ttl_ms: u64,
) -> Option<CrossProcessTransferLease> {
    let now_ms = now_unix_ms();
    let pid = std::process::id();
    let path = default_shared_state_path();

    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(CoordinatedState::new);
    merge_disk_into_state(state, now_ms, true);

    let conflict = state.data.active_ops.iter().any(|op| {
        op.account_id == account_id
            && op.app_id == app_id
            && op.expires_at_unix_ms > now_ms
            && (op.owner != owner || op.pid != pid)
    });
    if conflict {
        return None;
    }

    let lease_id = LEASE_ID_SEQ.fetch_add(1, Ordering::SeqCst);
    state.data.active_ops.push(ActiveOpLeaseRecord {
        account_id,
        app_id,
        kind: kind.to_string(),
        owner: owner.to_string(),
        pid,
        expires_at_unix_ms: now_ms.saturating_add(ttl_ms),
        lease_id,
    });
    state.data.updated_at_unix_ms = now_ms;
    state.last_disk_read = Some(Instant::now());
    write_shared_file_atomic(&path, &state.data);

    Some(CrossProcessTransferLease {
        account_id,
        app_id,
        owner: owner.to_string(),
        pid,
        lease_id,
        released: false,
    })
}

pub fn is_cross_process_transfer_active(
    account_id: u32,
    app_id: u32,
    ignore_owner: Option<&str>,
) -> bool {
    let now_ms = now_unix_ms();
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(CoordinatedState::new);
    merge_disk_into_state(state, now_ms, true);

    state.data.active_ops.iter().any(|op| {
        op.account_id == account_id
            && op.app_id == app_id
            && op.expires_at_unix_ms > now_ms
            && match ignore_owner {
                Some(ignored) => op.owner != ignored,
                None => true,
            }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn with_isolated_state<F: FnOnce(&Path)>(name: &str, f: F) {
        let _lock = RATE_LIMIT_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let path = std::env::temp_dir().join(format!(
            "ck_rl_unit_{}_{}.json",
            name,
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        set_shared_state_path_override(Some(path.clone()));
        set_pacer_enabled_for_tests(true);
        reset_rate_limit_state_for_tests();

        f(&path);

        reset_rate_limit_state_for_tests();
        set_shared_state_path_override(None);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_s1_token_bucket_read_vs_write_independence() {
        with_isolated_state("s1", |_path| {
            let read_sleeps = Arc::new(Mutex::new(Vec::<Duration>::new()));
            let write_sleeps = Arc::new(Mutex::new(Vec::<Duration>::new()));

            // Read burst of 2 passes with 0 sleep
            for _ in 0..2 {
                let rs = Arc::clone(&read_sleeps);
                acquire_pacing_slot_with_sleeper(DriveOpClass::Read, move |d| {
                    rs.lock().unwrap().push(d);
                })
                .expect("read burst slot");
            }
            assert!(
                read_sleeps.lock().unwrap().is_empty(),
                "first 2 read calls must not sleep"
            );

            // 3rd read call triggers ~667ms sleep (1.5 req/s)
            {
                let rs = Arc::clone(&read_sleeps);
                acquire_pacing_slot_with_sleeper(DriveOpClass::Read, move |d| {
                    rs.lock().unwrap().push(d);
                })
                .expect("3rd read slot");
            }
            let r_recorded = read_sleeps.lock().unwrap().clone();
            assert_eq!(r_recorded.len(), 1);
            assert!(
                (630..=700).contains(&r_recorded[0].as_millis()),
                "expected ~667ms read sleep, got {:?}",
                r_recorded[0]
            );

            // Write bucket is independent: burst of 2 passes with 0 sleep even though read bucket is empty
            for _ in 0..2 {
                let ws = Arc::clone(&write_sleeps);
                acquire_pacing_slot_with_sleeper(DriveOpClass::Write, move |d| {
                    ws.lock().unwrap().push(d);
                })
                .expect("write burst slot");
            }
            assert!(
                write_sleeps.lock().unwrap().is_empty(),
                "first 2 write calls must not sleep"
            );

            // 3rd write call triggers ~1000ms sleep (1.0 req/s)
            {
                let ws = Arc::clone(&write_sleeps);
                acquire_pacing_slot_with_sleeper(DriveOpClass::Write, move |d| {
                    ws.lock().unwrap().push(d);
                })
                .expect("3rd write slot");
            }
            let w_recorded = write_sleeps.lock().unwrap().clone();
            assert_eq!(w_recorded.len(), 1);
            assert!(
                (950..=1050).contains(&w_recorded[0].as_millis()),
                "expected ~1000ms write sleep, got {:?}",
                w_recorded[0]
            );
        });
    }

    #[test]
    fn test_s2_progressive_backoff_retry_after_and_success_reset() {
        with_isolated_state("s2", |path| {
            let expected = [15u64, 30, 60, 120, 240, 300, 300];
            for (idx, &exp) in expected.iter().enumerate() {
                let dto = record_rate_limit_hit(Some("rateLimitExceeded"), None, "daemon");
                assert!(dto.paused);
                assert_eq!(dto.streak, (idx + 1) as u32);
                assert!(
                    (exp.saturating_sub(1)..=exp).contains(&dto.remaining_secs),
                    "streak {} expected ~{}s, got {}s",
                    idx + 1,
                    exp,
                    dto.remaining_secs
                );
            }

            // Reset state and verify Retry-After > exponential is respected (and capped at 300s)
            reset_rate_limit_state_for_tests();
            let dto_ra = record_rate_limit_hit(Some("userRateLimitExceeded"), Some(90), "gui");
            assert_eq!(dto_ra.streak, 1);
            assert!((89..=90).contains(&dto_ra.remaining_secs));

            reset_rate_limit_state_for_tests();
            let dto_cap = record_rate_limit_hit(Some("quotaExceeded"), Some(9999), "gui");
            assert!(dto_cap.remaining_secs <= MAX_RATE_LIMIT_PAUSE_SECS);

            // Simulate expired pause on disk + record_drive_success resets streak to 0
            let expired = SharedRateLimitFile {
                schema_version: 1,
                paused_until_unix_ms: now_unix_ms().saturating_sub(1_000),
                streak: 4,
                reason: "rateLimitExceeded".to_string(),
                source: "daemon".to_string(),
                updated_at_unix_ms: now_unix_ms(),
                pending_count: 2,
                active_ops: Vec::new(),
            };
            write_shared_file_atomic(path, &expired);
            {
                let mut g = STATE.lock().unwrap();
                *g = Some(CoordinatedState::new());
            }
            record_drive_success("daemon");
            let after = current_rate_limit_status(true);
            assert!(!after.paused);
            assert_eq!(after.streak, 0);
            assert_eq!(after.pending_count, 2);

            // Next hit starts back at streak 1 (15s)
            let next_hit = record_rate_limit_hit(Some("rateLimitExceeded"), None, "daemon");
            assert_eq!(next_hit.streak, 1);
            assert!((14..=15).contains(&next_hit.remaining_secs));
        });
    }

    #[test]
    fn test_s3_cross_process_shared_file_blocks_and_clamps_future_clock() {
        with_isolated_state("s3", |path| {
            // Simulate process A writing a 45s pause directly to the shared file
            let now = now_unix_ms();
            let foreign_pause = SharedRateLimitFile {
                schema_version: 1,
                paused_until_unix_ms: now + 45_000,
                streak: 2,
                reason: "rateLimitExceeded".to_string(),
                source: "daemon".to_string(),
                updated_at_unix_ms: now,
                pending_count: 3,
                active_ops: Vec::new(),
            };
            write_shared_file_atomic(path, &foreign_pause);

            // Simulate process B with empty in-memory state
            {
                let mut g = STATE.lock().unwrap();
                *g = Some(CoordinatedState::new());
            }

            let status = current_rate_limit_status(false);
            assert!(status.paused);
            assert_eq!(status.streak, 2);
            assert_eq!(status.reason, "rateLimitExceeded");
            assert_eq!(status.pending_count, 3);
            assert!((43..=45).contains(&status.remaining_secs));

            // acquire_pacing_slot short-circuits immediately with DriveError::RateLimited
            let slept = Arc::new(AtomicBool::new(false));
            let slept_c = Arc::clone(&slept);
            let err = acquire_pacing_slot_with_sleeper(DriveOpClass::Read, move |_| {
                slept_c.store(true, Ordering::SeqCst);
            })
            .unwrap_err();
            assert!(!slept.load(Ordering::SeqCst));
            assert!(matches!(err, DriveError::RateLimited { attempts: 0, .. }));

            // Clock-jump safety clamp: paused_until 2 hours in the future must clamp to <= 300s
            let absurd_future = SharedRateLimitFile {
                schema_version: 1,
                paused_until_unix_ms: now_unix_ms() + 7_200_000,
                streak: 5,
                reason: "rateLimitExceeded".to_string(),
                source: "daemon".to_string(),
                updated_at_unix_ms: now_unix_ms() + 10,
                pending_count: 1,
                active_ops: Vec::new(),
            };
            write_shared_file_atomic(path, &absurd_future);
            {
                let mut g = STATE.lock().unwrap();
                *g = Some(CoordinatedState::new());
            }
            let clamped = current_rate_limit_status(true);
            assert!(clamped.paused);
            assert!(
                clamped.remaining_secs <= MAX_RATE_LIMIT_PAUSE_SECS,
                "expected clamp <= {}, got {}",
                MAX_RATE_LIMIT_PAUSE_SECS,
                clamped.remaining_secs
            );
        });
    }

    #[test]
    fn test_s4_cross_process_transfer_lease_exclusion_drop_and_ttl() {
        with_isolated_state("s4", |path| {
            let daemon_lease =
                try_acquire_cross_process_transfer_lease(182447275, 457140, "upload", "daemon")
                    .expect("daemon lease must succeed");

            assert!(is_cross_process_transfer_active(
                182447275,
                457140,
                Some("gui")
            ));
            assert!(!is_cross_process_transfer_active(
                182447275,
                457140,
                Some("daemon")
            ));

            // GUI cannot acquire lease for same (account, app) while daemon holds it
            assert!(
                try_acquire_cross_process_transfer_lease(182447275, 457140, "download", "gui")
                    .is_none()
            );

            // Different app is unaffected
            let other_app =
                try_acquire_cross_process_transfer_lease(182447275, 570940, "download", "gui");
            assert!(other_app.is_some());
            drop(other_app);

            // Dropping daemon lease frees it for GUI
            drop(daemon_lease);
            assert!(!is_cross_process_transfer_active(
                182447275,
                457140,
                Some("gui")
            ));
            let gui_lease =
                try_acquire_cross_process_transfer_lease(182447275, 457140, "download", "gui");
            assert!(gui_lease.is_some());
            drop(gui_lease);

            // Expired lease on disk does not block new acquisition
            let expired_file = SharedRateLimitFile {
                schema_version: 1,
                paused_until_unix_ms: 0,
                streak: 0,
                reason: String::new(),
                source: "daemon".to_string(),
                updated_at_unix_ms: now_unix_ms(),
                pending_count: 0,
                active_ops: vec![ActiveOpLeaseRecord {
                    account_id: 182447275,
                    app_id: 457140,
                    kind: "upload".to_string(),
                    owner: "daemon".to_string(),
                    pid: 999999,
                    expires_at_unix_ms: now_unix_ms().saturating_sub(5_000),
                    lease_id: 777,
                }],
            };
            write_shared_file_atomic(path, &expired_file);
            let after_ttl =
                try_acquire_cross_process_transfer_lease(182447275, 457140, "download", "gui");
            assert!(after_ttl.is_some());
        });
    }

    #[test]
    fn test_g1_token_bucket_accumulates_wait_across_concurrent_takes() {
        let mut bucket = TokenBucket::new(2.0, 1.0);
        let now = Instant::now();
        bucket.last_refill = now;
        // Consume initial burst (2 tokens)
        assert_eq!(bucket.take(now), Duration::ZERO);
        assert_eq!(bucket.take(now), Duration::ZERO);
        // 3 concurrent callers at the exact same Instant must get strictly increasing waits
        let w1 = bucket.take(now);
        let w2 = bucket.take(now);
        let w3 = bucket.take(now);
        assert!(w1 >= Duration::from_millis(950), "w1={:?}", w1);
        assert!(w2 >= w1 + Duration::from_millis(950), "w1={:?} w2={:?}", w1, w2);
        assert!(w3 >= w2 + Duration::from_millis(950), "w2={:?} w3={:?}", w2, w3);
    }
}
