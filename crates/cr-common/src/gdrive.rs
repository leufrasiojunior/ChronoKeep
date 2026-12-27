//! Shared Google Drive REST API v3 client and OAuth2 routines.
//! Includes exponential backoff with Retry-After + dispersed jitter, resumable uploads (> 4 MiB),
//! MD5 content deduplication, pagination, scoped cache invalidation, OAuth 401 singleflight refresh,
//! and deterministic duplicate resolution.

use crate::http::{
    escape_json_str, extract_json_str, parse_url, transfer_timeout_ms, url_encode, HttpResponse,
    HttpTransport, HttpTransportError, WinHttpTransport,
};
use cr_proto::md5::md5_hex;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DEFAULT_GDRIVE_CLIENT_ID: &str =
    "1072944905499-vm2v2i5dvn0a0d2o4ca36i1vge8cvbn0.apps.googleusercontent.com";
pub const DEFAULT_GDRIVE_CLIENT_SECRET: &str = "v6V3fKV_zWU7iw1DrpO1rknX";
pub const DEFAULT_GDRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive.file";

/// Files strictly above 4 MiB use Google Drive `uploadType=resumable`
/// (Google's `uploadType=multipart` enforces a 5 MB ceiling).
const RESUMABLE_UPLOAD_THRESHOLD: usize = 4 * 1024 * 1024;
const MAX_DRIVE_ATTEMPTS: usize = 5;

#[derive(Debug, Clone)]
struct CachedToken {
    token: String,
    obtained_at: Instant,
    generation: u64,
}

static TOKEN_CACHE: Mutex<Option<HashMap<PathBuf, CachedToken>>> = Mutex::new(None);
static TOKEN_REFRESH_MUTEX: Mutex<()> = Mutex::new(());
static TOKEN_GENERATION_COUNTER: AtomicU64 = AtomicU64::new(0);
static RETRY_JITTER_COUNTER: AtomicU64 = AtomicU64::new(1);

