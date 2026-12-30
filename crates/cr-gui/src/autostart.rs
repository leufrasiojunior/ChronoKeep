//! Windows Registry autostart reading (`Run` + `StartupApproved\Run`) and reliable persistence
//! via `advapi32` Win32 APIs, with a pure testable `StartupApproved` binary parser.

/// Parses the Windows `Explorer\StartupApproved\Run` binary value.
/// Even low bit on byte 0 (`0x00`, `0x02`, `0x06`, `0x08`, ...) means enabled;
/// odd low bit (`0x03`, `0x05`, `0x09`, ...) means disabled by the user in Task Manager / Settings.
pub fn parse_startup_approved_enabled(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    (bytes[0] & 0x01) == 0
}

pub fn should_apply_windows_autostart(current: Option<bool>, desired: bool) -> bool {
    current != Some(desired)
}

pub fn is_autostart_blocked_by_windows(desired: bool, post_apply_state: Option<bool>) -> bool {
    desired && post_apply_state == Some(false)
}

#[cfg(target_os = "windows")]
mod imp {
    use super::parse_startup_approved_enabled;
    use cr_common::http::to_wide;
    use std::ffi::c_void;

    const HKEY_CURRENT_USER: usize = 0x8000_0001;
    const KEY_READ: u32 = 0x0002_0019;
    const KEY_SET_VALUE: u32 = 0x0000_0002;
    const REG_SZ: u32 = 1;
    const REG_BINARY: u32 = 3;
    const ERROR_SUCCESS: u32 = 0;
    const ERROR_FILE_NOT_FOUND: u32 = 2;

    const SUBKEY_RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const SUBKEY_STARTUP_APPROVED: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    const VALUE_NAME: &str = "ChronoKeep";

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            h_key: usize,
            lp_sub_key: *const u16,
            ul_options: u32,
            sam_desired: u32,
            phk_result: *mut usize,
        ) -> u32;
        fn RegCreateKeyExW(
            h_key: usize,
            lp_sub_key: *const u16,
            reserved: u32,
            lp_class: *const u16,
            dw_options: u32,
            sam_desired: u32,
            lp_security_attributes: *const c_void,
            phk_result: *mut usize,
            lpdw_disposition: *mut u32,
        ) -> u32;
        fn RegQueryValueExW(
            h_key: usize,
            lp_value_name: *const u16,
            lp_reserved: *mut u32,
            lp_type: *mut u32,
            lp_data: *mut u8,
            lpcb_data: *mut u32,
        ) -> u32;
        fn RegSetValueExW(
            h_key: usize,
            lp_value_name: *const u16,
            reserved: u32,
            dw_type: u32,
            lp_data: *const u8,
            cb_data: u32,
        ) -> u32;
        fn RegDeleteValueW(h_key: usize, lp_value_name: *const u16) -> u32;
        fn RegCloseKey(h_key: usize) -> u32;
    }

    struct RegKeyGuard(usize);

    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe {
                    RegCloseKey(self.0);
                }
            }
        }
    }

    fn open_hkcu_key(subkey: &str, access: u32) -> Result<RegKeyGuard, u32> {
        let wide_subkey = to_wide(subkey);
        let mut hkey: usize = 0;
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                wide_subkey.as_ptr(),
                0,
                access,
                &mut hkey,
            )
        };
        if status == ERROR_SUCCESS {
            Ok(RegKeyGuard(hkey))
        } else {
            Err(status)
        }
    }

    fn create_hkcu_key(subkey: &str, access: u32) -> Result<RegKeyGuard, u32> {
        let wide_subkey = to_wide(subkey);
        let mut hkey: usize = 0;
        let mut disposition: u32 = 0;
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                wide_subkey.as_ptr(),
                0,
                std::ptr::null(),
                0,
                access,
                std::ptr::null(),
                &mut hkey,
                &mut disposition,
            )
        };
        if status == ERROR_SUCCESS {
            Ok(RegKeyGuard(hkey))
        } else {
            Err(status)
        }
    }

    fn query_value_bytes(hkey: usize, value_name: &str) -> Result<(u32, Vec<u8>), u32> {
        let wide_name = to_wide(value_name);
        let mut val_type: u32 = 0;
        let mut size: u32 = 0;
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                wide_name.as_ptr(),
                std::ptr::null_mut(),
                &mut val_type,
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(status);
        }
        if size == 0 {
            return Ok((val_type, Vec::new()));
        }
        let mut buf = vec![0u8; size as usize];
        let status2 = unsafe {
            RegQueryValueExW(
                hkey,
                wide_name.as_ptr(),
                std::ptr::null_mut(),
                &mut val_type,
                buf.as_mut_ptr(),
                &mut size,
            )
        };
        if status2 != ERROR_SUCCESS {
            return Err(status2);
        }
        buf.truncate(size as usize);
        Ok((val_type, buf))
    }

    pub fn query_windows_autostart_enabled() -> Option<bool> {
        // 1. Check HKCU\...\Run\ChronoKeep
        let run_key = match open_hkcu_key(SUBKEY_RUN, KEY_READ) {
            Ok(k) => k,
            Err(ERROR_FILE_NOT_FOUND) => return Some(false),
            Err(_) => return None,
        };

        let (_, run_bytes) = match query_value_bytes(run_key.0, VALUE_NAME) {
            Ok(v) => v,
            Err(ERROR_FILE_NOT_FOUND) => return Some(false),
            Err(_) => return None,
        };

        let u16_units: Vec<u16> = run_bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&ch| ch != 0)
            .collect();
        let cmd_str = String::from_utf16_lossy(&u16_units);
        if cmd_str.trim().is_empty() {
            return Some(false);
        }

        // 2. Check HKCU\...\Explorer\StartupApproved\Run\ChronoKeep
        let approved_key = match open_hkcu_key(SUBKEY_STARTUP_APPROVED, KEY_READ) {
            Ok(k) => k,
            Err(ERROR_FILE_NOT_FOUND) => return Some(true),
            Err(_) => return Some(true),
        };

        match query_value_bytes(approved_key.0, VALUE_NAME) {
            Ok((val_type, bytes)) if val_type == REG_BINARY => {
                Some(parse_startup_approved_enabled(&bytes))
            }
            Ok(_) => Some(true),
            Err(ERROR_FILE_NOT_FOUND) => Some(true),
            Err(_) => Some(true),
        }
    }

    pub fn apply_windows_autostart(enabled: bool) -> Result<(), String> {
        let wide_name = to_wide(VALUE_NAME);

        if enabled {
            let cur_exe = std::env::current_exe()
                .map_err(|e| format!("Failed to resolve ChronoKeep executable path: {}", e))?;
            let exe_val = format!("\"{}\" --minimized", cur_exe.to_string_lossy());
            let wide_val = to_wide(&exe_val);
            let byte_len = (wide_val.len() * std::mem::size_of::<u16>()) as u32;

            let run_key = create_hkcu_key(SUBKEY_RUN, KEY_SET_VALUE)
                .map_err(|code| format!("Failed to open HKCU Run registry key (code {})", code))?;
            let status = unsafe {
                RegSetValueExW(
                    run_key.0,
                    wide_name.as_ptr(),
                    0,
                    REG_SZ,
                    wide_val.as_ptr() as *const u8,
                    byte_len,
                )
            };
            if status != ERROR_SUCCESS {
                return Err(format!(
                    "Failed to write ChronoKeep autostart entry (code {})",
                    status
                ));
            }
            Ok(())
        } else {
            if let Ok(run_key) = open_hkcu_key(SUBKEY_RUN, KEY_SET_VALUE) {
                let status = unsafe { RegDeleteValueW(run_key.0, wide_name.as_ptr()) };
                if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
                    return Err(format!(
                        "Failed to remove ChronoKeep autostart entry (code {})",
                        status
                    ));
                }
            }
            Ok(())
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    pub fn query_windows_autostart_enabled() -> Option<bool> {
        None
    }

    pub fn apply_windows_autostart(_enabled: bool) -> Result<(), String> {
        Ok(())
    }
}

