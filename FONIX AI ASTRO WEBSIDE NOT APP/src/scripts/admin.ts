// Admin panel UI. All data goes through /api/admin/* (same origin, HttpOnly cookie
// session). Every string from the server is inserted with textContent, never innerHTML.

type Json = Record<string, any>;

const $ = (id: string) => document.getElementById(id) as HTMLElement;
const panel = $('adm-panel');
const errBox = $('adm-err');
const okBox = $('adm-ok');

function flash(kind: 'err' | 'ok', text: string) {
  errBox.textContent = kind === 'err' ? text : '';
  okBox.textContent = kind === 'ok' ? text : '';
  if (text) window.scrollTo({ top: 0, behavior: 'smooth' });
}

type Child = Node | string | null | undefined | false;
function h(tag: string, attrs: Record<string, any> = {}, ...kids: Child[]): HTMLElement {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === undefined || v === null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k.startsWith('on') && typeof v === 'function') el.addEventListener(k.slice(2), v);
    else if (k === 'value') (el as HTMLInputElement).value = v;
    else if (k === 'checked') (el as HTMLInputElement).checked = !!v;
    else el.setAttribute(k, v === true ? '' : String(v));
  }
  for (const kid of kids) {
    if (kid === null || kid === undefined || kid === false) continue;
    el.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
  }
  return el;
}

async function api(path: string, opts: { method?: string; body?: unknown; raw?: BodyInit; headers?: Record<string, string> } = {}): Promise<Json> {
  const init: RequestInit = { method: opts.method || 'GET', credentials: 'same-origin', headers: { ...(opts.headers || {}) } };
  if (opts.body !== undefined) {
    (init.headers as Record<string, string>)['content-type'] = 'application/json';
    init.body = JSON.stringify(opts.body);
  } else if (opts.raw) {
    init.body = opts.raw;
  }
  const res = await fetch('/api/admin/' + path, init);
  if (res.status === 401) { location.assign('/login?next=/admin'); throw new Error('Signed out'); }
  const data = await res.json().catch(() => ({}));
  if (!res.ok || data.ok === false) throw new Error(data.message || `Request failed (${res.status})`);
  return data;
}

const fmtDate = (v?: string | null) => (v ? new Date(v).toLocaleString() : '—');
const fmtSize = (n?: number | null) => (n || n === 0 ? (n / 1048576).toFixed(n > 1048576 ? 1 : 3) + ' MB' : '—');
const pill = (text: string, kind: '' | 'ok' | 'warn' | 'bad' = '') => h('span', { class: `pill ${kind ? 'pill-' + kind : ''}` }, text);

function field(label: string, input: HTMLElement, hint?: string) {
  return h('div', { class: 'field' }, h('label', {}, label), input, hint ? h('small', {}, hint) : null);
}
const text = (name: string, value = '', ph = '') => h('input', { class: 'input', name, value, placeholder: ph, autocomplete: 'off' });
const area = (name: string, value = '') => { const t = h('textarea', { class: 'textarea', name }); (t as HTMLTextAreaElement).value = value; return t; };
const select = (name: string, opts: string[], value: string) => {
  const s = h('select', { class: 'select', name }, ...opts.map((o) => h('option', { value: o }, o)));
  (s as HTMLSelectElement).value = value;
  return s;
};
const check = (name: string, label: string, checked = false) =>
  h('label', { class: 'check' }, h('input', { type: 'checkbox', name, checked }), label);

const val = (f: HTMLElement, name: string) => (f.querySelector(`[name="${name}"]`) as HTMLInputElement | null)?.value.trim() ?? '';
const on = (f: HTMLElement, name: string) => !!(f.querySelector(`[name="${name}"]`) as HTMLInputElement | null)?.checked;
const orNull = (s: string) => (s === '' ? null : s);

async function guard(fn: () => Promise<unknown>) {
  errBox.textContent = '';
  try { await fn(); } catch (e) { flash('err', (e as Error).message || 'Something went wrong.'); }
}

function table(head: string[], rows: HTMLElement[], empty = 'Nothing here yet.') {
  if (!rows.length) return h('div', { class: 'empty' }, empty);
  return h('div', { class: 'tbl-wrap' }, h('table', { class: 'tbl' },
    h('thead', {}, h('tr', {}, ...head.map((x) => h('th', {}, x)))),
    h('tbody', {}, ...rows)));
}

// ------------------------------------------------------------------ shared helpers
const MIGRATION_HINT = 'neon/migrations/0001_fonix_schema.sql';

/** A friendly "not set up" card instead of a crash. */
function notSet(what: string, detail?: string, file = MIGRATION_HINT) {
  return h('div', { class: 'adm-card glass-card adm-notset' },
    h('h3', {}, what + ': not set up yet'),
    h('p', { class: 'small muted', style: 'margin:0 0 .6rem' }, detail || 'The database object behind this section is missing.'),
    h('p', { class: 'small', style: 'margin:0' }, 'Run this SQL once: apply the Neon migration (npm run neon:migrate from the repo root, or paste it into the Neon SQL editor) from ', h('span', { class: 'mono' }, file), ' then reload this page.'));
}
const isSetupError = (e: unknown) => /NOT_SET_UP|table is missing|does not exist|PGRST/i.test((e as Error)?.message || '');

function card(title: string | null, ...kids: Child[]) { return h('div', { class: 'adm-card glass-card' }, title ? h('h2', {}, title) : null, ...kids); }
const note = (t: string) => h('p', { class: 'small muted', style: 'margin:0 0 1rem' }, t);
const copyText = async (t: string, msg: string) => { try { await navigator.clipboard.writeText(t); flash('ok', msg); } catch { flash('err', 'Copy failed: select the text and copy it manually.'); } };

function daysCell(left: number | null | undefined, expired: boolean, lifetimeText = 'Lifetime') {
  if (expired) return h('span', { class: 'days days-bad' }, 'Expired');
  if (left === null || left === undefined) return h('span', { class: 'muted' }, lifetimeText);
  return h('span', { class: `days ${left <= 7 ? 'days-warn' : 'days-ok'}` }, `${left} d`);
}

