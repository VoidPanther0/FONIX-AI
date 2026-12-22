// Browser shim for the Electron preload bridge.
// Tauri hosts the UI; IPC goes through the Rust `ipc` command.
(() => {
  // ── SECURITY: renderer -> host allowlist (ported from the Electron preload) ──
  // Only channels the host actually handles may cross. Unknown channels get the
  // same clean error Electron's "No handler registered" produced, so old
  // call-sites' catch paths keep working.
  // @generated-ipc-allowlist:start
  const INVOKE_CHANNELS = new Set([
    'access-check',
    'access-get-envelope',
    'auth-delete',
    'auth-get-profile',
    'auth-get-stored',
    'auth-logout-device',
    'auth-save',
    'auth-start-callback-server',
    'auth-stop-callback-server',
    'awareness:configure',
    'awareness:log',
    'awareness:screenshot',
    'awareness:snapshot',
    'check-for-updates',
    'clear-history',
    'clipboard-read',
    'clipboard-write',
    'close-info-panel',
    'close-window',
    'computer:configure',
    'computer:result',
    'computer:run',
    'computer:status',
    'computer:stop',
    'desktop-get-active-window',
    'desktop-get-screen-size',
    'desktop-list-windows',
    'desktop-mouse-click',
    'desktop-mouse-drag',
    'desktop-mouse-move',
    'desktop-mouse-toggle',
    'desktop-open-application',
    'desktop-screenshot',
    'desktop-scroll',
    'download-update',
    'facelock:change-pin',
    'facelock:disable',
    'facelock:enroll',
    'facelock:lock-now',
    'facelock:status',
    'facelock:verify-face',
    'facelock:verify-pin',
    'fetch-dashboard-data',
    'file-memory:agent',
    'file-memory:card',
    'file-memory:delete',
    'file-memory:grep',
    'file-memory:list',
    'file-memory:open-folder',
    'file-memory:read',
    'file-memory:save',
    'file-memory:status',
    'file-memory:tool',
    'found-us:config',
    'found-us:save',
    'gesture:get-state',
    'gesture:hud',
    'gesture:hud-init',
    'gesture:set-prefs',
    'gesture:start',
    'gesture:stop',
    'get-app-version',
    'get-auto-update-enabled',
    'get-custom-models',
    'get-detailed-system-info',
    'get-documents-path',
    'get-gemini-token',
    'get-gemini-token-backup',
    'get-groq-token',
    'get-grok-token',
    'get-info-panel-data',
    'get-notes-path',
    'get-nvidia-token',
    'get-openai-token',
    'get-openrouter-models',
    'get-openrouter-token',
    'get-prefer-direct-gemini',
    'get-processes',
    'get-stonic-data-path',
    'get-stored-user',
    'get-sub-agent-config',
    'get-voice-assistant-mode',
    'get-voice-provider',
    'get-wake-word-enabled',
    'http-fetch',
    'initialize-vault',
    'install-update',
    'keyboard-press',
    'keyboard-type',
    'kill-process',
    'license-passed',
    'license-activate',
    'license-status',
    'neon:ai-chat',
    'neon:ai-models',
    'neon:auth-config',
    'neon:auth-session',
    'neon:auth-verify',
    'neon:function-call',
    'neon:status',
    'remote-control-start',
    'remote-control-status',
    'remote-control-stop',
    'load-chats',
    'load-contacts',
    'load-dashboard-settings',
    'load-history',
    'load-history-settings',
    'load-imported-folders',
    'load-memories',
    'load-notes',
    'load-tasks',
    'load-user-profile',
    'mcp-add',
    'mcp-list',
    'mcp-remove',
    'mcp-test',
    'media:control',
    'media:play',
    'memory:append-turns',
    'memory:backup',
    'memory:character-event',
    'memory:character-events',
    'memory:context',
    'memory:detail',
    'memory:due',
    'memory:export',
    'memory:follow-up',
    'memory:forget',
    'memory:forget-query',
    'memory:intention-add',
    'memory:intention-resolve',
    'memory:intentions',
    'memory:list',
    'memory:llm-ready',
    'memory:llm-reply',
    'memory:pin',
    'memory:recall',
    'memory:recall-finish',
    'memory:recall-pack',
    'memory:recall-usage',
    'memory:remember',
    'memory:session-ended',
    'memory:session-turns',
    'memory:sessions',
    'memory:set-busy',
    'memory:set-digest',
    'memory:set-paused',
    'memory:status',
    'memory:update',
    'minimize-window',
    'onboarding:machine-scan',
    'onboarding:step',
    'open-external-link',
    'open-info-panel',
    'open-neural-browser',
    'open-vault-folder',
    'payment-claim-status',
    'payment-claim-submit',
    'pick-and-read-files',
    'pick-folder',
    'plan-menu',
    'play-youtube-video',
    'polar-checkout',
    'presence:command',
    'presence:frame',
    'presence:get-state',
    'presence:go-desktop',
    'presence:hit',
    'presence:host-ready',
    'presence:open-main',
    'presence:overlay-ready',
    'presence:set-prefs',
    'presence:snapshot',
    'presence:wallpaper-ready',
    'ptt:get-state',
    'ptt:recording',
    'ptt:set-prefs',
    'read-bootstrap-files',
    'read-file-content',
    'register-vertex-token',
    'report-character',
    'routines:add',
    'routines:get-quiet-hours',
    'routines:list',
    'routines:remove',
    'routines:run-now',
    'routines:set-quiet-hours',
    'routines:update',
    'save-auto-update-enabled',
    'save-chats',
    'save-contacts',
    'save-custom-models',
    'save-dashboard-settings',
    'save-gemini-token',
    'save-gemini-token-backup',
    'save-groq-token',
    'save-grok-token',
    'save-history',
    'save-history-settings',
    'save-image',
    'save-imported-folders',
    'save-lead',
    'save-memories',
    'save-notes',
    'save-nvidia-token',
    'save-openai-token',
    'save-openrouter-token',
    'save-prefer-direct-gemini',
    'save-sub-agent-config',
    'save-tasks',
    'save-user-profile',
    'save-voice-assistant-mode',
    'save-voice-provider',
    'search-files-content',
    'send-notification',
    'set-wake-word-enabled',
    'set-wake-word-name',
    'skills-delete',
    'skills-get-all',
    'skills-load-content',
    'skills-open-folder',
    'skills-save',
    'skills-toggle',
    'startup:get-launch',
    'startup:get-state',
    'startup:set-enabled',
    'startup:used',
    'subagents:cancel',
    'subagents:create',
    'subagents:delete',
    'subagents:list',
    'subagents:result',
    'subagents:run',
    'subagents:update',
    'stonic-cloud-device-key-clear',
    'stonic-cloud-device-key-get',
    'stonic-cloud-device-key-save',
    'stonic-cloud-supabase-config',
    'stonic-cloud-token',
    'subscription-portal',
    'support-contact',
    'system-cancel-command',
    'system-exec-command',
    'system-fs-op',
    'system-open',
    'tutorial-video:info',
    'tutorial-video:open-external',
    'visual-hub-capture',
    'visual-hub-capture-page',
    'visual-memory:face-enroll',
    'visual-memory:face-forget',
    'visual-memory:face-identify',
    'visual-memory:face-photo',
    'visual-memory:face-rename',
    'visual-memory:face-status',
    'visual-memory:forget',
    'visual-memory:open',
    'visual-memory:photos',
    'visual-memory:save',
    'visual-memory:status',
    'visual-memory:thumb',
    'visual-memory:update',
    'voice-beta:check-provider',
    'voice-beta:forget-session',
    'voice-beta:get-config',
    'voice-beta:hangup',
    'voice-beta:leave',
    'voice-beta:reminders',
    'voice-beta:save-config',
    'voice-beta:soul-stop',
    'voice-beta:soul-think',
    'voice-beta:stage-files',
    'voice-beta:start',
    'voice-beta:status',
    'voice-beta:visual-run',
    'voice-beta:visual-stop',
    'voice-beta:visual-warm',
    'voice-beta:web-search',
    'voice-beta:work-close',
    'voice-beta:work-idle',
    'voice-beta:work-status',
    'voice-beta:work-stop',
    'voice-beta:work-task',
    'voice-beta:work-warm',
    'voice-beta:world-run',
    'voice-beta:world-stop',
    'weather:get',
    'web-search',
    'window-control',
    'world-feed:get',
    'world-feed:open',
    'write-bootstrap-file',
  ]);
  // @generated-ipc-allowlist:end

  // Channels the shim answers itself (browser capabilities, window drag).
  // They never reach the host but must not trip the allowlist.
  const LOCAL_CHANNELS = new Set(['start-dragging']);

  // Optional IPC tracing (STONIC_IPC_TRACE). The Electron preload pushed JSONL
  // records to the main process; the shim has no such sink, so it writes the
  // same record shape to the console instead.
  const IPC_TRACE = (() => {
    try {
      if (window.__STONIC_IPC_TRACE__ === true) return true;
      return typeof process !== 'undefined' && process.env?.STONIC_IPC_TRACE === '1';
    } catch { return false; }
  })();
  const trace = (phase, channel) => {
    if (!IPC_TRACE) return;
    try {
      console.debug(JSON.stringify({ at: new Date().toISOString(), phase, channel: String(channel) }));
    } catch { /* tracing must never break the app */ }
  };

  const isAllowed = (channel) => typeof channel === 'string' && (INVOKE_CHANNELS.has(channel) || LOCAL_CHANNELS.has(channel));
  const blocked = (kind, channel) => {
    const err = new Error(`No handler registered for '${String(channel)}' (blocked by preload allowlist, ${kind})`);
    console.warn('[Fonix][ipc]', err.message);
    return err;
  };

  const listeners = new Map();
    let media = null;
  // Last page zoom the UI asked for (Electron's webContents zoom). The real
  // zoom is applied by the host; this is only what getZoomFactor reports.
  let zoom = 1;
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

  // Forward host-emitted events (auth callback etc.) to electronAPI listeners.
  const tauriListen = window.__TAURI__?.event?.listen;
  if (tauriListen) {
    for (const channel of [
      "auth-callback-received",
      "stonic-cloud-token-refreshed",
      "stonic-access-refreshed",
      "stonic-license-changed",
      "startup:launch",
      "awareness:event",
      "subagent:event",
      "voice-beta:state",
      "voice-beta:work",
      "voice-beta:visual",
      "voice-beta:world",
      "voice-beta:soul",
      "ptt:event",
      "ptt:state",
      "wake-word-status",
      "wake-word-detected",
      "update-status",
      "update-log",
    ]) {
      tauriListen(channel, (event) => emit(channel, event?.payload)).catch(() => {});
    }
  }

  const invoke = (channel, ...args) => {
    if (!isAllowed(channel)) {
      trace("blocked", channel);
      return Promise.reject(blocked("invoke", channel));
    }
    trace("call", channel);
    const done = (promise) =>
      promise.then(
        (result) => { trace("ok", channel); return result; },
        (error) => { trace("error", channel); throw error; }
      );

    // Pure browser capabilities: answer locally.
    if (channel === "clipboard-read") {
      return done(navigator.clipboard ? navigator.clipboard.readText().catch(() => "") : Promise.resolve(""));
    }
    if (channel === "clipboard-write") {
      const text = String(args[0] ?? "");
      if (navigator.clipboard) navigator.clipboard.writeText(text).catch(() => {});
      return done(Promise.resolve());
    }
    if (channel === "open-external-link") {
      const url = String(args[0] ?? "");
      // A Tauri webview blocks window.open, so the Rust host opens the link
      // with the system browser (same channel, handled in FonixAI/main.rs).
      if (url && tauriInvoke) return done(tauriInvoke("ipc", { channel: "open-external-link", args: [url] }));
      if (url) window.open(url, "_blank", "noopener");
      return done(Promise.resolve(null));
    }
    if (channel === "send-notification") {
      const body = args[0] && typeof args[0] === "object" ? args[0] : { body: String(args[0] ?? "") };
      if ("Notification" in window) {
        if (Notification.permission === "granted") new Notification(body.title || "Fonix", { body: body.body || "" });
        else if (Notification.permission !== "denied") Notification.requestPermission();
      }
      return done(Promise.resolve({ ok: true }));
    }
    if (channel === "media:play") {
      const first = args[0];
      const url = typeof first === "string" ? first : first?.url ?? first?.src ?? "";
      if (!media) media = new Audio();
      if (url) media.src = url;
      media.play().catch(() => {});
      return done(Promise.resolve({ ok: true }));
    }
    if (channel === "media:control") {
      const first = args[0];
      const action = typeof first === "string" ? first : first?.action ?? "";
      if (!media) media = new Audio();
      if (action === "pause") media.pause();
      else if (action === "play") media.play().catch(() => {});
      else if (action === "stop") { media.pause(); media.currentTime = 0; }
      return done(Promise.resolve({ ok: true }));
    }

    if (tauriInvoke) return done(tauriInvoke("ipc", { channel, args }));

    return done(fetch("/ipc", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ channel, args }),
    })
      .then((r) => r.json())
      .then((res) => {
        if (res && res.__ipc_error) throw new Error(res.__ipc_error);
        return res;
      }));
  };

  // Start-with-Windows quiet launch. Electron read process.argv synchronously;
  // the Tauri host owns argv, so start false and refresh from the host once.
  const launch = { quiet: false };
  try { if (window.__STONIC_QUIET_LAUNCH__ === true) launch.quiet = true; } catch { /* ignore */ }
  invoke("startup:get-launch")
    .then((res) => { if (res && res.quiet) launch.quiet = true; })
    .catch(() => {});

  const on = (channel, callback) => {
    if (typeof channel !== "string" || typeof callback !== "function") return () => {};
    if (!listeners.has(channel)) listeners.set(channel, new Set());
    listeners.get(channel).add(callback);
    return () => listeners.get(channel)?.delete(callback);
  };

  window.electronAPI = {
    invoke,
    send: (channel, ...args) => {
      if (!isAllowed(channel)) { trace("blocked", channel); blocked("send", channel); return; }
      invoke(channel, ...args).catch(() => {});
    },
    on,
    onUpdateStatus: (cb) => on("update-status", cb),
    onUpdateLog: (cb) => on("update-log", cb),
    installUpdate: () => invoke("install-update"),
    checkForUpdates: () => invoke("check-for-updates"),
    // Page zoom (Electron webContents.setZoomFactor): the UI fits itself to the
    // screen. The host applies it to the webview so the layout reflows, unlike
    // CSS zoom which just scales the rendered page.
    setZoomFactor: (factor) => {
      const value = Number(factor);
      if (!Number.isFinite(value) || value <= 0) return;
      zoom = value;
      if (tauriInvoke) tauriInvoke("ipc", { channel: "window:set-zoom", args: [value] }).catch(() => {});
    },
    getZoomFactor: () => zoom,
    launch,
  };
})();
