// Settings -> Subscription tab: license status and device. Keys are activated on the website.
// Server-driven through the `license-status` IPC channel. Tailwind classes match the other Settings tabs.
import { a as p } from "../bundle/icons-DBEHCk3H.js";
import { useLicense, usePublicConfig, openLink, copyText, fmtDate } from "./licenseShared.js";

const CARD = "px-6 py-5 rounded-2xl border border-white/[0.08] bg-white/[0.02]";
const EYEBROW = "text-[13px] font-semibold uppercase tracking-[0.12em] text-white/40";
const LINK = "inline-flex items-center gap-1.5 bg-transparent p-0 font-medium text-white/60 hover:text-white underline-offset-4 hover:underline transition-colors";
const TONES = {
  ok: "border-emerald-400/25 bg-emerald-400/10 text-emerald-300",
  warn: "border-amber-400/25 bg-amber-400/10 text-amber-300",
  bad: "border-rose-400/30 bg-rose-400/10 text-rose-300",
  mute: "border-white/10 bg-white/[0.06] text-white/60",
};
const Chip = ({ tone, children }) => <span className={"inline-flex items-center px-2.5 py-0.5 rounded-full border text-[13px] font-semibold " + TONES[tone]}>{children}</span>;

const Row = ({ label, children }) => (
  <div className="grid grid-cols-[150px_minmax(0,1fr)] gap-4 py-3 border-t border-white/[0.06] first:border-t-0">
    <dt className="text-[15px] text-white/45">{label}</dt>
    <dd className="min-w-0 text-[15.5px] font-medium text-white/90">{children}</dd>
  </div>
);

const sinceLabel = (at) => {
  if (!at) return "";
  const m = Math.floor((Date.now() - at) / 60000);
  return m < 1 ? "just now" : m < 60 ? m + " min ago" : Math.floor(m / 60) + "h ago";
};

