var __defProp = Object.defineProperty;
var __name = (target, value) => __defProp(target, "name", { value, configurable: true });

// worker/lib/http.ts
var JSON_HEADERS = { "content-type": "application/json; charset=utf-8" };
function json(data, status = 200, headers = {}) {
  return new Response(JSON.stringify(data), {
    status,
    headers: { ...JSON_HEADERS, "cache-control": "no-store", ...headers }
  });
}
__name(json, "json");
function fail(status, error, message, headers = {}) {
  return json({ ok: false, success: false, error, message: message ?? error }, status, headers);
}
__name(fail, "fail");
var PUBLIC_CORS = {
  "access-control-allow-origin": "*",
  "access-control-allow-methods": "GET, POST, OPTIONS",
  "access-control-allow-headers": "content-type",
  "access-control-max-age": "86400"
};
function parseCookies(req) {
  const out = {};
  const header = req.headers.get("cookie");
  if (!header) return out;
  for (const part of header.split(";")) {
    const i = part.indexOf("=");
    if (i < 0) continue;
    const k = part.slice(0, i).trim();
    const v = part.slice(i + 1).trim();
    if (k) {
      try {
        out[k] = decodeURIComponent(v);
      } catch {
        out[k] = v;
      }
    }
  }
  return out;
}
__name(parseCookies, "parseCookies");
function serializeCookie(name, value, o) {
  let s = `${name}=${encodeURIComponent(value)}; Path=${o.path ?? "/"}; HttpOnly; SameSite=Lax`;
  if (o.secure) s += "; Secure";
  if (o.maxAge !== void 0) s += `; Max-Age=${Math.max(0, Math.floor(o.maxAge))}`;
  return s;
}
__name(serializeCookie, "serializeCookie");
function clearCookie(name, secure, path = "/") {
  return serializeCookie(name, "", { maxAge: 0, path, secure });
}
__name(clearCookie, "clearCookie");
async function readJson(req, maxBytes = 64 * 1024) {
  const len = Number(req.headers.get("content-length") || 0);
  if (len > maxBytes) return null;
  try {
    const text2 = await req.text();
    if (text2.length > maxBytes) return null;
    const v = JSON.parse(text2);
    return v && typeof v === "object" ? v : null;
  } catch {
    return null;
  }
}
__name(readJson, "readJson");
function isSameSiteRequest(req, url) {
  const origin = req.headers.get("origin");
  if (origin) return origin === url.origin;
  const site = req.headers.get("sec-fetch-site");
  return site === "same-origin" || site === "none";
}
__name(isSameSiteRequest, "isSameSiteRequest");
function clientIp(req) {
  return req.headers.get("cf-connecting-ip") || "unknown";
}
__name(clientIp, "clientIp");
var buckets = /* @__PURE__ */ new Map();
function rateLimited(key2, limit, windowMs) {
  const now = Date.now();
  if (buckets.size > 5e3) {
    for (const [k, b2] of buckets) if (b2.reset < now) buckets.delete(k);
    if (buckets.size > 5e3) buckets.clear();
  }
  const b = buckets.get(key2);
  if (!b || b.reset < now) {
    buckets.set(key2, { n: 1, reset: now + windowMs });
    return false;
  }
  b.n += 1;
  return b.n > limit;
}
__name(rateLimited, "rateLimited");
function safeNextPath(v, fallback = "/account") {
  if (!v || !v.startsWith("/") || v.startsWith("//") || v.includes("\\") || v.includes("\n")) return fallback;
  return v;
}
__name(safeNextPath, "safeNextPath");
function b64encode(bytes) {
  let s = "";
  for (let i = 0; i < bytes.length; i++) s += String.fromCharCode(bytes[i]);
  return btoa(s);
}
__name(b64encode, "b64encode");
function b64decode(b64) {
  const bin = atob(b64.replace(/\s+/g, ""));
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}
__name(b64decode, "b64decode");
function b64url(bytes) {
  return b64encode(bytes).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}
__name(b64url, "b64url");
function hex(bytes) {
  return [...new Uint8Array(bytes)].map((b) => b.toString(16).padStart(2, "0")).join("");
}
__name(hex, "hex");

// worker/lib/supabase.ts
async function call(env, path, o = {}) {
  const headers = {
    apikey: env.SUPABASE_PUBLISHABLE_KEY,
    authorization: `Bearer ${o.token || env.SUPABASE_PUBLISHABLE_KEY}`,
    accept: "application/json",
    ...o.headers || {}
  };
  let body = o.rawBody;
  if (o.body !== void 0) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(o.body);
  }
  let res;
  try {
    res = await fetch(`${env.SUPABASE_URL}${path}`, { method: o.method || "GET", headers, body });
  } catch {
    return { ok: false, status: 502, data: null, headers: new Headers() };
  }
  let data = null;
  const text2 = await res.text();
  if (text2) {
    try {
      data = JSON.parse(text2);
    } catch {
      data = text2;
    }
  }
  return { ok: res.ok, status: res.status, data, headers: res.headers };
}
__name(call, "call");
var rest = /* @__PURE__ */ __name((env, path, o = {}) => call(env, `/rest/v1/${path}`, o), "rest");
var auth = /* @__PURE__ */ __name((env, path, o = {}) => call(env, `/auth/v1/${path}`, o), "auth");
var storage = /* @__PURE__ */ __name((env, path, o = {}) => call(env, `/storage/v1/${path}`, o), "storage");
async function count(env, table, filter, token) {
  const r = await rest(env, `${table}?select=id${filter ? `&${filter}` : ""}&limit=1`, {
    token,
    headers: { prefer: "count=exact" }
  });
  if (!r.ok) return null;
  const range = r.headers.get("content-range") || "";
  const total = Number(range.split("/")[1]);
  return Number.isFinite(total) ? total : null;
}
__name(count, "count");

// worker/lib/session.ts
var AT_COOKIE = "sb_at";
var RT_COOKIE = "sb_rt";
var REFRESH_MAX_AGE = 60 * 60 * 24 * 30;
var isSecure = /* @__PURE__ */ __name((url) => url.protocol === "https:", "isSecure");
function sessionCookies(s, url) {
  const secure = isSecure(url);
  return [
    serializeCookie(AT_COOKIE, s.access_token, { maxAge: Math.min(s.expires_in || 3600, 3600), secure }),
    serializeCookie(RT_COOKIE, s.refresh_token, { maxAge: REFRESH_MAX_AGE, secure, path: "/" })
  ];
}
__name(sessionCookies, "sessionCookies");
function clearSessionCookies(url) {
  const secure = isSecure(url);
  return [clearCookie(AT_COOKIE, secure), clearCookie(RT_COOKIE, secure)];
}
__name(clearSessionCookies, "clearSessionCookies");
var verified = /* @__PURE__ */ new Map();
async function verifyToken(env, token) {
  const hit = verified.get(token);
  if (hit && hit.until > Date.now()) return hit.user;
  const r = await auth(env, "user", { token });
  if (!r.ok || !r.data || !r.data.id) {
    verified.delete(token);
    return null;
  }
  if (verified.size > 500) verified.clear();
  verified.set(token, { user: r.data, until: Date.now() + 2e4 });
  return r.data;
}
__name(verifyToken, "verifyToken");
async function getSession(req, env, url) {
  const cookies = parseCookies(req);
  const at = cookies[AT_COOKIE];
  if (at) {
    const user2 = await verifyToken(env, at);
    if (user2) return { user: user2, token: at, setCookies: [] };
  }
  const rt = cookies[RT_COOKIE];
  if (!rt) return null;
  const r = await auth(env, "token?grant_type=refresh_token", { method: "POST", body: { refresh_token: rt } });
  if (!r.ok || !r.data || !r.data.access_token) return null;
  const user = r.data.user ?? await verifyToken(env, r.data.access_token);
  if (!user) return null;
  return { user, token: r.data.access_token, setCookies: sessionCookies(r.data, url) };
}
__name(getSession, "getSession");
async function getBearerSession(req, env) {
  const h = req.headers.get("authorization") || "";
  const m = /^Bearer\s+([A-Za-z0-9._-]{20,4096})$/.exec(h);
  if (!m) return null;
  const user = await verifyToken(env, m[1]);
  return user ? { user, token: m[1], setCookies: [] } : null;
}
__name(getBearerSession, "getBearerSession");
function adminEmails(env) {
  return (env.ADMIN_EMAILS || "").split(",").map((s) => s.trim().toLowerCase()).filter(Boolean);
}
__name(adminEmails, "adminEmails");
function isAdmin(env, user) {
  const email2 = (user.email || "").toLowerCase();
  const confirmed = Boolean(user.email_confirmed_at || user.confirmed_at);
  return Boolean(email2) && confirmed && adminEmails(env).includes(email2);
}
__name(isAdmin, "isAdmin");
function publicUser(env, user) {
  const meta = user.user_metadata || {};
  const str2 = /* @__PURE__ */ __name((v) => typeof v === "string" && v ? v.slice(0, 200) : null, "str");
  const avatar = str2(meta.avatar_url) || str2(meta.picture);
  return {
    id: user.id,
    email: user.email || "",
    name: str2(meta.full_name) || str2(meta.name),
    avatarUrl: avatar && avatar.startsWith("https://") ? avatar : null,
    isAdmin: isAdmin(env, user)
  };
}
__name(publicUser, "publicUser");

// worker/lib/semver.ts
var VERSION_RE = /^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$/;
function isVersion(v) {
  return typeof v === "string" && v.length <= 40 && VERSION_RE.test(v);
}
__name(isVersion, "isVersion");
function cmpVersion(a, b) {
  const [aCore, aPre = ""] = a.split(/-(.+)/);
  const [bCore, bPre = ""] = b.split(/-(.+)/);
  const pa = aCore.split(".").map((n) => parseInt(n, 10) || 0);
  const pb = bCore.split(".").map((n) => parseInt(n, 10) || 0);
  for (let i = 0; i < 3; i++) {
    const d = (pa[i] || 0) - (pb[i] || 0);
    if (d !== 0) return d < 0 ? -1 : 1;
  }
  if (aPre === bPre) return 0;
  if (!aPre) return 1;
  if (!bPre) return -1;
  return aPre < bPre ? -1 : 1;
}
__name(cmpVersion, "cmpVersion");
var isNewer = /* @__PURE__ */ __name((remote, local) => cmpVersion(remote, local) > 0, "isNewer");
function inRange(app, min, max) {
  if (min && cmpVersion(app, min) < 0) return false;
  if (max && cmpVersion(app, max) > 0) return false;
  return true;
}
__name(inRange, "inRange");
async function rolloutBucket(installId, salt) {
  const data = new TextEncoder().encode(`${salt}:${installId}`);
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", data));
  const n = (digest[0] << 24 | digest[1] << 16 | digest[2] << 8 | digest[3]) >>> 0;
  return n % 100;
}
__name(rolloutBucket, "rolloutBucket");
async function inRollout(percent, installId, salt) {
  if (percent >= 100) return true;
  if (percent <= 0 || !installId) return false;
  return await rolloutBucket(installId, salt) < percent;
}
__name(inRollout, "inRollout");

