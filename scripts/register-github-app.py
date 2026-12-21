#!/usr/bin/env python3
"""One-shot GitHub App manifest receiver; run as root on wakeup."""
import argparse
import html
import http.server
import json
import os
import pathlib
import urllib.parse
import urllib.request

parser = argparse.ArgumentParser()
parser.add_argument("--config-env", required=True)
parser.add_argument("--key", required=True)
parser.add_argument("--public-url", default="https://wakeup.tail3b4d58.ts.net/knightwatch-app/")
parser.add_argument("--port", type=int, default=8790)
args = parser.parse_args()
if os.geteuid() != 0:
    parser.error("run as root so the private key is root-owned")

manifest = {
    "name": "plow-knightwatch",
    "url": "https://github.com/plow-pbc/knightwatch-reviewer",
    "redirect_url": args.public_url,
    "public": False,
    "default_permissions": {
        "contents": "read",
        "issues": "write",
        "pull_requests": "write",
        "statuses": "write",
    },
}


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        code = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query).get("code", [""])[0]
        if not code:
            action = "https://github.com/organizations/plow-pbc/settings/apps/new"
            body = (f'<form method="post" action="{action}">'
                    f'<input type="hidden" name="manifest" value="{html.escape(json.dumps(manifest), quote=True)}">'
                    '<button type="submit">Create private plow-knightwatch App in plow-pbc</button></form>')
            self.reply(200, body)
            return
        req = urllib.request.Request(
            f"https://api.github.com/app-manifests/{urllib.parse.quote(code)}/conversions",
            method="POST", headers={"Accept": "application/vnd.github+json"},
        )
        with urllib.request.urlopen(req, timeout=20) as response:
            app = json.load(response)
        key = pathlib.Path(args.key)
        key.parent.mkdir(parents=True, exist_ok=True)
        key.write_text(app["pem"])
        key.chmod(0o600)
        config = pathlib.Path(args.config_env)
        existing = config.read_text() if config.exists() else ""
        if "KWR_GITHUB_APP_ID=" in existing:
            raise RuntimeError(f"{config} already has GitHub App configuration")
        with config.open("a") as stream:
            stream.write(f"\nexport KWR_GITHUB_APP_ID={app['id']}\n")
            stream.write(f"export KWR_GITHUB_APP_SLUG={app['slug']}\n")
            stream.write(f"export KWR_GITHUB_APP_KEY={key}\n")
            stream.write("export KWR_GITHUB_APP=0\n")
        os.chmod(config, 0o600)
        install = f"https://github.com/apps/{app['slug']}/installations/new"
        self.reply(200, f'Key saved root-only. <a href="{install}">Install {app["slug"]} on plow-pbc</a>.')
        self.server.done = True

    def reply(self, status, body):
        payload = f"<!doctype html><meta charset=utf-8><title>KnightWatch App</title>{body}".encode()
        self.send_response(status)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *_):
        pass


server = http.server.HTTPServer(("127.0.0.1", args.port), Handler)
server.done = False
while not server.done:
    server.handle_request()
