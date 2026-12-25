use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct TrackedWindow {
    pub hwnd: Option<String>,
    #[serde(default)]
    pub hwnd_val: Option<usize>,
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
                    hwnd_val: Some(hwnd as usize),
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
            hwnd_val: Some(0x0002041A),
            title: scada_title_needle.to_string(),
            found: true,
            rect: Some([100, 100, 1380, 820]),
            client_size: Some([1280, 720]),
            is_minimized: false,
        },
        nox_window: TrackedWindow {
            hwnd: Some("0x000109F2".to_string()),
            hwnd_val: Some(0x000109F2),
            title: nox_title_needle.to_string(),
            found: true,
            rect: Some([1400, 100, 1900, 850]),
            client_size: Some([500, 750]),
            is_minimized: false,
        },
        last_updated_iso: crate::songhoa::events::now_iso(),
    }
}

// ---------------------------------------------------------------------------
// NGÀY 3: DeskDive Virtual Background Input (Click ngầm không cướp chuột)
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
pub fn find_child_render_window(parent_hwnd_val: usize) -> usize {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetClassNameW};

    if parent_hwnd_val == 0 {
        return 0;
    }
    let parent_hwnd = parent_hwnd_val as HWND;

    struct ChildContext {
        target: Option<HWND>,
    }

    unsafe extern "system" fn child_enum_proc(child: HWND, lparam: LPARAM) -> i32 {
        unsafe {
            let ctx = &mut *(lparam as *mut ChildContext);
            let mut class_buf = [0u16; 128];
            let len = GetClassNameW(child, class_buf.as_mut_ptr(), 128);
            if len > 0 {
                let class_name = String::from_utf16_lossy(&class_buf[..len as usize]);
                let lower = class_name.to_lowercase();
                if lower.contains("screenboardclasswindow") || lower.contains("subwin") || lower.contains("renderwindow") {
                    ctx.target = Some(child);
                    return 0; // Found target child
                }
            }
            1
        }
    }

    let mut ctx = ChildContext { target: None };
    unsafe {
        EnumChildWindows(parent_hwnd, Some(child_enum_proc), std::ptr::from_mut(&mut ctx) as LPARAM);
    }

    ctx.target.map(|h| h as usize).unwrap_or(parent_hwnd_val)
}

#[cfg(not(target_os = "windows"))]
pub fn find_child_render_window(parent_hwnd_val: usize) -> usize {
    parent_hwnd_val
}