// worker/lib/plan-config.ts
var isObj = /* @__PURE__ */ __name((v) => Boolean(v) && typeof v === "object" && !Array.isArray(v), "isObj");
var PAYMENT_METHODS = [
  { id: "card", label: "Card" },
  { id: "jazzcash", label: "JazzCash" },
  { id: "bank_transfer", label: "Bank Transfer" },
  { id: "crypto_usdt", label: "Crypto USDT" },
  { id: "binance_pay", label: "Binance Pay" },
  { id: "redotpay", label: "RedotPay" }
];
var SECRET_KEY = /secret|token|password|passwd|api[_-]?key|private|service[_-]?role|authorization|credential/i;
var text = /* @__PURE__ */ __name((v, max) => typeof v === "string" ? v.trim().slice(0, max) : "", "text");
var httpsUrl = /* @__PURE__ */ __name((v) => {
  const s = text(v, 2048);
  if (!s) return "";
  try {
    return new URL(s).protocol === "https:" ? s : "";
  } catch {
    return "";
  }
}, "httpsUrl");
var email = /* @__PURE__ */ __name((v) => {
  const s = text(v, 320);
  return /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(s) ? s : "";
}, "email");
function scrub(v, depth = 0) {
  if (depth > 6) return void 0;
  if (Array.isArray(v)) return v.slice(0, 100).map((x) => scrub(x, depth + 1));
  if (isObj(v)) {
    const out = {};
    for (const [k, x] of Object.entries(v)) if (!SECRET_KEY.test(k)) out[k] = scrub(x, depth + 1);
    return out;
  }
  return v;
}
__name(scrub, "scrub");
function normalizeStored(input) {
  const src = isObj(input) ? input : {};
  const p = isObj(src.plan) ? src.plan : {};
  const pay = isObj(src.payments) ? src.payments : {};
  const rawMethods = Array.isArray(pay.methods) ? pay.methods : [];
  const methods = PAYMENT_METHODS.map((m) => {
    const r = rawMethods.find((x) => isObj(x) && x.id === m.id);
    return {
      id: m.id,
      enabled: r?.enabled === true,
      label: text(r?.label, 60) || m.label,
      checkoutUrl: httpsUrl(r?.checkoutUrl),
      note: text(r?.note, 600)
    };
  });
  const price = typeof p.price === "number" && Number.isFinite(p.price) ? p.price : text(p.price, 40);
  return {
    plan: {
      name: text(p.name, 80),
      price,
      currency: text(p.currency, 12),
      features: (Array.isArray(p.features) ? p.features : []).map((f) => text(f, 200)).filter(Boolean).slice(0, 30),
      badge: text(p.badge, 40),
      description: text(p.description, 600)
    },
    payments: { checkoutUrl: httpsUrl(pay.checkoutUrl), methods },
    supportEmail: email(src.supportEmail)
  };
}
__name(normalizeStored, "normalizeStored");
function publicShape(config) {
  const s = normalizeStored(config);
  const plan = {};
  for (const [k, v] of Object.entries(s.plan)) {
    if (Array.isArray(v) ? v.length : v !== "") plan[k] = v;
  }
  const enabled = s.payments.methods.filter((m) => m.enabled === true).map((m) => {
    const o = { id: m.id, label: m.label };
    if (m.checkoutUrl) o.checkoutUrl = m.checkoutUrl;
    if (m.note) o.note = m.note;
    return o;
  });
  const payments = { enabled };
  if (s.payments.checkoutUrl) payments.checkoutUrl = s.payments.checkoutUrl;
  const out = { plan, payments };
  if (s.supportEmail) out.supportEmail = s.supportEmail;
  return out;
}
__name(publicShape, "publicShape");

