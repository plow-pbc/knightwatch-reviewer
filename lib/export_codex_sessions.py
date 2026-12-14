"""Mirror each reviewer account's Codex rollouts into a host directory.

The OAuth homes are private to the in-container codex-reviewer UID (#346), so a
host-side usage reporter (tkmx's EXTRA_CODEX_CONFIGS) can no longer read their
sessions/. Root inside each reviewer can: this file is piped to it
(`docker exec -i <c> python3 - --emit ...`) and streams the account's recent
rollouts as a tar, which the host unpacks into <dest>/<account>/sessions.

The child UID writes that tree, so the emitter walks it without following
links and copies only regular files; the host unpacks with tarfile's "data"
filter. Run it before the reporter, e.g. as its ExecStartPre.
"""
import argparse
import errno
import os
import stat
import subprocess
import sys
import tarfile
import time
from pathlib import Path

CODEX_SESSIONS = "/home/codex-reviewer/.codex/sessions"
RETAIN_S = 35 * 86400   # covers the reporter's 28-day window
SETTLE_S = 3 * 3600     # re-copy files a review may still have been appending to
MARKER = ".exported-at"


def emit(root, cutoff, out):
    """Tar every regular rollout-*.jsonl under root modified at or after cutoff."""
    with tarfile.open(fileobj=out, mode="w|") as tar:
        for dirpath, _dirs, files, dfd in os.fwalk(root):
            for name in files:
                if not (name.startswith("rollout-") and name.endswith(".jsonl")):
                    continue
                try:
                    fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=dfd)
                except OSError as e:
                    if e.errno in (errno.ELOOP, errno.ENOENT):   # a symlink, or rotated away
                        continue
                    raise
                with os.fdopen(fd, "rb") as fh:
                    st = os.fstat(fh.fileno())
                    if not stat.S_ISREG(st.st_mode) or st.st_mtime < cutoff:
                        continue
                    info = tarfile.TarInfo(os.path.relpath(os.path.join(dirpath, name), root))
                    info.size, info.mtime, info.mode = st.st_size, st.st_mtime, 0o644
                    tar.addfile(info, fh)


def unpack(stream, sessions_dir):
    with tarfile.open(fileobj=stream, mode="r|") as tar:
        tar.extractall(sessions_dir, filter="data")


def prune(dest, now):
    """Drop mirrored rollouts older than the retention window, then empty day dirs."""
    for sessions in Path(dest).glob("*/sessions"):
        for path in sorted(sessions.rglob("*"), reverse=True):
            if path.is_file() and path.stat().st_mtime < now - RETAIN_S:
                path.unlink()
            elif path.is_dir() and not any(path.iterdir()):
                path.rmdir()


def _run(*cmd):
    return subprocess.run(cmd, check=True, capture_output=True, text=True, timeout=120).stdout


def reviewer_accounts(project):
    """{container: account} for each running reviewer, the account named by its Codex home bind."""
    names = sorted(n for n in _run("docker", "ps", "--filter", f"label=com.docker.compose.project={project}",
                                   "--format", "{{.Names}}").split() if n.startswith(f"{project}-reviewer-"))
    if not names:
        raise RuntimeError("no running reviewer container")
    fmt = '{{range .Mounts}}{{if eq .Destination "/home/codex-reviewer/.codex"}}{{.Source}}{{end}}{{end}}'
    return {n: Path(_run("docker", "inspect", "--format", fmt, n).strip()).name for n in names}


def export(dest, project, now):
    dest = Path(dest)
    dest.mkdir(mode=0o700, parents=True, exist_ok=True)
    script = Path(__file__).read_bytes()
    for container, account in reviewer_accounts(project).items():
        home = dest / account
        (home / "sessions").mkdir(parents=True, exist_ok=True)
        marker = home / MARKER
        cutoff = marker.stat().st_mtime - SETTLE_S if marker.exists() else now - RETAIN_S
        proc = subprocess.Popen(["docker", "exec", "-i", container, "python3", "-", "--emit", CODEX_SESSIONS,
                                 str(cutoff)], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        proc.stdin.write(script)
        proc.stdin.close()
        unpack(proc.stdout, home / "sessions")
        if proc.wait() != 0:
            raise RuntimeError(f"{container}: rollout export exited {proc.returncode}")
        marker.touch()
        os.utime(marker, (now, now))
        print(f"{account}: exported rollouts modified since {time.strftime('%F %T', time.localtime(cutoff))}")
    prune(dest, now)


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--emit", nargs=2, metavar=("ROOT", "CUTOFF"), help=argparse.SUPPRESS)
    p.add_argument("--dest", default=str(Path.home() / ".local/share/kwr-codex-homes"))
    p.add_argument("--project", default="knightwatch-reviewer")
    a = p.parse_args(argv)
    if a.emit:
        emit(a.emit[0], float(a.emit[1]), sys.stdout.buffer)
    else:
        export(a.dest, a.project, time.time())


if __name__ == "__main__":
    main()