function barChart(input: Array<{ day: string; n: number }>, cls: string) {
  const NS = 'http://www.w3.org/2000/svg';
  const data = Array.isArray(input) ? input : [];
  if (!data.length) return h('div', { class: 'empty' }, 'No data yet.');
  const w = 600, hgt = 120, max = Math.max(1, ...data.map((d) => d.n));
  const svg = document.createElementNS(NS, 'svg');
  svg.setAttribute('viewBox', `0 0 ${w} ${hgt + 18}`); svg.setAttribute('class', 'chart ' + cls); svg.setAttribute('role', 'img');
  const total = data.reduce((a, d) => a + d.n, 0);
  svg.setAttribute('aria-label', `${total} in the last ${data.length} days`);
  const bw = w / Math.max(1, data.length);
  data.forEach((d, i) => {
    const bh = d.n ? Math.max(3, (d.n / max) * hgt) : 1.5;
    const r = document.createElementNS(NS, 'rect');
    r.setAttribute('x', String(i * bw + 2)); r.setAttribute('y', String(hgt - bh)); r.setAttribute('width', String(Math.max(1, bw - 4))); r.setAttribute('height', String(bh)); r.setAttribute('rx', '2');
    if (!d.n) r.setAttribute('class', 'zero');
    const t = document.createElementNS(NS, 'title'); t.textContent = `${d.day}: ${d.n}`; r.append(t);
    svg.append(r);
  });
  for (const [i, anchor] of [[0, 'start'], [data.length - 1, 'end']] as Array<[number, string]>) {
    if (!data[i]) continue;
    const tx = document.createElementNS(NS, 'text'); tx.setAttribute('x', anchor === 'start' ? '0' : String(w)); tx.setAttribute('y', String(hgt + 14)); tx.setAttribute('text-anchor', anchor); tx.textContent = data[i].day.slice(5);
    svg.append(tx);
  }
  return svg;
}

// ------------------------------------------------------------------ overview
async function viewOverview() {
  const [o, s] = await Promise.all([api('overview'), api('settings').catch(() => ({ settings: null }))]);
  const st = o.stats as Json | null;
  const stat = (n: unknown, label: string, kind = '', sub = '') =>
    h('div', { class: `stat glass-card ${kind}` }, h('b', {}, n === null || n === undefined ? '—' : String(n)), h('span', {}, label), sub ? h('small', {}, sub) : null);
  const sw = s.settings || { exe_updates_enabled: true, dynamic_updates_enabled: true, message: '' };
  const form = h('form', {},
    h('div', { class: 'grid2' },
      h('div', {}, check('exe', 'EXE updates enabled', sw.exe_updates_enabled), h('div', { style: 'height:.6rem' }), check('dyn', 'Dynamic (hot) updates enabled', sw.dynamic_updates_enabled)),
      field('Message shown by the feeds (optional)', text('message', sw.message || '', 'e.g. Maintenance until 18:00'))),
    h('button', { class: 'btn btn-primary btn-sm', type: 'submit' }, 'Save switches'));
  form.addEventListener('submit', (ev) => {
    ev.preventDefault();
    guard(async () => { await api('settings', { method: 'PATCH', body: { exe_updates_enabled: on(form, 'exe'), dynamic_updates_enabled: on(form, 'dyn'), message: val(form, 'message') } }); flash('ok', 'Global switches saved.'); });
  });
  const kpis = [
    stat(st ? st.users_total : null, 'Users', '', st ? `${st.new_users_7d} new this week` : ''),
    stat(st ? st.licenses_active : o.activeEntitlements, 'Active licenses', 'stat-ok', st ? `${st.licenses_unused} unused keys` : 'plans'),
    stat(st ? st.licenses_expiring_7d : null, 'Expiring in 7 days', st && st.licenses_expiring_7d > 0 ? 'stat-warn' : '', st ? `${st.licenses_expired} expired` : ''),
    stat(st ? st.new_users_7d : null, 'New users (7 days)'),
    stat(o.feedbackNew, 'Open feedback', o.feedbackNew > 0 ? 'stat-warn' : ''),
    stat(o.releases.latestStable ? 'v' + o.releases.latestStable : 'none', 'Latest release', '', `${o.releases.published ?? '—'} published`),
  ];
  const charts = st
    ? h('div', { class: 'grid2' },
        card('Signups, last 30 days', barChart(st.signups_by_day as any[], 'c-cyan')),
        card('License activations, last 30 days', barChart(st.activations_by_day as any[], 'c-green')))
    : notSet('Overview charts and user/license KPIs', 'Needs the admin_overview_stats() function.');
  panel.replaceChildren(
    h('div', { class: 'stats' }, ...kpis),
    charts,
    h('div', { class: 'stats' }, stat(`${o.dynamic.live ?? '—'} / ${o.dynamic.total ?? '—'}`, 'Dynamic patches live'), stat(o.appOpens7d, 'App opens (7 days)')),
    card('Global update switches (kill switches)', note('Turning a switch off makes the public feeds tell every app to stop updating. Dynamic: apps also revert applied patches.'), form));
}

