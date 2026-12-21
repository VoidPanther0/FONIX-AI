// Shared license helpers for the Subscription tab and the license gate page (PlanPage).
// The license is server-driven: `license-status` / `license-activate` IPC channels (main process) talk to the
// website backend. Every field may be missing until the backend ships, so all readers here are defensive.
import { a as p } from "../bundle/icons-DBEHCk3H.js";

export const LOCAL_BASE = "http://localhost:45678";
export const CONFIG_URL = LOCAL_BASE + "/payment-config"; // proxies GET /api/config/public
export const FALLBACK_EMAIL = "sachinsap20@gmail.com";
export const DEFAULT_PLANS = [
  { code: "monthly", name: "Monthly" },
  { code: "yearly", name: "Yearly" },
  { code: "lifetime", name: "Lifetime" },
];

export const invoke = (channel, ...args) => {
  const a = typeof window !== "undefined" ? window.electronAPI : null;
  return a && a.invoke ? a.invoke(channel, ...args) : Promise.reject(new Error("no_bridge"));
};
export const openLink = (url) => invoke("open-external-link", url).catch(() => null);
export const str = (v) => (typeof v === "string" ? v.trim() : "");

/** FNX-XXXX-XXXX-XXXX-XXXX: uppercase, strip junk, auto dashes. Accepts pasted keys with or without prefix/dashes. */
export function formatKey(raw) {
  let c = String(raw || "").toUpperCase().replace(/[^A-Z0-9]/g, "");
  if (c.startsWith("FNX")) c = c.slice(3);
  c = c.slice(0, 16);
  const parts = c.match(/.{1,4}/g) || [];
  return c ? "FNX-" + parts.join("-") : "";
}
export const KEY_OK = /^FNX(-[A-Z0-9]{4}){4}$/;

const ERRORS = {
  invalid_key: "That key is not valid. Check it and try again.",
  key_in_use: "This key is already used by another Google account.",
  device_mismatch: "This key is tied to a different PC. Ask support to reset the device.",
  expired: "This key has expired. Ask support to renew it.",
  revoked: "This key was revoked. Contact support.",
  too_many_attempts: "Too many attempts. Wait a few minutes and try again.",
  network: "Could not reach the Fonix server. Check your connection and try again.",
  unavailable: "Activation is not available right now. Try again soon.",
  not_signed_in: "Please sign in again, then retry.",
};
export const errText = (code, message) => ERRORS[code] || str(message) || ERRORS.unavailable;

const PLAN_NAMES = { monthly: "Monthly", yearly: "Yearly", lifetime: "Lifetime" };
export const planName = (code) => PLAN_NAMES[String(code || "").toLowerCase()] || "";

/** Normalise the `license-status` reply. */
export function normalizeLicense(r) {
  const o = r && typeof r === "object" ? r : {};
  const code = String(o.plan && typeof o.plan === "object" ? o.plan.code || "" : o.plan || "").toLowerCase();
  const expiresAt = o.expiresAt || o.expires_at || null;
  const t = expiresAt ? Date.parse(expiresAt) : NaN;
  let days = Number.isFinite(Number(o.daysLeft)) && o.daysLeft !== null && o.daysLeft !== "" ? Math.max(0, Math.ceil(Number(o.daysLeft))) : null;
  if (days === null && Number.isFinite(t)) days = Math.max(0, Math.ceil((t - Date.now()) / 86400000));
  const lifetime = code === "lifetime";
  const expired = o.expired === true || (!lifetime && Number.isFinite(t) && t <= Date.now() && o.expired !== false);
  const dur = Number(o.durationDays);
  return {
    active: !!o.active && !expired,
    expired: !!expired,
    match: o.deviceMatch === undefined ? true : !!o.deviceMatch,
    plan: code,
    planName: planName(code) || (o.active ? "Fonix" : ""),
    lifetime,
    hint: str(o.keyHint),
    key: str(o.licenseKey || o.license_key),
    device: o.device && typeof o.device === "object" ? { id: str(o.device.id), name: str(o.device.name) } : null,
    expiresAt: Number.isFinite(t) ? new Date(t) : null,
    days,
    duration: Number.isFinite(dur) && dur > 0 ? dur : lifetime ? null : code === "yearly" ? 365 : code === "monthly" ? 30 : null,
    bound: !!o.bound,
    any: !!(o.active || expired || code),
  };
}

export const fmtDate = (d) => (d instanceof Date && !Number.isNaN(d.getTime()) ? d.toLocaleDateString(undefined, { day: "numeric", month: "long", year: "numeric" }) : "");

