// Browser shim for the Electron preload bridge.
// Tauri hosts the UI; IPC goes through the Rust `ipc` command.
(() => {
  const listeners = new Map();
  let zoom = 1;
  let media = null;
  const tauriInvoke = window.__TAURI__?.core?.invoke;

  // Desktop app: no browser right-click menu.
  window.addEventListener("contextmenu", (event) => event.preventDefault());

  // The Vite UI marks draggable chrome with `app-region: drag` (Electron style).
  // Forward those presses to the native window so the frameless window moves.
  document.addEventListener("mousedown", (event) => {
    for (let node = event.target; node && node !== document.body; node = node.parentElement) {
      const style = getComputedStyle(node);
      const region = style.getPropertyValue("app-region") || style.getPropertyValue("-webkit-app-region");
      if (region === "drag") { invoke("start-dragging").catch(() => {}); break; }
      if (region === "no-drag") break;
    }
  });

  const emit = (channel, ...args) => {
    const set = listeners.get(channel);
    if (!set) return;
    for (const cb of [...set]) {
      try { cb(...args); } catch (err) { console.error("[shim]", channel, err); }
    }
  };

  const invoke = (channel, ...args) => {
    // Pure browser capabilities: answer locally.
    if (channel === "clipboard-read") {
      return navigator.clipboard ? navigator.clipboard.readText().catch(() => "") : Promise.resolve("");
    }
    if (channel === "clipboard-write") {
      const text = String(args[0] ?? "");
      if (navigator.clipboard) navigator.clipboard.writeText(text).catch(() => {});
      return Promise.resolve();
    }
    if (channel === "open-external-link") {
      const url = String(args[0] ?? "");
      // A Tauri webview blocks window.open, so the Rust host opens the link
      // with the system browser (same channel, handled in FonixAI/main.rs).
      if (url && tauriInvoke) return tauriInvoke("ipc", { channel: "open-external-link", args: [url] });
      if (url) window.open(url, "_blank", "noopener");
      return Promise.resolve(null);
    }
    if (channel === "send-notification") {
      const body = args[0] && typeof args[0] === "object" ? args[0] : { body: String(args[0] ?? "") };
      if ("Notification" in window) {
        if (Notification.permission === "granted") new Notification(body.title || "Fonix", { body: body.body || "" });
        else if (Notification.permission !== "denied") Notification.requestPermission();
      }
      return Promise.resolve({ ok: true });
    }
    if (channel === "media:play") {
      const first = args[0];
      const url = typeof first === "string" ? first : first?.url ?? first?.src ?? "";
      if (!media) media = new Audio();
      if (url) media.src = url;
      media.play().catch(() => {});
      return Promise.resolve({ ok: true });
    }
    if (channel === "media:control") {
      const first = args[0];
      const action = typeof first === "string" ? first : first?.action ?? "";
      if (!media) media = new Audio();
      if (action === "pause") media.pause();
      else if (action === "play") media.play().catch(() => {});
      else if (action === "stop") { media.pause(); media.currentTime = 0; }
      return Promise.resolve({ ok: true });
    }

    if (tauriInvoke) return tauriInvoke("ipc", { channel, args });

    return fetch("/ipc", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ channel, args }),
    })
      .then((r) => r.json())
      .then((res) => {
        if (res && res.__ipc_error) throw new Error(res.__ipc_error);
        return res;
      });
  };

  const on = (channel, callback) => {
    if (typeof channel !== "string" || typeof callback !== "function") return () => {};
    if (!listeners.has(channel)) listeners.set(channel, new Set());
    listeners.get(channel).add(callback);
    return () => listeners.get(channel)?.delete(callback);
  };

  window.electronAPI = {
    invoke,
    send: (channel, ...args) => { invoke(channel, ...args).catch(() => {}); },
    on,
    onUpdateStatus: (cb) => on("update-status", cb),
    onUpdateLog: (cb) => on("update-log", cb),
    installUpdate: () => invoke("install-update"),
    checkForUpdates: () => invoke("check-for-updates"),
    setZoomFactor: (factor) => { zoom = Number(factor) || 1; document.documentElement.style.zoom = String(zoom); },
    getZoomFactor: () => zoom,
    launch: { quiet: false },
  };
})();
