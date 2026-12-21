// Routines: things Fonix does on a schedule, or when you have been quiet.
//
// A routine is "when" + "what":
//   say     a fixed reminder, spoken
//   prompt  an instruction the assistant carries out with its tools
//   task    a background task that writes a report
//
// The scheduler lives in the main process (Fonix/services/routines.js); this
// panel only reads and writes it through routines:* IPC.
import { a as React } from "./bundle/icons-DBEHCk3H.js";
import "./routines-panel.css";

const { useState, useEffect, useCallback } = React;

const KINDS = [
  { id: "say", label: "Say a reminder" },
  { id: "prompt", label: "Do an instruction" },
  { id: "task", label: "Start a task" },
];

const DAY_LABELS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

// Small clock icon for the Settings tab (same 24px grid as the HUD icons).
export const RoutinesIcon = ({ size, ...props }) => (
  <svg
    viewBox="0 0 24 24"
    width={size}
    height={size}
    fill="none"
    stroke="currentColor"
    strokeWidth={2}
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden={true}
    {...props}
  >
    <circle cx="12" cy="12" r="8.5" />
    <path d="M12 7.5V12l3 2" />
    <path d="M12 3.5v1.2M20.5 12h-1.2M12 20.5v-1.2M3.5 12h1.2" />
  </svg>
);


function bridge() {
  return typeof window !== "undefined" ? window.electronAPI : null;
}

async function invoke(channel, ...args) {
  const api = bridge();
  if (!api || typeof api.invoke !== "function") throw new Error("Desktop bridge unavailable");
  return api.invoke(channel, ...args);
}

function unwrap(res) {
  if (res && res.ok === false) throw new Error(res.error || "request failed");
  return res && Object.prototype.hasOwnProperty.call(res, "ok") ? res.result : res;
}

function pad(n) {
  return String(n).padStart(2, "0");
}

function ruleText(rule) {
  if (!rule || typeof rule !== "object") return "";
  if (rule.type === "once") {
    const d = new Date(Number(rule.at_ts));
    return Number.isNaN(d.getTime()) ? "once" : `once on ${d.toLocaleString()}`;
  }
  if (rule.type === "weekly") {
    const days = Array.isArray(rule.days) && rule.days.length === 7 ? "every day" : `days ${(rule.days || []).join(",")}`;
    return `${days} at ${rule.time}`;
  }
  if (rule.type === "monthly") return `day ${rule.day} of every month at ${rule.time}`;
  if (rule.type === "interval") return `every ${rule.minutes} min (${rule.start}-${rule.end})`;
  return String(rule.type || "");
}

function triggerText(routine) {
  const t = routine && routine.trigger;
  if (!t) return "";
  if (t.type === "startup") return "when Fonix starts";
  if (t.type === "idle") return `after ${t.minutes} min quiet (max every ${t.cooldown} min)`;
  return ruleText(t.rule);
}

