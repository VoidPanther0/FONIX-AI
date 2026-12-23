// Native port of resources/stonic-computer/esc_guard.py.
//
// Esc during a computer-agent task should stop the task, but the agent itself
// also presses Esc (to close menus and popups). This installs a low-level
// keyboard hook (WH_KEYBOARD_LL) on its own thread and calls `on_escape` when
// Esc goes down. The callback runs on the hook thread: every key on the whole
// system waits for it, so it must return quickly.
//
// Same blind spots as the Python original: an elevated foreground window hides
// its keys from the hook, and remote-desktop / on-screen keyboards send Esc as
// injected input.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Listens for Esc while it is alive. One guard at a time: the hook is global.
pub struct EscGuard {
    stop: Arc<AtomicBool>,
    held: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl EscGuard {
    /// Installs the hook. `on_escape` runs on the hook thread: queue the work
    /// and return, and do not call `stop` from inside it.
    pub fn start(on_escape: impl Fn() + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let held = Arc::new(Mutex::new(None));
        #[cfg(windows)]
        {
            win32::set_callback(Box::new(on_escape));
            let flag = Arc::clone(&stop);
            let handle = std::thread::Builder::new()
                .name("esc-guard".to_string())
                .spawn(move || win32::run(flag))
                .ok();
            *held.lock().unwrap_or_else(|e| e.into_inner()) = handle;
        }
        #[cfg(not(windows))]
        {
            let _ = on_escape;
        }
        Self { stop, held }
    }

    /// Removes the hook and joins its thread. Safe to call more than once.
    pub fn stop(&mut self) {
        self.stop.swap(true, std::sync::atomic::Ordering::SeqCst);
        #[cfg(windows)]
        win32::shutdown();
        let handle = self.held.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

impl Drop for EscGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
mod win32 {
    use std::os::raw::c_int;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    const WH_KEYBOARD_LL: c_int = 13;
    const HC_ACTION: c_int = 0;
    const WM_KEYDOWN: usize = 0x0100;
    const WM_SYSKEYDOWN: usize = 0x0104;
    const WM_QUIT: u32 = 0x0012;
    const PM_NOREMOVE: u32 = 0x0000;
    const VK_ESCAPE: u32 = 0x1B;

    /// KBDLLHOOKSTRUCT from winuser.h.
    #[repr(C)]
    #[allow(dead_code)] // Laid out by the OS; only vk_code is read.
    struct KbdLlHookStruct {
        vk_code: u32,
        scan_code: u32,
        flags: u32,
        time: u32,
        extra_info: usize,
    }

    /// MSG from winuser.h, x64 layout (the one main.rs hotkey_loop uses).
    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)] // Filled by GetMessageW; only its return value matters.
    struct Msg {
        hwnd: isize,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt_x: i32,
        pt_y: i32,
    }

    type HookProc = Option<unsafe extern "system" fn(c_int, usize, isize) -> isize>;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowsHookExW(id_hook: c_int, proc: HookProc, module: isize, thread_id: u32) -> isize;
        fn UnhookWindowsHookEx(hook: isize) -> c_int;
        fn CallNextHookEx(hook: isize, code: c_int, w_param: usize, l_param: isize) -> isize;
        fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> c_int;
        fn PeekMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32, remove: u32) -> c_int;
        fn PostThreadMessageW(thread_id: u32, msg: u32, w_param: usize, l_param: isize) -> c_int;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
        fn GetModuleHandleW(name: *const u16) -> isize;
    }

    /// The user callback. The hook proc is a bare fn with no captures, so the
    /// only way in is a static: start() sets it, stop() clears it.
    static CALLBACK: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);
    /// The hook thread's id for PostThreadMessageW; 0 until its queue exists.
    static THREAD_ID: AtomicU32 = AtomicU32::new(0);

    pub fn set_callback(callback: Box<dyn Fn() + Send>) {
        *CALLBACK.lock().unwrap_or_else(|e| e.into_inner()) = Some(callback);
    }

    /// Ends the message loop and forgets the callback.
    pub fn shutdown() {
        CALLBACK.lock().unwrap_or_else(|e| e.into_inner()).take();
        let thread_id = THREAD_ID.load(Ordering::SeqCst);
        if thread_id != 0 {
            unsafe { PostThreadMessageW(thread_id, WM_QUIT, 0, 0) };
        }
    }

    /// Hook thread: install the hook, pump messages, unhook on the way out.
    pub fn run(stop: Arc<AtomicBool>) {
        unsafe {
            let mut msg = Msg::default();
            // The first PeekMessage creates this thread's message queue, so a
            // WM_QUIT posted after THREAD_ID is stored always gets delivered.
            PeekMessageW(&mut msg, 0, 0, 0, PM_NOREMOVE);
            THREAD_ID.store(GetCurrentThreadId(), Ordering::SeqCst);
            // stop() may have run before the id above was visible to it.
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), GetModuleHandleW(std::ptr::null()), 0);
            if hook == 0 {
                return;
            }
            while GetMessageW(&mut msg, 0, 0, 0) > 0 {}
            UnhookWindowsHookEx(hook);
        }
    }

    /// Runs on the hook thread for every key on the system: keep it tiny.
    unsafe extern "system" fn hook_proc(code: c_int, w_param: usize, l_param: isize) -> isize {
        if code == HC_ACTION && (w_param == WM_KEYDOWN || w_param == WM_SYSKEYDOWN) {
            let kb = l_param as *const KbdLlHookStruct;
            if !kb.is_null() && unsafe { (*kb).vk_code } == VK_ESCAPE {
                // try_lock: never wait on stop()'s lock inside the hook. A
                // panicking callback is caught so it cannot abort the process
                // by unwinding through this extern fn.
                if let Ok(slot) = CALLBACK.try_lock() {
                    if let Some(callback) = slot.as_ref() {
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback()));
                    }
                }
            }
        }
        unsafe { CallNextHookEx(0, code, w_param, l_param) }
    }
}