// worker/routes/admin.ts
var MAX_UPLOAD = 40 * 1024 * 1024;
var isObj2 = /* @__PURE__ */ __name((v) => Boolean(v) && typeof v === "object" && !Array.isArray(v), "isObj");
var strField = /* @__PURE__ */ __name((v, max) => typeof v === "string" ? v.trim().slice(0, max) : null, "strField");
var httpsUrl2 = /* @__PURE__ */ __name((v) => {
  if (typeof v !== "string") return null;
  const s = v.trim();
  try {
    return new URL(s).protocol === "https:" && s.length <= 2048 ? s : null;
  } catch {
    return null;
  }
}, "httpsUrl");
var pct = /* @__PURE__ */ __name((v) => {
  const n = Number(v);
  return Number.isInteger(n) && n >= 0 && n <= 100 ? n : null;
}, "pct");
var UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
var ValidationError = class extends Error {
  static {
    __name(this, "ValidationError");
  }
};
function need(v, msg) {
  if (v === null || v === void 0 || v === "") throw new ValidationError(msg);
  return v;
}
__name(need, "need");
function releaseRow(b, partial) {
  const row = {};
  const has = /* @__PURE__ */ __name((k) => b[k] !== void 0, "has");
  if (!partial || has("version")) {
    const v = strField(b.version, 40);
    if (!isVersion(v)) throw new ValidationError("Version must look like 1.2.3 (optionally -beta.1).");
    row.version = v;
  }
  if (has("platform")) row.platform = need(["win32", "darwin", "linux"].includes(String(b.platform)) ? b.platform : null, "Unknown platform.");
  if (has("channel")) row.channel = need(["stable", "beta"].includes(String(b.channel)) ? b.channel : null, "Unknown channel.");
  if (has("notes")) row.notes = strField(b.notes, 2e4) ?? "";
  if (!partial || has("download_url")) row.download_url = need(httpsUrl2(b.download_url), "Download URL must be an https:// link (e.g. a GitHub release asset).");
  if (has("release_page_url")) row.release_page_url = b.release_page_url ? need(httpsUrl2(b.release_page_url), "Release page URL must be https://.") : null;
  if (has("file_name")) row.file_name = strField(b.file_name, 200) || null;
  if (has("size_bytes")) row.size_bytes = b.size_bytes === null || b.size_bytes === "" ? null : need(Number.isFinite(Number(b.size_bytes)) && Number(b.size_bytes) >= 0 ? Math.floor(Number(b.size_bytes)) : null, "Invalid size.");
  if (has("sha256")) {
    const s = b.sha256 === null || b.sha256 === "" ? null : String(b.sha256).trim().toLowerCase();
    if (s !== null && !/^[0-9a-f]{64}$/.test(s)) throw new ValidationError("SHA-256 must be 64 hex characters.");
    row.sha256 = s;
  }
  if (has("mandatory")) row.mandatory = b.mandatory === true;
  if (has("min_supported_version")) {
    const m = b.min_supported_version === null || b.min_supported_version === "" ? null : strField(b.min_supported_version, 40);
    if (m !== null && !isVersion(m)) throw new ValidationError("Minimum supported version must look like 1.2.3.");
    row.min_supported_version = m;
  }
  if (has("rollout_percent")) row.rollout_percent = need(pct(b.rollout_percent), "Rollout must be a whole number 0-100.");
  if (has("published")) row.published = b.published === true;
  return row;
}
__name(releaseRow, "releaseRow");
function dynamicRow(b, partial) {
  const row = {};
  const has = /* @__PURE__ */ __name((k) => b[k] !== void 0, "has");
  if (!partial || has("version")) {
    const v = strField(b.version, 40);
    if (!isVersion(v)) throw new ValidationError("Patch version must look like 1.2.3.");
    row.version = v;
  }
  if (has("channel")) row.channel = need(["stable", "beta"].includes(String(b.channel)) ? b.channel : null, "Unknown channel.");
  if (has("patch_kind")) row.patch_kind = need(["ui-bundle", "js-patch"].includes(String(b.patch_kind)) ? b.patch_kind : null, "Unknown patch kind.");
  if (!partial || has("target_min_app")) {
    const v = strField(b.target_min_app, 40);
    if (!isVersion(v)) throw new ValidationError("Minimum app version must look like 1.0.0.");
    row.target_min_app = v;
  }
  if (has("target_max_app")) {
    const v = b.target_max_app === null || b.target_max_app === "" ? null : strField(b.target_max_app, 40);
    if (v !== null && !isVersion(v)) throw new ValidationError("Maximum app version must look like 1.0.9.");
    row.target_max_app = v;
  }
  if (has("bundle_path")) row.bundle_path = b.bundle_path ? need(/^[A-Za-z0-9][A-Za-z0-9._\-/]{0,299}$/.test(String(b.bundle_path)) && !String(b.bundle_path).includes("..") ? String(b.bundle_path) : null, "Invalid bundle path.") : null;
  if (has("bundle_url")) row.bundle_url = b.bundle_url ? need(httpsUrl2(b.bundle_url), "Bundle URL must be https://.") : null;
  if (!partial || has("sha256")) {
    const s = String(b.sha256 || "").trim().toLowerCase();
    if (!/^[0-9a-f]{64}$/.test(s)) throw new ValidationError("SHA-256 must be 64 hex characters.");
    row.sha256 = s;
  }
  if (has("size_bytes")) row.size_bytes = b.size_bytes === null || b.size_bytes === "" ? null : Math.max(0, Math.floor(Number(b.size_bytes)) || 0);
  if (has("notes")) row.notes = strField(b.notes, 2e4) ?? "";
  if (has("rollout_percent")) row.rollout_percent = need(pct(b.rollout_percent), "Rollout must be a whole number 0-100.");
  if (has("enabled")) row.enabled = b.enabled === true;
  if (has("kill_switch")) row.kill_switch = b.kill_switch === true;
  if (!partial && !row.bundle_path && !row.bundle_url) throw new ValidationError("Upload a bundle or give a bundle URL.");
  return row;
}
__name(dynamicRow, "dynamicRow");
function dbError(r) {
  const d = isObj2(r.data) ? r.data : {};
  const code = String(d.code || "");
  const raw = String(d.message || "Database error");
  let message = raw;
  if (code === "23505") message = "That version already exists for this platform/channel.";
  else if (code === "23514") message = /published_needs_sha/.test(raw) ? "A published release needs its SHA-256 checksum." : `Rejected by a database check: ${raw}`;
  else if (code === "PGRST205" || code === "42P01") message = "A database table is missing. Apply the SQL migrations first (see supabase/SCHEMA.md).";
  else if (code === "PGRST202" || code === "42883") message = "NOT_SET_UP: a database function is missing. Paste supabase/migrations/20261205200000_admin_panel_rpcs.sql into the Supabase SQL editor.";
  else if (r.status === 401 || r.status === 403 || code === "42501") message = "The database refused this action (RLS). Is the admin row present and your email confirmed?";
  return fail(r.status >= 400 && r.status < 500 ? r.status === 401 ? 403 : r.status : 502, code || "db_error", message);
}
__name(dbError, "dbError");
async function audit(env, s, action, targetType, targetId, before, after) {
  await rest(env, "admin_audit_log", {
    method: "POST",
    token: s.token,
    headers: { prefer: "return=minimal" },
    body: {
      admin_email: s.user.email,
      admin_user_id: s.user.id,
      action,
      target_type: targetType,
      target_id: targetId,
      before_json: before ?? null,
      after_json: after ?? null
    }
  });
}
__name(audit, "audit");
var one = /* @__PURE__ */ __name((d) => Array.isArray(d) && isObj2(d[0]) ? d[0] : null, "one");
async function crud(env, s, req, table, id, label, mapRow, order) {
  if (req.method === "GET" && !id) {
    const r = await rest(env, `${table}?select=*&order=${order}&limit=300`, { token: s.token });
    return r.ok ? json({ ok: true, items: r.data }) : dbError(r);
  }
  if (req.method === "POST" && !id) {
    const body = await readJson(req);
    if (!body) return fail(400, "bad_request", "Invalid body.");
    const row = mapRow(body, false);
    row.created_by = s.user.email;
    if (row.published === true || row.enabled === true) row.published_at = (/* @__PURE__ */ new Date()).toISOString();
    const r = await rest(env, table, { method: "POST", token: s.token, body: row, headers: { prefer: "return=representation" } });
    if (!r.ok) return dbError(r);
    const created = one(r.data);
    await audit(env, s, `${label}.create`, table, String(created?.id ?? ""), null, created);
    return json({ ok: true, item: created }, 201);
  }
  if (id && !UUID_RE.test(id)) return fail(400, "bad_request", "Bad id.");
  const before = await rest(env, `${table}?id=eq.${id}&select=*&limit=1`, { token: s.token });
  if (!before.ok) return dbError(before);
  const prev = one(before.data);
  if (!prev) return fail(404, "not_found", "Not found.");
  if (req.method === "PATCH") {
    const body = await readJson(req);
    if (!body) return fail(400, "bad_request", "Invalid body.");
    const row = mapRow(body, true);
    if (!Object.keys(row).length) return fail(400, "bad_request", "Nothing to change.");
    if (table === "dynamic_updates" && row.kill_switch === true) row.enabled = false;
    if ((row.published === true || row.enabled === true) && !prev.published_at) row.published_at = (/* @__PURE__ */ new Date()).toISOString();
    if (table === "dynamic_updates" && row.enabled === true && prev.kill_switch === true && row.kill_switch === void 0) {
      return fail(409, "killed", "This patch was killed. Restore it first (clear the kill switch) or publish a new version.");
    }
    const r = await rest(env, `${table}?id=eq.${id}`, { method: "PATCH", token: s.token, body: row, headers: { prefer: "return=representation" } });
    if (!r.ok) return dbError(r);
    const after = one(r.data);
    const action = row.kill_switch === true ? `${label}.kill` : `${label}.update`;
    await audit(env, s, action, table, id, prev, after);
    return json({ ok: true, item: after });
  }
  if (req.method === "DELETE") {
    if (prev.published_at && (prev.published === true || prev.enabled === true)) {
      return fail(409, "still_live", "Unpublish / disable it first, then delete.");
    }
    const r = await rest(env, `${table}?id=eq.${id}`, { method: "DELETE", token: s.token, headers: { prefer: "return=minimal" } });
    if (!r.ok) return dbError(r);
    await audit(env, s, `${label}.delete`, table, id, prev, null);
    return json({ ok: true });
  }
  return fail(405, "method_not_allowed");
}
__name(crud, "crud");
async function upload(env, s, req, url) {
  const version = url.searchParams.get("version") || "";
  const channel = url.searchParams.get("channel") || "stable";
  const name = (url.searchParams.get("name") || "bundle.zip").replace(/[^A-Za-z0-9._-]/g, "_").slice(0, 100) || "bundle.zip";
  if (!isVersion(version)) return fail(400, "bad_request", "Set the patch version first (e.g. 1.0.3).");
  if (!["stable", "beta"].includes(channel)) return fail(400, "bad_request", "Unknown channel.");
  const declared = Number(req.headers.get("content-length") || 0);
  if (declared > MAX_UPLOAD) return fail(413, "too_large", "Bundle is larger than 40 MB.");
  const buf = await req.arrayBuffer();
  if (!buf.byteLength) return fail(400, "bad_request", "Empty file.");
  if (buf.byteLength > MAX_UPLOAD) return fail(413, "too_large", "Bundle is larger than 40 MB.");
  const sha256 = hex(await crypto.subtle.digest("SHA-256", buf));
  const path = `${channel}/${version}/${name}`;
  const mime = name.endsWith(".zip") ? "application/zip" : name.endsWith(".js") ? "application/javascript" : "application/octet-stream";
  const r = await storage(env, `object/app-updates/${path.split("/").map(encodeURIComponent).join("/")}`, {
    method: "POST",
    token: s.token,
    rawBody: buf,
    headers: { "content-type": mime, "cache-control": "max-age=3600" }
  });
  if (!r.ok) {
    const msg = isObj2(r.data) ? String(r.data.message || r.data.error || "") : "";
    if (r.status === 409 || /exists|duplicate/i.test(msg)) return fail(409, "exists", "A file with this version/name already exists. Use a new version (bundles are immutable).");
    if (/bucket not found/i.test(msg)) return fail(502, "no_bucket", 'Storage bucket "app-updates" is missing. Apply the SQL migrations first.');
    return fail(r.status >= 400 && r.status < 500 ? 403 : 502, "upload_failed", msg || "Upload failed.");
  }
  await audit(env, s, "dynamic.upload", "storage", path, null, { sha256, sizeBytes: buf.byteLength });
  return json({ ok: true, bundle_path: path, sha256, size_bytes: buf.byteLength });
}
__name(upload, "upload");
async function overview(env, s) {
  const since = new Date(Date.now() - 7 * 864e5).toISOString();
  const [rel, relPub, dyn, dynOn, fbNew, entActive, opens, latest, stats] = await Promise.all([
    count(env, "releases", "", s.token),
    count(env, "releases", "published=eq.true", s.token),
    count(env, "dynamic_updates", "", s.token),
    count(env, "dynamic_updates", "enabled=eq.true&kill_switch=eq.false", s.token),
    count(env, "feedback", "status=in.(new,in_progress)", s.token),
    count(env, "entitlements", "status=in.(active,trialing,lifetime)", s.token),
    count(env, "app_open_events", `opened_at=gte.${encodeURIComponent(since)}`, s.token),
    rest(env, "releases?published=eq.true&platform=eq.win32&channel=eq.stable&select=version&limit=100", { token: s.token }),
    rest(env, "rpc/admin_overview_stats", { method: "POST", token: s.token, body: {} })
  ]);
  const versions = (latest.ok && Array.isArray(latest.data) ? latest.data : []).map((x) => x.version).sort(cmpVersion);
  return json({
    ok: true,
    releases: { total: rel, published: relPub, latestStable: versions.length ? versions[versions.length - 1] : null },
    dynamic: { total: dyn, live: dynOn },
    feedbackNew: fbNew,
    activeEntitlements: entActive,
    appOpens7d: opens,
    stats: stats.ok && isObj2(stats.data) ? stats.data : null,
    statsMissing: !stats.ok
  });
}
__name(overview, "overview");
async function users(env, s, url) {
  const q = (url.searchParams.get("q") || "").replace(/[*,()%\\"'_]/g, "").trim().slice(0, 100);
  const rpc = await rest(env, "rpc/admin_list_users", { method: "POST", token: s.token, body: { p_q: q || null, p_limit: 100, p_offset: 0 } });
  if (rpc.ok && Array.isArray(rpc.data)) return json({ ok: true, rich: true, users: rpc.data.map((u) => ({ ...u, entitlement: { plan: u.plan, status: u.status, period_end: u.period_end } })) });
  const filter = q ? `&email=ilike.*${encodeURIComponent(q)}*` : "";
  const p = await rest(env, `profiles?select=id,email,display_name,created_at&order=created_at.desc&limit=100${filter}`, { token: s.token });
  if (!p.ok) return dbError(p);
  const list = Array.isArray(p.data) ? p.data : [];
  const ids = list.map((u) => String(u.id)).filter((i) => UUID_RE.test(i));
  let ents = [];
  if (ids.length) {
    const e = await rest(env, `entitlements?user_id=in.(${ids.join(",")})&select=user_id,plan,status,period_end,updated_at`, { token: s.token });
    if (e.ok && Array.isArray(e.data)) ents = e.data;
  }
  return json({ ok: true, rich: false, users: list.map((u) => ({ ...u, entitlement: ents.find((x) => x.user_id === u.id) ?? null })) });
}
__name(users, "users");
async function userLicenses(env, s, userId) {
  if (!UUID_RE.test(userId)) return fail(400, "bad_request", "Bad user id.");
  const r = await rest(env, `license_keys?user_id=eq.${userId}&select=id,key_hint,status,plan,note,email,customer_email,device_name,device_id,bound_device_id,duration_days,expires_at,activated_at,revoked_at,created_at&order=created_at.desc&limit=50`, { token: s.token });
  return r.ok ? json({ ok: true, items: r.data }, 200, { "cache-control": "no-store" }) : dbError(r);
}
__name(userLicenses, "userLicenses");
async function setEntitlement(env, s, req, userId) {
  if (!UUID_RE.test(userId)) return fail(400, "bad_request", "Bad user id.");
  const b = await readJson(req);
  if (!b) return fail(400, "bad_request", "Invalid body.");
  const plan = typeof b.plan === "string" && /^[a-z0-9_-]{1,32}$/.test(b.plan) ? b.plan : null;
  const status = ["active", "trialing", "lifetime", "canceled", "expired", "revoked", "none"].includes(String(b.status)) ? String(b.status) : null;
  if (!plan || !status) return fail(400, "bad_request", "Plan and status are required.");
  let periodEnd = null;
  if (b.period_end) {
    const t = Date.parse(String(b.period_end));
    if (Number.isNaN(t)) return fail(400, "bad_request", "Invalid period end date.");
    periodEnd = new Date(t).toISOString();
  }
  const prev = await rest(env, `entitlements?user_id=eq.${userId}&select=*&limit=1`, { token: s.token });
  if (!prev.ok) return dbError(prev);
  const before = one(prev.data);
  const row = { plan, status, period_end: periodEnd, updated_at: (/* @__PURE__ */ new Date()).toISOString() };
  const r = before ? await rest(env, `entitlements?user_id=eq.${userId}`, { method: "PATCH", token: s.token, body: row, headers: { prefer: "return=representation" } }) : await rest(env, "entitlements", { method: "POST", token: s.token, body: { user_id: userId, ...row }, headers: { prefer: "return=representation" } });
  if (!r.ok) return dbError(r);
  await audit(env, s, "entitlement.set", "entitlements", userId, before, one(r.data));
  return json({ ok: true, entitlement: one(r.data) });
}
__name(setEntitlement, "setEntitlement");
async function settings(env, s, req) {
  if (req.method === "GET") {
    const r2 = await rest(env, "update_settings?select=*&id=eq.1&limit=1", { token: s.token });
    return r2.ok ? json({ ok: true, settings: one(r2.data) }) : dbError(r2);
  }
  if (req.method !== "PATCH") return fail(405, "method_not_allowed");
  const b = await readJson(req);
  if (!b) return fail(400, "bad_request", "Invalid body.");
  const row = { updated_at: (/* @__PURE__ */ new Date()).toISOString(), updated_by: s.user.email };
  if (b.exe_updates_enabled !== void 0) row.exe_updates_enabled = b.exe_updates_enabled === true;
  if (b.dynamic_updates_enabled !== void 0) row.dynamic_updates_enabled = b.dynamic_updates_enabled === true;
  if (b.message !== void 0) row.message = b.message ? strField(b.message, 500) : null;
  const before = await rest(env, "update_settings?select=*&id=eq.1&limit=1", { token: s.token });
  const r = await rest(env, "update_settings?id=eq.1", { method: "PATCH", token: s.token, body: row, headers: { prefer: "return=representation" } });
  if (!r.ok) return dbError(r);
  await audit(env, s, "settings.update", "update_settings", "1", one(before.data), one(r.data));
  return json({ ok: true, settings: one(r.data) });
}
__name(settings, "settings");
async function planConfig(env, s, req) {
  const read = await rest(env, "payment_config?select=payload&id=eq.default&limit=1", { token: s.token });
  if (!read.ok) return dbError(read);
  const row = Array.isArray(read.data) ? read.data[0] ?? null : null;
  const payload = isObj2(row?.payload) ? row.payload : {};
  if (req.method === "GET") return json({ ok: true, config: normalizeStored(payload), methodsKnown: true });
  if (req.method !== "PUT") return fail(405, "method_not_allowed");
  const b = await readJson(req, 64 * 1024);
  if (!b) return fail(400, "bad_request", "Invalid body.");
  const next = normalizeStored(b);
  const price = next.plan.price;
  if (price !== "" && !(typeof price === "number") && !/^\d+(\.\d{1,2})?$/.test(String(price))) throw new ValidationError("Price must be a number like 49 or 49.99.");
  if (typeof b.supportEmail === "string" && b.supportEmail.trim() && !next.supportEmail) throw new ValidationError("Support email is not valid.");
  const merged = { ...payload, plan: next.plan, payments: next.payments, supportEmail: next.supportEmail };
  const r = row ? await rest(env, "payment_config?id=eq.default", { method: "PATCH", token: s.token, body: { payload: merged }, headers: { prefer: "return=representation" } }) : await rest(env, "payment_config", { method: "POST", token: s.token, body: { id: "default", payload: merged }, headers: { prefer: "return=representation" } });
  if (!r.ok) return dbError(r);
  await audit(
    env,
    s,
    "plan_config.update",
    "payment_config",
    "default",
    { plan: payload.plan ?? null, payments: payload.payments ?? null, supportEmail: payload.supportEmail ?? null },
    { plan: merged.plan, payments: merged.payments, supportEmail: merged.supportEmail }
  );
  return json({ ok: true, config: normalizeStored(merged) });
}
__name(planConfig, "planConfig");
function noHashes(v) {
  if (Array.isArray(v)) return v.map(noHashes);
  if (isObj2(v)) {
    const o = {};
    for (const [k, x] of Object.entries(v)) if (!/hash|secret|salt/i.test(k)) o[k] = noHashes(x);
    return o;
  }
  return v;
}
__name(noHashes, "noHashes");
var LICENSE_ID_RE = /^([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|\d{1,18})$/i;
async function licensesAdmin(env, s, req, id, sub) {
  const noStore = { "cache-control": "no-store" };
  if (!id) {
    if (req.method === "GET") {
      const r3 = await rest(env, "rpc/admin_list_licenses", { method: "POST", token: s.token, body: {} });
      return r3.ok ? json({ ok: true, items: noHashes(Array.isArray(r3.data) ? r3.data : []) }, 200, noStore) : dbError(r3);
    }
    if (req.method !== "POST") return fail(405, "method_not_allowed");
    const b = await readJson(req, 8 * 1024);
    if (!b) return fail(400, "bad_request", "Invalid body.");
    const n = Number(b.count);
    if (!Number.isInteger(n) || n < 1 || n > 100) throw new ValidationError("Count must be a whole number from 1 to 100.");
    const plan = need(strField(b.plan, 40), "Plan is required.");
    if (!["monthly", "yearly", "lifetime"].includes(plan)) throw new ValidationError("Plan must be monthly, yearly or lifetime.");
    const note = strField(b.note, 300) || null;
    const email2 = strField(b.email, 320) || null;
    if (email2 && !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email2)) throw new ValidationError("Customer email is not valid.");
    const deviceId = strField(b.deviceId, 128) || null;
    if (deviceId && !/^[A-Za-z0-9][A-Za-z0-9._:-]{5,127}$/.test(deviceId)) throw new ValidationError("Device ID format is not valid (6-128 letters, numbers, . _ : -).");
    if (deviceId && n !== 1) throw new ValidationError("A device-bound key must be created one at a time.");
    let durationDays = null;
    if (b.durationDays !== null && b.durationDays !== void 0 && b.durationDays !== "") {
      durationDays = Number(b.durationDays);
      if (!Number.isInteger(durationDays) || durationDays < 1 || durationDays > 3650) throw new ValidationError("Duration must be 1-3650 days, or Lifetime.");
    }
    const r2 = await rest(env, "rpc/admin_create_license_keys", {
      method: "POST",
      token: s.token,
      body: { p_count: n, p_plan: plan, p_note: note, p_device_id: deviceId, p_email: email2, p_duration_days: durationDays }
    });
    if (!r2.ok) return dbError(r2);
    await audit(env, s, "license.create", "license_keys", null, null, { count: n, plan, note, deviceId, email: email2, durationDays });
    return json({ ok: true, keys: noHashes(r2.data), shownOnce: true }, 200, noStore);
  }
  if (!LICENSE_ID_RE.test(id)) return fail(400, "bad_request", "Invalid license id.");
  if (req.method !== "POST") return fail(405, "method_not_allowed");
  if (sub === "extend") {
    const b = await readJson(req, 1024);
    const days = Number(b?.days);
    if (!Number.isInteger(days) || days < 1 || days > 3650) throw new ValidationError("Days must be a whole number from 1 to 3650.");
    const r2 = await rest(env, "rpc/admin_extend_license", { method: "POST", token: s.token, body: { p_id: id, p_days: days } });
    if (!r2.ok) return dbError(r2);
    const o = one(Array.isArray(r2.data) ? r2.data : [r2.data]) ?? (isObj2(r2.data) ? r2.data : {});
    if (o.ok === false) {
      const msg = { lifetime: "This is a lifetime key; there is nothing to extend.", revoked: "Revoked keys cannot be extended.", not_found: "License not found.", user_has_other_license: "The user already has another active license." };
      return fail(409, String(o.code || "extend_failed"), msg[String(o.code)] || "Could not extend this license.");
    }
    return json({ ok: true, result: noHashes(o) }, 200, noStore);
  }
  const rpc = sub === "revoke" ? "admin_revoke_license" : sub === "reset-device" ? "admin_reset_license_device" : null;
  if (!rpc) return fail(404, "not_found", "Unknown license action.");
  const r = await rest(env, `rpc/${rpc}`, { method: "POST", token: s.token, body: { p_id: /^\d+$/.test(id) ? Number(id) : id } });
  if (!r.ok) return dbError(r);
  await audit(env, s, sub === "revoke" ? "license.revoke" : "license.reset_device", "license_keys", id, null, null);
  return json({ ok: true, result: noHashes(r.data) }, 200, noStore);
}
__name(licensesAdmin, "licensesAdmin");
async function feedbackAdmin(env, s, req, id) {
  if (req.method === "GET") {
    const r = await rest(env, "feedback?select=*&order=created_at.desc&limit=100", { token: s.token });
    return r.ok ? json({ ok: true, items: r.data }) : dbError(r);
  }
  if (req.method === "PATCH" && id && UUID_RE.test(id)) {
    const b = await readJson(req);
    if (!b) return fail(400, "bad_request", "Invalid body.");
    const row = {};
    if (b.status !== void 0) {
      if (!["new", "in_progress", "resolved", "spam"].includes(String(b.status))) return fail(400, "bad_request", "Unknown status.");
      row.status = b.status;
    }
    if (b.admin_notes !== void 0) row.admin_notes = b.admin_notes ? strField(b.admin_notes, 5e3) : null;
    if (!Object.keys(row).length) return fail(400, "bad_request", "Nothing to change.");
    const r = await rest(env, `feedback?id=eq.${id}`, { method: "PATCH", token: s.token, body: row, headers: { prefer: "return=representation" } });
    if (!r.ok) return dbError(r);
    await audit(env, s, "feedback.update", "feedback", id, null, row);
    return json({ ok: true, item: one(r.data) });
  }
  return fail(405, "method_not_allowed");
}
__name(feedbackAdmin, "feedbackAdmin");
var PLAN_DEFAULTS = [
  { code: "monthly", name: "Fonix Monthly", months: 1, durationDays: 30, priceUsd: 0, pricePkr: 0 },
  { code: "yearly", name: "Fonix Yearly", months: 12, durationDays: 365, priceUsd: 0, pricePkr: 0 },
  { code: "lifetime", name: "Fonix Lifetime", months: 0, durationDays: null, priceUsd: 0, pricePkr: 0 }
];
var num = /* @__PURE__ */ __name((v) => typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : typeof v === "string" && /^\d+(\.\d{1,2})?$/.test(v.trim()) ? Number(v) : 0, "num");
function normalizePlans(input) {
  const list = Array.isArray(input) ? input.filter(isObj2) : [];
  return PLAN_DEFAULTS.map((d) => {
    const r = list.find((x) => x.code === d.code) ?? {};
    const dd = d.code === "lifetime" ? null : (() => {
      const n = Number(r.durationDays);
      return Number.isInteger(n) && n >= 1 && n <= 3650 ? n : d.durationDays;
    })();
    return {
      code: d.code,
      name: strField(r.name, 80) || d.name,
      badge: strField(r.badge, 40) || "",
      description: strField(r.description, 300) || "",
      features: (Array.isArray(r.features) ? r.features : []).map((f) => strField(f, 140)).filter(Boolean).slice(0, 12),
      enabled: r.enabled === void 0 ? true : r.enabled === true,
      months: d.months,
      durationDays: dd,
      priceUsd: num(r.priceUsd),
      pricePkr: num(r.pricePkr)
    };
  });
}
__name(normalizePlans, "normalizePlans");
async function plansAdmin(env, s, req) {
  const read = await rest(env, "payment_config?select=payload&id=eq.default&limit=1", { token: s.token });
  if (!read.ok) return dbError(read);
  const row = Array.isArray(read.data) ? read.data[0] ?? null : null;
  const payload = isObj2(row?.payload) ? row.payload : {};
  const support = isObj2(payload.support) ? payload.support : {};
  const view = /* @__PURE__ */ __name((p) => ({ plans: normalizePlans(p.plans), supportEmail: strField((isObj2(p.support) ? p.support.email : "") || p.supportEmail, 320) || "", whatsapp: strField(isObj2(p.support) ? p.support.whatsapp : "", 40) || "" }), "view");
  if (req.method === "GET") return json({ ok: true, ...view(payload), hadCloud: Array.isArray(payload.plans) && payload.plans.some((x) => isObj2(x) && !["monthly", "yearly", "lifetime"].includes(String(x.code)) || isObj2(x) && /cloud/i.test(String(x.name || ""))) });
  if (req.method !== "PUT") return fail(405, "method_not_allowed");
  const b = await readJson(req, 64 * 1024);
  if (!b) return fail(400, "bad_request", "Invalid body.");
  const plans = normalizePlans(b.plans);
  for (const p of plans) {
    const raw = Array.isArray(b.plans) ? b.plans.find((x) => isObj2(x) && x.code === p.code) : null;
    if (raw && raw.durationDays !== void 0 && raw.durationDays !== null && raw.durationDays !== "" && p.code !== "lifetime") {
      const n = Number(raw.durationDays);
      if (!Number.isInteger(n) || n < 1 || n > 3650) throw new ValidationError(`${p.name}: duration must be 1-3650 days.`);
    }
    if (raw && (raw.priceUsd !== void 0 && raw.priceUsd !== "" && num(raw.priceUsd) !== Number(raw.priceUsd) || raw.pricePkr !== void 0 && raw.pricePkr !== "" && num(raw.pricePkr) !== Number(raw.pricePkr))) {
      throw new ValidationError(`${p.name}: prices must be numbers like 9 or 9.99.`);
    }
  }
  if (!plans.some((p) => p.enabled === true)) throw new ValidationError("Keep at least one plan enabled.");
  const mail = typeof b.supportEmail === "string" ? b.supportEmail.trim() : "";
  if (mail && !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(mail)) throw new ValidationError("Support email is not valid.");
  const wa = strField(b.whatsapp, 40) || "";
  if (wa && !/^[+\d][\d\s-]{5,30}$/.test(wa)) throw new ValidationError("WhatsApp number is not valid.");
  const merged = { ...payload, plans, support: { ...support, email: mail, whatsapp: wa } };
  if (mail || payload.supportEmail !== void 0) merged.supportEmail = mail;
  const r = row ? await rest(env, "payment_config?id=eq.default", { method: "PATCH", token: s.token, body: { payload: merged }, headers: { prefer: "return=representation" } }) : await rest(env, "payment_config", { method: "POST", token: s.token, body: { id: "default", payload: merged }, headers: { prefer: "return=representation" } });
  if (!r.ok) return dbError(r);
  await audit(env, s, "plans.update", "payment_config", "default", { plans: payload.plans ?? null, support: payload.support ?? null }, { plans, support: merged.support });
  return json({ ok: true, ...view(merged), hadCloud: false });
}
__name(plansAdmin, "plansAdmin");
async function telemetryAdmin(env, s) {
  const d7 = encodeURIComponent(new Date(Date.now() - 7 * 864e5).toISOString());
  const d1 = encodeURIComponent(new Date(Date.now() - 864e5).toISOString());
  const [opens7, opens1, runs7, runsErr7, steps7, recentOpens, recentRuns, steps] = await Promise.all([
    count(env, "app_open_events", `opened_at=gte.${d7}`, s.token),
    count(env, "app_open_events", `opened_at=gte.${d1}`, s.token),
    count(env, "run_events", `at=gte.${d7}`, s.token),
    count(env, "run_events", `at=gte.${d7}&status=neq.ok`, s.token),
    count(env, "onboarding_step_events", `at=gte.${d7}`, s.token),
    rest(env, "app_open_events?select=email,device_id,app_version,platform,os_version,opened_at,session_seconds&order=opened_at.desc&limit=20", { token: s.token }),
    rest(env, "run_events?select=email,app_version,at,mode,route,status,error_kind,steps,tool_calls,tool_errors,duration_ms&order=at.desc&limit=20", { token: s.token }),
    rest(env, "onboarding_step_events?select=step,at&at=gte." + d7 + "&limit=1000", { token: s.token })
  ]);
  const byStep = {};
  if (steps.ok && Array.isArray(steps.data)) for (const x of steps.data) byStep[String(x.step)] = (byStep[String(x.step)] || 0) + 1;
  return json({
    ok: true,
    opens7d: opens7,
    opens24h: opens1,
    runs7d: runs7,
    runErrors7d: runsErr7,
    onboardingSteps7d: steps7,
    missing: { opens: !recentOpens.ok, runs: !recentRuns.ok, onboarding: !steps.ok },
    recentOpens: recentOpens.ok ? recentOpens.data : [],
    recentRuns: recentRuns.ok ? recentRuns.data : [],
    onboardingByStep: byStep
  });
}
__name(telemetryAdmin, "telemetryAdmin");
async function adminsList(env, s) {
  const r = await rest(env, "admins?select=email,role,active,created_at&order=created_at.asc&limit=50", { token: s.token });
  return r.ok ? json({ ok: true, items: r.data, allowList: (env.ADMIN_EMAILS || "").split(",").map((x) => x.trim()).filter(Boolean).length }) : dbError(r);
}
__name(adminsList, "adminsList");
async function handleAdmin(req, env, url) {
  if (!url.pathname.startsWith("/api/admin/")) return null;
  const s = await getSession(req, env, url);
  const attach = /* @__PURE__ */ __name((res2) => {
    if (s) for (const c of s.setCookies) res2.headers.append("set-cookie", c);
    return res2;
  }, "attach");
  if (!s) return fail(401, "not_signed_in", "Sign in required.");
  if (!isAdmin(env, s.user)) return attach(fail(403, "forbidden", "This account is not an administrator."));
  if (req.method !== "GET" && !isSameSiteRequest(req, url)) return attach(fail(403, "bad_origin", "Cross-site request blocked."));
  const parts = url.pathname.slice("/api/admin/".length).split("/").filter(Boolean);
  const [res, id, sub] = parts;
  try {
    let out;
    if (res === "me") out = json({ ok: true, user: publicUser(env, s.user) });
    else if (res === "overview" && req.method === "GET") out = await overview(env, s);
    else if (res === "releases") out = await crud(env, s, req, "releases", id ?? null, "release", releaseRow, "created_at.desc");
    else if (res === "dynamic" && id === "upload" && req.method === "POST") out = await upload(env, s, req, url);
    else if (res === "dynamic") out = await crud(env, s, req, "dynamic_updates", id ?? null, "dynamic", dynamicRow, "created_at.desc");
    else if (res === "settings") out = await settings(env, s, req);
    else if (res === "users" && id && sub === "licenses" && req.method === "GET") out = await userLicenses(env, s, id);
    else if (res === "users" && req.method === "GET") out = await users(env, s, url);
    else if (res === "plans") out = await plansAdmin(env, s, req);
    else if (res === "telemetry" && req.method === "GET") out = await telemetryAdmin(env, s);
    else if (res === "admins" && req.method === "GET") out = await adminsList(env, s);
    else if (res === "entitlements" && id && req.method === "PUT") out = await setEntitlement(env, s, req, id);
    else if (res === "plan-config") out = await planConfig(env, s, req);
    else if (res === "licenses") out = await licensesAdmin(env, s, req, id ?? null, sub ?? null);
    else if (res === "feedback") out = await feedbackAdmin(env, s, req, id ?? null);
    else if (res === "audit" && req.method === "GET") {
      const r = await rest(env, "admin_audit_log?select=*&order=created_at.desc&limit=200", { token: s.token });
      out = r.ok ? json({ ok: true, items: r.data }) : dbError(r);
    } else out = fail(404, "not_found", sub ? "Unknown admin route." : "Unknown admin route.");
    return attach(out);
  } catch (e) {
    if (e instanceof ValidationError) return attach(fail(400, "validation", e.message));
    console.error("admin route failed", e);
    return attach(fail(500, "server_error", "Unexpected server error."));
  }
}
__name(handleAdmin, "handleAdmin");

// worker/routes/license.ts
var isObj3 = /* @__PURE__ */ __name((v) => Boolean(v) && typeof v === "object" && !Array.isArray(v), "isObj");
var KEY_RE = /^[A-Za-z0-9][A-Za-z0-9-]{7,63}$/;
var DEVICE_RE = /^[A-Za-z0-9][A-Za-z0-9._:-]{5,127}$/;
var LICENSE_MESSAGES = {
  ok: "License activated on this device.",
  invalid_key: "That license key is not valid. Check it and try again.",
  key_in_use: "This key is already activated on another device. Ask support to reset it.",
  device_mismatch: "This license is linked to a different device.",
  expired: "This license has expired. Ask support to renew it.",
  revoked: "This license has been revoked. Contact support.",
  too_many_attempts: "Too many attempts. Please wait a few minutes and try again."
};
var HTTP_FOR_CODE = { invalid_key: 404, key_in_use: 409, device_mismatch: 409, expired: 403, revoked: 403, too_many_attempts: 429 };
var firstObj = /* @__PURE__ */ __name((d) => isObj3(d) ? d : Array.isArray(d) && isObj3(d[0]) ? d[0] : null, "firstObj");
async function licenseStatus(env, token, deviceId) {
  const r = await rest(env, "rpc/license_status", { method: "POST", token, body: { p_device_id: deviceId } });
  if (r.status === 404) return { available: false, active: false, plan: null, deviceMatch: false, keyHint: null, keyValue: null, deviceName: null, expiresAt: null, daysLeft: null, durationDays: null, expired: false };
  if (!r.ok) return null;
  const o = firstObj(r.data) ?? {};
  return {
    available: true,
    active: o.active === true,
    plan: typeof o.plan === "string" ? o.plan : null,
    deviceMatch: o.device_match === true,
    keyHint: typeof o.key_hint === "string" ? o.key_hint : null,
    keyValue: typeof o.key_value === "string" ? o.key_value : null,
    deviceName: typeof o.device_name === "string" ? o.device_name : null,
    expiresAt: typeof o.expires_at === "string" ? o.expires_at : null,
    daysLeft: typeof o.days_left === "number" ? o.days_left : null,
    durationDays: typeof o.duration_days === "number" ? o.duration_days : null,
    expired: o.expired === true
  };
}
__name(licenseStatus, "licenseStatus");
async function authenticate(req, env, url) {
  const b = await getBearerSession(req, env);
  if (b) return { s: b, viaCookie: false };
  const c = await getSession(req, env, url);
  return c ? { s: c, viaCookie: true } : null;
}
__name(authenticate, "authenticate");
var done = /* @__PURE__ */ __name((res, s) => {
  for (const c of s.setCookies) res.headers.append("set-cookie", c);
  res.headers.set("cache-control", "no-store");
  return res;
}, "done");
async function handleLicense(req, env, url) {
  const p = url.pathname;
  if (p !== "/api/license/activate" && p !== "/api/license/status") return null;
  const a = await authenticate(req, env, url);
  if (!a) return fail(401, "not_signed_in", "Sign in required.");
  const { s } = a;
  if (p === "/api/license/status") {
    if (req.method !== "GET") return done(fail(405, "method_not_allowed"), s);
    const deviceId2 = url.searchParams.get("deviceId") || "web-account";
    if (!DEVICE_RE.test(deviceId2)) return done(fail(400, "bad_request", "deviceId is missing or not valid."), s);
    const st = await licenseStatus(env, s.token, deviceId2);
    if (!st) return done(fail(502, "license_unavailable", "Could not check your license right now."), s);
    if (!st.available) return done(fail(503, "license_unavailable", "Licensing is not set up yet."), s);
    return done(json({
      ok: true,
      active: st.active,
      plan: st.plan,
      deviceMatch: st.deviceMatch,
      keyHint: st.keyHint,
      licenseKey: st.keyValue,
      deviceName: st.deviceName,
      expiresAt: st.expiresAt,
      daysLeft: st.daysLeft,
      durationDays: st.durationDays,
      expired: st.expired,
      lifetime: st.active && !st.expired && (st.plan === "lifetime" || !st.expiresAt),
      bound: Boolean(st.keyHint) && st.deviceMatch
    }), s);
  }
  if (req.method !== "POST") return done(fail(405, "method_not_allowed"), s);
  if (a.viaCookie && !isSameSiteRequest(req, url)) return done(fail(403, "bad_origin", "Cross-site request blocked."), s);
  if (rateLimited(`lic:${s.user.id}`, 10, 10 * 6e4) || rateLimited(`lic-ip:${clientIp(req)}`, 30, 10 * 6e4)) {
    return done(json({ ok: false, code: "too_many_attempts", message: LICENSE_MESSAGES.too_many_attempts }, 429), s);
  }
  const b = await readJson(req, 4 * 1024);
  const key2 = typeof b?.key === "string" ? b.key.trim() : "";
  const deviceId = typeof b?.deviceId === "string" ? b.deviceId.trim() : "";
  const deviceName = (typeof b?.deviceName === "string" ? b.deviceName.replace(/[\u0000-\u001f\u007f]/g, "").trim() : "").slice(0, 80);
  if (!KEY_RE.test(key2)) return done(json({ ok: false, code: "invalid_key", message: LICENSE_MESSAGES.invalid_key }, 400), s);
  if (!DEVICE_RE.test(deviceId)) return done(fail(400, "bad_request", "deviceId is missing or not valid."), s);
  const r = await rest(env, "rpc/activate_license", {
    method: "POST",
    token: s.token,
    body: { p_key: key2, p_device_id: deviceId, p_device_name: deviceName || null }
  });
  if (r.status === 404) return done(fail(503, "license_unavailable", "Licensing is not set up yet."), s);
  const o = firstObj(r.data);
  if (!r.ok || !o) return done(fail(502, "license_unavailable", "Could not activate right now. Try again shortly."), s);
  const code = typeof o.code === "string" ? o.code : o.ok === true ? "ok" : "invalid_key";
  if (o.ok === true) {
    return done(json({ ok: true, code: "ok", plan: typeof o.plan === "string" ? o.plan : null, message: LICENSE_MESSAGES.ok }), s);
  }
  return done(json({ ok: false, code, message: LICENSE_MESSAGES[code] || "This key could not be activated." }, HTTP_FOR_CODE[code] ?? 400), s);
}
__name(handleLicense, "handleLicense");

// worker/routes/app.ts
var UUID_RE2 = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
var STEP_RE = /^[a-z_]{1,24}$/;
var DETAIL_RE = /^[a-z0-9_]{1,24}$/;
var CHARACTER_RE = /^(female|male)_[a-z_]{1,30}$/;
var MAX_BODY = 256 * 1024;
var MAX_EVENTS = 50;
var isObj4 = /* @__PURE__ */ __name((v) => Boolean(v) && typeof v === "object" && !Array.isArray(v), "isObj");
var str = /* @__PURE__ */ __name((v, max) => typeof v === "string" && v ? v.replace(/[\u0000-\u001f]/g, " ").slice(0, max) : void 0, "str");
var int = /* @__PURE__ */ __name((v, max = 2e9) => {
  const n = Math.floor(Number(v));
  return Number.isFinite(n) && n > 0 ? Math.min(n, max) : 0;
}, "int");
var iso = /* @__PURE__ */ __name((v) => {
  if (typeof v !== "string") return void 0;
  const t = Date.parse(v);
  return Number.isNaN(t) ? void 0 : new Date(t).toISOString();
}, "iso");
var prune = /* @__PURE__ */ __name((o) => Object.fromEntries(Object.entries(o).filter(([, v]) => v !== void 0)), "prune");
function cleanOpen(e) {
  if (typeof e.id !== "string" || !UUID_RE2.test(e.id)) return null;
  if (e.type === "close") return { id: e.id, type: "close", sessionSeconds: Math.min(int(e.sessionSeconds), 31536e3) };
  if (e.type !== "open") return null;
  return prune({
    id: e.id,
    type: "open",
    email: str(e.email, 320),
    deviceId: str(e.deviceId, 64),
    appVersion: str(e.appVersion, 32),
    platform: str(e.platform, 16),
    osVersion: str(e.osVersion, 64),
    openedAt: iso(e.openedAt)
  });
}
__name(cleanOpen, "cleanOpen");
function cleanRun(e) {
  if (typeof e.id !== "string" || !UUID_RE2.test(e.id)) return null;
  const mode = str(e.mode, 40);
  const status = str(e.status, 40);
  if (!mode || !status) return null;
  const tools = (Array.isArray(e.tools) ? e.tools : []).slice(0, 20).filter((t) => isObj4(t) && typeof t.name === "string" && t.name.length > 0).map((t) => ({ name: String(t.name).slice(0, 64), calls: int(t.calls, 1e5), errors: int(t.errors, 1e5) }));
  return prune({
    id: e.id,
    email: str(e.email, 320),
    deviceId: str(e.deviceId, 64),
    appVersion: str(e.appVersion, 32),
    at: iso(e.at),
    mode,
    route: str(e.route, 40),
    trigger: str(e.trigger, 40),
    origin: str(e.origin, 40),
    status,
    errorKind: str(e.errorKind, 40) ?? "",
    steps: int(e.steps, 1e5),
    toolCalls: int(e.toolCalls, 1e5),
    toolErrors: int(e.toolErrors, 1e5),
    held: int(e.held, 1e5),
    refused: int(e.refused, 1e5),
    durationMs: int(e.durationMs, 864e5 * 2),
    tools
  });
}
__name(cleanRun, "cleanRun");
function cleanStep(e) {
  if (typeof e.id !== "string" || !UUID_RE2.test(e.id)) return null;
  if (typeof e.step !== "string" || !STEP_RE.test(e.step)) return null;
  const from = typeof e.from === "string" && STEP_RE.test(e.from) ? e.from : void 0;
  return prune({
    id: e.id,
    step: e.step,
    from,
    fromSeconds: from ? Math.min(int(e.fromSeconds), 21600) : void 0,
    detail: typeof e.detail === "string" && DETAIL_RE.test(e.detail) ? e.detail : void 0,
    character: typeof e.character === "string" && CHARACTER_RE.test(e.character) ? e.character : void 0,
    device: str(e.device ?? e.deviceId, 64),
    appVersion: str(e.appVersion, 32),
    at: iso(e.at)
  });
}
__name(cleanStep, "cleanStep");
async function ingest(req, env, key2, rpc, clean) {
  if (rateLimited(`ingest:${clientIp(req)}`, 120, 6e4)) return fail(429, "rate_limited", void 0, PUBLIC_CORS);
  const body = await readJson(req, MAX_BODY);
  const list = body && Array.isArray(body[key2]) ? body[key2] : null;
  if (!list) return fail(400, "bad_request", `Expected { ${key2}: [...] }`, PUBLIC_CORS);
  const cleaned = list.slice(0, MAX_EVENTS).filter(isObj4).map(clean).filter((x) => x !== null);
  const rejected = list.slice(0, MAX_EVENTS).filter((e) => isObj4(e) && typeof e.id === "string" && !cleaned.some((c) => c.id === e.id)).map((e) => e.id);
  if (!cleaned.length) return json({ success: true, done: rejected }, 200, PUBLIC_CORS);
  const r = await rest(env, `rpc/${rpc}`, { method: "POST", body: { p: cleaned } });
  if (!r.ok || !Array.isArray(r.data)) {
    return json({ success: false, error: "ingest_unavailable", done: [] }, 503, PUBLIC_CORS);
  }
  return json({ success: true, done: [...r.data, ...rejected] }, 200, PUBLIC_CORS);
}
__name(ingest, "ingest");
async function feedback(req, env) {
  if (rateLimited(`feedback:${clientIp(req)}`, 10, 10 * 6e4)) return fail(429, "rate_limited", "Too many messages. Try again later.", PUBLIC_CORS);
  const b = await readJson(req, 32 * 1024);
  const nested = b && isObj4(b.payload) ? b.payload : b;
  const message = nested ? str(nested.message ?? nested.text ?? nested.feedback, 5e3) : void 0;
  if (!nested || !message) return fail(400, "bad_request", "A message is required.", PUBLIC_CORS);
  const email2 = str(nested.email, 320);
  const row = prune({
    message,
    category: str(nested.category ?? nested.type, 40),
    email: email2 && /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email2) ? email2 : void 0,
    appVersion: str(nested.appVersion ?? nested.app_version, 32),
    os: str(nested.os, 64)
  });
  const r = await rest(env, "rpc/submit_feedback", { method: "POST", body: { p: row } });
  if (!r.ok) return json({ success: false, error: "feedback_unavailable" }, 503, PUBLIC_CORS);
  return json({ success: true, stored: true }, 200, PUBLIC_CORS);
}
__name(feedback, "feedback");
var DEFAULT_SUPPORT_EMAIL = "sachinsap20@gmail.com";
var DEFAULT_PLANS = [
  {
    code: "monthly",
    name: "Fonix Monthly",
    days: 30,
    priceUsd: 9,
    pricePkr: 2500,
    features: ["Full Fonix AI on one Windows PC", "Key runs for exactly 30 days from activation", "Bring your own API keys", "Updates while your key is active", "Support by email"]
  },
  {
    code: "yearly",
    name: "Fonix Yearly",
    badge: "Best value",
    days: 365,
    priceUsd: 49,
    pricePkr: 13500,
    features: ["Full Fonix AI on one Windows PC", "Key runs for exactly 365 days from activation", "Bring your own API keys", "Updates while your key is active", "Support by email"]
  },
  {
    code: "lifetime",
    name: "Fonix Lifetime",
    badge: "Yours for life",
    days: 0,
    priceUsd: 59,
    pricePkr: 15700,
    features: ["Full Fonix AI on one Windows PC", "Never expires", "Bring your own API keys", "All updates included", "Priority support"]
  }
];
var num2 = /* @__PURE__ */ __name((v) => typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : void 0, "num");
function buildPlans(stored) {
  const list = Array.isArray(stored.plans) ? stored.plans.filter(isObj4) : [];
  return DEFAULT_PLANS.map((d) => {
    const r = list.find((x) => x.code === d.code) ?? {};
    const features = Array.isArray(r.features) ? r.features.map((f) => str(f, 200)).filter((f) => Boolean(f)).slice(0, 12) : [];
    const name = str(r.name, 60);
    return {
      code: d.code,
      // names from older configs still say Stonic or Cloud: fall back to the default
      name: name && !/stonic|cloud/i.test(name) ? name : d.name,
      badge: str(r.badge, 40) && !/stonic|cloud/i.test(String(r.badge)) ? str(r.badge, 40) : d.badge,
      days: d.days,
      months: d.days === 0 ? 0 : d.days === 30 ? 1 : 12,
      priceUsd: num2(r.priceUsd) ?? d.priceUsd,
      pricePkr: num2(r.pricePkr) ?? d.pricePkr,
      features: features.length ? features : d.features
    };
  }).map((p) => prune(p));
}
__name(buildPlans, "buildPlans");
async function publicConfig(env) {
  const [cfg, settings2] = await Promise.all([
    rest(env, "payment_config?select=payload&id=eq.default&limit=1"),
    rest(env, "update_settings?select=exe_updates_enabled,dynamic_updates_enabled,message&id=eq.1&limit=1")
  ]);
  const stored = cfg.ok && Array.isArray(cfg.data) ? cfg.data[0]?.payload ?? {} : {};
  const storedObj = isObj4(stored) ? stored : {};
  const config = { ...scrub(storedObj), ...publicShape(storedObj), plans: buildPlans(storedObj) };
  const sw = settings2.ok && Array.isArray(settings2.data) ? settings2.data[0] ?? null : null;
  const supportEmail = typeof config.supportEmail === "string" && config.supportEmail ? config.supportEmail : DEFAULT_SUPPORT_EMAIL;
  config.supportEmail = supportEmail;
  config.support_email = supportEmail;
  if (isObj4(config.support)) config.support = { ...config.support, email: supportEmail };
  return json({ success: true, ok: true, config, ...config, updates: sw, serverTime: (/* @__PURE__ */ new Date()).toISOString() }, 200, {
    ...PUBLIC_CORS,
    "cache-control": "public, max-age=60, s-maxage=60"
  });
}
__name(publicConfig, "publicConfig");
async function entitlement(req, env, url) {
  const s = await getBearerSession(req, env) ?? await getSession(req, env, url);
  if (!s) return fail(401, "not_signed_in", "Sign in required.");
  const r = await rest(
    env,
    `entitlements?user_id=eq.${encodeURIComponent(s.user.id)}&select=plan,status,period_end&limit=1`,
    { token: s.token }
  );
  if (!r.ok) return fail(502, "entitlement_unavailable", "Could not read your plan.");
  const ent = Array.isArray(r.data) ? r.data[0] ?? null : null;
  const plan = ent?.plan ?? null;
  const status = ent?.status ?? "none";
  const periodEnd = ent?.period_end ?? null;
  const notExpired = !periodEnd || new Date(periodEnd).getTime() > Date.now();
  const approved = Boolean(ent) && notExpired && ["active", "trialing", "lifetime"].includes(status);
  const deviceId = url.searchParams.get("deviceId");
  if (deviceId) {
    if (!/^[A-Za-z0-9][A-Za-z0-9._:-]{5,127}$/.test(deviceId)) return fail(400, "bad_request", "deviceId is not valid.");
    const lic = await licenseStatus(env, s.token, deviceId);
    if (!lic) return json({ success: true, ok: true, approved: false, plan, status, periodEnd, email: s.user.email || "", license: { error: "license_unavailable" } });
    if (lic.available) {
      const licensed = lic.active && !lic.expired && lic.deviceMatch;
      return json({
        success: true,
        ok: true,
        approved: licensed,
        plan: licensed ? lic.plan ?? plan : plan,
        status: licensed ? status : lic.expired ? "expired" : "inactive",
        periodEnd: lic.expiresAt ?? periodEnd,
        email: s.user.email || "",
        license: {
          active: lic.active,
          deviceMatch: lic.deviceMatch,
          plan: lic.plan,
          keyHint: lic.keyHint,
          expiresAt: lic.expiresAt,
          daysLeft: lic.daysLeft,
          durationDays: lic.durationDays,
          expired: lic.expired
        }
      });
    }
  }
  return json({ success: true, ok: true, approved, plan, status, periodEnd, email: s.user.email || "" });
}
__name(entitlement, "entitlement");
async function handleApp(req, env, url) {
  const p = url.pathname;
  if (p === "/api/health") return json({ ok: true, service: "fonix-web", time: (/* @__PURE__ */ new Date()).toISOString() }, 200, PUBLIC_CORS);
  if (p === "/api/time") return json({ ok: true, now: Date.now(), iso: (/* @__PURE__ */ new Date()).toISOString() }, 200, PUBLIC_CORS);
  if (p === "/api/config/public" && req.method === "GET") return publicConfig(env);
  if (p === "/api/me/entitlement" && req.method === "GET") return entitlement(req, env, url);
  if (req.method !== "POST") return null;
  if (p === "/api/telemetry/app-open") return ingest(req, env, "events", "ingest_app_events", cleanOpen);
  if (p === "/api/telemetry/runs") return ingest(req, env, "runs", "ingest_run_events", cleanRun);
  if (p === "/api/telemetry/onboarding") return ingest(req, env, "steps", "ingest_onboarding_steps", cleanStep);
  if (p === "/api/feedback") return feedback(req, env);
  return null;
}
__name(handleApp, "handleApp");

// worker/lib/ticket.ts
var TicketKeyMissing = class extends Error {
  static {
    __name(this, "TicketKeyMissing");
  }
};
async function key(env) {
  const raw = env.APP_TICKET_KEY ? b64decode(env.APP_TICKET_KEY.replace(/-/g, "+").replace(/_/g, "/")) : null;
  if (!raw || raw.length !== 32) throw new TicketKeyMissing("APP_TICKET_KEY is not set (32 random bytes, base64).");
  return crypto.subtle.importKey("raw", raw, "AES-GCM", false, ["encrypt", "decrypt"]);
}
__name(key, "key");
async function seal(env, aad, payload) {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const ct = await crypto.subtle.encrypt(
    { name: "AES-GCM", iv, additionalData: new TextEncoder().encode(aad) },
    await key(env),
    new TextEncoder().encode(JSON.stringify(payload))
  );
  const out = new Uint8Array(12 + ct.byteLength);
  out.set(iv);
  out.set(new Uint8Array(ct), 12);
  return b64url(out);
}
__name(seal, "seal");
async function open(env, aad, token) {
  if (!/^[A-Za-z0-9_-]{30,8192}$/.test(token)) return null;
  const k = await key(env);
  try {
    const bytes = b64decode(token.replace(/-/g, "+").replace(/_/g, "/"));
    const pt = await crypto.subtle.decrypt(
      { name: "AES-GCM", iv: bytes.slice(0, 12), additionalData: new TextEncoder().encode(aad) },
      k,
      bytes.slice(12)
    );
    const p = JSON.parse(new TextDecoder().decode(pt));
    return p && typeof p.exp === "number" && p.exp > Date.now() ? p : null;
  } catch {
    return null;
  }
}
__name(open, "open");
function safeEqual(a, b) {
  if (a.length !== b.length) return false;
  let d = 0;
  for (let i = 0; i < a.length; i++) d |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return d === 0;
}
__name(safeEqual, "safeEqual");
async function sha256b64url(s) {
  return b64url(new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(s))));
}
__name(sha256b64url, "sha256b64url");

