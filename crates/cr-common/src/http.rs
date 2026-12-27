//! WinHTTP-based secure HTTPS client and text/URL/JSON utilities.

use std::ffi::c_void;
#[cfg(target_os = "windows")]
use std::ptr::{null, null_mut};
use std::sync::Mutex;
#[cfg(target_os = "windows")]
use std::time::{SystemTime, UNIX_EPOCH};

pub type DWORD = u32;
pub type BOOL = i32;
#[allow(non_camel_case_types)]
pub type INTERNET_PORT = u16;
pub type HINTERNET = *mut c_void;

pub const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: DWORD = 0;
pub const INTERNET_DEFAULT_HTTPS_PORT: INTERNET_PORT = 443;
pub const WINHTTP_FLAG_SECURE: DWORD = 0x0080_0000;
pub const WINHTTP_FLAG_ESCAPE_DISABLE: DWORD = 0x0000_0040;
pub const WINHTTP_ADDREQ_FLAG_ADD: DWORD = 0x2000_0000;
pub const WINHTTP_QUERY_STATUS_CODE: DWORD = 19;
pub const WINHTTP_QUERY_LOCATION: DWORD = 33;
pub const WINHTTP_QUERY_RETRY_AFTER: DWORD = 36;
pub const WINHTTP_QUERY_FLAG_NUMBER: DWORD = 0x2000_0000;
pub const WINHTTP_OPTION_MAX_CONNS_PER_SERVER: DWORD = 73;
pub const WINHTTP_OPTION_REDIRECT_POLICY: DWORD = 88;
pub const WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS: DWORD = 2;
pub const WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL: DWORD = 133;
pub const WINHTTP_PROTOCOL_FLAG_HTTP2: DWORD = 0x1;

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> DWORD;
}

#[cfg(target_os = "windows")]
#[link(name = "winhttp")]
extern "system" {
    fn WinHttpOpen(
        psz_agent_w: *const u16,
        dw_access_type: DWORD,
        psz_proxy_w: *const u16,
        psz_proxy_bypass_w: *const u16,
        dw_flags: DWORD,
    ) -> HINTERNET;
    fn WinHttpConnect(
        h_session: HINTERNET,
        pswz_server_name: *const u16,
        n_server_port: INTERNET_PORT,
        dw_reserved: DWORD,
    ) -> HINTERNET;
    fn WinHttpOpenRequest(
        h_connect: HINTERNET,
        pwsz_verb: *const u16,
        pwsz_object_name: *const u16,
        pwsz_version: *const u16,
        pwsz_referrer: *const u16,
        ppwsz_accept_types: *const *const u16,
        dw_flags: DWORD,
    ) -> HINTERNET;
    fn WinHttpAddRequestHeaders(
        h_request: HINTERNET,
        lpsz_headers: *const u16,
        dw_headers_length: DWORD,
        dw_modifiers: DWORD,
    ) -> BOOL;
    fn WinHttpSendRequest(
        h_request: HINTERNET,
        lpsz_headers: *const u16,
        dw_headers_length: DWORD,
        lp_optional: *const c_void,
        dw_optional_length: DWORD,
        dw_total_length: DWORD,
        dw_context: usize,
    ) -> BOOL;
    fn WinHttpReceiveResponse(h_request: HINTERNET, lp_reserved: *mut c_void) -> BOOL;
    fn WinHttpQueryHeaders(
        h_request: HINTERNET,
        dw_info_level: DWORD,
        pwsz_name: *const u16,
        lp_buffer: *mut c_void,
        lpdw_buffer_length: *mut DWORD,
        lpdw_index: *mut DWORD,
    ) -> BOOL;
    fn WinHttpQueryDataAvailable(
        h_request: HINTERNET,
        lpdw_number_of_bytes_available: *mut DWORD,
    ) -> BOOL;
    fn WinHttpReadData(
        h_request: HINTERNET,
        lp_buffer: *mut c_void,
        dw_number_of_bytes_to_read: DWORD,
        lpdw_number_of_bytes_read: *mut DWORD,
    ) -> BOOL;
    fn WinHttpSetTimeouts(
        h_internet: HINTERNET,
        n_resolve_timeout: i32,
        n_connect_timeout: i32,
        n_send_timeout: i32,
        n_receive_timeout: i32,
    ) -> BOOL;
    fn WinHttpSetOption(
        h_internet: HINTERNET,
        dw_option: DWORD,
        lp_buffer: *const c_void,
        dw_buffer_length: DWORD,
    ) -> BOOL;
    fn WinHttpCloseHandle(h_internet: HINTERNET) -> BOOL;
}

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' || b == b'~' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

