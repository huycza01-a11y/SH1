use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct TrackedWindow {
    pub hwnd: Option<String>,
    pub title: String,
    pub found: bool,
    pub rect: Option<[i32; 4]>,        // [left, top, right, bottom]
    pub client_size: Option<[u32; 2]>, // [width, height]
    pub is_minimized: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct WindowTrackingInfo {
    pub scada_window: TrackedWindow,
    pub nox_window: TrackedWindow,
    pub last_updated_iso: String,
}

#[cfg(target_os = "windows")]
pub fn scan_windows(scada_title_needle: &str, nox_title_needle: &str) -> WindowTrackingInfo {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClientRect, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
        IsIconic, IsWindowVisible,
    };

    struct EnumContext<'a> {
        scada_needle: &'a str,
        nox_needle: &'a str,
        scada_win: Option<TrackedWindow>,
        nox_win: Option<TrackedWindow>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
        unsafe {
            let ctx = &mut *(lparam as *mut EnumContext);
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }

            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return 1;
            }

            let mut buf = vec![0u16; (len + 1) as usize];
            let written = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if written <= 0 {
                return 1;
            }

            let title = String::from_utf16_lossy(&buf[..written as usize]);
            let title_lower = title.to_lowercase();

            let inspect_window = |title_str: &str| -> TrackedWindow {
                let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                GetWindowRect(hwnd, &mut rect);
                GetClientRect(hwnd, &mut client);
                let minimized = IsIconic(hwnd) != 0;
                let width = (client.right - client.left).max(0) as u32;
                let height = (client.bottom - client.top).max(0) as u32;

                TrackedWindow {
                    hwnd: Some(format!("{hwnd:p}")),
                    title: title_str.to_string(),
                    found: true,
                    rect: Some([rect.left, rect.top, rect.right, rect.bottom]),
                    client_size: Some([width, height]),
                    is_minimized: minimized,
                }
            };

            if ctx.scada_win.is_none() && !ctx.scada_needle.is_empty() && title_lower.contains(&ctx.scada_needle.to_lowercase()) {
                ctx.scada_win = Some(inspect_window(&title));
            } else if ctx.nox_win.is_none() && !ctx.nox_needle.is_empty() && title_lower.contains(&ctx.nox_needle.to_lowercase()) {
                ctx.nox_win = Some(inspect_window(&title));
            }

            if ctx.scada_win.is_some() && ctx.nox_win.is_some() {
                0
            } else {
                1
            }
        }
    }

    let mut ctx = EnumContext {
        scada_needle: scada_title_needle,
        nox_needle: nox_title_needle,
        scada_win: None,
        nox_win: None,
    };

    unsafe {
        EnumWindows(Some(enum_proc), std::ptr::from_mut(&mut ctx) as LPARAM);
    }

    WindowTrackingInfo {
        scada_window: ctx.scada_win.unwrap_or(TrackedWindow {
            title: scada_title_needle.to_string(),
            found: false,
            ..Default::default()
        }),
        nox_window: ctx.nox_win.unwrap_or(TrackedWindow {
            title: nox_title_needle.to_string(),
            found: false,
            ..Default::default()
        }),
        last_updated_iso: crate::songhoa::events::now_iso(),
    }
}

#[cfg(not(target_os = "windows"))]
pub fn scan_windows(scada_title_needle: &str, nox_title_needle: &str) -> WindowTrackingInfo {
    // Simulated mock tracking for Linux/macOS testing environments
    WindowTrackingInfo {
        scada_window: TrackedWindow {
            hwnd: Some("0x0002041A".to_string()),
            title: scada_title_needle.to_string(),
            found: true,
            rect: Some([100, 100, 1380, 820]),
            client_size: Some([1280, 720]),
            is_minimized: false,
        },
        nox_window: TrackedWindow {
            hwnd: Some("0x000109F2".to_string()),
            title: nox_title_needle.to_string(),
            found: true,
            rect: Some([1400, 100, 1900, 850]),
            client_size: Some([500, 750]),
            is_minimized: false,
        },
        last_updated_iso: crate::songhoa::events::now_iso(),
    }
}
