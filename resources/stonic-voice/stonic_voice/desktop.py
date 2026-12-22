"""Desktop ke doosre programs: un ki windows aur un ka chalna, tools ki shakal mein.

Screen (screen.py) se farq: wahan dimagh apni aankh se khud dekhta aur click karta
hai. Yahan wo *naam se* baat karta hai: "Spotify chhota karo", "Chrome doosri
screen par le jao", "calculator kholo", "WhatsApp band karo". Kaam Windows ke apne
window manager se hota hai, keyboard shortcuts se nahi - shortcut dabo to wo
window chalega jis par abhi focus hai, aur jab user assistant se baat kar raha ho
wo aksar assistant khud hoti hai.

Do qaide har jagah:

  1. Fonix ki apni windows kabhi nishana nahi banti - na badi, na chhoti, na
     band. Us ka pura process darakht (jis terminal se wo chala, us samet) chhoda
     jata hai.
  2. Har kaam ke baad system se dobara parha jata hai: jo window nahi hili us
     ko "hili nahi" kaha jata hai, "ho gaya" nahi.

Tools (server `desktop`):
    window_control   list / focus / minimize / maximize / restore / snap / move monitor
    open_app         program us ke asli naam se kholo (Start Menu ki list)
    close_app        app ki windows ko sharm se band karo (WM_CLOSE, kabhi kill nahi)
    list_apps        is PC par lage programs ki fehrist
    clipboard        clipboard parho / likho (likhne ke baad dobara parh kar jaanch)

Windows par ctypes + pywin32; koi naya package nahi.
"""

from __future__ import annotations

import asyncio
import ctypes
import os
import re
import subprocess
import time
from ctypes import wintypes
from typing import Any, Callable

from claude_agent_sdk import tool
from loguru import logger

SERVER = "desktop"
PREFIX = f"mcp__{SERVER}__"

_IS_WINDOWS = os.name == "nt"

# ── Windows ke naap aur qaide ────────────────────────────────────────────────

_SW_MAXIMIZE, _SW_MINIMIZE, _SW_RESTORE = 3, 6, 9
_SWP_NOZORDER, _SWP_NOACTIVATE = 0x0004, 0x0010
_GWL_EXSTYLE = -20
_WS_EX_TOOLWINDOW = 0x00000080
_WM_CLOSE = 0x0010
_PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
_DWMWA_CLOAKED = 14
_DWMWA_EXTENDED_FRAME_BOUNDS = 9
_TH32CS_SNAPPROCESS = 0x00000002

_ACTIONS = ("list", "focus", "minimize", "maximize", "restore",
            "snap_left", "snap_right", "move_to_monitor")

# Ek app ki windows itni hi dikhayein - fehrist bolne ke liye hai, padhne ke liye nahi.
_MAX_LISTED = 25
# Launcher ke baad nayi window ka intezar (second). Store apps dheere uthte hain.
_LAUNCH_WAIT = 6.0
# Band karne ke baad app ke khud saval dhoondne ka waqt (save dialog etc.).
_CLOSE_WAIT = 3.0


if _IS_WINDOWS:
    _user32 = ctypes.WinDLL("user32", use_last_error=True)
    _kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    try:
        _dwm = ctypes.WinDLL("dwmapi")
    except OSError:  # purana Windows
        _dwm = None

    _user32.GetForegroundWindow.restype = wintypes.HWND
    _user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    _user32.GetWindowThreadProcessId.restype = wintypes.DWORD
    _user32.SetForegroundWindow.argtypes = [wintypes.HWND]
    _user32.BringWindowToTop.argtypes = [wintypes.HWND]
    _user32.ShowWindow.argtypes = [wintypes.HWND, ctypes.c_int]
    _user32.IsIconic.argtypes = [wintypes.HWND]
    _user32.IsZoomed.argtypes = [wintypes.HWND]
    _user32.IsWindowVisible.argtypes = [wintypes.HWND]
    _user32.GetWindowTextLengthW.argtypes = [wintypes.HWND]
    _user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
    _user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
    _user32.AttachThreadInput.argtypes = [wintypes.DWORD, wintypes.DWORD, wintypes.BOOL]
    _kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    _kernel32.OpenProcess.restype = wintypes.HANDLE
    _kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    _kernel32.QueryFullProcessImageNameW.argtypes = [
        wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD)]

    class _MONITORINFO(ctypes.Structure):
        _fields_ = [("cbSize", wintypes.DWORD), ("rcMonitor", wintypes.RECT),
                    ("rcWork", wintypes.RECT), ("dwFlags", wintypes.DWORD)]

    class _PROCESSENTRY32W(ctypes.Structure):
        _fields_ = [
            ("dwSize", wintypes.DWORD),
            ("cntUsage", wintypes.DWORD),
            ("th32ProcessID", wintypes.DWORD),
            ("th32DefaultHeapID", ctypes.c_size_t),
            ("th32ModuleID", wintypes.DWORD),
            ("cntThreads", wintypes.DWORD),
            ("th32ParentProcessID", wintypes.DWORD),
            ("pcPriClassBase", ctypes.c_long),
            ("dwFlags", wintypes.DWORD),
            ("szExeFile", wintypes.WCHAR * 260),
        ]

    _user32.MonitorFromWindow.restype = wintypes.HMONITOR
    _user32.MonitorFromWindow.argtypes = [wintypes.HWND, wintypes.DWORD]
    _user32.GetMonitorInfoW.argtypes = [wintypes.HMONITOR, ctypes.POINTER(_MONITORINFO)]