static FOLDER_CACHE: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
static FILE_CACHE: Mutex<Option<HashMap<String, DriveFileItem>>> = Mutex::new(None);
static FOLDER_CREATE_MUTEX: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveLookup<T> {
    Found(T),
    Missing,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveTokenStatus {
    Valid(String),
    NotConfigured,
    AuthExpired,
    NetworkError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriveRequestOptions {
    pub timeout_ms: u32,
    pub max_attempts: usize,
    pub base_backoff_ms: u64,
}

impl DriveRequestOptions {
    pub const fn background(timeout_ms: u32) -> Self {
        Self {
            timeout_ms,
            max_attempts: MAX_DRIVE_ATTEMPTS,
            base_backoff_ms: 750,
        }
    }

    pub const fn interactive() -> Self {
        Self {
            timeout_ms: 12_000,
            max_attempts: 2,
            base_backoff_ms: 500,
        }
    }

    pub fn probe(timeout_ms: u32) -> Self {
        Self {
            timeout_ms: timeout_ms.clamp(2_000, 8_000),
            max_attempts: 2,
            base_backoff_ms: 400,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveListStatus<T> {
    Ok(T),
    AuthExpired,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveError {
    NotConfigured(String),
    AuthExpired(String),
    RateLimited {
        status: u32,
        reason: Option<String>,
        retry_after_secs: Option<u64>,
        attempts: usize,
        detail: String,
    },
    NotFound {
        detail: String,
    },
    Http {
        status: u32,
        reason: Option<String>,
        attempts: usize,
        detail: String,
    },
    Transport {
        stage: &'static str,
        code: u32,
        attempts: usize,
        detail: String,
    },
    InvalidResponse(String),
}

impl DriveError {
    pub fn from_http(
        status: u32,
        body: &[u8],
        retry_after_secs: Option<u64>,
        attempts: usize,
    ) -> Self {
        let attempts = attempts.max(1);
        let detail = format_drive_http_diagnostic(status, body, attempts);
        let reason = extract_drive_error_reason(body);
        if status == 401 {
            Self::AuthExpired(detail)
        } else if status == 404 {
            Self::NotFound { detail }
        } else if status == 429 || (status == 403 && is_retryable_drive_error(status, body)) {
            Self::RateLimited {
                status,
                reason,
                retry_after_secs,
                attempts,
                detail,
            }
        } else {
            Self::Http {
                status,
                reason,
                attempts,
                detail,
            }
        }
    }

    pub fn from_transport(err: &HttpTransportError, attempts: usize) -> Self {
        let attempts = attempts.max(1);
        let detail = format_drive_transport_diagnostic(err, attempts);
        Self::Transport {
            stage: err.stage,
            code: err.code,
            attempts,
            detail,
        }
    }

    pub fn diagnostic(&self) -> String {
        match self {
            Self::NotConfigured(d) | Self::AuthExpired(d) | Self::InvalidResponse(d) => d.clone(),
            Self::RateLimited {
                detail,
                retry_after_secs,
                ..
            } => {
                if let Some(ra) = retry_after_secs {
                    if !detail.contains("retry_after=") {
                        return format!("{} retry_after={}s", detail, ra);
                    }
                }
                detail.clone()
            }
            Self::NotFound { detail }
            | Self::Http { detail, .. }
            | Self::Transport { detail, .. } => detail.clone(),
        }
    }

    pub fn is_auth_expired(&self) -> bool {
        matches!(self, Self::AuthExpired(_))
    }

    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound { .. })
    }
}

impl fmt::Display for DriveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.diagnostic())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveFileItem {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub size: u64,
    pub md5_checksum: Option<String>,
    pub modified_time: Option<String>,
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Pure-Rust RFC 3339 timestamp parser (`YYYY-MM-DDTHH:MM:SS[.fff](Z|+HH:MM|-HH:MM)`)
/// converting civil dates to Unix epoch seconds using Howard Hinnant's algorithm.
pub fn parse_rfc3339_to_unix_secs(rfc3339: &str) -> Option<u64> {
    let s = rfc3339.trim();
    if s.len() < 20 || !s.is_ascii() {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || (bytes[10] != b'T' && bytes[10] != b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }

    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: u32 = s[11..13].parse().ok()?;
    let minute: u32 = s[14..16].parse().ok()?;
    let second: u32 = s[17..19].parse().ok()?;

    if !(1..=12).contains(&month) {
        return None;
    }
    let max_day = days_in_month(year, month);
    if day == 0 || day > max_day {
        return None;
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let mut idx = 19usize;
    if idx < bytes.len() && bytes[idx] == b'.' {
        idx += 1;
        let frac_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == frac_start {
            return None;
        }
    }

    let tz = &s[idx..];
    let offset_secs: i64 = if tz == "Z" || tz == "z" {
        0
    } else if tz.len() == 6
        && (tz.starts_with('+') || tz.starts_with('-'))
        && tz.as_bytes()[3] == b':'
    {
        let tz_h: i64 = tz[1..3].parse().ok()?;
        let tz_m: i64 = tz[4..6].parse().ok()?;
        if tz_h > 23 || tz_m > 59 {
            return None;
        }
        let mag = tz_h * 3600 + tz_m * 60;
        if tz.starts_with('+') {
            mag
        } else {
            -mag
        }
    } else {
        return None;
    };

    // Howard Hinnant days_from_civil(year, month, day)
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if month > 2 { month - 3 } else { month + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + (doe as i64) - 719468;

    let local_secs = days
        .checked_mul(86_400)?
        .checked_add((hour as i64) * 3600 + (minute as i64) * 60 + (second as i64))?;
    let utc_secs = local_secs.checked_sub(offset_secs)?;
    if utc_secs < 0 {
        return None;
    }
    Some(utc_secs as u64)
}

pub fn classify_token_http_failure(status: u32, body: &[u8]) -> DriveTokenStatus {
    if status == 401 {
        return DriveTokenStatus::AuthExpired;
    }
    if status == 400 {
        let s = String::from_utf8_lossy(body);
        if s.contains("invalid_grant")
            || s.contains("unauthorized_client")
            || s.contains("invalid_client")
        {
            return DriveTokenStatus::AuthExpired;
        }
    }
    DriveTokenStatus::NetworkError
}

pub fn clear_folder_cache() {
    if let Ok(mut guard) = FOLDER_CACHE.lock() {
        *guard = None;
    }
    if let Ok(mut guard) = FILE_CACHE.lock() {
        *guard = None;
    }
}

pub fn invalidate_cached_folder_entry(parent_id: Option<&str>, name: &str) {
    let key = format!("{}:{}", parent_id.unwrap_or("root"), name);
    if let Ok(mut guard) = FOLDER_CACHE.lock() {
        if let Some(ref mut map) = *guard {
            map.remove(&key);
        }
    }
}

pub fn invalidate_cached_folder_by_id(folder_id: &str) {
    let prefix = format!("{}:", folder_id);
    if let Ok(mut guard) = FOLDER_CACHE.lock() {
        if let Some(ref mut map) = *guard {
            map.retain(|k, v| v != folder_id && !k.starts_with(&prefix));
        }
    }
    if let Ok(mut guard) = FILE_CACHE.lock() {
        if let Some(ref mut map) = *guard {
            map.retain(|k, _| !k.starts_with(&prefix));
        }
    }
}

pub fn invalidate_cached_file_entry(parent_id: &str, filename: &str) {
    remove_cached_file_item(parent_id, filename);
}

pub fn clear_token_cache() {
    if let Ok(mut guard) = TOKEN_CACHE.lock() {
        *guard = None;
    }
}

pub fn escape_drive_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            _ => out.push(c),
        }
    }
    out
}

fn cache_folder_entry(parent_id: Option<&str>, name: &str, folder_id: String) {
    let key = format!("{}:{}", parent_id.unwrap_or("root"), name);
    if let Ok(mut guard) = FOLDER_CACHE.lock() {
        let map = guard.get_or_insert_with(HashMap::new);
        map.insert(key, folder_id);
    }
}

pub fn get_cached_folder_entry(parent_id: Option<&str>, name: &str) -> Option<String> {
    let key = format!("{}:{}", parent_id.unwrap_or("root"), name);
    if let Ok(guard) = FOLDER_CACHE.lock() {
        if let Some(ref map) = *guard {
            return map.get(&key).cloned();
        }
    }
    None
}

fn cache_file_item(parent_id: &str, item: DriveFileItem) {
    let key = format!("{}:{}", parent_id, item.name);
    if let Ok(mut guard) = FILE_CACHE.lock() {
        let map = guard.get_or_insert_with(HashMap::new);
        map.insert(key, item);
    }
}

fn get_cached_file_item(parent_id: &str, filename: &str) -> Option<DriveFileItem> {
    let key = format!("{}:{}", parent_id, filename);
    if let Ok(guard) = FILE_CACHE.lock() {
        if let Some(ref map) = *guard {
            return map.get(&key).cloned();
        }
    }
    None
}

fn remove_cached_file_item(parent_id: &str, filename: &str) {
    let key = format!("{}:{}", parent_id, filename);
    if let Ok(mut guard) = FILE_CACHE.lock() {
        if let Some(ref mut map) = *guard {
            map.remove(&key);
        }
    }
}

fn sanitize_diagnostic_fragment(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = collapsed.to_ascii_lowercase();
    let without_bearer = if let Some(idx) = lower.find("bearer ") {
        collapsed[..idx].trim_end().to_string()
    } else {
        collapsed
    };
    let trimmed = without_bearer.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        trimmed.chars().take(max_chars).collect()
    }
}

pub fn extract_drive_error_reason(body: &[u8]) -> Option<String> {
    let val = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    let raw_reason = val
        .get("error")
        .and_then(|e| e.get("errors"))
        .and_then(|arr| arr.as_array())
        .and_then(|arr| arr.first())
        .and_then(|first| first.get("reason"))
        .and_then(|v| v.as_str())
        .or_else(|| {
            val.get("error")
                .and_then(|e| e.get("status"))
                .and_then(|v| v.as_str())
        })
        .or_else(|| val.get("error").and_then(|v| v.as_str()))?;
    let clean = sanitize_diagnostic_fragment(raw_reason, 48);
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

pub fn is_retryable_drive_error(status: u32, body: &[u8]) -> bool {
    match status {
        429 | 500 | 502 | 503 | 504 => true,
        403 => {
            if let Some(reason) = extract_drive_error_reason(body) {
                matches!(
                    reason.as_str(),
                    "rateLimitExceeded"
                        | "userRateLimitExceeded"
                        | "sharingRateLimitExceeded"
                        | "quotaExceeded"
                        | "backendError"
                )
            } else {
                let s = String::from_utf8_lossy(body);
                if s.contains("storageQuotaExceeded")
                    || s.contains("insufficientFilePermissions")
                    || s.contains("forbidden")
                {
                    return false;
                }
                s.contains("rateLimitExceeded")
                    || s.contains("userRateLimitExceeded")
                    || s.contains("sharingRateLimitExceeded")
                    || s.contains("quotaExceeded")
                    || s.contains("backendError")
            }
        }
        _ => false,
    }
}

pub fn compute_retry_delay_ms(
    attempt: usize,
    base_ms: u64,
    retry_after_secs: Option<u64>,
    jitter_seed: u64,
) -> u64 {
    let mut x = jitter_seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    let mixed = x ^ (x >> 31);

    if let Some(ra_secs) = retry_after_secs {
        let base = ra_secs.min(60).saturating_mul(1_000);
        let jitter = mixed % 751;
        base.saturating_add(jitter)
    } else {
        let scaled = base_ms.saturating_mul(1u64 << attempt.min(5)).min(30_000);
        let jitter_span = (scaled / 2).max(500);
        let jitter = mixed % (jitter_span + 1);
        scaled.saturating_add(jitter)
    }
}

fn next_jitter_seed() -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let seq = RETRY_JITTER_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut hasher = DefaultHasher::new();
    std::thread::current().id().hash(&mut hasher);
    let tid_hash = hasher.finish();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    seq.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ tid_hash ^ nanos.rotate_left(17)
}

pub fn is_rate_limited_diagnostic(diag: &str) -> bool {
    let lower = diag.to_ascii_lowercase();
    lower.contains("http=429")
        || lower.contains("ratelimitexceeded")
        || lower.contains("userratelimitexceeded")
        || lower.contains("sharingratelimitexceeded")
        || lower.contains("quotaexceeded")
}

pub fn format_drive_transport_diagnostic(err: &HttpTransportError, attempts: usize) -> String {
    format!("{} attempts={}", err.format_compact(), attempts.max(1))
}

pub fn format_drive_http_diagnostic(status: u32, body: &[u8], attempts: usize) -> String {
    let attempts = attempts.max(1);
    let reason_opt = extract_drive_error_reason(body);
    let mut message_opt: Option<String> = None;

    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(body) {
        let raw_msg = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|v| v.as_str())
            .or_else(|| {
                val.get("error")
                    .and_then(|e| e.get("errors"))
                    .and_then(|arr| arr.as_array())
                    .and_then(|arr| arr.first())
                    .and_then(|first| first.get("message"))
                    .and_then(|v| v.as_str())
            })
            .or_else(|| val.get("error_description").and_then(|v| v.as_str()));

        if let Some(m) = raw_msg {
            let clean = sanitize_diagnostic_fragment(m, 80);
            if !clean.is_empty() {
                message_opt = Some(clean);
            }
        }
    }

    if let Some(clean_reason) = reason_opt {
        format!("http={} reason={} attempts={}", status, clean_reason, attempts)
    } else if let Some(clean_msg) = message_opt {
        format!("http={} msg={} attempts={}", status, clean_msg, attempts)
    } else {
        format!("http={} attempts={}", status, attempts)
    }
}

#[derive(Clone)]
pub struct DriveClient {
    transport: Arc<dyn HttpTransport>,
    sleeper: Arc<dyn Fn(Duration) + Send + Sync>,
}

impl DriveClient {
    pub fn new_default() -> Self {
        Self {
            transport: Arc::new(WinHttpTransport),
            sleeper: Arc::new(std::thread::sleep),
        }
    }

    pub fn with_transport_and_sleeper(
        transport: Arc<dyn HttpTransport>,
        sleeper: Arc<dyn Fn(Duration) + Send + Sync>,
    ) -> Self {
        Self { transport, sleeper }
    }

    fn request_with_retry(
        &self,
        method: &str,
        host: &str,
        path: &str,
        headers: &[String],
        body: &[u8],
        opts: DriveRequestOptions,
    ) -> Result<(HttpResponse, usize), DriveError> {
        let max_attempts = opts.max_attempts.max(1);
        for attempt in 0..max_attempts {
            let attempts_used = attempt + 1;
            match self
                .transport
                .send(method, host, path, headers, body, opts.timeout_ms)
            {
                Ok(resp) => {
                    if resp.status == 401 {
                        return Ok((resp, attempts_used));
                    }
                    if is_retryable_drive_error(resp.status, &resp.body)
                        && attempt + 1 < max_attempts
                    {
                        let delay_ms = compute_retry_delay_ms(
                            attempt,
                            opts.base_backoff_ms,
                            resp.retry_after_secs,
                            next_jitter_seed(),
                        );
                        (self.sleeper)(Duration::from_millis(delay_ms));
                        continue;
                    }
                    return Ok((resp, attempts_used));
                }
                Err(err) => {
                    if attempt + 1 < max_attempts {
                        let delay_ms = compute_retry_delay_ms(
                            attempt,
                            opts.base_backoff_ms,
                            None,
                            next_jitter_seed(),
                        );
                        (self.sleeper)(Duration::from_millis(delay_ms));
                        continue;
                    }
                    return Err(DriveError::from_transport(&err, attempts_used));
                }
            }
        }
        Err(DriveError::Transport {
            stage: "unknown",
            code: 0,
            attempts: max_attempts,
            detail: format!("winhttp=0 stage=unknown attempts={}", max_attempts),
        })
    }

    pub fn refresh_access_token_detailed(
        &self,
        token_file: &Path,
        opts: DriveRequestOptions,
    ) -> Result<String, DriveError> {
        let content = fs::read_to_string(token_file).map_err(|_| {
            DriveError::NotConfigured(format!(
                "token file not found: {}",
                token_file.display()
            ))
        })?;
        let Some(refresh_token) = extract_json_str(&content, "refresh_token") else {
            return Err(DriveError::NotConfigured(
                "refresh_token missing in token file".to_string(),
            ));
        };
        if refresh_token.is_empty() {
            return Err(DriveError::NotConfigured(
                "refresh_token empty in token file".to_string(),
            ));
        }

        let body = format!(
            "client_id={}&client_secret={}&refresh_token={}&grant_type=refresh_token",
            url_encode(DEFAULT_GDRIVE_CLIENT_ID),
            url_encode(DEFAULT_GDRIVE_CLIENT_SECRET),
            url_encode(&refresh_token)
        );
        let headers = vec!["Content-Type: application/x-www-form-urlencoded".to_string()];
        let (resp, attempts) = self.request_with_retry(
            "POST",
            "oauth2.googleapis.com",
            "/token",
            &headers,
            body.as_bytes(),
            opts,
        )?;
        if resp.status != 200 {
            let diag = format_drive_http_diagnostic(resp.status, &resp.body, attempts);
            if matches!(
                classify_token_http_failure(resp.status, &resp.body),
                DriveTokenStatus::AuthExpired
            ) {
                return Err(DriveError::AuthExpired(diag));
            }
            return Err(DriveError::from_http(
                resp.status,
                &resp.body,
                resp.retry_after_secs,
                attempts,
            ));
        }
        let resp_str = String::from_utf8_lossy(&resp.body);
        extract_json_str(&resp_str, "access_token")
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                DriveError::InvalidResponse("missing access_token in OAuth response".to_string())
            })
    }

    pub fn get_access_token_detailed(
        &self,
        token_file: &Path,
        opts: DriveRequestOptions,
    ) -> Result<(String, u64), DriveError> {
        let key = token_file.to_path_buf();
        if let Ok(guard) = TOKEN_CACHE.lock() {
            if let Some(ref map) = *guard {
                if let Some(cached) = map.get(&key) {
                    if cached.obtained_at.elapsed().as_secs() < 3000 {
                        return Ok((cached.token.clone(), cached.generation));
                    }
                }
            }
        }

        let _refresh_guard = TOKEN_REFRESH_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        // Double-checked locking after acquiring TOKEN_REFRESH_MUTEX
        if let Ok(guard) = TOKEN_CACHE.lock() {
            if let Some(ref map) = *guard {
                if let Some(cached) = map.get(&key) {
                    if cached.obtained_at.elapsed().as_secs() < 3000 {
                        return Ok((cached.token.clone(), cached.generation));
                    }
                }
            }
        }

        let token = self.refresh_access_token_detailed(token_file, opts)?;
        let new_gen = TOKEN_GENERATION_COUNTER.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut guard) = TOKEN_CACHE.lock() {
            let map = guard.get_or_insert_with(HashMap::new);
            map.insert(
                key,
                CachedToken {
                    token: token.clone(),
                    obtained_at: Instant::now(),
                    generation: new_gen,
                },
            );
        }
        Ok((token, new_gen))
    }

    fn refresh_token_if_generation_matches(
        &self,
        token_file: &Path,
        failed_gen: u64,
        opts: DriveRequestOptions,
    ) -> Result<(String, u64), DriveError> {
        let key = token_file.to_path_buf();
        let _refresh_guard = TOKEN_REFRESH_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        if let Ok(guard) = TOKEN_CACHE.lock() {
            if let Some(ref map) = *guard {
                if let Some(cached) = map.get(&key) {
                    if cached.generation > failed_gen
                        && cached.obtained_at.elapsed().as_secs() < 3000
                    {
                        return Ok((cached.token.clone(), cached.generation));
                    }
                }
            }
        }

        if let Ok(mut guard) = TOKEN_CACHE.lock() {
            if let Some(ref mut map) = *guard {
                map.remove(&key);
            }
        }

        let token = self.refresh_access_token_detailed(token_file, opts)?;
        let new_gen = TOKEN_GENERATION_COUNTER.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut guard) = TOKEN_CACHE.lock() {
            let map = guard.get_or_insert_with(HashMap::new);
            map.insert(
                key,
                CachedToken {
                    token: token.clone(),
                    obtained_at: Instant::now(),
                    generation: new_gen,
                },
            );
        }
        Ok((token, new_gen))
    }

    pub fn run_with_auth_retry<T, F>(
        &self,
        token_file: &Path,
        opts: DriveRequestOptions,
        op: F,
    ) -> Result<T, DriveError>
    where
        F: Fn(&str) -> Result<T, DriveError>,
    {
        let (token, gen) = self.get_access_token_detailed(token_file, opts)?;
        match op(&token) {
            Err(DriveError::AuthExpired(_)) => {
                let (new_token, _new_gen) =
                    self.refresh_token_if_generation_matches(token_file, gen, opts)?;
                op(&new_token)
            }
            other => other,
        }
    }

    pub fn find_all_drive_folders_detailed(
        &self,
        access_token: &str,
        name: &str,
        parent_id: Option<&str>,
        opts: DriveRequestOptions,
    ) -> Result<Vec<DriveFileItem>, DriveError> {
        let auth_hdr = vec![format!("Authorization: Bearer {}", access_token)];
        let mut all_raw = Vec::new();
        let mut page_token: Option<String> = None;

        for _ in 0..25 {
            let path =
                build_find_folders_by_name_query_path(name, parent_id, page_token.as_deref());
            let (resp, attempts) =
                self.request_with_retry("GET", "www.googleapis.com", &path, &auth_hdr, &[], opts)?;
            if resp.status != 200 {
                if resp.status == 404 || resp.status == 400 {
                    invalidate_cached_folder_entry(parent_id, name);
                    if let Some(pid) = parent_id {
                        invalidate_cached_folder_by_id(pid);
                    }
                }
                return Err(DriveError::from_http(
                    resp.status,
                    &resp.body,
                    resp.retry_after_secs,
                    attempts,
                ));
            }

            let s = String::from_utf8_lossy(&resp.body);
            all_raw.extend(parse_drive_file_list(&s));

            match extract_json_str(&s, "nextPageToken").filter(|t| !t.is_empty()) {
                Some(next) => page_token = Some(next),
                None => break,
            }
        }

        let mut deduped = Vec::with_capacity(all_raw.len());
        let mut seen_ids: HashSet<String> = HashSet::new();
        let mut cached_first = false;

        for item in all_raw {
            if item.mime_type == "application/vnd.google-apps.folder"
                && !item.id.is_empty()
                && seen_ids.insert(item.id.clone())
            {
                if !cached_first {
                    cached_first = true;
                    cache_folder_entry(parent_id, name, item.id.clone());
                }
                deduped.push(item);
            }
        }

        Ok(deduped)
    }

    pub fn find_drive_folder_detailed(
        &self,
        access_token: &str,
        name: &str,
        parent_id: Option<&str>,
        opts: DriveRequestOptions,
    ) -> Result<Option<String>, DriveError> {
        if let Some(id) = get_cached_folder_entry(parent_id, name) {
            return Ok(Some(id));
        }

        let parent_clause = match parent_id {
            Some(pid) => format!("'{}' in parents", escape_drive_query(pid)),
            None => "'root' in parents".to_string(),
        };
        let q = format!(
            "name='{}' and mimeType='application/vnd.google-apps.folder' and trashed=false and {}",
            escape_drive_query(name),
            parent_clause
        );
        let path = format!(
            "/drive/v3/files?q={}&orderBy={}&fields=files(id,name,mimeType)&pageSize=10",
            url_encode(&q),
            url_encode("createdTime")
        );
        let auth_hdr = vec![format!("Authorization: Bearer {}", access_token)];
        let (resp, attempts) =
            self.request_with_retry("GET", "www.googleapis.com", &path, &auth_hdr, &[], opts)?;

        if resp.status != 200 {
            if resp.status == 404 || resp.status == 400 {
                invalidate_cached_folder_entry(parent_id, name);
                if let Some(pid) = parent_id {
                    invalidate_cached_folder_by_id(pid);
                }
            }
            return Err(DriveError::from_http(
                resp.status,
                &resp.body,
                resp.retry_after_secs,
                attempts,
            ));
        }

        let s = String::from_utf8_lossy(&resp.body);
        let items = parse_drive_file_list(&s);
        if let Some(first) = items.first() {
            if !first.id.is_empty() {
                cache_folder_entry(parent_id, name, first.id.clone());
                return Ok(Some(first.id.clone()));
            }
        }
        Ok(None)
    }

    pub fn find_or_create_drive_folder_detailed(
        &self,
        access_token: &str,
        name: &str,
        parent_id: Option<&str>,
        opts: DriveRequestOptions,
    ) -> Result<String, DriveError> {
        if let Some(id) = get_cached_folder_entry(parent_id, name) {
            return Ok(id);
        }

        let _create_guard = FOLDER_CREATE_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        if let Some(id) = self.find_drive_folder_detailed(access_token, name, parent_id, opts)? {
            return Ok(id);
        }

        let safe_name = escape_json_str(name);
        let meta = match parent_id {
            Some(pid) => format!(
                "{{\"name\":\"{}\",\"mimeType\":\"application/vnd.google-apps.folder\",\"parents\":[\"{}\"]}}",
                safe_name,
                escape_json_str(pid)
            ),
            None => format!(
                "{{\"name\":\"{}\",\"mimeType\":\"application/vnd.google-apps.folder\"}}",
                safe_name
            ),
        };
        let headers = vec![
            format!("Authorization: Bearer {}", access_token),
            "Content-Type: application/json; charset=UTF-8".to_string(),
        ];
        let (resp, attempts) = self.request_with_retry(
            "POST",
            "www.googleapis.com",
            "/drive/v3/files?fields=id",
            &headers,
            meta.as_bytes(),
            opts,
        )?;

        if (200..300).contains(&resp.status) {
            let s = String::from_utf8_lossy(&resp.body);
            if let Some(id) = extract_json_str(&s, "id").filter(|i| !i.is_empty()) {
                cache_folder_entry(parent_id, name, id.clone());
                return Ok(id);
            }
            return Err(DriveError::InvalidResponse(format!(
                "missing id in folder creation response for '{}'",
                name
            )));
        }

        if resp.status == 404 || resp.status == 400 {
            invalidate_cached_folder_entry(parent_id, name);
            if let Some(pid) = parent_id {
                invalidate_cached_folder_by_id(pid);
            }
        }
        Err(DriveError::from_http(
            resp.status,
            &resp.body,
            resp.retry_after_secs,
            attempts,
        ))
    }

    pub fn list_drive_folders_detailed(
        &self,
        access_token: &str,
        parent_id: &str,
        opts: DriveRequestOptions,
    ) -> Result<Vec<DriveFileItem>, DriveError> {
        let auth_hdr = vec![format!("Authorization: Bearer {}", access_token)];
        let mut all_raw = Vec::new();
        let mut page_token: Option<String> = None;

        for _ in 0..25 {
            let path = build_list_folders_query_path(parent_id, page_token.as_deref());
            let (resp, attempts) =
                self.request_with_retry("GET", "www.googleapis.com", &path, &auth_hdr, &[], opts)?;
            if resp.status != 200 {
                if resp.status == 404 || resp.status == 400 {
                    invalidate_cached_folder_by_id(parent_id);
                }
                return Err(DriveError::from_http(
                    resp.status,
                    &resp.body,
                    resp.retry_after_secs,
                    attempts,
                ));
            }

            let s = String::from_utf8_lossy(&resp.body);
            all_raw.extend(parse_drive_file_list(&s));

            match extract_json_str(&s, "nextPageToken").filter(|t| !t.is_empty()) {
                Some(next) => page_token = Some(next),
                None => break,
            }
        }

        let mut deduped = Vec::with_capacity(all_raw.len());
        let mut seen_folders: HashSet<String> = HashSet::new();

        for item in all_raw {
            if item.mime_type == "application/vnd.google-apps.folder"
                && seen_folders.insert(item.name.clone())
            {
                cache_folder_entry(Some(parent_id), &item.name, item.id.clone());
                deduped.push(item);
            }
        }

        Ok(deduped)
    }

    pub fn list_drive_folders_all_detailed(
        &self,
        access_token: &str,
        parent_id: &str,
        opts: DriveRequestOptions,
    ) -> Result<Vec<DriveFileItem>, DriveError> {
        let auth_hdr = vec![format!("Authorization: Bearer {}", access_token)];
        let mut all_raw = Vec::new();
        let mut page_token: Option<String> = None;

        for _ in 0..25 {
            let path = build_list_folders_query_path(parent_id, page_token.as_deref());
            let (resp, attempts) =
                self.request_with_retry("GET", "www.googleapis.com", &path, &auth_hdr, &[], opts)?;
            if resp.status != 200 {
                if resp.status == 404 || resp.status == 400 {
                    invalidate_cached_folder_by_id(parent_id);
                }
                return Err(DriveError::from_http(
                    resp.status,
                    &resp.body,
                    resp.retry_after_secs,
                    attempts,
                ));
            }

            let s = String::from_utf8_lossy(&resp.body);
            all_raw.extend(parse_drive_file_list(&s));

            match extract_json_str(&s, "nextPageToken").filter(|t| !t.is_empty()) {
                Some(next) => page_token = Some(next),
                None => break,
            }
        }

        let mut deduped = Vec::with_capacity(all_raw.len());
        let mut seen_ids: HashSet<String> = HashSet::new();
        let mut cached_names: HashSet<String> = HashSet::new();

        for item in all_raw {
            if item.mime_type == "application/vnd.google-apps.folder"
                && !item.id.is_empty()
                && seen_ids.insert(item.id.clone())
            {
                if cached_names.insert(item.name.clone()) {
                    cache_folder_entry(Some(parent_id), &item.name, item.id.clone());
                }
                deduped.push(item);
            }
        }

        Ok(deduped)
    }

    pub fn list_drive_files_detailed(
        &self,
        access_token: &str,
        parent_id: &str,
        opts: DriveRequestOptions,
        allow_duplicate_cleanup: bool,
    ) -> Result<Vec<DriveFileItem>, DriveError> {
        let q = format!(
            "'{}' in parents and trashed=false",
            escape_drive_query(parent_id)
        );
        let auth_hdr = vec![format!("Authorization: Bearer {}", access_token)];
        let mut all_raw = Vec::new();
        let mut page_token: Option<String> = None;

        for _ in 0..25 {
            let mut path = format!(
                "/drive/v3/files?q={}&orderBy={}&fields=nextPageToken,files(id,name,mimeType,size,md5Checksum,modifiedTime)&pageSize=1000",
                url_encode(&q),
                url_encode("modifiedTime desc")
            );
            if let Some(ref pt) = page_token {
                path.push_str("&pageToken=");
                path.push_str(&url_encode(pt));
            }

            let (resp, attempts) =
                self.request_with_retry("GET", "www.googleapis.com", &path, &auth_hdr, &[], opts)?;
            if resp.status != 200 {
                if resp.status == 404 || resp.status == 400 {
                    invalidate_cached_folder_by_id(parent_id);
                }
                return Err(DriveError::from_http(
                    resp.status,
                    &resp.body,
                    resp.retry_after_secs,
                    attempts,
                ));
            }

            let s = String::from_utf8_lossy(&resp.body);
            all_raw.extend(parse_drive_file_list(&s));

            match extract_json_str(&s, "nextPageToken").filter(|t| !t.is_empty()) {
                Some(next) => page_token = Some(next),
                None => break,
            }
        }

        let mut deduped = Vec::with_capacity(all_raw.len());
        let mut seen_files: HashSet<String> = HashSet::new();
        let mut seen_folders: HashSet<String> = HashSet::new();

        for item in all_raw {
            if item.mime_type == "application/vnd.google-apps.folder" {
                if seen_folders.insert(item.name.clone()) {
                    cache_folder_entry(Some(parent_id), &item.name, item.id.clone());
                    deduped.push(item);
                }
            } else if seen_files.insert(item.name.clone()) {
                cache_file_item(parent_id, item.clone());
                deduped.push(item);
            } else if allow_duplicate_cleanup {
                let _ = self.delete_drive_file_by_id_detailed(
                    access_token,
                    &item.id,
                    DriveRequestOptions::background(20_000),
                );
            }
        }

        Ok(deduped)
    }

    pub fn download_drive_file_detailed(
        &self,
        access_token: &str,
        file_id: &str,
        opts: DriveRequestOptions,
    ) -> Result<Vec<u8>, DriveError> {
        let path = format!("/drive/v3/files/{}?alt=media", url_encode(file_id));
        let auth_hdr = vec![format!("Authorization: Bearer {}", access_token)];
        let (resp, attempts) =
            self.request_with_retry("GET", "www.googleapis.com", &path, &auth_hdr, &[], opts)?;
        if resp.status == 200 {
            return Ok(resp.body);
        }
        Err(DriveError::from_http(
            resp.status,
            &resp.body,
            resp.retry_after_secs,
            attempts,
        ))
    }

    fn verify_cached_file_still_live_detailed(
        &self,
        access_token: &str,
        file_id: &str,
        opts: DriveRequestOptions,
    ) -> Result<Option<DriveFileItem>, DriveError> {
        let path = format!(
            "/drive/v3/files/{}?fields=id,name,mimeType,size,md5Checksum,modifiedTime,trashed",
            url_encode(file_id)
        );
        let auth_hdr = vec![format!("Authorization: Bearer {}", access_token)];
        let (resp, attempts) =
            self.request_with_retry("GET", "www.googleapis.com", &path, &auth_hdr, &[], opts)?;
        if resp.status == 404 {
            return Ok(None);
        }
        if resp.status != 200 {
            return Err(DriveError::from_http(
                resp.status,
                &resp.body,
                resp.retry_after_secs,
                attempts,
            ));
        }
        let s = String::from_utf8_lossy(&resp.body);
        if s.contains("\"trashed\": true") || s.contains("\"trashed\":true") {
            return Ok(None);
        }
        let Some(id) = extract_json_str(&s, "id") else {
            return Err(DriveError::InvalidResponse(
                "missing id in file metadata verification".to_string(),
            ));
        };
        let name = extract_json_str(&s, "name").unwrap_or_default();
        let mime_type = extract_json_str(&s, "mimeType").unwrap_or_default();
        let size: u64 = extract_json_str(&s, "size")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let md5_checksum = extract_json_str(&s, "md5Checksum");
        let modified_time = extract_json_str(&s, "modifiedTime");
        Ok(Some(DriveFileItem {
            id,
            name,
            mime_type,
            size,
            md5_checksum,
            modified_time,
        }))
    }

    pub fn find_drive_file_in_folder_detailed(
        &self,
        access_token: &str,
        parent_id: &str,
        filename: &str,
        opts: DriveRequestOptions,
        allow_duplicate_cleanup: bool,
    ) -> Result<Option<(DriveFileItem, bool)>, DriveError> {
        if let Some(cached) = get_cached_file_item(parent_id, filename) {
            return Ok(Some((cached, true)));
        }

        let q = format!(
            "name='{}' and '{}' in parents and mimeType!='application/vnd.google-apps.folder' and trashed=false",
            escape_drive_query(filename),
            escape_drive_query(parent_id)
        );
        let search_path = format!(
            "/drive/v3/files?q={}&orderBy={}&fields=files(id,name,mimeType,size,md5Checksum,modifiedTime)&pageSize=10",
            url_encode(&q),
            url_encode("modifiedTime desc")
        );
        let auth_hdr = vec![format!("Authorization: Bearer {}", access_token)];
        let (resp, attempts) = self.request_with_retry(
            "GET",
            "www.googleapis.com",
            &search_path,
            &auth_hdr,
            &[],
            opts,
        )?;

        if resp.status != 200 {
            if resp.status == 404 || resp.status == 400 {
                invalidate_cached_folder_by_id(parent_id);
            }
            return Err(DriveError::from_http(
                resp.status,
                &resp.body,
                resp.retry_after_secs,
                attempts,
            ));
        }

        let s = String::from_utf8_lossy(&resp.body);
        let items = parse_drive_file_list(&s);
        if items.is_empty() {
            return Ok(None);
        }

        let newest = items[0].clone();
        if allow_duplicate_cleanup {
            for dup in items.iter().skip(1) {
                let _ = self.delete_drive_file_by_id_detailed(
                    access_token,
                    &dup.id,
                    DriveRequestOptions::background(20_000),
                );
            }
        }
        cache_file_item(parent_id, newest.clone());
        Ok(Some((newest, false)))
    }

    fn upload_multipart_small_detailed(
        &self,
        access_token: &str,
        parent_id: &str,
        filename: &str,
        existing_id: Option<&str>,
        data: &[u8],
        local_md5: &str,
        opts: DriveRequestOptions,
    ) -> Result<DriveFileItem, DriveError> {
        let boundary = "chronokeep_multipart_boundary_99182";
        let safe_name = escape_json_str(filename);
        let safe_parent = escape_json_str(parent_id);
        let meta_json = if existing_id.is_some() {
            format!("{{\"name\":\"{}\"}}", safe_name)
        } else {
            format!(
                "{{\"name\":\"{}\",\"parents\":[\"{}\"]}}",
                safe_name, safe_parent
            )
        };

        let mut body = Vec::with_capacity(meta_json.len() + data.len() + 256);
        body.extend_from_slice(
            format!(
                "--{}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{}\r\n--{}\r\nContent-Type: application/octet-stream\r\n\r\n",
                boundary, meta_json, boundary
            )
            .as_bytes(),
        );
        body.extend_from_slice(data);
        body.extend_from_slice(format!("\r\n--{}--\r\n", boundary).as_bytes());

        let (method, upload_path) = match existing_id {
            Some(id) => (
                "PATCH",
                format!(
                    "/upload/drive/v3/files/{}?uploadType=multipart&fields=id,size,md5Checksum",
                    url_encode(id)
                ),
            ),
            None => (
                "POST",
                "/upload/drive/v3/files?uploadType=multipart&fields=id,size,md5Checksum".to_string(),
            ),
        };

        let headers = vec![
            format!("Authorization: Bearer {}", access_token),
            format!("Content-Type: multipart/related; boundary={}", boundary),
        ];

        let (resp, attempts) = self.request_with_retry(
            method,
            "www.googleapis.com",
            &upload_path,
            &headers,
            &body,
            opts,
        )?;

        if (200..300).contains(&resp.status) {
            let s = String::from_utf8_lossy(&resp.body);
            let id = extract_json_str(&s, "id")
                .or_else(|| existing_id.map(|e| e.to_string()))
                .unwrap_or_default();
            let item = DriveFileItem {
                id,
                name: filename.to_string(),
                mime_type: "application/octet-stream".to_string(),
                size: data.len() as u64,
                md5_checksum: Some(local_md5.to_string()),
                modified_time: None,
            };
            if !item.id.is_empty() {
                cache_file_item(parent_id, item.clone());
            }
            return Ok(item);
        }

        Err(DriveError::from_http(
            resp.status,
            &resp.body,
            resp.retry_after_secs,
            attempts,
        ))
    }

    fn upload_resumable_large_detailed(
        &self,
        access_token: &str,
        parent_id: &str,
        filename: &str,
        existing_id: Option<&str>,
        data: &[u8],
        local_md5: &str,
        opts: DriveRequestOptions,
    ) -> Result<DriveFileItem, DriveError> {
        let safe_name = escape_json_str(filename);
        let safe_parent = escape_json_str(parent_id);
        let meta_json = if existing_id.is_some() {
            format!("{{\"name\":\"{}\"}}", safe_name)
        } else {
            format!(
                "{{\"name\":\"{}\",\"parents\":[\"{}\"]}}",
                safe_name, safe_parent
            )
        };

        let (method, init_path) = match existing_id {
            Some(id) => (
                "PATCH",
                format!(
                    "/upload/drive/v3/files/{}?uploadType=resumable&fields=id,size,md5Checksum",
                    url_encode(id)
                ),
            ),
            None => (
                "POST",
                "/upload/drive/v3/files?uploadType=resumable&fields=id,size,md5Checksum".to_string(),
            ),
        };

        let init_headers = vec![
            format!("Authorization: Bearer {}", access_token),
            "Content-Type: application/json; charset=UTF-8".to_string(),
            "X-Upload-Content-Type: application/octet-stream".to_string(),
            format!("X-Upload-Content-Length: {}", data.len()),
        ];

        let init_opts = DriveRequestOptions {
            timeout_ms: opts.timeout_ms.min(30_000),
            ..opts
        };
        let (init_resp, init_attempts) = self.request_with_retry(
            method,
            "www.googleapis.com",
            &init_path,
            &init_headers,
            meta_json.as_bytes(),
            init_opts,
        )?;

        if !(200..300).contains(&init_resp.status) {
            return Err(DriveError::from_http(
                init_resp.status,
                &init_resp.body,
                init_resp.retry_after_secs,
                init_attempts,
            ));
        }

        let Some(session_url) = init_resp.location else {
            return Err(DriveError::InvalidResponse(
                "missing Location header in resumable upload init response".to_string(),
            ));
        };
        let Some((upload_host, upload_path)) = parse_url(&session_url) else {
            return Err(DriveError::InvalidResponse(
                "invalid Location URL in resumable upload init response".to_string(),
            ));
        };

        let put_headers = vec!["Content-Type: application/octet-stream".to_string()];
        let (put_resp, put_attempts) = self.request_with_retry(
            "PUT",
            &upload_host,
            &upload_path,
            &put_headers,
            data,
            opts,
        )?;

        if (200..300).contains(&put_resp.status) {
            let s = String::from_utf8_lossy(&put_resp.body);
            let id = extract_json_str(&s, "id")
                .or_else(|| existing_id.map(|e| e.to_string()))
                .unwrap_or_default();
            let item = DriveFileItem {
                id,
                name: filename.to_string(),
                mime_type: "application/octet-stream".to_string(),
                size: data.len() as u64,
                md5_checksum: Some(local_md5.to_string()),
                modified_time: None,
            };
            if !item.id.is_empty() {
                cache_file_item(parent_id, item.clone());
            }
            return Ok(item);
        }

        Err(DriveError::from_http(
            put_resp.status,
            &put_resp.body,
            put_resp.retry_after_secs,
            put_attempts,
        ))
    }

    pub fn upload_file_detailed_with_options(
        &self,
        access_token: &str,
        parent_id: &str,
        filename: &str,
        data: &[u8],
        known_existing: Option<Option<DriveFileItem>>,
        opts: DriveRequestOptions,
    ) -> Result<DriveFileItem, DriveError> {
        let local_md5 = md5_hex(data);
        let meta_opts = DriveRequestOptions {
            timeout_ms: opts.timeout_ms.min(20_000),
            ..opts
        };

        let existing_id = match known_existing {
            Some(Some(meta)) => {
                let hash_matches = meta.size == data.len() as u64
                    && meta
                        .md5_checksum
                        .as_deref()
                        .map(|m| m.eq_ignore_ascii_case(&local_md5))
                        .unwrap_or(false);
                if hash_matches {
                    return Ok(meta);
                }
                Some(meta.id)
            }
            Some(None) => None,
            None => {
                match self.find_drive_file_in_folder_detailed(
                    access_token,
                    parent_id,
                    filename,
                    meta_opts,
                    true,
                )? {
                    Some((meta, from_cache)) => {
                        let hash_matches = meta.size == data.len() as u64
                            && meta
                                .md5_checksum
                                .as_deref()
                                .map(|m| m.eq_ignore_ascii_case(&local_md5))
                                .unwrap_or(false);

                        if hash_matches {
                            if !from_cache {
                                return Ok(meta);
                            }
                            match self.verify_cached_file_still_live_detailed(
                                access_token,
                                &meta.id,
                                meta_opts,
                            )? {
                                Some(live) => {
                                    let still_same = live.size == data.len() as u64
                                        && live
                                            .md5_checksum
                                            .as_deref()
                                            .map(|m| m.eq_ignore_ascii_case(&local_md5))
                                            .unwrap_or(false);
                                    cache_file_item(parent_id, live.clone());
                                    if still_same {
                                        return Ok(live);
                                    }
                                    Some(live.id)
                                }
                                None => {
                                    invalidate_cached_file_entry(parent_id, filename);
                                    None
                                }
                            }
                        } else {
                            Some(meta.id)
                        }
                    }
                    None => None,
                }
            }
        };

        let use_resumable = data.len() > RESUMABLE_UPLOAD_THRESHOLD;
        let first_try = if use_resumable {
            self.upload_resumable_large_detailed(
                access_token,
                parent_id,
                filename,
                existing_id.as_deref(),
                data,
                &local_md5,
                opts,
            )
        } else {
            self.upload_multipart_small_detailed(
                access_token,
                parent_id,
                filename,
                existing_id.as_deref(),
                data,
                &local_md5,
                opts,
            )
        };

        match first_try {
            Ok(item) => Ok(item),
            Err(DriveError::NotFound { .. }) if existing_id.is_some() => {
                // Stale file_id -> invalidate only this file entry and retry via POST
                invalidate_cached_file_entry(parent_id, filename);
                let second_try = if use_resumable {
                    self.upload_resumable_large_detailed(
                        access_token,
                        parent_id,
                        filename,
                        None,
                        data,
                        &local_md5,
                        opts,
                    )
                } else {
                    self.upload_multipart_small_detailed(
                        access_token,
                        parent_id,
                        filename,
                        None,
                        data,
                        &local_md5,
                        opts,
                    )
                };
                if let Err(DriveError::NotFound { .. }) = second_try {
                    invalidate_cached_folder_by_id(parent_id);
                }
                second_try
            }
            Err(err @ DriveError::NotFound { .. }) => {
                invalidate_cached_folder_by_id(parent_id);
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    pub fn upload_file_detailed(
        &self,
        access_token: &str,
        parent_id: &str,
        filename: &str,
        data: &[u8],
        known_existing: Option<Option<DriveFileItem>>,
    ) -> Result<DriveFileItem, DriveError> {
        let timeout = transfer_timeout_ms(data.len());
        self.upload_file_detailed_with_options(
            access_token,
            parent_id,
            filename,
            data,
            known_existing,
            DriveRequestOptions::background(timeout),
        )
    }

    fn delete_drive_file_by_id_detailed(
        &self,
        access_token: &str,
        file_id: &str,
        opts: DriveRequestOptions,
    ) -> Result<(), DriveError> {
        let path = format!("/drive/v3/files/{}", url_encode(file_id));
        let auth_hdr = vec![format!("Authorization: Bearer {}", access_token)];
        let (resp, attempts) =
            self.request_with_retry("DELETE", "www.googleapis.com", &path, &auth_hdr, &[], opts)?;
        if (200..300).contains(&resp.status) || resp.status == 404 {
            return Ok(());
        }
        Err(DriveError::from_http(
            resp.status,
            &resp.body,
            resp.retry_after_secs,
            attempts,
        ))
    }

    pub fn delete_drive_file_in_folder_detailed(
        &self,
        access_token: &str,
        parent_id: &str,
        filename: &str,
    ) -> Result<(), DriveError> {
        invalidate_cached_file_entry(parent_id, filename);
        let q = format!(
            "name='{}' and '{}' in parents and mimeType!='application/vnd.google-apps.folder' and trashed=false",
            escape_drive_query(filename),
            escape_drive_query(parent_id)
        );
        let search_path = format!(
            "/drive/v3/files?q={}&fields=files(id,name)&pageSize=20",
            url_encode(&q)
        );
        let auth_hdr = vec![format!("Authorization: Bearer {}", access_token)];
        let opts = DriveRequestOptions::background(20_000);
        let (resp, attempts) = self.request_with_retry(
            "GET",
            "www.googleapis.com",
            &search_path,
            &auth_hdr,
            &[],
            opts,
        )?;
        if resp.status != 200 {
            if resp.status == 404 || resp.status == 400 {
                invalidate_cached_folder_by_id(parent_id);
            }
            return Err(DriveError::from_http(
                resp.status,
                &resp.body,
                resp.retry_after_secs,
                attempts,
            ));
        }

        let s = String::from_utf8_lossy(&resp.body);
        let items = parse_drive_file_list(&s);
        for item in items {
            self.delete_drive_file_by_id_detailed(access_token, &item.id, opts)?;
        }
        Ok(())
    }
}

fn map_drive_error_to_list_status<T>(err: DriveError) -> DriveListStatus<T> {
    match err {
        DriveError::AuthExpired(_) => {
            clear_token_cache();
            DriveListStatus::AuthExpired
        }
        other => DriveListStatus::Error(other.diagnostic()),
    }
}

fn map_drive_error_to_token_status(err: DriveError) -> DriveTokenStatus {
    match err {
        DriveError::NotConfigured(_) => DriveTokenStatus::NotConfigured,
        DriveError::AuthExpired(_) => {
            clear_token_cache();
            DriveTokenStatus::AuthExpired
        }
        _ => DriveTokenStatus::NetworkError,
    }
}

pub fn get_access_token_checked_with_options(
    token_file: &Path,
    opts: DriveRequestOptions,
) -> DriveTokenStatus {
    let client = DriveClient::new_default();
    match client.get_access_token_detailed(token_file, opts) {
        Ok((tok, _)) => DriveTokenStatus::Valid(tok),
        Err(err) => map_drive_error_to_token_status(err),
    }
}

pub fn get_access_token_checked(token_file: &Path) -> DriveTokenStatus {
    get_access_token_checked_with_options(token_file, DriveRequestOptions::background(20_000))
}

pub fn refresh_access_token(token_file: &Path) -> Option<String> {
    let client = DriveClient::new_default();
    match client.refresh_access_token_detailed(token_file, DriveRequestOptions::background(20_000))
    {
        Ok(tok) => Some(tok),
        Err(DriveError::AuthExpired(_)) => {
            clear_token_cache();
            None
        }
        Err(_) => None,
    }
}

pub fn get_valid_access_token(token_file: &Path) -> Option<String> {
    match get_access_token_checked(token_file) {
        DriveTokenStatus::Valid(token) => Some(token),
        _ => None,
    }
}

pub fn exchange_code_for_tokens(code: &str, redirect_uri: &str) -> Option<String> {
    let client = DriveClient::new_default();
    let body = format!(
        "code={}&client_id={}&client_secret={}&redirect_uri={}&grant_type=authorization_code",
        url_encode(code),
        url_encode(DEFAULT_GDRIVE_CLIENT_ID),
        url_encode(DEFAULT_GDRIVE_CLIENT_SECRET),
        url_encode(redirect_uri)
    );
    let headers = vec!["Content-Type: application/x-www-form-urlencoded".to_string()];
    let (resp, _) = client
        .request_with_retry(
            "POST",
            "oauth2.googleapis.com",
            "/token",
            &headers,
            body.as_bytes(),
            DriveRequestOptions::background(20_000),
        )
        .ok()?;
    if resp.status != 200 {
        return None;
    }
    String::from_utf8(resp.body).ok()
}

pub(crate) fn build_find_folders_by_name_query_path(
    name: &str,
    parent_id: Option<&str>,
    page_token: Option<&str>,
) -> String {
    let parent_clause = match parent_id {
        Some(pid) => format!("'{}' in parents", escape_drive_query(pid)),
        None => "'root' in parents".to_string(),
    };
    let q = format!(
        "name='{}' and mimeType='application/vnd.google-apps.folder' and trashed=false and {}",
        escape_drive_query(name),
        parent_clause
    );
    let mut path = format!(
        "/drive/v3/files?q={}&orderBy={}&fields=nextPageToken,files(id,name,mimeType)&pageSize=100",
        url_encode(&q),
        url_encode("createdTime")
    );
    if let Some(pt) = page_token.filter(|t| !t.is_empty()) {
        path.push_str("&pageToken=");
        path.push_str(&url_encode(pt));
    }
    path
}

/// Paginated lookup returning ALL non-trashed folders matching `name` under `parent_id`
/// (deduplicated by `item.id`, preserving duplicate folders with distinct IDs).
/// Ordered by `createdTime` ascending so the oldest canonical folder appears first.
pub fn find_all_drive_folders_status_with_options(
    access_token: &str,
    name: &str,
    parent_id: Option<&str>,
    opts: DriveRequestOptions,
) -> DriveListStatus<Vec<DriveFileItem>> {
    let client = DriveClient::new_default();
    match client.find_all_drive_folders_detailed(access_token, name, parent_id, opts) {
        Ok(items) => DriveListStatus::Ok(items),
        Err(err) => map_drive_error_to_list_status(err),
    }
}

/// Deterministic folder lookup returning typed status (`Ok(Some(id))`, `Ok(None)`,
/// `AuthExpired`, or `Error(diag)`). Orders by `createdTime` ascending so duplicate folders
/// converge on the oldest canonical folder.
pub fn find_drive_folder_status_with_options(
    access_token: &str,
    name: &str,
    parent_id: Option<&str>,
    opts: DriveRequestOptions,
) -> DriveListStatus<Option<String>> {
    let client = DriveClient::new_default();
    match client.find_drive_folder_detailed(access_token, name, parent_id, opts) {
        Ok(id_opt) => DriveListStatus::Ok(id_opt),
        Err(err) => map_drive_error_to_list_status(err),
    }
}

/// Deterministic folder lookup returning typed status (`Ok(Some(id))`, `Ok(None)`,
/// `AuthExpired`, or `Error(diag)`). Orders by `createdTime` ascending so duplicate folders
/// converge on the oldest canonical folder.
pub fn find_drive_folder_status(
    access_token: &str,
    name: &str,
    parent_id: Option<&str>,
) -> DriveListStatus<Option<String>> {
    find_drive_folder_status_with_options(
        access_token,
        name,
        parent_id,
        DriveRequestOptions::background(20_000),
    )
}

/// Deterministic folder lookup: orders by `createdTime` ascending so if two PCs
/// concurrently created duplicate folders, both converge on the oldest canonical folder.
pub fn find_drive_folder_checked(
    access_token: &str,
    name: &str,
    parent_id: Option<&str>,
) -> DriveLookup<String> {
    match find_drive_folder_status(access_token, name, parent_id) {
        DriveListStatus::Ok(Some(id)) => DriveLookup::Found(id),
        DriveListStatus::Ok(None) => DriveLookup::Missing,
        DriveListStatus::AuthExpired | DriveListStatus::Error(_) => DriveLookup::Error,
    }
}

pub fn find_drive_folder(
    access_token: &str,
    name: &str,
    parent_id: Option<&str>,
) -> Option<String> {
    match find_drive_folder_checked(access_token, name, parent_id) {
        DriveLookup::Found(id) => Some(id),
        DriveLookup::Missing | DriveLookup::Error => None,
    }
}

pub fn find_or_create_drive_folder(
    access_token: &str,
    name: &str,
    parent_id: Option<&str>,
) -> Option<String> {
    let client = DriveClient::new_default();
    match client.find_or_create_drive_folder_detailed(
        access_token,
        name,
        parent_id,
        DriveRequestOptions::background(25_000),
    ) {
        Ok(id) => Some(id),
        Err(DriveError::AuthExpired(_)) => {
            clear_token_cache();
            None
        }
        Err(_) => None,
    }
}

/// String-aware JSON object splitter for Drive `files: [ { ... }, { ... } ]` responses.
/// Safely handles filenames containing `{`, `}`, or escaped quotes `\"`.
pub fn parse_drive_file_list(json: &str) -> Vec<DriveFileItem> {
    let mut items = Vec::new();
    let Some(files_idx) = json.find("\"files\"") else {
        return items;
    };
    let rest = &json[files_idx + 7..];
    let Some(arr_start) = rest.find('[') else {
        return items;
    };
    let slice = &rest[arr_start + 1..];
    let bytes = slice.as_bytes();
    let mut i = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    let mut depth = 0i32;
    let mut obj_start: Option<usize> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'{' => {
                    if depth == 0 {
                        obj_start = Some(i + 1);
                    }
                    depth += 1;
                }
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        if let Some(start) = obj_start.take() {
                            let obj_str = &slice[start..i];
                            if let (Some(id), Some(name)) = (
                                extract_json_str(obj_str, "id"),
                                extract_json_str(obj_str, "name"),
                            ) {
                                let mime_type =
                                    extract_json_str(obj_str, "mimeType").unwrap_or_default();
                                let size: u64 = extract_json_str(obj_str, "size")
                                    .and_then(|s| s.parse().ok())
                                    .unwrap_or(0);
                                let md5_checksum = extract_json_str(obj_str, "md5Checksum");
                                let modified_time = extract_json_str(obj_str, "modifiedTime");
                                items.push(DriveFileItem {
                                    id,
                                    name,
                                    mime_type,
                                    size,
                                    md5_checksum,
                                    modified_time,
                                });
                            }
                        }
                    }
                }
                b']' if depth == 0 => break,
                _ => {}
            }
        }
        i += 1;
    }

    items
}