// worker/routes/auth.ts
function withCookies(res, cookies) {
  for (const c of cookies) res.headers.append("set-cookie", c);
  return res;
}
__name(withCookies, "withCookies");
function appSession(s) {
  return { access_token: s.access_token, refresh_token: s.refresh_token, expires_in: s.expires_in || 3600, user: s.user ?? null };
}
__name(appSession, "appSession");
function appPage(code, _status = 400) {
  return new Response(null, { status: 302, headers: { location: `/app-signin#error=${code}`, "cache-control": "no-store", "referrer-policy": "no-referrer" } });
}
__name(appPage, "appPage");
var REMOVED_ROUTES = /* @__PURE__ */ new Set(["/api/auth/login", "/api/auth/signup", "/api/auth/forgot", "/api/auth/reset"]);
async function handleAuth(req, env, url) {
  const path = url.pathname;
  const ip = clientIp(req);
  if (REMOVED_ROUTES.has(path)) {
    return fail(410, "gone", "Email and password sign-in has been removed. Continue with Google at /login.");
  }
  if (path === "/api/auth/session" && req.method === "GET") {
    const s = await getSession(req, env, url);
    if (!s) return json({ ok: true, signedIn: false });
    return withCookies(json({ ok: true, signedIn: true, user: publicUser(env, s.user) }), s.setCookies);
  }
  if (path === "/api/auth/remote-token" && req.method === "GET") {
    const site = req.headers.get("sec-fetch-site");
    if (site && site !== "same-origin") return fail(403, "bad_origin", "Cross-site request blocked.");
    const s = await getSession(req, env, url);
    if (!s) return fail(401, "not_signed_in", "Sign in required.");
    let exp = Date.now() + 50 * 6e4;
    try {
      exp = JSON.parse(atob(s.token.split(".")[1].replace(/-/g, "+").replace(/_/g, "/"))).exp * 1e3;
    } catch {
    }
    return withCookies(json({ ok: true, access_token: s.token, expires_at: exp, user_id: s.user.id }), s.setCookies);
  }
  if (path === "/api/me" && req.method === "GET") {
    const s = await getSession(req, env, url);
    if (!s) return fail(401, "not_signed_in", "Sign in required.");
    const ent = await rest(
      env,
      `entitlements?user_id=eq.${encodeURIComponent(s.user.id)}&select=plan,status,period_end,updated_at&limit=1`,
      { token: s.token }
    );
    return withCookies(
      json({ ok: true, user: publicUser(env, s.user), entitlement: ent.ok && ent.data ? ent.data[0] ?? null : null }),
      s.setCookies
    );
  }
  if (path === "/api/auth/google" && req.method === "GET") {
    if (rateLimited(`google:${ip}`, 30, 6e4)) return fail(429, "rate_limited", "Too many attempts. Wait a minute.");
    const verifierBytes = crypto.getRandomValues(new Uint8Array(48));
    const verifier = b64url(verifierBytes);
    const challenge = b64url(new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(verifier))));
    const secure = isSecure(url);
    const next = safeNextPath(url.searchParams.get("next"));
    const authorize = `${env.SUPABASE_URL}/auth/v1/authorize?provider=google&redirect_to=${encodeURIComponent(`${url.origin}/api/auth/callback`)}&code_challenge=${challenge}&code_challenge_method=s256`;
    const res = new Response(null, { status: 302, headers: { location: authorize, "cache-control": "no-store" } });
    res.headers.append("set-cookie", serializeCookie("sb_pkce", verifier, { maxAge: 600, secure, path: "/api/auth" }));
    res.headers.append("set-cookie", serializeCookie("sb_next", next, { maxAge: 600, secure, path: "/api/auth" }));
    return res;
  }
  if (path === "/api/auth/callback" && req.method === "GET") {
    const secure = isSecure(url);
    const cookies = parseCookies(req);
    const fin = /* @__PURE__ */ __name((location, extra = []) => {
      const r2 = new Response(null, { status: 302, headers: { location, "cache-control": "no-store" } });
      for (const c of extra) r2.headers.append("set-cookie", c);
      r2.headers.append("set-cookie", clearCookie("sb_pkce", secure, "/api/auth"));
      r2.headers.append("set-cookie", clearCookie("sb_next", secure, "/api/auth"));
      return r2;
    }, "fin");
    const code = url.searchParams.get("code");
    const verifier = cookies.sb_pkce;
    const provErr = url.searchParams.get("error");
    const provDesc = (url.searchParams.get("error_description") || "").replace(/[\u0000-\u001f<>]/g, " ").slice(0, 160);
    const bad = /* @__PURE__ */ __name((e, extra = "") => {
      console.warn("auth.callback.fail", JSON.stringify({ e, provErr, provDesc: provDesc.slice(0, 80), hasCode: !!code, hasPkce: !!verifier, extra }));
      const d = e === "provider_error" && (provDesc || provErr) ? `&detail=${encodeURIComponent(provDesc || provErr || "")}` : "";
      return fin(`/login?error=${e}${d}`);
    }, "bad");
    if (provErr || url.searchParams.get("error_code")) return bad("provider_error");
    if (!code) return bad("no_code");
    if (!verifier) return bad("state_mismatch", "pkce cookie missing");
    if (rateLimited(`cb:${ip}`, 30, 6e4)) return bad("exchange_failed", "rate_limited");
    const r = await auth(env, "token?grant_type=pkce", {
      method: "POST",
      body: { auth_code: code, code_verifier: verifier }
    });
    if (!r.ok || !r.data?.access_token) return bad("exchange_failed", `status ${r.status}`);
    if (!r.data.refresh_token) return bad("session_failed", "no refresh token");
    console.log("auth.callback.ok", JSON.stringify({ uid: r.data.user?.id ?? null }));
    return fin(safeNextPath(cookies.sb_next), sessionCookies(r.data, url));
  }
  if (path === "/api/auth/app/start" && req.method === "GET") {
    if (rateLimited(`appstart:${ip}`, 20, 6e4)) return appPage("rate_limited", 429);
    const challenge = url.searchParams.get("challenge") || "";
    const state = url.searchParams.get("state") || "";
    if (!/^[A-Za-z0-9_-]{43}$/.test(challenge) || !/^[A-Za-z0-9_-]{16,128}$/.test(state)) {
      return appPage("invalid_link", 400);
    }
    const verifier = b64url(crypto.getRandomValues(new Uint8Array(48)));
    const sbChallenge = await sha256b64url(verifier);
    let flow;
    try {
      flow = await seal(env, "flow", { v: verifier, c: challenge, s: state, exp: Date.now() + 10 * 6e4 });
    } catch (e) {
      if (e instanceof TicketKeyMissing) return appPage("not_configured", 503);
      throw e;
    }
    const secure = isSecure(url);
    const authorize = `${env.SUPABASE_URL}/auth/v1/authorize?provider=google&redirect_to=${encodeURIComponent(`${url.origin}/api/auth/app/callback`)}&code_challenge=${sbChallenge}&code_challenge_method=s256`;
    const res = new Response(null, { status: 302, headers: { location: authorize, "cache-control": "no-store" } });
    res.headers.append("set-cookie", serializeCookie("sb_app", flow, { maxAge: 600, secure, path: "/api/auth/app" }));
    return res;
  }
  if (path === "/api/auth/app/callback" && req.method === "GET") {
    const secure = isSecure(url);
    const done2 = /* @__PURE__ */ __name((frag) => {
      const r2 = new Response(null, { status: 302, headers: { location: `/app-signin#${frag}`, "cache-control": "no-store", "referrer-policy": "no-referrer" } });
      r2.headers.append("set-cookie", clearCookie("sb_app", secure, "/api/auth/app"));
      return r2;
    }, "done");
    const errFrag = /* @__PURE__ */ __name((code2) => "error=" + code2, "errFrag");
    if (rateLimited(`appcb:${ip}`, 30, 6e4)) return done2(errFrag("rate_limited"));
    let flow;
    try {
      flow = await open(env, "flow", parseCookies(req).sb_app || "");
    } catch (e) {
      if (e instanceof TicketKeyMissing) return done2(errFrag("not_configured"));
      throw e;
    }
    const code = url.searchParams.get("code");
    if (!flow) return done2(errFrag("expired"));
    if (!code) return done2(errFrag("cancelled"));
    const r = await auth(env, "token?grant_type=pkce", { method: "POST", body: { auth_code: code, code_verifier: flow.v } });
    if (!r.ok || !r.data?.refresh_token) return done2(errFrag("failed"));
    const ticket = await seal(env, "ticket", { rt: r.data.refresh_token, c: flow.c, exp: Date.now() + 6e4 });
    return done2(`ticket=${ticket}&state=${encodeURIComponent(flow.s)}`);
  }
  if (path === "/api/auth/app/exchange" && req.method === "POST") {
    if (rateLimited(`appex:${ip}`, 20, 6e4)) return fail(429, "rate_limited", "Too many attempts. Wait a minute.");
    const body = await readJson(req);
    const ticketStr = typeof body?.ticket === "string" ? body.ticket : "";
    const verifier = typeof body?.verifier === "string" ? body.verifier : "";
    if (!ticketStr || !/^[A-Za-z0-9_-]{32,256}$/.test(verifier)) return fail(400, "bad_request", "Invalid request.");
    let t;
    try {
      t = await open(env, "ticket", ticketStr);
    } catch (e) {
      if (e instanceof TicketKeyMissing) return fail(503, "not_configured", "App sign-in is not configured on the server yet.");
      throw e;
    }
    if (!t || typeof t.rt !== "string" || typeof t.c !== "string") return fail(401, "bad_ticket", "This sign-in expired. Start again from the Fonix app.");
    if (!safeEqual(await sha256b64url(verifier), t.c)) return fail(401, "bad_verifier", "This sign-in does not belong to this app session.");
    const r = await auth(env, "token?grant_type=refresh_token", { method: "POST", body: { refresh_token: t.rt } });
    if (!r.ok || !r.data?.access_token) return fail(401, "bad_ticket", "This sign-in was already used or expired. Start again from the Fonix app.");
    return json({ ok: true, session: appSession(r.data) });
  }
  if (path === "/api/auth/app/refresh" && req.method === "POST") {
    if (rateLimited(`appref:${ip}`, 60, 6e4)) return fail(429, "rate_limited", "Too many attempts. Wait a minute.");
    const body = await readJson(req);
    const rt = typeof body?.refresh_token === "string" ? body.refresh_token : "";
    if (!/^[A-Za-z0-9._-]{6,4096}$/.test(rt)) return fail(400, "bad_request", "Invalid request.");
    const r = await auth(env, "token?grant_type=refresh_token", { method: "POST", body: { refresh_token: rt } });
    if (!r.ok || !r.data?.access_token) {
      return r.status >= 400 && r.status < 500 ? fail(401, "invalid_refresh", "Session expired. Sign in again.") : fail(502, "upstream", "Sign-in service unavailable.");
    }
    return json({ ok: true, session: appSession(r.data) });
  }
  if (path === "/api/auth/app/logout" && req.method === "POST") {
    const m = /^Bearer\s+([A-Za-z0-9._-]{20,4096})$/.exec(req.headers.get("authorization") || "");
    if (m) await auth(env, "logout?scope=local", { method: "POST", token: m[1] });
    return json({ ok: true });
  }
  if (!path.startsWith("/api/auth/") || req.method !== "POST") return null;
  if (!isSameSiteRequest(req, url)) return fail(403, "bad_origin", "Cross-site request blocked.");
  if (path === "/api/auth/logout") {
    const s = await getSession(req, env, url);
    if (s) await auth(env, "logout", { method: "POST", token: s.token });
    return withCookies(json({ ok: true }), clearSessionCookies(url));
  }
  return null;
}
__name(handleAuth, "handleAuth");

