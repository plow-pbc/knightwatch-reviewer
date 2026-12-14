"""The rollout mirror copies only current regular rollouts and never follows links."""
import io
import os
import sys
import tarfile
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import export_codex_sessions as ecs  # noqa: E402

NOW = 1_791_000_000.0


def _write(path, text, mtime=NOW):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    os.utime(path, (mtime, mtime))


class ExportTest(unittest.TestCase):
    def test_mirrors_recent_regular_rollouts_only(self):
        with TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            src, dest, secret = tmp / "sessions", tmp / "dest", tmp / "auth.json"
            _write(secret, "oauth")
            _write(src / "2026/12/13/rollout-new.jsonl", '{"type":"session_meta"}\n')
            _write(src / "2026/10/01/rollout-old.jsonl", "old\n", NOW - ecs.RETAIN_S - 1)
            _write(src / "2026/12/13/notes.txt", "not a rollout\n")
            (src / "2026/12/13/rollout-link.jsonl").symlink_to(secret)
            os.link(secret, src / "2026/12/13/rollout-hardlink.jsonl")
            (tmp / "elsewhere").mkdir()
            _write(tmp / "elsewhere/rollout-planted.jsonl", "planted\n")
            (src / "2026/12/14").symlink_to(tmp / "elsewhere")

            buf = io.BytesIO()
            ecs.emit(str(src), NOW - ecs.RETAIN_S, buf)
            buf.seek(0)
            ecs.unpack(SimpleNamespace(read=lambda n=-1: buf.read(4096)), dest)   # pipe-sized reads
            self.assertEqual(buf.read(), b"")   # drained: docker exec blocks on unread padding

            got = sorted(str(p.relative_to(dest)) for p in dest.rglob("*") if p.is_file())
            self.assertEqual(got, ["2026/12/13/rollout-new.jsonl"])
            self.assertEqual((dest / got[0]).read_text(), '{"type":"session_meta"}\n')

    def test_unpack_refuses_anything_but_a_rollout_path(self):
        with TemporaryDirectory() as tmp:
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w") as tar:
                tar.addfile(tarfile.TarInfo("../escape.jsonl"), io.BytesIO())
            buf.seek(0)
            with self.assertRaises(ValueError):
                ecs.unpack(buf, Path(tmp) / "dest")
            self.assertFalse((Path(tmp) / "escape.jsonl").exists())

    def test_prune_drops_rollouts_past_retention(self):
        with TemporaryDirectory() as tmp:
            sessions = Path(tmp) / "codex-account-a/sessions"
            _write(sessions / "2026/10/01/rollout-old.jsonl", "old\n", NOW - ecs.RETAIN_S - 1)
            _write(sessions / "2026/12/13/rollout-new.jsonl", "new\n")
            ecs.prune(tmp, NOW)
            self.assertFalse((sessions / "2026/10/01/rollout-old.jsonl").exists())
            self.assertTrue((sessions / "2026/12/13/rollout-new.jsonl").exists())


if __name__ == "__main__":
    unittest.main()