pub fn query_windows_autostart_enabled() -> Option<bool> {
    imp::query_windows_autostart_enabled()
}

pub fn apply_windows_autostart(enabled: bool) -> Result<(), String> {
    imp::apply_windows_autostart(enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    // S-12: parse_startup_approved_enabled handles Windows Task Manager enabled/disabled blobs
    #[test]
    fn test_parse_startup_approved_enabled_bytes() {
        assert!(parse_startup_approved_enabled(&[
            0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(parse_startup_approved_enabled(&[
            0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(parse_startup_approved_enabled(&[]));
        assert!(!parse_startup_approved_enabled(&[
            0x03, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8
        ]));
        assert!(!parse_startup_approved_enabled(&[
            0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(!parse_startup_approved_enabled(&[
            0x09, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
    }

    #[test]
    fn test_should_apply_windows_autostart_only_when_state_differs() {
        assert!(!should_apply_windows_autostart(Some(true), true));
        assert!(!should_apply_windows_autostart(Some(false), false));
        assert!(should_apply_windows_autostart(Some(true), false));
        assert!(should_apply_windows_autostart(Some(false), true));
        assert!(should_apply_windows_autostart(None, true));
        assert!(should_apply_windows_autostart(None, false));
    }

    #[test]
    fn test_is_autostart_blocked_by_windows() {
        assert!(is_autostart_blocked_by_windows(true, Some(false)));
        assert!(!is_autostart_blocked_by_windows(true, Some(true)));
        assert!(!is_autostart_blocked_by_windows(true, None));
        assert!(!is_autostart_blocked_by_windows(false, Some(false)));
        assert!(!is_autostart_blocked_by_windows(false, Some(true)));
        assert!(!is_autostart_blocked_by_windows(false, None));
    }
}
