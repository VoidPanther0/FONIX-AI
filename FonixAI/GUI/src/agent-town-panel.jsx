// Agent Town — pixel-art office for Fonix subagents.
// Renders the user's real subagent profiles/runs (main process `subagents:*` IPC)
// with the zero-dependency `agent-town` canvas library.
import { AgentTown } from "agent-town";
import { a as React } from "./bundle/icons-DBEHCk3H.js";
import "./agent-town-panel.css";

const { useState, useEffect, useRef, useMemo, useCallback } = React;

const ROLE_STATUS = {
  planner: "thinking",
  researcher: "reading",
  coder: "typing",
  reviewer: "reading",
  writer: "typing",
  analyst: "thinking",
};

const PROVIDER_LABEL = {
  gemini: "Gemini",
  openrouter: "OpenRouter",
  openai: "OpenAI",
  groq: "Groq",
  grok: "xAI",
  nvidia: "NVIDIA",
};

const EMPTY = { profiles: [], runs: [], keys: {} };

function api() {
  return typeof window !== "undefined" ? window.electronAPI : null;
}

async function invoke(channel, ...args) {
  const bridge = api();
  if (!bridge || typeof bridge.invoke !== "function") {
    throw new Error("Desktop bridge unavailable");
  }
  return bridge.invoke(channel, ...args);
}

function statusFor(profile, run, keys) {
  if (run) {
    if (run.status === "failed") return "error";
    if (run.status === "completed") return "success";
    if (run.status === "cancelled") return "waiting";
    return ROLE_STATUS[profile.role?.toLowerCase()] || "typing";
  }
  if (!keys[profile.provider]) return "waiting";
  return "idle";
}

function messageFor(profile, run, keys) {
  if (run) {
    if (run.status === "running") return run.task;
    if (run.status === "completed") return "Done";
    if (run.status === "failed") return "Failed";
    if (run.status === "cancelled") return "Cancelled";
  }
  return profile.role;
}

/** Turn a raw provider error into one short, readable line. */
function friendlyError(raw) {
  const text = String(raw || "").trim();
  if (!text) return "Task failed";
  const missing = text.match(/missing_key:(\w+)/);
  if (missing) return "Missing API key for " + (PROVIDER_LABEL[missing[1]] || missing[1]);
  const http = text.match(/(\w+)_http_(\d{3})/);
  if (http) {
    const provider = PROVIDER_LABEL[http[1]] || http[1];
    const status = http[2];
    if (status === "429") return provider + " rate limit / quota reached (429). Try again later.";
    if (status === "401" || status === "403") return provider + " rejected the API key (" + status + ").";
    if (status === "404") return provider + " model not found (404) — check the model name.";
    return provider + " request failed (" + status + ").";
  }
  if (/timed out/i.test(text)) return "Request timed out. Try a shorter task.";
  return text.length > 180 ? text.slice(0, 177) + "…" : text;
}

function money(n) {
  const v = Number(n) || 0;
  if (v <= 0) return "$0.00";
  return "$" + v.toFixed(v < 0.01 ? 4 : 2);
}

const RefreshIcon = (props) => (
  <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" aria-hidden={true} {...props}>
    <path d="M20 11a8 8 0 1 0-2.3 5.7" />
    <path d="M20 4v7h-7" />
  </svg>
);

