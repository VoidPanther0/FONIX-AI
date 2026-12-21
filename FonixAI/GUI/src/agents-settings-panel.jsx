// Agents settings + the Brain model field.
//
// Two exports:
//   AgentsSettingsPanel  master-detail team editor. Left: every agent. Right:
//                        the selected agent's name, brain, model, skills and
//                        purpose (or the "new agent" form).
//   BrainModelInput      a free-text model field used where a fixed model
//                        list used to be: type or paste any model id.
//
// Everything is stored through the existing IPC channels (subagents:*)
// so the main process stays the only writer.
import { a as React } from "./bundle/icons-DBEHCk3H.js";
import "./agents-settings-panel.css";

const { useState, useEffect, useCallback } = React;

const PROVIDERS = [
  { id: "gemini", label: "Gemini" },
  { id: "openrouter", label: "OpenRouter" },
  { id: "openai", label: "OpenAI" },
  { id: "groq", label: "Groq" },
  { id: "grok", label: "xAI Grok" },
  { id: "nvidia", label: "NVIDIA" },
];

const PROVIDER_HINT = {
  gemini: "Free Gemini key works. Model example: gemini-2.5-flash",
  openrouter: "Hundreds of free and paid models. Example: anthropic/claude-sonnet-4.5",
  openai: "Example: gpt-4o-mini",
  groq: "Fast free tier. Example: llama-3.3-70b-versatile",
  grok: "Example: grok-3-mini",
  nvidia: "Use your NVIDIA key from build.nvidia.com. Example: meta/llama-3.3-70b-instruct",
};

const ROLES = [
  "General assistant",
  "Planner",
  "Researcher",
  "Coder",
  "Reviewer",
  "Writer",
  "Analyst",
  "Custom",
];

// Things an agent can be good at. Saved on the profile and added to its prompt.
const SKILLS = [
  "Coding",
  "Research",
  "Writing",
  "Planning",
  "Review",
  "Analysis",
  "Web search",
  "PC control",
  "Design",
  "Data",
];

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

async function readClipboard() {
  try {
    const api = bridge();
    if (api && typeof api.invoke === "function") {
      const value = await api.invoke("clipboard-read");
      const text = typeof value === "string" ? value : value && typeof value.text === "string" ? value.text : "";
      if (text.trim()) return text.trim();
    }
  } catch {}
  try {
    if (navigator.clipboard && navigator.clipboard.readText) {
      const value = await navigator.clipboard.readText();
      if (value && value.trim()) return value.trim();
    }
  } catch {}
  return "";
}

// ── Brain model field ───────────────────────────────────────────────────────
// A text input, not a chooser: the user decides which model id to use.
export function BrainModelInput({
  value,
  onCommit,
  disabled = false,
  busy = false,
  placeholder = "Type any model id…",
}) {
  const [text, setText] = useState(typeof value === "string" ? value : "");

  useEffect(() => {
    setText(typeof value === "string" ? value : "");
  }, [value]);

  const commit = useCallback(() => {
    const next = text.trim();
    if (!next || next === value) return;
    onCommit?.(next);
  }, [text, value, onCommit]);

  return (
    <div className="bmi">
      <input
        className="bmi-input"
        value={text}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            commit();
          }
        }}
        placeholder={placeholder}
        disabled={disabled || busy}
        spellCheck={false}
        autoComplete="off"
      />
      <span className="bmi-hint">
        {busy ? "Saving…" : "Any model id, free or paid. Press Enter to apply."}
      </span>
    </div>
  );
}

