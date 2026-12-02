//! Status overlay: a small always-on-top frameless window, like the Python
//! app's StatusWindow — "Recording..." while F9 is held, "Transcribing..."
//! after release, hidden once the text is typed.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    Arc, BeginPaint, CreateFontW, CreatePen, CreateRoundRectRgn, CreateSolidBrush, DeleteObject,
    EndPaint, FillRect, InvalidateRect, LineTo, MoveToEx, RoundRect, SelectObject, SetBkMode,
    SetTextColor, SetWindowRgn, TextOutW, HBRUSH, HDC, HGDIOBJ, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW, LoadCursorW,
    PostMessageW, RegisterClassW, SetLayeredWindowAttributes, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TranslateMessage, CS_HREDRAW, CS_VREDRAW, IDC_ARROW, LWA_ALPHA, MSG,
    SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_LBUTTONDOWN, WM_PAINT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const WIDTH: i32 = 225;
const HEIGHT: i32 = 50;
const MARGIN_BOTTOM: i32 = 8;

/// Pixel scale for the current DPI (1.0 at 96 DPI). Without DPI awareness
/// Windows bitmap-stretches the whole window, which reads as "low-res".
fn scale() -> f32 {
    let dpi = unsafe {
        if let Some(&h) = HWND.get() {
            let d = GetDpiForWindow(h as HWND);
            if d > 0 {
                d
            } else {
                GetDpiForSystem()
            }
        } else {
            GetDpiForSystem()
        }
    };
    dpi as f32 / 96.0
}

fn s(v: i32, k: f32) -> i32 {
    (v as f32 * k).round() as i32
}

const WM_SET_STATE: u32 = WM_APP + 1;
const STATE_HIDDEN: u32 = 0;
const STATE_RECORDING: u32 = 1;
const STATE_TRANSCRIBING: u32 = 2;

// Stored as usize: HWND is a raw pointer, which is not Send.
static HWND: OnceLock<usize> = OnceLock::new();
static STATE: AtomicU32 = AtomicU32::new(STATE_HIDDEN);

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

        let (x, y) = bottom_center(k);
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
                let (x, y) = bottom_center(scale());
                // HWND_TOPMOST explicitly: the taskbar is topmost too, and
                // this window never activates, so without the raise it can
                // end up behind the taskbar at the bottom edge.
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
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            paint(dc);
            EndPaint(hwnd, &ps);
            0
        }
        WM_LBUTTONDOWN => {
            // Click dismisses, like the Python window's close button.
            ShowWindow(hwnd, SW_HIDE);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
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
unsafe fn bottom_center(k: f32) -> (i32, i32) {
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
    let (w, h) = (s(WIDTH, k), s(HEIGHT, k));
    let x = rc.left + (rc.right - rc.left - w) / 2;
    let y = rc.bottom - h - s(MARGIN_BOTTOM, k);
    (x, y.max(rc.top))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