// ------------------------------------------------------------------ releases
async function viewReleases() {
  const data = await api('releases');
  const items: Json[] = data.items || [];
  let editing: Json | null = null;

  const form = h('form', {});
  const build = () => {
    const r = editing || {};
    form.replaceChildren(
      h('div', { class: 'grid3' },
        field('Version', text('version', r.version || '', '1.0.4')),
        field('Channel', select('channel', ['stable', 'beta'], r.channel || 'stable')),
        field('Platform', select('platform', ['win32', 'darwin', 'linux'], r.platform || 'win32'))),
      field('Download URL (GitHub release asset)', text('download_url', r.download_url || '', 'https://github.com/…/releases/download/v1.0.4/Setup.exe')),
      h('div', { class: 'grid2' },
        field('Release page URL (optional)', text('release_page_url', r.release_page_url || '', 'https://github.com/…/releases/tag/v1.0.4')),
        field('File name (optional)', text('file_name', r.file_name || '', 'Stonic-AI-Setup-1.0.4.exe'))),
      h('div', { class: 'grid2' },
        field('SHA-256 (required to publish)', text('sha256', r.sha256 || '', '64 hex characters'), 'PowerShell: Get-FileHash .\\Setup.exe -Algorithm SHA256'),
        field('Size in bytes (optional)', text('size_bytes', r.size_bytes ?? '', '381000000'))),
      h('div', { class: 'grid3' },
        field('Minimum supported version', text('min_supported_version', r.min_supported_version || '', 'older apps are forced to update'),),
        field('Rollout % (0-100)', text('rollout_percent', String(r.rollout_percent ?? 100))),
        h('div', { class: 'field' }, h('label', {}, 'Flags'), check('mandatory', 'Mandatory update', !!r.mandatory), h('div', { style: 'height:.5rem' }), check('published', 'Published (visible to apps)', !!r.published))),
      field('Release notes', area('notes', r.notes || '')),
      h('div', { class: 'row-actions' },
        h('button', { class: 'btn btn-primary', type: 'submit' }, editing ? 'Save changes' : 'Create release'),
        editing ? h('button', { class: 'btn btn-ghost', type: 'button', onclick: () => { editing = null; build(); } }, 'Cancel edit') : null));
  };
  form.addEventListener('submit', (ev) => {
    ev.preventDefault();
    guard(async () => {
      const body: Json = {
        version: val(form, 'version'), channel: val(form, 'channel'), platform: val(form, 'platform'),
        download_url: val(form, 'download_url'), release_page_url: orNull(val(form, 'release_page_url')),
        file_name: orNull(val(form, 'file_name')), sha256: orNull(val(form, 'sha256').toLowerCase()),
        size_bytes: orNull(val(form, 'size_bytes')), min_supported_version: orNull(val(form, 'min_supported_version')),
        rollout_percent: Number(val(form, 'rollout_percent') || 100), mandatory: on(form, 'mandatory'),
        published: on(form, 'published'), notes: val(form, 'notes'),
      };
      if (editing) await api('releases/' + editing.id, { method: 'PATCH', body });
      else await api('releases', { method: 'POST', body });
      flash('ok', editing ? 'Release updated.' : 'Release created.');
      await show('releases');
    });
  });
  build();

  const rows = items.map((r) => h('tr', {},
    h('td', {}, h('b', {}, r.version), h('div', { class: 'small muted' }, `${r.channel} · ${r.platform}`)),
    h('td', {}, r.published ? pill('published', 'ok') : pill('draft', 'warn'), r.mandatory ? ' ' : null, r.mandatory ? pill('mandatory', 'bad') : null),
    h('td', {}, `${r.rollout_percent}%`),
    h('td', { class: 'mono' }, r.sha256 ? r.sha256.slice(0, 12) + '…' : '—'),
    h('td', {}, fmtSize(r.size_bytes)),
    h('td', {}, fmtDate(r.published_at)),
    h('td', {}, h('div', { class: 'row-actions' },
      h('button', { class: 'btn btn-ghost btn-sm', type: 'button', onclick: () => { editing = r; build(); form.scrollIntoView({ behavior: 'smooth' }); } }, 'Edit'),
      h('button', { class: 'btn btn-ghost btn-sm', type: 'button', onclick: () => guard(async () => { await api('releases/' + r.id, { method: 'PATCH', body: { published: !r.published } }); flash('ok', r.published ? 'Unpublished.' : 'Published.'); await show('releases'); }) }, r.published ? 'Unpublish' : 'Publish'),
      h('button', { class: 'btn btn-danger btn-sm', type: 'button', onclick: () => { if (confirm(`Delete release ${r.version}?`)) guard(async () => { await api('releases/' + r.id, { method: 'DELETE' }); flash('ok', 'Deleted.'); await show('releases'); }); } }, 'Delete')))));

  panel.replaceChildren(
    h('div', { class: 'adm-card glass-card' }, h('h2', {}, 'EXE releases'),
      h('p', { class: 'small muted', style: 'margin:0 0 1rem' }, 'Public feed: /api/update/exe?current=1.0.3. Publishing also updates payment_config.latest_version for older app builds.'),
      table(['Version', 'State', 'Rollout', 'SHA-256', 'Size', 'Published', ''], rows, 'No releases yet. Create the first one below.')),
    h('div', { class: 'adm-card glass-card' }, h('h2', {}, 'Create / edit release'), form));
}