export default function AgentTownPanel({ compact = false, tabs = null }) {
  const [data, setData] = useState(EMPTY);
  const [selected, setSelected] = useState(null);
  const [task, setTask] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [ready, setReady] = useState(false);
  const [notice, setNotice] = useState("");
  const [zoom, setZoom] = useState(1);
  const [seats, setSeats] = useState(0);

  const townRef = useRef(null);
  const hostRef = useRef(null);
  const dataRef = useRef(EMPTY);

  dataRef.current = data;

  const loadAgents = useCallback(() => {
    invoke("subagents:list")
      .then((res) => {
        if (res && res.ok === false) throw new Error(res.error || "list failed");
        const value = res && res.ok ? res.result : res;
        if (value && Array.isArray(value.profiles)) setData(value);
        setError("");
      })
      .catch((err) => setError(String((err && err.message) || err)));
  }, []);

  // ── IPC: load + live events ────────────────────────────────────────────────
  useEffect(() => {
    let alive = true;
    const bridge = api();

    loadAgents();

    const off = bridge && typeof bridge.on === "function"
      ? bridge.on("subagent:event", (event) => {
          if (!alive || !event || !event.type) return;
          setData((prev) => {
            const profiles = prev.profiles || [];
            const runs = (prev.runs || []).slice();
            const run = event.run;
            if (run) {
              const at = runs.findIndex((r) => r.id === run.id);
              const finished = run.status && run.status !== "running";
              if (at >= 0) {
                if (finished) runs.splice(at, 1);
                else runs[at] = run;
              } else if (!finished) {
                runs.unshift(run);
              }
            }
            let nextProfiles = profiles;
            if (event.type === "subagent:profile" && event.profile) {
              nextProfiles = profiles.map((p) => (p.id === event.profile.id ? { ...p, ...event.profile } : p));
            } else if (event.type === "subagent:removed" && event.agentId) {
              nextProfiles = profiles.filter((p) => p.id !== event.agentId);
            }
            return { ...prev, profiles: nextProfiles, runs };
          });
          if (event.type === "subagent:completed") {
            setNotice("Task completed");
            setError("");
          } else if (event.type === "subagent:failed") {
            setError(friendlyError(event.run && event.run.error));
            setNotice("");
          } else if (event.type === "subagent:started") {
            setError("");
            setNotice("");
          }
          if (event.type === "subagent:completed" || event.type === "subagent:failed") {
            invoke("subagents:list").then((res) => {
              const value = res && res.ok ? res.result : res;
              if (alive && value && Array.isArray(value.profiles)) setData(value);
            }).catch(() => {});
          }
        })
      : null;

    return () => {
      alive = false;
      if (typeof off === "function") off();
    };
  }, [loadAgents]);

  // ── Town lifecycle ────────────────────────────────────────────────────────
  useEffect(() => {
    const host = hostRef.current;
    if (!host) return undefined;
    let town;
    try {
      town = new AgentTown({
        container: host,
        environment: "office",
        officeSize: compact ? "medium" : "large",
        theme: "hybrid",
        autoSize: false,
        onAgentClick: (id) => setSelected(id),
      });
      townRef.current = town;
      try {
        setSeats(Array.isArray(town.world?.zones) ? town.world.zones.length : 0);
      } catch {
        setSeats(0);
      }
      setReady(true);
    } catch (err) {
      setError(String((err && err.message) || err));
      return undefined;
    }

    // The zoom buttons scale the stage with CSS, so map clicks back through
    // the canvas' real on-screen size before asking the renderer who was hit.
    const onClickCapture = (ev) => {
      const canvas = host.querySelector("canvas");
      if (!canvas) return;
      const rect = canvas.getBoundingClientRect();
      if (!rect.width || !rect.height) return;
      const x = (ev.clientX - rect.left) * (canvas.width / rect.width);
      const y = (ev.clientY - rect.top) * (canvas.height / rect.height);
      try {
        const hit = town.renderer.getAgentAt(x, y, town.getAgents());
        if (hit) {
          ev.stopPropagation();
          setSelected(hit.id);
        }
      } catch {}
    };
    host.addEventListener("click", onClickCapture, true);

    return () => {
      host.removeEventListener("click", onClickCapture, true);
      townRef.current = null;
      setReady(false);
      try {
        town.destroy();
      } catch {}
    };
  }, [compact]);

  // Sync profiles/runs into the town.
  useEffect(() => {
    const town = townRef.current;
    if (!town || !ready) return;
    const profiles = data.profiles || [];
    const runs = data.runs || [];
    const keys = data.keys || {};
    const known = new Set((town.getAgents() || []).map((a) => a.id));

    for (const profile of profiles) {
      const run = runs.find((r) => r.agentId === profile.id && r.status === "running");
      const status = statusFor(profile, run, keys);
      const message = messageFor(profile, run, keys);
      if (!known.has(profile.id)) {
        town.addAgent({ id: profile.id, name: profile.name, role: profile.role, status, message });
      } else {
        town.updateAgent(profile.id, { status, message });
      }
    }
    for (const id of known) {
      if (!profiles.some((p) => p.id === id)) town.removeAgent(id);
    }
  }, [data, ready]);

  const profiles = data.profiles || [];
  const runs = data.runs || [];
  const keys = data.keys || {};

  const selectedProfile = useMemo(
    () => profiles.find((p) => p.id === selected) || null,
    [profiles, selected],
  );

  const activeRun = useMemo(
    () => (selectedProfile ? runs.find((r) => r.agentId === selectedProfile.id && r.status === "running") : null),
    [runs, selectedProfile],
  );

  const totals = useMemo(() => {
    let tokens = 0;
    let cost = 0;
    let completed = 0;
    let failed = 0;
    for (const p of profiles) {
      const s = p.stats || {};
      tokens += Number(s.tokens) || 0;
      cost += Number(s.costUsd) || 0;
      completed += Number(s.completed) || 0;
      failed += Number(s.failed) || 0;
    }
    return { tokens, cost, completed, failed };
  }, [profiles]);

  const runningCount = runs.filter((r) => r.status === "running").length;

  const runTask = useCallback(async () => {
    const text = task.trim();
    if (!selectedProfile) {
      setError("Pick an agent first");
      return;
    }
    if (!text) {
      setError("Type a task for the agent");
      return;
    }
    if (!keys[selectedProfile.provider]) {
      setError("Add a " + (PROVIDER_LABEL[selectedProfile.provider] || selectedProfile.provider) + " API key in Settings first");
      return;
    }
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const res = await invoke("subagents:run", { agentId: selectedProfile.id, task: text });
      if (!res || res.ok === false) {
        setError(friendlyError((res && res.error) || "run failed"));
      } else {
        setTask("");
        setNotice(selectedProfile.name + " started");
      }
    } catch (err) {
      setError(friendlyError((err && err.message) || err));
    } finally {
      setBusy(false);
    }
  }, [selectedProfile, task, keys]);

  const cancelRun = useCallback(async () => {
    if (!activeRun) return;
    try {
      await invoke("subagents:cancel", activeRun.id);
      setNotice("Cancelling…");
    } catch (err) {
      setError(String((err && err.message) || err));
    }
  }, [activeRun]);

  const status = error ? "error" : runningCount ? "working" : ready ? "ready" : "boot";
  const statusLabel = { error: "Error", working: "Working", ready: "Ready", boot: "Starting" }[status];
  const model = selectedProfile?.model || (profiles[0] && profiles[0].model) || "";

  return (
    <div className="agt-root">
      <div className="agt-head">
        <div className="agt-title">
          <span className="agt-dot" data-state={status} />
          <span className="agt-title-name">Agent Town</span>
          <span className="agt-title-status" data-state={status}>{statusLabel}</span>
        </div>
        {tabs}
        <div className="agt-tools">
          <button type="button" className="agt-icon" title="Refresh agents" onClick={() => loadAgents()}>
            <RefreshIcon />
          </button>
          <div className="agt-zoom">
            <button
              type="button"
              className="agt-icon"
              title="Zoom out"
              onClick={() => setZoom((z) => Math.max(0.6, +(z - 0.15).toFixed(2)))}
            >
              −
            </button>
            <button type="button" className="agt-zoom-value" title="Reset zoom" onClick={() => setZoom(1)}>
              {Math.round(zoom * 100)}%
            </button>
            <button
              type="button"
              className="agt-icon"
              title="Zoom in"
              onClick={() => setZoom((z) => Math.min(1.8, +(z + 0.15).toFixed(2)))}
            >
              +
            </button>
          </div>
        </div>
      </div>

      <div className="agt-body">
        <div className="agt-stage-wrap">
          <div
            className="agt-stage"
            ref={hostRef}
            style={{ transform: `scale(${zoom})`, transformOrigin: "center center" }}
          />
          {!profiles.length && (
            <div className="agt-stage-empty">
              <span className="agt-empty-title">The office is quiet</span>
              <span className="agt-stage-empty-sub">Add an agent in Settings → Agents to see it work</span>
            </div>
          )}
        </div>
        <div className="agt-frame" aria-hidden="true">
          <i />
          <i />
          <i />
          <i />
        </div>
      </div>

      {selectedProfile && (
        <div className="agt-task">
          <div className="agt-task-head">
            <span className="agt-task-name">{selectedProfile.name}</span>
            <span className="agt-task-model">
              {PROVIDER_LABEL[selectedProfile.provider] || selectedProfile.provider} · {selectedProfile.model}
            </span>
          </div>
          {!keys[selectedProfile.provider] && (
            <div className="agt-keyhint">
              {PROVIDER_LABEL[selectedProfile.provider] || selectedProfile.provider} key missing — add it in Settings to run {selectedProfile.name}.
            </div>
          )}
          {activeRun ? (
            <div className="agt-running">
              <div className="agt-running-task">{activeRun.task}</div>
              <button type="button" className="agt-btn agt-btn-stop" onClick={cancelRun}>Stop</button>
            </div>
          ) : (
            <div className="agt-task-row">
              <input
                className="agt-input"
                value={task}
                onChange={(e) => setTask(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !e.shiftKey) {
                    e.preventDefault();
                    runTask();
                  }
                }}
                placeholder={"Give " + selectedProfile.name + " a task…"}
                maxLength={12000}
                disabled={busy}
              />
              <button type="button" className="agt-btn" onClick={runTask} disabled={busy || !task.trim() || !keys[selectedProfile.provider]}>
                {busy ? "…" : "Run"}
              </button>
            </div>
          )}
        </div>
      )}

      {(error || notice) && (
        <div className={"agt-msg" + (error ? " is-error" : "")}>{error || notice}</div>
      )}

      <div className="agt-bar">
        <span className="agt-bar-item agt-bar-model"><i>model</i>{model || "No model yet"}</span>
        <span className="agt-bar-item"><i>ctx</i>{totals.tokens.toLocaleString()}</span>
        <span className="agt-bar-item"><i>seat</i>{seats || profiles.length}</span>
        <span className="agt-bar-item"><i>busy</i>{runningCount}/{profiles.length}</span>
        <span className="agt-bar-item"><i>cost</i>{money(totals.cost)}</span>
        <span className="agt-bar-item"><i>done</i>{totals.completed}/{totals.completed + totals.failed}</span>
      </div>
    </div>
  );
}
