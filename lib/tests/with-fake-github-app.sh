#!/usr/bin/env bash
set -euo pipefail

TMP=$(mktemp -d)
SERVER_PID=
cleanup() {
    [ -z "$SERVER_PID" ] || kill "$SERVER_PID" 2>/dev/null || true
    rm -rf "$TMP"
}
trap cleanup EXIT

openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$TMP/app.pem" >/dev/null 2>&1
PORT=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')
python3 -c 'import http.server,sys
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200); self.end_headers(); self.wfile.write(b"{\"id\":1234}")
    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length", 0)))
        self.send_response(201); self.end_headers(); self.wfile.write(b"{\"token\":\"fake-installation-token\"}")
    def log_message(self, *_): pass
http.server.HTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()' "$PORT" &
SERVER_PID=$!
for _ in 1 2 3 4 5; do
    curl -fsS "http://127.0.0.1:$PORT/ready" >/dev/null && break
    sleep 0.1
done

export KWR_GITHUB_APP=1 KWR_GITHUB_APP_ID=99 KWR_GITHUB_APP_KEY="$TMP/app.pem"
export KWR_GITHUB_APP_SLUG=plow-knightwatch BOT_USER='plow-knightwatch[bot]'
export KWR_GITHUB_API_URL="http://127.0.0.1:$PORT"
"$@"
