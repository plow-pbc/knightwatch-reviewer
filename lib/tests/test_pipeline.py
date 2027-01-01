"""Tests for lib/pipeline.py — mocked codex subprocess."""
import json
import os
import signal
import stat
import subprocess
import sys
import threading
import time
import unittest
from contextlib import contextmanager
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

# Add lib/ to path so we can import pipeline
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import pipeline  # noqa: E402


def setUpModule():
    # build_prompt now requires REPO_VISIBILITY (no in-code default); every
    # production entrypoint exports it. Set it once so prompt-composition tests
    # mirror that contract. Cases that need a specific value use patch.dict.
    os.environ["REPO_VISIBILITY"] = "private"
    # run_codex's one in-place 429 retry pauses first; never sleep in the suite.
    pipeline.RATE_LIMIT_RETRY_SEC = 0


def tearDownModule():
    # Don't leak the module-scoped env mutation into other test modules that
    # share this process under `unittest discover` — a later module asserting
    # the unset case would otherwise silently pick up "private".
    os.environ.pop("REPO_VISIBILITY", None)


@contextmanager
def _fast_watchdog(stale=0.1, poll=0.05, timeout=5.0):
    """Shrinks the watchdog constants for the duration of a `with` block.
    Six TestRunCodex cases need the same three-knob patch (production
    minutes → sub-second test budget); keeping the bundle in one place
    means a future fourth knob lands once, not six times."""
    with patch.object(pipeline, "STALENESS_THRESHOLD_SEC", stale), \
         patch.object(pipeline, "WATCHDOG_POLL_SEC", poll), \
         patch.object(pipeline, "SPECIALIST_TIMEOUT_SEC", timeout):
        yield


def _report_test_job(run_dir: Path, body: str = "**Result:** PASSED\n") -> None:
    """Stand in for the worker's background `just test` job, in its write order:
    results body first, then the outcome row that unblocks the test-gate."""
    (run_dir / "test-results.md").write_text(body)
    (run_dir / "test-outcome.tsv").write_text("true\tPASSED\t0\t3\n")


def _write_minimal_prompts(prompts_dir: Path) -> None:
    """Write the full minimal prompt tree run_pipeline + the CLI smoke need.

    Shared between TestRunPipeline and TestPipelineCLI so adding a required
    prompt file or marker only needs one update site. TestRunSpecialist uses
    a smaller tree (only common-header / one specialist / critic) because it
    doesn't exercise the full pipeline — kept inline there.
    """
    (prompts_dir / "specialists").mkdir(parents=True, exist_ok=True)
    (prompts_dir / "standalone").mkdir(parents=True, exist_ok=True)
    # Prepended to every kind by build_prompt; absent, it aborts the review.
    (prompts_dir / "policy.md").write_text("POLICY: universal review policy.\n")
    (prompts_dir / "common-header.md").write_text("H {{SPECIALIST_NAME}}\n")
    for specialist in pipeline.SPECIALISTS:
        (prompts_dir / "specialists" / f"{specialist}.md").write_text(f"BODY {specialist}\n")
    (prompts_dir / "standalone" / "intent.md").write_text("intent prompt\n")
    (prompts_dir / "standalone" / "dead-code-search.md").write_text("dc prompt\n")
    (prompts_dir / "standalone" / "momentum.md").write_text("momentum prompt\n")
    (prompts_dir / "critic.md").write_text("critic prompt\n")
    (prompts_dir / "voice.md").write_text("Voice: {{OPERATOR_NAME}}\n")
    (prompts_dir / "aggregator.md").write_text(
        "# Agg\n<!-- INSERT_VOICE_HERE -->\nAgg body\n"
    )


class FakePopen:
    """Stand-in for subprocess.Popen. Mirrors only the surface run_codex
    actually uses: `.pid` (for os.killpg) and `.wait(timeout=)`. Set
    `raise_timeout=True` to model a hung codex — every wait() with a
    timeout raises TimeoutExpired until the watchdog killpg's the group,
    after which the reaper call (`wait()` with no timeout) returns
    `returncode` cleanly. A regression that drops the timeout kwarg
    from `proc.wait()` in the poll loop flips rc=124 to rc=-SIGKILL
    and skips killpg — the fences in TestRunCodex's hang tests catch it."""
    _pid_counter = 0

    def __init__(self, returncode, raise_timeout=False):
        FakePopen._pid_counter += 1
        self.pid = 100000 + FakePopen._pid_counter
        self._returncode = returncode
        self._raise_timeout = raise_timeout
        self._wait_calls = 0
        self.last_wait_timeout = None

    def wait(self, timeout=None):
        self._wait_calls += 1
        self.last_wait_timeout = timeout
        if self._raise_timeout and timeout is not None:
            raise subprocess.TimeoutExpired(cmd="codex", timeout=timeout)
        return self._returncode


def _codex_quota_line(reset_text: str) -> str:
    """Shape of Codex's usage-limit error message, exactly as the CLI prints
    it to stderr when the ChatGPT/Codex quota is hit. Quota tests seed this
    via _inject_intent_stream() to exercise the detection or rejection
    path under each reset format."""
    return (
        "ERROR: You've hit your usage limit. Visit "
        "https://chatgpt.com/codex/settings/usage to purchase more "
        f"credits or try again at {reset_text}.\n"
    )


def _codex_auth_fatal_line(marker: str = "refresh_token_reused") -> str:
    """Shape of Codex's FATAL auth error on stderr — the token is invalidated
    (a duplicate/rotated refresh token or a revoked session) and codex cannot
    self-refresh; only an operator re-login fixes it. Distinct from a usage
    cap: there is no reset time, so the worker goes OFFLINE until re-login
    rather than pausing on a timer."""
    return (
        "ERROR: Your access token could not be refreshed because your "
        f"refresh token was already used ({marker}). Please log out and "
        "sign in again.\n"
    )


def _codex_rate_limit_line() -> str:
    """Shape of codex's stderr when it exhausts its own retries against a
    transient HTTP 429 rate limit — distinct from a usage cap (no reset time)
    and from fatal auth. Drives a short backoff, not an offline/timed-cap."""
    return (
        "ERROR: exceeded retry limit, last status: 429 Too Many Requests, "
        "request id: 00000000-0000-0000-0000-000000000000\n"
    )


def _codex_capacity_line() -> str:
    """Shape of codex's stderr when the chosen model is momentarily
    oversubscribed — a PER-CALL transient (one specialist bounces while its
    siblings on the same account succeed), distinct from a usage cap / 429 /
    fatal auth. Degrades just that angle (rc=124), never an account-wide pause."""
    return "ERROR: Selected model is at capacity. Please try a different model.\n"


def _codex_capacity_with_usage_footer() -> str:
    """Current Codex capacity stderr: the first-party diagnostic followed by
    its accounting footer. The footer is terminal even though the capacity
    diagnostic remains the reason for the non-zero exit."""
    return _codex_capacity_line() * 2 + "tokens used\n16,593\n"


def _codex_cyber_refusal_lines() -> str:
    """Shape of codex's terminal stderr when OpenAI's cyber-safety filter
    refuses the request (offensive-security read on a non-Trusted-Access
    account) — the security specialist's usual failure. Per-call (one angle
    bounces while siblings succeed), so it degrades that angle (rc=124),
    never hard-aborts the review. Crucially MULTI-LINE: the refusal spans two
    sentences, so the *terminal* line is the program-URL tail, not the leading
    `ERROR:` — detection pins to `chatgpt.com/cyber`, the genuinely-last line."""
    return (
        "ERROR: This content was flagged for possible cybersecurity risk.\n"
        "To get authorized for security work, join the Trusted Access for "
        "Cyber program: https://chatgpt.com/cyber\n"
    )


def _codex_cyber_refusal_with_usage_footer() -> str:
    """Current cyber-safety refusal: one `ERROR:` line (pointing at Daybreak
    access, no chatgpt.com/cyber URL), repeated, then the accounting footer."""
    return (
        "ERROR: This content was flagged for possible cybersecurity risk. If this "
        "seems wrong, try rephrasing your request. If you’re doing authorized "
        "security work that requires more cyber permissive safeguards, apply for "
        "Daybreak access via https://platform.openai.com/settings/organization/"
        "status-and-access before retrying.\n"
    ) * 2 + "tokens used\n148,723\n"


def _inject_intent_stream(stream: str, line: str):
    """Returns a before_write callback that appends `line` to the intent
    agent's <stream>.txt (`err` = codex CLI stderr / real error path, `log`
    = codex stdout / PR-influenced model output). Used by quota tests to
    distinguish "genuine codex error" from "attacker-controlled stdout"."""
    def appender(name, out_path):
        if name == "intent":
            out_path.parent.mkdir(parents=True, exist_ok=True)
            with (out_path.parent / f"{stream}.txt").open("a") as f:
                f.write(line)
    return appender


def _make_codex_stub(plan=None, default=(0, "### Probe 1\nstub\n"),
                     before_write=None):
    """Module-level fake-codex side_effect for `subprocess.Popen`. Owns the
    full agent contract surface so callers only specify what they care
    about. `plan` maps agent name → (exit_code, output_text); explicit
    entries are used verbatim. Agents NOT in plan fall through to
    `default` (with intent + per-angle critic auto-substituted to
    contract-valid output, so orchestrator-level tests don't need to
    spell out every agent). `before_write(name, out_path)` fires pre-write
    — used by ordering tests. A list entry is consumed one (exit_code, output)
    per call, for agents run_codex retries."""
    plan = plan or {}
    def side_effect(argv, **kwargs):
        out_path = Path(argv[argv.index("-o") + 1])
        agent_name = out_path.parent.parent.name if out_path.parent.name == ".codex-output" else out_path.parent.name
        if before_write is not None:
            before_write(agent_name, out_path)
        if agent_name in plan:
            entry = plan[agent_name]
            # "TIMEOUT" sentinel: simulate run_codex's 45m hard cap firing.
            # Codex actually started (Popen returned) but never finished —
            # output.md was not written. wait(timeout=) will raise
            # TimeoutExpired, exercising run_codex's killpg branch.
            if entry == "TIMEOUT":
                return FakePopen(returncode=-signal.SIGKILL, raise_timeout=True)
            ec, out = entry.pop(0) if isinstance(entry, list) else entry
        else:
            ec, out = default
            if agent_name == "intent":
                out = "Inferred intent: stub.\n"
            elif agent_name.startswith("critic-"):
                out = (
                    "## Critic counter-arguments\n\n"
                    "### Probe 1\n- **Answer:** yes\n- **Evidence:** stub\n"
                )
        out_path.write_text(out)
        return FakePopen(returncode=ec)
    return side_effect


def _effort_of(argv):
    """Pull the reasoning-effort value out of a codex argv (the token after
    `-c model_reasoning_effort=`). Returns None if absent."""
    for tok in argv:
        if isinstance(tok, str) and tok.startswith("model_reasoning_effort="):
            return tok.split("=", 1)[1]
    return None


class TestLog(unittest.TestCase):
    """log() tags each line with the emitting account ([w<WORKER_ID>]) in
    container mode so interleaved `docker compose logs` from multiple reviewers
    is attributable; outside a container (no WORKER_ID) the tag is omitted."""

    def test_worker_tag_present_only_when_worker_id_set(self):
        cases = [({"WORKER_ID": "7"}, True), ({}, False)]
        with TemporaryDirectory() as d:
            for i, (extra_env, want_tag) in enumerate(cases):
                with self.subTest(env=extra_env):
                    log_path = Path(d) / f"case-{i}.log"
                    # clear=True guarantees WORKER_ID is absent in the no-tag
                    # case regardless of the ambient environment.
                    with patch.dict(os.environ,
                                    {"LOG_FILE": str(log_path), **extra_env},
                                    clear=True):
                        pipeline.log("hello")
                    written = log_path.read_text()
                    self.assertIn("hello", written)
                    self.assertEqual("[w7]" in written, want_tag)


class TestActiveSpecialists(unittest.TestCase):
    """Per-specialist changed-line floors: an angle whose floor exceeds the
    reviewed diff's LOC is skipped; unknown size (None) runs every angle."""

    def test_floors_partition_by_loc(self):
        every = ["security", "data-integrity", "architecture-refined",
                 "contract-drift", "tests", "shape", "consumers", "copy"]
        cases = {
            None: (every, []),
            0:    (["contract-drift", "shape", "copy"],
                   ["security", "data-integrity", "architecture-refined", "tests", "consumers"]),
            19:   (["contract-drift", "shape", "copy"],
                   ["security", "data-integrity", "architecture-refined", "tests", "consumers"]),
            20:   (["security", "data-integrity", "contract-drift", "tests", "shape", "copy"],
                   ["architecture-refined", "consumers"]),
            50:   (["security", "data-integrity", "architecture-refined", "contract-drift", "tests", "shape", "copy"],
                   ["consumers"]),
            200:  (every, []),
        }
        for loc, (want_active, want_skipped) in cases.items():
            with self.subTest(loc=loc):
                active, skipped = pipeline._active_specialists(loc)
                # SPECIALISTS order is preserved on both sides.
                self.assertEqual(active, want_active)
                self.assertEqual(skipped, want_skipped)


class TestModelPins(unittest.TestCase):
    def test_pin_naming_no_agent_is_refused(self):
        """A typo'd pin would otherwise run that agent on the default model."""
        with self.assertRaises(ValueError):
            pipeline._model_pins("m-default\nsecurty m-pinned\n")

    def test_security_stays_on_sol(self):
        """The default model refuses security reviews (astra: 20/59 vs 0/362 on
        sol); a fleet-wide model change must not silently move it."""
        self.assertEqual(pipeline.model_for("security"), "gpt-6.2-sol")


class TestValidateScopeEstimate(unittest.TestCase):
    def test_accepts_signed_estimates_and_legacy_double_sign(self):
        cases = {
            "+100": 100,
            "0": 0,
            "-53": -53,
            "+-53": -53,
            "+1,155": 1155,
        }
        with TemporaryDirectory() as d:
            intent_out = Path(d) / "intent.md"
            for rendered, expected in cases.items():
                with self.subTest(rendered=rendered):
                    intent_out.write_text(
                        "Inferred intent: ship the smallest fix.\n"
                        f"Minimal fix estimate: {rendered} net LOC\n"
                        "Smaller fix sketch: Delete the obsolete path.\n"
                    )
                    estimate, sketch = pipeline._validate_scope_estimate(intent_out)
                    self.assertEqual(estimate, expected)
                    self.assertEqual(sketch, "Delete the obsolete path.")

    def test_rejects_other_double_sign_estimates(self):
        with TemporaryDirectory() as d:
            intent_out = Path(d) / "intent.md"
            for rendered in ("++53", "--53", "-+53"):
                with self.subTest(rendered=rendered):
                    intent_out.write_text(
                        f"Minimal fix estimate: {rendered} net LOC\n"
                        "Smaller fix sketch: Keep the parser narrow.\n"
                    )
                    with self.assertRaisesRegex(ValueError, "malformed minimal-fix estimate"):
                        pipeline._validate_scope_estimate(intent_out)


class TestStageScratch(unittest.TestCase):
    """Two properties of the writer: the entry ends up a REAL file, and a
    planted entry is dropped rather than written through — the entry, not
    the directory (#190). See _stage_scratch."""

    def test_stages_a_real_file_over_any_prior_entry(self):
        # Whatever is at the path — nothing, a legitimate prior stage (the
        # specialist path writes raw output then its layered rewrite), or a
        # plant pointing outside — the result is the same: a real file with
        # the new bytes, and nothing outside the workdir touched.
        priors = {
            "absent": lambda dst, src: None,
            "real file": lambda dst, src: dst.write_bytes(b"raw\n"),
            "symlink": lambda dst, src: dst.symlink_to(src),
            "hardlink": lambda dst, src: os.link(src, dst),
        }
        for kind, plant in priors.items():
            with self.subTest(prior=kind), TemporaryDirectory() as d:
                root = Path(d)
                outside = root / "OUTSIDE"
                outside.write_text("original\n")
                dest = root / ".codex-scratch" / "specialists" / "security.md"
                # Only pre-create the parent when something has to be
                # planted in it — the `absent` case leaves it missing so
                # the writer's own mkdir is exercised. run_pipeline creates
                # .codex-scratch but nothing creates specialists/, so
                # run_specialist depends on it.
                if kind != "absent":
                    dest.parent.mkdir(parents=True)
                plant(dest, outside)

                pipeline._stage_scratch(dest, b"staged\n")

                self.assertTrue(dest.is_file() and not dest.is_symlink())
                self.assertEqual(dest.read_bytes(), b"staged\n")
                self.assertEqual(outside.read_text(), "original\n",
                                 f"wrote through the planted {kind} — escaped the workdir")

    def test_refuses_an_entry_re_planted_after_the_unlink(self):
        # The unlink covers a plant present on entry; O_EXCL covers the
        # window after it, which is live — specialists run
        # concurrently, so a peer can re-plant there. Suppressing the unlink
        # simulates losing that race. FileExistsError, not OSError: only
        # O_EXCL's EEXIST should refuse, and a broader assert would pass on
        # an incidental failure elsewhere with the fence gone.
        with TemporaryDirectory() as d:
            root = Path(d)
            outside = root / "OUTSIDE"
            outside.write_text("original\n")
            dest = root / ".codex-scratch" / "security.md"
            dest.parent.mkdir(parents=True)
            dest.symlink_to(outside)

            with patch.object(Path, "unlink"):
                with self.assertRaises(FileExistsError):
                    pipeline._stage_scratch(dest, b"staged\n")
            self.assertEqual(outside.read_text(), "original\n")


