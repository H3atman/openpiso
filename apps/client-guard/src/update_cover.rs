//! The Update Cover (ADR-0094): one plain full-screen window that hides the
//! whole desktop while a Client Update replaces the Client.
//!
//! It runs as a copy of the Guard's own executable (`--update-cover`), started
//! in the customer's session from outside the install directory, so the
//! installer can replace the Guard while the cover stays up. It shares nothing
//! with the service: no logging, no pipe, no Admin contact.
//!
//! "The new Client is up" is the marker file the Guard writes in the staging
//! folder whenever a verified Client connects to its pipe
//! ([`CLIENT_UP_MARKER`]). The old Guard deletes it before starting the cover,
//! so it can only mean the new Client, and only SYSTEM and administrators can
//! write there (`client_update::staging_dir`). The cover runs from that folder
//! and looks for the marker beside its own executable. It closes shortly after
//! seeing it, or after `HARD_LIMIT`.
//!
//! If it cannot create its window it exits at once with code 1. The Guard,
//! which cannot see the customer's desktop from session 0, takes a cover
//! process still alive after its paint wait as proof the window is up, and
//! leaves the Client running otherwise.

/// Written by the Guard when a verified Client connects; read by the cover.
pub const CLIENT_UP_MARKER: &str = "client-up";

#[cfg(not(windows))]
pub fn run() {}

