// Window controls for the frameless Tauri window: minimize, maximize/restore, close.
// Plain DOM (no React) so it also works in an already-built dist without a rebuild.
// Lives in public/, so Vite copies it into dist/ on every build.
(() => {
  const invoke = (channel, ...args) => {
    const api = window.electronAPI;
    if (!api || typeof api.invoke !== "function") return Promise.resolve();
    try {
      return Promise.resolve(api.invoke(channel, ...args)).catch(() => {});
    } catch {
      return Promise.resolve();
    }
  };

  const CSS = `
  #fx-win-controls{position:fixed;top:0;right:0;display:flex;z-index:2147483647;user-select:none;-webkit-app-region:no-drag;app-region:no-drag}
  #fx-win-controls button{all:unset;box-sizing:border-box;width:54px;height:36px;display:flex;align-items:center;justify-content:center;cursor:default;color:rgba(230,237,243,.62);transition:background-color .12s ease,color .12s ease}
  #fx-win-controls button:hover{background:rgba(255,255,255,.08);color:rgba(240,244,248,.95)}
  #fx-win-controls button:active{background:rgba(255,255,255,.13)}
  #fx-win-controls button:focus-visible{outline:1px solid rgba(240,244,248,.5);outline-offset:-3px}
  #fx-win-controls button.fx-close:hover{background:#e81123;color:#fff}
  #fx-win-controls button.fx-close:active{background:#c50f1f}
  #fx-win-controls svg{width:12px;height:12px;display:block;pointer-events:none}
  `;

  const ICONS = {
    minimize: '<svg viewBox="0 0 10 10" aria-hidden="true"><path d="M0 5h10" stroke="currentColor" stroke-width="1"/></svg>',
    maximize: '<svg viewBox="0 0 10 10" aria-hidden="true"><rect x="0.5" y="0.5" width="9" height="9" fill="none" stroke="currentColor" stroke-width="1"/></svg>',
    close: '<svg viewBox="0 0 10 10" aria-hidden="true"><path d="M0 0l10 10M10 0L0 10" stroke="currentColor" stroke-width="1"/></svg>',
  };

  function mount() {
    if (document.getElementById("fx-win-controls")) return;
    const style = document.createElement("style");
    style.textContent = CSS;
    document.head.appendChild(style);

    const bar = document.createElement("div");
    bar.id = "fx-win-controls";
    bar.setAttribute("role", "group");
    bar.setAttribute("aria-label", "Window controls");

    for (const [action, label] of [
      ["minimize", "Minimize"],
      ["maximize", "Maximize"],
      ["close", "Close"],
    ]) {
      const button = document.createElement("button");
      button.type = "button";
      button.title = label;
      button.setAttribute("aria-label", label);
      if (action === "close") button.className = "fx-close";
      button.innerHTML = ICONS[action];
      button.addEventListener("click", () => invoke("window-control", { action }));
      bar.appendChild(button);
    }

    document.body.appendChild(bar);
  }

  // The FONIX | <name> header comes from the compiled React bundle and its class
  // names are not stable, so it is found by its visible text and scaled up.
  // shortcut: text match, move this into the real header component if located.
  const TITLE_ZOOM = 1.25;

  function boostTitleBar() {
    for (const node of document.querySelectorAll("body *")) {
      if (node.children.length) continue;
      const text = (node.textContent || "").trim().toLowerCase();
      if (text !== "fonix" && !text.startsWith("fonix |") && !text.startsWith("fonix|")) continue;
      const rect = node.getBoundingClientRect();
      if (rect.height === 0 || rect.top > 64) continue;
      const bar = node.parentElement;
      if (!bar || bar.dataset.fxBoosted) continue;
      bar.dataset.fxBoosted = "1";
      bar.style.zoom = String(TITLE_ZOOM);
      return;
    }
  }

  // Re-apply when a screen remounts, without reacting to our own zoom change.
  function watch() {
    let queued = false;
    const observer = new MutationObserver(() => {
      if (queued) return;
      queued = true;
      requestAnimationFrame(() => {
        queued = false;
        boostTitleBar();
      });
    });
    observer.observe(document.body, { childList: true, subtree: true });
  }

  function start() {
    mount();
    boostTitleBar();
    watch();
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", start);
  } else {
    start();
  }
})();
