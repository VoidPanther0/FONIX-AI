// License screen: a full-window page in the onboarding "step 9" style.
// Left column = status, rules, device and how to get a key. Right = the hero portrait (drawn by the
// onboarding root behind this page) with the license key box under it and the big ACTIVATE FONIX button.
// It reuses the onboarding classes (ob-col, ob-kicker, ob-title, ob-knows, ob-foot, ob-btn, ob-activate).
import { a as p } from "../bundle/icons-DBEHCk3H.js";

import { useLicense, usePublicConfig, formatKey, KEY_OK, errText, activateKey, copyText, openLink, buildRequest, fmtDate } from "./licenseShared.js";

const CSS = `
.ob-root.has-sheet{--hero-dim:.9}
.ob-sheet-head{display:none}
.fxp{position:absolute;left:0;right:0;top:-56px;bottom:0;z-index:5;pointer-events:none}
.fxp{font-family:var(--ob-sans)}
.fxp button,.fxp input{font-family:inherit}
.fxp .ob-col,.fxp .ob-activate{pointer-events:auto}
.fxp .ob-col{z-index:6}
.fxp-light{margin-top:calc(var(--u) * .6)}
.fxp-knows{margin-top:calc(var(--u) * 1.1)}
.fxp-knows li span{min-width:0}
.fxp-knows .fxp-id{color:rgb(var(--ob-dim));font-family:var(--ob-mono);font-size:.85em;letter-spacing:.04em}
.fxp-fullid{display:block;margin-top:calc(var(--u) * .6);word-break:break-all;-webkit-user-select:text;user-select:text}
.fxp-steps{color:rgb(var(--ob-dim))!important;margin-bottom:calc(var(--u) * .5)!important}
.fxp-rule{margin:calc(var(--u) * 1) 0 0;font-size:var(--fs-small);line-height:1.5;color:rgb(var(--ob-text))}
.fxp-notice{margin-top:calc(var(--u) * 1.3);padding:calc(var(--u) * 1) calc(var(--u) * 1.2);border:1px solid rgb(var(--ob-amber) / .38);border-left-width:3px;background:rgb(var(--ob-amber) / .06);border-radius:4px}
.fxp-notice p{margin:0;font-size:var(--fs-small);line-height:1.5;color:rgb(var(--ob-ink))}
.fxp-notice em{font-style:normal;color:rgb(var(--ob-amber))}
.fxp-notice-row{display:flex;flex-wrap:wrap;gap:calc(var(--u) * .7) calc(var(--u) * 1.4);align-items:center;margin-top:calc(var(--u) * .8)}
.fxp-chip{display:inline-block;margin-left:.6em;padding:.1em .7em;border:1px solid rgb(var(--ob-amber) / .5);border-radius:99px;font-size:var(--fs-meta);letter-spacing:.1em;text-transform:uppercase;color:rgb(var(--ob-amber))}
.fxp-dock{bottom:calc(100% - var(--hero-y) - var(--d) * .385 - 40px)}
.fxp-field{position:relative;display:flex;align-items:center;width:min(100%,calc(var(--d) * .82));margin-bottom:calc(var(--k) * .7)}
.fxp-input{width:100%;height:calc(var(--k) * 3.9);padding:0 calc(var(--k) * 8.6) 0 calc(var(--k) * 1.3);border-radius:6px;border:1.5px solid rgb(var(--ob-a) / .3);background:rgb(2 10 14 / .78);color:rgb(var(--ob-hot));font:600 calc(var(--k) * 1.45)/1 var(--ob-mono)!important;letter-spacing:.09em;-webkit-user-select:text;user-select:text}
.fxp-input::placeholder{color:rgb(var(--ob-hot) / .26)}
.fxp-input:focus{outline:none;border-color:rgb(var(--ob-a));box-shadow:0 0 0 3px rgb(var(--ob-a) / .22)}
.fxp-input.bad{border-color:#ff7a7a}
.fxp-input.ok{border-color:rgb(var(--ob-green))}
.fxp-adorn{position:absolute;right:calc(var(--k) * .6);display:flex;gap:calc(var(--k) * .6);align-items:center}
.fxp-tick{display:flex;color:rgb(var(--ob-green))}
.fxp-mini{all:unset;cursor:pointer;padding:.55em 1.1em;border-radius:5px;border:1px solid rgb(var(--ob-a) / .35);font-size:calc(var(--k) * .95);font-weight:600;letter-spacing:.06em;color:rgb(var(--ob-hot));background:rgb(var(--ob-a) / .1)}
.fxp-mini:hover{background:rgb(var(--ob-a) / .22)}
.fxp-mini[disabled]{opacity:.5;cursor:not-allowed}
.fxp-mini:focus-visible,.fxp .ob-link:focus-visible{outline:2px solid rgb(var(--ob-hot));outline-offset:2px}
.fxp-msg{min-height:calc(var(--k) * 1.6);margin-bottom:calc(var(--k) * 1.1);font-size:calc(var(--k) * 1.05);line-height:1.4;color:rgb(var(--ob-text));text-align:center}
.fxp-msg.err{color:#ff8f8f}
.fxp-msg.good{color:rgb(var(--ob-green))}
.fxp-dock .ob-btn.is-primary[disabled]{opacity:.55;cursor:not-allowed}
.fxp-ok{display:flex;flex-direction:column;align-items:center;gap:calc(var(--k) * .8);text-align:center;color:rgb(var(--ob-hot));font-size:calc(var(--k) * 1.5);font-weight:600;letter-spacing:.06em}
.fxp-ok svg{width:calc(var(--k) * 6);height:calc(var(--k) * 6);color:rgb(var(--ob-green))}
.fxp-ok small{font-size:.7em;font-weight:400;color:rgb(var(--ob-text))}
.fxp-ok path{stroke-dasharray:30;stroke-dashoffset:30;animation:fxpd .6s .15s ease forwards}
.fxp-ok circle{animation:fxpp .5s ease both;transform-origin:center}
@keyframes fxpd{to{stroke-dashoffset:0}}@keyframes fxpp{from{transform:scale(.6);opacity:0}}
@media (max-width:1000px){.fxp .ob-col{width:min(46vw,var(--col-w))}}
@media (prefers-reduced-motion:reduce){.fxp-ok path,.fxp-ok circle{animation:none;stroke-dashoffset:0}}
`;

