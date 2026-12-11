use crate::config::{CaptureMode, CaptureRect, HotkeyConfig};
use crate::state::{AppCommand, AppState, RecordingStatus};
use std::ffi::c_void;
use std::sync::{Arc, OnceLock};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, EndPaint, FillRect,
    InvalidateRect, Polygon, Rectangle, SelectObject, SetBkMode, SetTextColor, TextOutW, HBRUSH,
    HDC, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::Foundation::POINT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowLongPtrW,
    PostMessageW, RegisterClassW, SetLayeredWindowAttributes, SetWindowDisplayAffinity,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW,
    GWL_EXSTYLE, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTLEFT, HTRIGHT, HTTOP,
    HTTOPLEFT, HTTOPRIGHT, HTTRANSPARENT, LWA_COLORKEY, MINMAXINFO, MSG, SWP_NOACTIVATE,
    SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_DESTROY,
    WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_HOTKEY, WM_NCHITTEST, WM_PAINT,
    WM_SIZING, WM_WINDOWPOSCHANGED, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

pub const FRAME_MARGIN: i32 = 10;
pub const TOP_BAR_HEIGHT: i32 = 26;
const COLORKEY_MAGENTA: COLORREF = COLORREF(0x00FF00FF); // R=255, G=0, B=255

const WM_APP_SYNC_OVERLAY: u32 = WM_APP + 1;
const WM_APP_REBIND_HOTKEYS: u32 = WM_APP + 2;

const HK_RECORD_STOP: i32 = 1;
const HK_PAUSE_RESUME: i32 = 2;
const HK_SCREENSHOT: i32 = 3;
const HK_TOGGLE_OVERLAY: i32 = 4;
const HK_OPEN_FOLDER: i32 = 5;
const HK_TOGGLE_FPS: i32 = 6;

static OVERLAY_STATE: OnceLock<Arc<AppState>> = OnceLock::new();

pub fn spawn_overlay_thread(state: Arc<AppState>) {
    let _ = OVERLAY_STATE.set(state.clone());
    std::thread::Builder::new()
        .name("opalcam-overlay".into())
        .spawn(move || unsafe {
            run_overlay_loop(state);
        })
        .expect("Failed to spawn overlay thread");
}

pub fn notify_overlay_sync(state: &AppState) {
    if let Ok(guard) = state.overlay_hwnd.lock() {
        if let Some(raw) = *guard {
            let hwnd = HWND(raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(hwnd, WM_APP_SYNC_OVERLAY, WPARAM(0), LPARAM(0));
            }
        }
    }
}

