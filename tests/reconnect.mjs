// The relay connection of the wallet is cut twice; requests sent meanwhile must still be answered.
// PROJECT_ID=… node tests/reconnect.mjs <node_modules with sign-client and ws> <masquerader binary>
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtempSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
const [modules, binary] = process.argv.slice(2);
const require = createRequire(modules + '/');
const sdk = require('@walletconnect/sign-client'), SignClient = sdk.SignClient || sdk.default;
const WS = require('ws'), PORT = 8794, EVM = '0xdAC17F958D2ee523a2206206994597C13D831ec7';
let pipes = [], connections = 0;
new WS.WebSocketServer({ port: 8795, host: '127.0.0.1' }).on('connection', (near, request) => {
  connections++;
  const far = new WS('wss://relay.walletconnect.org' + request.url), early = [];
  near.on('message', (m) => far.readyState === 1 ? far.send(m.toString()) : early.push(m.toString()));
  far.on('open', () => early.forEach((m) => far.send(m))).on('message', (m) => near.send(m.toString())).on('error', () => {});
  far.on('close', () => near.terminate()); near.on('close', () => far.terminate());
  pipes.push(near);
});
const server = spawn(binary, ['--port', PORT, '--data', mkdtempSync(join(tmpdir(), 'masquerader-')), '--no-open'],
  { env: { ...process.env, MASQUERADER_RELAY: 'ws://127.0.0.1:8795' }, stdio: 'ignore' });
const post = async (path, body, method = 'POST') => (await fetch(`http://127.0.0.1:${PORT}/api/${path}`,
  { method, body: path === 'wallets' ? body : JSON.stringify(body), headers: { 'content-type': path === 'wallets' ? 'text/plain' : 'application/json' } })).json();
let code = 1;
try {
  await new Promise((done) => setTimeout(done, 700));
  await post('settings', { project_id: process.env.PROJECT_ID }, 'PUT');
  await post('wallets', EVM);
  const dapp = await SignClient.init({ projectId: process.env.PROJECT_ID, logger: 'silent', storageOptions: { database: ':memory:' },
    metadata: { name: 'Test', description: 'x', url: 'https://example.com', icons: [] } });
  const { uri, approval } = await dapp.connect({ optionalNamespaces: { eip155: { chains: ['eip155:1'], methods: ['eth_chainId'], events: [] } } });
  await post('sessions', { uri, wallets: [EVM] });
  const { topic } = await approval();
  for (let cut = 1; cut <= 2; cut++) {
    pipes.forEach((pipe) => pipe.terminate()); pipes = [];
    const answer = dapp.request({ topic, chainId: 'eip155:1', request: { method: 'eth_chainId', params: [] } });
    const timeout = new Promise((_, fail) => setTimeout(() => fail(new Error('no answer after cut ' + cut)), 20000));
    assert.equal(await Promise.race([answer, timeout]), '0x1');
    assert.equal(connections, cut + 1);
  }
  console.log('RECONNECT OK'); code = 0;
} catch (error) { console.error('RECONNECT FAIL', error); } finally { server.kill('SIGINT'); process.exit(code); }
