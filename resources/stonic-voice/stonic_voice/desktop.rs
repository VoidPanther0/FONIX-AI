//! Desktop ke doosre programs: un ki windows aur un ka chalna, tools ki shakal mein.
//!
//! Rust port of `desktop.py`. Same public functions/types/behavior.
//! Windows ctypes calls are minimal `extern "system"` bindings (no windows-sys).
//! Async functions block internally (no async runtime dependency here).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

pub const SERVER: &str = "desktop";
pub const PREFIX: &str = "mcp__desktop__";

const _ACTIONS: [&str; 8] = [
    "list", "focus", "minimize", "maximize", "restore", "snap_left", "snap_right",
    "move_to_monitor",
];

const _MAX_LISTED: usize = 25;
const _LAUNCH_WAIT: f64 = 6.0;
const _CLOSE_WAIT: f64 = 3.0;

const _HOSTS: [&str; 5] = [
    "applicationframehost",
    "shellexperiencehost",
    "explorer",
    "searchhost",
    "textinputhost",
];

// ── Windows FFI (minimal extern "system") ───────────────────────────────────

#[cfg(windows)]
mod win {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use std::time::Duration;

    use serde_json::{json, Value};

    pub const IS_WINDOWS: bool = true;

    type Hwnd = *mut c_void;
    type Hmonitor = *mut c_void;
    type Handle = *mut c_void;
    type Lparam = isize;