#[cfg(target_os = "windows")]
pub fn send_virtual_click(hwnd_val: usize, x: i32, y: i32) -> Result<(), String> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP};

    if hwnd_val == 0 {
        return Err("HWND không hợp lệ (0)".into());
    }
    let hwnd = hwnd_val as HWND;
    const MK_LBUTTON: usize = 0x0001;
    let lparam: isize = (((y as u32) << 16) | ((x as u32) & 0xFFFF)) as isize;

    unsafe {
        let r1 = PostMessageW(hwnd, WM_LBUTTONDOWN, MK_LBUTTON, lparam);
        if r1 == 0 {
            return Err("PostMessageW WM_LBUTTONDOWN thất bại".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(35));
        let r2 = PostMessageW(hwnd, WM_LBUTTONUP, 0, lparam);
        if r2 == 0 {
            return Err("PostMessageW WM_LBUTTONUP thất bại".into());
        }
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn send_virtual_click(hwnd_val: usize, x: i32, y: i32) -> Result<(), String> {
    tracing::info!("[Mock Virtual Click] HWND {hwnd_val:#X} at ({x}, {y})");
    Ok(())
}

pub fn send_virtual_double_click(hwnd_val: usize, x: i32, y: i32) -> Result<(), String> {
    send_virtual_click(hwnd_val, x, y)?;
    std::thread::sleep(std::time::Duration::from_millis(80));
    send_virtual_click(hwnd_val, x, y)?;
    Ok(())
}

/// Gửi tín hiệu refresh camera NoxPlayer ngầm:
/// Tự động tính tọa độ tương đối theo kích thước Client của Nox và gửi Virtual Double-Click.
pub fn send_nox_virtual_refresh(nox_win: &TrackedWindow, rel_norm: [f64; 2]) -> Result<String, String> {
    let hwnd_val = nox_win.hwnd_val.ok_or_else(|| "Chưa phát hiện cửa sổ NoxPlayer (HWND trống)".to_string())?;
    let client_sz = nox_win.client_size.unwrap_or([500, 750]);
    let target_child = find_child_render_window(hwnd_val);

    let click_x = ((client_sz[0] as f64 * rel_norm[0].clamp(0.05, 0.95)).round() as i32).max(1);
    let click_y = ((client_sz[1] as f64 * rel_norm[1].clamp(0.05, 0.95)).round() as i32).max(1);

    send_virtual_double_click(target_child, click_x, click_y)?;

    Ok(format!(
        "Đã gửi Virtual Background Click vào NoxPlayer tại [{click_x}, {click_y}] (Target HWND: 0x{target_child:X}) — Không cướp chuột kỹ sư."
    ))
}

// ---------------------------------------------------------------------------
// NGÀY 4: DeskDive HWND Direct Client Capture (PrintWindow / BitBlt)
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
pub fn capture_window_client(hwnd_val: usize) -> Option<image::RgbaImage> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
        SelectObject, BitBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC,
        SRCCOPY,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn PrintWindow(hwnd: HWND, hdcBlt: HDC, nFlags: u32) -> i32;
    }

    if hwnd_val == 0 {
        return None;
    }
    let hwnd = hwnd_val as HWND;

    unsafe {
        let mut client_rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if GetClientRect(hwnd, &mut client_rect) == 0 {
            return None;
        }
        let width = (client_rect.right - client_rect.left).max(0) as u32;
        let height = (client_rect.bottom - client_rect.top).max(0) as u32;
        if width == 0 || height == 0 || width > 7680 || height > 4320 {
            return None;
        }

        let hdc_screen = GetDC(null_mut());
        if hdc_screen.is_null() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(hdc_screen);
        if mem_dc.is_null() {
            ReleaseDC(null_mut(), hdc_screen);
            return None;
        }

        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut core::ffi::c_void = null_mut();
        let hbitmap = CreateDIBSection(
            hdc_screen,
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            null_mut(),
            0,
        );

        if hbitmap.is_null() || bits.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(null_mut(), hdc_screen);
            return None;
        }

        let old_bmp = SelectObject(mem_dc, hbitmap);

        // PW_RENDERFULLCONTENT is 2 (chụp cả nội dung Direct3D / Layered window trên Win8.1+)
        const PW_RENDERFULLCONTENT: u32 = 2;
        let mut print_ok = PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT) != 0;

        if !print_ok {
            // Thử fallback 1: PrintWindow cờ mặc định 0
            print_ok = PrintWindow(hwnd, mem_dc, 0) != 0;
        }

        if !print_ok {
            // Thử fallback 2: BitBlt trực tiếp từ Window DC
            let win_dc = GetDC(hwnd);
            if !win_dc.is_null() {
                let blt_res = BitBlt(
                    mem_dc,
                    0,
                    0,
                    width as i32,
                    height as i32,
                    win_dc,
                    0,
                    0,
                    SRCCOPY,
                );
                ReleaseDC(hwnd, win_dc);
                if blt_res != 0 {
                    print_ok = true;
                }
            }
        }

        let img = if print_ok {
            let total_bytes = (width as usize) * (height as usize) * 4;
            let bgra_slice = std::slice::from_raw_parts(bits as *const u8, total_bytes);
            let mut rgba_vec = Vec::with_capacity(total_bytes);
            for chunk in bgra_slice.chunks_exact(4) {
                // Đổi BGRA của Win32 GDI sang RGBA chuẩn
                rgba_vec.push(chunk[2]); // R
                rgba_vec.push(chunk[1]); // G
                rgba_vec.push(chunk[0]); // B
                rgba_vec.push(255u8);   // A
            }
            image::RgbaImage::from_raw(width, height, rgba_vec)
        } else {
            None
        };

        SelectObject(mem_dc, old_bmp);
        DeleteObject(hbitmap);
        DeleteDC(mem_dc);
        ReleaseDC(null_mut(), hdc_screen);

        img
    }
}

#[cfg(not(target_os = "windows"))]
pub fn capture_window_client(_hwnd_val: usize) -> Option<image::RgbaImage> {
    None
}

// ---------------------------------------------------------------------------
// NGÀY 6: Watchdog & Phục hồi cửa sổ
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
pub fn restore_window(hwnd_val: usize) -> Result<(), String> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_RESTORE};
    if hwnd_val == 0 {
        return Err("HWND không hợp lệ".into());
    }
    let hwnd = hwnd_val as HWND;
    unsafe {
        ShowWindow(hwnd, SW_RESTORE);
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn restore_window(_hwnd_val: usize) -> Result<(), String> {
    Ok(())
}

#[cfg(target_os = "windows")]
pub fn is_window_alive(hwnd_val: usize) -> bool {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindow;
    if hwnd_val == 0 {
        return false;
    }
    let hwnd = hwnd_val as HWND;
    unsafe { IsWindow(hwnd) != 0 }
}

#[cfg(not(target_os = "windows"))]
pub fn is_window_alive(_hwnd_val: usize) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tracked_window_defaults() {
        let win = TrackedWindow::default();
        assert!(!win.found);
        assert!(!win.is_minimized);
        assert_eq!(win.hwnd, None);
        assert_eq!(win.rect, None);
    }

    #[test]
    fn test_nox_virtual_refresh_calculation() {
        let win = TrackedWindow {
            hwnd: Some("0x1234".to_string()),
            hwnd_val: Some(0x1234),
            title: "NoxPlayer1".to_string(),
            found: true,
            rect: Some([100, 100, 600, 850]),
            client_size: Some([500, 750]),
            is_minimized: false,
        };

        let res = send_nox_virtual_refresh(&win, [0.5, 0.5]);
        assert!(res.is_ok());
        let msg = res.unwrap();
        assert!(msg.contains("250"));
        assert!(msg.contains("375"));
    }

    #[test]
    fn test_window_tracking_info_serialization() {
        let info = scan_windows("UltraViewer", "NoxPlayer1");
        let json_str = serde_json::to_string(&info).unwrap();
        assert!(json_str.contains("scada_window"));
        assert!(json_str.contains("nox_window"));
    }
}
