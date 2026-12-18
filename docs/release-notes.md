The first release of Masquerader, a WalletConnect v2 wallet simulator that connects as any address, logs and decodes every request, and never signs.

- four ways to run it: browser tab, small window (`masquerader app`), console (`masquerader cli`) and MCP server for AI agents (`masquerader mcp`)
- connect by `wc:` link or a QR screenshot
- answer with a rejection or a fake signature made of zeros

| System | File |
|---|---|
| Windows 10 and 11 | `masquerader-windows-x86_64.zip` |
| macOS 11 and newer, Apple silicon and Intel | `masquerader-macos-universal.tar.gz` |
| Linux, any distribution | `masquerader-linux-x86_64.tar.gz`, `masquerader-linux-arm64.tar.gz` |

The builds are not signed with a paid certificate. On Windows choose More info, then Run anyway. On macOS run `xattr -d com.apple.quarantine masquerader` once in the unpacked folder.