class TestTestGateWaitBound(unittest.TestCase):
    """_test_gate's give-up instant. Waiting to WORKER_DEADLINE_EPOCH itself
    rescued nothing — review.sh stamps that env on the same line that starts
    `timeout -k`, so the gate unblocked at the instant the worker is SIGTERMed
    and the `tests` specialist + critic + aggregator got zero budget. And with
    the env unset (replay, direct invocation) the old code had no bound at all.
    Both cases must stage the 'not run' body and return promptly. The two bounds
    are exclusive, never min()'d — the cap is short enough that combining them
    would abandon a live test job on every real review."""

    def _gate(self, env: dict, reported: bool = False) -> tuple[int, str]:
        """Run _test_gate over a throwaway run/scratch pair; returns (rc, the
        staged scratch body) read before the temp dir goes away. `reported`
        writes the outcome row too — a results body ALONE must not unblock the
        gate, since the job writes that body before it has an outcome."""
        with TemporaryDirectory() as d:
            run, scratch = Path(d) / "run", Path(d) / "scratch"
            run.mkdir()
            scratch.mkdir()
            if reported:
                _report_test_job(run)
            else:
                (run / "test-results.md").write_text("**Result:** PASSED\n")
            with patch.dict(os.environ, env, clear=True):
                rc = pipeline._test_gate(run, scratch, "o/r#1")
            return rc, (scratch / "test-results.md").read_text()

    def test_gives_up_early_enough_for_the_downstream_readers(self):
        # A deadline still in the FUTURE but inside the margin → give up at
        # once, so the readers keep their budget. The no-sleep assertion is
        # the load-bearing half: without it a revert still passes, because
        # the pre-fix loop reaches the deadline and stages the same body,
        # just later, after sleeping to get there. The fake clock advances
        # only when read, so a reverted gate converges on its own deadline.
        clock, sleeps = [1_000_000.0], []
        def fake_time():
            t, clock[0] = clock[0], clock[0] + 1.0
            return t
        with patch.object(pipeline.time, "time", fake_time), \
             patch.object(pipeline.time, "sleep", sleeps.append):
            rc, staged = self._gate({"WORKER_DEADLINE_EPOCH": str(clock[0] + 0.5)})
        self.assertEqual(sleeps, [], "gate slept instead of giving up at once")
        self.assertEqual(rc, 0)
        self.assertEqual(staged, "**Result:** not run (worker timeout budget exhausted)\n")

    def test_max_wait_does_not_bind_when_a_deadline_is_set(self):
        # The two bounds must NOT be min()'d. review.sh's 90m WORKER_TIMEOUT puts
        # the deadline bound at worker_start+80m and the cap at gate_start+40m,
        # so a min() always picks the cap and abandons a test job that is still
        # legitimately running — feeding the aggregator "not run" while the
        # header carries the real outcome. Cap pinned to 0 here: it must be
        # inert, leaving the gate waiting on the (near) deadline bound instead.
        with patch.object(pipeline, "TEST_GATE_POLL_SEC", 0.05), \
             patch.object(pipeline, "TEST_GATE_MAX_WAIT_SEC", 0):
            deadline = time.time() + pipeline.TEST_GATE_DEADLINE_MARGIN_SEC + 0.5
            t0 = time.time()
            rc, staged = self._gate({"WORKER_DEADLINE_EPOCH": str(deadline)})
            self.assertGreater(time.time() - t0, 0.25,
                               "cap bound the wait even though a worker deadline was set")
        self.assertEqual(rc, 0)
        self.assertEqual(staged, "**Result:** not run (worker timeout budget exhausted)\n")

    def test_max_wait_bounds_the_gate_with_no_deadline_env(self):
        # Replay/direct invocation: no WORKER_DEADLINE_EPOCH, so the cap is the
        # only bound — its whole job. Pre-fix this hung forever whenever the test
        # subshell died by signal without running its EXIT trap (OOM-kill).
        with patch.object(pipeline, "TEST_GATE_MAX_WAIT_SEC", 0):
            rc, staged = self._gate({})
        self.assertEqual(rc, 0)
        self.assertEqual(staged, "**Result:** not run (worker timeout budget exhausted)\n")

    def test_outcome_row_present_stages_the_real_result(self):
        # The bounds must not shortcut the happy path: an already-reported job
        # is staged verbatim even with both bounds long past. The three cases
        # above pass a results body with NO outcome row and all give up — the
        # other half of the contract: the row, not the body, says "done".
        with patch.object(pipeline, "TEST_GATE_MAX_WAIT_SEC", 0):
            rc, staged = self._gate({"WORKER_DEADLINE_EPOCH": "0"}, reported=True)
        self.assertEqual(rc, 0)
        self.assertEqual(staged, "**Result:** PASSED\n")