// ------------------------------------------------------------------- dynamic
async function viewDynamic() {
  const data = await api('dynamic');
  const items: Json[] = data.items || [];
  const form = h('form', {});
  let uploaded: { path: string; sha: string; size: number } | null = null;
  const upStatus = h('small', {}, 'Max 40 MB. The server computes the SHA-256.');

  const fileInput = h('input', { class: 'input', type: 'file', accept: '.zip,.js' }) as HTMLInputElement;
  const doUpload = () => guard(async () => {
    const f = fileInput.files?.[0];
    if (!f) throw new Error('Choose a file first.');
    const version = val(form, 'version');
    if (!version) throw new Error('Set the patch version first.');
    upStatus.textContent = 'Uploading…';
    const q = new URLSearchParams({ version, channel: val(form, 'channel'), name: f.name });
    const r = await api('dynamic/upload?' + q.toString(), { method: 'POST', raw: f, headers: { 'content-type': 'application/octet-stream' } });
    uploaded = { path: r.bundle_path, sha: r.sha256, size: r.size_bytes };
    (form.querySelector('[name="sha256"]') as HTMLInputElement).value = r.sha256;
    (form.querySelector('[name="size_bytes"]') as HTMLInputElement).value = String(r.size_bytes);
    (form.querySelector('[name="bundle_path"]') as HTMLInputElement).value = r.bundle_path;
    upStatus.textContent = `Uploaded ${r.bundle_path} (${fmtSize(r.size_bytes)})`;
  });

  form.append(
    h('div', { class: 'grid3' },
      field('Patch version', text('version', '', '1.0.3')),
      field('Channel', select('channel', ['stable', 'beta'], 'stable')),
      field('Kind', select('patch_kind', ['ui-bundle', 'js-patch'], 'ui-bundle'))),
    h('div', { class: 'grid3' },
      field('Applies to app from (min)', text('target_min_app', '', '1.0.0')),
      field('…up to (max, optional)', text('target_max_app', '', '1.0.3')),
      field('Rollout % (0-100)', text('rollout_percent', '100'))),
    field('Patch file (.zip UI bundle or .js)', h('div', { class: 'row-actions' }, fileInput, h('button', { class: 'btn btn-ghost btn-sm', type: 'button', onclick: doUpload }, 'Upload')), undefined),
    upStatus,
    h('div', { style: 'height:.8rem' }),
    h('div', { class: 'grid2' },
      field('Bundle path (filled by upload)', text('bundle_path', '', 'stable/1.0.3/ui.zip')),
      field('…or external bundle URL (https)', text('bundle_url', '', ''))),
    h('div', { class: 'grid2' },
      field('SHA-256', text('sha256', '', 'filled by upload')),
      field('Size in bytes', text('size_bytes', '', ''))),
    field('Notes', area('notes')),
    check('enabled', 'Enable immediately'),
    h('div', { style: 'height:1rem' }),
    h('button', { class: 'btn btn-primary', type: 'submit' }, 'Create dynamic update'));

  form.addEventListener('submit', (ev) => {
    ev.preventDefault();
    guard(async () => {
      await api('dynamic', {
        method: 'POST',
        body: {
          version: val(form, 'version'), channel: val(form, 'channel'), patch_kind: val(form, 'patch_kind'),
          target_min_app: val(form, 'target_min_app'), target_max_app: orNull(val(form, 'target_max_app')),
          bundle_path: orNull(val(form, 'bundle_path')), bundle_url: orNull(val(form, 'bundle_url')),
          sha256: val(form, 'sha256').toLowerCase(), size_bytes: orNull(val(form, 'size_bytes')),
          rollout_percent: Number(val(form, 'rollout_percent') || 100), notes: val(form, 'notes'), enabled: on(form, 'enabled'),
        },
      });
      void uploaded;
      flash('ok', 'Dynamic update created.');
      await show('dynamic');
    });
  });

  const state = (r: Json) => r.kill_switch ? pill('killed', 'bad') : r.enabled ? pill('live', 'ok') : pill('disabled', 'warn');
  const rows = items.map((r) => h('tr', {},
    h('td', {}, h('b', {}, r.version), h('div', { class: 'small muted' }, `${r.channel} · ${r.patch_kind}`)),
    h('td', {}, state(r)),
    h('td', {}, `${r.target_min_app} – ${r.target_max_app || '∞'}`),
    h('td', {}, `${r.rollout_percent}%`),
    h('td', { class: 'mono' }, r.sha256.slice(0, 12) + '…'),
    h('td', {}, fmtSize(r.size_bytes)),
    h('td', {}, h('div', { class: 'row-actions' },
      r.kill_switch
        ? h('button', { class: 'btn btn-ghost btn-sm', type: 'button', onclick: () => guard(async () => { await api('dynamic/' + r.id, { method: 'PATCH', body: { kill_switch: false } }); flash('ok', 'Kill switch cleared (still disabled).'); await show('dynamic'); }) }, 'Restore')
        : h('button', { class: 'btn btn-ghost btn-sm', type: 'button', onclick: () => guard(async () => { await api('dynamic/' + r.id, { method: 'PATCH', body: { enabled: !r.enabled } }); flash('ok', r.enabled ? 'Disabled.' : 'Enabled.'); await show('dynamic'); }) }, r.enabled ? 'Disable' : 'Enable'),
      h('button', { class: 'btn btn-ghost btn-sm', type: 'button', onclick: () => { const v = prompt('Rollout % (0-100)', String(r.rollout_percent)); if (v !== null) guard(async () => { await api('dynamic/' + r.id, { method: 'PATCH', body: { rollout_percent: Number(v) } }); flash('ok', 'Rollout updated.'); await show('dynamic'); }); } }, 'Rollout'),
      r.kill_switch ? null : h('button', { class: 'btn btn-danger btn-sm', type: 'button', onclick: () => { if (confirm(`KILL ${r.version}? Apps that applied it will be told to revert.`)) guard(async () => { await api('dynamic/' + r.id, { method: 'PATCH', body: { kill_switch: true } }); flash('ok', 'Killed.'); await show('dynamic'); }); } }, 'Kill'),
      h('button', { class: 'btn btn-danger btn-sm', type: 'button', onclick: () => { if (confirm(`Delete ${r.version}?`)) guard(async () => { await api('dynamic/' + r.id, { method: 'DELETE' }); flash('ok', 'Deleted.'); await show('dynamic'); }); } }, 'Delete')))));

  panel.replaceChildren(
    h('div', { class: 'adm-card glass-card' }, h('h2', {}, 'Dynamic (hot) updates'),
      h('p', { class: 'small muted', style: 'margin:0 0 1rem' }, 'Public feed: /api/update/dynamic?app=1.0.3&channel=stable. Bundles are immutable: publish a new version instead of replacing a file.'),
      table(['Patch', 'State', 'App range', 'Rollout', 'SHA-256', 'Size', ''], rows, 'No dynamic updates yet.')),
    h('div', { class: 'adm-card glass-card' }, h('h2', {}, 'Publish a dynamic update'), form));
}

// --------------------------------------------------------------------- users
const PLAN_OPTS = ['monthly', 'yearly', 'lifetime', 'free'];
const PLAN_DAYS: Record<string, number | null> = { monthly: 30, yearly: 365, lifetime: null, free: null };
const entPill = (e: Json | null) => {
  if (!e) return pill('no plan');
  const live = ['active', 'trialing', 'lifetime'].includes(e.status) && (!e.period_end || new Date(e.period_end) > new Date());
  return pill(`${e.plan} · ${live ? e.status : e.status === 'active' ? 'expired' : e.status}`, live ? 'ok' : e.status === 'none' ? '' : 'bad');
};