pub(crate) fn build_list_folders_query_path(parent_id: &str, page_token: Option<&str>) -> String {
    let q = format!(
        "'{}' in parents and mimeType='application/vnd.google-apps.folder' and trashed=false",
        escape_drive_query(parent_id)
    );
    let mut path = format!(
        "/drive/v3/files?q={}&fields=nextPageToken,files(id,name,mimeType)&pageSize=100",
        url_encode(&q)
    );
    if let Some(pt) = page_token.filter(|t| !t.is_empty()) {
        path.push_str("&pageToken=");
        path.push_str(&url_encode(pt));
    }
    path
}

/// Lightweight, strictly read-only paginated listing of non-trashed subfolders in `parent_id`.
/// Avoids `orderBy` and never issues side-effect `DELETE` requests.
pub fn list_drive_folders_status_with_options(
    access_token: &str,
    parent_id: &str,
    opts: DriveRequestOptions,
) -> DriveListStatus<Vec<DriveFileItem>> {
    let client = DriveClient::new_default();
    match client.list_drive_folders_detailed(access_token, parent_id, opts) {
        Ok(items) => DriveListStatus::Ok(items),
        Err(err) => map_drive_error_to_list_status(err),
    }
}

/// Lightweight, strictly read-only paginated listing of ALL non-trashed subfolders in `parent_id`,
/// deduplicated by `item.id` (preserving duplicate folders with the same name and distinct IDs).
/// Populates `FOLDER_CACHE` with the first occurrence of each `(parent_id, name)` without
/// discarding extra folder IDs from the returned `Vec`.
pub fn list_drive_folders_all_status_with_options(
    access_token: &str,
    parent_id: &str,
    opts: DriveRequestOptions,
) -> DriveListStatus<Vec<DriveFileItem>> {
    let client = DriveClient::new_default();
    match client.list_drive_folders_all_detailed(access_token, parent_id, opts) {
        Ok(items) => DriveListStatus::Ok(items),
        Err(err) => map_drive_error_to_list_status(err),
    }
}

