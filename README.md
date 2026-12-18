<p align="center"><img src="docs/banner.svg" alt="Masquerader: the wallet that connects, listens and never signs" width="100%"></p>

<p align="center">
  <a href="https://github.com/scintilla083/masquerader/actions/workflows/ci.yml"><img src="https://github.com/scintilla083/masquerader/actions/workflows/ci.yml/badge.svg" alt="CI status"></a>
  <img src="https://img.shields.io/badge/Rust-1.88%2B-4a5158" alt="Rust 1.88 or newer">
  <img src="https://img.shields.io/badge/WalletConnect-v2-4a5158" alt="WalletConnect v2">
  <a href="#ai-agents-mcp"><img src="https://img.shields.io/badge/MCP-AI%20agent%20ready-4a5158" alt="MCP: ready for AI agents"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-4a5158" alt="MIT license"></a>
</p>

Masquerader is a WalletConnect v2 wallet simulator written in Rust. Give it any public address, connect
it to any site with a `wc:` link or a QR code, and watch what the site asks for. It decodes every request,
logs it in full, and can answer with a fake signature to see what comes next.

There are no private keys in the program, so it cannot sign anything or move any funds.

**AI-friendly:** a built-in [MCP server](#ai-agents-mcp) lets Claude Code, Cursor and any other MCP client
connect to sites, wait for requests, read them and answer, while you watch it live in the window.

![The small window with a decoded token approval waiting for an answer](docs/window.png)

## What it is for

### Look at a dapp through any wallet

Connect to 1inch or another dapp as any public address and see what it shows to that wallet: swap and
transfer history, balances, positions, limit orders. You need the address, not its keys. This works
wherever the site trusts the connected address; a site that asks for a signed login stays closed.

### Bait wallet drainers into showing their architecture

A drainer picks its attack by what the wallet holds. Connect as an address with the right assets and it
hands you its requests: native transfers, `approve`, `increaseAllowance`, `permit`, Permit2, NFT
`setApprovalForAll`, EIP-7702 delegation, TRON contract calls and permission changes.

Press **Fake sign** and the drainer receives zeros in place of a signature. If it believes them, it moves
on to its next step, and you collect the spender contracts, receivers and order of attack one by one.

### Debug your own dapp

See exactly what your frontend sends to a wallet, without clicking through a real one. Test how it handles
a rejection, a bad signature, a missing network or a transaction that never confirms. Plain address
impersonation shows you the page as another wallet; Masquerader also keeps the whole conversation:

- every request with its raw JSON, chain, time and number of repeats
- every answer that was sent, with fake signatures marked
- calldata and typed data explained, unlimited amounts highlighted
- protocol events: proposal, requested networks and methods, approval, disconnect

## Install

Download a build from the [latest release](https://github.com/scintilla083/masquerader/releases/latest)
and unpack it. Nothing else has to be installed, only the small window needs Chrome, Edge or Brave.

| System | File |
|---|---|
| Windows 10 and 11 | `masquerader-windows-x86_64.zip` |
| macOS 11 and newer, Apple silicon and Intel | `masquerader-macos-universal.tar.gz` |
| Linux, any distribution | `masquerader-linux-x86_64.tar.gz` or `masquerader-linux-arm64.tar.gz` |

The builds are not signed with a paid certificate, so the system may warn you on the first start:

- **Windows:** More info → Run anyway.
- **macOS:** run `xattr -d com.apple.quarantine masquerader` once in the unpacked folder.

Every release has a `SHA256SUMS` file. To build it yourself with Rust:

```bash
cargo install --git https://github.com/scintilla083/masquerader
```

You also need a free Project ID from [Reown](https://cloud.reown.com), the company behind WalletConnect.
Enter it once in the settings.

## Four ways to run it

| Command | Interface |
|---|---|
| `masquerader` | full view in a browser tab, http://127.0.0.1:8787 |
| `masquerader app` | small separate window, a quarter of the screen (needs Chrome or Chromium) |
| `masquerader cli` | console only, no browser and no server |
| `masquerader mcp` | tools for an AI agent |

1. Paste public addresses (EVM, TRON or Solana) and select one per network.
2. Open the site, choose WalletConnect and copy its link, or take a screenshot of the QR code.
3. Paste it with Ctrl+V and press **Connect**.

![The full view with wallets, sessions and decoded requests](docs/full.png)

<details>
<summary><b>Console example</b></summary>

```console
$ masquerader cli 'wc:…' --wallet 0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045
Link accepted, waiting for the site
Site: Free Airdrop https://example.com
Wallet shown to the site: 0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045
Connected
  reads eth_chainId eip155:1

#1 Token approval  eth_sendTransaction eip155:1
  From      0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045
  Contract  0xdAC17F958D2ee523a2206206994597C13D831ec7  (USDT (Ethereum))
  Function  approve(address,uint256)
  spender   0x000000000000000000000000000000000000dEaD
  amount    115792089237316195423570985008687907853269984665640564039457584007913129639935  (unlimited amount)
  waiting: f 1 fake signature, r 1 reject, j 1 JSON
f
#1 fake signature sent
```

| Command | Action |
|---|---|
| `f [n]`, `r [n]` | send a fake signature, reject |
| `m ask`, `m reject`, `m fake` | ask me, always reject, always fake |
| `w [n]` | list wallets, select one |
| `j [n]` | raw JSON of a request |
| `s`, `h`, `q` | disconnect, help, quit |

A link, a path to a QR picture or an address can be pasted at any time.

</details>

## AI agents (MCP)

Claude Code:

```bash
claude mcp add masquerader -- masquerader mcp
```

Other clients that start local servers:

```json
{ "mcpServers": { "masquerader": { "command": "masquerader", "args": ["mcp"] } } }
```

Then ask in plain words: *"Connect to this wc: link as 0x…, fake-sign whatever it asks for and list every
spender address you see."*

| Tool | What the agent can do |
|---|---|
| `list_wallets`, `add_wallets`, `get_balance` | pick an address with the right assets |
| `connect`, `choose_wallets`, `disconnect` | connect by link or QR screenshot, and leave |
| `get_session`, `list_sessions` | wait for requests and read them decoded |
| `get_raw_request` | get the untouched JSON |
| `answer_request`, `set_mode` | reject or send a fake signature |

**Watch it work.** If Masquerader is already open, the agent uses that copy and you see every step live.
Otherwise it starts its own, and `masquerader app` opens a window onto it. You can answer or disconnect
at any moment.

**Safe by design.** The agent never gets a key or a real signature, because there are none. Site names and
messages can contain instructions aimed at the AI: the server tells the agent to treat them as data, but
keep an eye on agents that also have access to your files or accounts.

It is built on [rmcp](https://github.com/modelcontextprotocol/rust-sdk), the official Rust SDK, and works
with clients of the 2026-07-28 protocol revision and older ones.

## How requests are answered

| Request | Answer |
|---|---|
| Reads: balances, `eth_call`, gas, chain ID | real data from public nodes |
| Signatures and transactions, **Reject** | error 4001, as if the user declined |
| Signatures and transactions, **Fake sign** | zeros of the right length |
| Unknown methods | always rejected |

Zeros are not a valid signature or a real transaction hash. A site that verifies the signature, or waits
for the transaction on chain, will notice.

## Logs

Each session is a JSONL file, one `{t, type, data}` event per line. The program prints the folder when it
starts: `~/.local/share/masquerader/sessions` on Linux, `~/Library/Application Support/masquerader/sessions`
on macOS, `%LOCALAPPDATA%\masquerader\sessions` on Windows. Requests are stored unchanged, so the file works as evidence and is easy to process:

```bash
jq -c 'select(.type == "request") | .data.params.request' session.jsonl
```

## Good to know

- **The site sees the address you use.** Drainers often stop serving a wallet or an IP after the first
  attempt, so choose the address carefully. The wallet list shows which ones were already used.
- **Investigations:** open hostile sites in an isolated browser. Masquerader only handles the wallet side.
- **Solana** requests are logged and answered, but not decoded yet.
- **Local only:** the interface listens on 127.0.0.1 and refuses requests from other sites.
- **Your own nodes** go to `settings.json` in the data folder: `"rpc": {"1": "https://…", "tron": "https://…"}`.

Use it for research, investigations and your own dapps. Do not use it to mislead people or services.

## Development

```bash
cargo test
PROJECT_ID=… node tests/e2e.mjs       <node_modules> target/debug/masquerader
PROJECT_ID=… node tests/cli.mjs       <node_modules> target/debug/masquerader
PROJECT_ID=… node tests/reconnect.mjs <node_modules> target/debug/masquerader
PROJECT_ID=… node tests/mcp.mjs       <node_modules> target/debug/masquerader
python3 tests/paste.py target/debug/masquerader
```

The Node scripts run on the real relay, with the official `@walletconnect/sign-client` playing the site.
`<node_modules>` is a folder where that package, `ws` and `@modelcontextprotocol/sdk` are installed.

## License

[MIT](LICENSE). Not affiliated with WalletConnect, Reown or any wallet or dapp mentioned here.