async function viewUsers() {
  const q = text('q', '', 'Search by email');
  const out = h('div', {});
  const hint = h('div', {});
  const load = async () => {
    const d = await api('users?q=' + encodeURIComponent((q as HTMLInputElement).value));
    hint.replaceChildren(d.rich ? '' : (notSet('Last seen / device / license columns', 'Showing profiles and plans only. The richer list needs admin_list_users().') as Node));
    const rows = (d.users as Json[]).map((u) => {
      const detail = h('tr', { hidden: true }, h('td', { colspan: 6 }));
      const grant = () => {
        const plan = select('plan', PLAN_OPTS, PLAN_OPTS.includes(u.entitlement?.plan) ? u.entitlement.plan : 'monthly');
        const status = select('status', ['active', 'trialing', 'lifetime', 'canceled', 'expired', 'revoked', 'none'], u.entitlement?.status || 'active');
        const end = h('input', { class: 'input', type: 'date', name: 'period_end', value: u.entitlement?.period_end ? String(u.entitlement.period_end).slice(0, 10) : '' });
        plan.addEventListener('change', () => {
          const days = PLAN_DAYS[(plan as HTMLSelectElement).value];
          (end as HTMLInputElement).value = days ? new Date(Date.now() + days * 86400000).toISOString().slice(0, 10) : '';
          (status as HTMLSelectElement).value = (plan as HTMLSelectElement).value === 'free' ? 'none' : 'active';
        });
        const f = h('form', { class: 'row-actions', style: 'align-items:end;margin:.6rem 0' },
          field('Plan', plan), field('Status', status), field('Ends (empty = never)', end),
          h('div', { class: 'field' }, h('button', { class: 'btn btn-primary btn-sm', type: 'submit' }, 'Save entitlement')));
        f.addEventListener('submit', (ev) => { ev.preventDefault(); guard(async () => {
          await api('entitlements/' + u.id, { method: 'PUT', body: { plan: val(f, 'plan'), status: val(f, 'status'), period_end: orNull(val(f, 'period_end')) } });
          flash('ok', 'Entitlement saved for ' + u.email); await load();
        }); });
        return f;
      };
      const showDetail = () => guard(async () => {
        if (!detail.hidden) { detail.hidden = true; return; }
        const l = await api(`users/${u.id}/licenses`);
        const lr = (l.items as Json[]).map((k) => h('tr', {}, h('td', { class: 'mono' }, k.key_hint), h('td', {}, pill(k.status, k.status === 'active' ? 'ok' : k.status === 'unused' ? '' : 'bad')), h('td', {}, k.plan), h('td', {}, fmtDate(k.activated_at)), h('td', {}, k.expires_at ? fmtDate(k.expires_at) : 'Lifetime'), h('td', { class: 'mono' }, k.bound_device_id || k.device_id || '—')));
        (detail.firstChild as HTMLElement).replaceChildren(h('b', {}, 'Licenses of ' + (u.email || u.id)), table(['Key', 'Status', 'Plan', 'Activated', 'Expires', 'Device'], lr, 'No license key is linked to this user.'), grant());
        detail.hidden = false;
      });
      const tr = h('tr', {},
        h('td', {}, u.email || '—', h('div', { class: 'small muted' }, `${u.display_name || ''}${u.provider ? ' · ' + u.provider : ''}`)),
        h('td', {}, entPill(u.entitlement), u.license_hint ? h('div', { class: 'small muted' }, `key …${u.license_hint}`) : null),
        h('td', {}, u.license_expires_at ? daysCell(u.license_days_left, u.license_status === 'expired') : h('span', { class: 'muted' }, '—')),
        h('td', {}, u.last_open_at ? fmtDate(u.last_open_at) : u.last_sign_in_at ? fmtDate(u.last_sign_in_at) : '—', h('div', { class: 'small muted' }, u.last_open_at ? 'app opened' : u.last_sign_in_at ? 'signed in' : '')),
        h('td', { class: 'mono' }, u.bound_device_id || u.last_device_id || '—', u.device_name ? h('div', { class: 'small muted' }, u.device_name) : null),
        h('td', {}, h('button', { class: 'btn btn-ghost btn-sm', type: 'button', onclick: showDetail }, 'Licenses / plan')));
      return [tr, detail];
    }).flat();
    out.replaceChildren(table(['User', 'Plan', 'Days left', 'Last seen', 'Device', ''], rows, 'No users found.'));
  };
  const sf = h('form', { class: 'row-actions', style: 'margin-bottom:1rem' }, q, h('button', { class: 'btn btn-primary btn-sm', type: 'submit' }, 'Search'));
  sf.addEventListener('submit', (ev) => { ev.preventDefault(); guard(load); });
  panel.replaceChildren(card('Users', sf, hint, out));
  await load();
}

// --------------------------------------------------------------------- licenses
const DEVICE_RE = /^[A-Za-z0-9][A-Za-z0-9._:-]{5,127}$/;

function showKeysOnce(keys: Json[], ctx: { deviceId?: string | null; durationDays?: number | null; plan?: string }) {
  const lines = keys.map((k) => (typeof k === 'string' ? k : String(k.key ?? '')));
  const dur = ctx.durationDays ? `${ctx.durationDays} days (starts the moment you activate it)` : 'Lifetime (never expires)';
  const message = [
    'Hi,', '', 'Thank you for choosing Fonix. Here is your license key:', '', lines.join('\n'), '',
    `Plan: ${ctx.plan || 'Fonix'} - ${dur}.`,
    ctx.deviceId ? `This key is locked to your device (${ctx.deviceId}) and only works on that PC.` : 'This key works on one PC: the first device that activates it.',
    '', 'To activate: open Fonix, sign in, open Settings > Subscription (or the License screen) and paste the key.', '', 'Need help? Just reply to this message.',
  ].join('\n');
  const msgArea = area('msg', message) as HTMLTextAreaElement; msgArea.readOnly = true; msgArea.rows = 11;
  const keyArea = area('keys', lines.join('\n')) as HTMLTextAreaElement; keyArea.readOnly = true; keyArea.rows = Math.min(8, lines.length + 1);
  return h('div', { class: 'adm-card glass-card adm-once' },
    h('h3', {}, 'New license key' + (lines.length > 1 ? 's' : '')),
    h('p', { class: 'small', style: 'margin:0 0 .6rem' }, 'Copy it now. It is shown only once and cannot be recovered (only a hash is stored).'),
    keyArea,
    h('div', { class: 'row-actions', style: 'margin:.6rem 0' },
      h('button', { class: 'btn btn-primary btn-sm', type: 'button', onclick: () => copyText(lines.join('\n'), 'Key copied.') }, 'Copy key'),
      h('button', { class: 'btn btn-ghost btn-sm', type: 'button', onclick: () => {
        const a = document.createElement('a');
        a.href = URL.createObjectURL(new Blob([lines.join('\r\n') + '\r\n'], { type: 'text/plain' }));
        a.download = 'fonix-license-keys.txt'; a.click(); setTimeout(() => URL.revokeObjectURL(a.href), 1000);
      } }, 'Download .txt')),
    h('h4', { style: 'margin:.8rem 0 .3rem' }, 'Ready-to-send message'), msgArea,
    h('div', { class: 'row-actions', style: 'margin-top:.6rem' }, h('button', { class: 'btn btn-primary btn-sm', type: 'button', onclick: () => copyText(message, 'Message copied.') }, 'Copy message')));
}

const licFilter = { q: '', status: 'all' };

