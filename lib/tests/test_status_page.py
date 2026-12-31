"""Tests for the status page: collector, model builder, renderer."""
import fcntl
import json
import os
import sqlite3
import subprocess
import tempfile
import sys
import time
import unittest
import unittest.mock
from datetime import datetime, timezone
from pathlib import Path
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import pipeline  # noqa: E402
import status_collect  # noqa: E402
import status_page  # noqa: E402

NOW = 1_791_000_000.0


def _w(path, obj):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(obj if isinstance(obj, str) else json.dumps(obj))


def run_name(repo, pr, epoch, sha="abc1234"):
    ts = time.strftime("%Y%m%dT%H%M%S000Z", time.gmtime(epoch))
    return f"{repo.replace('/', '_')}__{pr}__{ts}__{sha}"


class TestCollect(unittest.TestCase):
    def setUp(self):
        self.tmp = TemporaryDirectory()
        self.shared = Path(self.tmp.name)
        pool = self.shared / "pool"
        for acct in ("1", "2", "3", "4", "10"):
            (pool / acct).mkdir(parents=True)
        _w(pool / "1" / "usage.json", {"used_percent": 20.0, "resets_at": int(NOW) + 4 * 86400})
        _w(pool / "2" / "auth-offline", "")
        _w(pool / "3" / "throttle-paused-until", str(int(NOW) + 3600))
        _w(pool / "4" / "usage.json", {"used_percent": 12.0, "resets_at": int(NOW) - 86400})
        for acct in ("1", "2", "3", "4"):
            os.utime(pool / acct, (NOW - 60, NOW - 60))
        os.utime(pool / "10", (NOW - 3 * 3600, NOW - 3 * 3600))
        _w(self.shared / "queue.json", {"refreshed_at": NOW, "specs": [{"repo": "o/r", "pr_num": 1, "title": "t", "since": "2026-10-05T23:10:24Z"}]})
        runs = self.shared / "runs"
        good = runs / run_name("o/r", 7, NOW - 3600)
        _w(good / "meta.json", {"repo": "o/r", "pr_num": 7, "title": "x", "status": "completed",
                                "finished_at": "z", "timings": {"total": 450}})
        _w(good / "timings.json", {"intent": {"start": 100.0, "end": 114.0, "rc": 0},
                                   "security": {"start": 114.0, "end": 236.0, "rc": 0}})
        _w(good / "_skipped_angles.txt", "consumers\n")
        _w(good / "agents/aggregator/output.md", "## Review\nVERDICT: APPROVE\n")
        _w(runs / run_name("o/r", 7, NOW - 10 * 86400) / "agents/aggregator/output.md", "VERDICT: COMMENT\n")
        _w(runs / run_name("o/r", 7, NOW - 30 * 86400) / "agents/aggregator/output.md", "VERDICT: APPROVE\n")
        _w(runs / run_name("o/r", 20, NOW - 40 * 86400) / "agents/aggregator/output.md", "VERDICT: COMMENT\n")
        _w(runs / run_name("o/r", 21, NOW - 60 * 86400) / "agents/aggregator/output.md", "VERDICT: APPROVE\n")
        _w(runs / run_name("o/r", 8, NOW - 31 * 86400) / "meta.json", {"repo": "o/r"})  # outside 30d
        (runs / run_name("o/r", 9, NOW - 60)).mkdir()                                     # no meta.json
        _w(runs / run_name("o/r", 10, NOW - 60) / "meta.json", "{corrupt")                # corrupt meta
        _w(runs / run_name("o/r", 11, NOW - 60) / "meta.json", {"repo": "o/r", "pr_num": 11})
        _w(runs / run_name("o/r", 11, NOW - 60) / "timings.json", "{corrupt")             # corrupt timings
        (runs / "not-a-run-dir").mkdir()
        (runs / run_name("o/r", 11, NOW - 60) / "late-head-abort").touch()
        (runs / run_name("o/r", 7, NOW - 3600) / "skipped-angle-incremental").touch()
        _w(runs / run_name("o/r", 12, NOW - 60) / "meta.json", {"repo": "o/r", "pr_num": 12, "worker": "3"})  # running: lock held
        _w(self.shared / "locks" / "o_r__12", "")
        self.held = os.open(self.shared / "locks" / "o_r__12", os.O_RDONLY)
        fcntl.flock(self.held, fcntl.LOCK_EX)

    def tearDown(self):
        os.close(self.held)
        self.tmp.cleanup()

    def snap(self):
        return status_collect.collect(self.shared, NOW, "America/Los_Angeles", 0.2)

    def test_account_status_precedence(self):
        status = {a["account"]: a["status"] for a in self.snap()["accounts"]}
        self.assertEqual(status, {"1": "active", "2": "offline", "3": "throttled",
                                  "4": "active", "10": "not running"})

    def test_stale_or_missing_usage_reports_a_note_not_a_percentage(self):
        acct = {a["account"]: a for a in self.snap()["accounts"]}
        self.assertEqual(acct["1"]["used"], 20.0)
        for a in ("2", "4"):
            self.assertNotIn("used", acct[a])
            self.assertTrue(acct[a]["note"])

    def test_runs_window_and_malformed_dirs(self):
        runs = {r["pr"]: r for r in self.snap()["runs"]}
        self.assertEqual(sorted(runs), [7, 11, 12])   # 8 too old; 9/10 no usable meta; junk name skipped
        self.assertEqual([runs[p]["live"] for p in (7, 11, 12)], [False, False, True])  # only a held lock is live
        self.assertEqual(runs[7]["span"], {"intent": [0, 14], "security": [14, 136]})
        self.assertEqual(runs[7]["skipped"], ["consumers", "dead-code-search"])  # its only reader skipped
        self.assertEqual(runs[11]["span"], {})
        self.assertEqual([(runs[p]["late_abort"], runs[p]["skip_incr"]) for p in (7, 11)], [(False, True), (True, False)])

    def test_running_review_names_its_worker_and_the_image_its_os_and_models(self):
        snap = self.snap()
        self.assertEqual({r["pr"]: r["worker"] for r in snap["runs"]}[12], "3")
        self.assertTrue(snap["image"]["os"])
        self.assertEqual(snap["image"]["models"], [pipeline.MODEL, pipeline.MODEL_PINS["security"]])

    def test_windows_count_final_reviews_and_latest_verdict_per_pr(self):
        # Aborted rounds (no aggregator output) aren't reviews. Last 28d: PR 7's latest round approves.
        # Prior 28d: PR 7 approved, PR 20 commented. PR 21 is older than both windows.
        self.assertEqual(self.snap()["windows"], {"cur": {"reviews": 2, "prs": 1, "verdicts": 1, "approved": 1},
                                                  "prev": {"reviews": 2, "prs": 2, "verdicts": 2, "approved": 1}})

    def test_queue_passthrough(self):
        self.assertEqual(self.snap()["queue"]["specs"][0]["pr_num"], 1)

    def test_resolved_sources_reflect_current_searchability_and_operator_exclusions(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            checkout = root / "checkout"
            subprocess.run(["git", "init", "-q", str(checkout)], check=True)
            manifest = root / "repos.conf"
            manifest.write_text(
                'REPOS=("o/searchable" "o/excluded")\n'
                "declare -A SOURCE_PATHS=("
                f'["o/searchable"]={json.dumps(str(checkout))} '
                '["o/excluded"]="" '
                f'["o/missing"]={json.dumps(str(root / "missing"))})\n'
            )
            env = {"STATE_DIR": str(root), "REPOS_CONF_FILE": str(manifest),
                   "REVIEWER_LIB_DIR": str(Path(status_collect.__file__).parent), "KWR_CONFIG_REPO": ""}
            with unittest.mock.patch.dict(os.environ, env):
                resolved = status_collect.resolved_sources()

        self.assertEqual(resolved, ["o/excluded", "o/searchable"])


def run(pr, age, repo="o/r", total=450, finished=True, span=None, queued=None, live=False, worker=None):
    return {"t": NOW - age, "repo": repo, "pr": pr, "title": f"pr {pr}", "status": "completed" if finished else None,
            "finished_at": "z" if finished else None, "live": live, "queued_since": queued, "worker": worker, "total": total if finished else None,
            "span": span or {"intent": [0, 14], "security": [14, 136], "aggregator": [246, 436]}, "skipped": []}


def src(runs, **over):
    base = {"snapshot": {"collected_at": NOW, "accounts": [], "queue": {"specs": []}, "runs": runs,
                         "image": {"os": "Debian GNU/Linux 12 (bookworm)", "models": ["gpt-6.3-astra"]}},
            "bakeoff": {"specs": {"security": {"n": 10, "pub": 4, "after": 3}}, "weekly": {}, "critiques": [], "rows": 10, "crit": 0, "loved": 0, "holdup": []},
            "prompt_edits": {"security": [[NOW - 86400, "tune security"]]},
            "gh": {"core": {"limit": 5000, "remaining": 900, "reset": NOW + 60}, "graphql": {"limit": 5000, "remaining": 4998, "reset": NOW + 60}},
            "repos": []}
    base.update(over)
    return base


class TestBuild(unittest.TestCase):
    def test_late_head_aborts_and_skip_increments_count_over_seven_days(self):
        runs = [run(1, 3600) | {"late_abort": True, "skip_incr": True}, run(2, 8 * 86400) | {"late_abort": True}, run(3, 60)]
        tiles = status_page.build(src(runs), {}, NOW)["tiles"]
        self.assertEqual((tiles["late7"], tiles["incr7"]), (1, 1))

    def test_inflight_preserves_skipped_stages_for_progress(self):
        running = run(1, 300, finished=False, live=True)
        running["skipped"] = ["consumers", "security"]
        running["worker"] = "3"
        m = status_page.build(src([running]), {}, NOW)
        self.assertEqual(m["inflight"][0].get("skipped"), ["consumers", "security"])
        self.assertEqual(m["inflight"][0]["worker"], "3")   # places the review in its reviewer's box
        self.assertEqual(m["image"]["os"], "Debian GNU/Linux 12 (bookworm)")

    def test_inflight_is_a_held_lock_and_keeps_newest_per_pr(self):
        runs = [run(1, 2100, finished=False),                 # killed (restart or crash): its lock died with it
                run(2, 600, finished=False, live=True), run(2, 300, finished=False, live=True),  # newest wins
                run(3, 120, finished=True),                   # finished
                run(4, 1400, finished=False, live=True),      # running long
                run(5, 600, finished=False, live=True), run(5, 300)]  # a killed run superseded by a finished one
        s = src(runs)
        s["snapshot"]["queue"]["specs"] = [{"repo": "o/r", "pr_num": p, "title": "t", "since": "2026-10-01T00:00:00Z"} for p in (4, 6)]
        m = status_page.build(s, {}, NOW)
        self.assertEqual([(f["pr"], round(f["age"])) for f in m["inflight"]], [(4, 1400), (2, 300)])
        self.assertEqual([q["pr"] for q in m["queue"]["specs"]], [6])   # a claimed PR left in the queue snapshot isn't waiting
        self.assertTrue(m["inflight"][0]["stuck"])            # 1400s > 3 × 450s median
        self.assertFalse(m["inflight"][1]["stuck"])

    def test_slowest_five_order_and_min_reviews(self):
        runs = [run(i, 3600, repo=f"o/r{k}", total=100 * k) for k in range(1, 8) for i in range(3)]
        runs += [run(99, 3600, repo="o/two-only", total=99999)] * 2
        slow = status_page.build(src(runs), {}, NOW)["slow"]
        self.assertEqual([s["repo"] for s in slow], ["o/r7", "o/r6", "o/r5", "o/r4", "o/r3"])

    def test_prompt_edit_delta_and_thin_weeks(self):
        edit = datetime(2026, 9, 3, 12, tzinfo=timezone.utc).timestamp()   # a Thursday
        b = src([])["bakeoff"]
        b["specs"] = {"security": {"n": 400, "pub": 100, "after": 40}, "tests": {"n": 100, "pub": 50, "after": 10}}
        b["weekly"] = {"security": [["2026-08-17", 100, 10], ["2026-08-24", 100, 10],
                                    ["2026-08-31", 100, 90],                 # the edit's own week: in neither side
                                    ["2026-09-07", 100, 20], ["2026-09-14", 5, 5]]}  # thin week: counted, not drawn
        for edits, sec_delta in (({"security": [[edit, "tune"], [edit - 9e6, "older"]], "tests": []},
                                  {"last": "2026-09-03", "before": 10.0, "after": 23.8, "change": 13.8, "flag": "up"}),
                                 (None, None)):                              # git source failed
            with self.subTest(edits=edits is not None):
                s = src([], bakeoff=b)
                if edits is None:
                    del s["prompt_edits"]
                else:
                    s["prompt_edits"] = edits
                rows = {r["name"]: r for r in status_page.build(s, {}, NOW)["specialists"]["rows"]}
                self.assertEqual(rows["security"]["delta"], sec_delta)
                self.assertIsNone(rows["tests"]["delta"])                    # no edit inside the data
                self.assertEqual([w for w, _ in rows["security"]["yield_weekly"]],
                                 ["2026-08-17", "2026-08-24", "2026-08-31", "2026-09-07"])
                self.assertEqual(rows["security"]["edits"], None if edits is None else edits["security"])
        # Edit in the week before NOW's week; only "after" week is NOW's own (in-progress) — delta is None
        edit_before = datetime(2026, 9, 25, 12, tzinfo=timezone.utc).timestamp()  # Thursday, week before NOW's week
        b2 = src([])["bakeoff"]
        b2["specs"] = {"security": {"n": 100, "pub": 40, "after": 10}}
        b2["weekly"] = {"security": [["2026-09-07", 100, 5], ["2026-09-14", 100, 5],
                                     ["2026-09-21", 100, 8], ["2026-09-28", 100, 15]]}  # 2026-09-28 is incomplete (NOW is 2026-10-03 Sat, week ends 2026-10-05)
        s2 = src([], bakeoff=b2)
        s2["prompt_edits"] = {"security": [[edit_before, "tune"]], "tests": []}
        rows2 = {r["name"]: r for r in status_page.build(s2, {}, NOW)["specialists"]["rows"]}
        self.assertIsNone(rows2["security"]["delta"])  # only incomplete week after edit
        # A Monday edit at 18:54 excludes its own week from "after": that week's runs started on the old prompt
        s3 = src([], bakeoff=b)
        s3["prompt_edits"] = {"security": [[datetime(2026, 9, 7, 18, 54, tzinfo=timezone.utc).timestamp(), "tune"]]}
        self.assertEqual(status_page.build(s3, {}, NOW)["specialists"]["rows"][0]["delta"]["after"], 100.0)  # 2026-09-14 only

    def test_zones_split_at_the_median_specialist(self):
        dur_acted = {"fast-good": (90, 30), "slow-good": (300, 30), "fast-bad": (90, 5), "slow-bad": (300, 5), "mid": (150, 20)}
        b = src([])["bakeoff"]
        b["specs"] = {k: {"n": 100, "pub": 40, "after": a} for k, (_, a) in dur_acted.items()}
        span = {k: [0, d] for k, (d, _) in dur_acted.items()} | {"aggregator": [300, 400]}
        sp = status_page.build(src([run(1, 3600, span=span)], bakeoff=b), {}, NOW)["specialists"]
        self.assertEqual(sp["axes"], {"yield": 20.0, "runtime": 150})
        self.assertEqual({r["name"]: r["zone"] for r in sp["rows"]},
                         {"fast-good": "keep", "slow-good": "worth", "fast-bad": "noise", "slow-bad": "cut", "mid": "worth"})
        self.assertEqual([r["name"] for r in sp["rows"]][:2], ["fast-good", "slow-good"])   # sorted by edited-later yield
        r = sp["rows"][0]
        self.assertEqual((r["found"], r["edited"], r["edited_of_found"]), (40.0, 30.0, 75.0))

    def test_unaddressed_critique_is_one_newer_than_the_prompt(self):
        b = src([])["bakeoff"]
        b["critiques"] = [{"repo": "o/r", "pr": 1, "spec": "security", "ran_at_epoch": NOW - 3600},
                          {"repo": "o/r", "pr": 2, "spec": "security", "ran_at_epoch": NOW - 2 * 86400}]
        m = status_page.build(src([], bakeoff=b), {}, NOW)
        self.assertEqual([c["pr"] for c in m["feedback"]["unaddressed"]], [1])

    def test_blocking_holdup_counts_addressed_and_not_per_week(self):
        with tempfile.TemporaryDirectory() as d:
            db = f"{d}/bakeoff.db"
            subprocess.run(["bash", "-c", '. "$1"; store_init "$2"', "bash",
                            str(status_page.LIB / "bakeoff-store.sh"), db], check=True)
            con = sqlite3.connect(db)
            # (comment_id, specialist, severity, edited_after, offset from this week's Monday)
            for cid, spec, sev, ed, off in [(1, "security", "blocking", 1, "+0 days"), (2, "security", "blocking", 0, "+0 days"),
                                            (3, "tests", "blocking", 0, "+0 days"), (4, "tests", "blocking", 1, "+0 days"),
                                            (5, "tests", "medium", 1, "+0 days"), (6, "aggregator", "blocking", 1, "+0 days"),
                                            (7, "tests", "blocking", 1, "-50 days")]:   # the ninth week back: outside the table
                con.execute("INSERT INTO specialist_runs (repo, comment_id, specialist, pr_number, ran_at, edited_after, max_severity, "
                            "last_walked_at) VALUES ('o/r', ?, ?, 1, datetime('now', '-6 days', 'weekday 1', ?), ?, ?, '')",
                            (cid, spec, off, ed, sev))
            con.commit()
            [(_, n, addressed, not_addressed)] = status_page.source_bakeoff(db)["holdup"]
        self.assertEqual((n, addressed, not_addressed), (4, 2, 2))

    def test_red_rules(self):
        s = src([run(3, 120), run(4, 1400, finished=False, live=True)],
                repos=[{"repo": "o/r", "kid": "stale"}, {"repo": "o/fresh", "kid": "fresh"}, {"repo": "o/unindexed", "clone": False}])
        del s["bakeoff"]
        s["snapshot"]["queue"] = {"specs": [{"repo": "o/r", "pr_num": 5, "title": "t", "since": "2026-10-01T00:00:00Z"}]}
        s["snapshot"]["accounts"] = [
            {"account": "1", "status": "offline", "tick_age": 5, "state": "", "note": "x"},
            {"account": "2", "status": "active", "tick_age": 5, "state": "", "used": 50.0, "projected": 130.0, "resets_at": NOW + 9},
            {"account": "3", "status": "active", "tick_age": 5, "state": "", "used": 10.0, "projected": 40.0, "resets_at": NOW + 9},
            {"account": "4", "status": "not running", "tick_age": 9000, "state": "", "note": "x"},
            {"account": "5", "status": "throttled", "tick_age": 5, "state": "", "note": "x"}]
        m = status_page.build(s, {"bakeoff": "OperationalError: database is locked"}, NOW)
        self.assertIsNone(m["specialists"])                   # bakeoff failed: only its panels blank
        self.assertIsNotNone(m["anatomy"])
        self.assertFalse(m["queue"]["red"])                   # late, but reviews are still starting
        self.assertEqual([a["level"] for a in m["accounts"]], ["red", "ok", "ok", "red", "amber"])  # projection >100% colors its own cell, not the status
        self.assertTrue(m["gh"]["core"]["red"])               # 900/5000 = 18%
        self.assertFalse(m["gh"]["graphql"]["red"])
        self.assertEqual([r["red"] for r in m["repos"]], [True, False, False])  # no clone is neutral, not red
        # Every red thing, and only red things, lands in "needs attention" with an action.
        self.assertEqual([a["panel"] for a in m["attention"]],
                         ["bakeoff", "Reviewer 1", "Reviewer 4", "GitHub core", "o/r#4", "o/r"])
        self.assertTrue(all(a["cmd"].startswith("ssh ") for a in m["attention"]))

    def test_late_queue_is_red_only_when_the_fleet_stopped_claiming(self):
        for last_start, status, live, red in ((600, "active", False, False),     # busy: reviews still starting
                                              (3600, "active", False, True),     # stalled with capacity to spare
                                              (3600, "active", True, False),     # its one reviewer is mid-review
                                              (3600, "throttled", False, False)):  # every account paces
            with self.subTest(last_start=last_start, status=status, live=live):
                s = src([run(1, last_start, finished=not live, live=live)])
                s["snapshot"]["accounts"] = [{"account": "1", "status": status, "tick_age": 5, "state": "", "note": "x"}]
                s["snapshot"]["queue"] = {"specs": [{"repo": "o/r", "pr_num": 5, "title": "t", "since": "2026-10-01T00:00:00Z"}]}
                m = status_page.build(s, {}, NOW)
                self.assertTrue(m["queue"]["late"])
                self.assertEqual(m["queue"]["red"], red)
                self.assertEqual(any(a["panel"] == "Queue" for a in m["attention"]), red)

    def test_failed_source_nulls_only_its_panels(self):
        s = src([run(1, 3600)])
        del s["gh"]
        m = status_page.build(s, {"gh": "CalledProcessError: gh exited 4"}, NOW)
        self.assertIsNone(m["gh"])
        self.assertIsNotNone(m["anatomy"])
        self.assertEqual(m["errors"], {"gh": "CalledProcessError: gh exited 4"})
        s2 = src([])
        del s2["snapshot"]
        m2 = status_page.build(s2, {"snapshot": "RuntimeError: no running reviewer container"}, NOW)
        self.assertIsNone(m2["anatomy"])
        self.assertEqual([(r["name"], r["p50"], r["zone"]) for r in m2["specialists"]["rows"]], [("security", None, None)])
        self.assertIsNone(m2["specialists"]["axes"])

    def test_critical_path_gate_share_and_slack(self):
        a = {"intent": [0, 10], "security": [10, 100], "consumers": [50, 300], "aggregator": [300, 400]}
        b = {"intent": [0, 10], "security": [10, 200], "momentum": [5, 260], "aggregator": [210, 400]}
        killed = {"intent": [0, 10], "security": [10, 90]}              # aggregator never started
        m = status_page.build(src([run(1, 3600, span=a), run(2, 3600, span=b), run(3, 3600, span=b),
                                   run(4, 3600, span=killed)]), {}, NOW)
        n = m["anatomy"]["nodes"]
        self.assertEqual(n["consumers"]["gate"], 1.0)          # gated the one run it ran in; runs that skipped it don't dilute it
        self.assertEqual(n["security"]["gate"], 0.5)           # gated runs 2 and 3 of the 4 it ran in (incl. the killed one)
        self.assertEqual(n["momentum"]["gate"], 0)             # ends after the aggregator started: never the gate
        self.assertEqual(n["intent"]["gate"], 0)
        self.assertEqual(sorted(k for k, v in n.items() if v["critical"]), ["consumers", "security"])
        self.assertEqual(n["security"]["slack50"], 10)         # 200, 10, 10 → median 10
        self.assertEqual(m["anatomy"]["runtime_weekly"], {})   # 4 runs < MIN_WEEK_RUNS: no point drawn


class TestTokens(unittest.TestCase):
    def rollout(self, root, acct, day, model, inp, cached, out):
        lines = [{"type": "session_meta", "payload": {}}, {"type": "turn_context", "payload": {"model": model}},
                 {"type": "event_msg", "payload": {"type": "token_count", "info": {"total_token_usage": {
                     "input_tokens": inp, "cached_input_tokens": cached, "output_tokens": out}}}},
                 # trailing tool output that names the event must not be read as usage, nor hide the real count
                 {"type": "response_item", "payload": {"output": '"token_count" "total_token_usage" ' + "x" * 70000}}]
        _w(root / f"codex-account-{acct}/sessions/{day}/rollout-{acct}-{inp}.jsonl", "\n".join(map(json.dumps, lines)))

    def test_tokens_and_api_cost_by_window_across_accounts_and_cache(self):
        with TemporaryDirectory() as tmp:
            root, cache = Path(tmp), Path(tmp) / "days.json"
            prev = time.strftime("%Y/%m/%d", time.gmtime(NOW - 40 * 86400))
            old = time.strftime("%Y/%m/%d", time.gmtime(NOW - 20 * 86400))
            self.rollout(root, "a", old, "gpt-5.6-sol", 1_000_000, 900_000, 10_000)
            self.rollout(root, "b", old, "gpt-5.6-sol", 2_000_000, 1_000_000, 0)
            self.rollout(root, "a", time.strftime("%Y/%m/%d", time.gmtime(NOW)), "gpt-x", 500, 0, 5)
            self.rollout(root, "a", prev, "gpt-5.5", 7, 0, 0)
            self.rollout(root, "a", time.strftime("%Y/%m/%d", time.gmtime(NOW - 90 * 86400)), "gpt-5.5", 9, 0, 0)
            for _ in range(2):   # second build reads settled days from cache
                tok = status_page._scale(None, status_page.source_tokens(root, cache, NOW), NOW)["tokens"]
                self.assertEqual((tok["cur"]["input"], tok["cur"]["cached"]), (3_000_500, 1_900_000))
                # sol: 1.1M uncached × $4 + 1.9M cached × $0.40 + 10k out × $20; gpt-x has no price.
                self.assertAlmostEqual(tok["cur"]["cost"], 4.4 + 0.76 + 0.2)
                self.assertEqual(tok["cur"]["unpriced"], 505)
                self.assertEqual(tok["prev"]["input"], 7)

    def test_fleet_tokens_merge_private_homes_by_day_and_model(self):
        day = time.strftime("%Y-%m-%d", time.gmtime(NOW))
        replies = [json.dumps({day: {"gpt-5.6-sol": [10, 4, 2, 1]}}),
                   json.dumps({day: {"gpt-5.6-sol": [20, 6, 3, 2], "gpt-x": [1, 0, 1, 1]}})]
        with unittest.mock.patch.object(status_page, "_reviewer_containers", return_value=["reviewer-1", "reviewer-2"]), \
             unittest.mock.patch.object(status_page, "_run", side_effect=replies) as run:
            days = status_page.source_fleet_tokens(NOW)

        self.assertEqual(days[day]["gpt-5.6-sol"], [30, 10, 5, 3])
        self.assertEqual(days[day]["gpt-x"], [1, 0, 1, 1])
        for call in run.call_args_list:
            self.assertEqual(call.args[:2], ("docker", "exec"))
            self.assertIn("/home/codex-reviewer/.codex", call.args[-1])


class TestRepoHealth(unittest.TestCase):
    def test_owner_qualified_clone_wins_when_basename_belongs_to_another_repo(self):
        with TemporaryDirectory() as root:
            base = Path(root, "shared")
            qualified = Path(root, "two", "shared")
            for checkout, origin, review in ((base, "one/shared", False), (qualified, "two/shared", True)):
                subprocess.run(["git", "init", "-q", str(checkout)], check=True)
                subprocess.run(["git", "-C", str(checkout), "remote", "add", "origin",
                                f"git@github.com:{origin}.git"], check=True)
                commit = ["git", "-C", str(checkout), "-c", "user.name=Test", "-c",
                          "user.email=test@example.com", "commit"]
                subprocess.run([*commit, "--allow-empty", "-qm", "seed"], check=True)
                if review:
                    (checkout / "REVIEW.md").write_text("review\n")
                    subprocess.run(["git", "-C", str(checkout), "add", "REVIEW.md"], check=True)
                    subprocess.run([*commit, "-qm", "review"], check=True)

            rows = status_page.source_repos([run(1, 60, repo="two/shared")], root)

        two = next(row for row in rows if row["repo"] == "two/shared")
        self.assertTrue(two["clone"])
        self.assertTrue(two["review_md"])

    def test_short_checkout_without_origin_is_not_attributed_to_repo(self):
        with TemporaryDirectory() as root:
            subprocess.run(["git", "init", "-q", str(Path(root, "r"))], check=True)

            rows = status_page.source_repos([run(1, 60, repo="o/r")], root)

        self.assertFalse(rows[0]["clone"])

    def test_owner_qualified_clone_is_used_without_a_short_checkout(self):
        for state in ("absent", "non-checkout"):
            with self.subTest(state=state), TemporaryDirectory() as root:
                if state == "non-checkout":
                    Path(root, "r").mkdir()
                qualified = Path(root, "o", "r")
                subprocess.run(["git", "init", "-q", str(qualified)], check=True)
                subprocess.run(["git", "-C", str(qualified), "remote", "add", "origin",
                                "git@github.com:o/r.git"], check=True)

                rows = status_page.source_repos([run(1, 60, repo="o/r")], root)

                self.assertTrue(rows[0]["clone"])

    def test_kid_marker_reason(self):
        with TemporaryDirectory() as root:
            for name, marker in (("refreshing", "reason=refreshing\nindexed=abc"), ("failed", "reason=index-failed\n"),
                                 ("bare", ""), ("fresh", None)):
                kid = Path(root, name, ".keepitdry")
                kid.mkdir(parents=True)
                subprocess.run(["git", "init", "-q", str(Path(root, name))], check=True)
                subprocess.run(["git", "-C", str(Path(root, name)), "remote", "add", "origin",
                                f"git@github.com:o/{name}.git"], check=True)
                (kid / ".indexed-sha").write_text("abc")
                if marker is not None:
                    (kid / ".stale").write_text(marker)
            rows = status_page.source_repos([run(1, 60, repo=f"o/{n}") for n in ("refreshing", "failed", "bare", "fresh")], root)
            m = status_page.build(src([], repos=rows), {}, NOW)
        self.assertEqual({r["repo"]: (r["kid"], r["red"]) for r in m["repos"]},
                         {"o/refreshing": ("refreshing", False), "o/failed": ("stale", True),
                          "o/bare": ("stale", True), "o/fresh": ("fresh", False)})


    def test_unsearched_siblings_come_from_the_latest_run_and_only_gaps_need_attention(self):
        with TemporaryDirectory() as root:
            older, newer = Path(root, "older"), Path(root, "newer")
            for d, roots in ((older, "# coverage: full\no/a included .siblings/o/a\n"),
                             (newer, "# coverage: partial — included=1 missing=1\no/a included .siblings/o/a\n"
                                     "o/b missing no-source-path\no/c excluded allowlist\n")):
                d.mkdir()
                (d / "meta.json").write_text(json.dumps({"repo": "o/r", "pr_num": 1, "status": "completed", "finished_at": "z"}))
                (d / "search-roots.md").write_text(roots)
            runs = [status_collect.run_record(older, NOW - 600, Path(root)), status_collect.run_record(newer, NOW - 60, Path(root))]
            m = status_page.build(src([], repos=status_page.source_repos(runs, root)), {}, NOW)
        self.assertEqual(m["repos"][0]["unsearched"], [["o/b", "missing", "no-source-path"], ["o/c", "excluded", "allowlist"]])
        # The missing source path is a gap; the allowlist exclusion is intended and stays off the list.
        self.assertEqual([(a["panel"], a["text"]) for a in m["attention"] if a["panel"] == "o/r"], [("o/r", "1 sibling not searched")])

    def test_current_source_config_clears_historical_gap_without_rewriting_history(self):
        unsearched = [["o/b", "missing", "no-source-path"]]
        s = src([], repos=[{"repo": "o/r", "unsearched": unsearched}])
        s["snapshot"]["resolved_sources"] = ["o/b"]

        m = status_page.build(s, {}, NOW)

        self.assertEqual(m["repos"][0]["unsearched"], unsearched)
        self.assertEqual([a for a in m["attention"] if a["panel"] == "o/r"], [])

    def test_sibling_dropped_from_current_allowlist_clears_historical_gap(self):
        with TemporaryDirectory() as root:
            clone, rundir = Path(root, "r"), Path(root, "run")
            subprocess.run(["git", "init", "-q", str(clone)], check=True)
            subprocess.run(["git", "-C", str(clone), "remote", "add", "origin", "git@github.com:o/r.git"], check=True)
            (clone / ".knightwatch").mkdir()
            (clone / ".knightwatch" / "siblings").write_text("# allowlist\no/b  # still a sibling\n")
            subprocess.run(["git", "-C", str(clone), "add", ".knightwatch"], check=True)
            subprocess.run(["git", "-C", str(clone), "-c", "user.name=T", "-c", "user.email=t@example.com",
                            "commit", "-qm", "siblings"], check=True)
            rundir.mkdir()
            (rundir / "meta.json").write_text(json.dumps({"repo": "o/r", "pr_num": 1, "status": "completed", "finished_at": "z"}))
            (rundir / "search-roots.md").write_text("o/b missing no-source-path\no/retired missing no-source-path\n")
            runs = [status_collect.run_record(rundir, NOW - 60, Path(root))]

            m = status_page.build(src([], repos=status_page.source_repos(runs, root)), {}, NOW)

        self.assertEqual(len(m["repos"][0]["unsearched"]), 2)
        self.assertEqual([a["text"] for a in m["attention"] if a["panel"] == "o/r"], ["1 sibling not searched"])


class TestRender(unittest.TestCase):
    def test_snapshot_streams_current_source_readiness_helper(self):
        responses = ["knightwatch-reviewer-reviewer-1-1\n",
                     "source_path_searchable () { return 0; }\n", json.dumps({"ok": True})]
        with unittest.mock.patch.object(status_page, "_run", side_effect=responses) as run:
            self.assertEqual(status_page.gather_snapshot(), {"ok": True})

        docker_exec = run.call_args_list[-1].args
        self.assertIn("SOURCE_PATH_SEARCHABLE_SH=source_path_searchable () { return 0; }\n", docker_exec)

    def test_repo_without_clone_interpolates_not_searched_details(self):
        template = Path(__file__).resolve().parent.parent.joinpath("status_page.html").read_text()
        row = '<td colspan="3"><span class="none">Not indexed locally</span>${notSearched(r)}</td>'
        self.assertNotIn(f":'{row}'", template)
        self.assertIn(f":`{row}`", template)

    def test_hostile_title_is_inert(self):
        s = src([run(1, 600, finished=False, live=True)])
        s["snapshot"]["runs"][0]["title"] = '</script><img src=x onerror=alert(1)>'
        html = status_page.render(status_page.build(s, {}, NOW))
        self.assertNotIn("</script><img", html)
        self.assertEqual(html.count("</script>"), html.count("<script"))  # only the page's own tags close

    def test_main_isolates_a_failed_source_and_exits_nonzero(self):
        with TemporaryDirectory() as out, unittest.mock.patch.object(status_page, "source_gh", side_effect=RuntimeError("gh: not logged in")), \
             unittest.mock.patch.object(status_page, "gather_snapshot", return_value=src([])["snapshot"]), \
             unittest.mock.patch.object(status_page, "source_bakeoff", return_value=src([])["bakeoff"]), \
             unittest.mock.patch.object(status_page, "source_prompt_edits", return_value={}), \
             unittest.mock.patch.object(status_page, "source_repos", return_value=[]):
            rc = status_page.main(["--out", out, "--codex-root", out, "--token-cache", str(Path(out, "days.json"))])
            model = json.loads(Path(out, "status.json").read_text())
            html = Path(out, "index.html").read_text()
        self.assertEqual(rc, 1)
        self.assertIsNone(model["gh"])
        self.assertIsNotNone(model["tiles"])
        self.assertIn("RuntimeError: gh: not logged in", html)