// worker/lib/sign.ts
var cachedFor = null;
var cachedKey = null;
async function privateKey(env) {
  const raw = env.UPDATE_SIGNING_KEY;
  if (!raw) return null;
  if (cachedKey && cachedFor === raw) return cachedKey;
  try {
    cachedKey = await crypto.subtle.importKey("pkcs8", b64decode(raw), { name: "Ed25519" }, true, ["sign"]);
    cachedFor = raw;
    return cachedKey;
  } catch (e) {
    console.error("signing key import failed", String(e));
    return null;
  }
}
__name(privateKey, "privateKey");
async function signPayload(env, payload) {
  const key2 = await privateKey(env);
  if (!key2) return null;
  const text2 = JSON.stringify(payload);
  const sig = await crypto.subtle.sign({ name: "Ed25519" }, key2, new TextEncoder().encode(text2));
  return { alg: "Ed25519", keyId: env.UPDATE_KEY_ID || "k1", payload: text2, signature: b64encode(new Uint8Array(sig)) };
}
__name(signPayload, "signPayload");
async function publicKeyB64(env) {
  const key2 = await privateKey(env);
  if (!key2) return null;
  const jwk = await crypto.subtle.exportKey("jwk", key2);
  if (!jwk.x) return null;
  const std = jwk.x.replace(/-/g, "+").replace(/_/g, "/");
  return std + "=".repeat((4 - std.length % 4) % 4);
}
__name(publicKeyB64, "publicKeyB64");

