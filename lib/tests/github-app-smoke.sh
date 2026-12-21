#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
TMP="$(mktemp -d)"
trap 'kill "${SERVER_PID:-}" 2>/dev/null || true; rm -rf "$TMP"' EXIT

cat >"$TMP/gh" <<'SH'
#!/usr/bin/env bash
printf '%s\t%s\n' "${GH_TOKEN:-}" "$*" >>"$GH_LOG"
SH
chmod +x "$TMP/gh"
export PATH="$TMP:$PATH" GH_LOG="$TMP/gh.log" GH_TOKEN=operator-token

. "$ROOT/lib/github-app.sh"

KWR_GITHUB_APP=0
unset BOT_USER OPERATOR_USER
resolve_github_identity
[ "$BOT_USER" = srosro ] && [ "$OPERATOR_USER" = srosro ]
github_post plow-pbc/plow api repos/plow-pbc/plow/statuses/abc --method POST
grep -q $'^operator-token\tapi repos/plow-pbc/plow/statuses/abc --method POST$' "$GH_LOG"

openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$TMP/app.pem" >/dev/null 2>&1
cat >"$TMP/server.py" <<'PY'
import http.server, json, pathlib, sys

log = pathlib.Path(sys.argv[2])
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        log.write_text(log.read_text() + f"GET {self.path}\n" if log.exists() else f"GET {self.path}\n")
        self.send_response(200); self.end_headers()
        self.wfile.write(b'{"id":1234}')
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0))).decode()
        prior = log.read_text() if log.exists() else ""
        log.write_text(prior + f"POST {self.path} {body}\n")
        self.send_response(201); self.end_headers()
        self.wfile.write(b'{"token":"fake-installation-token"}')
    def log_message(self, *_): pass
http.server.HTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
PY
PORT=$(python3 - <<'PY'
import socket
s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()
PY
)
python3 "$TMP/server.py" "$PORT" "$TMP/api.log" & SERVER_PID=$!

export KWR_GITHUB_APP=1
export KWR_GITHUB_APP_SLUG=renamed-knightwatch
export KWR_GITHUB_APP_ID=99
export KWR_GITHUB_APP_KEY="$TMP/app.pem"
export KWR_GITHUB_API_URL="http://127.0.0.1:$PORT"
export BOT_USER=srosro
unset OPERATOR_USER
resolve_github_identity
[ "$BOT_USER" = 'renamed-knightwatch[bot]' ] && [ "$OPERATOR_USER" = srosro ]
github_post plow-pbc/plow pr comment 7 --repo plow-pbc/plow --body verdict

grep -q '^GET /repos/plow-pbc/plow/installation$' "$TMP/api.log"
grep -q '^POST /app/installations/1234/access_tokens ' "$TMP/api.log"
grep -q '"repositories": \["plow"\]' "$TMP/api.log"
grep -q $'^fake-installation-token\tpr comment 7 --repo plow-pbc/plow --body verdict$' "$GH_LOG"
grep -qv '^operator-token.*verdict' "$GH_LOG"

echo "PASS: GitHub App switch off/on identity + posting token"