pub fn list_drive_folders_status(
    access_token: &str,
    parent_id: &str,
) -> DriveListStatus<Vec<DriveFileItem>> {
    list_drive_folders_status_with_options(
        access_token,
        parent_id,
        DriveRequestOptions::interactive(),
    )
}

/// Paginated, error-checked listing of all non-trashed items in `parent_id` with configurable
/// retry/timeout budget and optional duplicate cleanup.
pub fn list_drive_files_status_with_options(
    access_token: &str,
    parent_id: &str,
    opts: DriveRequestOptions,
    allow_duplicate_cleanup: bool,
) -> DriveListStatus<Vec<DriveFileItem>> {
    let client = DriveClient::new_default();
    match client.list_drive_files_detailed(access_token, parent_id, opts, allow_duplicate_cleanup) {
        Ok(items) => DriveListStatus::Ok(items),
        Err(err) => map_drive_error_to_list_status(err),
    }
}

/// Paginated, error-checked listing of all non-trashed items in `parent_id` with typed status.
/// Orders by `modifiedTime desc`, populates `FILE_CACHE` & `FOLDER_CACHE`, and
/// deduplicates same-name files by keeping the most recently modified revision.
pub fn list_drive_files_status(
    access_token: &str,
    parent_id: &str,
) -> DriveListStatus<Vec<DriveFileItem>> {
    list_drive_files_status_with_options(
        access_token,
        parent_id,
        DriveRequestOptions::background(30_000),
        true,
    )
}