/** Dev-only preview of license states. Only changes what renders; never grants access. */
export function previewState() {
  try {
    if (typeof window === "undefined") return null;
    const api = window.electronAPI;
    if (api && api.isPackaged === true) return null;
    const v = new URLSearchParams(window.location.search).get("licensePreview") || window.localStorage.getItem("fonixLicensePreview") || "";
    const dev = { id: "9f3c1a7e5b2d4c60a8e1f7d3b5c92a41", name: "DESKTOP-FONIX" };
    const day = 86400000;
    if (v === "active30") return { active: true, deviceMatch: true, plan: "monthly", keyHint: "A1B2", device: dev, expiresAt: new Date(Date.now() + 30 * day).toISOString(), daysLeft: 30, durationDays: 30, bound: true };
    if (v === "active5") return { active: true, deviceMatch: true, plan: "monthly", keyHint: "A1B2", device: dev, expiresAt: new Date(Date.now() + 5 * day).toISOString(), daysLeft: 5, durationDays: 30, bound: true };
    if (v === "expired") return { active: false, deviceMatch: true, plan: "monthly", keyHint: "A1B2", device: dev, expiresAt: new Date(Date.now() - 3 * day).toISOString(), daysLeft: 0, durationDays: 30, expired: true, bound: true };
    if (v === "lifetime") return { active: true, deviceMatch: true, plan: "lifetime", keyHint: "Z9Y8", device: dev, expiresAt: null, daysLeft: null, bound: false };
    if (v === "none") return { active: false, deviceMatch: false, device: dev };
  } catch {
    /* ignore */
  }
  return null;
}

/** Public config (support email, plans, site url) through the local API proxy. */
export function usePublicConfig() {
  const [cfg, setCfg] = p.useState({ support: FALLBACK_EMAIL, plans: DEFAULT_PLANS, site: "", loaded: false });
  const load = p.useCallback(() => {
    let live = true;
    const ctl = new AbortController();
    const t = setTimeout(() => ctl.abort(), 8000);
    fetch(CONFIG_URL, { cache: "no-store", signal: ctl.signal })
      .then((r) => (r.ok ? r.json() : Promise.reject(new Error("bad"))))
      .then((j) => {
        if (!live) return;
        const c = (j && (j.config || j)) || {};
        const mail = str(c.supportEmail || c.support_email);
        const list = Array.isArray(c.plans) ? c.plans : [];
        const plans = DEFAULT_PLANS.map((d) => {
          const f = list.find((x) => x && String(x.code).toLowerCase() === d.code) || {};
          return { ...d, name: str(f.name) || d.name, priceUsd: Number.isFinite(Number(f.priceUsd)) && f.priceUsd !== null && f.priceUsd !== "" ? Number(f.priceUsd) : null, pricePkr: Number.isFinite(Number(f.pricePkr)) && f.pricePkr !== null && f.pricePkr !== "" ? Number(f.pricePkr) : null, features: Array.isArray(f.features) ? f.features.filter((s) => typeof s === "string") : [] };
        });
        const site = str(c.siteUrl || c.site_url || c.websiteUrl).replace(/\/+$/, "");
        setCfg({ support: /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(mail) ? mail : FALLBACK_EMAIL, plans, site: /^https:\/\//i.test(site) ? site : "", loaded: true });
      })
      .catch(() => live && setCfg((s) => ({ ...s, loaded: true })))
      .finally(() => clearTimeout(t));
    return () => {
      live = false;
    };
  }, []);
  p.useEffect(() => load(), [load]);
  return cfg;
}

/** Real license state from the `license-status` IPC (or a dev preview). */
export function useLicense() {
  const [state, setState] = p.useState({ lic: normalizeLicense(null), loading: true, failed: false, at: 0 });
  const refresh = p.useCallback(() => {
    setState((s) => ({ ...s, loading: true }));
    const pv = previewState();
    const run = pv ? Promise.resolve(pv) : invoke("license-status");
    return run
      .then((r) => setState({ lic: normalizeLicense(r), loading: false, failed: false, at: Date.now() }))
      .catch(() => setState((s) => ({ ...s, loading: false, failed: true })));
  }, []);
  p.useEffect(() => {
    refresh();
  }, [refresh]);
  return { ...state, refresh };
}

export const pricingUrl = (cfg) => (cfg && cfg.site ? cfg.site : LOCAL_BASE) + "/pricing";

/** Text for the "request a key" email / WhatsApp message. Always the FULL device id. */
export function buildRequest({ email, plan, device, support }) {
  const lines = ["Account email: " + (email || ""), "Plan: " + (plan || ""), "Device name: " + ((device && device.name) || ""), "Device ID: " + ((device && device.id) || "")];
  const subject = "Fonix license key request";
  const body = "Hi,\n\nPlease send me a Fonix license key.\n\n" + lines.join("\n") + "\n";
  return {
    subject,
    body,
    mailto: "mailto:" + support + "?subject=" + encodeURIComponent(subject) + "&body=" + encodeURIComponent(body),
    text: "Hi, I would like a Fonix license key.\n" + lines.join("\n"),
  };
}

export async function copyText(text) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

export async function activateKey(key) {
  try {
    const r = await invoke("license-activate", { key });
    return r && typeof r === "object" ? r : { ok: false, code: "unavailable" };
  } catch {
    return { ok: false, code: "unavailable" };
  }
}