async function viewLicenses(newKeys?: Json[], ctx: { deviceId?: string | null; durationDays?: number | null; plan?: string } = {}) {
  const d = await api('licenses');
  const items = d.items as Json[];
  const tableBox = h('div', {});
  const stOf = (l: Json) => (l.revoked_at || l.status === 'revoked' ? 'revoked' : l.expired === true || l.status === 'expired' ? 'expired' : l.status === 'active' ? 'active' : 'unused');
  const act = (l: Json, what: 'revoke' | 'reset-device', label: string, confirmText: string, cls = 'btn-ghost') =>
    h('button', { class: `btn ${cls} btn-sm`, type: 'button', onclick: () => guard(async () => {
      if (!confirm(confirmText)) return;
      await api('licenses/' + encodeURIComponent(l.id) + '/' + what, { method: 'POST', body: {} });
      flash('ok', label + ' done.'); await viewLicenses();
    }) }, label);
  const extend = (l: Json) => h('button', { class: 'btn btn-ghost btn-sm', type: 'button', onclick: () => guard(async () => {
    const v = prompt('Add how many days? (1-3650)', '30'); if (v === null) return;
    const days = Number(v);
    if (!Number.isInteger(days) || days < 1 || days > 3650) throw new Error('Enter a whole number of days from 1 to 3650.');
    await api('licenses/' + encodeURIComponent(l.id) + '/extend', { method: 'POST', body: { days } });
    flash('ok', `Extended by ${days} days.`); await viewLicenses();
  }) }, 'Extend');
  const draw = () => {
    const needle = licFilter.q.toLowerCase();
    const rows = items.filter((l) => (licFilter.status === 'all' || stOf(l) === licFilter.status) &&
      (!needle || [l.key_hint, l.email, l.note, l.bound_device_id, l.device_id, l.device_name, l.plan].some((x) => String(x || '').toLowerCase().includes(needle))))
      .map((l) => {
        const st = stOf(l);
        const left = st === 'unused' ? h('span', { class: 'muted' }, l.duration_days ? `${l.duration_days} d on activation` : 'Lifetime') : st === 'revoked' ? h('span', { class: 'muted' }, '—') : daysCell(l.days_left, st === 'expired');
        return h('tr', {},
          h('td', { class: 'mono' }, '…' + (l.key_hint || '')),
          h('td', {}, l.email || '—', l.note ? h('div', { class: 'small muted' }, l.note) : null),
          h('td', {}, l.plan),
          h('td', { class: 'mono' }, l.bound_device_id || l.device_id || '—', l.device_name ? h('div', { class: 'small muted' }, l.device_name) : null),
          h('td', {}, pill(st, st === 'active' ? 'ok' : st === 'unused' ? '' : 'bad')),
          h('td', {}, fmtDate(l.activated_at)),
          h('td', {}, l.expires_at ? fmtDate(l.expires_at) : '—'),
          h('td', {}, left),
          h('td', {}, st === 'revoked' ? null : h('div', { class: 'row-actions' }, extend(l),
            act(l, 'reset-device', 'Reset device', 'Unlink this key from its device so it can be activated on a new one?'),
            act(l, 'revoke', 'Revoke', 'Revoke this license? The user loses access on the next check.', 'btn-danger'))));
      });
    tableBox.replaceChildren(table(['Key', 'Customer', 'Plan', 'Device', 'Status', 'Activated', 'Expires', 'Days left', ''], rows, 'No license keys match.'));
  };
  const search = h('input', { class: 'input', placeholder: 'Search key, email, note, device…', value: licFilter.q });
  search.addEventListener('input', () => { licFilter.q = (search as HTMLInputElement).value; draw(); });
  const stSel = select('status', ['all', 'unused', 'active', 'expired', 'revoked'], licFilter.status);
  stSel.addEventListener('change', () => { licFilter.status = (stSel as HTMLSelectElement).value; draw(); });

  const planSel = select('plan', ['monthly', 'yearly', 'lifetime'], 'monthly');
  const durIn = text('durationDays', '30', 'empty = Lifetime');
  const devIn = text('deviceId', '', 'optional, e.g. paste the customer Device ID');
  const countIn = text('count', '1');
  planSel.addEventListener('change', () => { const v = PLAN_DAYS[(planSel as HTMLSelectElement).value]; (durIn as HTMLInputElement).value = v ? String(v) : ''; });
  devIn.addEventListener('input', () => { const has = (devIn as HTMLInputElement).value.trim() !== ''; (countIn as HTMLInputElement).disabled = has; if (has) (countIn as HTMLInputElement).value = '1'; });
  const form = h('form', {},
    h('div', { class: 'grid3' }, field('Plan', planSel), field('Duration in days (custom allowed)', durIn, 'Monthly 30, Yearly 365, empty = Lifetime'), field('How many (1-100)', countIn)),
    h('div', { class: 'grid2' }, field('Customer email', text('email', '', 'customer@example.com')), field('Note (optional)', text('note', '', 'e.g. paid via JazzCash'))),
    field('Bind to Device ID (optional)', devIn, 'Shown in the Fonix app license screen. Empty = binds to the first device that activates it.'),
    h('button', { class: 'btn btn-primary', type: 'submit' }, 'Generate key'));
  form.addEventListener('submit', (ev) => {
    ev.preventDefault();
    guard(async () => {
      const deviceId = val(form, 'deviceId');
      if (deviceId && !DEVICE_RE.test(deviceId)) throw new Error('Device ID format is not valid (6-128 letters, numbers, . _ : -).');
      const dtxt = val(form, 'durationDays');
      const durationDays = dtxt === '' ? null : Number(dtxt);
      if (durationDays !== null && (!Number.isInteger(durationDays) || durationDays < 1 || durationDays > 3650)) throw new Error('Duration must be 1-3650 days, or empty for Lifetime.');
      const email = val(form, 'email');
      if (email && !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email)) throw new Error('Customer email is not valid.');
      const plan = val(form, 'plan');
      const r = await api('licenses', { method: 'POST', body: { count: Number(val(form, 'count')), plan, deviceId: deviceId || null, durationDays, email: email || null, note: orNull(val(form, 'note')) } });
      const keys = Array.isArray(r.keys) ? r.keys : Array.isArray(r.keys?.keys) ? r.keys.keys : [r.keys];
      await viewLicenses(keys, { deviceId: deviceId || null, durationDays, plan });
    });
  });
  draw();
  panel.replaceChildren(
    ...(newKeys ? [showKeysOnce(newKeys, ctx)] : []),
    card('Create license keys', form),
    card('Licenses', h('div', { class: 'row-actions', style: 'margin-bottom:1rem' }, search, stSel), tableBox));
}

