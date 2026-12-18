// Regenerates tests/vectors.json with the official SDK:
// node tests/reference.mjs <node_modules with @walletconnect/utils and relay-auth> > tests/vectors.json
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';
const require = createRequire(pathToFileURL(process.argv[2] + '/'));
const utils = require('@walletconnect/utils');
const auth = require('@walletconnect/relay-auth');
const { x25519 } = createRequire(require.resolve('@walletconnect/utils'))('@noble/curves/ed25519');

const hex = (byte) => Buffer.alloc(32, byte).toString('hex');
const publicOf = (secret) => Buffer.from(x25519.getPublicKey(secret)).toString('hex');
const symKey = utils.deriveSymKey(hex(3), publicOf(hex(4)));
const message = '{"id":1,"héllo":"✓"}';
const jwt = await auth.signJWT('sub', 'wss://relay.walletconnect.org', 86400,
  auth.generateKeyPair(Buffer.alloc(32, 9)), 1700000000);
console.log(JSON.stringify({
  secretKey: hex(3), peerPublicKey: publicOf(hex(4)), publicKey: publicOf(hex(3)), symKey,
  topic: utils.hashKey(symKey), message,
  envelope: utils.encrypt({ symKey, message, iv: '05'.repeat(12) }), jwt,
}, null, 2));