// worker/routes/update.ts
var PLATFORMS = ["win32", "darwin", "linux"];
var CHANNELS = ["stable", "beta"];
var INSTALL_RE = /^[A-Za-z0-9_-]{8,64}$/;
var SIGNATURE_VALIDITY_MS = 60 * 60 * 1e3;
var feedHeaders = { ...PUBLIC_CORS, "cache-control": "public, max-age=30, s-maxage=30" };
async function loadSettings(env) {
  const r = await rest(env, "update_settings?select=exe_updates_enabled,dynamic_updates_enabled,message&id=eq.1&limit=1");
  const row = r.ok && Array.isArray(r.data) ? r.data[0] : null;
  return row ?? { exe_updates_enabled: true, dynamic_updates_enabled: true, message: null };
}
__name(loadSettings, "loadSettings");
function validParams(url, versionKey) {
  const version = url.searchParams.get(versionKey) || "";
  const platform = url.searchParams.get("platform") || "win32";
  const channel = url.searchParams.get("channel") || "stable";
  const installRaw = url.searchParams.get("install") || url.searchParams.get("device") || "";
  const install = INSTALL_RE.test(installRaw) ? installRaw : null;
  if (!isVersion(version)) return { error: `?${versionKey}=<x.y.z> is required` };
  if (!PLATFORMS.includes(platform)) return { error: "unknown platform" };
  if (!CHANNELS.includes(channel)) return { error: "unknown channel" };
  return { version, platform, channel, install };
}
__name(validParams, "validParams");
async function signedBlock(env, payload) {
  const now = Date.now();
  const full = {
    v: 1,
    ...payload,
    issuedAt: new Date(now).toISOString(),
    validUntil: new Date(now + SIGNATURE_VALIDITY_MS).toISOString()
  };
  return { full, signed: await signPayload(env, full) };
}
__name(signedBlock, "signedBlock");
async function exeFeed(env, url) {
  const p = validParams(url, "current");
  if ("error" in p) return fail(400, "bad_request", p.error, feedHeaders);
  const settings2 = await loadSettings(env);
  const base = {
    ok: true,
    current: p.version,
    platform: p.platform,
    channel: p.channel,
    serverTime: (/* @__PURE__ */ new Date()).toISOString()
  };
  if (!settings2.exe_updates_enabled) {
    return json({ ...base, updateAvailable: false, disabled: true, message: settings2.message, signed: null }, 200, feedHeaders);
  }
  const channels = p.channel === "beta" ? "(stable,beta)" : "(stable)";
  const r = await rest(
    env,
    `releases?published=eq.true&platform=eq.${p.platform}&channel=in.${channels}&select=*&limit=200`
  );
  let rows = r.ok && Array.isArray(r.data) ? r.data : [];
  rows = rows.sort((a, b) => cmpVersion(b.version, a.version));
  let latest = null;
  for (const row of rows) {
    if (row.mandatory || await inRollout(row.rollout_percent, p.install, `exe:${row.version}`)) {
      latest = row;
      break;
    }
  }
  if (!latest) {
    const legacy = await rest(env, "payment_config?select=payload&id=eq.default&limit=1");
    const pl = legacy.ok && Array.isArray(legacy.data) ? legacy.data[0]?.payload : null;
    const v = String(pl?.latest_version || pl?.app_version || "").trim();
    if (pl && isVersion(v)) {
      const releaseUrl = String(pl.release_url || "");
      return json({
        ...base,
        updateAvailable: isNewer(v, p.version),
        legacy: true,
        mandatory: false,
        latest_version: v,
        app_version: v,
        release_url: releaseUrl,
        release: { version: v, releasePageUrl: releaseUrl || null, downloadUrl: null, sha256: null },
        signed: null
      }, 200, feedHeaders);
    }
    return json({ ...base, updateAvailable: false, signed: null }, 200, feedHeaders);
  }
  const newer = isNewer(latest.version, p.version);
  const pendingMandatory = rows.some((x) => x.mandatory && isNewer(x.version, p.version));
  const minSupported = latest.min_supported_version;
  const belowMin = Boolean(minSupported && isNewer(minSupported, p.version));
  const mandatory = newer && (pendingMandatory || belowMin);
  const release = {
    version: latest.version,
    channel: latest.channel,
    platform: latest.platform,
    notes: latest.notes,
    downloadUrl: latest.download_url,
    releasePageUrl: latest.release_page_url,
    fileName: latest.file_name,
    sizeBytes: latest.size_bytes,
    sha256: latest.sha256,
    publishedAt: latest.published_at
  };
  const decision = {
    kind: "exe",
    platform: p.platform,
    channel: p.channel,
    current: p.version,
    updateAvailable: newer,
    mandatory,
    minSupportedVersion: minSupported,
    belowMinSupported: belowMin,
    release: newer ? release : null
  };
  const { signed } = await signedBlock(env, decision);
  return json({
    ...base,
    updateAvailable: newer,
    mandatory,
    minSupportedVersion: minSupported,
    belowMinSupported: belowMin,
    release,
    // Same keys the app already reads from Supabase payment_config (backwards compatible).
    latest_version: latest.version,
    app_version: latest.version,
    release_url: latest.release_page_url || latest.download_url,
    signed
  }, 200, feedHeaders);
}
__name(exeFeed, "exeFeed");
function bundleUrl(row, url) {
  return row.bundle_url || `${url.origin}/dl/dynamic/${row.bundle_path}`;
}
__name(bundleUrl, "bundleUrl");
async function dynamicFeed(env, url) {
  const p = validParams(url, "app");
  if ("error" in p) return fail(400, "bad_request", p.error, feedHeaders);
  const applied = url.searchParams.get("patch");
  const settings2 = await loadSettings(env);
  const base = { ok: true, app: p.version, channel: p.channel, serverTime: (/* @__PURE__ */ new Date()).toISOString() };
  if (!settings2.dynamic_updates_enabled) {
    const { signed: signed2 } = await signedBlock(env, {
      kind: "dynamic",
      channel: p.channel,
      app: p.version,
      killAll: true,
      revoked: [],
      patch: null
    });
    return json({ ...base, update: false, killAll: true, revoked: [], patch: null, message: settings2.message, signed: signed2 }, 200, feedHeaders);
  }
  const channels = p.channel === "beta" ? "(stable,beta)" : "(stable)";
  const r = await rest(
    env,
    `dynamic_updates?published_at=not.is.null&channel=in.${channels}&select=*&limit=200`
  );
  const rows = (r.ok && Array.isArray(r.data) ? r.data : []).filter((x) => inRange(p.version, x.target_min_app, x.target_max_app));
  const revoked = rows.filter((x) => x.kill_switch).map((x) => x.version).sort(cmpVersion);
  const candidates = rows.filter((x) => x.enabled && !x.kill_switch).sort((a, b) => cmpVersion(b.version, a.version));
  let pick = null;
  for (const row of candidates) {
    if (await inRollout(row.rollout_percent, p.install, `dyn:${row.version}`)) {
      pick = row;
      break;
    }
  }
  if (pick && applied && isVersion(applied) && cmpVersion(pick.version, applied) <= 0) pick = null;
  const patch = pick ? {
    version: pick.version,
    kind: pick.patch_kind,
    url: bundleUrl(pick, url),
    sha256: pick.sha256,
    sizeBytes: pick.size_bytes,
    notes: pick.notes,
    targetMinApp: pick.target_min_app,
    targetMaxApp: pick.target_max_app,
    rolloutPercent: pick.rollout_percent,
    publishedAt: pick.published_at
  } : null;
  const { signed } = await signedBlock(env, {
    kind: "dynamic",
    channel: p.channel,
    app: p.version,
    killAll: false,
    revoked,
    patch
  });
  return json({ ...base, update: Boolean(patch), killAll: false, revoked, patch, signed }, 200, feedHeaders);
}
__name(dynamicFeed, "dynamicFeed");
async function pubkey(env) {
  const key2 = await publicKeyB64(env);
  if (!key2) {
    return json({ ok: false, error: "signing_not_configured", message: "No signing key is configured on the server yet." }, 404, feedHeaders);
  }
  return json({ ok: true, alg: "Ed25519", keyId: env.UPDATE_KEY_ID || "k1", publicKey: key2, encoding: "base64 raw 32 bytes" }, 200, feedHeaders);
}
__name(pubkey, "pubkey");
async function releaseList(env) {
  const r = await rest(
    env,
    "releases?published=eq.true&select=version,platform,channel,notes,download_url,release_page_url,file_name,size_bytes,sha256,mandatory,published_at&limit=200"
  );
  const rows = (r.ok && Array.isArray(r.data) ? r.data : []).sort((a, b) => cmpVersion(b.version, a.version));
  return json({ ok: true, releases: rows }, 200, { ...PUBLIC_CORS, "cache-control": "public, max-age=60, s-maxage=60" });
}
__name(releaseList, "releaseList");
var BUNDLE_PATH_RE = /^[A-Za-z0-9][A-Za-z0-9._\-/]{0,299}$/;
async function downloadDynamic(env, url) {
  let path = "";
  try {
    path = decodeURIComponent(url.pathname.slice("/dl/dynamic/".length));
  } catch {
  }
  if (!BUNDLE_PATH_RE.test(path) || path.includes("..") || path.includes("//")) return fail(404, "not_found");
  const upstream = await fetch(`${env.SUPABASE_URL}/storage/v1/object/public/app-updates/${path.split("/").map(encodeURIComponent).join("/")}`);
  if (!upstream.ok || !upstream.body) return fail(404, "not_found");
  const headers = new Headers({
    "content-type": "application/octet-stream",
    "content-disposition": `attachment; filename="${path.split("/").pop()}"`,
    "cache-control": "public, max-age=3600",
    "x-content-type-options": "nosniff",
    ...PUBLIC_CORS
  });
  const len = upstream.headers.get("content-length");
  if (len) headers.set("content-length", len);
  return new Response(upstream.body, { status: 200, headers });
}
__name(downloadDynamic, "downloadDynamic");
async function handleUpdate(req, env, url) {
  const p = url.pathname;
  if (req.method !== "GET" && req.method !== "HEAD") return null;
  if (p === "/api/update/exe") return exeFeed(env, url);
  if (p === "/api/update/dynamic") return dynamicFeed(env, url);
  if (p === "/api/update/pubkey") return pubkey(env);
  if (p === "/api/releases") return releaseList(env);
  if (p.startsWith("/dl/dynamic/")) return downloadDynamic(env, url);
  if (p === "/staged/latest.json") {
    return json({ ok: false, error: "no_staged_channel" }, 404, { "cache-control": "no-store" });
  }
  return null;
}
__name(handleUpdate, "handleUpdate");