// Model row: label on the left, input + Paste on the right, hint underneath.
function ModelField({ value, onChange, hint, placeholder = "Type or paste a model id…" }) {
  const [pasted, setPasted] = useState(false);

  const paste = async () => {
    const text = await readClipboard();
    if (!text) return;
    onChange(text);
    setPasted(true);
    setTimeout(() => setPasted(false), 1600);
  };

  return (
    <div className="aip-model">
      <div className="aip-model-row">
        <span className="aip-model-label">Model</span>
        <div className="aip-model-control">
          <input
            className="aip-input aip-model-input"
            value={value || ""}
            onChange={(e) => onChange(e.target.value)}
            placeholder={placeholder}
            spellCheck={false}
            autoComplete="off"
          />
          <button type="button" className="aip-paste" onClick={paste} title="Paste from clipboard">
            {pasted ? "Pasted" : "Paste"}
          </button>
        </div>
      </div>
      <div className="aip-model-hint">{hint}</div>
    </div>
  );
}

function ProviderSelect({ value, onChange }) {
  return (
    <div className="aip-field">
      <span className="aip-label">Brain</span>
      <select className="aip-input" value={value} onChange={(e) => onChange(e.target.value)}>
        {PROVIDERS.map((prov) => (
          <option key={prov.id} value={prov.id}>
            {prov.label}
          </option>
        ))}
      </select>
    </div>
  );
}

function RoleSelect({ value, onChange }) {
  return (
    <div className="aip-field">
      <span className="aip-label">Role</span>
      <select className="aip-input" value={value} onChange={(e) => onChange(e.target.value)}>
        {ROLES.map((role) => (
          <option key={role} value={role}>
            {role}
          </option>
        ))}
      </select>
    </div>
  );
}

function SkillPicker({ value, onToggle }) {
  const picked = Array.isArray(value) ? value : [];
  return (
    <div className="aip-field">
      <span className="aip-label">Skills</span>
      <div className="aip-skills">
        {SKILLS.map((skill) => {
          const on = picked.includes(skill);
          return (
            <button
              key={skill}
              type="button"
              className={"aip-skill" + (on ? " is-on" : "")}
              aria-pressed={on}
              onClick={() => onToggle(skill)}
            >
              {skill}
            </button>
          );
        })}
      </div>
      <span className="aip-help">Pick everything this agent should be good at.</span>
    </div>
  );
}

function toggleIn(list, item) {
  const arr = Array.isArray(list) ? list : [];
  return arr.includes(item) ? arr.filter((x) => x !== item) : [...arr, item];
}

