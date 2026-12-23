// Generates an Ed25519 signing key for the update feeds.
//
// Prints ONLY the private key (base64 PKCS#8) to stdout and nothing else, so it
// can go straight into Wrangler without ever being shown or saved:
//
//   node scripts/gen-update-keys.mjs | npx wrangler secret put UPDATE_SIGNING_KEY
//
// The public key is derived by the Worker: GET /api/update/pubkey
// (embed that value in the desktop app). Never write the private key to a file.
import { generateKeyPairSync } from 'node:crypto';

const { privateKey } = generateKeyPairSync('ed25519');
process.stdout.write(privateKey.export({ type: 'pkcs8', format: 'der' }).toString('base64'));