// worker/index.ts
function redirectToLogin(url) {
  const next = encodeURIComponent(url.pathname + url.search);
  return new Response(null, { status: 302, headers: { location: `/login?next=${next}`, "cache-control": "no-store" } });
}
__name(redirectToLogin, "redirectToLogin");
function deniedPage(email2) {
  const esc = email2.replace(/[<>&"']/g, "");
  const html = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex"><title>Access denied</title>
<style>html,body{height:100%;margin:0}body{display:grid;place-items:center;background:#000;color:#a1a1a6;font:15px/1.6 Inter,system-ui,sans-serif;text-align:center;padding:2rem}
h1{color:#fff;font-size:1.6rem;margin:0 0 .6rem}a{color:#22d3ee}</style></head>
<body><main><h1>Access denied</h1><p>${esc} is not an administrator of this site.</p><p><a href="/account">Back to my account</a></p></main></body></html>`;
  return new Response(html, { status: 403, headers: { "content-type": "text/html; charset=utf-8", "cache-control": "no-store", "x-robots-tag": "noindex" } });
}
__name(deniedPage, "deniedPage");
async function guardedAsset(req, env, url, adminOnly) {
  const s = await getSession(req, env, url);
  if (!s) return redirectToLogin(url);
  if (adminOnly && !isAdmin(env, s.user)) return deniedPage(s.user.email || "This account");
  const res = await env.ASSETS.fetch(req);
  const out = new Response(res.body, res);
  out.headers.set("cache-control", "no-store");
  out.headers.set("x-robots-tag", "noindex, nofollow");
  for (const c of s.setCookies) out.headers.append("set-cookie", c);
  return out;
}
__name(guardedAsset, "guardedAsset");
var index_default = {
  async fetch(req, env) {
    const url = new URL(req.url);
    const path = url.pathname;
    try {
      if (req.method === "OPTIONS" && (path.startsWith("/api/") || path.startsWith("/dl/"))) {
        return new Response(null, { status: 204, headers: PUBLIC_CORS });
      }
      if (path === "/admin" || path.startsWith("/admin/")) return await guardedAsset(req, env, url, true);
      if (path === "/account") return await guardedAsset(req, env, url, false);
      if (path.startsWith("/api/")) {
        const r = await handleAuth(req, env, url) ?? await handleAdmin(req, env, url) ?? await handleLicense(req, env, url) ?? await handleUpdate(req, env, url) ?? await handleApp(req, env, url);
        return r ?? fail(404, "not_found", "Unknown API route.");
      }
      if (path.startsWith("/dl/") || path.startsWith("/staged/")) {
        return await handleUpdate(req, env, url) ?? fail(404, "not_found");
      }
    } catch (e) {
      console.error("unhandled", e);
      return fail(500, "server_error", "Unexpected server error.");
    }
    return env.ASSETS.fetch(req);
  }
};
export {
  index_default as default
};
//# sourceMappingURL=index.js.map
