//! Status overlay: a small always-on-top frameless window, like the Python
//! app's StatusWindow — "Recording..." while F9 is held, "Transcribing..."
//! after release, hidden once the text is typed.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    Arc, BeginPaint, CreateFontW, CreatePen, CreateRoundRectRgn, CreateSolidBrush, DeleteObject,
    Ellipse, EndPaint, FillRect, InvalidateRect, LineTo, MonitorFromPoint, MoveToEx, RoundRect,
    SelectObject, SetBkMode, SetTextColor, SetWindowRgn, TextOutW, HBRUSH, HDC, HGDIOBJ,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForSystem, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW, LoadCursorW,
    PostMessageW, RegisterClassW, SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TranslateMessage, CS_HREDRAW, CS_VREDRAW, IDC_ARROW, LWA_ALPHA, MSG,
    SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE,
    SW_SHOWNOACTIVATE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_LBUTTONDOWN, WM_PAINT, WM_TIMER,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const WIDTH: i32 = 225;
const HEIGHT: i32 = 50;
const MARGIN_BOTTOM: i32 = 8;

// Record-all widget geometry: half-size card, timer font unchanged.
const REC_WIDTH: i32 = 150;
const REC_HEIGHT: i32 = 38;
const REC_MARGIN: i32 = 20;

/// Pixel scale for the DPI of the monitor the widget will appear on
/// (1.0 at 96 DPI). GetDpiForWindow can lag for a hidden window, so the
/// target position decides the monitor, not the window itself.
fn scale_for(state: u32) -> f32 {
    let (x, y) = unsafe { position_for(state, 1.0) };
    let pt = POINT { x, y };
    let dpi = unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut dx = 0u32;
        let mut dy = 0u32;
        if !mon.is_null()
            && GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) == 0
            && dx > 0
        {
            dx
        } else {
            GetDpiForSystem()
        }
    };
    static LOGGED: OnceLock<()> = OnceLock::new();
    let _ =
        LOGGED.get_or_init(|| log::info!("status overlay DPI={dpi} scale={}", dpi as f32 / 96.0));
    dpi as f32 / 96.0
}

fn scale() -> f32 {
    scale_for(STATE.load(Ordering::Relaxed))
}

fn s(v: i32, k: f32) -> i32 {
    (v as f32 * k).round() as i32
}

const WM_SET_STATE: u32 = WM_APP + 1;
const STATE_HIDDEN: u32 = 0;
const STATE_RECORDING: u32 = 1;
const STATE_TRANSCRIBING: u32 = 2;
const STATE_REC_ALL: u32 = 3;
const STATE_TRANS_ALL: u32 = 4;

// Stored as usize: HWND is a raw pointer, which is not Send.
static HWND: OnceLock<usize> = OnceLock::new();
static STATE: AtomicU32 = AtomicU32::new(STATE_HIDDEN);
/// The F6 toggle, set by main; the widget's stop button calls it.
static STOP_CB: OnceLock<Arc<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Wire the F6 toggle so the widget's stop button can fire it.
pub fn set_stop_handler(cb: Arc<dyn Fn() + Send + Sync>) {
    let _ = STOP_CB.set(cb);
}

/// Create the overlay thread. Call once at startup; the window is created
/// hidden and only appears on the first dictation.
pub fn spawn() {
    if std::thread::Builder::new()
        .name("status-ui".into())
        .spawn(window_thread)
        .is_err()
    {
        log::error!("status window thread failed to start");
    }
}

pub fn recording() {
    post(STATE_RECORDING);
}

pub fn transcribing() {
    post(STATE_TRANSCRIBING);
}

/// F6 record-all capture running: widget with LED, timer, pause and stop.
pub fn rec_all() {
    post(STATE_REC_ALL);
}

/// F6 capture stopped, transcription running: widget frozen on
/// "Transcribing…", like the Python set_transcribing.
pub fn trans_all() {
    post(STATE_TRANS_ALL);
}

pub fn hide() {
    post(STATE_HIDDEN);
}

fn post(state: u32) {
    if let Some(&h) = HWND.get() {
        unsafe {
            PostMessageW(h as HWND, WM_SET_STATE, state as WPARAM, 0);
        }
    }
}

