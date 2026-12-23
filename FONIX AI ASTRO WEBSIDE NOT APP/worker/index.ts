// Fonix website Worker.
//
// Static pages are served from ./dist by the assets binding. This Worker only
// runs first for the paths listed in wrangler.jsonc (run_worker_first):
//   /api/*              auth, admin API, public update feeds, app endpoints
//   /admin, /admin/*    admin panel   (server-side gate: admin allow-list only)
//   /account            signed-in users only
//   /dl/*, /staged/*    update downloads / staged-feed stub

import { fail, PUBLIC_CORS, type Env } from './lib/http';
import { getSession, isAdmin } from './lib/session';
import { handleAdmin } from './routes/admin';
import { handleApp } from './routes/app';
import { handleLicense } from './routes/license';
import { handleAuth } from './routes/auth';
import { handleUpdate } from './routes/update';

function redirectToLogin(url: URL): Response {
  const next = encodeURIComponent(url.pathname + url.search);
  return new Response(null, { status: 302, headers: { location: `/login?next=${next}`, 'cache-control': 'no-store' } });
}

function deniedPage(email: string): Response {
  const esc = email.replace(/[<>&"']/g, '');
  const html = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex"><title>Access denied</title>
<style>html,body{height:100%;margin:0}body{display:grid;place-items:center;background:#000;color:#a1a1a6;font:15px/1.6 Inter,system-ui,sans-serif;text-align:center;padding:2rem}
h1{color:#fff;font-size:1.6rem;margin:0 0 .6rem}a{color:#22d3ee}</style></head>
<body><main><h1>Access denied</h1><p>${esc} is not an administrator of this site.</p><p><a href="/account">Back to my account</a></p></main></body></html>`;
  return new Response(html, { status: 403, headers: { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store', 'x-robots-tag': 'noindex' } });
}

async function guardedAsset(req: Request, env: Env, url: URL, adminOnly: boolean): Promise<Response> {
  const s = await getSession(req, env, url);
  if (!s) return redirectToLogin(url);
  if (adminOnly && !isAdmin(env, s.user)) return deniedPage(s.user.email || 'This account');
  const res = await env.ASSETS.fetch(req);
  const out = new Response(res.body, res);
  out.headers.set('cache-control', 'no-store');
  out.headers.set('x-robots-tag', 'noindex, nofollow');
  for (const c of s.setCookies) out.headers.append('set-cookie', c);
  return out;
}

export default {
  async fetch(req: Request, env: Env): Promise<Response> {
    const url = new URL(req.url);
    const path = url.pathname;

    try {
      if (req.method === 'OPTIONS' && (path.startsWith('/api/') || path.startsWith('/dl/'))) {
        return new Response(null, { status: 204, headers: PUBLIC_CORS });
      }

      if (path === '/admin' || path.startsWith('/admin/')) return await guardedAsset(req, env, url, true);
      if (path === '/account') return await guardedAsset(req, env, url, false);

      if (path.startsWith('/api/')) {
        const r =
          (await handleAuth(req, env, url)) ??
          (await handleAdmin(req, env, url)) ??
          (await handleLicense(req, env, url)) ??
          (await handleUpdate(req, env, url)) ??
          (await handleApp(req, env, url));
        return r ?? fail(404, 'not_found', 'Unknown API route.');
      }

      if (path.startsWith('/dl/') || path.startsWith('/staged/')) {
        return (await handleUpdate(req, env, url)) ?? fail(404, 'not_found');
      }
    } catch (e) {
      console.error('unhandled', e);
      return fail(500, 'server_error', 'Unexpected server error.');
    }

    return env.ASSETS.fetch(req);
  },
} satisfies ExportedHandler<Env>;