    const _SW_MAXIMIZE: i32 = 3;
    const _SW_MINIMIZE: i32 = 6;
    const _SW_RESTORE: i32 = 9;
    const _SWP_NOZORDER: u32 = 0x0004;
    const _SWP_NOACTIVATE: u32 = 0x0010;
    const _GWL_EXSTYLE: i32 = -20;
    const _WS_EX_TOOLWINDOW: i32 = 0x00000080;
    const _WM_CLOSE: u32 = 0x0010;
    const _PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const _DWMWA_CLOAKED: u32 = 14;
    const _DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
    const _TH32CS_SNAPPROCESS: u32 = 0x00000002;
    const _CF_UNICODETEXT: u32 = 13;
    const _GMEM_MOVEABLE: u32 = 0x0002;

    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: Rect,
        rc_work: Rect,
        dw_flags: u32,
    }

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const CLSID_SHELL_LINK: Guid = Guid {
        data1: 0x00021401,
        data2: 0,
        data3: 0,
        data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46],
    };
    const IID_ISHELL_LINK_W: Guid = Guid {
        data1: 0x000214F9,
        data2: 0,
        data3: 0,
        data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46],
    };
    const IID_IPERSIST_FILE: Guid = Guid {
        data1: 0x0000010b,
        data2: 0,
        data3: 0,
        data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46],
    };

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> Hwnd;
        fn GetWindowThreadProcessId(hwnd: Hwnd, pid: *mut u32) -> u32;
        fn SetForegroundWindow(hwnd: Hwnd) -> i32;
        fn BringWindowToTop(hwnd: Hwnd) -> i32;
        fn ShowWindow(hwnd: Hwnd, cmd: i32) -> i32;
        fn IsIconic(hwnd: Hwnd) -> i32;
        fn IsZoomed(hwnd: Hwnd) -> i32;
        fn IsWindowVisible(hwnd: Hwnd) -> i32;
        fn GetWindowTextLengthW(hwnd: Hwnd) -> i32;
        fn GetWindowTextW(hwnd: Hwnd, buf: *mut u16, max: i32) -> i32;
        fn PostMessageW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> i32;
        fn AttachThreadInput(attach: u32, to: u32, f_attach: i32) -> i32;
        fn GetWindowLongW(hwnd: Hwnd, index: i32) -> i32;
        fn GetWindowRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
        fn SetWindowPos(
            hwnd: Hwnd,
            after: Hwnd,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        fn MonitorFromWindow(hwnd: Hwnd, flags: u32) -> Hmonitor;
        fn GetMonitorInfoW(hmon: Hmonitor, info: *mut MonitorInfo) -> i32;
        fn EnumWindows(
            callback: Option<unsafe extern "system" fn(Hwnd, Lparam) -> i32>,
            lparam: Lparam,
        ) -> i32;
        fn EnumDisplayMonitors(
            hdc: *mut c_void,
            clip: *mut Rect,
            callback: Option<unsafe extern "system" fn(Hmonitor, *mut c_void, *mut Rect, Lparam) -> i32>,
            lparam: Lparam,
        ) -> i32;
        fn OpenClipboard(hwnd: Hwnd) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn IsClipboardFormatAvailable(format: u32) -> i32;
        fn GetClipboardData(format: u32) -> Handle;
        fn SetClipboardData(format: u32, mem: Handle) -> Handle;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn CloseHandle(handle: Handle) -> i32;
        fn QueryFullProcessImageNameW(
            handle: Handle,
            flags: u32,
            buf: *mut u16,
            size: *mut u32,
        ) -> i32;
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> Handle;
        fn Process32FirstW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
        fn GetCurrentThreadId() -> u32;
        fn GlobalAlloc(flags: u32, bytes: usize) -> Handle;
        fn GlobalLock(mem: Handle) -> *mut c_void;
        fn GlobalUnlock(mem: Handle) -> i32;
        fn GlobalFree(mem: Handle) -> Handle;
    }

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmGetWindowAttribute(
            hwnd: Hwnd,
            attr: u32,
            value: *mut c_void,
            size: u32,
        ) -> i32;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: Hwnd,
            verb: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> Handle;
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            clsid: *const Guid,
            outer: *mut c_void,
            clsctx: u32,
            iid: *const Guid,
            out: *mut *mut c_void,
        ) -> i32;
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn hwnd_from_i64(value: i64) -> Hwnd {
        value as usize as Hwnd
    }

    fn i64_from_hwnd(hwnd: Hwnd) -> i64 {
        hwnd as isize as i64
    }

    fn from_wide(buf: &[u16]) -> String {
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..n])
    }

    pub fn processes() -> HashMap<u32, (u32, String)> {
        let mut out = HashMap::new();
        let snapshot = unsafe { CreateToolhelp32Snapshot(_TH32CS_SNAPPROCESS, 0) };
        if snapshot.is_null() || snapshot as isize == -1 {
            return out;
        }
        let mut entry: ProcessEntry32W = unsafe { std::mem::zeroed() };
        entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
        let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
        while more {
            let name = from_wide(&entry.sz_exe_file);
            out.insert(
                entry.th32_process_id,
                (entry.th32_parent_process_id, name),
            );
            more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
        }
        unsafe { CloseHandle(snapshot) };
        out
    }

    pub fn exe_name(pid: u32) -> String {
        let handle = unsafe { OpenProcess(_PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size) };
        unsafe { CloseHandle(handle) };
        if ok == 0 {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..size as usize]);
        path.rsplit(['\\', '/']).next().unwrap_or("").to_string()
    }

    fn cloaked(hwnd: Hwnd) -> bool {
        let mut value: u32 = 0;
        let rc = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                _DWMWA_CLOAKED,
                &mut value as *mut u32 as *mut c_void,
                std::mem::size_of::<u32>() as u32,
            )
        };
        rc == 0 && value != 0
    }

    struct EnumState {
        rows: Vec<Value>,
        exe_cache: HashMap<u32, String>,
    }

    unsafe extern "system" fn enum_visit(hwnd: Hwnd, lparam: Lparam) -> i32 {
        unsafe {
            let state = &mut *(lparam as *mut EnumState);
            if IsWindowVisible(hwnd) == 0 || GetWindowTextLengthW(hwnd) == 0 {
                return 1;
            }
            let ex_style = GetWindowLongW(hwnd, _GWL_EXSTYLE);
            if (ex_style & _WS_EX_TOOLWINDOW) != 0 || cloaked(hwnd) {
                return 1;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 {
                return 1;
            }
            if !state.exe_cache.contains_key(&pid) {
                let name = exe_name(pid);
                state.exe_cache.insert(pid, name);
            }
            let length = GetWindowTextLengthW(hwnd);
            let mut buf = vec![0u16; (length + 1) as usize];
            GetWindowTextW(hwnd, buf.as_mut_ptr(), length + 1);
            let title = from_wide(&buf).trim().to_string();
            let process = state.exe_cache.get(&pid).cloned().unwrap_or_default();
            state.rows.push(json!({
                "hwnd": i64_from_hwnd(hwnd),
                "pid": pid,
                "process": process,
                "title": title,
                "minimized": IsIconic(hwnd) != 0,
            }));
        }
        1
    }

    pub fn windows() -> Vec<Value> {
        let mut state = EnumState {
            rows: Vec::new(),
            exe_cache: HashMap::new(),
        };
        unsafe {
            EnumWindows(Some(enum_visit), &mut state as *mut EnumState as Lparam);
        }
        state.rows
    }

    pub fn rect(hwnd: i64) -> (i32, i32, i32, i32) {
        let mut r: Rect = unsafe { std::mem::zeroed() };
        unsafe { GetWindowRect(hwnd_from_i64(hwnd), &mut r) };
        (r.left, r.top, r.right, r.bottom)
    }

    pub fn frame_margins(hwnd: i64) -> (i32, i32, i32, i32) {
        let mut visible: Rect = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            DwmGetWindowAttribute(
                hwnd_from_i64(hwnd),
                _DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut visible as *mut Rect as *mut c_void,
                std::mem::size_of::<Rect>() as u32,
            )
        };
        if rc != 0 {
            return (0, 0, 0, 0);
        }
        let (left, top, right, bottom) = rect(hwnd);
        (
            visible.left - left,
            visible.top - top,
            right - visible.right,
            bottom - visible.bottom,
        )
    }

    struct MonitorState(Vec<(i32, i32, i32, i32)>);

    unsafe extern "system" fn monitor_visit(
        hmon: Hmonitor,
        _hdc: *mut c_void,
        _rc: *mut Rect,
        lparam: Lparam,
    ) -> i32 {
        unsafe {
            let state = &mut *(lparam as *mut MonitorState);
            let mut info: MonitorInfo = std::mem::zeroed();
            info.cb_size = std::mem::size_of::<MonitorInfo>() as u32;
            if GetMonitorInfoW(hmon, &mut info) != 0 {
                let w = info.rc_work;
                state.0.push((w.left, w.top, w.right, w.bottom));
            }
        }
        1
    }

    pub fn monitors() -> Vec<(i32, i32, i32, i32)> {
        let mut state = MonitorState(Vec::new());
        unsafe {
            EnumDisplayMonitors(
                null_mut(),
                null_mut(),
                Some(monitor_visit),
                &mut state as *mut MonitorState as Lparam,
            );
        }
        state.0.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        state.0
    }

    pub fn work_area(hwnd: i64) -> (i32, i32, i32, i32) {
        let mut info: MonitorInfo = unsafe { std::mem::zeroed() };
        info.cb_size = std::mem::size_of::<MonitorInfo>() as u32;
        unsafe {
            let hmon = MonitorFromWindow(hwnd_from_i64(hwnd), 2);
            GetMonitorInfoW(hmon, &mut info);
        }
        let w = info.rc_work;
        (w.left, w.top, w.right, w.bottom)
    }

    pub fn focus(hwnd: i64) -> bool {
        let h = hwnd_from_i64(hwnd);
        unsafe {
            ShowWindow(h, _SW_RESTORE);
            if SetForegroundWindow(h) != 0 {
                return true;
            }
            let foreground = GetForegroundWindow();
            let current = GetCurrentThreadId();
            let other = GetWindowThreadProcessId(foreground, null_mut());
            let attached = AttachThreadInput(current, other, 1) != 0;
            BringWindowToTop(h);
            let ok = SetForegroundWindow(h) != 0;
            if attached {
                AttachThreadInput(current, other, 0);
            }
            ok
        }
    }

    pub fn place(hwnd: i64, area: (i32, i32, i32, i32)) {
        let h = hwnd_from_i64(hwnd);
        unsafe {
            if IsZoomed(h) != 0 || IsIconic(h) != 0 {
                ShowWindow(h, _SW_RESTORE);
                std::thread::sleep(Duration::from_millis(350));
            }
        }
        let (left, top, right, bottom) = area;
        for _ in 0..2 {
            let (ml, mt, mr, mb) = frame_margins(hwnd);
            unsafe {
                SetWindowPos(
                    h,
                    null_mut(),
                    left - ml,
                    top - mt,
                    (right - left) + ml + mr,
                    (bottom - top) + mt + mb,
                    _SWP_NOZORDER | _SWP_NOACTIVATE,
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn monitor_index(hwnd: i64, monitors: &[(i32, i32, i32, i32)]) -> usize {
        let (left, top, right, bottom) = rect(hwnd);
        let cx = (left + right).div_euclid(2);
        let cy = (top + bottom).div_euclid(2);
        for (index, &(ml, mt, mr, mb)) in monitors.iter().enumerate() {
            if ml <= cx && cx < mr && mt <= cy && cy < mb {
                return index;
            }
        }
        0
    }

    pub fn do_action(action: &str, hwnd: i64, monitor: &str) -> (bool, String) {
        let h = hwnd_from_i64(hwnd);
        match action {
            "minimize" => {
                unsafe { ShowWindow(h, _SW_MINIMIZE) };
                std::thread::sleep(Duration::from_millis(250));
                (unsafe { IsIconic(h) } != 0, "minimized".to_string())
            }
            "maximize" => {
                unsafe { ShowWindow(h, _SW_MAXIMIZE) };
                std::thread::sleep(Duration::from_millis(250));
                (unsafe { IsZoomed(h) } != 0, "maximized".to_string())
            }
            "restore" => {
                unsafe { ShowWindow(h, _SW_RESTORE) };
                std::thread::sleep(Duration::from_millis(250));
                let ok = unsafe { IsIconic(h) == 0 && IsZoomed(h) == 0 };
                (ok, "restored".to_string())
            }
            "focus" => {
                let ok = focus(hwnd);
                std::thread::sleep(Duration::from_millis(250));
                let fg = unsafe { GetForegroundWindow() };
                (ok && i64_from_hwnd(fg) == hwnd, "brought to the front".to_string())
            }
            "snap_left" | "snap_right" => {
                let (left, top, right, bottom) = work_area(hwnd);
                let middle = (left + right).div_euclid(2);
                let area = if action == "snap_left" {
                    (left, top, middle, bottom)
                } else {
                    (middle, top, right, bottom)
                };
                place(hwnd, area);
                std::thread::sleep(Duration::from_millis(250));
                let (ml, mt, mr, mb) = frame_margins(hwnd);
                let (wl, wt, wr, wb) = rect(hwnd);
                let got = (wl + ml, wt + mt, wr - mr, wb - mb);
                let ok = (got.0 - area.0).abs() <= 8
                    && (got.1 - area.1).abs() <= 8
                    && (got.2 - area.2).abs() <= 8
                    && (got.3 - area.3).abs() <= 8;
                let said = if action == "snap_left" {
                    "on the left half"
                } else {
                    "on the right half"
                };
                (ok, said.to_string())
            }
            "move_to_monitor" => {
                let all = monitors();
                if all.len() < 2 {
                    return (false, "there is only one monitor".to_string());
                }
                let here = monitor_index(hwnd, &all);
                let want = monitor.trim().to_lowercase();
                let target: usize;
                if want.is_empty() || want == "next" || want == "other" || want == "second" {
                    target = (here + 1) % all.len();
                } else if want == "previous" || want == "prev" {
                    target = (here + all.len() - 1) % all.len();
                } else if !want.is_empty() && want.chars().all(|c| c.is_ascii_digit()) {
                    let number: usize = want.parse().unwrap_or(0);
                    if (1..=all.len()).contains(&number) {
                        target = number - 1;
                    } else {
                        return (
                            false,
                            format!(
                                "there is no monitor '{}' (this computer has {}, numbered left to right)",
                                monitor,
                                all.len()
                            ),
                        );
                    }
                } else {
                    return (
                        false,
                        format!(
                            "there is no monitor '{}' (this computer has {}, numbered left to right)",
                            monitor,
                            all.len()
                        ),
                    );
                }
                if target == here {
                    return (true, format!("already on monitor {}", here + 1));
                }
                let was_max = unsafe { IsZoomed(h) } != 0;
                let (sl, st, sr, sb) = all[here];
                let (tl, tt, tr, tb) = all[target];
                let (wl, wt, wr, wb) = rect(hwnd);
                let fx = (wl - sl) as f64 / (sr - sl).max(1) as f64;
                let fy = (wt - st) as f64 / (sb - st).max(1) as f64;
                let width = (wr - wl).min(tr - tl);
                let height = (wb - wt).min(tb - tt);
                let x = tl.max((tl + (fx * (tr - tl) as f64) as i32).min(tr - width));
                let y = tt.max((tt + (fy * (tb - tt) as f64) as i32).min(tb - height));
                unsafe {
                    ShowWindow(h, _SW_RESTORE);
                    SetWindowPos(
                        h,
                        null_mut(),
                        x,
                        y,
                        width,
                        height,
                        _SWP_NOZORDER | _SWP_NOACTIVATE,
                    );
                    if was_max {
                        ShowWindow(h, _SW_MAXIMIZE);
                    }
                }
                std::thread::sleep(Duration::from_millis(300));
                (
                    monitor_index(hwnd, &monitors()) == target,
                    format!("on monitor {}", target + 1),
                )
            }
            _ => (false, format!("no window action called '{}'", action)),
        }
    }

    pub fn post_close(hwnd: i64) {
        unsafe {
            PostMessageW(hwnd_from_i64(hwnd), _WM_CLOSE, 0, 0);
        }
    }

    pub fn clipboard_get() -> String {
        unsafe {
            if OpenClipboard(null_mut()) == 0 {
                return String::new();
            }
            let mut text = String::new();
            if IsClipboardFormatAvailable(_CF_UNICODETEXT) != 0 {
                let handle = GetClipboardData(_CF_UNICODETEXT);
                if !handle.is_null() {
                    let ptr = GlobalLock(handle) as *const u16;
                    if !ptr.is_null() {
                        let mut len = 0usize;
                        while *ptr.add(len) != 0 {
                            len += 1;
                        }
                        let slice = std::slice::from_raw_parts(ptr, len);
                        text = String::from_utf16_lossy(slice);
                        GlobalUnlock(handle);
                    }
                }
            }
            CloseClipboard();
            text
        }
    }

    pub fn clipboard_set(text: &str) -> String {
        unsafe {
            if OpenClipboard(null_mut()) == 0 {
                return String::new();
            }
            EmptyClipboard();
            let data = wide(text);
            let bytes = data.len() * std::mem::size_of::<u16>();
            let mem = GlobalAlloc(_GMEM_MOVEABLE, bytes);
            if !mem.is_null() {
                let ptr = GlobalLock(mem) as *mut u16;
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
                    GlobalUnlock(mem);
                    if SetClipboardData(_CF_UNICODETEXT, mem).is_null() {
                        GlobalFree(mem);
                    }
                } else {
                    GlobalFree(mem);
                }
            }
            CloseClipboard();
        }
        clipboard_get()
    }

    pub fn launch(target: &str) -> Result<(), String> {
        if target.starts_with("appsfolder:") {
            let appid = target.split_once(':').map(|x| x.1).unwrap_or("");
            return Command::new("explorer.exe")
                .arg(format!("shell:AppsFolder\\{}", appid))
                .spawn()
                .map(|_| ())
                .map_err(|e| e.to_string());
        }
        let verb = wide("open");
        let file = wide(target);
        let result = unsafe {
            ShellExecuteW(
                null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            )
        };
        if result as isize > 32 {
            Ok(())
        } else {
            Err(format!("ShellExecute failed ({})", result as isize))
        }
    }

    unsafe fn release(obj: *mut c_void) {
        if !obj.is_null() {
            let vtbl = *(obj as *mut *const *const c_void);
            let f: unsafe extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(*vtbl.add(2));
            f(obj);
        }
    }

    pub fn resolve_shortcut(path: &str) -> String {
        unsafe {
            let _ = CoInitializeEx(null_mut(), 2);
            let mut link: *mut c_void = null_mut();
            let hr = CoCreateInstance(
                &CLSID_SHELL_LINK,
                null_mut(),
                1,
                &IID_ISHELL_LINK_W,
                &mut link,
            );
            let mut result = String::new();
            if hr >= 0 && !link.is_null() {
                let vtbl = *(link as *mut *const *const c_void);
                let qi: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32 =
                    std::mem::transmute(*vtbl.add(0));
                let mut persist: *mut c_void = null_mut();
                if qi(link, &IID_IPERSIST_FILE, &mut persist) >= 0 && !persist.is_null() {
                    let pvtbl = *(persist as *mut *const *const c_void);
                    let load: unsafe extern "system" fn(*mut c_void, *const u16, u32) -> i32 =
                        std::mem::transmute(*pvtbl.add(5));
                    let w = wide(path);
                    if load(persist, w.as_ptr(), 0) >= 0 {
                        let get_path: unsafe extern "system" fn(
                            *mut c_void,
                            *mut u16,
                            i32,
                            *mut c_void,
                            u32,
                        ) -> i32 = std::mem::transmute(*vtbl.add(3));
                        let mut buf = [0u16; 1024];
                        if get_path(link, buf.as_mut_ptr(), buf.len() as i32, null_mut(), 0) >= 0 {
                            result = from_wide(&buf);
                        }
                    }
                    release(persist);
                }
                release(link);
            }
            CoUninitialize();
            result
        }
    }
}

#[cfg(not(windows))]
mod win {
    use std::collections::HashMap;
    use serde_json::Value;

    pub const IS_WINDOWS: bool = false;
    pub fn processes() -> HashMap<u32, (u32, String)> { HashMap::new() }
    pub fn exe_name(_pid: u32) -> String { String::new() }
    pub fn windows() -> Vec<Value> { Vec::new() }
    pub fn rect(_hwnd: i64) -> (i32, i32, i32, i32) { (0, 0, 0, 0) }
    pub fn frame_margins(_hwnd: i64) -> (i32, i32, i32, i32) { (0, 0, 0, 0) }
    pub fn monitors() -> Vec<(i32, i32, i32, i32)> { Vec::new() }
    pub fn work_area(_hwnd: i64) -> (i32, i32, i32, i32) { (0, 0, 0, 0) }
    pub fn focus(_hwnd: i64) -> bool { false }
    pub fn place(_hwnd: i64, _area: (i32, i32, i32, i32)) {}
    pub fn monitor_index(_hwnd: i64, _monitors: &[(i32, i32, i32, i32)]) -> usize { 0 }
    pub fn do_action(_action: &str, _hwnd: i64, _monitor: &str) -> (bool, String) { (false, String::new()) }
    pub fn post_close(_hwnd: i64) {}
    pub fn clipboard_get() -> String { String::new() }
    pub fn clipboard_set(_text: &str) -> String { String::new() }
    pub fn launch(_target: &str) -> Result<(), String> { Err("not supported".to_string()) }
    pub fn resolve_shortcut(_path: &str) -> String { String::new() }
}

// APPEND_MARKER