# ── Naam ka mel (fold / words) ───────────────────────────────────────────────

def fold(text: Any) -> str:
    """Chhote huroof, sirf akshar aur ank: "Visual Studio Code" -> "visualstudiocode"."""
    return re.sub(r"[^a-z0-9]+", "", str(text or "").lower())


def words(text: Any) -> list[str]:
    return [w for w in re.split(r"[^a-z0-9]+", str(text or "").lower()) if w]


def _initials_match(word: str, name_words: list[str]) -> bool:
    """"vs" = shuru ke huroof "Visual Studio" ke - chhote mukhtasar naamon ke liye."""
    if not word.isalpha() or len(word) > 4:
        return False
    for start in range(len(name_words)):
        joined = ""
        for name_word in name_words[start:]:
            joined += name_word[0]
            if joined == word:
                return True
            if len(joined) >= len(word):
                break
    return False


def score(query: str, name: str) -> int:
    """Query is naam se kitna milta hai (0 = nahi). Bara = behtar.

    Teen tarah ka mel, tarteeb se:
      poora naam barabar        "whatsapp" == "WhatsApp"         100
      naam query ke andar       "vscode" in "visualstudiocode"    80 se kam
      har lafz milta           "vs code" ~ "Visual Studio Code"   60 se kam
                                (shuru se, ya mukhtasar huroof se)
    """
    q, n = fold(query), fold(name)
    if not q or not n:
        return 0
    if q == n:
        return 100
    if q in n:
        return 80 - min(len(n) // 20, 10)
    qw, nw = words(query), words(name)
    if qw and nw and all(
            any(n_word.startswith(w) or w.startswith(n_word) for n_word in nw)
            or _initials_match(w, nw) for w in qw):
        return 60 - min(len(n) // 20, 10)
    return 0


# ── Process darakht: apne aap ko kabhi nishana nahi banate ───────────────────

def _processes() -> dict[int, tuple[int, str]]:
    """{pid: (parent pid, exe ka naam)} is waqt chalte tamam programs ka."""
    out: dict[int, tuple[int, str]] = {}
    snapshot = _kernel32.CreateToolhelp32Snapshot(_TH32CS_SNAPPROCESS, 0)
    if snapshot in (None, 0, ctypes.c_void_p(-1).value):
        return out
    try:
        entry = _PROCESSENTRY32W()
        entry.dwSize = ctypes.sizeof(entry)
        more = _kernel32.Process32FirstW(snapshot, ctypes.byref(entry))
        while more:
            out[int(entry.th32ProcessID)] = (int(entry.th32ParentProcessID), str(entry.szExeFile))
            more = _kernel32.Process32NextW(snapshot, ctypes.byref(entry))
    finally:
        _kernel32.CloseHandle(snapshot)
    return out


def own_pids(processes: dict[int, tuple[int, str]] | None = None) -> set[int]:
    """Fonix ka pura process darakht: khud, us ke baap (terminal / Electron) aur un ke bachche."""
    if not _IS_WINDOWS:
        return {os.getpid()}
    procs = _processes() if processes is None else processes
    me = os.getpid()
    own = {me}
    pid = me
    for _ in range(64):
        parent = procs.get(pid, (0, ""))[0]
        if not parent or parent in own:
            break
        own.add(parent)
        pid = parent
    grew = True
    while grew:
        grew = False
        for child, (parent, _name) in procs.items():
            if parent in own and child not in own:
                own.add(child)
                grew = True
    return own


# ── Windows ki fehrist ──────────────────────────────────────────────────────

def _exe_name(pid: int) -> str:
    handle = _kernel32.OpenProcess(_PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
    if not handle:
        return ""
    try:
        buffer = ctypes.create_unicode_buffer(1024)
        size = wintypes.DWORD(len(buffer))
        if _kernel32.QueryFullProcessImageNameW(handle, 0, buffer, ctypes.byref(size)):
            return os.path.basename(buffer.value)
    finally:
        _kernel32.CloseHandle(handle)
    return ""


def _cloaked(hwnd: Any) -> bool:
    """UWP ke chhupe hue ghost windows (jo taskbar par nahi dikhte)."""
    if _dwm is None:
        return False
    value = wintypes.DWORD(0)
    if _dwm.DwmGetWindowAttribute(hwnd, _DWMWA_CLOAKED, ctypes.byref(value), ctypes.sizeof(value)) != 0:
        return False
    return bool(value.value)


def _windows() -> list[dict[str, Any]]:
    """Top-level windows, aage se peeche, jo user ko taskbar par dikhti hain."""
    rows: list[dict[str, Any]] = []
    if not _IS_WINDOWS:
        return rows
    enum_proc = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    exe_cache: dict[int, str] = {}

    def visit(hwnd: Any, _lparam: Any) -> bool:
        if not _user32.IsWindowVisible(hwnd) or _user32.GetWindowTextLengthW(hwnd) == 0:
            return True
        try:
            ex_style = _user32.GetWindowLongW(hwnd, _GWL_EXSTYLE)
        except Exception:  # noqa: BLE001
            ex_style = 0
        if ex_style & _WS_EX_TOOLWINDOW or _cloaked(hwnd):
            return True
        pid = wintypes.DWORD(0)
        _user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
        if not pid.value:
            return True
        if pid.value not in exe_cache:
            exe_cache[pid.value] = _exe_name(pid.value)
        length = _user32.GetWindowTextLengthW(hwnd)
        title = ctypes.create_unicode_buffer(length + 1)
        _user32.GetWindowTextW(hwnd, title, length + 1)
        rows.append({
            "hwnd": hwnd,
            "pid": pid.value,
            "process": exe_cache[pid.value],
            "title": title.value.strip(),
            "minimized": bool(_user32.IsIconic(hwnd)),
        })
        return True

    _user32.EnumWindows(enum_proc(visit), 0)
    return rows


# UWP / shell windows kisi doosre process ke naam par dikhti hain: asal naam title hai.
_HOSTS = {"applicationframehost", "shellexperiencehost", "explorer", "searchhost", "textinputhost"}


def _label(row: dict[str, Any]) -> str:
    """Baat mein jo naam: aam tor par program ka apna, host windows ke liye title."""
    process = str(row.get("process") or "").removesuffix(".exe").removesuffix(".EXE")
    title = str(row.get("title") or "").strip()
    if process.lower() in _HOSTS and title:
        return title
    return process or title or "the window"


def _matches(row: dict[str, Any], app: str) -> bool:
    """Kya ye window `app` ki hai? Chhote naam (2-3 huroof) sirf poore naam se."""
    query = fold(app)
    if not query:
        return False
    process = fold(row.get("process"))
    for suffix in ("exe",):
        if process.endswith(suffix):
            process = process[: -len(suffix)]
    if len(query) < 4:
        return query == process
    return query in fold(f"{row.get('process')} {row.get('title')}")


def _close_candidates(app: str) -> list[dict[str, Any]]:
    """Band karne ke liye windows - sakht mel, kyunki band karna wapas nahi hota.

    Pehle process ke naam se (wahi asli app hai). Title se sirf tab jab koi
    process na mile, title usi naam se SHURU ho aur chhota ho - "Calculator"
    haan, magar "Calculator - Google Search" (browser ki tab) nahi.
    """
    rows = _visible()
    q = fold(app)
    if not q:
        return []
    if len(q) < 4:
        direct = [row for row in rows if q == fold(row.get("process")).removesuffix("exe")]
    else:
        direct = [row for row in rows
                  if q in fold(row.get("process"))
                  and fold(row.get("process")).removesuffix("exe") not in _HOSTS]
    if direct:
        return direct
    return [row for row in rows
            if fold(row.get("title")).startswith(q) and len(str(row.get("title") or "")) <= 40]


def _visible(app: str = "", rows: list[dict[str, Any]] | None = None) -> list[dict[str, Any]]:
    """User ki tamam windows (Fonix ke ilawa), aage se peeche - ya `app` ki."""
    all_rows = _windows() if rows is None else rows
    own = own_pids()
    visible = [row for row in all_rows if row.get("pid") not in own]
    if not str(app or "").strip():
        return visible
    return [row for row in visible if _matches(row, app)]


def _rows_of(app: str, rows: list[dict[str, Any]] | None = None) -> list[dict[str, Any]]:
    """`app` ki windows (aage se peeche). `app` khali = sab se aage wali, Fonix ke ilawa."""
    found = _visible(app, rows)
    return found if str(app or "").strip() else found[:1]


# ── Jagah (pixels, monitors, frame) ──────────────────────────────────────────

def _rect(hwnd: Any) -> tuple[int, int, int, int]:
    r = wintypes.RECT()
    _user32.GetWindowRect(hwnd, ctypes.byref(r))
    return r.left, r.top, r.right, r.bottom


def _frame_margins(hwnd: Any) -> tuple[int, int, int, int]:
    """Windows 10/11 ki chhupi hui border (left, top, right, bottom).

    GetWindowRect mein wo border shamil hai jo nazar nahi aata: us par seedha
    rakho to window ~7 px khisak kar dikhti hai. Nazar aane wala frame DWM
    batata hai.
    """
    if _dwm is None:
        return 0, 0, 0, 0
    visible = wintypes.RECT()
    if _dwm.DwmGetWindowAttribute(hwnd, _DWMWA_EXTENDED_FRAME_BOUNDS,
                                 ctypes.byref(visible), ctypes.sizeof(visible)) != 0:
        return 0, 0, 0, 0
    left, top, right, bottom = _rect(hwnd)
    return (visible.left - left, visible.top - top,
            right - visible.right, bottom - visible.bottom)


def _monitors() -> list[tuple[int, int, int, int]]:
    """Har monitor ka kaam ka area (taskbar ke bagair), baayein se daayein."""
    found: list[tuple[int, int, int, int]] = []
    if not _IS_WINDOWS:
        return found
    proc = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HMONITOR, wintypes.HDC,
                             ctypes.POINTER(wintypes.RECT), wintypes.LPARAM)

    def visit(hmon: Any, _hdc: Any, _rc: Any, _p: Any) -> bool:
        info = _MONITORINFO()
        info.cbSize = ctypes.sizeof(_MONITORINFO)
        if _user32.GetMonitorInfoW(hmon, ctypes.byref(info)):
            w = info.rcWork
            found.append((w.left, w.top, w.right, w.bottom))
        return True

    _user32.EnumDisplayMonitors(None, None, proc(visit), 0)
    return sorted(found, key=lambda r: (r[0], r[1]))


def _work_area(hwnd: Any) -> tuple[int, int, int, int]:
    info = _MONITORINFO()
    info.cbSize = ctypes.sizeof(_MONITORINFO)
    _user32.GetMonitorInfoW(_user32.MonitorFromWindow(hwnd, 2), ctypes.byref(info))
    w = info.rcWork
    return w.left, w.top, w.right, w.bottom


def _monitor_index(hwnd: Any, monitors: list[tuple[int, int, int, int]]) -> int:
    left, top, right, bottom = _rect(hwnd)
    cx, cy = (left + right) // 2, (top + bottom) // 2
    for index, (ml, mt, mr, mb) in enumerate(monitors):
        if ml <= cx < mr and mt <= cy < mb:
            return index
    return 0


def _focus(hwnd: Any) -> bool:
    """Window ko aage lao - taskbar par click jaisa.

    Windows peeche chalte process ko aage aane nahi deta, is liye jab seedha
    nahi hota to foreground thread se attach hokar dobara koshish.
    """
    _user32.ShowWindow(hwnd, _SW_RESTORE)
    if _user32.SetForegroundWindow(hwnd):
        return True
    foreground = _user32.GetForegroundWindow()
    current = _kernel32.GetCurrentThreadId()
    other = _user32.GetWindowThreadProcessId(foreground, None)
    attached = bool(_user32.AttachThreadInput(current, other, True))
    try:
        _user32.BringWindowToTop(hwnd)
        return bool(_user32.SetForegroundWindow(hwnd))
    finally:
        if attached:
            _user32.AttachThreadInput(current, other, False)


def _place(hwnd: Any, area: tuple[int, int, int, int]) -> None:
    """Window ka nazar aane wala frame theek `area` par rakho.

    Maximised / minimised window pehle restore hoti hai aur Windows us par
    animation chalata hai - animation ke beech bheja move us ke baad overwrite
    ho jata hai (is liye thoda intezar), aur frame margins restore ke baad hi
    theek milte hain (is liye do dafa).
    """
    if _user32.IsZoomed(hwnd) or _user32.IsIconic(hwnd):
        _user32.ShowWindow(hwnd, _SW_RESTORE)
        time.sleep(0.35)
    left, top, right, bottom = area
    for _ in range(2):
        ml, mt, mr, mb = _frame_margins(hwnd)
        _user32.SetWindowPos(hwnd, None, left - ml, top - mt,
                             (right - left) + ml + mr, (bottom - top) + mt + mb,
                             _SWP_NOZORDER | _SWP_NOACTIVATE)
        time.sleep(0.1)


def _do(action: str, hwnd: Any, monitor: str = "") -> tuple[bool, str]:
    """Ek window par kaam, phir system se dobara parh kar (happened?, what to say)."""
    if action == "minimize":
        _user32.ShowWindow(hwnd, _SW_MINIMIZE)
        time.sleep(0.25)
        return bool(_user32.IsIconic(hwnd)), "minimized"
    if action == "maximize":
        _user32.ShowWindow(hwnd, _SW_MAXIMIZE)
        time.sleep(0.25)
        return bool(_user32.IsZoomed(hwnd)), "maximized"
    if action == "restore":
        _user32.ShowWindow(hwnd, _SW_RESTORE)
        time.sleep(0.25)
        return not _user32.IsIconic(hwnd) and not _user32.IsZoomed(hwnd), "restored"
    if action == "focus":
        ok = _focus(hwnd)
        time.sleep(0.25)
        return ok and int(_user32.GetForegroundWindow() or 0) == int(hwnd), "brought to the front"
    if action in ("snap_left", "snap_right"):
        left, top, right, bottom = _work_area(hwnd)
        middle = (left + right) // 2
        area = (left, top, middle, bottom) if action == "snap_left" else (middle, top, right, bottom)
        _place(hwnd, area)
        time.sleep(0.25)
        ml, mt, mr, mb = _frame_margins(hwnd)
        wl, wt, wr, wb = _rect(hwnd)
        got = (wl + ml, wt + mt, wr - mr, wb - mb)
        ok = all(abs(a - b) <= 8 for a, b in zip(got, area))
        return ok, "on the left half" if action == "snap_left" else "on the right half"
    if action == "move_to_monitor":
        monitors = _monitors()
        if len(monitors) < 2:
            return False, "there is only one monitor"
        here = _monitor_index(hwnd, monitors)
        want = str(monitor or "next").strip().lower()
        if want in ("next", "other", "second", ""):
            target = (here + 1) % len(monitors)
        elif want in ("previous", "prev"):
            target = (here - 1) % len(monitors)
        elif want.isdigit() and 1 <= int(want) <= len(monitors):
            target = int(want) - 1
        else:
            return False, (f"there is no monitor '{monitor}' (this computer has "
                           f"{len(monitors)}, numbered left to right)")
        if target == here:
            return True, f"already on monitor {here + 1}"
        was_max = bool(_user32.IsZoomed(hwnd))
        sl, st, sr, sb = monitors[here]
        tl, tt, tr, tb = monitors[target]
        wl, wt, wr, wb = _rect(hwnd)
        fx = (wl - sl) / max(1, sr - sl)
        fy = (wt - st) / max(1, sb - st)
        width = min(wr - wl, tr - tl)
        height = min(wb - wt, tb - tt)
        x = max(tl, min(tl + int(fx * (tr - tl)), tr - width))
        y = max(tt, min(tt + int(fy * (tb - tt)), tb - height))
        _user32.ShowWindow(hwnd, _SW_RESTORE)
        _user32.SetWindowPos(hwnd, None, x, y, width, height, _SWP_NOZORDER | _SWP_NOACTIVATE)
        if was_max:
            _user32.ShowWindow(hwnd, _SW_MAXIMIZE)
        time.sleep(0.3)
        return _monitor_index(hwnd, _monitors()) == target, f"on monitor {target + 1}"
    return False, f"no window action called {action!r}"


# ── Lage hue programs (Start Menu) ───────────────────────────────────────────

def _start_menu_shortcuts() -> list[tuple[str, str]]:
    """[(naam, .lnk ka path)] - wohi jo Start Menu mein dikhte hain."""
    roots = []
    appdata = os.environ.get("APPDATA")
    programdata = os.environ.get("ProgramData")
    if appdata:
        roots.append(os.path.join(appdata, "Microsoft", "Windows", "Start Menu", "Programs"))
    if programdata:
        roots.append(os.path.join(programdata, "Microsoft", "Windows", "Start Menu", "Programs"))
    found: list[tuple[str, str]] = []
    seen: set[str] = set()
    for root in roots:
        for folder, _dirs, files in os.walk(root):
            for name in files:
                if not name.lower().endswith(".lnk"):
                    continue
                display = os.path.splitext(name)[0]
                # Start Menu ke moqarar folders (Accessories, Windows Tools…) ke
                # andar se bhi wohi naam; wohi naam dobara na aaye.
                key = fold(display)
                if not key or key in seen or "uninstall" in key or "readme" in key:
                    continue
                seen.add(key)
                found.append((display, os.path.join(folder, name)))
    return found


# Start Menu ki poori fehrist (Store apps samet) mehngi hai - ek minute tak yaad.
_APPS_CACHE: tuple[float, list[tuple[str, str]]] | None = None
_APPS_CACHE_SECS = 60.0


def _start_apps() -> list[tuple[str, str]]:
    """[(naam, "appsfolder:<AppID>")] - Windows ki apni fehrist (Get-StartApps).

    Yahi wo fehrist hai jo Start Menu dikhata hai: Store apps (Calculator,
    Settings, Photos) bhi is mein hain, sirf .lnk wale desktop programs nahi.
    """
    if not _IS_WINDOWS:
        return []
    try:
        result = subprocess.run(
            ["powershell", "-NoProfile", "-NonInteractive", "-Command",
             "[Console]::OutputEncoding=[Text.Encoding]::UTF8; "
             "Get-StartApps | ForEach-Object { $_.Name + [char]9 + $_.AppID }"],
            capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=20,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
    except (OSError, subprocess.SubprocessError) as error:
        logger.debug(f"Desktop: Get-StartApps nahi chala: {error}")
        return []
    out: list[tuple[str, str]] = []
    for line in (result.stdout or "").splitlines():
        name, _tab, appid = line.partition("\t")
        if name.strip() and appid.strip():
            out.append((name.strip(), f"appsfolder:{appid.strip()}"))
    return out


def _installed() -> list[tuple[str, str]]:
    """Sab lage programs: pehle .lnk (jinka target pata chalta hai), phir baqi Start apps."""
    global _APPS_CACHE
    shortcuts = _start_menu_shortcuts()
    known = {fold(name) for name, _path in shortcuts}
    now = time.monotonic()
    if _APPS_CACHE is None or now - _APPS_CACHE[0] > _APPS_CACHE_SECS:
        _APPS_CACHE = (now, _start_apps())
    extra = [(name, target) for name, target in _APPS_CACHE[1] if fold(name) not in known]
    return shortcuts + extra


def _launch(target: str) -> None:
    """Ek program kholo: .lnk par click, ya Store app ko AppsFolder se."""
    if target.startswith("appsfolder:"):
        subprocess.Popen(["explorer.exe", f"shell:AppsFolder\\{target.split(':', 1)[1]}"])
    else:
        os.startfile(target)  # noqa: S606 - yahi Start Menu par click karna hai


def _resolve_shortcut(path: str) -> str:
    """Shortcut ka asal target (.exe) - taake pata chale app pehle se chal rahi hai ya nahi."""
    try:
        import pythoncom
        from win32com.client import Dispatch
    except Exception:  # noqa: BLE001 - pywin32 ka COM hissa na ho to sirf launch
        return ""
    try:
        pythoncom.CoInitialize()
    except Exception:  # noqa: BLE001
        pass
    shortcut = None
    try:
        shortcut = Dispatch("WScript.Shell").CreateShortcut(path)
        return str(shortcut.TargetPath or "")
    except Exception:  # noqa: BLE001
        return ""
    finally:
        shortcut = None  # COM ko chhodne se PEHLE object chhoro (warna IUnknown warning)
        try:
            pythoncom.CoUninitialize()
        except Exception:  # noqa: BLE001
            pass


def _clipboard_get() -> str:
    import win32clipboard

    win32clipboard.OpenClipboard()
    try:
        if not win32clipboard.IsClipboardFormatAvailable(win32clipboard.CF_UNICODETEXT):
            return ""
        return str(win32clipboard.GetClipboardData(win32clipboard.CF_UNICODETEXT) or "")
    finally:
        win32clipboard.CloseClipboard()


def _clipboard_set(text: str) -> str:
    import win32clipboard

    win32clipboard.OpenClipboard()
    try:
        win32clipboard.EmptyClipboard()
        win32clipboard.SetClipboardText(text, win32clipboard.CF_UNICODETEXT)
    finally:
        win32clipboard.CloseClipboard()
    # Likhne ke baad dobara parho: "rakh diya" bina jaanch ke nahi kehte.
    return _clipboard_get()


def _best_match(query: str, candidates: list[tuple[str, str]]) -> tuple[str, str] | None:
    best: tuple[int, str, str] | None = None
    for name, path in candidates:
        value = score(query, name)
        if value <= 0:
            continue
        # Bara score; barabar ho to chhota (zayada theek) naam.
        if best is None or (value, -len(name)) > (best[0], -len(best[1])):
            best = (value, name, path)
    return (best[1], best[2]) if best else None


# ── Jawab (Claude ke tools ki shakal) ────────────────────────────────────────

def _ok(text: str) -> dict[str, Any]:
    return {"content": [{"type": "text", "text": text}], "is_error": False}


def _fail(text: str) -> dict[str, Any]:
    return {"content": [{"type": "text", "text": text}], "is_error": True}


def _object(properties: dict[str, Any], required: list[str]) -> dict[str, Any]:
    return {"type": "object", "properties": properties, "required": required}


# ── Tools ka naqsha ─────────────────────────────────────────────────────────

def tool_specs() -> list[tuple[str, str, dict[str, Any]]]:
    """(naam, kaam, arguments) - har tool ek dafa, yahan."""
    return [
        (
            "window_control",
            (
                "An application's WINDOWS, by the app's name: minimize, maximize, restore, "
                "snap_left / snap_right (half the screen), focus (bring to the front), "
                "move_to_monitor (monitor: 'next', 'previous' or a number, left to right), "
                "list (what is open). Put the app in 'app' as the user said it; leave it out "
                "for 'this window' (the frontmost that is not the assistant). Never acts on "
                "the assistant's own windows. Every change is read back: if the answer says "
                "'failed', the window did not change - say so instead of claiming success. "
                "Opening an app is open_app; closing it is close_app."
            ),
            _object({
                "action": {"type": "string", "enum": list(_ACTIONS),
                           "description": " | ".join(_ACTIONS)},
                "app": {"type": "string", "description": "The application, as the user named it"},
                "monitor": {"type": "string", "description": "For move_to_monitor: next | previous | 1, 2, 3..."},
            }, ["action"]),
        ),
        (
            "open_app",
            (
                "Open a program on this PC by the name the user said, matched against the "
                "programs actually installed (Start Menu), in any language. If it is already "
                "running its window is brought to the front instead of starting a second copy. "
                "Use this for 'open X' - not for files (system-open) and not for the browser."
            ),
            _object({
                "app": {"type": "string", "description": "The program, as the user named it"},
            }, ["app"]),
        ),
        (
            "close_app",
            (
                "Close an application by its name - politely, the way its own X button does, so "
                "unsaved work gets its save dialog. Never the assistant itself. Use for 'close X' "
                "or 'band karo X'. If the app stays open (for example waiting on 'save?'), say that "
                "it is asking, do not force it."
            ),
            _object({
                "app": {"type": "string", "description": "The application, as the user named it"},
            }, ["app"]),
        ),
        (
            "list_apps",
            (
                "The programs installed on this PC (Start Menu), optionally filtered by a word. "
                "Use it when the user asks what is available or when a name did not match."
            ),
            _object({
                "filter": {"type": "string", "description": "Only names containing this word (optional)"},
            }, []),
        ),
        (
            "clipboard",
            (
                "Read what the user has copied, or put text on the clipboard (action get / set). "
                "Use it for 'what did I copy', 'copy this', or to hand text to another app by "
                "paste. Setting is read back, so a failed set is reported as failed."
            ),
            _object({
                "action": {"type": "string", "enum": ["get", "set"]},
                "text": {"type": "string", "description": "For set: the text to copy"},
            }, ["action"]),
        ),
    ]


def tool_names() -> list[str]:
    return [name for name, _description, _schema in tool_specs()]


# ── Tools ka kaam ───────────────────────────────────────────────────────────

async def window_control(args: dict[str, Any]) -> dict[str, Any]:
    if not _IS_WINDOWS:
        return _fail("Window control works on Windows only.")
    action = str(args.get("action") or "").strip().lower()
    app = str(args.get("app") or args.get("app_name") or "").strip()
    if action not in _ACTIONS:
        return _fail(f"There is no action {action or '(empty)'!r}. Valid actions: {', '.join(_ACTIONS)}.")
    try:
        if action == "list":
            rows = _rows_of("")
            own = own_pids()
            every = [row for row in _windows() if row["pid"] not in own][:_MAX_LISTED]
            if not every:
                return _ok("No other window is open.")
            return _ok("Open windows, front to back: " + ", ".join(
                f"{_label(row)}{' (minimized)' if row['minimized'] else ''}" for row in every))
        rows = _rows_of(app)
        if not rows:
            return _fail(f"{app} has no open window." if app else
                         "There is no window to act on (the assistant's own are never touched).")
        # minimize / maximize / restore har window par; baqi sirf saamne wali par.
        targets = rows if action in ("minimize", "maximize", "restore") and app else rows[:1]
        done: list[str] = []
        failed: list[str] = []
        for row in targets:
            ok, said = await asyncio.to_thread(_do, action, row["hwnd"], str(args.get("monitor") or ""))
            (done if ok else failed).append(said)
        who = _label(rows[0])
        if done and not failed:
            return _ok(f"Done: {who} is {done[0]}" + (f" ({len(done)} windows)" if len(done) > 1 else "") + ".")
        if done:
            return _fail(f"Partly done: {len(done)} of {len(targets)} windows of {who} are {done[0]}; "
                         f"the others did not change.")
        return _fail(f"Failed: {who} did not change - it is not {failed[0]}.")
    except Exception as error:  # noqa: BLE001 - tool kabhi na girre
        logger.warning(f"Desktop: window_control girra: {type(error).__name__}: {error}")
        return _fail(f"window_control failed: {type(error).__name__}: {error}")


async def open_app(args: dict[str, Any]) -> dict[str, Any]:
    if not _IS_WINDOWS:
        return _fail("Opening apps like this works on Windows only.")
    query = str(args.get("app") or "").strip()
    if not query:
        return _fail("Which app should I open?")
    try:
        # Pehli dafa Start Menu ki fehrist PowerShell se aati hai (~1 s): event loop ko na roko.
        candidates = await asyncio.to_thread(_installed)
        match = _best_match(query, candidates)
        if match is None:
            nearby = [name for name, _path in candidates if any(
                word and word in fold(name) for word in words(query))][:8]
            hint = f" Similar installed names: {', '.join(nearby)}." if nearby else ""
            return _fail(f"No installed program is called '{query}'.{hint} "
                         "Try list_apps to see what is there.")
        name, path = match
        target = "" if path.startswith("appsfolder:") else await asyncio.to_thread(_resolve_shortcut, path)
        exe = os.path.basename(target) if target else ""

        # Pehle se chal rahi hai? Us ki window aage lao - doosri copy nahi kholte.
        running = []
        if exe:
            running = [row for row in _visible() if fold(row.get("process")) == fold(exe)]
        else:
            # Shortcut ka target pata nahi chala (Store app / shell shortcut):
            # naam se hi dekho - magar sirf yahan, jab asli exe maloom hi nahi.
            running = [row for row in _visible() if _matches(row, name)]
        if running:
            ok = await asyncio.to_thread(_focus, running[0]["hwnd"])
            if ok:
                return _ok(f"{name} is already running - brought its window to the front.")
            return _ok(f"{name} is already running (its window could not be raised).")

        try:
            _launch(path)
        except OSError as error:
            return _fail(f"{name} could not be started: {error}")

        # Nayi window ka thoda intezar - ho to "opened", warna saaf "started".
        deadline = time.monotonic() + _LAUNCH_WAIT
        while time.monotonic() < deadline:
            await asyncio.sleep(0.2)
            fresh = [row for row in _visible()
                     if (exe and fold(row.get("process")) == fold(exe))
                     or fold(name) in fold(row.get("title"))]
            if fresh:
                return _ok(f"Opened {name}.")
        return _ok(f"Started {name} - it has not shown a window yet, so I cannot confirm it opened.")
    except Exception as error:  # noqa: BLE001
        logger.warning(f"Desktop: open_app girra: {type(error).__name__}: {error}")
        return _fail(f"open_app failed: {type(error).__name__}: {error}")


async def close_app(args: dict[str, Any]) -> dict[str, Any]:
    if not _IS_WINDOWS:
        return _fail("Closing apps like this works on Windows only.")
    query = str(args.get("app") or "").strip()
    if not query:
        return _fail("Which app should I close?")
    try:
        rows = _close_candidates(query)
        if not rows:
            return _fail(f"{query} has no open window (nothing to close).")
        handles = [row["hwnd"] for row in rows]
        who = _label(rows[0])
        for hwnd in handles:
            _user32.PostMessageW(hwnd, _WM_CLOSE, 0, 0)
        deadline = time.monotonic() + _CLOSE_WAIT
        while time.monotonic() < deadline:
            await asyncio.sleep(0.25)
            if not any(row["hwnd"] in handles for row in _close_candidates(query)):
                return _ok(f"Closed {who}.")
        left = [row for row in _close_candidates(query) if row["hwnd"] in handles]
        if left:
            return _fail(f"{who} is still open - it is probably asking to save something. "
                         "I will not force it; answer its dialog and I can close it after.")
        return _ok(f"Closed {who}.")
    except Exception as error:  # noqa: BLE001
        logger.warning(f"Desktop: close_app girra: {type(error).__name__}: {error}")
        return _fail(f"close_app failed: {type(error).__name__}: {error}")


def _installed_names() -> list[str]:
    return [name for name, _path in _installed()]


async def list_apps(args: dict[str, Any]) -> dict[str, Any]:
    if not _IS_WINDOWS:
        return _fail("The installed-apps list is read from the Windows Start Menu.")
    query = str(args.get("filter") or "").strip()
    try:
        names = await asyncio.to_thread(_installed_names)
        if query:
            names = [name for name in names if fold(query) in fold(name) or score(query, name) > 0]
        names.sort(key=str.lower)
        if not names:
            return _ok(f"No installed program matches '{query}'." if query else "No installed program was found.")
        shown = names[:_MAX_LISTED * 2]
        more = len(names) - len(shown)
        return _ok(", ".join(shown) + (f" ... and {more} more" if more > 0 else ""))
    except Exception as error:  # noqa: BLE001
        logger.warning(f"Desktop: list_apps girra: {type(error).__name__}: {error}")
        return _fail(f"list_apps failed: {type(error).__name__}: {error}")


async def clipboard(args: dict[str, Any]) -> dict[str, Any]:
    if not _IS_WINDOWS:
        return _fail("Reading the clipboard like this works on Windows only.")
    action = str(args.get("action") or "get").strip().lower()
    try:
        if action == "get":
            text = await asyncio.to_thread(_clipboard_get)
            if not text:
                return _ok("The clipboard is empty (or holds something that is not text).")
            return _ok(f"Clipboard: {text[:6000]}")
        if action == "set":
            text = str(args.get("text") or "")
            if not text:
                return _fail("There is no text to copy.")
            got = await asyncio.to_thread(_clipboard_set, text)
            if got != text:
                return _fail("The text did not stay on the clipboard - something else owns it right now.")
            return _ok(f"Copied {len(text)} characters to the clipboard.")
        return _fail(f"There is no clipboard action {action or '(empty)'!r} (get or set).")
    except Exception as error:  # noqa: BLE001
        logger.warning(f"Desktop: clipboard girra: {type(error).__name__}: {error}")
        return _fail(f"clipboard failed: {type(error).__name__}: {error}")


# ── Dimagh ka jor ──────────────────────────────────────────────────────────

class DesktopTools:
    """Ek baat-cheet ke desktop wale tools (Windows par hi kaam karte hain)."""

    def sdk_tools(self) -> list[Any]:
        handlers: dict[str, Callable[[dict[str, Any]], Any]] = {
            "window_control": window_control,
            "open_app": open_app,
            "close_app": close_app,
            "list_apps": list_apps,
            "clipboard": clipboard,
        }
        out: list[Any] = []
        for name, description, schema in tool_specs():
            handler = handlers[name]

            async def call(args: dict[str, Any], _handler: Callable[[dict[str, Any]], Any] = handler) -> dict[str, Any]:
                return await _handler(dict(args or {}))

            out.append(tool(name, description, schema)(call))
        return out