// --------------------------------------------------------------------- plans & pricing
async function viewPlans() {
  const d = await api('plans');
  const plans = d.plans as Json[];
  const form = h('form', {});
  const preview = h('div', { class: 'pv-grid' });
  const read = (): Json[] => plans.map((p) => {
    const pre = p.code + '_';
    return {
      code: p.code, name: val(form, pre + 'name'), badge: val(form, pre + 'badge'), description: val(form, pre + 'description'),
      features: ((form.querySelector(`[name="${pre}features"]`) as HTMLTextAreaElement).value).split('\n').map((x) => x.trim()).filter(Boolean),
      enabled: on(form, pre + 'enabled'), priceUsd: val(form, pre + 'priceUsd') || '0', pricePkr: val(form, pre + 'pricePkr') || '0',
      durationDays: p.code === 'lifetime' ? null : orNull(val(form, pre + 'durationDays')),
    };
  });
  const drawPreview = () => {
    preview.replaceChildren(...read().filter((p) => p.enabled).map((p) => h('div', { class: 'pv-card' },
      p.badge ? h('span', { class: 'pill pill-ok' }, p.badge) : null,
      h('h4', {}, p.name || p.code),
      h('div', { class: 'pv-price' }, `$${Number(p.priceUsd) || 0}`, h('small', {}, p.code === 'lifetime' ? ' once' : ` / ${p.durationDays || ''} days`)),
      h('div', { class: 'small muted' }, `PKR ${Number(p.pricePkr) || 0}`),
      p.description ? h('p', { class: 'small' }, p.description) : null,
      h('ul', {}, ...(p.features as string[]).map((f) => h('li', {}, f))))));
    if (!preview.children.length) preview.append(h('div', { class: 'empty' }, 'No plan enabled.'));
  };
  form.append(
    ...(d.hadCloud ? [h('p', { class: 'msg msg-err', style: 'display:block' }, 'An old Fonix Cloud plan was found in the stored config. Saving removes it and keeps only Monthly, Yearly and Lifetime.')] : []),
    h('div', { class: 'plan-cols' }, ...plans.map((p) => {
      const pre = p.code + '_';
      return h('div', { class: 'adm-card plan-edit' },
        h('h3', {}, p.code[0].toUpperCase() + p.code.slice(1), ' ', pill(p.code === 'lifetime' ? 'no expiry' : `${p.durationDays} days`)),
        check(pre + 'enabled', 'Enabled (visible to customers)', p.enabled),
        field('Name', text(pre + 'name', p.name)), field('Badge (optional)', text(pre + 'badge', p.badge, 'e.g. Best value')),
        h('div', { class: 'grid2' }, field('Price USD', text(pre + 'priceUsd', String(p.priceUsd))), field('Price PKR', text(pre + 'pricePkr', String(p.pricePkr)))),
        p.code === 'lifetime' ? null : field('Duration (days)', text(pre + 'durationDays', String(p.durationDays ?? ''))),
        field('Short description', text(pre + 'description', p.description)),
        field('Features (one per line)', area(pre + 'features', (p.features as string[]).join('\n'))));
    })),
    h('div', { class: 'grid2' }, field('Support email', text('supportEmail', d.supportEmail, 'support@example.com')), field('Support WhatsApp (optional)', text('whatsapp', d.whatsapp, '+92 300 0000000'))),
    h('button', { class: 'btn btn-primary', type: 'submit' }, 'Save plans'));
  form.addEventListener('input', drawPreview);
  form.addEventListener('submit', (ev) => {
    ev.preventDefault();
    guard(async () => { await api('plans', { method: 'PUT', body: { plans: read(), supportEmail: val(form, 'supportEmail'), whatsapp: val(form, 'whatsapp') } }); flash('ok', 'Plans saved. The public pricing and the app read them from payment_config.'); await viewPlans(); });
  });
  drawPreview();
  panel.replaceChildren(card('Plans & pricing', note('Exactly three plans: Monthly (30 days), Yearly (365 days) and Lifetime. Saved into payment_config.payload.plans; payment method details are not touched.'), form), card('Live preview', note('Approximation of the public pricing cards, updates as you type.'), preview));
}

// --------------------------------------------------------------------- feedback
async function viewFeedback() {
  const d = await api('feedback');
  const rows = (d.items as Json[]).map((f) => {
    const s = select('status', ['new', 'in_progress', 'resolved', 'spam'], f.status);
    s.addEventListener('change', () => guard(async () => { await api('feedback/' + f.id, { method: 'PATCH', body: { status: (s as HTMLSelectElement).value } }); flash('ok', 'Status updated.'); }));
    const n = area('admin_notes', f.admin_notes || '') as HTMLTextAreaElement; n.rows = 2; n.style.minHeight = '3rem';
    n.addEventListener('change', () => guard(async () => { await api('feedback/' + f.id, { method: 'PATCH', body: { admin_notes: n.value } }); flash('ok', 'Note saved.'); }));
    return h('tr', {}, h('td', {}, fmtDate(f.created_at)), h('td', {}, f.email || '—', h('div', { class: 'small muted' }, `${f.category || ''} ${f.app_version || ''} ${f.os || ''}`)), h('td', { style: 'white-space:pre-wrap;max-width:380px' }, f.message), h('td', {}, s), h('td', {}, n));
  });
  panel.replaceChildren(card('Feedback inbox', table(['When', 'From', 'Message', 'Status', 'Admin note'], rows, 'No feedback yet.')));
}

// --------------------------------------------------------------------- telemetry
async function viewTelemetry() {
  const d = await api('telemetry');
  const stat = (n: unknown, label: string) => h('div', { class: 'stat glass-card' }, h('b', {}, n === null || n === undefined ? '—' : String(n)), h('span', {}, label));
  const miss = d.missing as Json;
  const steps = Object.entries(d.onboardingByStep as Record<string, number>).sort((a, b) => b[1] - a[1]);
  const maxN = Math.max(1, ...steps.map((x) => x[1]));
  const f = 'neon/migrations/0001_fonix_schema.sql';
  panel.replaceChildren(
    h('div', { class: 'stats' }, stat(d.opens24h, 'App opens (24 h)'), stat(d.opens7d, 'App opens (7 days)'), stat(d.runs7d, 'Runs (7 days)'), stat(d.runErrors7d, 'Failed runs (7 days)'), stat(d.onboardingSteps7d, 'Onboarding steps (7 days)')),
    miss.opens ? notSet('App opens', 'Table app_open_events is missing.', f) :
      card('Recent app opens', table(['When', 'User', 'Version', 'OS', 'Device', 'Session'], (d.recentOpens as Json[]).map((x) => h('tr', {}, h('td', {}, fmtDate(x.opened_at)), h('td', {}, x.email || '—'), h('td', {}, x.app_version || '—'), h('td', {}, `${x.platform || ''} ${x.os_version || ''}`), h('td', { class: 'mono' }, x.device_id || '—'), h('td', {}, x.session_seconds != null ? x.session_seconds + ' s' : '—'))), 'No app opens recorded yet. The desktop app must send telemetry to /api/telemetry/app-open.')),
    miss.runs ? notSet('Runs', 'Table run_events is missing.', f) :
      card('Recent runs', table(['When', 'Mode', 'Status', 'Steps', 'Tools (errors)', 'Duration'], (d.recentRuns as Json[]).map((x) => h('tr', {}, h('td', {}, fmtDate(x.at)), h('td', {}, `${x.mode || ''} ${x.route || ''}`), h('td', {}, pill(x.status || '—', x.status === 'ok' ? 'ok' : 'warn'), x.error_kind ? h('div', { class: 'small muted' }, x.error_kind) : null), h('td', {}, x.steps), h('td', {}, `${x.tool_calls} (${x.tool_errors})`), h('td', {}, (x.duration_ms / 1000).toFixed(1) + ' s'))), 'No runs recorded yet.')),
    miss.onboarding ? notSet('Onboarding steps', 'Table onboarding_step_events is missing.', f) :
      card('Onboarding steps (7 days)', steps.length ? h('div', {}, ...steps.map(([k, n]) => h('div', { class: 'bar-row' }, h('span', {}, k), h('div', { class: 'bar' }, h('i', { style: `width:${(n / maxN) * 100}%` })), h('b', {}, String(n))))) : h('div', { class: 'empty' }, 'No onboarding events yet.')));
}

