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
python3 - "$TMP/port" "$TMP/api.log" <<'PY' &
import http.server, pathlib, sys

port_file, log_file = map(pathlib.Path, sys.argv[1:])
class Handler(http.server.BaseHTTPRequestHandler):
    def record(self, body=""):
        with log_file.open("a") as stream:
            stream.write(f"{self.command} {self.path}{' ' + body if body else ''}\n")
    def do_GET(self):
        self.record()
        self.send_response(200); self.end_headers(); self.wfile.write(b'{"id":1234}')
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0))).decode()
        self.record(body)
        self.send_response(201); self.end_headers(); self.wfile.write(b'{"token":"fake-installation-token"}')
    def log_message(self, *_): pass

server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
port_file.write_text(str(server.server_port))
server.serve_forever()
PY
SERVER_PID=$!
for _ in $(seq 1 100); do
    [ -s "$TMP/port" ] && break
    sleep 0.05
done
[ -s "$TMP/port" ] || { echo "fake GitHub App API did not publish its port" >&2; exit 1; }
PORT=$(cat "$TMP/port")
curl -fsS "http://127.0.0.1:$PORT/ready" >/dev/null

export KWR_GITHUB_APP=1 KWR_GITHUB_APP_ID=99 KWR_GITHUB_APP_KEY="$TMP/app.pem"
export KWR_GITHUB_APP_SLUG="${KWR_GITHUB_APP_SLUG:-plow-knightwatch}"
export KWR_GITHUB_APP_OWNER="${KWR_GITHUB_APP_OWNER:-plow-pbc}"
export BOT_USER="${KWR_GITHUB_APP_SLUG}[bot]"
export KWR_GITHUB_API_URL="http://127.0.0.1:$PORT"
export KWR_FAKE_GITHUB_APP_READY=1 KWR_GITHUB_APP_API_LOG="$TMP/api.log"
"$@"