pub fn notify_overlay_rebind_hotkeys(state: &AppState) {
    if let Ok(guard) = state.overlay_hwnd.lock() {
        if let Some(raw) = *guard {
            let hwnd = HWND(raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(hwnd, WM_APP_REBIND_HOTKEYS, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn capture_to_window_rect(cap: CaptureRect) -> (i32, i32, i32, i32) {
    let cap = cap.clamped_even();
    let wx = cap.x - FRAME_MARGIN;
    let wy = cap.y - TOP_BAR_HEIGHT;
    let ww = cap.width as i32 + FRAME_MARGIN * 2;
    let wh = cap.height as i32 + TOP_BAR_HEIGHT + FRAME_MARGIN;
    (wx, wy, ww, wh)
}

unsafe fn register_all_hotkeys(hwnd: HWND, hk: &HotkeyConfig) {
    for id in 1..=6 {
        let _ = UnregisterHotKey(hwnd, id);
    }
    let reg = |id: i32, vk: u32, mods: u32, enabled: bool| {
        if !enabled {
            return;
        }
        let mut m = MOD_NOREPEAT;
        if (mods & 1) != 0 {
            m |= MOD_ALT;
        }
        if (mods & 2) != 0 {
            m |= MOD_CONTROL;
        }
        if (mods & 4) != 0 {
            m |= MOD_SHIFT;
        }
        let _ = RegisterHotKey(hwnd, id, HOT_KEY_MODIFIERS(m.0), vk);
    };
    reg(HK_RECORD_STOP, hk.record_stop.vk, hk.record_stop.modifiers, hk.record_stop_enabled);
    reg(HK_PAUSE_RESUME, hk.pause_resume.vk, hk.pause_resume.modifiers, hk.pause_resume_enabled);
    reg(HK_SCREENSHOT, hk.screenshot.vk, hk.screenshot.modifiers, hk.screenshot_enabled);
    reg(HK_TOGGLE_OVERLAY, hk.toggle_overlay.vk, hk.toggle_overlay.modifiers, hk.toggle_overlay_enabled);
    reg(HK_OPEN_FOLDER, hk.open_folder.vk, hk.open_folder.modifiers, hk.open_folder_enabled);
    reg(HK_TOGGLE_FPS, hk.toggle_fps.vk, hk.toggle_fps.modifiers, hk.toggle_fps_enabled);
}

unsafe fn sync_overlay_window(hwnd: HWND, state: &AppState) {
    let (cap, visible, status, mode) = {
        let cfg = state.config.lock().unwrap();
        let status = state.status();
        (cfg.capture_rect, cfg.overlay_visible, status, cfg.mode)
    };

    let should_show = visible && mode == CaptureMode::ScreenRegion;
    let is_active_rec = matches!(
        status,
        RecordingStatus::Countdown(_) | RecordingStatus::Recording | RecordingStatus::Paused
    );

    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    let desired_ex = if is_active_rec {
        ex | WS_EX_TRANSPARENT.0
    } else {
        ex & !WS_EX_TRANSPARENT.0
    };
    if desired_ex != ex {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, desired_ex as isize);
    }

    let (wx, wy, ww, wh) = capture_to_window_rect(cap);
    let _ = SetWindowPos(
        hwnd,
        None,
        wx,
        wy,
        ww,
        wh,
        SWP_NOZORDER | SWP_NOACTIVATE,
    );

    let _ = ShowWindow(
        hwnd,
        if should_show {
            SW_SHOWNOACTIVATE
        } else {
            SW_HIDE
        },
    );
    let _ = InvalidateRect(hwnd, None, true);
}

unsafe fn run_overlay_loop(state: Arc<AppState>) {
    let hinstance = GetModuleHandleW(None).unwrap_or_default();
    let class_name = w!("OpalCamTargetOverlayClass");
    let bg_brush = CreateSolidBrush(COLORKEY_MAGENTA);

    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(overlay_wnd_proc),
        hInstance: hinstance.into(),
        hbrBackground: bg_brush,
        lpszClassName: class_name,
        ..Default::default()
    };
    RegisterClassW(&wc);

    let (cap, hk, should_show) = {
        let cfg = state.config.lock().unwrap();
        (
            cfg.capture_rect,
            cfg.hotkeys.clone(),
            cfg.overlay_visible && cfg.mode == CaptureMode::ScreenRegion,
        )
    };
    let (wx, wy, ww, wh) = capture_to_window_rect(cap);

    let hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
        class_name,
        w!("OpalCam Target Frame"),
        WS_POPUP,
        wx,
        wy,
        ww,
        wh,
        None,
        None,
        hinstance,
        None,
    )
    .unwrap_or_default();

    if hwnd.is_invalid() {
        return;
    }

    let _ = SetLayeredWindowAttributes(hwnd, COLORKEY_MAGENTA, 0, LWA_COLORKEY);
    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    let corner_pref = DWMWCP_DONOTROUND;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &corner_pref as *const _ as *const c_void,
        std::mem::size_of_val(&corner_pref) as u32,
    );

    *state.overlay_hwnd.lock().unwrap() = Some(hwnd.0 as isize);
    register_all_hotkeys(hwnd, &hk);

    let _ = ShowWindow(
        hwnd,
        if should_show {
            SW_SHOWNOACTIVATE
        } else {
            SW_HIDE
        },
    );

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    for id in 1..=6 {
        let _ = UnregisterHotKey(hwnd, id);
    }
    let _ = DeleteObject(bg_brush);
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_APP_SYNC_OVERLAY => {
            if let Some(state) = OVERLAY_STATE.get() {
                sync_overlay_window(hwnd, state);
            }
            LRESULT(0)
        }
        WM_APP_REBIND_HOTKEYS => {
            if let Some(state) = OVERLAY_STATE.get() {
                let hk = state.config.lock().unwrap().hotkeys.clone();
                register_all_hotkeys(hwnd, &hk);
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            if let Some(state) = OVERLAY_STATE.get() {
                let cmd = match wparam.0 as i32 {
                    HK_RECORD_STOP => Some(AppCommand::ToggleRecord),
                    HK_PAUSE_RESUME => Some(AppCommand::TogglePause),
                    HK_SCREENSHOT => Some(AppCommand::TakeScreenshot),
                    HK_TOGGLE_OVERLAY => Some(AppCommand::ToggleOverlay),
                    HK_OPEN_FOLDER => Some(AppCommand::OpenOutputFolder),
                    HK_TOGGLE_FPS => Some(AppCommand::ToggleFpsOverlay),
                    _ => None,
                };
                if let Some(c) = cmd {
                    state.send_command(c);
                }
            }
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
            mmi.ptMinTrackSize.x = 160 + FRAME_MARGIN * 2;
            mmi.ptMinTrackSize.y = 120 + TOP_BAR_HEIGHT + FRAME_MARGIN;
            // Prevent Win32 default max track clamping when framing the full primary monitor
            mmi.ptMaxTrackSize.x = 32_768;
            mmi.ptMaxTrackSize.y = 32_768;
            mmi.ptMaxSize.x = 32_768;
            mmi.ptMaxSize.y = 32_768;
            LRESULT(0)
        }
        WM_SIZING => {
            let rc = &mut *(lparam.0 as *mut RECT);
            let raw_cap_w = (rc.right - rc.left - FRAME_MARGIN * 2).max(160);
            let raw_cap_h = (rc.bottom - rc.top - TOP_BAR_HEIGHT - FRAME_MARGIN).max(120);
            let even_w = raw_cap_w & !1;
            let even_h = raw_cap_h & !1;
            let target_win_w = even_w + FRAME_MARGIN * 2;
            let target_win_h = even_h + TOP_BAR_HEIGHT + FRAME_MARGIN;
            // Anchor left/top or right/bottom depending on drag edge (1,4,7 = left; 3,4,5 = top)
            let edge = wparam.0 as u32;
            if matches!(edge, 1 | 4 | 7) {
                rc.left = rc.right - target_win_w;
            } else {
                rc.right = rc.left + target_win_w;
            }
            if matches!(edge, 3 | 4 | 5) {
                rc.top = rc.bottom - target_win_h;
            } else {
                rc.bottom = rc.top + target_win_h;
            }
            LRESULT(1)
        }
        WM_WINDOWPOSCHANGED => {
            if let Some(state) = OVERLAY_STATE.get() {
                let mut rc = RECT::default();
                if windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rc).is_ok() {
                    let cap_x = rc.left + FRAME_MARGIN;
                    let cap_y = rc.top + TOP_BAR_HEIGHT;
                    let cap_w = ((rc.right - rc.left - FRAME_MARGIN * 2).max(160) as u32) & !1;
                    let cap_h =
                        ((rc.bottom - rc.top - TOP_BAR_HEIGHT - FRAME_MARGIN).max(120) as u32) & !1;
                    let new_rect = CaptureRect {
                        x: cap_x,
                        y: cap_y,
                        width: cap_w,
                        height: cap_h,
                    };
                    if let Ok(mut cfg) = state.config.try_lock() {
                        if cfg.capture_rect != new_rect {
                            cfg.capture_rect = new_rect;
                        }
                    }
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_EXITSIZEMOVE => {
            if let Some(state) = OVERLAY_STATE.get() {
                if let Ok(cfg) = state.config.lock() {
                    cfg.save();
                }
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let Some(state) = OVERLAY_STATE.get() else {
                return LRESULT(HTTRANSPARENT as isize);
            };
            if state.status() != RecordingStatus::Idle {
                return LRESULT(HTTRANSPARENT as isize);
            }
            let mut rc = RECT::default();
            if windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rc).is_err() {
                return LRESULT(HTTRANSPARENT as isize);
            }
            let x = (lparam.0 & 0xFFFF) as i16 as i32 - rc.left;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 - rc.top;
            let ww = rc.right - rc.left;
            let wh = rc.bottom - rc.top;

            let cap_left = FRAME_MARGIN;
            let cap_top = TOP_BAR_HEIGHT;
            let cap_right = ww - FRAME_MARGIN;
            let cap_bottom = wh - FRAME_MARGIN;

            // Top-left info pill drag handle
            if x >= FRAME_MARGIN - 2 && x <= FRAME_MARGIN + 150 && y >= 2 && y <= TOP_BAR_HEIGHT - 2
            {
                return LRESULT(HTCAPTION as isize);
            }

            // Center crosshair move handle (36x36)
            let cx = (cap_left + cap_right) / 2;
            let cy = (cap_top + cap_bottom) / 2;
            if (x - cx).abs() <= 18 && (y - cy).abs() <= 18 {
                return LRESULT(HTCAPTION as isize);
            }

            // Resize handles & frame borders
            let grip = 14;
            let near_left = x <= cap_left + 4;
            let near_right = x >= cap_right - 4;
            let near_top = y >= cap_top - 10 && y <= cap_top + 4;
            let near_bottom = y >= cap_bottom - 4;

            if x <= cap_left + grip && y >= cap_top - 10 && y <= cap_top + grip {
                return LRESULT(HTTOPLEFT as isize);
            }
            if x >= cap_right - grip && y >= cap_top - 10 && y <= cap_top + grip {
                return LRESULT(HTTOPRIGHT as isize);
            }
            if x <= cap_left + grip && y >= cap_bottom - grip {
                return LRESULT(HTBOTTOMLEFT as isize);
            }
            if x >= cap_right - grip && y >= cap_bottom - grip {
                return LRESULT(HTBOTTOMRIGHT as isize);
            }
            if near_left {
                return LRESULT(HTLEFT as isize);
            }
            if near_right {
                return LRESULT(HTRIGHT as isize);
            }
            if near_top {
                return LRESULT(HTTOP as isize);
            }
            if near_bottom {
                return LRESULT(HTBOTTOM as isize);
            }

            LRESULT(HTTRANSPARENT as isize)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc: HDC = BeginPaint(hwnd, &mut ps);
            paint_overlay(hwnd, hdc);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DESTROY => {
            windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn paint_overlay(hwnd: HWND, hdc: HDC) {
    let mut rc = RECT::default();
    if windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc).is_err() {
        return;
    }
    let ww = rc.right;
    let wh = rc.bottom;

    // Fill entire client rect with colorkey magenta (invisible & click-through)
    let mag_brush = CreateSolidBrush(COLORKEY_MAGENTA);
    FillRect(hdc, &rc, mag_brush);
    let _ = DeleteObject(mag_brush);

    let (status, cap_w, cap_h) = if let Some(state) = OVERLAY_STATE.get() {
        let cfg = state.config.lock().unwrap();
        let c = cfg.capture_rect.clamped_even();
        (state.status(), c.width, c.height)
    } else {
        (RecordingStatus::Idle, (ww - FRAME_MARGIN * 2) as u32, (wh - TOP_BAR_HEIGHT - FRAME_MARGIN) as u32)
    };

    let (frame_color, badge_text) = match status {
        RecordingStatus::Idle => (
            COLORREF(0x0040E600), // Bright green (#00E640)
            format!(" {} x {} ", cap_w, cap_h),
        ),
        RecordingStatus::Recording | RecordingStatus::Finalizing => (
            COLORREF(0x002A2AFF), // Bright red (#FF2A2A)
            format!(" ● REC  {} x {} ", cap_w, cap_h),
        ),
        RecordingStatus::Countdown(sec) => (
            COLORREF(0x002A2AFF),
            format!(" ● {}  {} x {} ", sec, cap_w, cap_h),
        ),
        RecordingStatus::Paused => (
            COLORREF(0x0000B3FF), // Bright amber (#FFB300)
            format!(" || PAUSED  {} x {} ", cap_w, cap_h),
        ),
    };

    // Outer frame sits OUTSIDE the capture area [FRAME_MARGIN..ww-FRAME_MARGIN, TOP_BAR_HEIGHT..wh-FRAME_MARGIN]
    let bx0 = FRAME_MARGIN - 3;
    let by0 = TOP_BAR_HEIGHT - 3;
    let bx1 = ww - FRAME_MARGIN + 3;
    let by1 = wh - FRAME_MARGIN + 3;

    let null_brush = windows::Win32::Graphics::Gdi::GetStockObject(
        windows::Win32::Graphics::Gdi::NULL_BRUSH,
    );
    let old_brush = SelectObject(hdc, null_brush);

    // Subtle dark outer border for contrast against bright white windows
    let dark_pen = CreatePen(PS_SOLID, 1, COLORREF(0x00181818));
    let old_pen = SelectObject(hdc, dark_pen);
    let _ = Rectangle(hdc, bx0 - 1, by0 - 1, bx1 + 1, by1 + 1);
    let _ = SelectObject(hdc, old_pen);
    let _ = DeleteObject(dark_pen);

    // Primary 3px colored frame border
    let frame_pen = CreatePen(PS_SOLID, 3, frame_color);
    let old_pen = SelectObject(hdc, frame_pen);
    let _ = Rectangle(hdc, bx0 + 1, by0 + 1, bx1 - 1, by1 - 1);
    let _ = SelectObject(hdc, old_pen);
    let _ = DeleteObject(frame_pen);
    let _ = SelectObject(hdc, old_brush);

    // Top-left status/dimension pill badge
    let pill_rect = RECT {
        left: FRAME_MARGIN - 2,
        top: 2,
        right: (FRAME_MARGIN + 150).min(ww - FRAME_MARGIN),
        bottom: TOP_BAR_HEIGHT - 4,
    };
    let pill_brush = CreateSolidBrush(frame_color);
    FillRect(hdc, &pill_rect, pill_brush);
    let _ = DeleteObject(pill_brush);

    let font = CreateFontW(
        15,
        0,
        0,
        0,
        700,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        w!("Segoe UI"),
    );
    let old_font = SelectObject(hdc, font);
    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(
        hdc,
        if status == RecordingStatus::Idle || status == RecordingStatus::Paused {
            COLORREF(0x00101010)
        } else {
            COLORREF(0x00FFFFFF)
        },
    );
    let wide_badge: Vec<u16> = badge_text.encode_utf16().collect();
    let _ = TextOutW(hdc, pill_rect.left + 4, pill_rect.top + 2, &wide_badge);
    let _ = SelectObject(hdc, old_font);
    let _ = DeleteObject(font);

    // Resize grips and center move crosshair only when Idle
    if status == RecordingStatus::Idle {
        // Light green fill (#BDF28A) with crisp 1px black border, matching classic oCam
        let grip_brush = CreateSolidBrush(COLORREF(0x008AF2BD));
        let dark_border: HBRUSH = CreateSolidBrush(COLORREF(0x00101010));
        let cap_left = FRAME_MARGIN;
        let cap_top = TOP_BAR_HEIGHT;
        let cap_right = ww - FRAME_MARGIN;
        let cap_bottom = wh - FRAME_MARGIN;
        let mx = (cap_left + cap_right) / 2;
        let my = (cap_top + cap_bottom) / 2;

        let pts = [
            (bx0, by0),
            (mx, by0),
            (bx1, by0),
            (bx0, my),
            (bx1, my),
            (bx0, by1),
            (mx, by1),
            (bx1, by1),
        ];
        for (px, py) in pts {
            let r_outer = RECT {
                left: px - 6,
                top: py - 6,
                right: px + 6,
                bottom: py + 6,
            };
            FillRect(hdc, &r_outer, dark_border);
            let r_in = RECT {
                left: px - 5,
                top: py - 5,
                right: px + 5,
                bottom: py + 5,
            };
            FillRect(hdc, &r_in, grip_brush);
        }

        // Center 4-way green arrow move handle (transparent background, crisp dark outline)
        let arrow_pts = [
            POINT { x: mx, y: my - 16 },     // top tip
            POINT { x: mx + 6, y: my - 9 },  // top-right head
            POINT { x: mx + 2, y: my - 9 },
            POINT { x: mx + 2, y: my - 2 },
            POINT { x: mx + 9, y: my - 2 },
            POINT { x: mx + 9, y: my - 6 },
            POINT { x: mx + 16, y: my },     // right tip
            POINT { x: mx + 9, y: my + 6 },
            POINT { x: mx + 9, y: my + 2 },
            POINT { x: mx + 2, y: my + 2 },
            POINT { x: mx + 2, y: my + 9 },
            POINT { x: mx + 6, y: my + 9 },
            POINT { x: mx, y: my + 16 },     // bottom tip
            POINT { x: mx - 6, y: my + 9 },
            POINT { x: mx - 2, y: my + 9 },
            POINT { x: mx - 2, y: my + 2 },
            POINT { x: mx - 9, y: my + 2 },
            POINT { x: mx - 9, y: my + 6 },
            POINT { x: mx - 16, y: my },     // left tip
            POINT { x: mx - 9, y: my - 6 },
            POINT { x: mx - 9, y: my - 2 },
            POINT { x: mx - 2, y: my - 2 },
            POINT { x: mx - 2, y: my - 9 },
            POINT { x: mx - 6, y: my - 9 },
        ];
        let arrow_pen = CreatePen(PS_SOLID, 1, COLORREF(0x00103010));
        let arrow_fill = CreateSolidBrush(COLORREF(0x0024CC52));
        let old_p = SelectObject(hdc, arrow_pen);
        let old_b = SelectObject(hdc, arrow_fill);
        let _ = Polygon(hdc, &arrow_pts);
        let _ = SelectObject(hdc, old_b);
        let _ = SelectObject(hdc, old_p);
        let _ = DeleteObject(arrow_pen);
        let _ = DeleteObject(arrow_fill);

        let _ = DeleteObject(grip_brush);
        let _ = DeleteObject(dark_border);
    }
}