fn window_thread() {
    unsafe {
        // Must be set before any window is created.
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let k = scale();
        let hinst = GetModuleHandleW(std::ptr::null());
        let class_name = wide("WhisperStatus");
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            lpszClassName: class_name.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&class);

        let (x, y) = position_for(STATE_HIDDEN, k);
        let (w, h) = (s(WIDTH, k), s(HEIGHT, k));
        let hwnd = CreateWindowExW(
            (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE)
                as WINDOW_EX_STYLE,
            class_name.as_ptr(),
            std::ptr::null(),
            WS_POPUP as WINDOW_STYLE,
            x,
            y,
            w,
            h,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            log::error!("status window creation failed");
            return;
        }
        // Rounded corners + uniform alpha, like the Python window's
        // translucent rounded card.
        let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, s(10, k), s(10, k));
        SetWindowRgn(hwnd, rgn, 1);
        SetLayeredWindowAttributes(hwnd, 0, 220, LWA_ALPHA);
        let _ = HWND.set(hwnd as usize);
        // 2 Hz refresh for the record widget's timer and LED.
        SetTimer(hwnd, 1, 500, None);

        let mut msg: MSG = std::mem::zeroed();
        loop {
            if GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) <= 0 {
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SET_STATE => {
            STATE.store(wp as u32, Ordering::Relaxed);
            if wp == STATE_HIDDEN as WPARAM {
                ShowWindow(hwnd, SW_HIDE);
            } else {
                apply_geometry(hwnd);
                // HWND_TOPMOST explicitly: the taskbar is topmost too, and
                // this window never activates, so without the raise it can
                // end up behind the taskbar at the bottom edge.
                let (x, y) = position_for(wp as u32, scale());
                SetWindowPos(
                    hwnd,
                    -1isize as HWND, // HWND_TOPMOST
                    x,
                    y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE,
                );
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            InvalidateRect(hwnd, std::ptr::null(), 1);
            0
        }
        WM_TIMER => {
            // Timer + LED live only in the record-all widget.
            if STATE.load(Ordering::Relaxed) == STATE_REC_ALL {
                InvalidateRect(hwnd, std::ptr::null(), 1);
            }
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            paint(dc);
            EndPaint(hwnd, &ps);
            0
        }
        WM_LBUTTONDOWN => {
            let x = (lp & 0xFFFF) as i16 as i32;
            let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
            let state = STATE.load(Ordering::Relaxed);
            let k = scale();
            if state == STATE_REC_ALL {
                // Pause and stop buttons, like the Python widget.
                if in_rect(x, y, s(94, k), s(7, k), s(24, k)) {
                    crate::recorder::toggle_pause();
                    InvalidateRect(hwnd, std::ptr::null(), 1);
                    return 0;
                }
                if in_rect(x, y, s(122, k), s(7, k), s(24, k)) {
                    if let Some(cb) = STOP_CB.get() {
                        cb();
                    }
                    return 0;
                }
                return 0; // clicks elsewhere don't dismiss a running capture
            }
            // Dictation widget: click dismisses, like the Python close button.
            ShowWindow(hwnd, SW_HIDE);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Size + rounded region per state: dictation card bottom-center, record
/// widget bottom-right (Python geometry).
unsafe fn apply_geometry(hwnd: HWND) {
    let k = scale();
    let state = STATE.load(Ordering::Relaxed);
    let (w, h) = if state == STATE_REC_ALL || state == STATE_TRANS_ALL {
        (s(REC_WIDTH, k), s(REC_HEIGHT, k))
    } else {
        (s(WIDTH, k), s(HEIGHT, k))
    };
    let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, s(10, k), s(10, k));
    SetWindowRgn(hwnd, rgn, 1);
    SetWindowPos(
        hwnd,
        std::ptr::null_mut(),
        0,
        0,
        w,
        h,
        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
    );
}

fn in_rect(x: i32, y: i32, rx: i32, ry: i32, size: i32) -> bool {
    x >= rx && x < rx + size && y >= ry && y < ry + size
}

unsafe fn paint(dc: HDC) {
    let Some(&h) = HWND.get() else {
        return;
    };
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    GetClientRect(h as HWND, &mut rc);

    let white = 5 as HBRUSH; // COLOR_WINDOW + 1
    FillRect(dc, &rc, white);

    let state = STATE.load(Ordering::Relaxed);
    if state == STATE_REC_ALL || state == STATE_TRANS_ALL {
        paint_rec(dc, rc, state, scale());
        return;
    }
    let text = if state == STATE_RECORDING {
        wide("Recording...")
    } else {
        wide("Transcribing...")
    };
    let k = scale();

    // Title, like the Python BaseWindow's title bar.
    let title_font = CreateFontW(
        -s(8, k),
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
        wide("Segoe UI").as_ptr(),
    );
    let old = SelectObject(dc, title_font as HGDIOBJ);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, 0x00_40_40_40);
    let title = wide("WhisperWriter");
    let _ = windows_sys::Win32::Graphics::Gdi::SetTextAlign(
        dc,
        windows_sys::Win32::Graphics::Gdi::TA_CENTER,
    );
    TextOutW(
        dc,
        rc.right / 2,
        s(4, k),
        title.as_ptr(),
        (title.len() - 1) as i32,
    );
    SelectObject(dc, old);
    DeleteObject(title_font as HGDIOBJ);

    // Content row, vertically centered below the title.
    let cy = (rc.top + rc.bottom) / 2 + s(9, k);
    let icon_cx = rc.right / 2 - s(34, k);

    let gray = 0x00_40_40_40u32;
    let pen = CreatePen(PS_SOLID, s(1, k).max(1), gray);
    let old_pen = SelectObject(dc, pen as HGDIOBJ);
    if state == STATE_RECORDING {
        // Microphone: capsule, holder arc, stem and base — like the
        // Python window's microphone.png.
        let brush = CreateSolidBrush(gray);
        let old_brush = SelectObject(dc, brush as HGDIOBJ);
        RoundRect(
            dc,
            icon_cx - s(4, k),
            cy - s(10, k),
            icon_cx + s(4, k),
            cy - s(1, k),
            s(8, k),
            s(8, k),
        );
        SelectObject(dc, old_brush);
        DeleteObject(brush as HGDIOBJ);
        Arc(
            dc,
            icon_cx - s(7, k),
            cy - s(8, k),
            icon_cx + s(7, k),
            cy + s(5, k),
            icon_cx - s(7, k),
            cy - s(1, k),
            icon_cx + s(7, k),
            cy - s(1, k),
        );
        MoveToEx(dc, icon_cx, cy + s(5, k), std::ptr::null_mut());
        LineTo(dc, icon_cx, cy + s(9, k));
        MoveToEx(dc, icon_cx - s(4, k), cy + s(9, k), std::ptr::null_mut());
        LineTo(dc, icon_cx + s(4, k), cy + s(9, k));
    } else {
        // Writing lines, like the Python window's pencil.png.
        MoveToEx(dc, icon_cx - s(7, k), cy - s(5, k), std::ptr::null_mut());
        LineTo(dc, icon_cx + s(7, k), cy - s(5, k));
        MoveToEx(dc, icon_cx - s(7, k), cy - s(1, k), std::ptr::null_mut());
        LineTo(dc, icon_cx + s(4, k), cy - s(1, k));
        MoveToEx(dc, icon_cx - s(7, k), cy + s(3, k), std::ptr::null_mut());
        LineTo(dc, icon_cx + s(2, k), cy + s(3, k));
    }
    SelectObject(dc, old_pen);
    DeleteObject(pen as HGDIOBJ);

    // Status label, like the Python QLabel: Segoe UI 12pt.
    let font = CreateFontW(
        -s(11, k),
        0,
        0,
        0,
        400,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        wide("Segoe UI").as_ptr(),
    );
    let old_font = SelectObject(dc, font as HGDIOBJ);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, 0x00_40_40_40);
    let _ = windows_sys::Win32::Graphics::Gdi::SetTextAlign(
        dc,
        windows_sys::Win32::Graphics::Gdi::TA_LEFT,
    );
    TextOutW(
        dc,
        icon_cx + s(12, k),
        cy - s(6, k),
        text.as_ptr(),
        (text.len() - 1) as i32,
    );
    SelectObject(dc, old_font);
    DeleteObject(font as HGDIOBJ);
}

