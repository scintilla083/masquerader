// End-to-end check on the real relay: the official SDK plays the dapp, masquerader plays the wallet.
// PROJECT_ID=… node tests/e2e.mjs <node_modules with @walletconnect/sign-client> <masquerader binary>
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtempSync, readFileSync, readdirSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
const [modules, binary] = process.argv.slice(2);
const sdk = createRequire(modules + '/')('@walletconnect/sign-client');
const SignClient = sdk.SignClient || sdk.default;
const PORT = Number(process.env.PORT || 8791), BASE = `http://127.0.0.1:${PORT}/api/`;
const EVM = '0xdAC17F958D2ee523a2206206994597C13D831ec7', TRON = 'TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t';
const data = mkdtempSync(join(tmpdir(), 'masquerader-'));
const server = spawn(binary, ['--port', PORT, '--data', data, '--no-open'], { stdio: 'inherit' });
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const api = async (path, method = 'GET', body) => {
  const response = await fetch(BASE + path, { method, body: typeof body === 'string' && path === 'wallets' ? body : JSON.stringify(body),
    headers: path === 'wallets' ? {} : { 'content-type': 'application/json' } });
  const answer = await response.json();
  if (!response.ok) throw new Error(answer.error);
  return answer;
};
const until = async (check, what) => {
  for (let i = 0; i < 200; i++) { const value = await check(); if (value) return value; await sleep(100); }
  throw new Error('timeout: ' + what);
};
const summary = async (id) => (await api('state')).sessions.find((s) => s.id === id);
const held = (id, method) => until(async () => (await api('sessions/' + id))
  .find((e) => e.type === 'request' && e.data.params.request.method === method)?.data.id, method);
const rejected = (error) => { assert.equal(error.code, 4001); return true; };

async function evmFlow(dapp) {
  const { uri, approval } = await dapp.connect({ optionalNamespaces: { eip155: {
    chains: ['eip155:1', 'eip155:56'], events: ['chainChanged'],
    methods: ['eth_sendTransaction', 'personal_sign', 'eth_signTypedData_v4', 'eth_chainId', 'eth_getBalance'] } } });
  const { id } = await api('sessions', 'POST', { uri, wallets: [EVM] });
  const { topic, namespaces } = await approval();
  assert.deepEqual(namespaces.eip155.accounts, [`eip155:1:${EVM}`, `eip155:56:${EVM}`]);
  const ask = (method, params, chainId = 'eip155:1') => dapp.request({ topic, chainId, request: { method, params } });

  const [chain, balance] = await Promise.all([ask('eth_chainId', [], 'eip155:56'), ask('eth_getBalance', [EVM, 'latest'])]);
  assert.equal(chain, '0x38'); assert.match(balance, /^0x[0-9a-f]+$/);

  const signature = ask('personal_sign', ['0x6869', EVM]);
  await api(`sessions/${id}/answer`, 'POST', { ids: [await held(id, 'personal_sign')], fake: true });
  assert.equal(await signature, '0x' + '0'.repeat(130));

  const sending = assert.rejects(ask('eth_sendTransaction', [{ from: EVM, to: EVM, value: '0x1', data: '0x' }]), rejected);
  await api(`sessions/${id}/answer`, 'POST', { ids: [await held(id, 'eth_sendTransaction')], fake: false });
  await sending;

  await api(`sessions/${id}/mode`, 'POST', 'fake');
  assert.equal(await ask('eth_sendTransaction', [{ from: EVM, to: EVM }]), '0x' + '0'.repeat(64));
  await api(`sessions/${id}/mode`, 'POST', 'reject');
  await assert.rejects(ask('eth_signTypedData_v4', [EVM, '{}']), rejected);

  await dapp.disconnect({ topic, reason: { code: 6000, message: 'bye' } });
  const end = await until(async () => { const s = await summary(id); return s.status === 'ended' && s; }, 'end');
  assert.deepEqual([end.signs, end.reads, end.reason], [4, 2, 'the site closed the session']);
  return id;
}

async function tronFlow(dapp) {
  const { uri, approval } = await dapp.connect({ requiredNamespaces: { tron: {
    chains: ['tron:0x2b6653dc'], methods: ['tron_signTransaction'], events: [] } } });
  const { id } = await api('sessions', 'POST', { uri, wallets: [EVM] });
  await until(async () => (await summary(id)).status === 'needs_wallet', 'needs_wallet');
  await api(`sessions/${id}/wallets`, 'POST', [TRON]);
  const { topic } = await approval();
  const transaction = { txID: 'ab', raw_data: { contract: [] }, raw_data_hex: '0a' };
  const signing = dapp.request({ topic, chainId: 'tron:0x2b6653dc',
    request: { method: 'tron_signTransaction', params: { address: TRON, transaction: { transaction } } } });
  await api(`sessions/${id}/answer`, 'POST', { ids: [await held(id, 'tron_signTransaction')], fake: true });
  assert.deepEqual(await signing, { ...transaction, signature: ['0'.repeat(130)] });
  const deleted = new Promise((done) => dapp.on('session_delete', (e) => e.topic === topic && done()));
  await api(`sessions/${id}/stop`, 'POST');
  await Promise.race([deleted, sleep(10000).then(() => { throw new Error('dapp not told about stop'); })]);
  return id;
}

// One-click sign-in of Reown AppKit: the simulator ignores it, the dapp must fall back to a plain session.
async function signInFlow(dapp) {
  const { uri, response } = await dapp.authenticate({ chains: ['eip155:1'], domain: 'example.com', uri: 'https://example.com',
    nonce: '12345678', methods: ['personal_sign'] });
  const { id } = await api('sessions', 'POST', { uri, wallets: [EVM] });
  const { session } = await Promise.race([response(), sleep(20000).then(() => { throw new Error('sign-in did not settle'); })]);
  assert.ok(session.namespaces.eip155.accounts.includes(`eip155:1:${EVM}`));
  await api(`sessions/${id}/stop`, 'POST');
  return id;
}

let code = 1;
try {
  await until(() => api('state').catch(() => false), 'server');
  await api('settings', 'PUT', { project_id: process.env.PROJECT_ID, wallet_name: 'MetaMask', mode: 'ask', rpc: {} });
  await api('wallets', 'POST', `${EVM} usdt\n${TRON}`);
  const foreign = await fetch(BASE + 'state', { headers: { origin: 'https://evil.example' } });
  assert.equal(foreign.status, 403);
  const metadata = { name: 'Test dapp', description: 'x', url: 'https://example.com', icons: [] };
  const dapp = await SignClient.init({ projectId: process.env.PROJECT_ID, metadata, logger: 'silent', storageOptions: { database: ':memory:' } });
  const ids = await Promise.all([evmFlow(dapp), tronFlow(dapp), signInFlow(dapp)]);
  assert.equal(readdirSync(join(data, 'sessions')).length, 3);
  const journal = readFileSync(join(data, 'sessions', ids[0] + '.jsonl'), 'utf8').trim().split('\n').map(JSON.parse);
  assert.equal(journal.filter((e) => e.type === 'request').length, 6);
  assert.equal(journal.filter((e) => e.type === 'responded').length, 6);
  console.log('E2E OK', data); code = 0;
} catch (error) { console.error('E2E FAIL', error); } finally { server.kill('SIGINT'); process.exit(code); }