pub fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn escape_json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

pub fn extract_json_str(json: &str, key: &str) -> Option<String> {
    let pattern = format!("\"{}\"", key);
    let idx = json.find(&pattern)?;
    let after_key = &json[idx + pattern.len()..];
    let colon = after_key.find(':')?;
    let after_colon = after_key[colon + 1..].trim_start();
    if !after_colon.starts_with('"') {
        return None;
    }
    let content = &after_colon[1..];
    let mut out = String::new();
    let mut chars = content.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(esc) = chars.next() {
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000C}'),
                    'u' => {
                        let mut hex = String::with_capacity(4);
                        for _ in 0..4 {
                            if let Some(hc) = chars.next() {
                                hex.push(hc);
                            }
                        }
                        if let Ok(code) = u32::from_str_radix(&hex, 16) {
                            if let Some(decoded) = char::from_u32(code) {
                                out.push(decoded);
                            }
                        }
                    }
                    other => out.push(other),
                }
            }
        } else if c == '"' {
            return Some(out);
        } else {
            out.push(c);
        }
    }
    None
}

pub fn parse_url(url: &str) -> Option<(String, String)> {
    let stripped = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    if let Some(idx) = stripped.find('/') {
        Some((stripped[..idx].to_string(), stripped[idx..].to_string()))
    } else {
        Some((stripped.to_string(), "/".to_string()))
    }
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u32,
    pub location: Option<String>,
    pub retry_after_secs: Option<u64>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpTransportError {
    pub stage: &'static str,
    pub code: u32,
}

impl HttpTransportError {
    pub fn format_compact(&self) -> String {
        format!("winhttp={} stage={}", self.code, self.stage)
    }
}

pub trait HttpTransport: Send + Sync {
    fn send(
        &self,
        method: &str,
        host: &str,
        path: &str,
        headers: &[String],
        body: &[u8],
        timeout_ms: u32,
    ) -> Result<HttpResponse, HttpTransportError>;
}

pub struct WinHttpTransport;

impl HttpTransport for WinHttpTransport {
    fn send(
        &self,
        method: &str,
        host: &str,
        path: &str,
        headers: &[String],
        body: &[u8],
        timeout_ms: u32,
    ) -> Result<HttpResponse, HttpTransportError> {
        https_request_detailed(method, host, path, headers, body, timeout_ms)
    }
}

fn is_leap_year_http(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month_http(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year_http(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn parse_http_month(mon: &str) -> Option<u32> {
    match mon {
        "Jan" => Some(1),
        "Feb" => Some(2),
        "Mar" => Some(3),
        "Apr" => Some(4),
        "May" => Some(5),
        "Jun" => Some(6),
        "Jul" => Some(7),
        "Aug" => Some(8),
        "Sep" => Some(9),
        "Oct" => Some(10),
        "Nov" => Some(11),
        "Dec" => Some(12),
        _ => None,
    }
}

/// Parses an HTTP `Retry-After` header value (integer seconds or RFC 7231 IMF-fixdate)
/// into a delay in seconds clamped to `0..=60`.
pub fn parse_retry_after_secs(header_val: &str, now_unix_secs: u64) -> Option<u64> {
    let trimmed = header_val.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(secs.min(60));
    }

    // RFC 7231 IMF-fixdate: e.g. "Wed, 21 Oct 2015 07:28:00 GMT"
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if parts.len() != 6 {
        return None;
    }
    if !parts[0].ends_with(',') || !parts[5].eq_ignore_ascii_case("GMT") {
        return None;
    }

    let day: u32 = parts[1].parse().ok()?;
    let month: u32 = parse_http_month(parts[2])?;
    let year: i64 = parts[3].parse().ok()?;
    if year < 1970 {
        return None;
    }
    let max_day = days_in_month_http(year, month);
    if day == 0 || day > max_day {
        return None;
    }

    let hms: Vec<&str> = parts[4].split(':').collect();
    if hms.len() != 3 {
        return None;
    }
    let hour: u32 = hms[0].parse().ok()?;
    let minute: u32 = hms[1].parse().ok()?;
    let second: u32 = hms[2].parse().ok()?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    // Howard Hinnant days_from_civil(year, month, day)
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if month > 2 { month - 3 } else { month + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + (doe as i64) - 719468;

    let target_secs = days
        .checked_mul(86_400)?
        .checked_add((hour as i64) * 3600 + (minute as i64) * 60 + (second as i64))?;
    if target_secs < 0 {
        return Some(0);
    }
    Some((target_secs as u64).saturating_sub(now_unix_secs).min(60))
}

#[allow(dead_code)]
struct SharedSessionCell<H> {
    cell: Mutex<Option<H>>,
}

#[allow(dead_code)]
impl<H: Copy> SharedSessionCell<H> {
    const fn new() -> Self {
        Self {
            cell: Mutex::new(None),
        }
    }

    fn get_or_try_init<E, F>(&self, init: F) -> Result<H, E>
    where
        F: FnOnce() -> Result<H, E>,
    {
        let mut guard = self.cell.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = *guard {
            return Ok(h);
        }
        let created = init()?;
        *guard = Some(created);
        Ok(created)
    }
}

#[cfg(target_os = "windows")]
#[derive(Copy, Clone)]
struct SharedWinHttpSession(HINTERNET);

#[cfg(target_os = "windows")]
unsafe impl Send for SharedWinHttpSession {}

#[cfg(target_os = "windows")]
unsafe impl Sync for SharedWinHttpSession {}

#[cfg(target_os = "windows")]
static SHARED_WINHTTP_SESSION: SharedSessionCell<SharedWinHttpSession> = SharedSessionCell::new();

#[cfg(target_os = "windows")]
struct WinHttpHandle(HINTERNET);

#[cfg(target_os = "windows")]
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn get_shared_winhttp_session() -> Result<HINTERNET, HttpTransportError> {
    SHARED_WINHTTP_SESSION
        .get_or_try_init(|| unsafe {
            let agent = to_wide("ChronoKeep/1.0");
            let h_session = WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                null(),
                null(),
                0,
            );
            if h_session.is_null() {
                let code = GetLastError();
                return Err(HttpTransportError {
                    stage: "open",
                    code,
                });
            }
            // Best-effort HTTP/2 and connection pool ceiling (ignored gracefully on older Windows).
            let http2_flag: DWORD = WINHTTP_PROTOCOL_FLAG_HTTP2;
            let _ = WinHttpSetOption(
                h_session,
                WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL,
                &http2_flag as *const _ as *const c_void,
                std::mem::size_of::<DWORD>() as DWORD,
            );
            let max_conns: DWORD = 16;
            let _ = WinHttpSetOption(
                h_session,
                WINHTTP_OPTION_MAX_CONNS_PER_SERVER,
                &max_conns as *const _ as *const c_void,
                std::mem::size_of::<DWORD>() as DWORD,
            );
            Ok(SharedWinHttpSession(h_session))
        })
        .map(|s| s.0)
}

#[cfg(target_os = "windows")]
unsafe fn query_winhttp_header_string(h_req: HINTERNET, query_level: DWORD) -> Option<String> {
    let mut len: DWORD = 0;
    WinHttpQueryHeaders(
        h_req,
        query_level,
        null(),
        null_mut(),
        &mut len,
        null_mut(),
    );
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u16; ((len as usize) + 1) / 2];
    if WinHttpQueryHeaders(
        h_req,
        query_level,
        null(),
        buf.as_mut_ptr() as *mut c_void,
        &mut len,
        null_mut(),
    ) == 0
    {
        return None;
    }
    let s = String::from_utf16_lossy(&buf);
    let trimmed = s.trim_matches('\0').trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// Computes an adaptive transfer timeout in milliseconds for payloads of `payload_len` bytes
/// (minimum 30s, scaling at ~4s per MiB up to 5 minutes).
pub fn transfer_timeout_ms(payload_len: usize) -> u32 {
    let extra_ms = ((payload_len as u64) / (256 * 1024)).saturating_mul(1000);
    let total = 30_000u64.saturating_add(extra_ms);
    total.min(300_000) as u32
}

pub fn https_request(
    method: &str,
    host: &str,
    path: &str,
    headers: &[String],
    body: &[u8],
) -> Option<(u32, Vec<u8>)> {
    https_request_with_timeout(method, host, path, headers, body, 20_000)
}

#[cfg(target_os = "windows")]
pub fn https_request_detailed(
    method: &str,
    host: &str,
    path: &str,
    headers: &[String],
    body: &[u8],
    timeout_ms: u32,
) -> Result<HttpResponse, HttpTransportError> {
    let h_session = get_shared_winhttp_session()?;
    unsafe {
        let host_w = to_wide(host);
        let h_conn = WinHttpHandle(WinHttpConnect(
            h_session,
            host_w.as_ptr(),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        ));
        if h_conn.0.is_null() {
            let code = GetLastError();
            return Err(HttpTransportError {
                stage: "connect",
                code,
            });
        }

        let verb_w = to_wide(method);
        let path_w = to_wide(path);
        let h_req = WinHttpHandle(WinHttpOpenRequest(
            h_conn.0,
            verb_w.as_ptr(),
            path_w.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE | WINHTTP_FLAG_ESCAPE_DISABLE,
        ));
        if h_req.0.is_null() {
            let code = GetLastError();
            return Err(HttpTransportError {
                stage: "request",
                code,
            });
        }

        // Configure timeouts strictly on the per-request handle so the shared session is never mutated.
        let t = timeout_ms.max(1_000) as i32;
        let conn_t = t.min(10_000);
        WinHttpSetTimeouts(h_req.0, conn_t, conn_t, t, t);

        let redirect_policy: DWORD = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS;
        WinHttpSetOption(
            h_req.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            &redirect_policy as *const _ as *const c_void,
            std::mem::size_of::<DWORD>() as DWORD,
        );

        for hdr in headers {
            let hdr_w = to_wide(hdr);
            let len = hdr_w.len().saturating_sub(1) as DWORD;
            WinHttpAddRequestHeaders(h_req.0, hdr_w.as_ptr(), len, WINHTTP_ADDREQ_FLAG_ADD);
        }

        let body_ptr = if body.is_empty() {
            null()
        } else {
            body.as_ptr() as *const c_void
        };
        let body_len = body.len().min(u32::MAX as usize) as DWORD;

        if WinHttpSendRequest(h_req.0, null(), 0, body_ptr, body_len, body_len, 0) == 0 {
            let code = GetLastError();
            return Err(HttpTransportError { stage: "send", code });
        }

        if WinHttpReceiveResponse(h_req.0, null_mut()) == 0 {
            let code = GetLastError();
            return Err(HttpTransportError { stage: "recv", code });
        }

        let mut status_code: DWORD = 0;
        let mut status_len: DWORD = std::mem::size_of::<DWORD>() as DWORD;
        if WinHttpQueryHeaders(
            h_req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            &mut status_code as *mut _ as *mut c_void,
            &mut status_len,
            null_mut(),
        ) == 0
            || status_code == 0
        {
            let code = GetLastError();
            return Err(HttpTransportError {
                stage: "headers",
                code,
            });
        }

        // Captura o cabeçalho Location independentemente do status HTTP
        // (necessário tanto para redirecionamentos 3xx quanto para 200 OK do uploadType=resumable do Google Drive)
        let location = query_winhttp_header_string(h_req.0, WINHTTP_QUERY_LOCATION);

        // Captura o cabeçalho Retry-After quando presente (429 / 503 / etc.)
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let retry_after_secs = query_winhttp_header_string(h_req.0, WINHTTP_QUERY_RETRY_AFTER)
            .and_then(|val| parse_retry_after_secs(&val, now_unix));

        if (300..400).contains(&status_code) && location.is_some() {
            return Ok(HttpResponse {
                status: status_code,
                location,
                retry_after_secs,
                body: Vec::new(),
            });
        }

        let mut resp_bytes = Vec::new();
        loop {
            let mut avail: DWORD = 0;
            if WinHttpQueryDataAvailable(h_req.0, &mut avail) == 0 {
                let code = GetLastError();
                return Err(HttpTransportError { stage: "read", code });
            }
            if avail == 0 {
                break;
            }
            let mut chunk = vec![0u8; avail as usize];
            let mut read: DWORD = 0;
            if WinHttpReadData(
                h_req.0,
                chunk.as_mut_ptr() as *mut c_void,
                avail,
                &mut read,
            ) == 0
            {
                let code = GetLastError();
                return Err(HttpTransportError { stage: "read", code });
            }
            if read == 0 {
                break;
            }
            resp_bytes.extend_from_slice(&chunk[..read as usize]);
        }

        Ok(HttpResponse {
            status: status_code,
            location,
            retry_after_secs,
            body: resp_bytes,
        })
    }
}

#[cfg(not(target_os = "windows"))]
pub fn https_request_detailed(
    _method: &str,
    _host: &str,
    _path: &str,
    _headers: &[String],
    _body: &[u8],
    _timeout_ms: u32,
) -> Result<HttpResponse, HttpTransportError> {
    Err(HttpTransportError {
        stage: "unsupported_platform",
        code: 0,
    })
}

pub fn https_request_raw(
    method: &str,
    host: &str,
    path: &str,
    headers: &[String],
    body: &[u8],
    timeout_ms: u32,
) -> Option<HttpResponse> {
    https_request_detailed(method, host, path, headers, body, timeout_ms).ok()
}

pub fn https_request_with_timeout(
    method: &str,
    host: &str,
    path: &str,
    headers: &[String],
    body: &[u8],
    timeout_ms: u32,
) -> Option<(u32, Vec<u8>)> {
    let resp = https_request_raw(method, host, path, headers, body, timeout_ms)?;
    if (300..400).contains(&resp.status) {
        if let Some(loc) = resp.location {
            return Some((resp.status, loc.into_bytes()));
        }
    }
    Some((resp.status, resp.body))
}

pub fn https_download_url(url: &str, timeout_ms: u32) -> Option<(u32, Vec<u8>)> {
    let mut current_url = url.to_string();
    for _ in 0..5 {
        let (host, path) = parse_url(&current_url)?;
        let headers = vec![
            "User-Agent: ChronoKeep-Updater/1.0".to_string(),
            "Accept: */*".to_string(),
            "Cache-Control: no-cache, no-store, must-revalidate".to_string(),
            "Pragma: no-cache".to_string(),
        ];
        let (status, data) = https_request_with_timeout("GET", &host, &path, &headers, &[], timeout_ms)?;
        if (300..400).contains(&status) {
            let loc = String::from_utf8_lossy(&data);
            let trimmed = loc.trim();
            if !trimmed.is_empty() {
                current_url = if trimmed.starts_with('/') {
                    format!("https://{}{}", host, trimmed)
                } else {
                    trimmed.to_string()
                };
                continue;
            }
        }
        return Some((status, data));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_url() {
        let (host, path) = parse_url("https://github.com/leufrasiojunior/ChronoKeep/releases").unwrap();
        assert_eq!(host, "github.com");
        assert_eq!(path, "/leufrasiojunior/ChronoKeep/releases");

        let (host2, path2) = parse_url("http://raw.githubusercontent.com/test.json").unwrap();
        assert_eq!(host2, "raw.githubusercontent.com");
        assert_eq!(path2, "/test.json");
    }

    #[test]
    fn test_http_transport_error_format_compact() {
        let err_timeout = HttpTransportError {
            stage: "recv",
            code: 12002,
        };
        assert_eq!(err_timeout.format_compact(), "winhttp=12002 stage=recv");

        let err_unsupported = HttpTransportError {
            stage: "unsupported_platform",
            code: 0,
        };
        assert_eq!(
            err_unsupported.format_compact(),
            "winhttp=0 stage=unsupported_platform"
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn test_https_request_detailed_non_windows_fallback() {
        let res = https_request_detailed("GET", "www.googleapis.com", "/drive/v3/files", &[], &[], 5_000);
        assert_eq!(
            res.unwrap_err(),
            HttpTransportError {
                stage: "unsupported_platform",
                code: 0
            }
        );
        assert!(https_request_raw("GET", "www.googleapis.com", "/drive/v3/files", &[], &[], 5_000).is_none());
    }

    #[test]
    fn test_parse_retry_after_secs_integer_http_date_and_clamping() {
        assert_eq!(parse_retry_after_secs("5", 1_700_000_000), Some(5));
        assert_eq!(parse_retry_after_secs("0", 1_700_000_000), Some(0));
        assert_eq!(parse_retry_after_secs(" 120 ", 1_700_000_000), Some(60));
        // Wed, 21 Oct 2015 07:28:12 GMT == 1445412492
        assert_eq!(
            parse_retry_after_secs("Wed, 21 Oct 2015 07:28:12 GMT", 1_445_412_480),
            Some(12)
        );
        // Past HTTP-date -> 0
        assert_eq!(
            parse_retry_after_secs("Wed, 21 Oct 2015 07:28:00 GMT", 1_445_412_480 + 100),
            Some(0)
        );
        // Far future HTTP-date -> clamped to 60
        assert_eq!(
            parse_retry_after_secs("Wed, 21 Oct 2015 07:35:00 GMT", 1_445_412_480),
            Some(60)
        );
        // Invalid values
        assert_eq!(parse_retry_after_secs("", 1_700_000_000), None);
        assert_eq!(parse_retry_after_secs("abc", 1_700_000_000), None);
        assert_eq!(
            parse_retry_after_secs("Wed, 32 Oct 2015 07:28:00 GMT", 1_445_412_480),
            None
        );
    }

    #[test]
    fn test_shared_session_cell_opens_once_and_reuses_across_threads() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};

        let cell = Arc::new(SharedSessionCell::<usize>::new());
        let opens = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(8));

        let mut handles = Vec::new();
        for _ in 0..8 {
            let c = Arc::clone(&cell);
            let o = Arc::clone(&opens);
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                c.get_or_try_init::<(), _>(|| {
                    let id = o.fetch_add(1, Ordering::SeqCst) + 42;
                    Ok(id)
                })
                .unwrap()
            }));
        }

        let results: Vec<usize> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert!(results.iter().all(|&id| id == 42));
    }
}