// ── The Agents tab ──────────────────────────────────────────────────────────
export default function AgentsSettingsPanel({ playClick }) {
  const [profiles, setProfiles] = useState([]);
  const [loaded, setLoaded] = useState(false);
  const [keys, setKeys] = useState({});
  const [drafts, setDrafts] = useState({});
  const [saving, setSaving] = useState({});
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const [tests, setTests] = useState({}); // agentId -> { runId, status, text }
  const [selectedId, setSelectedId] = useState(null);
  const [adding, setAdding] = useState(false);
  const [creating, setCreating] = useState(false);
  const [newDraft, setNewDraft] = useState({
    name: "",
    provider: "gemini",
    model: "",
    role: "General assistant",
    purpose: "",
    skills: [],
  });

  const load = useCallback(async () => {
    try {
      const value = unwrap(await invoke("subagents:list"));
      const list = value && Array.isArray(value.profiles) ? value.profiles : [];
      setProfiles(list);
      setKeys((value && value.keys) || {});
      setDrafts((prev) => {
        const next = {};
        for (const p of list) {
          next[p.id] = prev[p.id] || {
            name: p.name || "",
            provider: p.provider || "gemini",
            model: p.model || "",
            role: p.role || "General assistant",
            purpose: p.systemPrompt || "",
            skills: Array.isArray(p.skills) ? p.skills : [],
          };
        }
        return next;
      });
      setSelectedId((prev) => (list.some((p) => p.id === prev) ? prev : list[0]?.id || null));
      setError("");
    } catch (err) {
      setError(String((err && err.message) || err));
    } finally {
      setLoaded(true);
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  // Live results of the per-agent Test runs.
  useEffect(() => {
    const api = bridge();
    if (!api || typeof api.on !== "function") return undefined;
    const off = api.on("subagent:event", (event) => {
      if (event && event.type === "subagent:removed") {
        load();
        return;
      }
      const run = event && event.run;
      if (!run || !run.id) return;
      setTests((prev) => {
        let agentId = null;
        for (const [id, t] of Object.entries(prev)) if (t.runId === run.id) agentId = id;
        if (!agentId) return prev;
        if (run.status === "running") {
          return { ...prev, [agentId]: { ...prev[agentId], status: "running", text: "Working…" } };
        }
        const text =
          run.status === "completed"
            ? run.finalText || "Done"
            : run.status === "failed"
              ? run.error || "Failed"
              : String(run.status || "done");
        return { ...prev, [agentId]: { ...prev[agentId], status: run.status, text } };
      });
    });
    return typeof off === "function" ? off : undefined;
  }, [load]);

  const setDraft = (id, field, value) => {
    setDrafts((prev) => ({ ...prev, [id]: { ...(prev[id] || {}), [field]: value } }));
  };

  const saveAgent = async (id) => {
    const draft = drafts[id] || {};
    setSaving((prev) => ({ ...prev, [id]: true }));
    setNotice("");
    setError("");
    try {
      unwrap(
        await invoke("subagents:update", {
          agentId: id,
          patch: {
            name: String(draft.name || "").trim(),
            provider: draft.provider,
            model: String(draft.model || "").trim(),
            role: draft.role,
            systemPrompt: String(draft.purpose || "").trim(),
            skills: Array.isArray(draft.skills) ? draft.skills : [],
          },
        }),
      );
      setNotice(`${(draft.name || "Agent").trim()} saved`);
      playClick?.();
      await load();
    } catch (err) {
      setError(String((err && err.message) || err));
    } finally {
      setSaving((prev) => ({ ...prev, [id]: false }));
    }
  };

  const deleteAgent = async (profile) => {
    const label = profile.name || "this agent";
    if (typeof window !== "undefined" && window.confirm && !window.confirm(`Delete ${label}?`)) return;
    setError("");
    try {
      unwrap(await invoke("subagents:delete", profile.id));
      setNotice(`${label} deleted`);
      await load();
    } catch (err) {
      setError(String((err && err.message) || err));
    }
  };

  const createAgent = async () => {
    const name = newDraft.name.trim();
    const model = newDraft.model.trim();
    if (!name) {
      setError("Give the agent a name");
      return;
    }
    if (!model) {
      setError("Type or paste a model for the agent");
      return;
    }
    setCreating(true);
    setError("");
    setNotice("");
    try {
      const created = unwrap(
        await invoke("subagents:create", {
          name,
          provider: newDraft.provider,
          model,
          role: newDraft.role,
          purpose: newDraft.purpose.trim(),
          skills: newDraft.skills,
        }),
      );
      setNotice(`${name} added`);
      playClick?.();
      setAdding(false);
      setNewDraft({ name: "", provider: "gemini", model: "", role: "General assistant", purpose: "", skills: [] });
      await load();
      if (created && created.id) setSelectedId(created.id);
    } catch (err) {
      setError(String((err && err.message) || err));
    } finally {
      setCreating(false);
    }
  };

  const testAgent = async (id) => {
    setError("");
    setNotice("");
    try {
      const res = unwrap(await invoke("subagents:run", { agentId: id, task: "Reply with exactly one word: ready" }));
      const run = res && res.run ? res.run : res;
      if (!run || !run.id) throw new Error("run did not start");
      setTests((prev) => ({ ...prev, [id]: { runId: run.id, status: "running", text: "Working…" } }));
      playClick?.();
    } catch (err) {
      setError(String((err && err.message) || err));
    }
  };

  const selected = profiles.find((p) => p.id === selectedId) || null;
  const draft = selected ? drafts[selected.id] || {} : {};

  return (
    <div className="aip-root">
      <div className="aip-head">
        <div className="aip-title">
          <span className="aip-dot" />
          AGENTS
          <span className="aip-count">{profiles.length}</span>
        </div>
      </div>

      <p className="aip-lead">
        All your subagents in one place. Pick one on the left, then set its brain, model, skills and job.
      </p>

      <div className="aip-shell">
        {/* ── Left: every agent ───────────────────────────────────────────── */}
        <div className="aip-list">
          <div className="aip-list-head">
            <span>Your agents</span>
            <button
              type="button"
              className="aip-add"
              title="Add agent"
              onClick={() => {
                setAdding(true);
                setError("");
              }}
            >
              +
            </button>
          </div>

          {adding && (
            <button type="button" className="aip-list-item is-active is-new" onClick={() => setAdding(true)}>
              <span className="aip-list-dot" />
              <span className="aip-list-copy">
                <span className="aip-list-name">New agent</span>
                <span className="aip-list-role">not saved yet</span>
              </span>
            </button>
          )}

          {profiles.map((p) => {
            const d = drafts[p.id] || {};
            const active = !adding && p.id === selectedId;
            return (
              <button
                key={p.id}
                type="button"
                className={"aip-list-item" + (active ? " is-active" : "")}
                onClick={() => {
                  setAdding(false);
                  setSelectedId(p.id);
                  setError("");
                }}
              >
                <span className="aip-list-dot" style={{ background: p.accent || "#22d3ee" }} />
                <span className="aip-list-copy">
                  <span className="aip-list-name">{d.name || p.name}</span>
                  <span className="aip-list-role">{d.role || p.role}</span>
                </span>
                <span className={"aip-list-key" + (keys[d.provider] ? " is-on" : "")} />
              </button>
            );
          })}

          {loaded && !profiles.length && !adding && (
            <div className="aip-list-empty">No agents yet.</div>
          )}
        </div>

        {/* ── Right: selected agent settings ─────────────────────────────── */}
        <div className="aip-detail">
          {adding ? (
            <div className="aip-card aip-card-new">
              <div className="aip-card-head">
                <div>
                  <div className="aip-card-title">New agent</div>
                  <div className="aip-card-sub">It becomes a worker you can give tasks to.</div>
                </div>
                <button
                  type="button"
                  className="aip-btn aip-btn-ghost"
                  onClick={() => {
                    setAdding(false);
                    setError("");
                  }}
                >
                  Cancel
                </button>
              </div>

              <div className="aip-field">
                <span className="aip-label">Agent name</span>
                <input
                  className="aip-input"
                  value={newDraft.name}
                  onChange={(e) => setNewDraft((d) => ({ ...d, name: e.target.value }))}
                  placeholder="e.g. Scout"
                  maxLength={60}
                  autoFocus
                />
              </div>

              <div className="aip-grid">
                <ProviderSelect value={newDraft.provider} onChange={(provider) => setNewDraft((d) => ({ ...d, provider }))} />
                <RoleSelect value={newDraft.role} onChange={(role) => setNewDraft((d) => ({ ...d, role }))} />
              </div>

              <ModelField
                value={newDraft.model}
                onChange={(model) => setNewDraft((d) => ({ ...d, model }))}
                hint={PROVIDER_HINT[newDraft.provider]}
              />

              <SkillPicker
                value={newDraft.skills}
                onToggle={(skill) => setNewDraft((d) => ({ ...d, skills: toggleIn(d.skills, skill) }))}
              />

              <div className="aip-field">
                <span className="aip-label">What should it do?</span>
                <textarea
                  className="aip-input aip-textarea"
                  value={newDraft.purpose}
                  onChange={(e) => setNewDraft((d) => ({ ...d, purpose: e.target.value }))}
                  placeholder="e.g. Research a topic and come back with short, sourced notes."
                  rows={3}
                  maxLength={2000}
                />
                <span className="aip-help">Optional. Leave empty and the agent follows its role.</span>
              </div>

              <div className="aip-actions">
                <button type="button" className="aip-btn aip-btn-primary" onClick={createAgent} disabled={creating}>
                  {creating ? "Adding…" : "Add agent"}
                </button>
              </div>
            </div>
          ) : selected ? (
            <div className="aip-card">
              <div className="aip-card-head">
                <div className="aip-agent-title">
                  <span className="aip-agent-dot" style={{ background: selected.accent || "#22d3ee" }} />
                  <span>{draft.name || selected.name}</span>
                  <span className="aip-role">{draft.role || selected.role}</span>
                </div>
                <span className={"aip-key" + (keys[draft.provider] ? " is-on" : "")}>
                  {keys[draft.provider] ? "key ready" : "key needed"}
                </span>
              </div>

              <div className="aip-field">
                <span className="aip-label">Agent name</span>
                <input
                  className="aip-input"
                  value={draft.name || ""}
                  onChange={(e) => setDraft(selected.id, "name", e.target.value)}
                  placeholder="e.g. Scout"
                  maxLength={60}
                />
              </div>

              <div className="aip-grid">
                <ProviderSelect value={draft.provider || "gemini"} onChange={(v) => setDraft(selected.id, "provider", v)} />
                <RoleSelect value={draft.role || "General assistant"} onChange={(v) => setDraft(selected.id, "role", v)} />
              </div>

              <ModelField
                value={draft.model}
                onChange={(v) => setDraft(selected.id, "model", v)}
                hint={PROVIDER_HINT[draft.provider] || ""}
              />

              <SkillPicker
                value={draft.skills}
                onToggle={(skill) => setDraft(selected.id, "skills", toggleIn(draft.skills, skill))}
              />

              <div className="aip-field">
                <span className="aip-label">What should it do?</span>
                <textarea
                  className="aip-input aip-textarea"
                  value={draft.purpose || ""}
                  onChange={(e) => setDraft(selected.id, "purpose", e.target.value)}
                  placeholder="Describe the agent's job…"
                  rows={3}
                  maxLength={2000}
                />
              </div>

              <div className="aip-actions">
                {tests[selected.id] && (
                  <span className={"aip-test" + (tests[selected.id].status === "failed" ? " is-error" : "")}>
                    {tests[selected.id].text}
                  </span>
                )}
                <button
                  type="button"
                  className="aip-btn aip-btn-ghost"
                  onClick={() => testAgent(selected.id)}
                  disabled={tests[selected.id]?.status === "running"}
                >
                  {tests[selected.id]?.status === "running" ? "Testing…" : "Test"}
                </button>
                <button
                  type="button"
                  className="aip-btn aip-btn-ghost aip-btn-danger"
                  onClick={() => deleteAgent(selected)}
                >
                  Delete
                </button>
                <button
                  type="button"
                  className="aip-btn aip-btn-primary"
                  onClick={() => saveAgent(selected.id)}
                  disabled={Boolean(saving[selected.id])}
                >
                  {saving[selected.id] ? "Saving…" : "Save agent"}
                </button>
              </div>
            </div>
          ) : (
            <div className="aip-empty-card">
              <div className="aip-empty-icon" aria-hidden="true">
                <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round">
                  <rect x="4" y="8" width="16" height="11" rx="2.5" />
                  <path d="M12 4v4M8.5 12.5h.01M15.5 12.5h.01M9 16h6" />
                  <path d="M2.5 12v3M21.5 12v3" />
                </svg>
              </div>
              <div className="aip-empty-title">No agents yet</div>
              <div className="aip-empty-text">
                Add your first agent: give it a name, pick its brain and model, choose its skills, and say what it is for.
              </div>
              <button type="button" className="aip-btn aip-btn-primary" onClick={() => setAdding(true)}>
                Add your first agent
              </button>
            </div>
          )}
        </div>
      </div>

      {(notice || error) && (
        <div className={"aip-msg" + (error ? " is-error" : "")}>{error || notice}</div>
      )}
    </div>
  );
}