/// Paginated, error-checked listing of all non-trashed items in `parent_id`.
/// Orders by `modifiedTime desc`, populates `FILE_CACHE` & `FOLDER_CACHE`, and
/// deduplicates same-name files by keeping the most recently modified revision.
pub fn list_drive_files_checked(access_token: &str, parent_id: &str) -> Option<Vec<DriveFileItem>> {
    match list_drive_files_status(access_token, parent_id) {
        DriveListStatus::Ok(items) => Some(items),
        DriveListStatus::AuthExpired | DriveListStatus::Error(_) => None,
    }
}

pub fn list_drive_files(access_token: &str, parent_id: &str) -> Vec<DriveFileItem> {
    list_drive_files_checked(access_token, parent_id).unwrap_or_default()
}

pub fn download_drive_file_status_with_options(
    access_token: &str,
    file_id: &str,
    opts: DriveRequestOptions,
) -> DriveListStatus<Vec<u8>> {
    let client = DriveClient::new_default();
    match client.download_drive_file_detailed(access_token, file_id, opts) {
        Ok(bytes) => DriveListStatus::Ok(bytes),
        Err(err) => map_drive_error_to_list_status(err),
    }
}

pub fn download_drive_file_with_options(
    access_token: &str,
    file_id: &str,
    opts: DriveRequestOptions,
) -> Option<Vec<u8>> {
    match download_drive_file_status_with_options(access_token, file_id, opts) {
        DriveListStatus::Ok(bytes) => Some(bytes),
        DriveListStatus::AuthExpired | DriveListStatus::Error(_) => None,
    }
}