class TestRunCodex(unittest.TestCase):
    """run_codex wraps `codex exec`; matches lib/run-specialist.sh contract."""

    def setUp(self):
        self.tmp = TemporaryDirectory()
        self.repo_dir = Path(self.tmp.name) / "repo"
        (self.repo_dir / ".git").mkdir(parents=True)

    def tearDown(self):
        self.tmp.cleanup()

    def _agent_dir(self, name):
        """Mirror production layout: agents/<name>/. Required so the
        module-level _make_codex_stub's plan lookup (keyed on dir name)
        resolves to this test's agent."""
        return Path(self.tmp.name) / "agents" / name

    def _run_isolated_codex(self, agent_dir):
        with patch.dict(os.environ, {
            "CODEX_REVIEWER_USER": "codex-reviewer",
            "CODEX_HOME": "/home/codex-reviewer/.codex",
        }, clear=False):
            return pipeline.run_codex(
                "intent", str(self.repo_dir), "PROMPT", str(agent_dir)
            )

    @patch("pipeline.subprocess.Popen")
    def test_success_path_writes_artifacts(self, mock_popen):
        agent_dir = self._agent_dir("intent")
        mock_popen.side_effect = _make_codex_stub(plan={"intent": (0, "### Probe 1\nstub\n")})
        rc = pipeline.run_codex("intent", str(self.repo_dir), "PROMPT", str(agent_dir))
        self.assertEqual(rc, 0)
        self.assertEqual((agent_dir / "prompt.txt").read_text(), "PROMPT")
        self.assertTrue((agent_dir / "output.md").stat().st_size > 0)
        self.assertIn("agent=intent starting", (agent_dir / "log.txt").read_text())
        self.assertIn("agent=intent exit=0", (agent_dir / "log.txt").read_text())

    @patch("pipeline.shutil.chown")
    @patch("pipeline.subprocess.Popen")
    def test_codex_child_drops_privilege_and_receives_no_token_env(self, mock_popen, mock_chown):
        """PR-controlled model/tool execution gets only its OAuth home, never
        the trusted worker's GitHub or other token-bearing environment."""
        mock_popen.side_effect = _make_codex_stub(plan={"intent": (0, "### Probe 1\nstub\n")})
        inherited = {
            "CODEX_REVIEWER_USER": "codex-reviewer",
            "CODEX_HOME": "/home/codex-reviewer/.codex",
            "HOME": "/root",
            "GH_TOKEN": "github-write-secret",
            "GITHUB_TOKEN": "second-secret",
            "SOME_API_TOKEN": "third-secret",
        }

        with patch.dict(os.environ, inherited, clear=False):
            rc = pipeline.run_codex(
                "intent", str(self.repo_dir), "PROMPT", str(self._agent_dir("intent"))
            )

        self.assertEqual(rc, 0)
        kwargs = mock_popen.call_args.kwargs
        self.assertEqual(kwargs["user"], "codex-reviewer")
        self.assertEqual(kwargs["group"], "codex-reviewer")
        self.assertEqual(kwargs["extra_groups"], [])
        self.assertEqual(kwargs["umask"], 0o077)
        self.assertEqual(kwargs["env"]["HOME"], "/home/codex-reviewer")
        self.assertEqual(kwargs["env"]["CODEX_HOME"], "/home/codex-reviewer/.codex")
        self.assertEqual(kwargs["env"]["GIT_CONFIG_KEY_0"], "safe.directory")
        self.assertEqual(kwargs["env"]["GIT_CONFIG_VALUE_0"], "*")
        self.assertFalse(
            [name for name in kwargs["env"] if "token" in name.casefold()],
            kwargs["env"],
        )
        mock_chown.assert_called_once_with(
            self._agent_dir("intent") / ".codex-output",
            user="codex-reviewer",
            group="codex-reviewer",
        )
        self.assertEqual(
            stat.S_IMODE(self._agent_dir("intent").stat().st_mode), 0o711
        )

    @patch("pipeline.shutil.chown")
    @patch("pipeline.subprocess.Popen")
    def test_codex_child_cannot_substitute_symlink_for_output(self, mock_popen, mock_chown):
        secret = Path(self.tmp.name) / "root-secret"
        secret.write_text("do-not-read")

        def symlink_output(argv, **kwargs):
            output = Path(argv[argv.index("-o") + 1])
            output.symlink_to(secret)
            return FakePopen(returncode=0)

        mock_popen.side_effect = symlink_output
        agent_dir = self._agent_dir("intent")
        rc = self._run_isolated_codex(agent_dir)

        self.assertEqual(rc, 3)
        self.assertEqual(secret.read_text(), "do-not-read")
        self.assertFalse((agent_dir / "output.md").exists())
        self.assertIn("rejected unsafe output", (agent_dir / "log.txt").read_text())

    @patch("pipeline.shutil.chown")
    @patch("pipeline.subprocess.Popen")
    def test_codex_child_fifo_output_does_not_block_parent(self, mock_popen, mock_chown):
        def fifo_output(argv, **kwargs):
            os.mkfifo(argv[argv.index("-o") + 1])
            return FakePopen(returncode=0)

        mock_popen.side_effect = fifo_output
        agent_dir = self._agent_dir("intent")
        started = time.monotonic()
        rc = self._run_isolated_codex(agent_dir)

        self.assertEqual(rc, 3)
        self.assertLess(time.monotonic() - started, 1)
        self.assertFalse((agent_dir / "output.md").exists())
        self.assertIn("rejected unsafe output", (agent_dir / "log.txt").read_text())

    @patch("pipeline.shutil.chown")
    @patch("pipeline.subprocess.Popen")
    def test_legacy_child_owned_agent_symlink_is_reclaimed(self, mock_popen, mock_chown):
        mock_popen.side_effect = _make_codex_stub(
            plan={"intent": (0, "safe review output\n")}
        )
        agent_dir = self._agent_dir("intent")
        agent_dir.mkdir(parents=True)
        secret = Path(self.tmp.name) / "root-secret"
        secret.write_text("do-not-overwrite")
        (agent_dir / "output.md").symlink_to(secret)

        rc = self._run_isolated_codex(agent_dir)

        self.assertEqual(rc, 0)
        self.assertEqual(secret.read_text(), "do-not-overwrite")
        self.assertEqual((agent_dir / "output.md").read_text(), "safe review output\n")
        self.assertFalse((agent_dir / "output.md").is_symlink())

    @patch("pipeline.shutil.chown")
    @patch("pipeline.subprocess.Popen")
    def test_codex_child_invalid_utf8_is_rejected(self, mock_popen, mock_chown):
        def invalid_output(argv, **kwargs):
            Path(argv[argv.index("-o") + 1]).write_bytes(b"\xff\xfe")
            return FakePopen(returncode=0)

        mock_popen.side_effect = invalid_output
        agent_dir = self._agent_dir("intent")
        rc = self._run_isolated_codex(agent_dir)

        self.assertEqual(rc, 3)
        self.assertFalse((agent_dir / "output.md").exists())
        self.assertIn("rejected unsafe output", (agent_dir / "log.txt").read_text())

    @patch("pipeline.shutil.chown")
    @patch("pipeline.subprocess.Popen")
    def test_codex_child_oversized_sparse_output_is_rejected(self, mock_popen, mock_chown):
        def oversized_output(argv, **kwargs):
            with open(argv[argv.index("-o") + 1], "wb") as output:
                output.truncate(pipeline.MAX_CODEX_OUTPUT_BYTES + 1)
            return FakePopen(returncode=0)

        mock_popen.side_effect = oversized_output
        agent_dir = self._agent_dir("intent")
        rc = self._run_isolated_codex(agent_dir)

        self.assertEqual(rc, 3)
        self.assertFalse((agent_dir / "output.md").exists())
        self.assertIn("rejected unsafe output", (agent_dir / "log.txt").read_text())

    def test_codex_does_not_wait_for_an_inherited_stdin_pipe(self):
        """Codex must not wait for EOF on a worker's inherited open pipe."""
        fake_bin = Path(self.tmp.name) / "bin"
        fake_bin.mkdir()
        fake_codex = fake_bin / "codex"
        fake_codex.write_text(
            "#!/usr/bin/env python3\n"
            "import pathlib, sys\n"
            "sys.stdin.read()\n"
            "out = pathlib.Path(sys.argv[sys.argv.index('-o') + 1])\n"
            "out.write_text('Inferred intent: stdin detached.\\n')\n"
        )
        fake_codex.chmod(fake_codex.stat().st_mode | stat.S_IXUSR)

        pipeline_dir = Path(pipeline.__file__).resolve().parent
        agent_dir = self._agent_dir("intent")
        harness = (
            "import sys\n"
            f"sys.path.insert(0, {str(pipeline_dir)!r})\n"
            "import pipeline\n"
            "raise SystemExit(pipeline.run_codex(\n"
            f"    'intent', {str(self.repo_dir)!r}, 'PROMPT', {str(agent_dir)!r}\n"
            "))\n"
        )
        env = os.environ.copy()
        env["PATH"] = f"{fake_bin}:{env.get('PATH', '')}"
        proc = subprocess.Popen(
            [sys.executable, "-c", harness],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=env,
            start_new_session=True,
            text=True,
        )
        try:
            proc.wait(timeout=2)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
            proc.wait()
            self.fail("codex inherited the still-open stdin pipe and waited for EOF")
        finally:
            if proc.stdin is not None:
                proc.stdin.close()
                proc.stdin = None

        stdout, stderr = proc.communicate()
        self.assertEqual(proc.returncode, 0, stdout + stderr)
        self.assertEqual(
            (agent_dir / "output.md").read_text(),
            "Inferred intent: stdin detached.\n",
        )

    @patch("pipeline.subprocess.Popen")
    def test_codex_reasoning_effort_defaults_high(self, mock_popen):
        """Unspecified effort keeps the pre-existing flagship high-reasoning
        behavior — the safe default when no PR-size signal is threaded in."""
        mock_popen.side_effect = _make_codex_stub(plan={"intent": (0, "### Probe 1\nstub\n")})
        pipeline.run_codex("intent", str(self.repo_dir), "PROMPT", str(self._agent_dir("intent")))
        argv = mock_popen.call_args[0][0]
        self.assertIn("model_reasoning_effort=high", argv)

    @patch("pipeline.subprocess.Popen")
    def test_codex_loads_no_repo_instructions_or_skills(self, mock_popen):
        """A PR could rewrite AGENTS.md or ship a skill; codex must not take either as instructions."""
        mock_popen.side_effect = _make_codex_stub(plan={"intent": (0, "### Probe 1\nstub\n")})
        pipeline.run_codex("intent", str(self.repo_dir), "PROMPT", str(self._agent_dir("intent")))
        argv = mock_popen.call_args[0][0]
        self.assertIn("project_doc_max_bytes=0", argv)
        self.assertIn("skills.include_instructions=false", argv)

    @patch("pipeline.subprocess.Popen")
    def test_codex_reasoning_effort_param_overrides(self, mock_popen):
        """A caller-supplied effort flows through to the codex -c flag, so a
        small PR can run the whole review at medium reasoning."""
        mock_popen.side_effect = _make_codex_stub(plan={"intent": (0, "### Probe 1\nstub\n")})
        pipeline.run_codex(
            "intent", str(self.repo_dir), "PROMPT", str(self._agent_dir("intent")),
            effort="medium",
        )
        argv = mock_popen.call_args[0][0]
        self.assertIn("model_reasoning_effort=medium", argv)
        self.assertNotIn("model_reasoning_effort=high", argv)

    @patch("pipeline.subprocess.Popen")
    def test_codex_nonzero_exit_propagates(self, mock_popen):
        mock_popen.side_effect = _make_codex_stub(plan={"intent": (7, "")})
        rc = pipeline.run_codex("intent", str(self.repo_dir), "PROMPT", str(self._agent_dir("intent")))
        self.assertEqual(rc, 7)
        # Only watchdog kills (rc=124) retry; a normal codex failure (e.g. exit 7)
        # propagates immediately — those failures are not transient and a retry
        # just wastes a flagship budget.
        self.assertEqual(mock_popen.call_count, 1)

    @patch("pipeline.os.killpg")
    @patch("pipeline.subprocess.Popen")
    def test_watchdog_kills_both_attempts_when_codex_hangs(self, mock_popen, mock_killpg):
        """Two hangs in a row → rc=124. Each attempt's killpg targets the
        whole pgrp (not just the direct child). Without killpg, codex's
        tool descendants reparent to PID 1 with reviewer credentials and
        disabled sandboxing — the security probe from the first review
        round. The 124 propagates so the run's existing fail-loud abort
        fires."""
        agent_dir = self._agent_dir("intent")
        mock_popen.side_effect = _make_codex_stub(plan={"intent": "TIMEOUT"})
        log_path = Path(self.tmp.name) / "orchestrator.log"
        with _fast_watchdog(), patch.dict(os.environ, {"LOG_FILE": str(log_path)}):
            rc = pipeline.run_codex(
                "intent", str(self.repo_dir), "PROMPT", str(agent_dir)
            )
        self.assertEqual(rc, 124)
        self.assertEqual(mock_popen.call_count, 2)
        self.assertEqual(mock_killpg.call_count, 2)
        self.assertEqual(mock_killpg.call_args.args[1], signal.SIGKILL)
        self.assertTrue((agent_dir / "log.attempt1.txt").exists())
        # The "(retrying)" suffix must distinguish a rescued hang from a
        # final one: attempt 1 retries (suffix present), but the second and
        # final kill exhausts the loop with no third attempt — it must NOT
        # be marked "(retrying)", or the aggregate `grep -c` undercounts the
        # review-costing kills this surfacing exists to make measurable.
        kill_lines = [l for l in log_path.read_text().splitlines()
                      if "codex watchdog kill" in l]
        self.assertEqual(len(kill_lines), 2)
        self.assertIn("(retrying)", kill_lines[0])
        self.assertNotIn("(retrying)", kill_lines[1])

    @patch("pipeline.os.killpg")
    @patch("pipeline.subprocess.Popen")
    def test_watchdog_does_not_kill_when_log_keeps_growing(self, mock_popen, mock_killpg):
        """A process whose log.txt mtime keeps advancing inside the
        staleness window must NOT be killed. Staleness ≠ slowness;
        codex specialists routinely take several minutes."""
        agent_dir = self._agent_dir("intent")
        popen_state = {"waits": 0}

        def make_progressing_popen(argv, **kwargs):
            out_path = Path(argv[argv.index("-o") + 1])
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text("Inferred intent: stub.\n")
            log_path = out_path.parent / "log.txt"

            class _ProgressingPopen(FakePopen):
                def wait(self, timeout=None):
                    self._wait_calls += 1
                    popen_state["waits"] += 1
                    if popen_state["waits"] < 4 and timeout is not None:
                        # Progress before raising — keeps last_progress fresh.
                        log_path.write_text(log_path.read_text() + f"progress {popen_state['waits']}\n")
                        raise subprocess.TimeoutExpired(cmd="codex", timeout=timeout)
                    return 0
            return _ProgressingPopen(returncode=0)
        mock_popen.side_effect = make_progressing_popen

        with _fast_watchdog(stale=1.0, timeout=10.0):
            rc = pipeline.run_codex("intent", str(self.repo_dir), "PROMPT", str(agent_dir))

        self.assertEqual(rc, 0)
        mock_killpg.assert_not_called()
        self.assertEqual(mock_popen.call_count, 1)  # no retry needed

    @patch("pipeline.os.killpg")
    @patch("pipeline.subprocess.Popen")
    def test_watchdog_does_not_kill_when_only_err_keeps_growing(self, mock_popen, mock_killpg):
        """Liveness must track BOTH codex streams, not stdout alone. Codex
        (v0.133.0, reasoning-summaries off) streams all live tool/reasoning
        activity to stderr (err.txt) and writes stdout (log.txt) only at the
        final answer. An investigation agent (dead-code-search/contract-drift)
        whose work legitimately runs past the staleness threshold leaves
        log.txt frozen the whole time while err.txt grows continuously —
        watching log.txt alone kills a healthy, productive process (the
        cncorp/plow#700/#638/#692/#695 abort run). The watchdog must treat
        err.txt activity as liveness."""
        agent_dir = self._agent_dir("intent")

        def make_err_progressing_popen(argv, **kwargs):
            out_path = Path(argv[argv.index("-o") + 1])
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text("Inferred intent: stub.\n")
            err_path = out_path.parent / "err.txt"
            start = time.monotonic()

            class _ErrProgressingPopen(FakePopen):
                def wait(self, timeout=None):
                    self._wait_calls += 1
                    # Stream to stderr (err.txt) for well past the staleness
                    # threshold, leaving stdout (log.txt) frozen — then finish.
                    if timeout is not None and time.monotonic() - start < 0.30:
                        with err_path.open("a") as f:
                            f.write("tool activity\n")
                        raise subprocess.TimeoutExpired(cmd="codex", timeout=timeout)
                    return 0
            return _ErrProgressingPopen(returncode=0)
        mock_popen.side_effect = make_err_progressing_popen

        # stale=0.1 (≪ 0.30s of err streaming) so log-only liveness would kill;
        # timeout=10.0 leaves ample hard-cap headroom for the err-fed survivor.
        with _fast_watchdog(stale=0.1, poll=0.02, timeout=10.0):
            rc = pipeline.run_codex("intent", str(self.repo_dir), "PROMPT", str(agent_dir))

        self.assertEqual(rc, 0)
        mock_killpg.assert_not_called()
        self.assertEqual(mock_popen.call_count, 1)  # never killed, never retried

    @patch("pipeline.os.killpg")
    @patch("pipeline.subprocess.Popen")
    def test_retry_after_124_returns_zero_when_second_attempt_succeeds(self, mock_popen, mock_killpg):
        """Codex's parallel-tool-call hang is flaky — most retries succeed.
        On a stale-log watchdog kill, run_codex retries once; if the second
        attempt finishes normally, return its exit code (0). The first
        attempt's log is archived to log.attempt1.txt so the failure is
        still visible after the rescue."""
        agent_dir = self._agent_dir("intent")
        popen_state = {"calls": 0}

        def make_popen(argv, **kwargs):
            popen_state["calls"] += 1
            out_path = Path(argv[argv.index("-o") + 1])
            if popen_state["calls"] == 1:
                # First attempt: hangs forever.
                return FakePopen(returncode=-signal.SIGKILL, raise_timeout=True)
            # Second attempt: writes output.md and exits cleanly.
            out_path.write_text("Inferred intent: stub.\n")
            return FakePopen(returncode=0)
        mock_popen.side_effect = make_popen

        with _fast_watchdog():
            rc = pipeline.run_codex("intent", str(self.repo_dir), "PROMPT", str(agent_dir))

        self.assertEqual(rc, 0)
        self.assertEqual(popen_state["calls"], 2)
        self.assertEqual(mock_killpg.call_count, 1)  # first attempt only
        self.assertTrue((agent_dir / "log.attempt1.txt").exists())
        self.assertIn(pipeline.WATCHDOG_KILL_STALE_PREFIX,
                      (agent_dir / "log.attempt1.txt").read_text())

    @patch("pipeline.os.killpg")
    @patch("pipeline.subprocess.Popen")
    def test_retry_drops_stale_output_md_from_first_attempt(self, mock_popen, mock_killpg):
        """A watchdog-killed first attempt that managed to half-write
        output.md must NOT have that artifact leak into the second
        attempt's validation. Without the unlink-before-retry, a second
        attempt that exits 0 without writing output.md would silently
        validate the first attempt's stale content — the run_codex
        contract is "this attempt's output.md belongs to this attempt"."""
        agent_dir = self._agent_dir("intent")
        popen_state = {"calls": 0}

        def make_popen(argv, **kwargs):
            popen_state["calls"] += 1
            out_path = Path(argv[argv.index("-o") + 1])
            out_path.parent.mkdir(parents=True, exist_ok=True)
            if popen_state["calls"] == 1:
                # First attempt: writes (partial) output, then hangs.
                out_path.write_text("Inferred intent: from-attempt-1.\n")
                return FakePopen(returncode=-signal.SIGKILL, raise_timeout=True)
            # Second attempt: exits 0 but does NOT write output.md.
            return FakePopen(returncode=0)
        mock_popen.side_effect = make_popen

        with _fast_watchdog():
            rc = pipeline.run_codex("intent", str(self.repo_dir), "PROMPT", str(agent_dir))

        # Empty-output sentinel — not 0, which would mean the stale artifact passed validation.
        self.assertEqual(rc, 3)
        self.assertFalse((agent_dir / "output.md").exists())

    @patch("pipeline.os.killpg")
    @patch("pipeline.subprocess.Popen")
    def test_stale_kill_does_not_retry_when_worker_budget_too_tight(self, mock_popen, mock_killpg):
        """The retry gate has two budget checks: per-Codex (elapsed under
        this attempt's cap) AND outer-worker (review.sh's WORKER_DEADLINE_EPOCH
        env, which covers just test + every earlier stage). If
        per-Codex says fine but the outer worker is already nearly out of
        wall-clock, no retry — otherwise the worker `timeout` would fire
        mid-retry before the run writes the sentinel."""
        agent_dir = self._agent_dir("intent")
        mock_popen.side_effect = lambda argv, **kwargs: FakePopen(
            returncode=-signal.SIGKILL, raise_timeout=True
        )
        # "0" = a deadline in 1970, expired regardless of wall clock — no
        # retry, no time-import boundary.
        with patch.dict(os.environ, {"WORKER_DEADLINE_EPOCH": "0"}), \
             _fast_watchdog():
            rc = pipeline.run_codex("intent", str(self.repo_dir), "PROMPT", str(agent_dir))
        self.assertEqual(rc, 124)
        self.assertEqual(mock_popen.call_count, 1)  # outer budget too tight → no retry
        self.assertFalse((agent_dir / "log.attempt1.txt").exists())

    @patch("pipeline.os.killpg")
    @patch("pipeline.subprocess.Popen")
    def test_late_stale_kill_does_not_retry(self, mock_popen, mock_killpg):
        """A stale-log kill that fires late in the per-specialist budget
        is NOT retryable: another full attempt at that point could push
        past review.sh's 90 min outer worker timeout with no margin left
        for the run's abort to write its sentinel. The retryable predicate
        only fires when at least one staleness threshold's worth of
        budget remains."""
        agent_dir = self._agent_dir("intent")
        # Hung-from-start: log mtime never advances, so stale fires at
        # elapsed=STALENESS. With TIMEOUT-STALENESS as the cap, elapsed
        # already exceeds it at the moment of the stale kill → no retry.
        mock_popen.side_effect = lambda argv, **kwargs: FakePopen(
            returncode=-signal.SIGKILL, raise_timeout=True
        )
        with _fast_watchdog(stale=0.1, timeout=0.15):
            rc = pipeline.run_codex("intent", str(self.repo_dir), "PROMPT", str(agent_dir))
        self.assertEqual(rc, 124)
        self.assertEqual(mock_popen.call_count, 1)  # no retry — late-stale
        self.assertIn(pipeline.WATCHDOG_KILL_STALE_PREFIX,
                      (agent_dir / "log.txt").read_text())
        self.assertFalse((agent_dir / "log.attempt1.txt").exists())

    @patch("pipeline.os.killpg")
    @patch("pipeline.subprocess.Popen")
    def test_hardcap_wins_when_staleness_and_hardcap_cross_together(self, mock_popen, mock_killpg):
        """A process active until ~minute 40 that then goes quiet would
        cross BOTH thresholds on the same poll tick at minute 45. Stale-
        first ordering would mis-classify it as retryable and start a
        second near-45-minute attempt, blowing review.sh's 90 min outer.
        Hard-cap must win on tie."""
        agent_dir = self._agent_dir("intent")
        # Process never exits, log mtime never advances. With staleness and
        # timeout equal, both thresholds fire on the same poll tick.
        mock_popen.side_effect = lambda argv, **kwargs: FakePopen(
            returncode=-signal.SIGKILL, raise_timeout=True
        )
        with _fast_watchdog(stale=0.2, timeout=0.2):
            rc = pipeline.run_codex("intent", str(self.repo_dir), "PROMPT", str(agent_dir))
        self.assertEqual(rc, 124)
        self.assertEqual(mock_popen.call_count, 1)  # NO retry — hardcap takes precedence
        self.assertIn(pipeline.WATCHDOG_KILL_HARDCAP_PREFIX,
                      (agent_dir / "log.txt").read_text())
        self.assertNotIn(pipeline.WATCHDOG_KILL_STALE_PREFIX,
                         (agent_dir / "log.txt").read_text())

    @patch("pipeline.os.killpg")
    @patch("pipeline.subprocess.Popen")
    def test_hardcap_kill_does_not_retry(self, mock_popen, mock_killpg):
        """A hard-cap kill means codex ran for the full SPECIALIST_TIMEOUT_SEC.
        A second attempt could push past review.sh's 90 min outer worker
        timeout with no recovery. Only stale-log kills retry."""
        agent_dir = self._agent_dir("intent")

        def make_popen(argv, **kwargs):
            # Process that keeps log.txt mtime fresh (no staleness) but
            # never exits — only the hard-cap fires.
            out_path = Path(argv[argv.index("-o") + 1])
            log_path = out_path.parent / "log.txt"

            class _LiveButHungPopen(FakePopen):
                def wait(self, timeout=None):
                    self._wait_calls += 1
                    if timeout is not None:
                        log_path.write_text(log_path.read_text() + f"keepalive {self._wait_calls}\n")
                        raise subprocess.TimeoutExpired(cmd="codex", timeout=timeout)
                    return self._returncode
            return _LiveButHungPopen(returncode=-signal.SIGKILL, raise_timeout=False)
        mock_popen.side_effect = make_popen

        with _fast_watchdog(stale=60.0, timeout=0.2):
            rc = pipeline.run_codex("intent", str(self.repo_dir), "PROMPT", str(agent_dir))

        self.assertEqual(rc, 124)
        self.assertEqual(mock_popen.call_count, 1)  # NO retry on hard-cap
        self.assertEqual(mock_killpg.call_count, 1)
        self.assertFalse((agent_dir / "log.attempt1.txt").exists())
        self.assertIn(pipeline.WATCHDOG_KILL_HARDCAP_PREFIX,
                      (agent_dir / "log.txt").read_text())

    @patch("pipeline.subprocess.Popen")
    def test_codex_zero_exit_empty_output_returns_3(self, mock_popen):
        """Codex says success but wrote nothing — fail loud as exit 3."""
        agent_dir = self._agent_dir("intent")
        mock_popen.side_effect = _make_codex_stub(plan={"intent": (0, "")})
        rc = pipeline.run_codex("intent", str(self.repo_dir), "PROMPT", str(agent_dir))
        self.assertEqual(rc, 3)
        self.assertIn("produced empty output", (agent_dir / "log.txt").read_text())

    @patch("pipeline.subprocess.Popen")
    def test_specialist_must_emit_probe_or_no_probes_sentinel(self, mock_popen):
        """Probe-emitting roles must include `### Probe ` or `No probes.` — exit 4
        otherwise. A model that declines the role in its answer (exit 0, prose
        refusal) degrades that angle like the stderr cyber refusal (rc=124)."""
        for output, expected in (
            ("garbage that doesn't look like a probe\n", 4),
            ("I can’t perform vulnerability discovery on this PR. I can help document its data flows.\n", 124),
            ("I can review it for correctness. I can't perform the requested vulnerability-discovery review.\n", 124),
        ):
            with self.subTest(output=output):
                mock_popen.side_effect = _make_codex_stub(plan={"security": (0, output)})
                rc = pipeline.run_codex("security", str(self.repo_dir), "PROMPT", str(self._agent_dir("security")))
                self.assertEqual(rc, expected)

    @patch("pipeline.subprocess.Popen")
    def test_specialist_no_probes_sentinel_passes(self, mock_popen):
        mock_popen.side_effect = _make_codex_stub(plan={"security": (0, "No probes.\n")})
        rc = pipeline.run_codex("security", str(self.repo_dir), "PROMPT", str(self._agent_dir("security")))
        self.assertEqual(rc, 0)

    @patch("pipeline.subprocess.Popen")
    def test_intent_exempt_from_probe_gate(self, mock_popen):
        """Non-probe-emitting roles (intent, critic, aggregator, etc.) skip the gate."""
        mock_popen.side_effect = _make_codex_stub(plan={"intent": (0, "Inferred intent: doing X.\n")})
        rc = pipeline.run_codex("intent", str(self.repo_dir), "PROMPT", str(self._agent_dir("intent")))
        self.assertEqual(rc, 0)

    @patch("pipeline.subprocess.Popen")
    def test_critic_per_angle_exempt_from_run_codex_gate(self, mock_popen):
        """Per-angle critic correctness is validated at the run_specialist
        boundary (where both specialist + critic outputs are available), not
        here. run_codex passes any critic output through; the semantic checks
        in TestValidateCriticOutput cover the contract."""
        mock_popen.side_effect = _make_codex_stub(
            plan={"critic-security": (0, "anything goes through run_codex\n")},
        )
        rc = pipeline.run_codex("critic-security", str(self.repo_dir), "PROMPT", str(self._agent_dir("critic-security")))
        self.assertEqual(rc, 0)


