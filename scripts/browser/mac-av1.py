"""python3 scripts/browser/mac-av1.py [--require-av1] [--rtc]

--rtc also requires WebKit AV1 and HEVC senders for the local canvas loopbacks.
"""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading


class Fixture(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == '/':
            mime, data = 'text/html', b'<!doctype html><meta charset=utf-8><title>AV1</title>'
        elif self.path == '/probe.mjs':
            mime, data = 'text/javascript', Path('scripts/browser/mac-av1.mjs').read_bytes()
        elif re.fullmatch(r'/[a-z0-9-]+\.m?js', self.path):
            path = Path('src/browser') / self.path[1:]
            if not path.is_file():
                return self.send_error(404)
            mime, data = 'text/javascript', path.read_bytes()
        else:
            return self.send_error(404)
        self.send_response(200)
        self.send_header('Content-Type', mime)
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as work:
        binary = Path(work) / 'probe'
        subprocess.run(['xcrun', 'swiftc', '-parse-as-library', '-target', 'arm64-apple-macos14.0',
                        'desktop/macos/Sources/Noise/ServerAddress.swift',
                        'desktop/macos/Sources/Noise/MacBridgeProtocol.swift',
                        'scripts/browser/mac-av1.swift', '-o', binary], check=True)
        with ThreadingHTTPServer(('127.0.0.1', 0), Fixture) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            result = subprocess.run([binary, f'http://127.0.0.1:{server.server_port}/', *sys.argv[1:]], timeout=45)
            sys.exit(result.returncode)
