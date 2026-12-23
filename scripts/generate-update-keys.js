#!/usr/bin/env node
'use strict';

// Provision the Ed25519 key pair used to sign desktop update metadata.
//
//   node scripts/generate-update-keys.js
//
// Writes the PUBLIC key to FonixAI/config/update-public-key.txt (it ships with
// the Rust app and is committed) and prints the PRIVATE key once: store it on
// the website Worker as the UPDATE_SIGNING_KEY secret and nowhere else. The
// private key is never written to disk by this script.
//
// Run wrangler from the website folder:
//   cd website
//   npx wrangler secret put UPDATE_SIGNING_KEY
//
// The staging public key lives next to it as update-public-key.staging.txt;
// a staging build gets it through STONIC_UPDATE_PUBKEY (see update_verify.rs).
//
// Refuses to overwrite an existing public key unless --force is given.

const crypto = require('crypto');
const fs = require('fs');
const path = require('path');

const out = path.join(__dirname, '..', 'FonixAI', 'config', 'update-public-key.txt');
if (fs.existsSync(out) && !process.argv.includes('--force')) {
  console.error(`[update-keys] ${out} already exists. Re-run with --force to replace it (old builds would stop trusting updates).`);
  process.exit(1);
}

const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
const rawPublic = publicKey.export({ format: 'der', type: 'spki' }).subarray(-32).toString('base64');
const pkcs8Private = privateKey.export({ format: 'der', type: 'pkcs8' }).toString('base64');

fs.mkdirSync(path.dirname(out), { recursive: true });
fs.writeFileSync(out, `${rawPublic}\n`, 'utf8');

console.log(`[update-keys] public key written to ${out}`);
console.log('[update-keys] commit that file, then store the private key on the Worker:');
console.log('  cd website');
console.log('  npx wrangler secret put UPDATE_SIGNING_KEY   (paste the line below when prompted)');
console.log('');
console.log('--- PRIVATE KEY (show once, never commit or log) ---');
console.log(pkcs8Private);
console.log('--- end private key ---');