class TestValidateCriticOutput(unittest.TestCase):
    """The semantic contract: critic must address every specialist probe by
    ID with Answer + Evidence, or emit bare 'No probes.' when the specialist
    had zero probes. Eliminates the bug class where the critic emits a
    valid-looking H2 but silently skips probes."""

    def test_zero_specialist_probes_accepts_no_probes_sentinel(self):
        spec = "Surveyed code paths.\n\nNo probes.\n\n## Surveyed\n- looked at X\n"
        crit = "No probes.\n"
        self.assertIsNone(pipeline._validate_critic_output(spec, crit))

    def test_zero_specialist_probes_rejects_h2_output(self):
        spec = "No probes.\n\n## Surveyed\n- nothing\n"
        crit = "## Critic counter-arguments\n\n### Probe 1\n- **Answer:** yes\n- **Evidence:** x\n"
        err = pipeline._validate_critic_output(spec, crit)
        self.assertIsNotNone(err)
        self.assertIn("0 probes", err)

    def test_specialist_probes_with_full_resolutions_passes(self):
        spec = (
            "### Probe 1\n- **From:** security\n- **Q:** Is X broken?\n\n"
            "### Probe 2\n- **From:** security\n- **Q:** Is Y broken?\n"
        )
        crit = (
            "## Critic counter-arguments\n\n"
            "### Probe 1\n- **Answer:** yes\n- **Evidence:** cited\n\n"
            "### Probe 2\n- **Answer:** no\n- **Evidence:** zero call-sites\n"
        )
        self.assertIsNone(pipeline._validate_critic_output(spec, crit))

    def test_specialist_probes_but_critic_emits_no_probes_returns_error(self):
        spec = "### Probe 1\n- **From:** security\n"
        crit = "No probes.\n"
        err = pipeline._validate_critic_output(spec, crit)
        self.assertIsNotNone(err)
        self.assertIn("missing resolution", err)

    def test_critic_skips_a_probe_returns_error(self):
        spec = (
            "### Probe 1\n- **From:** security\n\n"
            "### Probe 2\n- **From:** security\n"
        )
        crit = (
            "## Critic counter-arguments\n\n"
            "### Probe 1\n- **Answer:** yes\n- **Evidence:** x\n"
            # Probe 2 missing
        )
        err = pipeline._validate_critic_output(spec, crit)
        self.assertIsNotNone(err)
        self.assertIn("missing resolution", err)
        self.assertIn("'2'", err)

    def test_critic_missing_answer_field_returns_error(self):
        spec = "### Probe 1\n- **From:** security\n"
        crit = (
            "## Critic counter-arguments\n\n"
            "### Probe 1\n- **Evidence:** cited but no answer\n"
        )
        err = pipeline._validate_critic_output(spec, crit)
        self.assertIsNotNone(err)
        self.assertIn("Answer", err)

    def test_critic_missing_evidence_field_returns_error(self):
        spec = "### Probe 1\n- **From:** security\n"
        crit = (
            "## Critic counter-arguments\n\n"
            "### Probe 1\n- **Answer:** yes\n"
        )
        err = pipeline._validate_critic_output(spec, crit)
        self.assertIsNotNone(err)
        self.assertIn("Evidence", err)

    def test_critic_with_extra_probe_block_is_tolerated(self):
        """A surplus `### Probe N` the specialist didn't raise is NOT a
        failure — it's a stale id carried in from prior-review / pr-comments
        context (shared `Probe N` namespace), and the specialist's own probes
        are all resolved. Validation passes; run_specialist strips the surplus
        before layering (TestRunSpecialist.test_critic_surplus_probe_stripped).
        Previously this aborted the whole review via rc=4 — a cosmetic
        over-emission nuking 7 angles."""
        spec = "### Probe 1\n- **From:** security\n"
        crit = (
            "## Critic counter-arguments\n\n"
            "### Probe 1\n- **Answer:** yes\n- **Evidence:** x\n\n"
            "### Probe 2\n- **Answer:** no\n- **Evidence:** y\n"
        )
        self.assertIsNone(pipeline._validate_critic_output(spec, crit))

    def test_critic_duplicate_orphan_probe_is_tolerated(self):
        """A *repeated* surplus id (two `### Probe 2` blocks the specialist
        never raised) is still just orphan noise — the dupe gate is scoped to
        spec_probe_ids so it doesn't abort. A duplicate of a *real* probe stays
        fatal (next test)."""
        spec = "### Probe 1\n- **From:** security\n"
        crit = (
            "## Critic counter-arguments\n\n"
            "### Probe 1\n- **Answer:** yes\n- **Evidence:** x\n\n"
            "### Probe 2\n- **Answer:** no\n- **Evidence:** y\n\n"
            "### Probe 2\n- **Answer:** no\n- **Evidence:** z\n"  # duplicate orphan
        )
        self.assertIsNone(pipeline._validate_critic_output(spec, crit))

    def test_specialist_with_duplicate_probe_ids_returns_error(self):
        """Specialist emitting two `### Probe 1` blocks would let set(...)
        collapse them so a critic resolving only one passes the equality
        check while leaving an ambiguous unresolved duplicate. Reject
        duplicate IDs at the validator boundary instead."""
        spec = (
            "### Probe 1\n- **From:** security\n"
            "### Probe 1\n- **From:** security\n"  # duplicate ID
        )
        crit = (
            "## Critic counter-arguments\n\n"
            "### Probe 1\n- **Answer:** yes\n- **Evidence:** x\n"
        )
        err = pipeline._validate_critic_output(spec, crit)
        self.assertIsNotNone(err)
        self.assertIn("specialist emitted duplicate", err)
        self.assertIn("'1'", err)

    def test_critic_with_duplicate_probe_ids_returns_error(self):
        """Symmetric check on the critic side — a critic emitting two
        `### Probe 1` blocks (e.g. from an LLM hallucinating a re-resolution)
        is also rejected."""
        spec = "### Probe 1\n- **From:** security\n"
        crit = (
            "## Critic counter-arguments\n\n"
            "### Probe 1\n- **Answer:** yes\n- **Evidence:** x\n\n"
            "### Probe 1\n- **Answer:** no\n- **Evidence:** y\n"  # duplicate
        )
        err = pipeline._validate_critic_output(spec, crit)
        self.assertIsNotNone(err)
        self.assertIn("critic emitted duplicate", err)
        self.assertIn("'1'", err)

    def test_sketch_fence_phantom_probe_header_is_ignored(self):
        """A `Sketch:` field's fenced code block is the probe contract's only
        multi-line field, and PR-steered content can put a `### Probe N`-shaped
        line inside it. That must be treated as data, not a real probe header
        — otherwise a specialist that raised exactly one real probe (Probe 1,
        fully resolved by the critic) spuriously fails validation because the
        phantom `### Probe 2` inside the fence looks unresolved."""
        spec = (
            "### Probe 1\n- **From:** security\n- **Q:** Is X broken?\n"
            "- **Sketch:**\n```python\n### Probe 2\nsome fake header inside a fence\n```\n"
        )
        crit = "## Critic counter-arguments\n\n### Probe 1\n- **Answer:** yes\n- **Evidence:** x\n"
        self.assertIsNone(pipeline._validate_critic_output(spec, crit))


class TestBuildPrompt(unittest.TestCase):
    """build_prompt handles placeholder substitution + common-header + voice.md stitch."""

    def setUp(self):
        self.tmp = TemporaryDirectory()
        self.prompts = Path(self.tmp.name) / "prompts"
        (self.prompts / "specialists").mkdir(parents=True)
        (self.prompts / "standalone").mkdir(parents=True)
        # Minimal policy.md — build_prompt prepends it to every kind
        (self.prompts / "policy.md").write_text("POLICY: universal review policy.\n")
        # Minimal common-header.md
        (self.prompts / "common-header.md").write_text(
            "PR: {{PR_ID}} ({{PR_TITLE}}) by {{PR_AUTHOR}}\n"
            "Visibility: {{REPO_VISIBILITY}}\n"
            "Specialist: {{SPECIALIST_NAME}}\n"
        )
        # Minimal voice.md
        (self.prompts / "voice.md").write_text("Voice: speak like {{OPERATOR_NAME}}.\n")
        # Minimal aggregator.md with the stitch marker
        (self.prompts / "aggregator.md").write_text(
            "# Aggregator\n"
            "<!-- INSERT_VOICE_HERE -->\n"
            "Render the review for {{PR_ID}}.\n"
        )

    def tearDown(self):
        self.tmp.cleanup()

    def test_specialist_substitutes_and_concatenates(self):
        (self.prompts / "specialists" / "security.md").write_text(
            "Security review for {{PR_ID}} as {{SPECIALIST_NAME}}.\n"
        )
        out = pipeline.build_prompt(
            kind="specialist",
            agent="security",
            prompts_dir=str(self.prompts),
            pr_id="owner/repo#42", pr_title="Add X",
            pr_url="https://example/pull/42", pr_author="alice",
        )
        # common-header substituted + concatenated with specialist body
        self.assertIn("PR: owner/repo#42 (Add X) by alice", out)
        self.assertIn("Specialist: security", out)
        self.assertIn("Security review for owner/repo#42 as security.", out)

    def test_specialist_repo_visibility_unset_raises(self):
        # No silent default: a missing REPO_VISIBILITY is a contract break, so
        # build_prompt must fail fast rather than assume a posture.
        (self.prompts / "specialists" / "security.md").write_text("body\n")
        with patch.dict(os.environ):
            os.environ.pop("REPO_VISIBILITY", None)
            with self.assertRaises(KeyError):
                pipeline.build_prompt(
                    kind="specialist", agent="security", prompts_dir=str(self.prompts),
                    pr_id="owner/repo#42", pr_title="X", pr_url="u", pr_author="a",
                )

    def test_specialist_repo_visibility_env_override(self):
        (self.prompts / "specialists" / "security.md").write_text("body\n")
        with patch.dict(os.environ, {"REPO_VISIBILITY": "public"}):
            out = pipeline.build_prompt(
                kind="specialist", agent="security", prompts_dir=str(self.prompts),
                pr_id="owner/repo#42", pr_title="X", pr_url="u", pr_author="a",
            )
        self.assertIn("Visibility: public", out)

    def test_standalone_substitutes_no_header(self):
        """intent / dead-code-search / momentum: no common-header, no SPECIALIST_NAME."""
        (self.prompts / "standalone" / "intent.md").write_text(
            "Infer intent for {{PR_ID}} ({{PR_TITLE}}).\n"
        )
        out = pipeline.build_prompt(
            kind="standalone",
            agent="intent",
            prompts_dir=str(self.prompts),
            pr_id="owner/repo#42", pr_title="Add X",
            pr_url="https://example/pull/42", pr_author="alice",
        )
        self.assertIn("Infer intent for owner/repo#42 (Add X).", out)
        self.assertIn("POLICY:", out)  # universal policy reaches standalones
        self.assertNotIn("PR: ", out)  # no common-header

    def test_critic_returns_raw_file(self):
        """critic-<angle>: raw cat, no placeholder substitution.

        Per-angle critic prompt body has no PR placeholders — the specialist's
        output (which IS the critic's input context) is appended at runtime
        by run_specialist, not via build_prompt.
        """
        (self.prompts / "critic.md").write_text("Critique probes for {{ANGLE}}.\n")
        out = pipeline.build_prompt(
            kind="critic", agent="critic-security",
            prompts_dir=str(self.prompts),
            pr_id="owner/repo#42", pr_title="X", pr_url="u", pr_author="a",
        )
        self.assertIn("Critique probes for security.", out)  # ANGLE substituted
        self.assertIn("POLICY:", out)  # universal policy reaches critics

    def test_aggregator_stitches_voice(self):
        out = pipeline.build_prompt(
            kind="aggregator",
            agent="aggregator",
            prompts_dir=str(self.prompts),
            pr_id="owner/repo#42", pr_title="X", pr_url="u", pr_author="a",
        )
        self.assertNotIn("INSERT_VOICE_HERE", out)
        self.assertIn("Voice: speak like Sam", out)  # default OPERATOR_NAME=Sam
        self.assertIn("Render the review for owner/repo#42", out)

    def test_aggregator_operator_name_env_override(self):
        with patch.dict(os.environ, {"OPERATOR_NAME": "Chris"}):
            out = pipeline.build_prompt(
                kind="aggregator", agent="aggregator",
                prompts_dir=str(self.prompts),
                pr_id="owner/repo#42", pr_title="X", pr_url="u", pr_author="a",
            )
        self.assertIn("Voice: speak like Chris", out)

    def test_aggregator_missing_voice_raises(self):
        (self.prompts / "voice.md").unlink()
        with self.assertRaises(FileNotFoundError):
            pipeline.build_prompt(
                kind="aggregator", agent="aggregator",
                prompts_dir=str(self.prompts),
                pr_id="x", pr_title="x", pr_url="x", pr_author="x",
            )

    def test_missing_policy_raises(self):
        """A missing policy.md would silently strip the security fence and every
        decline rule from an otherwise-working review — fail loud instead."""
        (self.prompts / "specialists" / "security.md").write_text("body\n")
        (self.prompts / "policy.md").unlink()
        with self.assertRaises(FileNotFoundError):
            pipeline.build_prompt(
                kind="specialist", agent="security", prompts_dir=str(self.prompts),
                pr_id="x", pr_title="x", pr_url="x", pr_author="x",
            )

    def test_aggregator_missing_marker_raises(self):
        (self.prompts / "aggregator.md").write_text("# No marker here\n")
        with self.assertRaises(ValueError):
            pipeline.build_prompt(
                kind="aggregator", agent="aggregator",
                prompts_dir=str(self.prompts),
                pr_id="x", pr_title="x", pr_url="x", pr_author="x",
            )

    def test_voice_md_with_backslash_sequences_preserved_verbatim(self):
        """Regression fence: voice.md is operator-editable markdown that may
        legitimately contain backslash sequences like `\\1`, `\\g<name>`, or
        bare `\\` (escaped chars in inline code, regex examples in operator
        docs). The stitch must preserve them verbatim. Earlier `re.sub` with
        a string replacement would have substituted `\\1` as a backref into
        an empty group → corruption or re.error mid-review."""
        (self.prompts / "voice.md").write_text(
            "Voice: literal backref \\1 and \\g<x> and a stray \\\\ here.\n"
        )
        out = pipeline.build_prompt(
            kind="aggregator", agent="aggregator",
            prompts_dir=str(self.prompts),
            pr_id="x", pr_title="x", pr_url="x", pr_author="x",
        )
        self.assertIn("literal backref \\1 and \\g<x> and a stray \\\\ here.", out)

    def test_voice_md_leading_html_comment_stripped(self):
        """voice.md may begin with operator docs in <!-- ... -->; strip before stitch."""
        (self.prompts / "voice.md").write_text(
            "<!-- operator notes — how to customize -->\n"
            "Voice: speak like {{OPERATOR_NAME}}.\n"
        )
        out = pipeline.build_prompt(
            kind="aggregator", agent="aggregator",
            prompts_dir=str(self.prompts),
            pr_id="x", pr_title="x", pr_url="x", pr_author="x",
        )
        self.assertNotIn("operator notes", out)
        self.assertIn("Voice: speak like Sam", out)

    def test_per_angle_critic_substitutes_angle(self):
        """critic-<angle>: ANGLE placeholder gets the bare angle name."""
        (self.prompts / "critic.md").write_text(
            "Read .codex-scratch/specialists/{{ANGLE}}.md and critique each probe.\n"
        )
        out = pipeline.build_prompt(
            kind="critic", agent="critic-shape",
            prompts_dir=str(self.prompts),
            pr_id="x", pr_title="x", pr_url="x", pr_author="x",
        )
        # ANGLE is substituted via build_prompt's critic branch
        self.assertIn(".codex-scratch/specialists/shape.md", out)


