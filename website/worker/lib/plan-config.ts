// Plan / payment-method settings kept inside public.payment_config.payload (row id 'default').
// Public reads are whitelisted and scrubbed so a stray secret in the JSON can never leave the Worker.

type Obj = Record<string, unknown>;
const isObj = (v: unknown): v is Obj => Boolean(v) && typeof v === 'object' && !Array.isArray(v);

export const PAYMENT_METHODS: Array<{ id: string; label: string }> = [
  { id: 'card', label: 'Card' },
  { id: 'jazzcash', label: 'JazzCash' },
  { id: 'bank_transfer', label: 'Bank Transfer' },
  { id: 'crypto_usdt', label: 'Crypto USDT' },
  { id: 'binance_pay', label: 'Binance Pay' },
  { id: 'redotpay', label: 'RedotPay' },
];

const SECRET_KEY = /secret|token|password|passwd|api[_-]?key|private|service[_-]?role|authorization|credential/i;

const text = (v: unknown, max: number): string => (typeof v === 'string' ? v.trim().slice(0, max) : '');
const httpsUrl = (v: unknown): string => {
  const s = text(v, 2048);
  if (!s) return '';
  try { return new URL(s).protocol === 'https:' ? s : ''; } catch { return ''; }
};
const email = (v: unknown): string => {
  const s = text(v, 320);
  return /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(s) ? s : '';
};

/** Remove anything that looks like a secret, at any depth. */
export function scrub(v: unknown, depth = 0): unknown {
  if (depth > 6) return undefined;
  if (Array.isArray(v)) return v.slice(0, 100).map((x) => scrub(x, depth + 1));
  if (isObj(v)) {
    const out: Obj = {};
    for (const [k, x] of Object.entries(v)) if (!SECRET_KEY.test(k)) out[k] = scrub(x, depth + 1);
    return out;
  }
  return v;
}

/** Normalised stored settings (what the admin panel edits). Never contains unknown keys. */
export function normalizeStored(input: unknown): { plan: Obj; payments: Obj; supportEmail: string } {
  const src = isObj(input) ? input : {};
  const p = isObj(src.plan) ? src.plan : {};
  const pay = isObj(src.payments) ? src.payments : {};
  const rawMethods = Array.isArray(pay.methods) ? pay.methods : [];
  const methods = PAYMENT_METHODS.map((m) => {
    const r = rawMethods.find((x) => isObj(x) && x.id === m.id) as Obj | undefined;
    return {
      id: m.id,
      enabled: r?.enabled === true,
      label: text(r?.label, 60) || m.label,
      checkoutUrl: httpsUrl(r?.checkoutUrl),
      note: text(r?.note, 600),
    };
  });
  const price = typeof p.price === 'number' && Number.isFinite(p.price) ? p.price : text(p.price, 40);
  return {
    plan: {
      name: text(p.name, 80),
      price,
      currency: text(p.currency, 12),
      features: (Array.isArray(p.features) ? p.features : []).map((f) => text(f, 200)).filter(Boolean).slice(0, 30),
      badge: text(p.badge, 40),
      description: text(p.description, 600),
    },
    payments: { checkoutUrl: httpsUrl(pay.checkoutUrl), methods },
    supportEmail: email(src.supportEmail),
  };
}

/** Public shape the desktop plan page reads. Empty values are omitted; no payment is enabled by default. */
export function publicShape(config: Obj): Obj {
  const s = normalizeStored(config);
  const plan: Obj = {};
  for (const [k, v] of Object.entries(s.plan)) {
    if (Array.isArray(v) ? v.length : v !== '') plan[k] = v;
  }
  const enabled = (s.payments.methods as Array<Obj>)
    .filter((m) => m.enabled === true)
    .map((m) => {
      const o: Obj = { id: m.id, label: m.label };
      if (m.checkoutUrl) o.checkoutUrl = m.checkoutUrl;
      if (m.note) o.note = m.note;
      return o;
    });
  const payments: Obj = { enabled };
  if (s.payments.checkoutUrl) payments.checkoutUrl = s.payments.checkoutUrl;
  const out: Obj = { plan, payments };
  if (s.supportEmail) out.supportEmail = s.supportEmail;
  return out;
}
