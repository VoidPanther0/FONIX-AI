// Native port of the HUD card in resources/stonic-computer/overlay_hud.py.
//
// The Python HUD is a click-through, always-on-top layered window: a dark pill
// with the agent's phase, step, thought and the "Esc to stop" hint. This is the
// same card in Rust, painted by GDI into a 32bpp top-down DIB and pushed with
// UpdateLayeredWindow, so it keeps per-pixel alpha, never takes the mouse and
// (with WDA_EXCLUDEFROMCAPTURE) stays out of the agent's screenshots.
//
// The window lives on its own thread with a GetMessageW pump; `update` stores
// the latest state in a shared slot and posts a message, and that thread paints
// it. Everything is best effort: a window that cannot be created gives None,
// later calls on a closed window are ignored, and nothing here panics.

use serde_json::Value;

pub struct OverlayWindow {
    #[cfg(windows)]
    inner: Option<win32::Handle>,
}

impl OverlayWindow {
    /// Creates the HUD window, or None when it cannot be created (always on
    /// non-Windows).
    pub fn open() -> Option<Self> {
        #[cfg(windows)]
        {
            win32::Handle::open().map(|inner| Self { inner: Some(inner) })
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    /// Draws one reducer state (`phase`, `step`, `maxSteps`, `thought`,
    /// `action`, `task`, `source`, `status`, `history`...). An idle phase
    /// hides the pill.
    pub fn update(&mut self, state: &Value) {
        #[cfg(windows)]
        {
            if let Some(inner) = self.inner.as_mut() {
                inner.update(state);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = state;
        }
    }

    /// Hides the pill but keeps the window alive for the next task.
    pub fn hide(&mut self) {
        #[cfg(windows)]
        {
            if let Some(inner) = self.inner.as_mut() {
                inner.hide();
            }
        }
    }

    /// Destroys the window and joins its thread. Safe to call more than once.
    pub fn close(&mut self) {
        #[cfg(windows)]
        {
            if let Some(inner) = self.inner.as_mut() {
                inner.close();
            }
        }
    }
}

impl Drop for OverlayWindow {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(windows)]
mod win32 {
    use std::ffi::c_void;
    use std::os::raw::c_int;
    use std::sync::mpsc::{self, Sender};
    use std::sync::{Arc, Mutex, Once};

    use serde_json::Value;

    // ── window flags and messages ─────────────────────────────────────
    const WS_EX_LAYERED: u32 = 0x0008_0000;
    const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const WS_POPUP: u32 = 0x8000_0000;

    const SW_HIDE: c_int = 0;
    const SW_SHOWNOACTIVATE: c_int = 4;

    const ULW_ALPHA: u32 = 0x02;
    const AC_SRC_OVER: u8 = 0x00;
    const AC_SRC_ALPHA: u8 = 0x01;
    const WDA_EXCLUDEFROMCAPTURE: u32 = 0x11;

    const WM_DESTROY: u32 = 0x0002;
    const WM_APP: u32 = 0x8000;
    const WM_APP_PAINT: u32 = WM_APP + 1;
    const WM_APP_HIDE: u32 = WM_APP + 2;
    const WM_APP_CLOSE: u32 = WM_APP + 3;

    const SM_CXSCREEN: c_int = 0;

    const TRANSPARENT: c_int = 1;
    const FW_NORMAL: c_int = 400;
    const FW_SEMIBOLD: c_int = 600;
    const DEFAULT_CHARSET: u32 = 1;
    const CLEARTYPE_QUALITY: u32 = 5;

    const DT_LEFT: u32 = 0x0000;
    const DT_CENTER: u32 = 0x0001;
    const DT_RIGHT: u32 = 0x0002;
    const DT_WORDBREAK: u32 = 0x0010;
    const DT_SINGLELINE: u32 = 0x0020;
    const DT_NOPREFIX: u32 = 0x0800;
    const DT_END_ELLIPSIS: u32 = 0x8000;

    /// Overall opacity of the card (the Python pill is ~240/255).
    const CARD_ALPHA: u32 = 242;
    const CLASS_NAME: &str = "StonicNativeHud";

    // ── Win32 types ──────────────────────────────────────────────────
    type WndProc = Option<unsafe extern "system" fn(isize, u32, usize, isize) -> isize>;

    #[repr(C)]
    #[allow(dead_code)] // Filled by GetMessageW; only its return value matters.
    #[derive(Default)]
    struct Msg {
        hwnd: isize,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt_x: i32,
        pt_y: i32,
    }

    #[repr(C)]
    #[allow(dead_code)] // Written before RegisterClassW, never read back.
    struct WndClassW {
        style: u32,
        lpfn_wnd_proc: WndProc,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: isize,
        h_icon: isize,
        h_cursor: isize,
        hbr_background: isize,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
    }

    #[repr(C)]
    #[allow(dead_code)] // Laid out for the OS; fields are set, not read.
    #[derive(Default)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[repr(C)]
    #[allow(dead_code)]
    #[derive(Default)]
    struct BitmapInfo {
        header: BitmapInfoHeader,
        colors: [u32; 3],
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct BlendFunction {
        blend_op: u8,
        blend_flags: u8,
        source_constant_alpha: u8,
        alpha_format: u8,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct Size {
        cx: i32,
        cy: i32,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    // ── Win32 imports ───────────────────────────────────────────────
    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassW(class: *const WndClassW) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: isize,
            menu: isize,
            instance: isize,
            param: *mut c_void,
        ) -> isize;
        fn DefWindowProcW(hwnd: isize, msg: u32, w_param: usize, l_param: isize) -> isize;
        fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
        fn PostMessageW(hwnd: isize, msg: u32, w_param: usize, l_param: isize) -> i32;
        fn PostQuitMessage(code: i32);
        fn DestroyWindow(hwnd: isize) -> i32;
        fn ShowWindow(hwnd: isize, cmd: c_int) -> i32;
        fn UpdateLayeredWindow(
            hwnd: isize,
            dst: isize,
            dst_pos: *const Point,
            size: *const Size,
            src: isize,
            src_pos: *const Point,
            key: u32,
            blend: *const BlendFunction,
            flags: u32,
        ) -> i32;
        fn GetDC(hwnd: isize) -> isize;
        fn ReleaseDC(hwnd: isize, hdc: isize) -> i32;
        fn GetSystemMetrics(index: c_int) -> i32;
        fn SetWindowDisplayAffinity(hwnd: isize, affinity: u32) -> i32;
        fn GetDpiForSystem() -> u32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateCompatibleDC(hdc: isize) -> isize;
        fn CreateDIBSection(
            hdc: isize,
            info: *const BitmapInfo,
            usage: u32,
            bits: *mut *mut c_void,
            section: isize,
            offset: u32,
        ) -> isize;
        fn SelectObject(hdc: isize, object: isize) -> isize;
        fn DeleteObject(object: isize) -> i32;
        fn DeleteDC(hdc: isize) -> i32;
        fn CreateSolidBrush(color: u32) -> isize;
        fn CreateFontW(
            height: i32,
            width: i32,
            escapement: i32,
            orientation: i32,
            weight: c_int,
            italic: u32,
            underline: u32,
            strike: u32,
            charset: u32,
            out_precision: u32,
            clip_precision: u32,
            quality: u32,
            pitch: u32,
            face: *const u16,
        ) -> isize;
        fn SetBkMode(hdc: isize, mode: c_int) -> c_int;
        fn SetTextColor(hdc: isize, color: u32) -> u32;
        fn RoundRect(hdc: isize, left: i32, top: i32, right: i32, bottom: i32, width: i32, height: i32) -> i32;
        fn DrawTextW(hdc: isize, text: *const u16, count: i32, rect: *mut Rect, format: u32) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> isize;
    }

    // ── shared state ────────────────────────────────────────────────
    struct Shared {
        state: Mutex<Value>,
    }

    /// The window's state slot. One HUD exists at a time (the OverlayHost is a
    /// singleton), so the wndproc finds it here.
    static CURRENT: Mutex<Option<Arc<Shared>>> = Mutex::new(None);
    static CLASS_ONCE: Once = Once::new();

    pub struct Handle {
        shared: Arc<Shared>,
        hwnd: isize,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Handle {
        pub fn open() -> Option<Self> {
            let shared = Arc::new(Shared {
                state: Mutex::new(Value::Null),
            });
            let (tx, rx) = mpsc::channel::<Option<isize>>();
            let thread_shared = Arc::clone(&shared);
            let thread = std::thread::Builder::new()
                .name("native-hud".to_string())
                .spawn(move || run(thread_shared, tx))
                .ok()?;
            match rx.recv().ok().flatten() {
                Some(hwnd) => Some(Self {
                    shared,
                    hwnd,
                    thread: Some(thread),
                }),
                None => {
                    let _ = thread.join();
                    None
                }
            }
        }

        pub fn update(&mut self, state: &Value) {
            *self.shared.state.lock().unwrap_or_else(|e| e.into_inner()) = state.clone();
            unsafe {
                PostMessageW(self.hwnd, WM_APP_PAINT, 0, 0);
            }
        }

        pub fn hide(&mut self) {
            *self.shared.state.lock().unwrap_or_else(|e| e.into_inner()) = Value::Null;
            unsafe {
                PostMessageW(self.hwnd, WM_APP_HIDE, 0, 0);
            }
        }

        pub fn close(&mut self) {
            if let Some(thread) = self.thread.take() {
                unsafe {
                    PostMessageW(self.hwnd, WM_APP_CLOSE, 0, 0);
                }
                let _ = thread.join();
            }
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            self.close();
        }
    }

    // ── window thread ──────────────────────────────────────────────
    fn run(shared: Arc<Shared>, tx: Sender<Option<isize>>) {
        *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&shared));
        let hwnd = unsafe { create_window() };
        if hwnd == 0 {
            let _ = tx.send(None);
            *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return;
        }
        if tx.send(Some(hwnd)).is_err() {
            // open() gave up waiting (or the receiver is gone): do not leak a window.
            unsafe { DestroyWindow(hwnd) };
            *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return;
        }
        unsafe {
            let mut msg = Msg::default();
            while GetMessageW(&mut msg, 0, 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    unsafe fn create_window() -> isize {
        unsafe {
            CLASS_ONCE.call_once(|| {
                // RegisterClassW copies the name, so this buffer may go away.
                let class = wide(CLASS_NAME);
                let mut wc: WndClassW = std::mem::zeroed();
                wc.lpfn_wnd_proc = Some(wnd_proc);
                wc.h_instance = GetModuleHandleW(std::ptr::null());
                wc.lpsz_class_name = class.as_ptr();
                unsafe { RegisterClassW(&wc) };
            });
            let class = wide(CLASS_NAME);
            let ex = WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE;
            let hwnd = CreateWindowExW(
                ex,
                class.as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                0,
                0,
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null_mut(),
            );
            if hwnd != 0 {
                SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            }
            hwnd
        }
    }

    unsafe extern "system" fn wnd_proc(hwnd: isize, msg: u32, w_param: usize, l_param: isize) -> isize {
        match msg {
            WM_APP_PAINT => {
                unsafe { paint(hwnd) };
                0
            }
            WM_APP_HIDE => {
                unsafe { ShowWindow(hwnd, SW_HIDE) };
                0
            }
            WM_APP_CLOSE => {
                unsafe { DestroyWindow(hwnd) };
                0
            }
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) },
        }
    }

    unsafe fn paint(hwnd: isize) {
        let shared = CURRENT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(shared) = shared else { return };
        let state = shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if state.get("phase").and_then(Value::as_str).unwrap_or("idle") == "idle" {
            unsafe { ShowWindow(hwnd, SW_HIDE) };
            return;
        }
        unsafe { draw(hwnd, &state) };
    }

    unsafe fn draw(hwnd: isize, state: &Value) {
        unsafe {
            let scale = dpi_scale();
            let s = |value: f32| -> i32 { (value * scale).round().max(1.0) as i32 };
            let width = s(520.0);
            let height = s(150.0);
            let radius = s(20.0);

            let screen = GetDC(0);
            if screen == 0 {
                return;
            }
            let mem = CreateCompatibleDC(screen);
            if mem == 0 {
                ReleaseDC(0, screen);
                return;
            }
            let mut info = BitmapInfo::default();
            info.header.bi_size = std::mem::size_of::<BitmapInfoHeader>() as u32;
            info.header.bi_width = width;
            info.header.bi_height = -height; // top-down: row 0 is the top
            info.header.bi_planes = 1;
            info.header.bi_bit_count = 32;
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(screen, &info, 0, &mut bits, 0, 0);
            if bitmap == 0 || bits.is_null() {
                DeleteDC(mem);
                ReleaseDC(0, screen);
                return;
            }
            let old_bitmap = SelectObject(mem, bitmap);

            // Pill background, then the text on top of it.
            let pad = s(18.0);
            let background = CreateSolidBrush(rgb(24, 24, 30));
            let old_brush = SelectObject(mem, background);
            RoundRect(mem, 0, 0, width, height, radius * 2, radius * 2);
            SelectObject(mem, old_brush);
            DeleteObject(background);
            SetBkMode(mem, TRANSPARENT);

            let (label, accent) = describe(state);

            let title_font = font(s(15.0), FW_SEMIBOLD);
            draw_text(
                mem,
                &format!("Fonix Agent  ·  {label}"),
                pad,
                s(12.0),
                width - pad * 2,
                s(22.0),
                title_font,
                rgb(255, 255, 255),
                DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            DeleteObject(title_font);

            let source = source_label(state);
            if !source.is_empty() {
                let small = font(s(11.0), FW_NORMAL);
                draw_text(
                    mem,
                    &source,
                    pad,
                    s(16.0),
                    width - pad * 2,
                    s(18.0),
                    small,
                    rgb(200, 200, 205),
                    DT_RIGHT | DT_SINGLELINE | DT_NOPREFIX,
                );
                DeleteObject(small);
            }

            let step_font = font(s(12.5), FW_SEMIBOLD);
            draw_text(
                mem,
                &step_line(state),
                pad,
                s(38.0),
                width - pad * 2,
                s(18.0),
                step_font,
                accent,
                DT_LEFT | DT_SINGLELINE | DT_NOPREFIX,
            );
            DeleteObject(step_font);

            let body_font = font(s(13.0), FW_NORMAL);
            draw_text(
                mem,
                &thought_text(state),
                pad,
                s(60.0),
                width - pad * 2,
                (height - s(36.0) - s(60.0)).max(1),
                body_font,
                rgb(235, 235, 240),
                DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            DeleteObject(body_font);

            let footer_font = font(s(11.0), FW_NORMAL);
            draw_text(
                mem,
                "Esc to stop",
                pad,
                height - s(28.0),
                width - pad * 2,
                s(18.0),
                footer_font,
                rgb(160, 160, 170),
                DT_CENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            DeleteObject(footer_font);

            // GDI does not write alpha. The pill was drawn opaque, so give every
            // pixel inside it the card's alpha (premultiplied) and clear the rest.
            let count = width as usize * height as usize;
            let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, count);
            for y in 0..height {
                for x in 0..width {
                    let index = y as usize * width as usize + x as usize;
                    let pixel = pixels[index];
                    if inside_rounded(x, y, width, height, radius) {
                        let b = pixel & 0xFF;
                        let g = (pixel >> 8) & 0xFF;
                        let r = (pixel >> 16) & 0xFF;
                        pixels[index] = (CARD_ALPHA << 24)
                            | ((r * CARD_ALPHA / 255) << 16)
                            | ((g * CARD_ALPHA / 255) << 8)
                            | (b * CARD_ALPHA / 255);
                    } else {
                        pixels[index] = 0;
                    }
                }
            }

            let blend = BlendFunction {
                blend_op: AC_SRC_OVER,
                blend_flags: 0,
                source_constant_alpha: 255,
                alpha_format: AC_SRC_ALPHA,
            };
            let size = Size {
                cx: width,
                cy: height,
            };
            let src = Point { x: 0, y: 0 };
            let dst = Point {
                x: (GetSystemMetrics(SM_CXSCREEN) - width) / 2,
                y: s(16.0),
            };
            UpdateLayeredWindow(hwnd, screen, &dst, &size, mem, &src, 0, &blend, ULW_ALPHA);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);

            SelectObject(mem, old_bitmap);
            DeleteObject(bitmap);
            DeleteDC(mem);
            ReleaseDC(0, screen);
        }
    }

    // ── drawing helpers ────────────────────────────────────────────
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// COLORREF: 0x00BBGGRR.
    fn rgb(r: u8, g: u8, b: u8) -> u32 {
        r as u32 | (g as u32) << 8 | (b as u32) << 16
    }

    fn dpi_scale() -> f32 {
        let dpi = unsafe { GetDpiForSystem() };
        if dpi == 0 {
            1.0
        } else {
            dpi as f32 / 96.0
        }
    }

    unsafe fn font(height: i32, weight: c_int) -> isize {
        unsafe {
            let face = wide("Segoe UI");
            CreateFontW(
                -height,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                0,
                0,
                CLEARTYPE_QUALITY,
                0,
                face.as_ptr(),
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_text(
        hdc: isize,
        text: &str,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        font: isize,
        color: u32,
        format: u32,
    ) {
        unsafe {
            if font == 0 {
                return;
            }
            let old_font = SelectObject(hdc, font);
            SetTextColor(hdc, color);
            let buffer = wide(text);
            let mut rect = Rect {
                left: x,
                top: y,
                right: x + width.max(1),
                bottom: y + height.max(1),
            };
            DrawTextW(hdc, buffer.as_ptr(), -1, &mut rect, format);
            SelectObject(hdc, old_font);
        }
    }

    /// Point-in-rounded-rectangle, matching the RoundRect pill above.
    fn inside_rounded(x: i32, y: i32, width: i32, height: i32, radius: i32) -> bool {
        if x < 0 || y < 0 || x >= width || y >= height {
            return false;
        }
        let cx = if x < radius {
            radius
        } else if x >= width - radius {
            width - radius - 1
        } else {
            return true;
        };
        let cy = if y < radius {
            radius
        } else if y >= height - radius {
            height - radius - 1
        } else {
            return true;
        };
        let dx = (x - cx) as f64;
        let dy = (y - cy) as f64;
        dx * dx + dy * dy <= (radius as f64) * (radius as f64)
    }

    // ── state → text and colour ────────────────────────────────────
    fn describe(state: &Value) -> (String, u32) {
        let phase = state.get("phase").and_then(Value::as_str).unwrap_or("idle");
        if phase == "done" {
            let status = state.get("status").and_then(Value::as_str).unwrap_or("");
            let (label, tone) = match status {
                "done" => ("Done", "ok"),
                "failed" | "error" => ("Couldn't finish", "bad"),
                "stopped" | "interrupted" | "max_steps" => ("Stopped", "warn"),
                other => (if other.is_empty() { "Finished" } else { other }, "warn"),
            };
            return (label.to_string(), accent(tone));
        }
        let label = match phase {
            "starting" => "Starting",
            "stopping" => "Stopping",
            _ => "Working",
        };
        (label.to_string(), accent("live"))
    }

    fn accent(tone: &str) -> u32 {
        match tone {
            "ok" => rgb(61, 214, 110),
            "warn" => rgb(255, 179, 64),
            "bad" => rgb(255, 105, 97),
            _ => rgb(79, 179, 255),
        }
    }

    fn step_line(state: &Value) -> String {
        let phase = state.get("phase").and_then(Value::as_str).unwrap_or("");
        if phase == "done" {
            let steps = state
                .get("steps")
                .and_then(Value::as_u64)
                .or_else(|| state.get("step").and_then(Value::as_u64))
                .unwrap_or(0);
            return format!("{steps} step{}", if steps == 1 { "" } else { "s" });
        }
        if phase == "starting" {
            if let Some(max) = state.get("maxSteps").and_then(Value::as_u64) {
                return format!("Up to {max} steps");
            }
        }
        let step = state.get("step").and_then(Value::as_u64).unwrap_or(0);
        match state.get("maxSteps").and_then(Value::as_u64) {
            Some(max) => format!("Step {step}/{max}"),
            None => format!("Step {step}"),
        }
    }

    fn thought_text(state: &Value) -> String {
        let phase = state.get("phase").and_then(Value::as_str).unwrap_or("");
        let text = |key: &str| {
            state
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string()
        };
        match phase {
            "starting" => {
                let secs = state.get("loadingFor").and_then(Value::as_f64).unwrap_or(0.0) as u64;
                if secs < 5 {
                    "Waking up the agent…".to_string()
                } else {
                    format!("Waking up the agent… {secs}s")
                }
            }
            "stopping" => "Releasing the mouse…".to_string(),
            "done" => {
                let summary = text("summary");
                if summary.is_empty() {
                    text("task")
                } else {
                    summary
                }
            }
            _ => {
                let thought = text("thought");
                if !thought.is_empty() {
                    return thought;
                }
                let action = text("action");
                if !action.is_empty() {
                    return action;
                }
                let task = text("task");
                if !task.is_empty() {
                    return task;
                }
                "Looking at the screen…".to_string()
            }
        }
    }

    fn source_label(state: &Value) -> String {
        match state.get("source").and_then(Value::as_str).unwrap_or("") {
            "voice" => "via Voice".to_string(),
            "hermes" => "via Hermes".to_string(),
            _ => String::new(),
        }
    }
}