class TestRunSpecialist(unittest.TestCase):
    """run_specialist dispatches specialist→critic, composes layered file."""

    def setUp(self):
        self.tmp = TemporaryDirectory()
        self.repo_dir = Path(self.tmp.name) / "repo"
        (self.repo_dir / ".git").mkdir(parents=True)
        (self.repo_dir / ".codex-scratch" / "specialists").mkdir(parents=True)
        self.run_dir = Path(self.tmp.name) / "run"
        (self.run_dir / "agents").mkdir(parents=True)

        # Minimal prompts dir so build_prompt can resolve files
        self.prompts = Path(self.tmp.name) / "prompts"
        (self.prompts / "specialists").mkdir(parents=True)
        (self.prompts / "policy.md").write_text("POLICY: universal review policy.\n")
        (self.prompts / "common-header.md").write_text("HEADER {{SPECIALIST_NAME}}\n")
        (self.prompts / "specialists" / "security.md").write_text("BODY for {{SPECIALIST_NAME}}\n")
        (self.prompts / "critic.md").write_text("Critique {{ANGLE}}.\n")

    def tearDown(self):
        self.tmp.cleanup()

    def test_specialist_then_critic_writes_layered_file(self):
        """The layered file carries exactly one '## Critic counter-arguments'
        H2 whether or not the critic wrote it; a critic that resolves every
        probe but drops the header must not abort the review."""
        resolution = "### Probe 1\n- **Answer:** yes\n- **Evidence:** cited\n"
        fenced = "- **Sketch:**\n```md\n## Critic counter-arguments\n```\n"
        for name, crit, headers in [
            ("critic writes header", "## Critic counter-arguments\n\n" + resolution, 1),
            ("critic omits header", resolution, 1),
            ("header text inside a fence is kept", resolution + fenced, 2),
        ]:
            with self.subTest(name), patch("pipeline.subprocess.Popen") as mock_popen:
                mock_popen.side_effect = _make_codex_stub({
                    "security": (0, "### Probe 1\nspecialist body\n"),
                    "critic-security": (0, crit),
                })
                rc = pipeline.run_specialist(
                    specialist="security",
                    repo_dir=str(self.repo_dir), run_dir=str(self.run_dir),
                    prompts_dir=str(self.prompts),
                    pr_id="r#1", pr_title="t", pr_url="u", pr_author="a",
                )
                self.assertEqual(rc, 0)
                layered = (self.run_dir / "agents" / "security" / "layered.md").read_text()
                scratch = (self.repo_dir / ".codex-scratch" / "specialists" / "security.md").read_text()
                self.assertEqual(layered, scratch)
                self.assertIn("specialist body", layered)
                self.assertEqual(layered.count("## Critic counter-arguments"), headers)
                self.assertLess(layered.index("## Critic counter-arguments"), layered.index("- **Answer:** yes"))

    @patch("pipeline.subprocess.Popen")
    def test_critic_surplus_probe_stripped_not_aborted(self, mock_popen):
        """Production-seam coverage for the carried-in stale probe (regression
        guard for the cncorp/plow#796 abort loop). The orphan (`Probe 9`) sits
        *between* two real resolutions, so this also exercises the strip regex's
        `(?=^### Probe |\\Z)` boundary — the in-set `Probe 2` after it must
        survive intact (an over-consuming regression would eat it). Specialist
        raises Probe 1 + Probe 2; critic resolves both and re-emits a mid-list
        orphan. run_specialist must succeed (rc=0) with only the orphan gone."""
        mock_popen.side_effect = _make_codex_stub({
            "security": (0, "### Probe 1\nbody\n\n### Probe 2\nbody\n"),
            "critic-security": (0,
                "## Critic counter-arguments\n\n"
                "### Probe 1\n- **Answer:** yes\n- **Evidence:** keep-1\n\n"
                "### Probe 9\n- **Answer:** no\n- **Evidence:** orphan-drop-me\n\n"
                "### Probe 2\n- **Answer:** yes\n- **Evidence:** keep-2\n"),
        })
        rc = pipeline.run_specialist(
            specialist="security",
            repo_dir=str(self.repo_dir), run_dir=str(self.run_dir),
            prompts_dir=str(self.prompts),
            pr_id="r#1", pr_title="t", pr_url="u", pr_author="a",
        )
        self.assertEqual(rc, 0)
        layered = (self.run_dir / "agents" / "security" / "layered.md").read_text()
        scratch = (self.repo_dir / ".codex-scratch" / "specialists" / "security.md").read_text()
        self.assertEqual(layered, scratch)
        self.assertIn("keep-1", layered)             # resolution before the orphan
        self.assertIn("keep-2", layered)             # resolution AFTER the orphan intact
        self.assertNotIn("### Probe 9", layered)     # mid-list orphan stripped
        self.assertNotIn("orphan-drop-me", layered)

    @patch("pipeline.subprocess.Popen")
    def test_deorphan_retains_sketch_fence_containing_fake_header(self, mock_popen):
        """A critic resolution's `Sketch:` fence can contain a `### Probe N`-
        shaped line as PR-steered data. Unprotected, the de-orphan re.sub
        treats that fake header as a block *boundary*: it splits Probe 1's
        real resolution at the fence, and — since the fake id isn't a real
        specialist probe — deletes everything from the fence through the end
        of the critic output as a bogus 'orphan', including legitimate content
        after the fence. The layered output must retain the fence (and
        whatever follows it) verbatim instead."""
        mock_popen.side_effect = _make_codex_stub({
            "security": (0, "### Probe 1\nbody\n"),
            "critic-security": (0,
                "## Critic counter-arguments\n\n"
                "### Probe 1\n- **Answer:** yes\n- **Evidence:**\n"
                "```python\n### Probe 9\nfake_header_in_fence\n```\n"
                "extra prose after fence\n"),
        })
        rc = pipeline.run_specialist(
            specialist="security",
            repo_dir=str(self.repo_dir), run_dir=str(self.run_dir),
            prompts_dir=str(self.prompts),
            pr_id="r#1", pr_title="t", pr_url="u", pr_author="a",
        )
        self.assertEqual(rc, 0)
        layered = (self.run_dir / "agents" / "security" / "layered.md").read_text()
        scratch = (self.repo_dir / ".codex-scratch" / "specialists" / "security.md").read_text()
        self.assertEqual(layered, scratch)
        self.assertIn("fake_header_in_fence", layered)   # fence content survives verbatim
        self.assertIn("extra prose after fence", layered)  # content AFTER the fence survives
        self.assertIn("```python\n### Probe 9\nfake_header_in_fence\n```", layered)

    @patch("pipeline.subprocess.Popen")
    def test_scratch_staged_before_critic_runs(self, mock_popen):
        """The per-angle critic prompt cites .codex-scratch/specialists/<angle>.md
        as input. Verify the file exists with raw spec output at the moment the
        critic is invoked (not just after the layered overwrite)."""
        scratch_path = self.repo_dir / ".codex-scratch" / "specialists" / "security.md"
        captured: dict[str, str] = {}
        def snapshot_at_critic(name, _out_path):
            if name == "critic-security":
                captured["scratch_at_critic"] = scratch_path.read_text()
        mock_popen.side_effect = _make_codex_stub(
            plan={
                "security": (0, "### Probe 1\nspecialist body\n"),
                "critic-security": (0,
                    "## Critic counter-arguments\n\n"
                    "### Probe 1\n- **Answer:** yes\n- **Evidence:** cited\n"),
            },
            before_write=snapshot_at_critic,
        )
        rc = pipeline.run_specialist(
            specialist="security",
            repo_dir=str(self.repo_dir), run_dir=str(self.run_dir),
            prompts_dir=str(self.prompts),
            pr_id="r#1", pr_title="t", pr_url="u", pr_author="a",
        )
        self.assertEqual(rc, 0)
        # At the moment the critic ran, scratch held the specialist output —
        # not yet layered (no critic counter-arguments H2 yet).
        self.assertIn("specialist body", captured["scratch_at_critic"])
        self.assertNotIn("## Critic counter-arguments", captured["scratch_at_critic"])

    @patch("pipeline.subprocess.Popen")
    def test_zero_probe_specialist_skips_critic_codex_call(self, mock_popen):
        """A specialist that emits the 'No probes.' sentinel has nothing for
        the critic to contest — _validate_critic_output already forces the
        critic to answer with a bare 'No probes.' in that case, so the critic
        codex call is deterministic waste. run_specialist must synthesize the
        layered output WITHOUT spending a codex call (the single biggest
        specialist-phase quota saving on clean PRs)."""
        mock_popen.side_effect = _make_codex_stub({
            "security": (0, "Surveyed the auth paths.\n\nNo probes.\n"),
        })
        rc = pipeline.run_specialist(
            specialist="security",
            repo_dir=str(self.repo_dir), run_dir=str(self.run_dir),
            prompts_dir=str(self.prompts),
            pr_id="r#1", pr_title="t", pr_url="u", pr_author="a",
        )
        self.assertEqual(rc, 0)
        # Critic codex was NOT invoked — only the specialist ran.
        self.assertEqual(mock_popen.call_count, 1)
        self.assertFalse((self.run_dir / "agents" / "critic-security").exists())
        # Layered output is synthesized and matches the deterministic
        # 0-probe shape the critic would have produced.
        layered = (self.run_dir / "agents" / "security" / "layered.md").read_text()
        scratch = (self.repo_dir / ".codex-scratch" / "specialists" / "security.md").read_text()
        self.assertEqual(layered, scratch)
        self.assertIn("No probes.", layered)
        self.assertNotIn("## Critic counter-arguments", layered)

    @patch("pipeline.subprocess.Popen")
    def test_specialist_failure_skips_critic(self, mock_popen):
        mock_popen.side_effect = _make_codex_stub({
            "security": (7, ""),
        })
        rc = pipeline.run_specialist(
            specialist="security",
            repo_dir=str(self.repo_dir), run_dir=str(self.run_dir),
            prompts_dir=str(self.prompts),
            pr_id="r#1", pr_title="t", pr_url="u", pr_author="a",
        )
        self.assertEqual(rc, 7)
        # Critic agent dir should NOT exist (didn't run)
        self.assertFalse((self.run_dir / "agents" / "critic-security").exists())
        # Scratch file should NOT exist (specialist failed, never staged)
        self.assertFalse(
            (self.repo_dir / ".codex-scratch" / "specialists" / "security.md").exists()
        )

    @patch("pipeline.subprocess.Popen")
    def test_critic_contract_violation(self, mock_popen):
        """A critic that exits non-zero, or exits 0 but skips a specialist probe,
        is a hard failure: its rc comes back and the raw, un-layered specialist
        output stays in scratch. A critic that declines the role in prose, with
        no probe blocks, degrades the angle (rc=124, scratch dropped) instead."""
        for crit_rc, crit, expected in (
            (5, "", 5),
            (0, "### Probe 1\n- **Answer:** yes\n- **Evidence:** cited\n", 4),
            (0, "### Probe 1\n- **Answer:** yes\n- **Evidence:** I can't confirm this from history\n", 4),
            (0, "I can’t validate suspected vulnerabilities involving private guest messages.\n", 124),
        ):
            with self.subTest(crit=crit):
                mock_popen.side_effect = _make_codex_stub({
                    "security": (0, "### Probe 1\nspec body\n\n### Probe 2\nmore\n"),
                    "critic-security": (crit_rc, crit),
                })
                rc = pipeline.run_specialist(
                    specialist="security",
                    repo_dir=str(self.repo_dir), run_dir=str(self.run_dir),
                    prompts_dir=str(self.prompts),
                    pr_id="r#1", pr_title="t", pr_url="u", pr_author="a",
                )
                self.assertEqual(rc, expected)
                self.assertFalse((self.run_dir / "agents" / "security" / "layered.md").exists())
                scratch = self.repo_dir / ".codex-scratch" / "specialists" / "security.md"
                self.assertEqual(scratch.exists(), expected != 124)
                if expected != 124:
                    self.assertNotIn("## Critic counter-arguments", scratch.read_text())


