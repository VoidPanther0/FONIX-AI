// Unit tests for the Worker's HTTP/auth helpers.
// Run with: npm run test:worker   (Node's built-in test runner, native TS stripping)

import test from 'node:test';
import assert from 'node:assert/strict';
import {
  b64decode, b64encode, b64url, parseCookies, rateLimited, readJson, safeNextPath, serializeCookie,
} from '../lib/http.ts';

test('safeNextPath only allows a local path', () => {
  assert.equal(safeNextPath('/account'), '/account');
  assert.equal(safeNextPath('/admin?tab=users'), '/admin?tab=users');
  for (const bad of ['//evil.example', 'https://evil.example', '/a\\b', '/x\nInjected: 1', '', null, undefined]) {
    assert.equal(safeNextPath(bad), '/account', String(bad));
  }
  assert.equal(safeNextPath('//evil.example', '/login'), '/login');
});

test('parseCookies decodes values (the last duplicate wins)', () => {
  const c = parseCookies(new Request('https://x.test/', { headers: { cookie: 'a=1; b=hello%20world; c=%E0%A4%A; a=2' } }));
  assert.equal(c.a, '2');
  assert.equal(c.b, 'hello world');
  assert.equal(c.c, '%E0%A4%A'); // invalid escapes are kept verbatim
});

test('serializeCookie sets the security attributes', () => {
  const s = serializeCookie('fnx_next', '/a b', { maxAge: 600, secure: true, path: '/api/auth' });
  assert.match(s, /^fnx_next=%2Fa%20b; Path=\/api\/auth; HttpOnly; SameSite=Lax; Secure; Max-Age=600$/);
  assert.doesNotMatch(serializeCookie('x', 'y', { secure: false }), /Secure/);
});

test('base64 helpers round-trip and url variant is unpadded', () => {
  const bytes = new Uint8Array([0, 1, 2, 250, 251, 252, 253, 254, 255]);
  assert.deepEqual([...b64decode(b64encode(bytes))], [...bytes]);
  const url = b64url(bytes);
  assert.doesNotMatch(url, /[+/=]/);
});

test('readJson caps the body size', async () => {
  const ok = await readJson<{ a: number }>(new Request('https://x.test/', { method: 'POST', body: '{"a":1}' }), 1024);
  assert.deepEqual(ok, { a: 1 });
  const tooBig = await readJson(new Request('https://x.test/', { method: 'POST', body: JSON.stringify({ a: 'x'.repeat(200) }) }), 64);
  assert.equal(tooBig, null);
  const bad = await readJson(new Request('https://x.test/', { method: 'POST', body: 'not json' }), 1024);
  assert.equal(bad, null);
  const array = await readJson(new Request('https://x.test/', { method: 'POST', body: '[1,2]' }), 1024);
  assert.deepEqual(array, [1, 2]); // any JSON object, arrays included
});

test('rateLimited counts inside the window and resets after it', async () => {
  const key = `test-${Date.now()}-${Math.random()}`;
  assert.equal(rateLimited(key, 2, 50), false);
  assert.equal(rateLimited(key, 2, 50), false);
  assert.equal(rateLimited(key, 2, 50), true);
  await new Promise((r) => setTimeout(r, 70));
  assert.equal(rateLimited(key, 2, 50), false); // window expired
});