const Tick = ({ s = 14 }) => (
  <svg width={s} height={s} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="3" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
    <path d="M20 6 9 17l-5-5" />
  </svg>
);
const Arrow = () => (
  <svg className="ob-activate-arrow" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
    <path d="M5 12h14" />
    <path d="m12 5 7 7-7 7" />
  </svg>
);


export default function PlanPage({ email, checking, checkAccessStatus, onSignOut, signingOut }) {
  const cfg = usePublicConfig();
  const support = cfg.support;
  const [offline, setOffline] = p.useState(typeof navigator !== "undefined" && navigator.onLine === false);
  const L = useLicense();
  const lic = L.lic;
  const loadLicense = L.refresh;
  const [keyText, setKeyText] = p.useState("");
  const [phase, setPhase] = p.useState("idle");
  const [msg, setMsg] = p.useState({ text: "", kind: "" });
  const [copied, setCopied] = p.useState(false);
  const [touched, setTouched] = p.useState(false);
  const [copiedId, setCopiedId] = p.useState(false);
  const [copiedReq, setCopiedReq] = p.useState(false);
  p.useEffect(() => {
    const on = () => setOffline(false);
    const off = () => setOffline(true);
    window.addEventListener("online", on);
    window.addEventListener("offline", off);
    return () => {
      window.removeEventListener("online", on);
      window.removeEventListener("offline", off);
    };
  }, []);

  const valid = KEY_OK.test(keyText);
  const showInvalid = touched && keyText && !valid && !msg.text;
  const dev = lic.device;
  const req = buildRequest({ email, plan: "", device: dev, support });
  const active = lic.active && lic.match;
  const expired = lic.expired;
  const busy = phase === "checking" || !!checking;

  const setKey = (v) => {
    setMsg({ text: "", kind: "" });
    setKeyText(formatKey(v));
  };
  const pasteKey = async () => {
    try {
      setKey(await navigator.clipboard.readText());
      setTouched(true);
    } catch {
      setMsg({ text: "Could not read the clipboard. Press Ctrl+V in the box.", kind: "err" });
    }
  };
  const launch = async () => {
    try {
      await checkAccessStatus(email);
    } catch {
      /* the parent flow re-checks */
    }
  };
  const activate = async () => {
    if (phase !== "idle") return;
    if (active) {
      setPhase("checking");
      await launch();
      setPhase("idle");
      return;
    }
    setTouched(true);
    if (!valid) {
      setMsg({ text: keyText ? "Keys look like FNX-XXXX-XXXX-XXXX-XXXX." : "Enter your license key first.", kind: "err" });
      return;
    }
    setPhase("checking");
    setMsg({ text: "Checking your key…", kind: "" });
    const res = await activateKey(keyText);
    if (res && res.ok) {
      setPhase("activated");
      loadLicense();
      setTimeout(launch, 1700);
      return;
    }
    setPhase("idle");
    setMsg({ text: errText(res && res.code, res && res.message), kind: "err" });
  };
  const recheck = async () => {
    if (busy) return;
    setPhase("checking");
    setMsg({ text: "", kind: "" });
    let ok = false;
    try {
      ok = !!(await checkAccessStatus(email));
    } catch {
      ok = false;
    }
    setPhase("idle");
    loadLicense();
    setMsg(ok ? { text: "License found. Opening Fonix…", kind: "good" } : { text: "No active license on this account yet.", kind: "err" });
  };
  const goBack = () => {
    const b = document.querySelector(".ob-sheet-head button");
    if (b) b.click();
  };
  const requestKey = () => openLink(req.mailto);
  const copyReq = async () => {
    if (await copyText(req.text)) {
      setCopiedReq(true);
      setTimeout(() => setCopiedReq(false), 1600);
    }
  };
  const copyMail = async () => {
    try {
      await navigator.clipboard.writeText(support);
      setCopied(true);
      setTimeout(() => setCopied(false), 1600);
    } catch {
      /* clipboard blocked */
    }
  };

  const copyId = async () => {
    try {
      await navigator.clipboard.writeText((dev && dev.id) || "");
      setCopiedId(true);
      setTimeout(() => setCopiedId(false), 1600);
    } catch {
      /* clipboard blocked */
    }
  };
  const left = lic.lifetime ? "Lifetime license" : lic.days != null ? lic.days + (lic.days === 1 ? " day" : " days") + " left" : "";
  const status = L.loading && !L.at
    ? { tone: "warn", text: "Checking this PC…" }
    : expired
      ? { tone: "warn", text: "License expired" + (lic.expiresAt ? " on " + fmtDate(lic.expiresAt) : "") + ". Ask " + support + " to renew." }
      : active
        ? { tone: "ok", text: "License active" + (left ? " · " + left : "") + (lic.hint ? " · key …" + lic.hint : "") + (lic.expiresAt ? " · until " + fmtDate(lic.expiresAt) : "") }
        : lic.active
          ? { tone: "warn", text: "This license belongs to another PC. Ask support to reset the device." }
          : { tone: "warn", text: "No license on this PC yet" };

  return (
    <div className="fxp" role="region" aria-label="Activate Fonix">
      <style>{CSS}</style>
      <div className="ob-col ob-scene">
        <div className="ob-kicker">
          <b>License</b>
          {offline && <span className="fxp-chip">Offline</span>}
        </div>
        <h1 className="ob-title">{expired ? "Your license has expired" : "Activate Fonix on this PC."}</h1>
        <p className="ob-sub ob-meta">Signed in as {email || "your account"}</p>
        <ul className="ob-knows fxp-knows">
          <li>
            <i className={"ob-light is-" + status.tone + (status.tone === "warn" ? " is-pulse" : "")}></i>
            <span>{status.text}</span>
          </li>
          <li>
            <i className="ob-light is-ok"></i>
            <span>
              {(dev && dev.name) || "This PC"}
                            {dev && dev.id ? (
                <button type="button" className="ob-link" style={{ marginLeft: "0.8em" }} onClick={copyId} aria-live="polite">
                  {copiedId ? "Copied" : "Copy device ID"}
                </button>
              ) : null}
            </span>
          </li>
        </ul>
        {dev && dev.id ? <div className="fxp-id fxp-fullid">{dev.id}</div> : null}
        <p className="fxp-rule">One key = one Google account = one device. To move to another PC ask support to reset it.</p>
        {!active && (
          <div className="fxp-notice">
            <p className="fxp-steps">1 Copy your Device ID · 2 Send it to {support} · 3 Paste the key here</p>
            <p>
              {expired ? <>Ask <em>{support}</em> to renew.</> : <>Ask <em>{support}</em> for a license key.</>}
            </p>
            <div className="fxp-notice-row">
              <button type="button" className="ob-link" onClick={requestKey}>
                Request a key
              </button>
              <button type="button" className="ob-link" onClick={copyMail} aria-live="polite">
                {copied ? "Copied" : "Copy email"}
              </button>
              <button type="button" className="ob-link" onClick={copyReq} aria-live="polite">
                {copiedReq ? "Copied" : "Copy request message"}
              </button>
            </div>
          </div>
        )}
        <div className="ob-foot">
          <button type="button" className="ob-btn is-quiet" onClick={goBack}>
            Back
          </button>
          <button type="button" className="ob-link" disabled={busy} onClick={recheck}>
            Already paid? Check again
          </button>
          <button type="button" className="ob-link" disabled={!!signingOut} onClick={() => onSignOut && onSignOut()}>
            {signingOut ? "Signing out…" : "Sign out"}
          </button>
        </div>
      </div>

      <div className="ob-activate ob-scene fxp-dock">
        {phase === "activated" ? (
          <div className="fxp-ok" role="status">
            <svg viewBox="0 0 72 72" fill="none">
              <circle cx="36" cy="36" r="33" stroke="currentColor" strokeWidth="3" />
              <path d="M22 37l10 10 18-21" stroke="currentColor" strokeWidth="5" strokeLinecap="round" strokeLinejoin="round" />
            </svg>
            Activated on this PC
            <small>Waking Fonix…</small>
          </div>
        ) : (
          <>
            {!active && (
              <div className="fxp-field">
                <input
                  className={"fxp-input" + (valid ? " ok" : showInvalid || msg.kind === "err" ? " bad" : "")}
                  aria-label="License key"
                  aria-invalid={showInvalid ? "true" : "false"}
                  placeholder="FNX-XXXX-XXXX-XXXX-XXXX"
                  autoComplete="off"
                  spellCheck={false}
                  maxLength={24}
                  value={keyText}
                  disabled={busy}
                  onChange={(e) => setKey(e.target.value)}
                  onPaste={(e) => {
                    e.preventDefault();
                    setKey(e.clipboardData.getData("text"));
                  }}
                  onBlur={() => keyText && setTouched(true)}
                  onKeyDown={(e) => e.key === "Enter" && activate()}
                />
                <div className="fxp-adorn">
                  {valid && (
                    <span className="fxp-tick" aria-label="Key format looks right">
                      <Tick s={20} />
                    </span>
                  )}
                  <button type="button" className="fxp-mini" onClick={pasteKey} disabled={busy}>
                    PASTE
                  </button>
                </div>
              </div>
            )}
            <div className={"fxp-msg" + (msg.kind ? " " + msg.kind : showInvalid ? " err" : "")} role="status" aria-live="polite">
              {showInvalid ? "Keys look like FNX-XXXX-XXXX-XXXX-XXXX." : msg.text}
            </div>
            <button type="button" className="ob-btn is-primary" disabled={busy} onClick={activate}>
              <span>{phase === "checking" ? "Checking…" : active ? "Launch Fonix" : "Activate Fonix"}</span>
              <Arrow />
            </button>
          </>
        )}
      </div>
    </div>
  );
}