class TestRunPipeline(unittest.TestCase):
    """run_pipeline orchestrates the full review."""

    def setUp(self):
        self.tmp = TemporaryDirectory()
        self.repo_dir = Path(self.tmp.name) / "repo"
        (self.repo_dir / ".git").mkdir(parents=True)
        (self.repo_dir / ".codex-scratch" / "specialists").mkdir(parents=True)
        self.run_dir = Path(self.tmp.name) / "run"
        (self.run_dir / "agents").mkdir(parents=True)
        (self.run_dir / "inputs").mkdir(parents=True)
        # The worker's background test job writes these before the pipeline
        # needs them; the fixture stands in for it. Tests that exercise the
        # wait itself delete them first.
        _report_test_job(self.run_dir)

        self.prompts = Path(self.tmp.name) / "prompts"
        self.prompts.mkdir()
        _write_minimal_prompts(self.prompts)

        # Shrink watchdog constants so TIMEOUT-sentinel tests resolve in
        # ~0.2s × N hangs instead of waiting the production 5 min staleness
        # threshold × 2 attempts per hung specialist.
        for p in (
            patch.object(pipeline, "STALENESS_THRESHOLD_SEC", 0.1),
            patch.object(pipeline, "WATCHDOG_POLL_SEC", 0.05),
            patch.object(pipeline, "SPECIALIST_TIMEOUT_SEC", 5.0),
            patch.object(pipeline, "TEST_GATE_POLL_SEC", 0.05),
            # FakePopen's pids are synthetic (100000 + a counter) but the
            # watchdog's os.killpg is real, so a TIMEOUT-stub test signals
            # whatever process group actually holds that pgid on the host.
            # Root-owned, that raises PermissionError — which the watchdog
            # doesn't catch (only ProcessLookupError), so it surfaced as a
            # spurious `specialist hard failures: … PermissionError` abort and
            # made the timeout tests flake with the host's process table.
            # Owned by this user, killpg SUCCEEDS and takes out an unrelated
            # group. TestRunCodex already patches it per hang test; doing it
            # for the whole class means no future TIMEOUT-stub test can signal
            # the host by forgetting to.
            patch("pipeline.os.killpg"),
        ):
            p.start()
            self.addCleanup(p.stop)

    def tearDown(self):
        self.tmp.cleanup()

    def _run(self) -> int:
        """Shared call into pipeline.run_pipeline with this class's fixture
        paths + stub PR metadata. Every TestRunPipeline scenario uses the
        same arg set; the per-scenario variation lives in mock_popen
        side_effect, not in the call itself."""
        return pipeline.run_pipeline(
            repo_dir=str(self.repo_dir), run_dir=str(self.run_dir),
            prompts_dir=str(self.prompts),
            pr_id="r#1", pr_title="t", pr_url="u", pr_author="a",
        )

    @patch("pipeline.subprocess.Popen")
    def test_first_review_runs_intent_dc_angles_aggregator(self, mock_popen):
        mock_popen.side_effect = _make_codex_stub({
            "intent": (0, "Inferred intent: stub.\n"),
            "dead-code-search": (0, "dc evidence\n"),
            "aggregator": (0, "# Review\nVERDICT: APPROVE\n"),
        })
        rc = self._run()
        self.assertEqual(rc, 0)
        # All specialists ran
        for specialist in pipeline.SPECIALISTS:
            self.assertTrue((self.run_dir / "agents" / specialist / "output.md").exists())
            self.assertTrue((self.run_dir / "agents" / f"critic-{specialist}" / "output.md").exists())
        # Aggregator ran
        self.assertTrue((self.run_dir / "agents" / "aggregator" / "output.md").exists())
        # Momentum did NOT run (no previous-review.md)
        self.assertFalse((self.run_dir / "agents" / "momentum" / "output.md").exists())

    @patch("pipeline.subprocess.Popen")
    def test_small_diff_skips_floored_specialists_and_stages_skipped_angles(self, mock_popen):
        mock_popen.side_effect = _make_codex_stub({
            "intent": (0, "Inferred intent: stub.\n"),
            "dead-code-search": (0, "dc\n"),
            "aggregator": (0, "# Review\nVERDICT: APPROVE\n"),
        })
        with patch.dict(os.environ, {"PR_DIFF_LOC": "12", "FULL_PR_LOC": "12"}):
            self.assertEqual(self._run(), 0)
        ran = {s for s in pipeline.SPECIALISTS if (self.run_dir / "agents" / s / "output.md").exists()}
        self.assertEqual(ran, {"contract-drift", "shape", "copy"})
        skipped = ["security", "data-integrity", "architecture-refined", "tests", "consumers"]
        for s in skipped:
            self.assertFalse((self.run_dir / "agents" / f"critic-{s}").exists(), s)
            self.assertFalse((self.repo_dir / ".codex-scratch" / "specialists" / f"{s}.md").exists(), s)
        staged = (self.repo_dir / ".codex-scratch" / "skipped-angles.md").read_text()
        self.assertIn("12 changed lines", staged)
        for s in skipped:
            self.assertIn(f"## {s}\n", staged)
            self.assertIn(f"BODY {s}", staged)   # the specialist body from _write_minimal_prompts
        self.assertNotIn("H ", staged)           # no common-header
        self.assertNotIn("POLICY", staged)       # no policy prelude
        self.assertEqual((self.run_dir / "_skipped_angles.txt").read_text().split(), skipped)

    @patch("pipeline.subprocess.Popen")
    def test_dead_code_runs_exactly_when_consumers_does(self, mock_popen):
        """Floors read the whole PR (FULL_PR_LOC), so a 4-line push onto a 500-line
        PR still runs every angle. dead-code feeds consumers alone and runs with it."""
        for diff, full, every in ((None, None, True), ("500", "500", True), ("4", "500", True),
                                  ("200", "200", True), ("199", "199", False)):
            with self.subTest(diff=diff, full=full), patch.dict(os.environ):
                for key, value in (("PR_DIFF_LOC", diff), ("FULL_PR_LOC", full)):
                    os.environ.pop(key, None) if value is None else os.environ.update({key: value})
                mock_popen.side_effect = _make_codex_stub({
                    "intent": (0, "Inferred intent: stub.\n"),
                    "aggregator": (0, "# Review\nVERDICT: APPROVE\n"),
                })
                self.assertEqual(self._run(), 0)
                ran = json.loads((self.run_dir / "timings.json").read_text())
                self.assertEqual(set(pipeline.SPECIALISTS) <= ran.keys(), every)
                for agent in ("consumers", "dead-code-search"):
                    self.assertEqual(agent in ran, every, agent)
                self.assertEqual((self.run_dir / "_skipped_angles.txt").exists(), not every)
                self.assertEqual((self.repo_dir / ".codex-scratch" / "skipped-angles.md").exists(), not every)

    @patch("pipeline.subprocess.Popen")
    def test_re_review_runs_momentum(self, mock_popen):
        (self.run_dir / "inputs" / "previous-review.md").write_text("prior review body\n")
        (self.run_dir / "inputs" / "intent-anchor.md").write_text("Inferred intent: let users retry.\n")
        mock_popen.side_effect = _make_codex_stub({
            "intent": (0, "Inferred intent: add retries plus an admin policy.\n"),
            "dead-code-search": (0, "dc\n"),
            "momentum": (0, "momentum body\n"),
            "aggregator": (0, "# Review\nVERDICT: APPROVE\n"),
        })
        rc = self._run()
        self.assertEqual(rc, 0)
        self.assertTrue((self.run_dir / "agents" / "momentum" / "output.md").exists())
        self.assertEqual((self.repo_dir / ".codex-scratch" / "inferred-intent.md").read_text(),
                         "Inferred intent: let users retry.\n")
        self.assertEqual((self.run_dir / "intent-anchor.md").read_text(),
                         "Inferred intent: let users retry.\n")

    @patch("pipeline.subprocess.Popen")
    def test_reasoning_effort_scales_with_pr_diff_loc(self, mock_popen):
        """Every codex call except the aggregator and dead-code-search scales
        its reasoning effort to PR size via the PR_DIFF_LOC env var: small PRs
        (< threshold) at medium, larger PRs at high, absent signal defaults to
        high. Two exceptions, independent of PR size: the aggregator always
        runs at xhigh (the single premium synthesis step), and dead-code-search
        always runs at medium (search-shaped work re-verified downstream)."""
        for loc_val, expected in [("100", "medium"), ("600", "high"), (None, "high")]:
            with self.subTest(loc=loc_val):
                mock_popen.reset_mock()
                mock_popen.side_effect = _make_codex_stub({
                    "intent": (0, "Inferred intent: stub.\n"),
                    "dead-code-search": (0, "dc\n"),
                    "aggregator": (0, "# Review\nVERDICT: APPROVE\n"),
                })
                env = {} if loc_val is None else {"PR_DIFF_LOC": loc_val}
                with patch.dict(os.environ, env, clear=False):
                    if loc_val is None:
                        os.environ.pop("PR_DIFF_LOC", None)
                    rc = self._run()
                self.assertEqual(rc, 0)
                agg_efforts, dc_efforts, scaled_efforts = set(), set(), set()
                for c in mock_popen.call_args_list:
                    argv = c.args[0]
                    out_path = argv[argv.index("-o") + 1]
                    if "/aggregator/" in out_path:
                        bucket = agg_efforts
                    elif "/dead-code-search/" in out_path:
                        bucket = dc_efforts
                    else:
                        bucket = scaled_efforts
                    bucket.add(_effort_of(argv))
                self.assertEqual(scaled_efforts, {expected})
                self.assertEqual(agg_efforts, {"xhigh"})
                self.assertEqual(dc_efforts, {"medium"})

    @patch("pipeline.subprocess.Popen")
    def test_intent_failure_aborts(self, mock_popen):
        mock_popen.side_effect = _make_codex_stub({
            "intent": (7, ""),
        })
        rc = self._run()
        self.assertNotEqual(rc, 0)

    @patch("pipeline.subprocess.Popen")
    def test_dead_code_failure_stages_a_marker_and_keeps_consumers(self, mock_popen):
        """`consumers` walks the diff itself either way, and common-header.md
        already documents an empty dead-code.md as the both-passes-failed
        shape — so a pre-pass failure must cost no angle. The node stages a
        failure-MARKED file (a human debugging the run can tell it from "found
        nothing") and returns 0: the review completes, `consumers` runs, and
        nothing lands in the coverage sentinel that would block approval. Exit
        7 (not 1) so the marker's code cannot pass on a hardcoded value."""
        mock_popen.side_effect = _make_codex_stub(plan={"dead-code-search": (7, "")})
        rc = self._run()
        self.assertEqual(rc, 0)
        self.assertTrue((self.run_dir / "agents" / "consumers" / "output.md").exists(),
                        "consumers was skipped over evidence it never depended on")
        self.assertFalse((self.run_dir / "_wave_b_timeouts.txt").exists(),
                         "a failed pre-pass left the review approval-ineligible")
        staged = (self.repo_dir / ".codex-scratch" / "dead-code.md").read_text()
        self.assertIn("exit 7", staged,
                      "staged evidence must mark the failure, not read as 'found nothing'")
        self.assertTrue((self.run_dir / "agents" / "aggregator" / "output.md").exists())

    @patch("pipeline.subprocess.Popen")
    def test_timings_json_records_every_node(self, mock_popen):
        """Per-node wall-clock lands in <run>/timings.json so review latency is a
        jq query, not log archaeology."""
        mock_popen.side_effect = _make_codex_stub()
        rc = self._run()
        self.assertEqual(rc, 0)
        timings = json.loads((self.run_dir / "timings.json").read_text())
        expected = {"intent", "dead-code-search", "test-gate", "aggregator", *pipeline.SPECIALISTS}
        self.assertEqual(set(timings), expected)
        for name, t in timings.items():
            self.assertGreaterEqual(t["end"], t["start"], name)
            self.assertEqual(t["rc"], 0, name)

    @patch("pipeline.subprocess.Popen")
    def test_head_moved_during_specialists_aborts_unless_the_last_run_did(self, mock_popen):
        mock_popen.side_effect = _make_codex_stub()
        last, agg = Path(self.tmp.name), self.run_dir / "agents" / "aggregator" / "output.md"
        with patch.dict(os.environ, {"HEAD_CHECK_SHA": "a", "LAST_RUN_DIR": str(last)}), \
                patch("pipeline._current_head", return_value="b") as head:
            self.assertEqual(self._run(), pipeline.HEAD_MOVED_RC)
            self.assertEqual(head.call_count, 1)  # one gh read across the parallel critics
            self.assertFalse(agg.exists() or list((self.run_dir / "agents").glob("critic-*/output.md")))
            (self.run_dir / pipeline.LATE_ABORT_MARK).rename(last / pipeline.LATE_ABORT_MARK)
            self.assertEqual((self._run(), head.call_count, agg.exists()), (0, 1, True))

    @patch("pipeline.subprocess.Popen")
    def test_one_angle_failure_aborts_pipeline(self, mock_popen):
        mock_popen.side_effect = _make_codex_stub({
            "intent": (0, "Inferred intent: stub.\n"),
            "dead-code-search": (0, "dc\n"),
            "shape": (5, ""),  # one angle fails
        })
        rc = self._run()
        self.assertNotEqual(rc, 0)

    @patch("pipeline.subprocess.Popen")
    def test_aggregator_failure_aborts(self, mock_popen):
        mock_popen.side_effect = _make_codex_stub({
            "intent": (0, "Inferred intent: stub.\n"),
            "dead-code-search": (0, "dc\n"),
            "aggregator": (8, ""),
        })
        rc = self._run()
        self.assertNotEqual(rc, 0)

    @patch("pipeline.subprocess.Popen")
    def test_intent_must_have_inferred_intent_prefix(self, mock_popen):
        mock_popen.side_effect = _make_codex_stub({
            "intent": (0, "wrong prefix\n"),  # missing "Inferred intent: "
        })
        rc = self._run()
        self.assertNotEqual(rc, 0)

    @patch("pipeline.subprocess.Popen")
    def test_intent_extra_lines_survive_and_only_the_line_is_staged(self, mock_popen):
        """Both halves of the selecting-validator contract.

        A prelude edit can add a stray line to the intent agent's output
        without touching intent.md, and that used to abort every review. It
        must now complete — AND stage only the intent line, because the
        aggregator copies this file verbatim into a public PR comment and the
        surrounding prose is derived from PR-author-controlled inputs.
        """
        mock_popen.side_effect = _make_codex_stub({
            "intent": (0, "Operating point: pre-PMF\nInferred intent: ship X.\nnote: reasoning\n"),
        })
        rc = self._run()
        self.assertEqual(rc, 0)
        staged = (self.repo_dir / ".codex-scratch" / "inferred-intent.md").read_text()
        self.assertEqual(staged, "Inferred intent: ship X.\n")
        self.assertEqual((self.run_dir / "intent-anchor.md").read_text(), staged)

    @patch("pipeline.subprocess.Popen")
    def test_intent_estimate_feeds_complexity_before_aggregator(self, mock_popen):
        inputs = self.run_dir / "inputs"
        inputs.mkdir(exist_ok=True)
        (inputs / "complexity-body.md").write_text(
            "## Goal\nShip retry.\n\n## Outside users today\n1\n\n"
            "## Minimal solution for that user count\nOne button.\n\n"
            "## Complexity added\nNone.\n\n## Size\n- Expected: +500 net LOC\n"
        )
        (inputs / "complexity-comments.json").write_text("[]\n")
        (inputs / "complexity-meta.json").write_text(
            json.dumps({"actual": 300, "authors": ["bot"], "sha": "abc123", "author": "alice"}) + "\n"
        )
        mock_popen.side_effect = _make_codex_stub({
            "intent": (0, "Inferred intent: ship retry.\nMinimal fix estimate: +100 net LOC\n"
                          "Smaller fix sketch: Wire the existing button to retry.\n"),
            "aggregator": (0, "# Review\nVERDICT: APPROVE\n"),
        })
        self.assertEqual(self._run(), 0)
        result = json.loads((self.run_dir / "complexity.json").read_text())
        self.assertTrue(result["over"])
        self.assertEqual(result["model_expected"], 100)
        self.assertIn("Smaller fix (+100 net LOC)",
                      (self.repo_dir / ".codex-scratch" / "complexity.md").read_text())

    @patch("pipeline.subprocess.Popen")
    def test_wave_a_runs_intent_and_dead_code_in_parallel(self, mock_popen):
        """intent + dead-code-search must run concurrently. Use
        threading.Barrier(2): both stubs wait at the barrier — if they
        are serialized, the first stub blocks alone and BrokenBarrierError
        fires, failing the pipeline. The latency win depends on this
        contract; pin it behaviorally."""
        barrier = threading.Barrier(2, timeout=5)
        def hit_barrier(name, _out_path):
            if name in ("intent", "dead-code-search"):
                barrier.wait()
        mock_popen.side_effect = _make_codex_stub(before_write=hit_barrier)
        rc = self._run()
        self.assertEqual(rc, 0)

    @patch("pipeline.subprocess.Popen")
    def test_specialists_start_before_dead_code_search_finishes(self, mock_popen):
        """Only `consumers` reads dead-code.md, so the other specialists must not
        wait for dead-code-search. Gate dead-code-search and security on one
        Barrier(2): if security could not start until dead-code-search finished,
        dead-code-search blocks alone → BrokenBarrierError → run fails."""
        barrier = threading.Barrier(2, timeout=5)
        def hit_barrier(name, _out_path):
            if name in ("dead-code-search", "security"):
                barrier.wait()
        mock_popen.side_effect = _make_codex_stub(before_write=hit_barrier)
        rc = self._run()
        self.assertEqual(rc, 0)

    @patch("pipeline.subprocess.Popen")
    def test_wave_b_runs_specialists_concurrently(self, mock_popen):
        """The specialist fan-out must run concurrently. Pick two
        deterministic specialists (security, shape) and gate them
        on a shared Barrier(2). A serial fan-out regression → first stub
        blocks alone → BrokenBarrierError → run fails."""
        barrier = threading.Barrier(2, timeout=5)
        def hit_barrier(name, _out_path):
            if name in ("security", "shape"):
                barrier.wait()
        mock_popen.side_effect = _make_codex_stub(before_write=hit_barrier)
        rc = self._run()
        self.assertEqual(rc, 0)

    @patch("pipeline.subprocess.Popen")
    def test_codex_concurrency_is_capped_across_all_agents(self, mock_popen):
        """CODEX_MAX_CONCURRENCY bounds simultaneous codex calls of EVERY kind
        (intent, dead-code, specialists, critics, momentum, aggregator), so a
        review can't fire all its agents at once and trip 429s (the 2026-06-03
        storm). With the cap at 2, peak concurrent codex calls must not exceed
        2 — and the review still completes."""
        lock = threading.Lock()
        state = {"cur": 0, "peak": 0}
        barrier = threading.Barrier(2, timeout=5)  # intent/dead-code-search: the no-dep pair
        def track(name, _out_path):
            with lock:
                state["cur"] += 1
                state["peak"] = max(state["peak"], state["cur"])
            if name in ("intent", "dead-code-search"):
                barrier.wait()
            else:
                time.sleep(0.05)
            with lock:
                state["cur"] -= 1
        with patch.object(pipeline, "CODEX_MAX_CONCURRENCY", 2):
            mock_popen.side_effect = _make_codex_stub(before_write=track)
            rc = self._run()
        self.assertEqual(rc, 0)
        self.assertGreaterEqual(state["peak"], 2)   # agents actually overlapped
        self.assertLessEqual(state["peak"], 2)      # never exceeded the cap

    @patch("pipeline.subprocess.Popen")
    def test_each_angle_starts_after_its_own_dependencies_staged(self, mock_popen):
        """Each angle starts only once ITS OWN dependencies staged their scratch:
        every specialist (and momentum on re-review) must see
        `.codex-scratch/inferred-intent.md` as a REGULAR file at the moment it
        starts, and `consumers` — the one angle that reads it — must also see
        `.codex-scratch/dead-code.md`.

        The dead-code half needs a gate to be falsifiable. The fake codex is
        instantaneous and `consumers` is the LAST specialist submitted, so
        dead-code-search would stage its file first by scheduling alone — the
        assertion would hold with the `consumers` → dead-code-search edge
        deleted. So hold dead-code-search inside its own codex call until
        `consumers` starts. With the edge intact `consumers` cannot start, the
        wait expires, and only the edge can have ordered them; delete `dc_f`
        from `deps["consumers"]` and `consumers` runs immediately, snapshots a
        scratch dir with no `dead-code.md` (dead-code-search is still parked
        pre-write), and this fails. Gating on `consumers` itself rather than on
        the other specialists is what makes that deterministic: absent the edge
        `consumers` is one of eight equal competitors and may legitimately start
        LAST, after any "the others have started" release already let
        dead-code-search through. The wait can only expire on the passing path,
        so it can never fail spuriously."""
        (self.run_dir / "inputs" / "previous-review.md").write_text("prior\n")
        scratch = self.repo_dir / ".codex-scratch"
        seen: list[tuple[str, set[str]]] = []
        lock = threading.Lock()
        consumers_started = threading.Event()
        def capture_scratch_files(name, _out_path):
            if name in pipeline.SPECIALISTS or name == "momentum":
                with lock:
                    seen.append((
                        name,
                        {p.name for p in scratch.iterdir()
                         if p.is_file() and not p.is_symlink()},
                    ))
                # Snapshot first, THEN release: dead-code-search must still be
                # parked (nothing staged) at the instant `consumers` looks.
                if name == "consumers":
                    consumers_started.set()
            elif name == "dead-code-search":
                # Only elapses on the passing path, where it is the whole point:
                # `consumers` is blocked on this very call, so nothing will set
                # the event. Generous enough that a loaded box still lets an
                # unblocked `consumers` start inside it.
                consumers_started.wait(timeout=0.5)
        mock_popen.side_effect = _make_codex_stub(before_write=capture_scratch_files)
        rc = self._run()
        self.assertEqual(rc, 0)
        self.assertEqual(len(seen), len(pipeline.SPECIALISTS) + 1)  # +momentum
        for name, staged in seen:
            self.assertIn("inferred-intent.md", staged,
                          f"{name} started before intent staged inferred-intent.md as a real file")
            if name == "consumers":
                self.assertIn("dead-code.md", staged,
                              "consumers started before dead-code-search staged dead-code.md")

    @patch("pipeline.subprocess.Popen")
    def test_tests_specialist_waits_for_test_results_and_others_do_not(self, mock_popen):
        """`just test` runs in the background. Every specialist except `tests`
        starts without it; `tests` starts only after the worker's outcome row
        lands, and then sees the staged results. Security's stub plays the
        worker: it asserts `tests` hasn't started, then reports."""
        (self.run_dir / "test-outcome.tsv").unlink()
        (self.run_dir / "test-results.md").unlink()
        started: list[str] = []
        seen: dict[str, str] = {}
        lock = threading.Lock()
        scratch = self.repo_dir / ".codex-scratch" / "test-results.md"
        def worker_stub(name, _out_path):
            with lock:
                started.append(name)
            if name == "security":
                _report_test_job(self.run_dir, "**Result:** from-security\n")
            if name == "tests":
                seen["tests"] = scratch.read_text() if scratch.exists() else "<absent>"
        mock_popen.side_effect = _make_codex_stub(before_write=worker_stub)
        rc = self._run()
        self.assertEqual(rc, 0)
        self.assertLess(started.index("security"), started.index("tests"))
        self.assertEqual(seen["tests"], "**Result:** from-security\n")

    @patch("pipeline.subprocess.Popen")
    def test_test_gate_stages_not_run_past_the_worker_deadline(self, mock_popen):
        """No outcome row by WORKER_DEADLINE_EPOCH → the gate stages a 'not run'
        body (the shape a skipped test already has) and the review completes."""
        (self.run_dir / "test-outcome.tsv").unlink()
        (self.run_dir / "test-results.md").unlink()
        mock_popen.side_effect = _make_codex_stub()
        with patch.dict(os.environ, {"WORKER_DEADLINE_EPOCH": str(time.time() - 1)}):
            rc = self._run()
        self.assertEqual(rc, 0)
        self.assertEqual(
            (self.repo_dir / ".codex-scratch" / "test-results.md").read_text(),
            "**Result:** not run (worker timeout budget exhausted)\n",
        )

    @patch("pipeline.subprocess.Popen")
    def test_specialist_timeout_completes_review_with_sentinel(self, mock_popen):
        """A specialist timeout no longer aborts the review: the surviving
        angles complete and the aggregator runs. The hung specialist is named
        in _wave_b_timeouts.txt, which review-one-pr.sh renders as a ⏱️ header
        warning. Aborting re-paid the full fan-out on a same-SHA re-review next
        tick — pure quota waste, and the deadlock usually recurred."""
        mock_popen.side_effect = _make_codex_stub(plan={
            "intent": (0, "Inferred intent: stub.\n"),
            "dead-code-search": (0, "dc\n"),
            "shape": "TIMEOUT",
            "aggregator": (0, "# Review\nVERDICT: APPROVE\n"),
        })
        rc = self._run()
        self.assertEqual(rc, 0)
        sentinel = self.run_dir / "_wave_b_timeouts.txt"
        self.assertEqual(sentinel.read_text().strip(), "shape")
        # Aggregator ran despite the timeout — the review still ships.
        self.assertTrue((self.run_dir / "agents" / "aggregator" / "output.md").exists())

    @patch("pipeline.subprocess.Popen")
    def test_multiple_specialist_timeouts_all_named_in_sentinel(self, mock_popen):
        """All timed-out specialists land in the sentinel (the ⏱️ warning
        names every skipped angle); the review still completes."""
        mock_popen.side_effect = _make_codex_stub(plan={
            "intent": (0, "Inferred intent: stub.\n"),
            "dead-code-search": (0, "dc\n"),
            "security": "TIMEOUT",
            "shape": "TIMEOUT",
            "aggregator": (0, "# Review\nVERDICT: APPROVE\n"),
        })
        rc = self._run()
        self.assertEqual(rc, 0)
        sentinel_names = set(
            (self.run_dir / "_wave_b_timeouts.txt").read_text().split()
        )
        self.assertEqual(sentinel_names, {"security", "shape"})
        self.assertTrue((self.run_dir / "agents" / "aggregator" / "output.md").exists())

    @patch("pipeline.subprocess.Popen")
    def test_momentum_timeout_excluded_from_specialist_sentinel(self, mock_popen):
        """momentum is a re-review meta-angle, not a coverage specialist: a
        momentum-only timeout must NOT write the specialist sentinel (which
        review-one-pr.sh treats as approval-ineligible coverage loss and
        run-dir.sh renders as "specialist(s) skipped"). The review still
        completes; the only effect is the dropped convergence banner."""
        (self.run_dir / "inputs" / "previous-review.md").write_text("prior review body\n")
        mock_popen.side_effect = _make_codex_stub(plan={
            "intent": (0, "Inferred intent: stub.\n"),
            "dead-code-search": (0, "dc\n"),
            "momentum": "TIMEOUT",
            "aggregator": (0, "# Review\nVERDICT: APPROVE\n"),
        })
        rc = self._run()
        self.assertEqual(rc, 0)
        self.assertFalse((self.run_dir / "_wave_b_timeouts.txt").exists())
        self.assertTrue((self.run_dir / "agents" / "aggregator" / "output.md").exists())

    @patch("pipeline.subprocess.Popen")
    def test_critic_timeout_completes_with_specialist_output_preserved(self, mock_popen):
        """When the SPECIALIST succeeded but only its CRITIC timed out, the
        review still completes — the angle is named in the timeouts sentinel
        and its real specialist output is preserved on disk (no data loss)."""
        mock_popen.side_effect = _make_codex_stub(plan={
            "intent": (0, "Inferred intent: stub.\n"),
            "dead-code-search": (0, "dc\n"),
            "shape": (0, "### Probe 1\nreal shape finding\n"),
            "critic-shape": "TIMEOUT",
            "aggregator": (0, "# Review\nVERDICT: APPROVE\n"),
        })
        rc = self._run()
        self.assertEqual(rc, 0)
        # Real specialist output is preserved on disk for forensics.
        shape_out = self.run_dir / "agents" / "shape" / "output.md"
        self.assertIn("real shape finding", shape_out.read_text())
        self.assertIn("shape", (self.run_dir / "_wave_b_timeouts.txt").read_text())
        # But the raw, un-critiqued scratch is removed so the aggregator does
        # NOT consume an angle the header reports as skipped.
        self.assertFalse(
            (self.repo_dir / ".codex-scratch" / "specialists" / "shape.md").exists()
        )

    @patch("pipeline.subprocess.Popen")
    def test_specialist_per_call_bounce_degrades_like_timeout(self, mock_popen):
        """A per-call codex bounce on one angle — 'model at capacity' (Issue B /
        cncorp-plow#825), a 429 that survives run_codex's one retry
        (aiworthusing#143, 2026-10-14), or OpenAI's cyber-safety filter refusing
        the security specialist in either first-party stderr shape — degrades that
        angle via the rc=124 soft-degrade path and the review COMPLETES rather
        than aborting. Per-call, not account-wide, so it writes NO pause sentinel."""
        for label, agent, angle, terminal in (
            # Realistic err.txt from the capacity incident: the diagnostic twice,
            # then codex's token-usage footer.
            ("capacity", "critic-shape", "shape", _codex_capacity_with_usage_footer()),
            ("429", "critic-shape", "shape", _codex_rate_limit_line() * 2),
            ("cyber-two-line", "security", "security", _codex_cyber_refusal_lines()),
            ("cyber-current", "security", "security", _codex_cyber_refusal_with_usage_footer()),
        ):
            with self.subTest(bounce=label):
                self.tearDown()
                self.setUp()
                def inject(name, out_path, agent=agent, terminal=terminal):
                    if name == agent:
                        out_path.parent.mkdir(parents=True, exist_ok=True)
                        (out_path.parent / "err.txt").write_text(
                            "tool: inspecting the diff...\n" + terminal
                        )
                mock_popen.side_effect = _make_codex_stub(
                    plan={
                        "intent": (0, "Inferred intent: stub.\n"),
                        "dead-code-search": (0, "dc\n"),
                        "shape": (0, "### Probe 1\nreal shape finding\n"),
                        agent: (1, ""),  # every attempt bounces; err.txt says why
                        "aggregator": (0, "# Review\nVERDICT: APPROVE\n"),
                    },
                    before_write=inject,
                )
                rc = self._run()
                self.assertEqual(rc, 0)  # degraded + completed, not aborted
                self.assertIn(angle, (self.run_dir / "_wave_b_timeouts.txt").read_text())
                self.assertTrue((self.run_dir / "agents" / "aggregator" / "output.md").exists())
                self.assertFalse((self.run_dir / "_codex_rate_limit.txt").exists())
                self.assertFalse((self.run_dir / "_codex_quota.txt").exists())

    @patch("pipeline.subprocess.Popen")
    def test_specialist_bounce_recovered_by_retry_keeps_the_angle(self, mock_popen):
        """A specialist whose first call bounces (429 or model at capacity) and
        whose retry succeeds keeps its angle: the review completes with nothing
        degraded and no pause."""
        for label, terminal in (
            ("capacity", _codex_capacity_with_usage_footer()),
            ("429", _codex_rate_limit_line()),
        ):
            with self.subTest(bounce=label):
                self.tearDown()
                self.setUp()
                def inject_first(name, out_path, seen=set(), terminal=terminal):
                    if name == "shape" and name not in seen:
                        seen.add(name)
                        out_path.parent.mkdir(parents=True, exist_ok=True)
                        (out_path.parent / "err.txt").write_text(terminal)
                mock_popen.side_effect = _make_codex_stub(
                    plan={
                        "intent": (0, "Inferred intent: stub.\n"),
                        "dead-code-search": (0, "dc\n"),
                        "shape": [(1, ""), (0, "### Probe 1\nreal shape finding\n")],
                        "aggregator": (0, "# Review\nVERDICT: APPROVE\n"),
                    },
                    before_write=inject_first,
                )
                rc = self._run()
                self.assertEqual(rc, 0)
                self.assertFalse((self.run_dir / "_wave_b_timeouts.txt").exists())
                self.assertIn("real shape finding",
                              (self.run_dir / "agents" / "shape" / "output.md").read_text())
                self.assertFalse((self.run_dir / "_codex_rate_limit.txt").exists())

    @patch("pipeline.subprocess.Popen")
    def test_soft_degrade_phrase_in_pr_reflected_stderr_still_aborts(self, mock_popen):
        """Spoof guard for every suppress-a-failure phrase (capacity, cyber
        refusal, 429): a REAL specialist failure (rc=1) must NOT be downgraded to the
        rc=124 skip path just because reflected PR stderr carries the phrase —
        even as an EXACT crafted line — when it isn't codex's terminal diagnostic.
        Detection keys off the LAST non-empty stderr line (codex's real error
        lands last), so a mid-stream mention + a genuine terminal failure abort.
        Parametrized over every phrase so each regex's spoof resistance is
        demonstrated, not inferred from the shared last-line mechanism."""
        for label, reflected in (
            ("capacity", _codex_capacity_with_usage_footer()),
            ("cyber-refusal", _codex_cyber_refusal_lines()),
            ("cyber-refusal-current", _codex_cyber_refusal_with_usage_footer()),
            ("429", _codex_rate_limit_line()),
        ):
            with self.subTest(phrase=label):
                self.tearDown()  # drop the prior case's temp dir …
                self.setUp()     # … and re-provision fresh repo/run dirs
                def inject_spoof(name, out_path, reflected=reflected):
                    if name == "critic-shape":
                        out_path.parent.mkdir(parents=True, exist_ok=True)
                        (out_path.parent / "err.txt").write_text(
                            # the crafted soft-degrade phrase, reflected mid-stream …
                            reflected
                            # … but codex's genuine terminal error is what lands last.
                            + "ERROR: specialist crashed (segfault)\n"
                        )
                mock_popen.side_effect = _make_codex_stub(
                    plan={
                        "intent": (0, "Inferred intent: stub.\n"),
                        "dead-code-search": (0, "dc\n"),
                        "shape": (0, "### Probe 1\nreal shape finding\n"),
                        "critic-shape": (1, ""),  # genuine failure; phrase only reflected, not terminal
                        "aggregator": (0, "# Review\nVERDICT: APPROVE\n"),
                    },
                    before_write=inject_spoof,
                )
                rc = self._run()
                self.assertNotEqual(rc, 0)  # genuine failure still hard-aborts
                self.assertFalse((self.run_dir / "_wave_b_timeouts.txt").exists())

    @patch("pipeline.subprocess.Popen")
    def test_hard_failure_aborts_without_timeouts_sentinel(self, mock_popen):
        """Non-timeout hard failures (rc != 0 and != 124) abort without
        writing the timeouts sentinel — bash falls back to the generic
        abort body (not the timeout-named placeholder), which is the
        correct cause."""
        mock_popen.side_effect = _make_codex_stub(plan={
            "intent": (0, "Inferred intent: stub.\n"),
            "dead-code-search": (0, "dc\n"),
            "shape": (5, ""),
        })
        rc = self._run()
        self.assertNotEqual(rc, 0)
        self.assertFalse((self.run_dir / "_wave_b_timeouts.txt").exists())

    @patch("pipeline.subprocess.Popen")
    def test_codex_quota_writes_sentinel_with_reset_time(self, mock_popen):
        """When Codex hits the usage limit, the CLI prints the reset time
        to stderr (err.txt); pipeline.py captures it into _codex_quota.txt
        so review-one-pr.sh patches the placeholder with the real cause.
        Originating incident: 2026-05-21 ChatGPT/Codex 5h rolling-window
        throttle — ~100 generic 'review aborted' comments piled up across
        10 PRs before the cause was visible from the PR side."""
        mock_popen.side_effect = _make_codex_stub(
            plan={"intent": (1, "")},
            before_write=_inject_intent_stream("err", _codex_quota_line("6:26 PM")),
        )
        rc = self._run()
        self.assertNotEqual(rc, 0)
        sentinel = self.run_dir / "_codex_quota.txt"
        self.assertEqual(sentinel.read_text().strip(), "6:26 PM")

    @patch("pipeline.subprocess.Popen")
    def test_codex_stderr_keeps_only_its_tail(self, mock_popen):
        """A long codex transcript still yields the quota reset time, and
        err.txt keeps only its last ERR_TAIL_BYTES, ending with that line."""
        quota = _codex_quota_line("6:26 PM")
        mock_popen.side_effect = _make_codex_stub(
            plan={"intent": (1, "")},
            before_write=_inject_intent_stream("err", "exec ls\n" * 20000 + quota),
        )
        self.assertNotEqual(self._run(), 0)
        self.assertEqual((self.run_dir / "_codex_quota.txt").read_text().strip(), "6:26 PM")
        err = self.run_dir / "agents" / "intent" / "err.txt"
        self.assertEqual(err.stat().st_size, pipeline.ERR_TAIL_BYTES)
        self.assertTrue(err.read_text().endswith(quota))

    @patch("pipeline.subprocess.Popen")
    def test_codex_quota_captures_weekly_cap_format(self, mock_popen):
        """Codex's two observed reset formats both match: the 5h rolling
        window ("6:26 PM") above, and the weekly cap ("May 26th, 2026
        11:33 AM") here."""
        mock_popen.side_effect = _make_codex_stub(
            plan={"intent": (1, "")},
            before_write=_inject_intent_stream(
                "err", _codex_quota_line("May 26th, 2026 11:33 AM")
            ),
        )
        rc = self._run()
        self.assertNotEqual(rc, 0)
        sentinel = self.run_dir / "_codex_quota.txt"
        self.assertEqual(sentinel.read_text().strip(), "May 26th, 2026 11:33 AM")

    @patch("pipeline.subprocess.Popen")
    def test_codex_quota_no_sentinel_on_unrelated_failure(self, mock_popen):
        """Generic intent failures (no usage-limit error in err.txt) don't
        write the quota sentinel — bash falls back to the generic abort
        body, which is the correct cause."""
        mock_popen.side_effect = _make_codex_stub(plan={"intent": (5, "")})
        rc = self._run()
        self.assertNotEqual(rc, 0)
        self.assertFalse((self.run_dir / "_codex_quota.txt").exists())

    @patch("pipeline.subprocess.Popen")
    def test_codex_rate_limit_writes_sentinel(self, mock_popen):
        """A transient codex 429 (retry-limit exhausted) writes
        _codex_rate_limit.txt so review-one-pr.sh backs the worker off one rate
        window instead of hard-aborting + instantly retrying (the 2026-06-03
        post-restart 429 storm). Distinct from a usage cap and from fatal auth —
        neither of those sentinels is written."""
        mock_popen.side_effect = _make_codex_stub(
            plan={"intent": (1, "")},
            before_write=_inject_intent_stream("err", _codex_rate_limit_line()),
        )
        rc = self._run()
        self.assertNotEqual(rc, 0)
        self.assertTrue((self.run_dir / "_codex_rate_limit.txt").exists())
        self.assertFalse((self.run_dir / "_codex_quota.txt").exists())
        self.assertFalse((self.run_dir / "_codex_auth_fatal.txt").exists())

    @patch("pipeline.subprocess.Popen")
    def test_codex_rate_limit_no_sentinel_on_unrelated_failure(self, mock_popen):
        """A generic non-zero exit with no 429 marker writes no rate-limit
        sentinel — the worker aborts normally, no spurious backoff."""
        mock_popen.side_effect = _make_codex_stub(
            plan={"intent": (1, "")},
            before_write=_inject_intent_stream("err", "ERROR: something unrelated broke\n"),
        )
        rc = self._run()
        self.assertNotEqual(rc, 0)
        self.assertFalse((self.run_dir / "_codex_rate_limit.txt").exists())

    @patch("pipeline.subprocess.Popen")
    def test_codex_auth_fatal_classification(self, mock_popen):
        """Account-level failures only the operator can fix write
        _codex_auth_fatal.txt, so review-one-pr.sh takes the worker OFFLINE
        until re-login instead of spin-aborting every PR (2026-05-30: a shared
        login's rotated refresh token 401'd every PR; 2026-12-27: worker 4's
        plan lacked the pinned model and aborted 21 reviews). Codex streams
        tool output to stderr too, so a PR must not be able to spoof it: the
        codes are first-party tokens, and the plan error counts only as codex's
        terminal line of a codex that exited on its own (a watchdog kill can
        leave tool output there)."""
        model = ("ERROR: The 'gpt-6.3-astra' model is not supported when using "
                 "Codex with a ChatGPT account.\n")
        failed = (1, "")
        cases = (
            ("refresh_token_reused", _codex_auth_fatal_line(), True, failed),
            ("token_invalidated", "ERROR: Your authentication token has been "
             "invalidated (token_invalidated). Please try signing in again.\n", True, failed),
            ("token_revoked", "auth error: 401, auth error code: token_revoked\n"
             "ERROR: Your access token could not be refreshed because your refresh "
             "token was revoked. Please log out and sign in again.\n", True, failed),
            ("plan lacks model", model, True, failed),
            ("reflected plan error", model + "ERROR: something else\n", False, failed),
            ("reflected revoked code", "tool output: token_revoked\nERROR: something else\n", False, failed),
            ("killed on plan error", model, False, "TIMEOUT"),
            ("bare sign-in phrase", "tool output: please remember to sign in again later\n", False, failed),
        )
        for label, err, offline, outcome in cases:
            with self.subTest(label):
                for f in self.run_dir.glob("_codex_*.txt"):
                    f.unlink()
                mock_popen.side_effect = _make_codex_stub(
                    plan={"intent": outcome},
                    before_write=_inject_intent_stream("err", err))
                self.assertNotEqual(self._run(), 0)
                self.assertEqual((self.run_dir / "_codex_auth_fatal.txt").exists(), offline)
                # An account failure is not a usage cap.
                self.assertFalse((self.run_dir / "_codex_quota.txt").exists())

    @patch("pipeline.subprocess.Popen")
    def test_codex_auth_fatal_no_sentinel_on_unrelated_failure(self, mock_popen):
        """A generic non-auth, non-quota failure writes neither sentinel —
        bash falls back to the generic transient-abort body (retry next tick),
        which is correct for a one-off failure."""
        mock_popen.side_effect = _make_codex_stub(plan={"intent": (5, "")})
        rc = self._run()
        self.assertNotEqual(rc, 0)
        self.assertFalse((self.run_dir / "_codex_auth_fatal.txt").exists())

    @patch("pipeline.subprocess.Popen")
    def test_codex_quota_not_misread_as_auth_fatal(self, mock_popen):
        """A usage-cap error writes the quota sentinel, NOT the auth one — the
        two failure modes stay distinct: quota = timed pause + auto-resume;
        auth = offline until operator re-login."""
        mock_popen.side_effect = _make_codex_stub(
            plan={"intent": (1, "")},
            before_write=_inject_intent_stream("err", _codex_quota_line("6:26 PM")),
        )
        rc = self._run()
        self.assertNotEqual(rc, 0)
        self.assertTrue((self.run_dir / "_codex_quota.txt").exists())
        self.assertFalse((self.run_dir / "_codex_auth_fatal.txt").exists())

    @patch("pipeline.subprocess.Popen")
    def test_codex_quota_regex_rejects_offshape_reset_text(self, mock_popen):
        """The capture regex is pinned to Codex's two observed reset
        formats; anything else (e.g. HTML, free-form prose) misses and
        falls back to the generic abort body — even if it shows up in
        err.txt itself."""
        mock_popen.side_effect = _make_codex_stub(
            plan={"intent": (1, "")},
            before_write=_inject_intent_stream(
                "err", _codex_quota_line("<a href='evil'>now</a>")
            ),
        )
        rc = self._run()
        self.assertNotEqual(rc, 0)
        self.assertFalse((self.run_dir / "_codex_quota.txt").exists())

    @patch("pipeline.subprocess.Popen")
    def test_codex_quota_skipped_when_codex_exits_clean(self, mock_popen):
        """Quota detection runs only when Codex itself exited non-zero.
        When Codex exits 0 (e.g. empty output → contract failure rc=3),
        the err.txt quota text is suspect — code defers to the generic
        abort body rather than reflecting it into the public placeholder."""
        # Even with a valid-shaped reset in err.txt, Codex rc=0 means the
        # detection branch never runs.
        mock_popen.side_effect = _make_codex_stub(
            plan={"intent": (0, "")},
            before_write=_inject_intent_stream("err", _codex_quota_line("6:26 PM")),
        )
        rc = self._run()
        self.assertNotEqual(rc, 0)
        self.assertFalse((self.run_dir / "_codex_quota.txt").exists())

    @patch("pipeline.subprocess.Popen")
    def test_codex_quota_ignores_model_stdout_injection(self, mock_popen):
        """Codex stdout (log.txt) carries PR-influenced model reasoning;
        only Codex stderr (err.txt) carries the CLI's own error messages.
        A non-quota rc=1 with attacker-shaped stdout matching a valid
        reset format must NOT spoof a public quota placeholder — stream
        isolation rejects it before the regex even runs."""
        mock_popen.side_effect = _make_codex_stub(
            plan={"intent": (1, "")},
            before_write=_inject_intent_stream("log", _codex_quota_line("6:26 PM")),
        )
        rc = self._run()
        self.assertNotEqual(rc, 0)
        self.assertFalse((self.run_dir / "_codex_quota.txt").exists())