export default function SubscriptionLicense({ playClick }) {
  const { lic, loading, failed, at, refresh } = useLicense();
  const cfg = usePublicConfig();
  const [copied, setCopied] = p.useState("");
  const [, tick] = p.useState(0);
  p.useEffect(() => {
    const t = setInterval(() => tick((n) => n + 1), 30000);
    return () => clearInterval(t);
  }, []);

  const click = () => playClick && playClick();
  const flash = (k) => {
    setCopied(k);
    setTimeout(() => setCopied((c) => (c === k ? "" : c)), 1600);
  };
  const first = loading && !at && !failed;
  const dev = lic.device;
  const foreign = lic.active && !lic.match;
  const warning = foreign
    ? "This key belongs to another PC — ask support to reset the device."
    : lic.expired
      ? "This key has expired — ask " + cfg.support + " to renew it."
      : "";

  const status = lic.expired ? { t: "bad", l: "Expired" } : lic.active && !foreign ? { t: "ok", l: "Active" } : foreign ? { t: "warn", l: "Other PC" } : { t: "mute", l: "No license" };
  const barColor = lic.expired ? "bg-rose-400" : lic.days != null && lic.days <= 7 ? "bg-amber-400" : "bg-emerald-400";
  const pct = lic.days == null ? 0 : lic.expired ? 100 : Math.max(4, Math.min(100, Math.round((lic.days / (lic.duration || Math.max(lic.days, 30))) * 100)));

  const copy = async (k, text) => {
    click();
    if (await copyText(text)) flash(k);
  };

  const daysText = lic.lifetime ? "Lifetime license" : lic.expired ? "Expired" : lic.days == null ? "" : lic.days === 0 ? "Less than a day left" : lic.days + (lic.days === 1 ? " day left" : " days left");

  let body;
  if (first) {
    body = (
      <p className="py-6 text-[15px] text-white/55" role="status">
        Checking your license…
      </p>
    );
  } else {
    body = (
      <>
        <dl>
          <Row label="Key">
            {lic.key ? (
              <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
                <span className="font-mono text-[14px] tracking-[0.02em] text-white/85 break-all select-text" style={{ userSelect: "text" }}>
                  {lic.key}
                </span>
                <button type="button" className={LINK + " text-[14px]"} onClick={() => copy("key", lic.key)} aria-live="polite">
                  {copied === "key" ? "Copied" : "Copy"}
                </button>
              </div>
            ) : lic.hint ? (
              <span className="font-mono text-[14px] tracking-[0.02em] text-white/60">…{lic.hint}</span>
            ) : (
              <span className="text-white/45">None on this PC</span>
            )}
          </Row>
          {!lic.lifetime && lic.expiresAt && <Row label={lic.expired ? "Expired on" : "Valid until"}>{fmtDate(lic.expiresAt)}</Row>}
          <Row label="Device ID">
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
              <span className="font-mono text-[14px] tracking-[0.02em] text-white/85 break-all select-text" style={{ userSelect: "text" }}>
                {(dev && dev.id) || "—"}
              </span>
              {dev && dev.id && (
                <button type="button" className={LINK + " text-[14px]"} onClick={() => copy("id", dev.id)} aria-live="polite">
                  {copied === "id" ? "Copied" : "Copy"}
                </button>
              )}
            </div>
          </Row>
          <Row label="PC name">{(dev && dev.name) || "This PC"}</Row>
        </dl>
        {warning ? (
          <p className="pt-3 text-[14px] text-amber-300/90 border-t border-white/[0.06]" role="status">
            {warning}
          </p>
        ) : null}
      </>
    );
  }

  return (
    <div className="w-full max-w-[880px] space-y-5 animate-in fade-in slide-in-from-bottom-4 duration-500 pb-10">
      <div>
        <h3 className="text-[22px] font-semibold text-white/90">Subscription</h3>
        <p className="text-[15px] text-white/50">Your license and device.</p>
      </div>

      <section className={CARD + " space-y-4"} aria-label="License">
        <div className="min-w-0">
          <p className={EYEBROW}>License</p>
          <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1">
            <span className="text-[26px] font-semibold tracking-tight text-white">{first ? "Checking…" : lic.any ? lic.planName || "Fonix" : "No license"}</span>
            {!first && lic.any && <Chip tone={status.t}>{status.l}</Chip>}
          </div>
          {!first && !lic.lifetime && (lic.days != null || lic.expired) && (
            <div className="mt-3 flex items-center gap-3">
              <span className={"text-[14px] font-medium " + (lic.expired ? "text-rose-300" : lic.days <= 7 ? "text-amber-300" : "text-white/55")}>{daysText}</span>
              <div className="h-1.5 flex-1 rounded-full bg-white/[0.07] overflow-hidden" role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct}>
                <div className={"h-full rounded-full transition-all duration-500 " + barColor} style={{ width: pct + "%" }} />
              </div>
            </div>
          )}
        </div>
        {failed && !first && <p className="text-[14.5px] text-amber-300">Could not read the license state just now. Showing the last known state.</p>}
        {body}
      </section>

      <div className="flex flex-wrap items-center justify-between gap-x-8 gap-y-2 px-1 text-[14px] text-white/45">
        <span className="inline-flex items-center gap-2">
          <span>{loading ? "Checking…" : failed ? "Couldn't check just now" : "Checked " + sinceLabel(at)}</span>
          {!loading && (
            <button type="button" className={LINK + " text-[14px]"} onClick={() => (click(), refresh())}>
              Refresh
            </button>
          )}
        </span>
        <span className="inline-flex flex-wrap items-center gap-x-3 gap-y-1">
          <span>Billing questions?</span>
          <button type="button" className={LINK + " text-[14px]"} onClick={() => (click(), openLink("mailto:" + cfg.support))}>
            {cfg.support}
          </button>
        </span>
      </div>
    </div>
  );
}
