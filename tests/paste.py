"""Real Ctrl+V in a real browser: python3 tests/paste.py <masquerader binary> (needs playwright and Chrome)."""
import base64, pathlib, subprocess, sys, tempfile, time
from playwright.sync_api import sync_playwright

PORT, TOPIC = '8798', '7f6e504bfad60b485450578e05678ed3e8e8c4751d3c6160be17160d63ec90f9'
LINK, ADDRESS = f'wc:{TOPIC}@2?relay-protocol=irn&symKey={"ab" * 32}', 'TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t'
PICTURE = base64.b64encode(pathlib.Path(__file__).with_name('reown-qr.png').read_bytes()).decode()
server = subprocess.Popen([sys.argv[1], '--port', PORT, '--data', tempfile.mkdtemp(), '--no-open'])
time.sleep(0.7)
try:
    with sync_playwright() as p:
        browser = p.chromium.launch(executable_path='/usr/bin/google-chrome')
        for path in ['/', '/mini']:
            context = browser.new_context(permissions=['clipboard-read', 'clipboard-write'])
            page = context.new_page()
            page.goto(f'http://127.0.0.1:{PORT}{path}')
            page.wait_for_timeout(400)
            value = lambda field: page.input_value(field)

            def paste(text, field=None, tab=None):
                if tab and path == '/mini':
                    page.click(f'#tabs [data-tab={tab}]')
                page.evaluate('text => navigator.clipboard.writeText(text)', text)
                page.click(field) if field else page.evaluate('document.activeElement.blur()')
                page.keyboard.press('Control+v')
                page.wait_for_timeout(300)

            paste('c' * 32, '#project-id', 'settings')
            assert value('#project-id') == 'c' * 32
            paste(LINK, '#uri', 'requests')
            assert value('#uri') == LINK, value('#uri')
            paste(LINK, '#uri')
            assert value('#uri') == LINK, 'a second paste must replace the link'
            page.fill('#uri', '')
            paste(LINK, None, 'sessions')
            assert value('#uri') == LINK and page.is_visible('#uri')
            paste(ADDRESS + ' test', '#wallet-input', 'wallets')
            assert value('#wallet-input') == ADDRESS + ' test'
            page.fill('#wallet-input', '')
            paste(ADDRESS)
            assert page.locator('.wallet', has_text=ADDRESS).count() == 1
            page.click('#tabs [data-tab=requests]') if path == '/mini' else None
            for focus in ['#uri', None]:
                page.fill('#uri', '')
                page.evaluate('''async data => {
                  const blob = new Blob([Uint8Array.from(atob(data), c => c.charCodeAt(0))], {type: 'image/png'});
                  await navigator.clipboard.write([new ClipboardItem({'image/png': blob})]); }''', PICTURE)
                page.click(focus) if focus else page.evaluate('document.activeElement.blur()')
                page.keyboard.press('Control+v')
                for _ in range(50):
                    if value('#uri'):
                        break
                    page.wait_for_timeout(100)
                assert TOPIC in value('#uri')
            assert page.is_hidden('#error')
            print(path, 'PASTE OK')
        browser.close()
finally:
    server.terminate()