// --------------------------------------------------------------------- audit
async function viewAudit() {
  const d = await api('audit');
  const items = d.items as Json[];
  const box = h('div', {});
  const f = h('input', { class: 'input', placeholder: 'Filter by admin, action or target…' });
  const draw = () => {
    const n = (f as HTMLInputElement).value.toLowerCase();
    box.replaceChildren(table(['When', 'Admin', 'Action', 'Target'], items.filter((a) => !n || `${a.admin_email} ${a.action} ${a.target_type} ${a.target_id}`.toLowerCase().includes(n)).map((a) => h('tr', {}, h('td', {}, fmtDate(a.created_at)), h('td', {}, a.admin_email), h('td', {}, a.action), h('td', { class: 'mono' }, `${a.target_type || ''} ${a.target_id || ''}`))), 'No admin actions recorded yet.'));
  };
  f.addEventListener('input', draw); draw();
  panel.replaceChildren(card('Audit log', note('Last 200 admin actions. Append-only.'), h('div', { style: 'margin-bottom:1rem' }, f), box));
}

// --------------------------------------------------------------------- settings
async function viewSettings() {
  const [a, me] = await Promise.all([api('admins').catch((e) => ({ error: e as Error })), api('me')]);
  const adminCard = (a as Json).error
    ? notSet('Admins list', ((a as Json).error as Error).message, 'neon/migrations/0001_fonix_schema.sql')
    : card('Administrators', note("Two gates apply: the Worker allow-list (ADMIN_EMAILS in wrangler.jsonc) and this table (public.admins). Both should contain the email. The table is read-only here; add an admin in the Neon SQL editor: insert into public.admins(email, role) values ('name@example.com', 'admin');"),
        table(['Email', 'Role', 'Active', 'Added'], ((a as Json).items as Json[]).map((x) => h('tr', {}, h('td', {}, x.email), h('td', {}, x.role), h('td', {}, pill(x.active ? 'active' : 'off', x.active ? 'ok' : 'bad')), h('td', {}, fmtDate(x.created_at)))), 'No admin rows.'),
        h('p', { class: 'small muted', style: 'margin:1rem 0 0' }, `Worker allow-list size: ${(a as Json).allowList}`));
  panel.replaceChildren(
    card('Signed in as', h('p', { style: 'margin:0' }, (me as Json).user.email)),
    adminCard,
    card('Support email and pricing', h('p', { class: 'small', style: 'margin:0' }, 'Edit the support email, WhatsApp and the three plans under Plans & pricing.')),
    card('SQL checklist', note('Files in the repo folder neon/migrations (apply with npm run neon:migrate or the Neon SQL editor):'),
      h('ul', { class: 'small' }, h('li', {}, h('span', { class: 'mono' }, '0001_fonix_schema.sql'), ' - tables and functions for the whole site (licenses, updates, telemetry, audit)'))));
}

// -------------------------------------------------------------------- router
const views: Record<string, [string, string, () => Promise<void>]> = {
  overview: ['Overview', 'Dashboard', viewOverview],
  users: ['Users', 'People', viewUsers],
  licenses: ['Licenses', 'People', () => viewLicenses()],
  plans: ['Plans & pricing', 'People', viewPlans],
  releases: ['EXE releases', 'App updates', viewReleases],
  dynamic: ['Dynamic updates', 'App updates', viewDynamic],
  feedback: ['Feedback', 'Insights', viewFeedback],
  telemetry: ['Telemetry', 'Insights', viewTelemetry],
  audit: ['Audit log', 'System', viewAudit],
  settings: ['Settings', 'System', viewSettings],
};

async function show(name: string) {
  const [, , fn] = views[name] || views.overview;
  history.replaceState(null, '', '#' + name);
  $('adm-tabs').querySelectorAll('.adm-nav-btn').forEach((t) => t.setAttribute('aria-current', String((t as HTMLElement).dataset.view === name)));
  panel.replaceChildren(h('div', { class: 'empty' }, 'Loading…'));
  errBox.textContent = '';
  try { await fn(); } catch (e) {
    if (isSetupError(e)) panel.replaceChildren(notSet(views[name]?.[0] || 'This section', (e as Error).message));
    else { panel.replaceChildren(); flash('err', (e as Error).message || 'Something went wrong.'); }
  }
}

function init() {
  const nav = $('adm-tabs');
  let group = '';
  for (const [key, [label, g]] of Object.entries(views)) {
    if (g !== group) { group = g; nav.append(h('div', { class: 'adm-nav-group' }, g)); }
    nav.append(h('button', { class: 'adm-nav-btn', type: 'button', 'data-view': key, onclick: () => { flash('ok', ''); void show(key); } }, label));
  }
  $('adm-signout').addEventListener('click', async () => { await fetch('/api/auth/logout', { method: 'POST', credentials: 'same-origin' }); location.assign('/login'); });
  api('me').then((m) => { $('adm-who').textContent = m.user.email; }).catch(() => {});
  window.addEventListener('hashchange', () => { const n = location.hash.replace('#', ''); if (views[n]) void show(n); });
  const start = location.hash.replace('#', '');
  void show(views[start] ? start : 'overview');
}

init();