export default function RoutinesPanel({ playClick }) {
  const [routines, setRoutines] = useState([]);
  const [quiet, setQuiet] = useState("");
  const [quietDraft, setQuietDraft] = useState("");
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");

  const [kind, setKind] = useState("say");
  const [text, setText] = useState("");
  const [when, setWhen] = useState("daily");
  const [time, setTime] = useState("09:00");
  const [days, setDays] = useState([]);
  const [onceAt, setOnceAt] = useState("");
  const [idleMinutes, setIdleMinutes] = useState(15);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    try {
      const list = unwrap(await invoke("routines:list"));
      setRoutines(Array.isArray(list) ? list : []);
      const q = unwrap(await invoke("routines:get-quiet-hours"));
      setQuiet(typeof q === "string" ? q : "");
      setQuietDraft(typeof q === "string" ? q : "");
      setError("");
    } catch (err) {
      setError(String((err && err.message) || err));
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  useEffect(() => {
    const api = bridge();
    if (!api || typeof api.on !== "function") return undefined;
    const off = api.on("routines:event", () => {
      load();
    });
    return typeof off === "function" ? off : undefined;
  }, [load]);

  const saveQuiet = async (value) => {
    setError("");
    try {
      const saved = unwrap(await invoke("routines:set-quiet-hours", value));
      setQuiet(typeof saved === "string" ? saved : value);
      setQuietDraft(typeof saved === "string" ? saved : value);
      setNotice(value ? "Quiet hours saved" : "Quiet hours off");
      playClick?.();
    } catch (err) {
      setError(String((err && err.message) || err));
    }
  };

  const toggleDay = (day) => {
    setDays((prev) => (prev.includes(day) ? prev.filter((d) => d !== day) : [...prev, day].sort()));
  };

  const buildTrigger = () => {
    if (when === "startup") return { type: "startup" };
    if (when === "idle") return { type: "idle", minutes: Math.max(1, Number(idleMinutes) || 15), cooldown: 20 };
    if (when === "once") {
      const ts = Date.parse(onceAt);
      if (Number.isNaN(ts)) throw new Error("Pick a date and time for a one-off routine");
      return { type: "time", rule: { type: "once", at_ts: ts } };
    }
    const hhmm = /^\d{1,2}:\d{2}$/.test(time) ? time : "09:00";
    return {
      type: "time",
      rule: { type: "weekly", time: hhmm, days: days.length ? days : [1, 2, 3, 4, 5, 6, 7] },
    };
  };

  const addRoutine = async () => {
    const body = text.trim();
    if (!body) {
      setError("Write what the routine should say or do");
      return;
    }
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const trigger = buildTrigger();
      unwrap(
        await invoke("routines:add", {
          name: body.slice(0, 60),
          kind,
          text: body,
          trigger,
          deliver: "voice",
          quiet: trigger.type === "idle",
        }),
      );
      setText("");
      setNotice("Routine added");
      playClick?.();
      await load();
    } catch (err) {
      setError(String((err && err.message) || err));
    } finally {
      setBusy(false);
    }
  };

  const setEnabled = async (routine, enabled) => {
    try {
      unwrap(await invoke("routines:update", routine.id, { enabled }));
      await load();
    } catch (err) {
      setError(String((err && err.message) || err));
    }
  };

  const runNow = async (routine) => {
    setError("");
    try {
      const result = unwrap(await invoke("routines:run-now", routine.id));
      setNotice(`Ran "${routine.name}": ${typeof result === "string" ? result : "done"}`);
      await load();
    } catch (err) {
      setError(String((err && err.message) || err));
    }
  };

  const removeRoutine = async (routine) => {
    if (typeof window !== "undefined" && window.confirm && !window.confirm(`Delete "${routine.name}"?`)) return;
    try {
      await invoke("routines:remove", routine.id);
      setNotice(`Removed "${routine.name}"`);
      await load();
    } catch (err) {
      setError(String((err && err.message) || err));
    }
  };

  return (
    <div className="rtp-root">
      <div className="rtp-head">
        <div className="rtp-title">
          <span className="rtp-dot" />
          ROUTINES
          <span className="rtp-count">{routines.length}</span>
        </div>
        <div className="rtp-state">SCHEDULE</div>
      </div>

      <p className="rtp-lead">
        Things Fonix does unasked: a reminder at a time, an instruction at start-up,
        a task after a quiet spell. Late routines wait, then are skipped honestly.
      </p>

      <div className="rtp-card">
        <div className="rtp-card-title">Quiet hours</div>
        <div className="rtp-card-sub">
          Nothing unprompted speaks inside this window. A reminder you set for an exact
          time still rings.
        </div>
        <div className="rtp-row">
          <input
            className="rtp-input"
            value={quietDraft}
            onChange={(e) => setQuietDraft(e.target.value)}
            placeholder="23:00-07:00 (empty = off)"
            spellCheck={false}
          />
          <button type="button" className="rtp-btn" onClick={() => saveQuiet(quietDraft.trim())}>
            Save
          </button>
          {quiet ? (
            <button type="button" className="rtp-btn rtp-btn-ghost" onClick={() => saveQuiet("")}>
              Off
            </button>
          ) : null}
        </div>
      </div>

      <div className="rtp-card">
        <div className="rtp-card-title">New routine</div>
        <input
          className="rtp-input"
          value={text}
          onChange={(e) => setText(e.target.value)}
          placeholder={kind === "say" ? "Remind me to stretch…" : "Check the news and tell me the top three…"}
          maxLength={2000}
        />
        <div className="rtp-grid">
          <div>
            <label className="rtp-label">What</label>
            <select className="rtp-input" value={kind} onChange={(e) => setKind(e.target.value)}>
              {KINDS.map((k) => (
                <option key={k.id} value={k.id}>{k.label}</option>
              ))}
            </select>
          </div>
          <div>
            <label className="rtp-label">When</label>
            <select className="rtp-input" value={when} onChange={(e) => setWhen(e.target.value)}>
              <option value="daily">Daily / chosen days</option>
              <option value="once">Once at a date</option>
              <option value="startup">When Fonix starts</option>
              <option value="idle">After a quiet spell</option>
            </select>
          </div>
        </div>

        {when === "daily" && (
          <>
            <div className="rtp-row">
              <label className="rtp-label rtp-inline">Time</label>
              <input
                className="rtp-input rtp-time"
                type="time"
                value={time}
                onChange={(e) => setTime(e.target.value)}
              />
            </div>
            <div className="rtp-days">
              {DAY_LABELS.map((label, idx) => {
                const day = idx + 1;
                const on = days.includes(day);
                return (
                  <button
                    key={day}
                    type="button"
                    className={"rtp-day" + (on ? " is-on" : "")}
                    onClick={() => toggleDay(day)}
                  >
                    {label}
                  </button>
                );
              })}
              <span className="rtp-days-hint">{days.length ? "" : "no day picked = every day"}</span>
            </div>
          </>
        )}

        {when === "once" && (
          <input
            className="rtp-input"
            type="datetime-local"
            value={onceAt}
            onChange={(e) => setOnceAt(e.target.value)}
          />
        )}

        {when === "idle" && (
          <div className="rtp-row">
            <label className="rtp-label rtp-inline">Quiet for</label>
            <input
              className="rtp-input rtp-time"
              type="number"
              min={1}
              max={720}
              value={idleMinutes}
              onChange={(e) => setIdleMinutes(e.target.value)}
            />
            <span className="rtp-unit">min</span>
          </div>
        )}

        <div className="rtp-actions">
          <button type="button" className="rtp-btn" onClick={addRoutine} disabled={busy}>
            {busy ? "Adding…" : "Add routine"}
          </button>
        </div>
      </div>

      <div className="rtp-section-title">Your routines</div>
      <div className="rtp-list">
        {routines.map((r) => (
          <div className={"rtp-item" + (r.enabled ? "" : " is-off")} key={r.id}>
            <div className="rtp-item-head">
              <span className="rtp-item-name">{r.name}</span>
              <span className="rtp-kind">{r.kind}</span>
            </div>
            <div className="rtp-item-when">{triggerText(r)}</div>
            {r.last_result ? <div className="rtp-item-last">last: {r.last_result}</div> : null}
            <div className="rtp-item-actions">
              <button type="button" className="rtp-mini" onClick={() => setEnabled(r, !r.enabled)}>
                {r.enabled ? "Turn off" : "Turn on"}
              </button>
              <button type="button" className="rtp-mini" onClick={() => runNow(r)}>Run now</button>
              {!r.system && (
                <button type="button" className="rtp-mini rtp-mini-danger" onClick={() => removeRoutine(r)}>
                  Delete
                </button>
              )}
            </div>
          </div>
        ))}
        {!routines.length && <div className="rtp-empty">No routines yet. Create one above.</div>}
      </div>

      {(notice || error) && (
        <div className={"rtp-msg" + (error ? " is-error" : "")}>{error || notice}</div>
      )}
    </div>
  );
}
