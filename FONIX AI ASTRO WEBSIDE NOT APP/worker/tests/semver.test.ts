// Unit tests for the Worker's version helpers (update selection / rollout).
// Run with: npm run test:worker   (Node's built-in test runner, native TS stripping)

import test from 'node:test';
import assert from 'node:assert/strict';
import { cmpVersion, inRange, inRollout, isNewer, isVersion } from '../lib/semver.ts';

test('isVersion accepts x.y.z and rejects junk', () => {
  assert.equal(isVersion('1.2.3'), true);
  assert.equal(isVersion('1.2.3-beta.1'), true);
  assert.equal(isVersion('1.2'), false);
  assert.equal(isVersion('v1.2.3'), false);
  assert.equal(isVersion('1.2.3; drop'), false);
  assert.equal(isVersion(123), false);
});

test('cmpVersion orders releases numerically', () => {
  assert.ok(cmpVersion('1.2.3', '1.2.4') < 0);
  assert.ok(cmpVersion('1.10.0', '1.9.9') > 0);
  assert.equal(cmpVersion('2.0.0', '2.0.0'), 0);
});

test('a pre-release sorts below its release', () => {
  assert.ok(cmpVersion('1.2.3-beta.1', '1.2.3') < 0);
  assert.ok(cmpVersion('1.2.3', '1.2.3-beta.1') > 0);
});

test('pre-release identifiers compare numerically, not as text', () => {
  // semver: beta.2 < beta.10 (numeric identifiers); plain string compare says the opposite.
  assert.ok(cmpVersion('1.2.3-beta.2', '1.2.3-beta.10') < 0);
  assert.ok(cmpVersion('1.2.3-beta.10', '1.2.3-beta.2') > 0);
  assert.ok(cmpVersion('1.2.3-alpha', '1.2.3-beta') < 0);
});

test('isNewer and inRange follow cmpVersion', () => {
  assert.equal(isNewer('1.2.4', '1.2.3'), true);
  assert.equal(isNewer('1.2.3', '1.2.3'), false);
  assert.equal(inRange('1.5.0', '1.0.0', '1.9.9'), true);
  assert.equal(inRange('2.0.0', '1.0.0', '1.9.9'), false);
  assert.equal(inRange('1.0.0', null, null), true);
});

test('rollout is deterministic and respects 0 / 100', async () => {
  assert.equal(await inRollout(100, 'install-a', 'exe:1.0.0'), true);
  assert.equal(await inRollout(0, 'install-a', 'exe:1.0.0'), false);
  assert.equal(await inRollout(50, null, 'exe:1.0.0'), false);
  const first = await inRollout(50, 'install-a', 'exe:1.0.0');
  assert.equal(await inRollout(50, 'install-a', 'exe:1.0.0'), first);
});
