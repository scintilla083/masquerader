"""Starts a built program like a user would; needs no Project ID and no packages.
python3 tests/smoke.py <masquerader binary> [--app]   (--app also opens the Chrome window)"""
import json
import pathlib
import subprocess
import sys
import tempfile
import time
import urllib.request

binary = str(pathlib.Path(sys.argv[1]).resolve())
data = pathlib.Path(tempfile.mkdtemp(prefix="masquerader-"))
ADDRESS = "0xdAC17F958D2ee523a2206206994597C13D831ec7"


def wait(check, seconds=30):
    for _ in range(seconds * 5):
        try:
            if result := check():
                return result
        except OSError:
            pass
        time.sleep(0.2)
    raise SystemExit("timeout")


def http(port, path, body=None):
    request = urllib.request.Request(f"http://127.0.0.1:{port}{path}", data=body)
    return urllib.request.urlopen(request, timeout=5).read().decode()


server = subprocess.Popen([binary, "--no-open", "--port", "8841", "--data", data / "tab"])
try:
    state = wait(lambda: json.loads(http(8841, "/api/state")))
    assert state["wallets"] == []
    http(8841, "/api/wallets", ADDRESS.encode())
    http(8841, "/api/wallets", b"TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t")
    assert len(json.loads(http(8841, "/api/state"))["wallets"]) == 2
    assert "Masquerader" in http(8841, "/mini")
    print("interface OK")
finally:
    server.kill()

hello = {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "smoke", "version": "1"}}
messages = [
    {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": hello},
    {"jsonrpc": "2.0", "method": "notifications/initialized"},
    {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
]
agent = subprocess.Popen([binary, "mcp", "--port", "8842", "--data", data / "mcp"],
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
for message in messages:
    agent.stdin.write(json.dumps(message) + "\n")
    agent.stdin.flush()
answers = [json.loads(agent.stdout.readline()) for _ in range(2)]
assert len(answers[1]["result"]["tools"]) == 11, answers
agent.stdin.close()
assert agent.wait(10) == 0
print("mcp OK")

console = subprocess.run([binary, "cli", "--data", data / "cli"], input="", text=True, timeout=20)
assert console.returncode == 0
print("console OK")

if "--app" in sys.argv:
    app = subprocess.Popen([binary, "app", "--port", "8843", "--data", data / "app"])
    try:
        # Chrome writes its profile only when it has really started.
        wait(lambda: (data / "app/window/Local State").exists(), 60)
        time.sleep(5)
        assert app.poll() is None, "the program ended before its window"
        print("window OK")
    finally:
        app.kill()