pub fn download_drive_file(access_token: &str, file_id: &str) -> Option<Vec<u8>> {
    download_drive_file_with_options(
        access_token,
        file_id,
        DriveRequestOptions::background(120_000),
    )
}

pub fn find_drive_file_meta(
    access_token: &str,
    parent_id: &str,
    filename: &str,
) -> DriveLookup<(DriveFileItem, bool)> {
    let client = DriveClient::new_default();
    match client.find_drive_file_in_folder_detailed(
        access_token,
        parent_id,
        filename,
        DriveRequestOptions::background(20_000),
        true,
    ) {
        Ok(Some(res)) => DriveLookup::Found(res),
        Ok(None) => DriveLookup::Missing,
        Err(DriveError::AuthExpired(_)) => {
            clear_token_cache();
            DriveLookup::Error
        }
        Err(_) => DriveLookup::Error,
    }
}

/// Resilient Google Drive file upload:
/// - Skips unchanged payloads via MD5 + size deduplication (`0` bytes transferred);
/// - Uses `uploadType=multipart` for payloads `<= 4 MiB` and `uploadType=resumable` for payloads `> 4 MiB`;
/// - Applies 5-attempt exponential backoff with Retry-After + jitter and heals stale cached IDs automatically.
pub fn upload_file_multipart(
    access_token: &str,
    parent_id: &str,
    filename: &str,
    data: &[u8],
) -> bool {
    let client = DriveClient::new_default();
    match client.upload_file_detailed(access_token, parent_id, filename, data, None) {
        Ok(_) => true,
        Err(DriveError::AuthExpired(_)) => {
            clear_token_cache();
            false
        }
        Err(_) => false,
    }
}

