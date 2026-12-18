// The MCP server on the real relay: the official MCP client plays the agent, the official SDK the dapp.
// PROJECT_ID=… node tests/mcp.mjs <node_modules with @walletconnect/sign-client and
//   @modelcontextprotocol/sdk> <masquerader binary> [other node_modules with @modelcontextprotocol/sdk]
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
const [modules, binary, agentModules = modules] = process.argv.slice(2);
const agentRequire = createRequire(agentModules + '/');
const { Client } = agentRequire('@modelcontextprotocol/sdk/client/index.js');
const { StdioClientTransport } = agentRequire('@modelcontextprotocol/sdk/client/stdio.js');
const sdk = createRequire(modules + '/')('@walletconnect/sign-client'), SignClient = sdk.SignClient || sdk.default;
const EVM = '0xdAC17F958D2ee523a2206206994597C13D831ec7', PORT = process.env.PORT || '8796';
const data = mkdtempSync(join(tmpdir(), 'masquerader-'));
writeFileSync(join(data, 'settings.json'), JSON.stringify({ project_id: process.env.PROJECT_ID }));
const args = ['mcp', '--port', PORT, '--data', data];

// Clients of the 2026-07-28 revision send no initialize request.
async function modernClient() {
  const server = spawn(binary, ['mcp', '--port', String(Number(PORT) + 1), '--data', mkdtempSync(join(tmpdir(), 'masquerader-'))], { stdio: ['pipe', 'pipe', 'ignore'] });
  const exited = new Promise((done) => server.on('exit', done));
  const _meta = { 'io.modelcontextprotocol/protocolVersion': '2026-07-28', 'io.modelcontextprotocol/clientCapabilities': {}, 'io.modelcontextprotocol/clientInfo': { name: 'test', version: '1' } };
  let output = ''; server.stdout.on('data', (chunk) => { output += chunk; });
  const answer = async (id, method) => {
    server.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params: { _meta } }) + '\n');
    for (let i = 0; i < 50; i++) {
      const found = output.split('\n').slice(0, -1).map(JSON.parse).find((message) => message.id === id);
      if (found) return found;
      await new Promise((done) => setTimeout(done, 100));
    }
    throw new Error('no answer to ' + method);
  };
  const discovered = await answer(1, 'server/discover');
  assert.ok(discovered.result.supportedVersions.includes('2026-07-28'), JSON.stringify(discovered));
  assert.equal((await answer(2, 'tools/list')).result.tools.length, 11);
  server.stdin.end();
  assert.equal(await exited, 0, 'the server must stop when the client leaves');
}

let code = 1;
try {
  await modernClient();
  const agent = new Client({ name: 'test', version: '1' });
  await agent.connect(new StdioClientTransport({ command: binary, args, stderr: 'ignore' }));
  const { tools } = await agent.listTools();
  console.log(tools.map((tool) => tool.name).join(' '));
  assert.ok(tools.every((tool) => tool.description && tool.inputSchema.type === 'object'));
  const call = async (name, input = {}) => {
    const result = await agent.callTool({ name, arguments: input });
    if (result.isError) throw new Error(result.content[0].text);
    return JSON.parse(result.content[0].text);
  };
  await assert.rejects(call('connect', { link: 'https://example.com' }), /not a WalletConnect link/);
  await assert.rejects(call('get_session', { session_id: '../state' }), /not found/);
  await call('add_wallets', { addresses: EVM + ' whale' });

  const dapp = await SignClient.init({ projectId: process.env.PROJECT_ID, logger: 'silent', storageOptions: { database: ':memory:' },
    metadata: { name: 'Test', description: 'x', url: 'https://example.com', icons: [] } });
  const { uri, approval } = await dapp.connect({ optionalNamespaces: { eip155: { chains: ['eip155:1'], methods: ['eth_sendTransaction', 'personal_sign'], events: [] } } });
  const { session_id } = await call('connect', { link: uri });
  let view = await call('get_session', { session_id, wait_seconds: 20 });
  assert.equal(view.session.status, 'needs_wallet');
  await call('choose_wallets', { session_id, wallets: [EVM] });
  const { topic } = await approval();
  const ask = (method, params) => dapp.request({ topic, chainId: 'eip155:1', request: { method, params } });

  view = await call('get_session', { session_id, wait_seconds: 20, after_event: view.events_seen });
  assert.equal(view.session.status, 'connected');
  const waiting = call('get_session', { session_id, wait_seconds: 20, after_event: view.events_seen });
  const sent = ask('eth_sendTransaction', [{ from: EVM, to: EVM, data: '0x095ea7b3' + '0'.repeat(24) + EVM.slice(2).toLowerCase() + 'f'.repeat(64) }]);
  assert.ok((await call('list_wallets')).already_shown_to_sites.includes(EVM), 'a waiting call must not block others');
  view = await waiting;
  assert.deepEqual([view.requests[0].meaning, view.requests[0].waiting_for_answer], ['Token approval', true]);
  assert.equal((await call('get_raw_request', { session_id, request: 1 })).request.method, 'eth_sendTransaction');
  await call('answer_request', { session_id, request: 1, fake_signature: true });
  assert.equal(await sent, '0x' + '0'.repeat(64));

  await call('set_mode', { session_id, mode: 'reject' });
  await assert.rejects(ask('personal_sign', ['0x6869', EVM]), { code: 4001 });
  const closed = new Promise((done) => dapp.on('session_delete', done));
  await call('disconnect', { session_id }); await closed;
  view = await call('get_session', { session_id, wait_seconds: 10, after_event: 999 });
  assert.equal(view.session.status, 'ended');
  assert.deepEqual(view.requests.map((r) => [r.fake_signatures_sent, r.rejected]), [[1, 0], [0, 1]]);
  await agent.close();
  console.log('MCP OK'); code = 0;
} catch (error) { console.error('MCP FAIL', error); } finally { process.exit(code); }
