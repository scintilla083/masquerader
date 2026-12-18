// The console interface on the real relay: link and answers are typed into stdin.
// PROJECT_ID=… node tests/cli.mjs <node_modules with @walletconnect/sign-client> <masquerader binary>
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtempSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
const [modules, binary] = process.argv.slice(2);
const sdk = createRequire(modules + '/')('@walletconnect/sign-client'), SignClient = sdk.SignClient || sdk.default;
const EVM = '0xdAC17F958D2ee523a2206206994597C13D831ec7';
const cli = spawn(binary, ['cli', '--data', mkdtempSync(join(tmpdir(), 'masquerader-'))], { stdio: ['pipe', 'pipe', 'inherit'] });
let output = ''; cli.stdout.on('data', (chunk) => { output += chunk; });
const exited = new Promise((done) => cli.on('exit', done));
const type = (line) => cli.stdin.write(line + '\n');
const seen = async (text) => {
  for (let i = 0; i < 200 && !output.includes(text); i++) await new Promise((done) => setTimeout(done, 100));
  assert.ok(output.includes(text), 'not printed: ' + text);
};
let code = 1;
try {
  type('id ' + process.env.PROJECT_ID); await seen('Project ID saved');
  const dapp = await SignClient.init({ projectId: process.env.PROJECT_ID, logger: 'silent', storageOptions: { database: ':memory:' },
    metadata: { name: 'Evil\x1b[2J', description: 'x', url: 'https://example.com', icons: [] } });
  const { uri, approval } = await dapp.connect({ optionalNamespaces: { eip155: { chains: ['eip155:1'], methods: ['eth_chainId', 'eth_sendTransaction', 'personal_sign'], events: [] } } });
  type(uri); await seen('Select a wallet');
  type(EVM);
  const { topic } = await approval();
  const ask = (method, params) => dapp.request({ topic, chainId: 'eip155:1', request: { method, params } });
  assert.equal(await ask('eth_chainId', []), '0x1');
  const tx = [{ from: EVM, to: EVM, data: '0x095ea7b3' + '0'.repeat(24) + EVM.slice(2).toLowerCase() + 'f'.repeat(64) }];
  const twice = Promise.all([ask('eth_sendTransaction', tx), ask('eth_sendTransaction', tx)]);
  await seen('#1 Token approval'); await new Promise((done) => setTimeout(done, 1500));
  type('f'); assert.deepEqual(await twice, Array(2).fill('0x' + '0'.repeat(64)));
  const signing = assert.rejects(ask('personal_sign', ['0x6869', EVM]), { code: 4001 });
  await seen('#2 Message signature'); type('r 2'); await signing;
  type('m reject'); await seen('Mode: reject everything');
  await assert.rejects(ask('personal_sign', ['0x6870', EVM]), { code: 4001 });
  const deleted = new Promise((done) => dapp.on('session_delete', done));
  type('q'); await deleted; assert.equal(await exited, 0);
  assert.ok(!output.includes('\x1b'), 'the site must not control the terminal');
  console.log(output + '\nCLI OK'); code = 0;
} catch (error) { console.error(output, 'CLI FAIL', error); } finally { cli.kill(); process.exit(code); }