/// Bottom-center of the primary screen work area, like the Python app.
unsafe fn position_for(state: u32, k: f32) -> (i32, i32) {
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    SystemParametersInfoW(
        SPI_GETWORKAREA,
        0,
        &mut rc as *mut RECT as *mut core::ffi::c_void,
        0,
    );
    if state == STATE_REC_ALL || state == STATE_TRANS_ALL {
        // Bottom-right corner, like the Python RecordingWidget.show().
        let (w, h) = (s(REC_WIDTH, k), s(REC_HEIGHT, k));
        let x = rc.right - w - s(REC_MARGIN, k);
        let y = rc.bottom - h - s(REC_MARGIN, k);
        return (x.max(rc.left), y.max(rc.top));
    }
    let (w, h) = (s(WIDTH, k), s(HEIGHT, k));
    let x = rc.left + (rc.right - rc.left - w) / 2;
    let y = rc.bottom - h - s(MARGIN_BOTTOM, k);
    (x, y.max(rc.top))
}

/// The record-all widget: LED + MM:SS timer + pause/stop round buttons,
/// mirroring the Python RecordingWidget.
unsafe fn paint_rec(dc: HDC, rc: RECT, state: u32, k: f32) {
    let cy = (rc.top + rc.bottom) / 2;

    // LED: red while the capture runs, gray while paused — level-gating
    // proved invisible with the Jabra's low ambient RMS.
    let live = state == STATE_REC_ALL && !crate::recorder::is_paused();
    let led = CreateSolidBrush(if live { 0x00_40_30_FF } else { 0x00_55_55_55 });
    let old_brush = SelectObject(dc, led as HGDIOBJ);
    Ellipse(dc, s(10, k), cy - s(6, k), s(22, k), cy + s(6, k));
    SelectObject(dc, old_brush);
    DeleteObject(led as HGDIOBJ);

    // Timer MM:SS, Segoe UI 13 bold — frozen to "Transcribing…" after stop.
    let label = if state == STATE_TRANS_ALL {
        wide("Transcribing…")
    } else {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let secs =
            ((now.saturating_sub(crate::recorder::START_MS.load(Ordering::Relaxed))) / 1000) as u32;
        wide(&format!("{:02}:{:02}", secs / 60, secs % 60))
    };
    let font = CreateFontW(
        -s(13, k),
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
        wide("Segoe UI").as_ptr(),
    );
    let old_font = SelectObject(dc, font as HGDIOBJ);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, 0x00_40_40_40);
    TextOutW(
        dc,
        s(28, k),
        cy - s(9, k),
        label.as_ptr(),
        (label.len() - 1) as i32,
    );
    SelectObject(dc, old_font);
    DeleteObject(font as HGDIOBJ);

    if state != STATE_REC_ALL {
        return; // buttons frozen after stop, like the Python set_transcribing
    }

    // Round buttons: pause (toggles ⏸/▶) and stop, rgba(0,0,0,25) fill.
    let btn = CreateSolidBrush(0x00_EC_EC_EC);
    let old_btn = SelectObject(dc, btn as HGDIOBJ);
    RoundRect(
        dc,
        s(94, k),
        s(7, k),
        s(118, k),
        s(31, k),
        s(24, k),
        s(24, k),
    );
    RoundRect(
        dc,
        s(122, k),
        s(7, k),
        s(146, k),
        s(31, k),
        s(24, k),
        s(24, k),
    );
    SelectObject(dc, old_btn);
    DeleteObject(btn as HGDIOBJ);

    let glyph_font = CreateFontW(
        -s(9, k),
        0,
        0,
        0,
        400,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        wide("Segoe UI Symbol").as_ptr(),
    );
    let old_glyph = SelectObject(dc, glyph_font as HGDIOBJ);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, 0x00_40_40_40);
    let _ = windows_sys::Win32::Graphics::Gdi::SetTextAlign(
        dc,
        windows_sys::Win32::Graphics::Gdi::TA_CENTER,
    );
    let pause_glyph = if crate::recorder::is_paused() {
        wide("▶")
    } else {
        wide("⏸")
    };
    TextOutW(
        dc,
        s(106, k),
        cy - s(7, k),
        pause_glyph.as_ptr(),
        (pause_glyph.len() - 1) as i32,
    );
    let stop_glyph = wide("⏹");
    TextOutW(
        dc,
        s(134, k),
        cy - s(7, k),
        stop_glyph.as_ptr(),
        (stop_glyph.len() - 1) as i32,
    );
    SelectObject(dc, old_glyph);
    DeleteObject(glyph_font as HGDIOBJ);
    let _ = windows_sys::Win32::Graphics::Gdi::SetTextAlign(
        dc,
        windows_sys::Win32::Graphics::Gdi::TA_LEFT,
    );
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