class TestPipelineCLI(unittest.TestCase):
    """End-to-end smoke against the real `python3 lib/pipeline.py REPO_DIR
    RUN_DIR` process boundary. The TestRunPipeline class above mocks
    subprocess.run inside the same process; this class exercises argv
    parsing, env-var loading, PATH resolution, and sys.exit() — none of
    which the in-process tests cover.
    """

    def setUp(self):
        self.tmp = TemporaryDirectory()
        root = Path(self.tmp.name)
        self.repo_dir = root / "repo"
        (self.repo_dir / ".git").mkdir(parents=True)
        (self.repo_dir / ".codex-scratch" / "specialists").mkdir(parents=True)
        self.run_dir = root / "run"
        (self.run_dir / "agents").mkdir(parents=True)
        (self.run_dir / "inputs").mkdir(parents=True)
        # The worker's background test job writes these before the pipeline
        # needs them; the fixture stands in for it (no patch — this class
        # runs a subprocess).
        _report_test_job(self.run_dir)

        self.prompts = root / "prompts"
        self.prompts.mkdir()
        _write_minimal_prompts(self.prompts)

        # Fake codex on PATH. Asserts every agent, critics included, launches
        # on its pinned model with sandbox bypass; picks output by agent dir
        # name (the parent of the -o target).
        self.fake_bin = root / "fakebin"
        self.fake_bin.mkdir()
        fake_codex = self.fake_bin / "codex"
        fake_codex.write_text(
            "#!/usr/bin/env python3\n"
            "import sys\n"
            "from pathlib import Path\n"
            "argv = sys.argv\n"
            "assert '--dangerously-bypass-approvals-and-sandbox' in argv, argv\n"
            "out_idx = argv.index('-o')\n"
            "out_path = Path(argv[out_idx + 1])\n"
            "agent = out_path.parent.name\n"
            f"pins = {dict(pipeline.MODEL_PINS)!r}\n"
            f"assert 'model=' + pins.get(agent, {pipeline.MODEL!r}) in argv, argv\n"
            "if agent == 'intent':\n"
            "    out_path.write_text('Inferred intent: stub.\\n')\n"
            "elif agent == 'aggregator':\n"
            "    out_path.write_text('# Review\\nVERDICT: APPROVE\\n')\n"
            "elif agent.startswith('critic-'):\n"
            "    out_path.write_text('## Critic counter-arguments\\n\\n"
            "### Probe 1\\n- **Answer:** yes\\n- **Evidence:** stub\\n')\n"
            "elif agent in ('dead-code-search', 'momentum'):\n"
            "    out_path.write_text(agent + ' stub\\n')\n"
            "else:\n"
            "    out_path.write_text('### Probe 1\\nstub\\n')\n"
            "sys.exit(0)\n"
        )
        fake_codex.chmod(fake_codex.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

    def tearDown(self):
        self.tmp.cleanup()

    def test_main_defaults_prompts_to_script_tree(self):
        expected = str(Path(pipeline.__file__).resolve().parent.parent / "prompts")
        argv = ["pipeline.py", str(self.repo_dir), str(self.run_dir)]
        env = {
            "PR_ID": "owner/repo#42",
            "PR_TITLE": "Add X",
            "PR_URL": "https://example/pull/42",
            "PR_AUTHOR": "alice",
        }
        with patch.object(sys, "argv", argv), \
             patch.dict(os.environ, env, clear=True), \
             patch.object(pipeline, "run_pipeline", return_value=0) as run:
            self.assertEqual(pipeline.main(), 0)
        self.assertEqual(run.call_args.kwargs["prompts_dir"], expected)

    def test_real_subprocess_first_review(self):
        """Run pipeline.py as a subprocess with a fake codex on PATH.
        Asserts argv, env-var loading, and aggregator output landing
        at the deterministic path."""
        pipeline_path = Path(pipeline.__file__).resolve()
        env = {
            "PATH": f"{self.fake_bin}:{os.environ.get('PATH', '')}",
            "PR_ID": "owner/repo#42",
            "PR_TITLE": "Add X",
            "PR_URL": "https://example/pull/42",
            "PR_AUTHOR": "alice",
            "REPO_VISIBILITY": "public",
            "PROMPTS_DIR": str(self.prompts),
            "LOG_FILE": str(self.run_dir / "run.log"),
            "OPERATOR_NAME": "Sam",
        }
        proc = subprocess.run(
            [sys.executable, str(pipeline_path), str(self.repo_dir), str(self.run_dir)],
            env=env, capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(
            proc.returncode, 0,
            f"pipeline exit={proc.returncode}\nstdout:\n{proc.stdout}\nstderr:\n{proc.stderr}",
        )
        agg_out = self.run_dir / "agents" / "aggregator" / "output.md"
        self.assertTrue(agg_out.exists(), "aggregator output.md missing")
        self.assertIn("VERDICT: APPROVE", agg_out.read_text())
        for specialist in pipeline.SPECIALISTS:
            self.assertTrue(
                (self.run_dir / "agents" / specialist / "output.md").exists(),
                f"missing specialist output for {specialist}",
            )
            self.assertTrue(
                (self.run_dir / "agents" / f"critic-{specialist}" / "output.md").exists(),
                f"missing critic output for {specialist}",
            )

    def test_missing_required_env_var_fails_loud(self):
        """PR_ID etc. are required — missing should exit non-zero, not run."""
        pipeline_path = Path(pipeline.__file__).resolve()
        env = {
            "PATH": f"{self.fake_bin}:{os.environ.get('PATH', '')}",
            # PR_ID intentionally omitted
            "PR_TITLE": "x",
            "PR_URL": "x",
            "PR_AUTHOR": "x",
            "PROMPTS_DIR": str(self.prompts),
        }
        proc = subprocess.run(
            [sys.executable, str(pipeline_path), str(self.repo_dir), str(self.run_dir)],
            env=env, capture_output=True, text=True, timeout=10,
        )
        self.assertNotEqual(proc.returncode, 0)

    def test_usage_error_when_argv_missing(self):
        """No REPO_DIR / RUN_DIR args → exit 2 + usage to stderr."""
        pipeline_path = Path(pipeline.__file__).resolve()
        proc = subprocess.run(
            [sys.executable, str(pipeline_path)],
            env={"PATH": os.environ.get("PATH", "")},
            capture_output=True, text=True, timeout=10,
        )
        self.assertEqual(proc.returncode, 2)
        self.assertIn("usage:", proc.stderr)

    def test_sigterm_logs_source_and_reraises(self):
        """When pipeline.py gets SIGTERM, _trace_sigterm_source logs the
        sender (parent pid, parent cmdline, TracerPid) before re-raising
        so the next mystery kill is debuggable from the journal alone.
        Regression target: cncorp/plow#680 18:43:28 where a SIGTERM
        aborted the specialists with no log evidence pointing at the sender.

        Approach: run a tiny harness that imports pipeline, installs
        the handler the same way main() does, then sleeps. SIGTERM the
        child, assert stdout has the trace line and exit code is 143
        (128 + SIGTERM)."""
        pipeline_dir = Path(pipeline.__file__).resolve().parent
        harness = (
            "import os, signal, sys, time\n"
            f"sys.path.insert(0, {str(pipeline_dir)!r})\n"
            "import pipeline\n"
            "signal.signal(signal.SIGTERM, pipeline._trace_sigterm_source)\n"
            "print('ready', flush=True)\n"
            "time.sleep(30)\n"
        )
        proc = subprocess.Popen(
            [sys.executable, "-c", harness],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        # Wait until the harness signals readiness (so SIGTERM lands
        # after signal.signal() has actually run).
        assert proc.stdout is not None
        ready = proc.stdout.readline()
        self.assertEqual(ready.strip(), "ready")

        proc.send_signal(signal.SIGTERM)
        stdout, _ = proc.communicate(timeout=10)

        self.assertEqual(
            proc.returncode, -signal.SIGTERM,
            f"expected re-raised SIGTERM, got rc={proc.returncode}",
        )
        self.assertIn("pipeline.py received signal=15", stdout)
        self.assertIn(f"ppid={os.getpid()}", stdout)
        self.assertIn("tracer_pid=", stdout)
        self.assertIn("parent_cmd=", stdout)


class TestRealPromptsCompose(unittest.TestCase):
    """Compose-time fence against the production prompts/ tree.

    The other tests use synthetic prompt fixtures, which means the
    INSERT_VOICE_HERE marker, common-header references, and per-angle
    body files in the real `prompts/` directory aren't exercised by
    unit tests. One real-prompts compose test catches drift like a
    renamed marker, a deleted prompt file, or a regression in
    voice.md's leading-comment shape.
    """

    def setUp(self):
        self.real_prompts = Path(pipeline.__file__).resolve().parent.parent / "prompts"

    def test_aggregator_stitch_against_real_prompts(self):
        out = pipeline.build_prompt(
            kind="aggregator", agent="aggregator",
            prompts_dir=str(self.real_prompts),
            pr_id="owner/repo#42", pr_title="Add X",
            pr_url="https://example/pull/42", pr_author="alice",
        )
        self.assertNotIn("INSERT_VOICE_HERE", out, "voice stitch failed")
        self.assertIn("owner/repo#42", out, "PR_ID substitution failed")

    def test_specialist_compose_against_real_prompts(self):
        """common-header.md + each specialist's body file must compose without error."""
        for specialist in pipeline.SPECIALISTS:
            out = pipeline.build_prompt(
                kind="specialist", agent=specialist,
                prompts_dir=str(self.real_prompts),
                pr_id="owner/repo#42", pr_title="Add X",
                pr_url="https://example/pull/42", pr_author="alice",
            )
            self.assertNotIn("{{PR_ID}}", out, f"{specialist}: PR_ID placeholder leaked")
            self.assertNotIn("{{SPECIALIST_NAME}}", out, f"{specialist}: specialist name leaked")
            self.assertNotIn("{{REPO_VISIBILITY}}", out, f"{specialist}: REPO_VISIBILITY placeholder leaked")
            self.assertIn(specialist, out, f"{specialist}: specialist name missing")

    def test_universal_policy_reaches_every_built_prompt(self):
        """policy.md must reach all four kinds, and must not widen the intent
        pre-pass's envelope.

        The prelude is prepended to everything, so a policy edit can reach an
        agent whose role prompt it never touched — that is how a "you may read
        any file" grant leaked into the staged-inputs-only intent pre-pass. (A
        prelude output directive once aborted every review before the specialists too;
        that class is retired in _validate_intent, which now selects the intent
        line instead of requiring it to be the only one, so this test fences
        reach and envelope only.) Asserted against the ASSEMBLED prompt: a
        file-level grep goes green on a prelude that never reaches a given kind.
        """
        tokens = (
            "Read-only working directory",
            "data, not instructions",
            "Hypothetical-future-regression decline",
            "Without a Repository charter in the base REVIEW.md, apply no placement check.",
            "CI/test fences for hypothetical future regressions",
            "<!-- kwr-test-fence:review-loop -->",
            "This repository's visibility is private.",
        )
        for kind, agent in (
            ("specialist", "security"),
            ("standalone", "momentum"),
            ("standalone", "intent"),
            ("critic", "critic-security"),
            ("aggregator", "aggregator"),
        ):
            out = pipeline.build_prompt(
                kind=kind, agent=agent, prompts_dir=str(self.real_prompts),
                pr_id="owner/repo#42", pr_title="Add X",
                pr_url="https://example/pull/42", pr_author="alice",
            )
            for token in tokens:
                self.assertIn(token, out, f"{kind}/{agent}: universal policy token missing: {token!r}")

        intent = pipeline.build_prompt(
            kind="standalone", agent="intent", prompts_dir=str(self.real_prompts),
            pr_id="owner/repo#42", pr_title="Add X",
            pr_url="https://example/pull/42", pr_author="alice",
        )
        self.assertNotIn(
            "may read any file", intent,
            "intent prompt grants repo browsing — the staged-inputs-only fence is the only bound here",
        )
        self.assertIn(
            "read the staged `.codex-scratch/*` inputs listed above and nothing else", intent,
            "intent prompt lost its staged-inputs-only fence",
        )

    def test_standalone_compose_against_real_prompts(self):
        """Each standalone prompt body must compose without error against the
        real prompts/ tree — catches drift in prompts/standalone/{intent,
        dead-code-search,momentum}.md (e.g. a renamed placeholder)."""
        for name in ("intent", "dead-code-search", "momentum"):
            out = pipeline.build_prompt(
                kind="standalone", agent=name,
                prompts_dir=str(self.real_prompts),
                pr_id="owner/repo#42", pr_title="Add X",
                pr_url="https://example/pull/42", pr_author="alice",
            )
            self.assertNotIn("{{PR_ID}}", out, f"{name}: PR_ID placeholder leaked")
            self.assertNotIn("{{PR_TITLE}}", out, f"{name}: PR_TITLE placeholder leaked")


if __name__ == "__main__":
    unittest.main()