#[cfg(windows)]
pub fn run() {
    win::run();
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use super::CLIENT_UP_MARKER;

    /// The cover never outlives a failed update by more than this.
    const HARD_LIMIT: Duration = Duration::from_secs(120);

    /// After the new Client connects, keep covering while its Fullscreen Lock
    /// paints, so the desktop is never visible between the two.
    const LOCK_PAINT_GRACE: Duration = Duration::from_secs(3);

    /// The one fixed line shown on the cover.
    const COVER_TEXT: &str = "Updating this PC. Please wait.";

    type Hwnd = isize;
    type Hdc = isize;
    type Handle = isize;
    type Wparam = usize;
    type Lparam = isize;
    type Lresult = isize;
    type WndProc = unsafe extern "system" fn(Hwnd, u32, Wparam, Lparam) -> Lresult;

    #[repr(C)]
    struct WndClassExW {
        cb_size: u32,
        style: u32,
        lpfn_wnd_proc: Option<WndProc>,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: Handle,
        h_icon: Handle,
        h_cursor: Handle,
        hbr_background: Handle,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: Handle,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct PaintStruct {
        hdc: Hdc,
        f_erase: i32,
        rc_paint: Rect,
        f_restore: i32,
        f_inc_update: i32,
        rgb_reserved: [u8; 32],
    }

    #[repr(C)]
    struct Msg {
        hwnd: Hwnd,
        message: u32,
        w_param: Wparam,
        l_param: Lparam,
        time: u32,
        pt_x: i32,
        pt_y: i32,
    }

    const _: () = {
        assert!(
            std::mem::size_of::<WndClassExW>()
                == if cfg!(target_pointer_width = "64") {
                    80
                } else {
                    48
                }
        );
        assert!(
            std::mem::size_of::<PaintStruct>()
                == if cfg!(target_pointer_width = "64") {
                    72
                } else {
                    64
                }
        );
    };

    const WS_POPUP: u32 = 0x8000_0000;
    const WS_VISIBLE: u32 = 0x1000_0000;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;

    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;
    const SM_XVIRTUALSCREEN: i32 = 76;
    const SM_YVIRTUALSCREEN: i32 = 77;
    const SM_CXVIRTUALSCREEN: i32 = 78;
    const SM_CYVIRTUALSCREEN: i32 = 79;

    const WM_DESTROY: u32 = 0x0002;
    const WM_PAINT: u32 = 0x000F;
    const WM_CLOSE: u32 = 0x0010;
    const WM_ERASEBKGND: u32 = 0x0014;
    const WM_TIMER: u32 = 0x0113;

    const HWND_TOPMOST: Hwnd = -1;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOACTIVATE: u32 = 0x0010;

    const DT_CENTER_VCENTER_SINGLELINE: u32 = 0x0001 | 0x0004 | 0x0020;
    const TRANSPARENT: i32 = 1;
    /// COLORREF is 0x00BBGGRR.
    const BACKGROUND: u32 = 0x000A_0A0A;
    const TEXT_COLOR: u32 = 0x00E6_E6E6;
    const TIMER_ID: usize = 1;
    const TIMER_MS: u32 = 250;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(class: *const WndClassExW) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: Hwnd,
            menu: Handle,
            instance: Handle,
            param: *mut c_void,
        ) -> Hwnd;
        fn DefWindowProcW(hwnd: Hwnd, msg: u32, w: Wparam, l: Lparam) -> Lresult;
        fn GetMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> Lresult;
        fn PostQuitMessage(code: i32);
        fn DestroyWindow(hwnd: Hwnd) -> i32;
        fn SetTimer(hwnd: Hwnd, id: usize, elapse_ms: u32, proc: *const c_void) -> usize;
        fn GetSystemMetrics(index: i32) -> i32;
        fn BeginPaint(hwnd: Hwnd, paint: *mut PaintStruct) -> Hdc;
        fn EndPaint(hwnd: Hwnd, paint: *const PaintStruct) -> i32;
        fn FillRect(hdc: Hdc, rect: *const Rect, brush: Handle) -> i32;
        fn DrawTextW(hdc: Hdc, text: *const u16, count: i32, rect: *mut Rect, format: u32) -> i32;
        fn SetWindowPos(
            hwnd: Hwnd,
            after: Hwnd,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateSolidBrush(color: u32) -> Handle;
        fn SetTextColor(hdc: Hdc, color: u32) -> u32;
        fn SetBkMode(hdc: Hdc, mode: i32) -> i32;
        fn SelectObject(hdc: Hdc, object: Handle) -> Handle;
        fn CreateFontW(
            height: i32,
            width: i32,
            escapement: i32,
            orientation: i32,
            weight: i32,
            italic: u32,
            underline: u32,
            strike_out: u32,
            char_set: u32,
            out_precision: u32,
            clip_precision: u32,
            quality: u32,
            pitch_and_family: u32,
            face_name: *const u16,
        ) -> Handle;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Handle;
    }

    static STARTED: OnceLock<Instant> = OnceLock::new();
    /// The marker beside this executable, which runs from the staging folder.
    static MARKER: OnceLock<Option<PathBuf>> = OnceLock::new();
    /// First moment the marker was seen; the close is scheduled from it.
    static CLIENT_UP_AT: OnceLock<Instant> = OnceLock::new();

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn run() {
        let _ = STARTED.set(Instant::now());
        let _ = MARKER.set(
            std::env::current_exe()
                .ok()
                .and_then(|exe| Some(exe.parent()?.join(CLIENT_UP_MARKER))),
        );
        let class_name = wide("OpenPisoUpdateCover");
        let (x, y, width, height) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let class = WndClassExW {
                cb_size: std::mem::size_of::<WndClassExW>() as u32,
                style: 0,
                lpfn_wnd_proc: Some(wnd_proc),
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: instance,
                h_icon: 0,
                h_cursor: 0,
                hbr_background: 0,
                lpsz_menu_name: std::ptr::null(),
                lpsz_class_name: class_name.as_ptr(),
                h_icon_sm: 0,
            };
            if RegisterClassExW(&class) == 0 {
                std::process::exit(1);
            }
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class_name.as_ptr(),
                wide("OpenPiso Update").as_ptr(),
                WS_POPUP | WS_VISIBLE,
                x,
                y,
                width,
                height,
                0,
                0,
                instance,
                std::ptr::null_mut(),
            );
            if hwnd == 0 {
                std::process::exit(1);
            }
            SetTimer(hwnd, TIMER_ID, TIMER_MS, std::ptr::null());

            let mut msg = Msg {
                hwnd: 0,
                message: 0,
                w_param: 0,
                l_param: 0,
                time: 0,
                pt_x: 0,
                pt_y: 0,
            };
            while GetMessageW(&mut msg, 0, 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    unsafe extern "system" fn wnd_proc(hwnd: Hwnd, msg: u32, w: Wparam, l: Lparam) -> Lresult {
        match msg {
            // The cover ignores close requests (Alt+F4, the window menu).
            WM_CLOSE => 0,
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                unsafe { paint(hwnd) };
                0
            }
            WM_TIMER => {
                unsafe { tick(hwnd) };
                0
            }
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
        }
    }

    /// Re-assert topmost, then decide whether the update is over.
    unsafe fn tick(hwnd: Hwnd) {
        unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        let started = STARTED.get().copied().unwrap_or_else(Instant::now);
        if started.elapsed() >= HARD_LIMIT {
            unsafe { DestroyWindow(hwnd) };
            return;
        }
        if MARKER
            .get()
            .and_then(Option::as_ref)
            .is_some_and(|marker| marker.is_file())
        {
            let up_at = *CLIENT_UP_AT.get_or_init(Instant::now);
            if up_at.elapsed() >= LOCK_PAINT_GRACE {
                unsafe { DestroyWindow(hwnd) };
            }
        }
    }

    /// Dark fill across every display, the line centred on the primary one.
    unsafe fn paint(hwnd: Hwnd) {
        unsafe {
            let mut paint = PaintStruct {
                hdc: 0,
                f_erase: 0,
                rc_paint: Rect::default(),
                f_restore: 0,
                f_inc_update: 0,
                rgb_reserved: [0; 32],
            };
            let hdc = BeginPaint(hwnd, &mut paint);
            let width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            let whole = Rect {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            FillRect(hdc, &whole, CreateSolidBrush(BACKGROUND));

            // The window's origin is the virtual screen's, which sits left of
            // and above the primary display when monitors are arranged so.
            let origin_x = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let origin_y = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let mut primary = Rect {
                left: -origin_x,
                top: -origin_y,
                right: GetSystemMetrics(SM_CXSCREEN) - origin_x,
                bottom: GetSystemMetrics(SM_CYSCREEN) - origin_y,
            };
            let font = CreateFontW(
                -48,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                wide("Segoe UI").as_ptr(),
            );
            SelectObject(hdc, font);
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, TEXT_COLOR);
            let text = wide(COVER_TEXT);
            DrawTextW(
                hdc,
                text.as_ptr(),
                -1,
                &mut primary,
                DT_CENTER_VCENTER_SINGLELINE,
            );
            EndPaint(hwnd, &paint);
        }
    }
}