/// Deletes all non-folder files named `filename` inside `parent_id` on Google Drive.
/// Returns `true` if the file was deleted or already absent, `false` on network/API failure.
pub fn delete_drive_file_in_folder(access_token: &str, parent_id: &str, filename: &str) -> bool {
    let client = DriveClient::new_default();
    match client.delete_drive_file_in_folder_detailed(access_token, parent_id, filename) {
        Ok(()) => true,
        Err(DriveError::AuthExpired(_)) => {
            clear_token_cache();
            false
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;

    static TOKEN_TEST_LOCK: Mutex<()> = Mutex::new(());

    struct ScriptedTransport {
        responses: Mutex<VecDeque<Result<HttpResponse, HttpTransportError>>>,
        calls: AtomicUsize,
    }

    impl ScriptedTransport {
        fn new(responses: Vec<Result<HttpResponse, HttpTransportError>>) -> Self {
            Self {
                responses: Mutex::new(responses.into_iter().collect()),
                calls: AtomicUsize::new(0),
            }
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl HttpTransport for ScriptedTransport {
        fn send(
            &self,
            _method: &str,
            _host: &str,
            _path: &str,
            _headers: &[String],
            _body: &[u8],
            _timeout_ms: u32,
        ) -> Result<HttpResponse, HttpTransportError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut guard = self.responses.lock().unwrap();
            guard.pop_front().unwrap_or_else(|| {
                Err(HttpTransportError {
                    stage: "mock_empty",
                    code: 0,
                })
            })
        }
    }

    struct FnTransport<F> {
        handler: F,
    }

    impl<F> HttpTransport for FnTransport<F>
    where
        F: Fn(&str, &str, &str, &[String], &[u8], u32) -> Result<HttpResponse, HttpTransportError>
            + Send
            + Sync,
    {
        fn send(
            &self,
            method: &str,
            host: &str,
            path: &str,
            headers: &[String],
            body: &[u8],
            timeout_ms: u32,
        ) -> Result<HttpResponse, HttpTransportError> {
            (self.handler)(method, host, path, headers, body, timeout_ms)
        }
    }

    #[test]
    fn test_escape_drive_query() {
        assert_eq!(
            escape_drive_query("Assassin's Creed\\save'1.sav"),
            "Assassin\\'s Creed\\\\save\\'1.sav"
        );
    }

    #[test]
    fn test_parse_drive_file_list_handles_braces_and_escapes() {
        let sample = r#"{
            "nextPageToken": "tok_123",
            "files": [
                {
                    "id": "file_1",
                    "name": "slot_{0}_\"main\".sav",
                    "mimeType": "application/octet-stream",
                    "size": "10485760",
                    "md5Checksum": "9e107d9d372bb6826bd81d3542a419d6"
                },
                {
                    "id": "folder_2",
                    "name": "Saves",
                    "mimeType": "application/vnd.google-apps.folder"
                }
            ]
        }"#;

        let items = parse_drive_file_list(sample);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "file_1");
        assert_eq!(items[0].name, "slot_{0}_\"main\".sav");
        assert_eq!(items[0].size, 10_485_760);
        assert_eq!(
            items[0].md5_checksum.as_deref(),
            Some("9e107d9d372bb6826bd81d3542a419d6")
        );
        assert_eq!(items[1].id, "folder_2");
        assert_eq!(items[1].mime_type, "application/vnd.google-apps.folder");
        assert_eq!(items[1].modified_time, None);
    }

    #[test]
    fn test_parse_drive_file_list_parses_modified_time() {
        let sample = r#"{
            "files": [
                {
                    "id": "f1",
                    "name": "save01.bin",
                    "mimeType": "application/octet-stream",
                    "size": "4096",
                    "modifiedTime": "2026-12-25T15:30:45.123Z"
                },
                {
                    "id": "f2",
                    "name": "legacy.bin",
                    "mimeType": "application/octet-stream",
                    "size": "128"
                }
            ]
        }"#;

        let items = parse_drive_file_list(sample);
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0].modified_time.as_deref(),
            Some("2026-12-25T15:30:45.123Z")
        );
        assert_eq!(items[1].modified_time, None);
    }

    #[test]
    fn test_parse_rfc3339_to_unix_secs_valid_and_invalid() {
        assert_eq!(
            parse_rfc3339_to_unix_secs("2026-12-25T15:30:45.123Z"),
            Some(1_798_212_645)
        );
        assert_eq!(
            parse_rfc3339_to_unix_secs("2024-02-29T00:00:00Z"),
            Some(1_709_164_800)
        );
        assert_eq!(
            parse_rfc3339_to_unix_secs("2024-02-29T03:00:00+03:00"),
            Some(1_709_164_800)
        );
        assert_eq!(
            parse_rfc3339_to_unix_secs("2024-02-28T21:00:00-03:00"),
            Some(1_709_164_800)
        );

        assert_eq!(parse_rfc3339_to_unix_secs(""), None);
        assert_eq!(parse_rfc3339_to_unix_secs("2024-02-30T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_to_unix_secs("2023-02-29T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_to_unix_secs("invalid"), None);
    }

    #[test]
    fn test_classify_token_http_failure_and_missing_file() {
        let _lock = TOKEN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            classify_token_http_failure(400, br#"{"error":"invalid_grant"}"#),
            DriveTokenStatus::AuthExpired
        );
        assert_eq!(
            classify_token_http_failure(400, br#"{"error":"unauthorized_client"}"#),
            DriveTokenStatus::AuthExpired
        );
        assert_eq!(
            classify_token_http_failure(400, br#"{"error":"invalid_client"}"#),
            DriveTokenStatus::AuthExpired
        );
        assert_eq!(
            classify_token_http_failure(401, b"Unauthorized"),
            DriveTokenStatus::AuthExpired
        );
        assert_eq!(
            classify_token_http_failure(503, b"Service Unavailable"),
            DriveTokenStatus::NetworkError
        );

        clear_token_cache();
        let missing = std::env::temp_dir().join("chronokeep_nonexistent_token_file_s3.json");
        let _ = fs::remove_file(&missing);
        assert_eq!(
            get_access_token_checked(&missing),
            DriveTokenStatus::NotConfigured
        );
    }

    #[test]
    fn test_build_list_folders_query_path_is_lightweight_and_unordered() {
        let p1 = build_list_folders_query_path("root_abc", None);
        assert!(p1.starts_with("/drive/v3/files?q="));
        assert!(p1.contains("mimeType%3D%27application%2Fvnd.google-apps.folder%27"));
        assert!(p1.contains("&fields=nextPageToken,files(id,name,mimeType)&pageSize=100"));
        assert!(!p1.contains("orderBy"));
        assert!(!p1.contains("pageToken="));

        let p2 = build_list_folders_query_path("root_abc", Some("tok+1/2"));
        assert!(p2.contains("&pageToken=tok%2B1%2F2"));
        assert!(!p2.contains("orderBy"));
    }

    #[test]
    fn test_format_drive_http_diagnostic_extracts_reason_and_sanitizes() {
        let gdrive_err = br#"{"error":{"code":503,"message":"Backend Error","errors":[{"reason":"backendError","message":"Backend Error"}]}}"#;
        assert_eq!(
            format_drive_http_diagnostic(503, gdrive_err, 2),
            "http=503 reason=backendError attempts=2"
        );

        let msg_only = br#"{"error":{"message":"Quota\nexceeded\tfor   project"}}"#;
        assert_eq!(
            format_drive_http_diagnostic(429, msg_only, 2),
            "http=429 msg=Quota exceeded for project attempts=2"
        );

        let html_err = b"<html><body>502 Bad Gateway</body></html>";
        assert_eq!(
            format_drive_http_diagnostic(502, html_err, 2),
            "http=502 attempts=2"
        );

        let leaky = br#"{"error":{"message":"Unauthorized header Bearer ya29.super_secret_token_xyz\r\nextra"}}"#;
        let sanitized = format_drive_http_diagnostic(403, leaky, 1);
        assert!(!sanitized.contains("Bearer"));
        assert!(!sanitized.contains("ya29.super_secret_token_xyz"));
        assert!(!sanitized.contains('\n'));
        assert!(!sanitized.contains('\r'));
        assert_eq!(sanitized, "http=403 msg=Unauthorized header attempts=1");
    }

    #[test]
    fn test_format_drive_transport_diagnostic() {
        let err = HttpTransportError {
            stage: "recv",
            code: 12002,
        };
        assert_eq!(
            format_drive_transport_diagnostic(&err, 2),
            "winhttp=12002 stage=recv attempts=2"
        );
    }

    #[test]
    fn test_drive_request_options_budgets() {
        let interactive = DriveRequestOptions::interactive();
        assert_eq!(interactive.timeout_ms, 12_000);
        assert_eq!(interactive.max_attempts, 2);
        assert_eq!(interactive.base_backoff_ms, 500);

        let bg = DriveRequestOptions::background(30_000);
        assert_eq!(bg.timeout_ms, 30_000);
        assert_eq!(bg.max_attempts, 5);
        assert_eq!(bg.base_backoff_ms, 750);

        let probe_low = DriveRequestOptions::probe(500);
        assert_eq!(probe_low.timeout_ms, 2_000);
        assert_eq!(probe_low.max_attempts, 2);
        assert_eq!(probe_low.base_backoff_ms, 400);

        let probe_high = DriveRequestOptions::probe(20_000);
        assert_eq!(probe_high.timeout_ms, 8_000);
    }

    #[test]
    fn test_is_rate_limited_diagnostic() {
        assert!(is_rate_limited_diagnostic(
            "http=429 msg=Quota exceeded attempts=2"
        ));
        assert!(is_rate_limited_diagnostic(
            "http=403 reason=userRateLimitExceeded attempts=2"
        ));
        assert!(is_rate_limited_diagnostic(
            "http=403 reason=rateLimitExceeded attempts=1"
        ));
        assert!(is_rate_limited_diagnostic(
            "http=403 reason=sharingRateLimitExceeded attempts=1"
        ));
        assert!(is_rate_limited_diagnostic(
            "http=403 reason=quotaExceeded attempts=1"
        ));

        assert!(!is_rate_limited_diagnostic(
            "http=503 reason=backendError attempts=2"
        ));
        assert!(!is_rate_limited_diagnostic(
            "winhttp=12002 stage=recv attempts=2"
        ));
        assert!(!is_rate_limited_diagnostic(""));
    }

    #[test]
    fn test_build_find_folders_by_name_query_path() {
        let p_root = build_find_folders_by_name_query_path("ChronoKeep", None, None);
        assert!(p_root.starts_with("/drive/v3/files?q="));
        assert!(p_root.contains("name%3D%27ChronoKeep%27"));
        assert!(p_root.contains("mimeType%3D%27application%2Fvnd.google-apps.folder%27"));
        assert!(p_root.contains("%27root%27"));
        assert!(p_root.contains("&orderBy=createdTime"));
        assert!(p_root.contains("&fields=nextPageToken,files(id,name,mimeType)&pageSize=100"));
        assert!(!p_root.contains("pageToken="));
        assert!(!p_root.contains("DELETE"));

        let p_child = build_find_folders_by_name_query_path(
            "Bob's Folder",
            Some("parent_1"),
            Some("tok/next+1"),
        );
        assert!(p_child.contains("Bob%5C%27s"));
        assert!(p_child.contains("%27parent_1%27"));
        assert!(p_child.contains("&orderBy=createdTime"));
        assert!(p_child.contains("&pageToken=tok%2Fnext%2B1"));
        assert!(!p_child.contains("DELETE"));
    }

    #[test]
    fn test_is_retryable_drive_error_handles_quota_exceeded_and_rejects_permanent_403() {
        for status in [429, 500, 502, 503, 504] {
            assert!(is_retryable_drive_error(status, b"{}"), "status={}", status);
        }
        for reason in [
            "quotaExceeded",
            "rateLimitExceeded",
            "userRateLimitExceeded",
            "sharingRateLimitExceeded",
            "backendError",
        ] {
            let body = format!(
                r#"{{"error":{{"code":403,"errors":[{{"reason":"{}"}}]}}}}"#,
                reason
            );
            assert!(
                is_retryable_drive_error(403, body.as_bytes()),
                "403 reason={} must be retryable",
                reason
            );
        }
        for perm in [
            "storageQuotaExceeded",
            "insufficientFilePermissions",
            "forbidden",
        ] {
            let body = format!(
                r#"{{"error":{{"code":403,"errors":[{{"reason":"{}"}}]}}}}"#,
                perm
            );
            assert!(
                !is_retryable_drive_error(403, body.as_bytes()),
                "403 reason={} must NOT be retryable",
                perm
            );
        }
        assert!(!is_retryable_drive_error(400, b"{}"));
        assert!(!is_retryable_drive_error(401, b"{}"));
        assert!(!is_retryable_drive_error(404, b"{}"));
    }

    #[test]
    fn test_compute_retry_delay_ms_respects_retry_after_and_disperses_workers() {
        let mut ra_delays = HashSet::new();
        for seed in 1u64..=8 {
            let d = compute_retry_delay_ms(0, 750, Some(4), seed);
            assert!(
                (4_000..=4_750).contains(&d),
                "expected 4000..=4750ms, got {}",
                d
            );
            ra_delays.insert(d);
        }
        assert!(
            ra_delays.len() >= 4,
            "parallel worker seeds should disperse Retry-After delays"
        );

        let d0 = compute_retry_delay_ms(0, 500, None, 10);
        let d2 = compute_retry_delay_ms(2, 500, None, 10);
        let d_cap = compute_retry_delay_ms(10, 5_000, None, 10);
        assert!((500..=1_000).contains(&d0));
        assert!((2_000..=3_000).contains(&d2));
        assert!((30_000..=45_000).contains(&d_cap));

        let mut exp_delays = HashSet::new();
        for seed in 1u64..=8 {
            exp_delays.insert(compute_retry_delay_ms(1, 750, None, seed));
        }
        assert!(
            exp_delays.len() >= 4,
            "parallel worker seeds should disperse exponential delays"
        );
    }

    #[test]
    fn test_drive_client_retries_429_retry_after_and_403_quota_exceeded() {
        let transport = Arc::new(ScriptedTransport::new(vec![
            Ok(HttpResponse {
                status: 429,
                location: None,
                retry_after_secs: Some(3),
                body: br#"{"error":{"code":429,"message":"Too Many Requests"}}"#.to_vec(),
            }),
            Ok(HttpResponse {
                status: 403,
                location: None,
                retry_after_secs: None,
                body: br#"{"error":{"code":403,"errors":[{"reason":"quotaExceeded"}]}}"#.to_vec(),
            }),
            Ok(HttpResponse {
                status: 200,
                location: None,
                retry_after_secs: None,
                body: b"PAYLOAD_OK".to_vec(),
            }),
        ]));

        let sleeps = Arc::new(Mutex::new(Vec::<Duration>::new()));
        let sleeps_clone = Arc::clone(&sleeps);
        let client = DriveClient::with_transport_and_sleeper(
            transport.clone(),
            Arc::new(move |d| {
                sleeps_clone.lock().unwrap().push(d);
            }),
        );

        let data = client
            .download_drive_file_detailed(
                "tok_ok",
                "file_retry_s3",
                DriveRequestOptions::background(10_000),
            )
            .expect("must succeed on 3rd attempt");

        assert_eq!(data, b"PAYLOAD_OK");
        assert_eq!(transport.call_count(), 3);
        let recorded = sleeps.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert!(
            recorded[0] >= Duration::from_millis(3_000),
            "first sleep must honor Retry-After: 3s, got {:?}",
            recorded[0]
        );
    }

    #[test]
    fn test_scoped_cache_invalidation_preserves_unrelated_folders_and_files() {
        let folder_a = "scoped_inv_folder_A_s4";
        let folder_b = "scoped_inv_folder_B_s4";
        cache_folder_entry(Some("scoped_root_s4"), "AppA", folder_a.to_string());
        cache_folder_entry(Some(folder_a), "SubA", "scoped_sub_A_s4".to_string());
        cache_folder_entry(Some("scoped_root_s4"), "AppB", folder_b.to_string());
        cache_folder_entry(Some(folder_b), "SubB", "scoped_sub_B_s4".to_string());
        cache_file_item(
            folder_a,
            DriveFileItem {
                id: "fa_1".to_string(),
                name: "a.sav".to_string(),
                mime_type: "application/octet-stream".to_string(),
                size: 10,
                md5_checksum: None,
                modified_time: None,
            },
        );
        cache_file_item(
            folder_b,
            DriveFileItem {
                id: "fb_1".to_string(),
                name: "b.sav".to_string(),
                mime_type: "application/octet-stream".to_string(),
                size: 20,
                md5_checksum: None,
                modified_time: None,
            },
        );

        let transport = Arc::new(ScriptedTransport::new(vec![Ok(HttpResponse {
            status: 404,
            location: None,
            retry_after_secs: None,
            body: br#"{"error":{"code":404,"errors":[{"reason":"notFound"}]}}"#.to_vec(),
        })]));
        let client = DriveClient::with_transport_and_sleeper(transport, Arc::new(|_| {}));

        let err = client
            .list_drive_files_detailed(
                "tok",
                folder_a,
                DriveRequestOptions::probe(2_000),
                false,
            )
            .unwrap_err();
        assert!(err.is_not_found());

        // folder_A and its direct children/files were invalidated
        assert!(get_cached_folder_entry(Some("scoped_root_s4"), "AppA").is_none());
        assert!(get_cached_folder_entry(Some(folder_a), "SubA").is_none());
        assert!(get_cached_file_item(folder_a, "a.sav").is_none());

        // folder_B and its children/files remain intact!
        assert_eq!(
            get_cached_folder_entry(Some("scoped_root_s4"), "AppB").as_deref(),
            Some(folder_b)
        );
        assert_eq!(
            get_cached_folder_entry(Some(folder_b), "SubB").as_deref(),
            Some("scoped_sub_B_s4")
        );
        assert_eq!(
            get_cached_file_item(folder_b, "b.sav")
                .map(|i| i.id)
                .as_deref(),
            Some("fb_1")
        );

        // Cleanup test keys
        invalidate_cached_folder_by_id(folder_b);
    }

    #[test]
    fn test_oauth_401_singleflight_refresh_mid_batch_across_parallel_workers() {
        use std::sync::Barrier;

        let _lock = TOKEN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let token_file = std::env::temp_dir().join(format!(
            "ck_oauth_sf_s5_{}.json",
            std::process::id()
        ));
        fs::write(&token_file, r#"{"refresh_token":"ref_tok_s5"}"#).unwrap();

        let refresh_calls = Arc::new(AtomicUsize::new(0));
        let token_phase = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(4));

        let refresh_calls_t = Arc::clone(&refresh_calls);
        let token_phase_t = Arc::clone(&token_phase);

        let transport = Arc::new(FnTransport {
            handler: move |_method: &str,
                           host: &str,
                           _path: &str,
                           headers: &[String],
                           _body: &[u8],
                           _timeout: u32| {
                if host == "oauth2.googleapis.com" {
                    let n = refresh_calls_t.fetch_add(1, Ordering::SeqCst) + 1;
                    // Small delay so other threads hit TOKEN_REFRESH_MUTEX while refresh is in-flight
                    std::thread::sleep(Duration::from_millis(20));
                    let tok = if n == 1 {
                        "tok_old_s5"
                    } else {
                        "tok_new_s5"
                    };
                    return Ok(HttpResponse {
                        status: 200,
                        location: None,
                        retry_after_secs: None,
                        body: format!(r#"{{"access_token":"{}"}}"#, tok).into_bytes(),
                    });
                }
                let auth = headers
                    .iter()
                    .find(|h| h.starts_with("Authorization: Bearer "))
                    .cloned()
                    .unwrap_or_default();
                if auth.contains("tok_new_s5") {
                    Ok(HttpResponse {
                        status: 200,
                        location: None,
                        retry_after_secs: None,
                        body: b"OK_NEW".to_vec(),
                    })
                } else {
                    token_phase_t.fetch_add(1, Ordering::SeqCst);
                    Ok(HttpResponse {
                        status: 401,
                        location: None,
                        retry_after_secs: None,
                        body: br#"{"error":{"code":401,"errors":[{"reason":"authError"}]}}"#
                            .to_vec(),
                    })
                }
            },
        });

        let client = DriveClient::with_transport_and_sleeper(transport, Arc::new(|_| {}));

        // Prime initial cached token (tok_old_s5, call #1)
        let (tok0, _) = client
            .get_access_token_detailed(&token_file, DriveRequestOptions::probe(2_000))
            .unwrap();
        assert_eq!(tok0, "tok_old_s5");
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);

        // Now 4 workers concurrently hit 401 with tok_old_s5
        let mut handles = Vec::new();
        for i in 0..4 {
            let c = client.clone();
            let tf = token_file.clone();
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                c.run_with_auth_retry(&tf, DriveRequestOptions::probe(2_000), |tok| {
                    c.download_drive_file_detailed(
                        tok,
                        &format!("file_sf_{}", i),
                        DriveRequestOptions::probe(2_000),
                    )
                })
            }));
        }

        for h in handles {
            let res = h.join().unwrap().expect("worker must succeed after refresh");
            assert_eq!(res, b"OK_NEW");
        }

        // Exactly 1 refresh triggered by the 4 simultaneous 401s (1 initial + 1 refresh = 2 total)
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 2);
        let _ = fs::remove_file(&token_file);
    }

    #[test]
    fn test_oauth_401_permanent_refresh_failure_stops_cleanly_with_diagnostic() {
        let _lock = TOKEN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let token_file = std::env::temp_dir().join(format!(
            "ck_oauth_perm_s6_{}.json",
            std::process::id()
        ));
        fs::write(&token_file, r#"{"refresh_token":"revoked_ref_s6"}"#).unwrap();

        let oauth_calls = Arc::new(AtomicUsize::new(0));
        let oauth_calls_t = Arc::clone(&oauth_calls);

        let transport = Arc::new(FnTransport {
            handler: move |_method: &str,
                           host: &str,
                           _path: &str,
                           _headers: &[String],
                           _body: &[u8],
                           _timeout: u32| {
                if host == "oauth2.googleapis.com" {
                    let n = oauth_calls_t.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 {
                        return Ok(HttpResponse {
                            status: 200,
                            location: None,
                            retry_after_secs: None,
                            body: br#"{"access_token":"tok_expired_s6"}"#.to_vec(),
                        });
                    }
                    return Ok(HttpResponse {
                        status: 400,
                        location: None,
                        retry_after_secs: None,
                        body: br#"{"error":"invalid_grant","error_description":"Token has been expired or revoked. Bearer secret_xyz"}"#.to_vec(),
                    });
                }
                Ok(HttpResponse {
                    status: 401,
                    location: None,
                    retry_after_secs: None,
                    body: br#"{"error":{"code":401,"errors":[{"reason":"authError"}]}}"#.to_vec(),
                })
            },
        });

        let client = DriveClient::with_transport_and_sleeper(transport, Arc::new(|_| {}));
        // Prime initial token
        let _ = client
            .get_access_token_detailed(&token_file, DriveRequestOptions::probe(2_000))
            .unwrap();

        let err = client
            .run_with_auth_retry(&token_file, DriveRequestOptions::probe(2_000), |tok| {
                client.download_drive_file_detailed(
                    tok,
                    "file_perm_s6",
                    DriveRequestOptions::probe(2_000),
                )
            })
            .unwrap_err();

        assert!(err.is_auth_expired());
        let diag = err.diagnostic();
        assert!(diag.contains("http=400"), "diag={}", diag);
        assert!(diag.contains("invalid_grant"), "diag={}", diag);
        assert!(!diag.contains("Bearer"), "must not leak Bearer: {}", diag);
        assert!(!diag.contains("secret_xyz"), "must not leak token: {}", diag);
        assert_eq!(oauth_calls.load(Ordering::SeqCst), 2);
        let _ = fs::remove_file(&token_file);
    }

    #[test]
    fn test_upload_file_detailed_propagates_concrete_diagnostic_on_failure() {
        // Case 1: HTTP 503 backendError
        let transport_503 = Arc::new(ScriptedTransport::new(vec![
            Ok(HttpResponse {
                status: 503,
                location: None,
                retry_after_secs: None,
                body: br#"{"error":{"code":503,"errors":[{"reason":"backendError"}]}}"#.to_vec(),
            }),
            Ok(HttpResponse {
                status: 503,
                location: None,
                retry_after_secs: None,
                body: br#"{"error":{"code":503,"errors":[{"reason":"backendError"}]}}"#.to_vec(),
            }),
        ]));
        let client_503 =
            DriveClient::with_transport_and_sleeper(transport_503, Arc::new(|_| {}));
        let err_503 = client_503
            .upload_file_detailed_with_options(
                "tok",
                "parent_s7",
                "save.bin",
                b"DATA",
                Some(None),
                DriveRequestOptions::probe(2_000),
            )
            .unwrap_err();
        let d503 = err_503.diagnostic();
        assert!(d503.contains("http=503"), "diag={}", d503);
        assert!(d503.contains("backendError"), "diag={}", d503);

        // Case 2: Transport winhttp=12002 stage=recv
        let transport_net = Arc::new(ScriptedTransport::new(vec![
            Err(HttpTransportError {
                stage: "recv",
                code: 12002,
            }),
            Err(HttpTransportError {
                stage: "recv",
                code: 12002,
            }),
        ]));
        let client_net =
            DriveClient::with_transport_and_sleeper(transport_net, Arc::new(|_| {}));
        let err_net = client_net
            .upload_file_detailed_with_options(
                "tok",
                "parent_s7",
                "save.bin",
                b"DATA",
                Some(None),
                DriveRequestOptions::probe(2_000),
            )
            .unwrap_err();
        let dnet = err_net.diagnostic();
        assert!(dnet.contains("winhttp=12002"), "diag={}", dnet);
        assert!(dnet.contains("stage=recv"), "diag={}", dnet);
    }
}
