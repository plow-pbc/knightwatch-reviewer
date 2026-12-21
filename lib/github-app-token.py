#!/usr/bin/env python3
"""Mint one repository-scoped GitHub App installation token."""
import base64
import json
import os
import pathlib
import subprocess
import sys
import time
import urllib.parse
import urllib.request


def b64(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def request(method: str, path: str, bearer: str, body: dict | None = None) -> dict:
    base = os.environ.get("KWR_GITHUB_API_URL", "https://api.github.com").rstrip("/")
    req = urllib.request.Request(
        base + path,
        method=method,
        data=json.dumps(body).encode() if body is not None else None,
        headers={
            "Authorization": f"Bearer {bearer}",
            "Accept": "application/vnd.github+json",
            "X-GitHub-Api-Version": "2022-11-28",
        },
    )
    with urllib.request.urlopen(req, timeout=20) as response:
        return json.load(response)


repo = sys.argv[1]
owner, name = repo.split("/", 1)
now = int(time.time())
header = b64(b'{"alg":"RS256","typ":"JWT"}')
claims = b64(json.dumps({"iat": now - 60, "exp": now + 540, "iss": os.environ["KWR_GITHUB_APP_ID"]}, separators=(",", ":")).encode())
unsigned = f"{header}.{claims}"
key = pathlib.Path(os.environ.get("KWR_GITHUB_APP_KEY", "/root/.kwr/github-app.pem"))
signature = subprocess.run(
    ["openssl", "dgst", "-sha256", "-sign", str(key)],
    input=unsigned.encode(), check=True, capture_output=True,
).stdout
app_jwt = f"{unsigned}.{b64(signature)}"
installation = request("GET", f"/repos/{urllib.parse.quote(owner)}/{urllib.parse.quote(name)}/installation", app_jwt)["id"]
token = request(
    "POST",
    f"/app/installations/{installation}/access_tokens",
    app_jwt,
    {
        "repositories": [name],
        "permissions": {
            "contents": "read",
            "issues": "write",
            "pull_requests": "write",
            "statuses": "write",
        },
    },
)["token"]
print(token)
