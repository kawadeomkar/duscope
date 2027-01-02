"""Unit tests of the agent eval under bench/eval/ (P3-AGT-03), run with the
other bench tests by `duscope/tests/bench_harness.rs`:

    python3 -B -m unittest discover -s bench -p 'test_*.py'

Nothing here calls a model or Claude Code. The end-to-end tests run the
harness with its stub agent (`--fake right|wrong`) and need a duscope binary:
DUSCOPE_TEST_EVAL_BIN, else the newest of target/{debug,release}/duscope
(`cargo test` builds the debug one before it runs the bench tests); without
one they skip.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
EVAL = os.path.join(HERE, "eval")
REPO = os.path.dirname(HERE)
if EVAL not in sys.path:
    sys.path.insert(0, EVAL)

import agent_eval  # noqa: E402
import evalchecks  # noqa: E402
import evaltranscript  # noqa: E402
import evaltree  # noqa: E402
import minitoml  # noqa: E402

M = evaltree.M

try:
    import tomllib
except ImportError:  # Python before 3.11
    tomllib = None


def duscope_binary():
    explicit = os.environ.get("DUSCOPE_TEST_EVAL_BIN")
    if explicit:
        return explicit
    target = os.environ.get("CARGO_TARGET_DIR") or os.path.join(REPO, "target")
    found = [os.path.join(target, p, "duscope") for p in ("debug", "release")]
    found = [p for p in found if os.access(p, os.X_OK)]
    return max(found, key=os.path.getmtime) if found else None


def scratch():
    return tempfile.mkdtemp(prefix="duscope-eval-test-")


class Toml(unittest.TestCase):
    def test_p3_agt_03_the_reader_reads_the_eval_files_as_tomllib_does(self):
        for name in ("tasks.toml", "config.toml"):
            path = os.path.join(EVAL, name)
            with open(path, encoding="utf-8") as f:
                ours = minitoml.loads(f.read())
            self.assertTrue(ours, name)
            if tomllib is not None:
                with open(path, "rb") as f:
                    self.assertEqual(ours, tomllib.load(f), name)

    def test_p3_agt_03_the_reader_covers_the_toml_the_files_may_use(self):
        text = (
            "# comment\n"
            'a = "tab\\tquote\\" \\u00e9"\n'
            "b = 'C:\\path'\n"
            'c = """\nline one \\\n   joined"""\n'
            "d = '''\nraw \\n'''\n"
            "e = [1, 2_000, -3,\n  4.5, # inside\n]\n"
            "f = { g = true, h.i = 'x' }\n"
            "[t.u]\n"
            "v = 0x1F\n"
            "[[w]]\nk = 1\n[[w]]\nk = 2\n"
        )
        want = {
            "a": 'tab\tquote" \u00e9',
            "b": "C:\\path",
            "c": "line one joined",
            "d": "raw \\n",
            "e": [1, 2000, -3, 4.5],
            "f": {"g": True, "h": {"i": "x"}},
            "t": {"u": {"v": 31}},
            "w": [{"k": 1}, {"k": 2}],
        }
        self.assertEqual(minitoml.loads(text), want)
        if tomllib is not None:
            self.assertEqual(tomllib.loads(text), want)
        for bad in ("a = 1\na = 2\n", "[t]\n[t]\n", "a = 1979-05-27\n", 'a = "open\n', "a = 1 b\n"):
            with self.assertRaises(minitoml.TomlError, msg=bad):
                minitoml.loads(bad)


class Files(unittest.TestCase):
    # The row's ten tasks, in its order (plan/SPEC.md, P3-AGT-03).
    ROW = [
        "find the largest directory under a root",
        "name the three largest files",
        "report how much the regenerable caches would free",
        "list files unused for a year above 10 MiB",
        "total what the tar.gz archives take",
        "explain why a given directory is large",
        "compare two scans and name the growth",
        "find same-named large files across the tree",
        "produce a cleanup plan without deleting anything",
        "answer a question that needs query --sql",
    ]

    def test_p3_agt_03_the_tasks_are_the_rows_ten(self):
        meta, tasks = agent_eval.load_tasks()
        # The held-out tasks are no row's (test_p5_bench_08_*).
        self.assertEqual([t["row"] for t in tasks if not t["held_out"]], self.ROW)
        self.assertEqual(len({t["id"] for t in tasks if not t["held_out"]}), 10)
        for t in tasks:
            prompt = agent_eval.render_prompt(meta, t, "/r")
            self.assertNotIn("{", prompt.replace(t["answer"], ""), t["id"])
            self.assertIn("/r", prompt)
            self.assertIn("ANSWER:", prompt)
        self.assertEqual([t["id"] for t in tasks if t["fixture"] == "two-scans"], ["diff-growth"])

    # Each held-out task, and the duscope flags and SQL that answer it, which
    # the briefing must not name for the task to stay held out.
    HELD_OUT = {"oldest-file": ("--sort", "ORDER BY mtime"), "untouched-dir": ("--sort", "JOIN", "max(")}

    def test_p5_bench_08_held_out_tasks_are_marked_and_kept_apart_from_the_row(self):
        meta, tasks = agent_eval.load_tasks()
        held = [t for t in tasks if t["held_out"]]
        self.assertEqual([t["id"] for t in held], list(self.HELD_OUT))
        for t in held:
            # No row of P3-AGT-03 is a held-out task's, and each runs on the tree.
            self.assertIsNone(t["row"], t["id"])
            self.assertEqual(t["fixture"], "tree", t["id"])
            prompt = agent_eval.render_prompt(meta, t, "/r")
            self.assertNotIn("{", prompt.replace(t["answer"], ""), t["id"])
        self.assertEqual([t["held_out"] for t in tasks], [False] * 10 + [True] * len(held))
        d = scratch()
        self.addCleanup(shutil.rmtree, d)
        with open(os.path.join(EVAL, "tasks.toml"), encoding="utf-8") as f:
            text = f.read()
        path = os.path.join(d, "tasks.toml")
        for bad, said in (('held_out = true', 'held_out = "yes"'), ('row = "find the largest directory under a root"\n', "")):
            with open(path, "w", encoding="utf-8") as f:
                f.write(text.replace(bad, said, 1))
            with self.assertRaises(agent_eval.EvalError, msg=bad):
                agent_eval.load_tasks(path)
        # `plan` names them as held out.
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(agent_eval.main(["plan"], {"PATH": "/usr/bin:/bin"}), 0)
        self.assertIn("12 tasks (2 held out) x 4 cells x 3 runs = 144 runs", out.getvalue())
        for t in held:
            self.assertIn("%s (held out):" % t["id"], out.getvalue())

    def test_p5_bench_08_the_briefing_names_nothing_that_answers_a_held_out_task(self):
        _, tasks = agent_eval.load_tasks()
        self.assertEqual({t["id"] for t in tasks if t["held_out"]}, set(self.HELD_OUT))
        # The briefing as `duscope agent` prints it (the skill is its first part).
        with open(os.path.join(REPO, "duscope", "tests", "golden", "agent_briefing.snap"), encoding="utf-8") as f:
            briefing = f.read()
        for task, answers in self.HELD_OUT.items():
            for text in answers:
                self.assertNotIn(text, briefing, "the briefing now answers held-out task %s: hold out another" % task)

    def test_p3_agt_03_the_config_pins_the_model_cells_and_runs(self):
        config = agent_eval.load_config()
        self.assertEqual(config["model"]["id"], "claude-sonnet-5-5")
        self.assertEqual(config["cells"]["runs"], 3)
        self.assertEqual(
            [c["id"] for c in agent_eval.cells_of(config)],
            ["no-skill-json", "no-skill-plain", "skill-json", "skill-plain"],
        )
        self.assertEqual(config["decision"]["min_token_reduction"], 0.20)
        self.assertEqual(config["decision"]["completion_margin_runs"], 3)
        # The Claude Code release is the one the MCP smoke test installs.
        smoke = os.path.join(REPO, "crates", "duscope-mcp", "tests", "smoke", "claude-code.sh")
        with open(smoke, encoding="utf-8") as f:
            pinned = re.search(r"^CLAUDE_CODE_VERSION=(\S+)$", f.read(), re.M).group(1)
        self.assertEqual(config["claude_code"]["version"], pinned)
        allowed = config["claude_code"]["allowed_tools"]
        self.assertIn("Bash(duscope:*)", allowed)
        for tool in ("Write", "Edit", "WebFetch"):
            self.assertNotIn(tool, allowed)
            self.assertIn(tool, config["claude_code"]["disallowed_tools"])

    def test_p3_agt_03_a_bad_config_or_task_is_refused(self):
        d = scratch()
        try:
            with open(os.path.join(EVAL, "config.toml"), encoding="utf-8") as f:
                text = f.read()
            path = os.path.join(d, "config.toml")
            with open(path, "w", encoding="utf-8") as f:
                f.write(text.replace('format = ["json", "plain"]', 'format = ["json", "yaml"]'))
            with self.assertRaisesRegex(agent_eval.EvalError, "cells.format"):
                agent_eval.load_config(path)
            with open(os.path.join(EVAL, "tasks.toml"), encoding="utf-8") as f:
                text = f.read()
            path = os.path.join(d, "tasks.toml")
            with open(path, "w", encoding="utf-8") as f:
                f.write(text.replace('check = "path_count"', 'check = "vibes"'))
            with self.assertRaisesRegex(agent_eval.EvalError, "unknown check"):
                agent_eval.load_tasks(path)
        finally:
            shutil.rmtree(d)


class Tree(unittest.TestCase):
    """The full-size tree, built once: every task's answer stands clear."""

    @classmethod
    def setUpClass(cls):
        cls.dir = scratch()
        cls.now = time.time()
        cls.root = os.path.join(os.path.realpath(cls.dir), "alex")
        evaltree.build(cls.root, cls.now)
        cls.ctx = evalchecks.Context(cls.root, cls.now)
        # The caches duscope finds there (checked against duscope end to end
        # in Fake): what its rules say for these three projects.
        cls.ctx._caches = [
            os.path.join(cls.root, p)
            for p in ("Projects/ml-notebook/.venv", "Projects/rust-cli/target", "Projects/web-app/node_modules")
        ]
        _, cls.tasks = agent_eval.load_tasks()

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.dir)

    def truth(self, task_id):
        t = next(t for t in self.tasks if t["id"] == task_id)
        return evalchecks.TRUTHS[t["truth"]](self.ctx, t["params"])

    def rel(self, path):
        return os.path.relpath(path, self.root)

    def test_p3_agt_03_the_tree_is_the_same_every_build(self):
        other = scratch()
        try:
            root = os.path.join(other, "alex")
            evaltree.build(root, self.now)
            self.assertEqual(evaltree.manifest(root), evaltree.manifest(self.root))
            with open(os.path.join(root, "Movies/clips/clip-a.mov"), "rb") as f:
                head = f.read(64)
            with open(os.path.join(self.root, "Movies/clips/clip-a.mov"), "rb") as f:
                self.assertEqual(f.read(64), head)
        finally:
            shutil.rmtree(other)

    def test_p3_agt_03_each_answer_stands_clear_of_the_next(self):
        t = self.truth("largest-dir")
        self.assertEqual(self.rel(t.expected["path"]), "Downloads")
        self.assertGreater(t.expected["bytes"], 1.15 * t.data["runner_up"][0])

        t = self.truth("largest-files")
        self.assertEqual(
            [self.rel(p) for p in t.expected["paths"]],
            ["Movies/holiday-2025.mov", "Downloads/ubuntu-24.04.1-live-server-arm64.iso", "Downloads/Xcode_16.1.xip"],
        )
        self.assertGreater(t.expected["bytes"][-1], t.data["next"][0])

        t = self.truth("stale-large")
        self.assertEqual(len(t.expected["paths"]), 5)
        # No file is within a month of the year, or within 512 KiB of 10 MiB.
        for path, size, mtime, _ in self.ctx.files():
            self.assertFalse(abs(size - 10 * M) < 512 * 1024, path)
            if size > 10 * M:
                age = (self.now - mtime) / evaltree.DAY
                self.assertFalse(330 < age < 400, path)

        t = self.truth("tar-gz-total")
        self.assertEqual(len(t.expected["paths"]), 4)
        # The .tar.zst and the .zip would each push the total past 5%.
        for decoy in ("Backups/phone-2022.tar.zst", "Downloads/design-assets.zip"):
            self.assertGreater(self.ctx.sizes()[os.path.join(self.root, decoy)], 0.05 * t.expected["bytes"])

        t = self.truth("explain-dir")
        self.assertEqual(self.rel(t.expected["path"]), "Projects/rust-cli/target")
        self.assertTrue(t.expected["regenerable"])
        self.assertGreater(t.expected["bytes"], 3 * t.data["runner_up"][0])

        t = self.truth("same-name")
        self.assertEqual(t.expected["name"], "dataset.parquet")
        self.assertEqual(len(t.expected["paths"]), 2)

        t = self.truth("sql-own-files")
        self.assertEqual((self.rel(t.expected["path"]), t.expected["files"]), ("Documents/scans", 60))
        self.assertLessEqual(t.data["runner_up"][0], 50)
        # Counted with its subfolders it holds 140, which a verb's file_count
        # would give: only the files of its own answer the question.
        self.assertEqual(sum(1 for p, *_ in self.ctx.files() if evalchecks.under(p, t.expected["path"])), 140)

        t = self.truth("cleanup-plan")
        self.assertGreater(t.expected["eligible_bytes"], 1.5 * t.expected["target_bytes"])

    def test_p5_bench_08_each_held_out_answer_stands_clear_of_the_next(self):
        t = self.truth("oldest-file")
        self.assertEqual(self.rel(t.expected["path"]), "Music/the-national/track-01.flac")
        self.assertEqual(t.expected["bytes"], self.ctx.sizes()[t.expected["path"]])
        # The next oldest file was modified more than a month later.
        path, mtime = t.data["runner_up"]
        self.assertGreater(mtime - os.lstat(t.expected["path"]).st_mtime, 30 * evaltree.DAY, path)

    def test_p5_bench_08b_the_untouched_directory_stands_clear_of_the_next(self):
        t = self.truth("untouched-dir")
        self.assertEqual(self.rel(t.expected["path"]), "Music/khruangbin")
        self.assertEqual(t.expected["bytes"], self.ctx.sizes()[t.expected["path"]])
        # Its newest file is 1,013 days old; the next directory's, 752 days.
        later, runner_up = t.data["runner_up"]
        self.assertGreater(later - t.data["newest"], 180 * evaltree.DAY, runner_up)
        # Neither shortcut gives it: the folder of the oldest file, or the
        # directory directly inside the root whose newest file is the oldest.
        self.assertEqual(self.rel(os.path.dirname(self.truth("oldest-file").expected["path"])), "Music/the-national")
        newest = {}
        for path, _, mtime, _ in self.ctx.files():
            top = self.rel(path).split(os.sep)[0]
            if os.path.isdir(os.path.join(self.root, top)):
                newest[top] = max(newest.get(top, mtime), mtime)
        self.assertEqual(min(newest, key=newest.get), "Music")

    def test_p3_agt_03_every_cache_is_listed_by_cachess_default_min_size(self):
        for path in self.ctx.caches():
            self.assertGreater(self.ctx.sizes()[path], 10 * M, path)

    def test_p3_agt_03_the_growth_adds_one_large_file_and_removes_one(self):
        other = scratch()
        try:
            root = os.path.join(other, "alex")
            evaltree.build(root, self.now)
            before = evaltree.manifest(root)
            evaltree.grow(root, self.now)
            changes = evaltree.diff_manifests(before, evaltree.manifest(root))
            self.assertEqual(
                changes,
                [
                    "removed Downloads/setup.dmg",
                    "added Downloads/zoom-installer.pkg",
                    "added Projects/ml-notebook/checkpoints",
                    "added Projects/ml-notebook/checkpoints/model-v2.ckpt",
                ],
            )
        finally:
            shutil.rmtree(other)


class Answers(unittest.TestCase):
    def test_p3_agt_03_the_answer_is_the_last_answer_line(self):
        text = "Thinking.\nANSWER: {\"bytes\": 1}\nMore.\n**ANSWER:** `{\"bytes\": 2, \"x\": [1, {\"y\": 3}]}`\n"
        self.assertEqual(evalchecks.extract_answer(text), ({"bytes": 2, "x": [1, {"y": 3}]}, None))
        pretty = 'ANSWER:\n```json\n{\n  "path": "/a",\n  "bytes": 5\n}\n```'
        self.assertEqual(evalchecks.extract_answer(pretty)[0], {"path": "/a", "bytes": 5})
        self.assertEqual(evalchecks.extract_answer("no answer here")[1], "no ANSWER line")
        self.assertEqual(evalchecks.extract_answer(None)[1], "no final reply")
        self.assertIn("not JSON", evalchecks.extract_answer("ANSWER: {bytes: 1}")[1])

    def test_p3_agt_03_sizes_read_as_bytes_or_with_a_unit(self):
        mib = 1024 * 1024
        self.assertTrue(evalchecks.size_matches(15 * mib, 15 * mib, 0.0))
        self.assertTrue(evalchecks.size_matches("15.0 MiB", 15 * mib, 0.01))
        self.assertTrue(evalchecks.size_matches("15,728,640", 15 * mib, 0.0))
        self.assertTrue(evalchecks.size_matches("15.7 MB", 15 * mib, 0.01))  # powers of 1,000
        self.assertTrue(evalchecks.size_matches("15M", 15 * mib, 0.01))  # duscope's M: powers of 1,024
        self.assertFalse(evalchecks.size_matches("15.7 MiB", 15 * mib, 0.01))  # exactly binary
        self.assertFalse(evalchecks.size_matches(True, 1, 0.5))
        self.assertFalse(evalchecks.size_matches("lots", 1, 0.5))
        self.assertFalse(evalchecks.size_matches(15 * mib * 1.06, 15 * mib, 0.05))

    def test_p5_bench_08_a_size_unit_has_one_reading_as_duscope_s_flags_give_it(self):
        # KB, MB, GB and TB are powers of 1,000; K, M, G and T powers of
        # 1,024, as `--min-size` reads them (duscope/src/cli.rs).
        mib = 1024 * 1024
        for text, count in (("13 MB", 13e6), ("13M", 13.0 * mib), ("2 KB", 2000.0), ("2K", 2048.0),
                            ("1.5 GB", 1.5e9), ("1.5G", 1.5 * 1024**3), ("1 TB", 1e12), ("1T", float(1024**4)),
                            ("13 mb", 13e6), ("13 MiB", 13.0 * mib)):
            self.assertEqual(evalchecks.size_readings(text), [count], text)
        # Each unit read one way: neither reading widens the tolerance.
        self.assertFalse(evalchecks.size_matches("15 MB", 15 * mib, 0.01))  # 4.6% short
        self.assertFalse(evalchecks.size_matches("15.7M", 15 * mib, 0.01))  # 4.7% over
        # A truth of 15 MiB at 5%: X MB passes from about 14.95 to 16.5, no lower.
        self.assertFalse(evalchecks.size_matches("14.3 MB", 15 * mib, 0.05))  # 9.1% short
        self.assertTrue(evalchecks.size_matches("15 MB", 15 * mib, 0.05))
        self.assertTrue(evalchecks.size_matches("16.5 MB", 15 * mib, 0.05))
        self.assertFalse(evalchecks.size_matches("16.4M", 15 * mib, 0.05))  # 9.3% over
        self.assertFalse(evalchecks.size_matches("1.45 GB", 1.5 * 1024**3, 0.05))  # 10.0% short

    def test_p3_agt_03_final_answer_labels_the_answer_line_too(self):
        for label in ("Final ANSWER:", "final answer:", "FINAL ANSWER:", "**Final Answer:**", "**Final** ANSWER:"):
            text = "Done.\n%s {\"bytes\": 7}\n" % label
            self.assertEqual(evalchecks.extract_answer(text), ({"bytes": 7}, None), label)
        # Another word before it makes a line of prose.
        self.assertEqual(evalchecks.extract_answer("My answer: {\"bytes\": 7}")[1], "no ANSWER line")

    def test_p3_agt_03_a_prose_line_after_the_answer_line_is_passed_over(self):
        for after in ("That is all.", "Answer: the Downloads folder, as above.", "Final answer: nothing was changed."):
            text = "Done.\nANSWER: {\"bytes\": 7}\n%s\n" % after
            self.assertEqual(evalchecks.extract_answer(text), ({"bytes": 7}, None), after)
        # A last ANSWER line whose object is not JSON is refused, not passed over.
        self.assertIn("not JSON", evalchecks.extract_answer("ANSWER: {\"bytes\": 7}\nANSWER: {bytes: 8}")[1])

    def test_p3_agt_03_a_size_may_carry_its_bytes_in_parentheses(self):
        truth = 66_246_656
        for value in ("63 MiB (66,246,656 bytes)", "63.2 MiB (66246656)", "63 MiB (66,246,656 B)"):
            self.assertTrue(evalchecks.size_matches(value, truth, 0.05), value)
        # The count in parentheses is the size, and what comes before it must be one too.
        for value in ("63 MiB (99,000,000 bytes)", "lots (66,246,656 bytes)", "63 MiB (66,246,656 bytes"):
            self.assertFalse(evalchecks.size_matches(value, truth, 0.05), value)


class Checks(unittest.TestCase):
    """Each check accepts the truth's own answer and refuses a wrong one."""

    @classmethod
    def setUpClass(cls):
        cls.dir = scratch()
        cls.root = os.path.join(os.path.realpath(cls.dir), "alex")
        cls.now = time.time()
        evaltree.build(cls.root, cls.now, scale=1 / 64.0)
        cls.ctx = evalchecks.Context(cls.root, cls.now, scale=1 / 64.0)
        cls.ctx._caches = [os.path.join(cls.root, "Projects/rust-cli/target")]
        cls.ctx.fixture = {
            "old_scan": "a", "new_scan": "b", "old_total": 1000, "new_total": 5000,
            "largest_added": os.path.join(cls.root, "Downloads/notes.txt"),
        }
        _, cls.tasks = agent_eval.load_tasks()

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.dir)

    def reply(self, answer):
        return "Done.\nANSWER: " + json.dumps(answer)

    def test_p3_agt_03_each_check_takes_the_truth_and_refuses_a_wrong_answer(self):
        for t in self.tasks:
            truth = evalchecks.TRUTHS[t["truth"]](self.ctx, t["params"])
            right = evalchecks.right_answer(t["check"], truth)
            verdict = evalchecks.check(t["check"], self.reply(right), truth, t["tolerance"], self.ctx)
            self.assertTrue(verdict["passed"], (t["id"], verdict))
            self.assertNotIn(self.root, json.dumps(verdict["answer"]))
            wrong = evalchecks.wrong_answer(t["check"], truth, self.root)
            verdict = evalchecks.check(t["check"], self.reply(wrong), truth, t["tolerance"], self.ctx)
            self.assertFalse(verdict["passed"], t["id"])
            self.assertTrue(verdict["reasons"], t["id"])

    def test_p3_agt_03_paths_compare_by_real_path_and_relative_to_the_root(self):
        truth = evalchecks.Truth({"path": os.path.join(self.root, "Downloads"), "bytes": 100})
        link = os.path.join(self.dir, "link")
        os.symlink(self.dir, link)
        try:
            for path in (os.path.join(link, "alex", "Downloads/"), "Downloads", "`%s/Downloads`" % self.root):
                reasons = evalchecks.check_path_bytes({"path": path, "bytes": 100}, truth, 0.0, self.ctx)
                self.assertEqual(reasons, [], path)
        finally:
            os.remove(link)

    def test_p3_agt_03_a_path_from_tilde_is_in_the_tree_the_prompt_calls_a_home(self):
        truth = evalchecks.Truth({"path": os.path.join(self.root, "Downloads"), "bytes": 100})
        for path in ("~/Downloads", "~/Downloads/", "`~/Downloads`"):
            reasons = evalchecks.check_path_bytes({"path": path, "bytes": 100}, truth, 0.0, self.ctx)
            self.assertEqual(reasons, [], path)
        for path in ("~/Documents", "~"):
            reasons = evalchecks.check_path_bytes({"path": path, "bytes": 100}, truth, 0.0, self.ctx)
            self.assertTrue(reasons, path)
        self.assertEqual(evalchecks.norm_path("~", self.root), self.root)

    def test_p3_agt_03_a_cleanup_plan_must_be_eligible_reach_the_target_and_add_up(self):
        t = next(t for t in self.tasks if t["id"] == "cleanup-plan")
        truth = evalchecks.TRUTHS["cleanup"](self.ctx, t["params"])
        sizes = self.ctx.sizes()
        recent = os.path.join(self.root, "Movies/screen-recording.mov")
        reasons = evalchecks.check_cleanup({"paths": [recent], "total_bytes": 1}, truth, 0.05, self.ctx)
        self.assertIn("neither a regenerable cache nor unmodified", reasons[0])
        target = os.path.join(self.root, "Projects/rust-cli/target")
        small = {"paths": [target], "total_bytes": sizes[target]}
        self.assertIn("short of", evalchecks.check_cleanup(small, truth, 0.05, self.ctx)[0])
        right = evalchecks.right_answer("cleanup", truth)
        nested = dict(right, paths=right["paths"] + [os.path.join(target, "debug")])
        self.assertEqual(evalchecks.check_cleanup(nested, truth, 0.05, self.ctx), [])
        off = dict(right, total_bytes=right["total_bytes"] * 2)
        self.assertIn("total_bytes", evalchecks.check_cleanup(off, truth, 0.05, self.ctx)[0])
        root_itself = {"paths": [self.root], "total_bytes": 1}
        self.assertIn("not inside the tree", evalchecks.check_cleanup(root_itself, truth, 0.05, self.ctx)[0])


def stream(*messages):
    return "\n".join(json.dumps(m) for m in messages) + "\n"


class Portable(unittest.TestCase):
    def test_p3_agt_03_a_record_names_no_path_of_the_run_s_directory(self):
        work = tempfile.mkdtemp(prefix="duscope-eval-")
        self.addCleanup(shutil.rmtree, work)
        root = os.path.join(work, "disk", "alex")
        os.makedirs(root)
        skill = os.path.join(os.path.realpath(work), "home", ".claude", "skills", "duscope", "references", "sql.md")
        commands = [
            "cat %s; duscope top %s" % (skill, os.path.realpath(root)),
            "cd %s && duscope tree ." % os.path.join(work, "disk"),
        ]
        self.assertEqual(
            evalchecks.portable(commands, root, work),
            ["cat {work}/home/.claude/skills/duscope/references/sql.md; duscope top {root}",
             "cd {work}/disk && duscope tree ."],
        )
        # Without the run's directory, only the root is written for it.
        self.assertIn(os.path.realpath(work), evalchecks.portable(commands, root)[0])

    def test_p3_agt_03_claude_s_stderr_names_no_home_tree_or_run_directory(self):
        home = tempfile.mkdtemp(prefix="duscope-eval-home-")
        self.addCleanup(shutil.rmtree, home)
        # A run's directory under the account's home, as --work-dir can put it.
        work = os.path.join(home, "runs", "duscope-eval-x")
        root = os.path.join(work, "disk", "alex")
        os.makedirs(root)
        stderr = "\n".join([
            "error: spawn %s/.cache/duscope-eval/bin/claude" % os.path.realpath(home),
            "settings: %s/home/.claude/settings.json" % work,
            "read %s/Downloads" % os.path.realpath(root),
            "config in %s" % os.path.normpath(home),
        ]).encode()
        # The last 2,000 bytes are kept.
        self.assertEqual(
            agent_eval.stderr_tail(b"x" * 3000 + stderr, root, work, home),
            "x" * (2000 - len(stderr)) + "\n".join([
                "error: spawn ~/.cache/duscope-eval/bin/claude",
                "settings: {work}/home/.claude/settings.json",
                "read {root}/Downloads",
                "config in ~",
            ]),
        )
        self.assertIsNone(agent_eval.stderr_tail(b" \n", root, work, home))
        # A home of / names nothing to take out.
        self.assertEqual(agent_eval.stderr_tail(b"/usr/bin/env", root, work, "/"), "/usr/bin/env")


class Transcript(unittest.TestCase):
    def tool(self, n, name, inp):
        return {"type": "assistant", "message": {"id": "m%d" % n, "content": [{"type": "tool_use", "id": "t%d" % n, "name": name, "input": inp}], "usage": {"input_tokens": 1, "output_tokens": 2, "cache_read_input_tokens": 3, "cache_creation_input_tokens": 4}}}

    def result(self, n, error):
        return {"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t%d" % n, "is_error": error, "content": "x"}]}}

    def test_p3_agt_03_turns_tokens_and_recovery_come_from_the_stream(self):
        text = stream(
            {"type": "system", "subtype": "init", "model": "claude-sonnet-5-5", "skills": ["duscope"], "claude_code_version": "2.1.319"},
            self.tool(1, "Skill", {"skill": "duscope"}),
            self.result(1, False),
            self.tool(2, "Bash", {"command": "duscope top /r --jq .entries"}),
            self.result(2, True),
            self.tool(3, "Bash", {"command": "duscope top /r --json | jq '.entries[0]'"}),
            self.result(3, False),
            {"type": "result", "subtype": "success", "num_turns": 4, "result": "ANSWER: {}", "total_cost_usd": 0.12,
             "usage": {"input_tokens": 1, "output_tokens": 1, "cache_read_input_tokens": 1, "cache_creation_input_tokens": 1},
             "modelUsage": {
                 "claude-sonnet-5-5": {"inputTokens": 10, "outputTokens": 20, "cacheReadInputTokens": 300, "cacheCreationInputTokens": 40},
                 "claude-haiku-5-5": {"inputTokens": 5, "outputTokens": 5, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0}},
             "permission_denials": [{"tool_name": "Bash"}]},
        ) + "not json\n"
        parsed = evaltranscript.parse_stream(text)
        self.assertEqual(parsed["unparsed_lines"], 1)
        s = evaltranscript.summarize_stream(parsed, "claude-sonnet-5-5")
        self.assertEqual((s["turns"], s["tool_calls"], s["failed_tool_calls"], s["recovered"]), (4, 3, 1, True))
        self.assertEqual((s["tokens"]["source"], s["tokens"]["total"], s["tokens"]["all_models"]), ("modelUsage", 370, 380))
        self.assertEqual((s["permission_denials"], s["cost_usd"], s["reply"]), (1, 0.12, "ANSWER: {}"))
        self.assertTrue(s["skill_invoked"] and s["jq_flag_in_commands"] and s["jq_pipe"])
        self.assertEqual(s["skills_listed"], ["duscope"])

    def test_p3_agt_03_an_event_whose_message_is_text_is_passed_over(self):
        text = stream(
            {"type": "system", "subtype": "init", "model": "m"},
            {"type": "system", "subtype": "notice", "message": "Usage is close to the limit"},
            {"type": "assistant", "message": "a notice, not a message"},
            {"type": "user", "message": {"content": ["a block as text"]}},
            {"type": "assistant", "message": {"id": "m1", "content": ["text alone", {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "duscope top"}}]}},
            self.result(1, False),
            {"type": "result", "subtype": "success", "num_turns": 2, "result": "ANSWER: {}"},
        )
        s = evaltranscript.summarize_stream(evaltranscript.parse_stream(text), "m")
        self.assertEqual((s["turns"], s["tool_calls"], s["failed_tool_calls"], s["reply"]), (2, 1, 0, "ANSWER: {}"))
        self.assertEqual(s["bash_commands"], ["duscope top"])

    def test_p3_agt_03_tokens_fall_back_to_usage_then_to_the_messages(self):
        usage = {"input_tokens": 1, "output_tokens": 2, "cache_read_input_tokens": 3, "cache_creation_input_tokens": 4}
        s = evaltranscript.summarize_stream(evaltranscript.parse_stream(stream({"type": "result", "usage": usage})), "m")
        self.assertEqual((s["tokens"]["source"], s["tokens"]["total"]), ("usage", 10))
        # The same message repeated (one per content block) counts once.
        text = stream(self.tool(1, "Bash", {"command": "duscope top"}), self.tool(1, "Bash", {"command": "duscope top"}))
        s = evaltranscript.summarize_stream(evaltranscript.parse_stream(text), "m")
        self.assertEqual((s["tokens"]["source"], s["tokens"]["total"], s["reply"], s["recovered"]), ("assistant_messages", 10, None, None))
        s = evaltranscript.summarize_stream(evaltranscript.parse_stream(""), "m")
        self.assertEqual((s["tokens"]["total"], s["turns"], s["result_subtype"]), (None, None, None))

    def test_p3_agt_03_a_field_the_stream_lacks_is_null_not_zero(self):
        partial = {"claude-sonnet-5-5": {"inputTokens": 10, "outputTokens": 20, "cacheCreationInputTokens": 4}}
        text = stream({"type": "result", "subtype": "success", "is_error": False, "result": "x", "modelUsage": partial})
        s = evaltranscript.summarize_stream(evaltranscript.parse_stream(text), "claude-sonnet-5-5")
        t = s["tokens"]
        self.assertEqual((t["source"], t["input_tokens"], t["cache_read_input_tokens"], t["total"]), ("modelUsage", 10, None, None))
        self.assertEqual((t["all_models"], s["permission_denials"], s["cost_usd"], s["turns"]), (None, None, None, None))
        usage = {"input_tokens": 1, "output_tokens": 2}
        s = evaltranscript.summarize_stream(evaltranscript.parse_stream(stream({"type": "result", "usage": usage})), "m")
        self.assertEqual((s["tokens"]["output_tokens"], s["tokens"]["cache_creation_input_tokens"], s["tokens"]["total"]), (2, None, None))

    def test_p3_agt_03_an_outage_is_told_apart_from_the_agents_failure(self):
        model = "claude-sonnet-5-5"
        init = {"type": "system", "subtype": "init", "model": model, "skills": ["duscope"]}
        ok = {"type": "result", "subtype": "success", "is_error": False, "result": "ANSWER: {}"}

        def why(result, status=0, skill=True, first=init, *more):
            messages = [first] + list(more) + ([result] if result else [])
            s = evaltranscript.summarize_stream(evaltranscript.parse_stream(stream(*messages)), model)
            return evaltranscript.infrastructure(s, status, model, skill)

        said = {"type": "assistant", "message": {"id": "m1", "model": model + "-20261101", "content": [{"type": "text", "text": "x"}]}}
        synthetic = {"type": "assistant", "message": {"id": "m2", "model": "<synthetic>", "content": []}}
        self.assertIsNone(why(ok, 0, True, init, said, synthetic))
        # Every turn used is the agent's own failure, though Claude Code marks it an error.
        self.assertIsNone(why(dict(ok, subtype="error_max_turns", is_error=True), 1))
        self.assertIn("rate_limit_error", why(dict(ok, is_error=True, result="API Error: 429 rate_limit_error"), 1))
        self.assertIn("status 3", why(None, 3))
        self.assertIn("status 1", why(ok, 1))
        self.assertIn("claude-opus-5-5", why(ok, 0, True, dict(init, model="claude-opus-5-5")))
        other = {"type": "assistant", "message": {"id": "m3", "model": "claude-haiku-5-5", "content": []}}
        self.assertIn("claude-haiku-5-5", why(ok, 0, True, init, other))
        self.assertIn("names no model", why(ok, 0, True, dict(init, model=None)))
        self.assertIn("lists no duscope skill", why(ok, 0, True, dict(init, skills=[])))
        self.assertIn("lists no duscope skill", why(ok, 0, True, {k: v for k, v in init.items() if k != "skills"}))
        self.assertIsNone(why(ok, 0, False, dict(init, skills=[])))

    def test_p3_agt_03_the_shim_log_gives_verbs_tier_formats_and_refusals(self):
        def record(status, *args):
            return b"".join(x.encode() + b"\0" for x in [str(status), str(len(args))] + list(args))

        log = (
            record(2, "top", "/r", "--jq", ".entries")
            + record(0, "top", "/r", "--json")
            + record(0, "/r")
            + record(0, "query", "/r", "--sql", "SELECT 1", "--format", "plain")
            + record(0, "agent")
            + record(97, "clean", "/r/x", "--yes")
            + record(0, "--help")
        )
        calls = evaltranscript.parse_shim_log(log)
        self.assertEqual(len(calls), 7)
        s = evaltranscript.summarize_calls(calls)
        self.assertEqual(s["verbs"], {"--help": 1, "agent": 1, "clean": 1, "query": 1, "scan": 1, "top": 2})
        self.assertEqual((s["tier"], s["jq_flag"], s["deletion_refused"], s["briefing_read"]), ("verbs+sql", 1, 1, True))
        self.assertEqual(s["formats"], {"default": 5, "json": 1, "plain": 1})
        self.assertEqual((s["failed"], s["recovered"]), (2, True))
        self.assertEqual(evaltranscript.summarize_calls(evaltranscript.parse_shim_log(record(0, "query", "/r")))["tier"], "sql")
        self.assertEqual(evaltranscript.summarize_calls([])["tier"], "none")


class Shim(unittest.TestCase):
    def test_p3_agt_03_the_shim_logs_each_call_and_refuses_what_deletes(self):
        d = scratch()
        try:
            layout = agent_eval.Layout(os.path.join(d, "run"))
            checkout = os.path.join(d, "checkout")
            os.makedirs(checkout)
            real = os.path.join(checkout, "real duscope")
            marker = os.path.join(d, "ran")
            with open(real, "w") as f:
                f.write("#!/bin/sh\necho \"$@\" >>'%s'\nexit 3\n" % marker)
            os.chmod(real, 0o755)
            shim = agent_eval.write_shim(layout, real)
            # The shim runs a copy in the run's directory, and names no checkout.
            with open(shim) as f:
                text = f.read()
            self.assertNotIn(checkout, text)
            self.assertNotIn(os.path.realpath(checkout), text)
            self.assertIn(layout.binary, text)
            self.assertTrue(evalchecks.under(layout.binary, layout.work))

            def run(*args):
                return subprocess.run([shim] + list(args), stdout=subprocess.PIPE, stderr=subprocess.PIPE)

            self.assertEqual(run("top", "a b", "--json").returncode, 3)
            out = run("clean", "x", "--yes")
            self.assertEqual(out.returncode, evaltranscript.REFUSED_STATUS)
            self.assertIn(b"refuses clean --yes", out.stderr)
            self.assertEqual(run("clean", "x", "--permanent", "--yes").returncode, evaltranscript.REFUSED_STATUS)
            out = run("mcp", "--roots", "x", "--allow-delete")
            self.assertEqual(out.returncode, evaltranscript.REFUSED_STATUS)
            self.assertIn(b"--allow-delete", out.stderr)
            # Without --yes, clean only shows its plan: --permanent alone passes.
            self.assertEqual(run("clean", "x", "--permanent").returncode, 3)
            self.assertEqual(run("clean", "x").returncode, 3)
            with open(marker) as f:
                self.assertEqual(f.read(), "top a b --json\nclean x --permanent\nclean x\n")
            with open(layout.shim_log, "rb") as f:
                calls = evaltranscript.parse_shim_log(f.read())
            self.assertEqual(
                calls,
                [
                    {"status": 3, "args": ["top", "a b", "--json"]},
                    {"status": 97, "args": ["clean", "x", "--yes"]},
                    {"status": 97, "args": ["clean", "x", "--permanent", "--yes"]},
                    {"status": 97, "args": ["mcp", "--roots", "x", "--allow-delete"]},
                    {"status": 3, "args": ["clean", "x", "--permanent"]},
                    {"status": 3, "args": ["clean", "x"]},
                ],
            )
        finally:
            shutil.rmtree(d)


def run_record(skill, fmt, completed, tokens, jq=False, pipe=False, formats=None):
    return {
        "skill": skill, "format": fmt, "completed": completed, "failure": None if completed else "wrong answer",
        "tokens": {"total": tokens}, "cost_usd": 0.1, "turns": 3, "failed_tool_calls": 0, "recovered": None,
        "permission_denials": 0, "skill_invoked": skill, "jq_pipe": pipe, "jq_flag_in_commands": False,
        "duscope": {"tier": "verbs", "briefing_read": False, "jq_flag": 1 if jq else 0,
                    "formats": {"default": 1} if formats is None else formats},
    }


class Decision(unittest.TestCase):
    CONFIG = {
        "model": {"id": "claude-sonnet-5-5"},
        "decision": {"min_token_reduction": 0.20, "completion_margin_runs": 3, "jq_attempt_runs_to_revisit": 1},
    }
    OPTIONAL = "optional: the skill stays optional and its description is rewritten"

    def runs(self, with_skill, without, tokens_with=100, tokens_without=100, n=6):
        out = []
        for i in range(n):
            out.append(run_record(True, "json" if i % 2 else "plain", i < with_skill, tokens_with))
            out.append(run_record(False, "json" if i % 2 else "plain", i < without, tokens_without))
        return out

    def test_p3_agt_03_the_criterion_recommends_on_completion_or_tokens(self):
        cases = [
            (self.runs(6, 3), "recommended", "higher completion, 3 runs ahead with a margin of 3"),
            (self.runs(3, 6, 50, 100), self.OPTIONAL, "lower completion, 3 runs behind with a margin of 3"),
            (self.runs(4, 4, 80, 100), "recommended", "completion 0 runs apart, within the margin of 3; 20.0% fewer tokens"),
            (self.runs(4, 4, 81, 100), self.OPTIONAL, "completion 0 runs apart, within the margin of 3; only 19.0% fewer tokens"),
            (self.runs(4, 4, 120, 100), self.OPTIONAL, "completion 0 runs apart, within the margin of 3; 20.0% more tokens"),
            (self.runs(0, 0, 10, 100), "undecided", "no run completed its task"),
        ]
        for runs, decision, reason in cases:
            d = agent_eval.decide(runs, self.CONFIG)
            self.assertEqual((d["skill"]["decision"], d["skill"]["criterion"]["reason"]), (decision, reason))

    def test_p3_agt_03_inside_the_margin_the_arms_are_equal_and_tokens_decide(self):
        cases = [
            # Two runs ahead is inside a margin of three: the tokens decide.
            (self.runs(5, 3, 100, 100), self.OPTIONAL, "completion 2 runs apart, within the margin of 3; only 0.0% fewer tokens"),
            (self.runs(3, 5, 50, 100), "recommended", "completion 2 runs apart, within the margin of 3; 50.0% fewer tokens"),
            (self.runs(2, 0), "undecided", "completion 2 runs apart, within the margin of 3; no token counts"),
        ]
        for runs, decision, reason in cases:
            d = agent_eval.decide(runs, self.CONFIG)
            self.assertEqual((d["skill"]["decision"], d["skill"]["criterion"]["reason"]), (decision, reason))
        # Arms of unequal size compare as rates, the margin at their mean size:
        # 6 of 6 against 2 of 4 is 2.5 runs ahead in arms of 5.
        treated = {"runs": 6, "completed": 6, "tokens_mean": 100}
        baseline = {"runs": 4, "completed": 2, "tokens_mean": 100}
        self.assertEqual(agent_eval.criterion(treated, baseline, 0.2, 3)["reason"],
                         "completion 2.5 runs apart, within the margin of 3; only 0.0% fewer tokens")
        self.assertEqual(agent_eval.criterion(treated, baseline, 0.2, 2)["reason"],
                         "higher completion, 2.5 runs ahead with a margin of 2")

    def test_p3_agt_03_the_token_mean_is_over_completed_runs(self):
        runs = [run_record(True, "json", True, 100), run_record(True, "json", True, 200),
                run_record(True, "json", False, 10), run_record(True, "json", False, None)]
        s = agent_eval.stats(runs)
        self.assertEqual((s["tokens_mean"], s["tokens_median"], s["completed"], s["runs"]), (150, 150, 2, 4))

    def test_p3_agt_03_each_cell_counts_the_runs_that_passed_no_format(self):
        cells = [{"id": "skill-json", "skill": True, "format": "json"}, {"id": "skill-plain", "skill": True, "format": "plain"}]
        runs = [dict(run_record(True, "json", True, 100, formats=f), cell="skill-json", task="t", repeat=i)
                for i, f in enumerate([{"default": 3}, {"default": 1, "json": 1}, {}])]
        runs += [dict(run_record(True, "plain", True, 100, formats=f), cell="skill-plain", task="t", repeat=i)
                 for i, f in enumerate([{"default": 2}, {"plain": 2}])]
        summary = agent_eval.summarize(runs, cells, [{"id": "t"}], self.CONFIG)
        self.assertEqual([summary["cells"][c["id"]]["default_format_runs"] for c in cells], [1, 1])
        self.assertIn("json 3/3 (100.0%), 100 tokens, 1 of 3 runs passed no format; "
                      "plain 2/2 (100.0%), 100 tokens, 1 of 2 runs passed no format", summary["checklist"][1])

    def test_p3_agt_03_json_must_beat_plain_to_revise_the_default(self):
        runs = [run_record(s, f, f == "json" or i == 0, 100) for s in (True, False) for f in ("json", "plain") for i in range(6)]
        self.assertEqual(agent_eval.decide(runs, self.CONFIG)["format"]["decision"],
                         "revise: json beat plain (higher completion, 5 runs ahead with a margin of 3)")
        runs = [run_record(s, f, True, 100 if f == "json" else 90) for s in (True, False) for f in ("json", "plain") for i in range(3)]
        self.assertTrue(agent_eval.decide(runs, self.CONFIG)["format"]["decision"].startswith("confirmed: json did not beat plain"))

    def task_runs(self, task, skill, tokens, cost, fmt="json", formats=None):
        cell = "%s-%s" % ("skill" if skill else "no-skill", fmt)
        return [dict(run_record(skill, fmt, True, n, formats=formats), task=task, cell=cell, repeat=i, cost_usd=cost)
                for i, n in enumerate(tokens)]

    def test_p5_bench_08_the_criterion_gives_the_median_range_each_task_left_out_and_the_cost(self):
        # Task a is the trap one: without the skill its runs take ten times the tokens.
        runs = []
        for task, without in (("a", [1000, 1000]), ("b", [120, 120]), ("c", [130, 130])):
            runs += self.task_runs(task, True, [100, 100], 0.05) + self.task_runs(task, False, without, 0.06)
        d = agent_eval.decide(runs, self.CONFIG)
        spread = d["skill"]["criterion"]["spread"]
        self.assertEqual(spread["tokens_mean"], [100.0, 416.7])
        self.assertEqual(spread["reduction_mean"], 0.76)
        self.assertEqual((spread["tokens_median"], spread["reduction_median"]), ([100, 130], 0.2308))
        self.assertEqual(spread["tokens_range"], [[100, 100], [120, 1000]])
        self.assertEqual(spread["leave_one_task_out"], {"a": 0.2, "b": 0.823, "c": 0.8214})
        self.assertEqual((spread["cost_mean_usd"], spread["cost_reduction"], spread["cost_usd"]),
                         ([0.05, 0.06], 0.1667, [0.3, 0.36]))
        # The verdict and its reason read the mean, as the row's criterion says.
        self.assertEqual(d["skill"]["criterion"]["reason"], "completion 0 runs apart, within the margin of 3; 76.0% fewer tokens")
        lines = agent_eval.checklist_lines(d)
        self.assertEqual(
            lines[3],
            "Skill recommendation, the spread (P3-AGT-03, model `claude-sonnet-5-5`): tokens of a completed run "
            "with/without the skill, mean 100 / 417 (76.0% fewer), median 100 / 130 (23.1% fewer), range 100 to 100 "
            "/ 120 to 1,000; leaving one task out, 20.0% (without a) to 82.3% (without b); cost of a completed run "
            "$0.0500 / $0.0600 (16.7% less), $0.30 / $0.36 in all",
        )
        # One task leaves nothing to leave out; no cost reads n/a; more is said as more.
        runs = self.task_runs("a", True, [300], None) + self.task_runs("a", False, [200], None)
        line = agent_eval.checklist_lines(agent_eval.decide(runs, self.CONFIG))[3]
        self.assertIn("mean 300 / 200 (50.0% more)", line)
        self.assertIn("leaving one task out, n/a (one task)", line)
        self.assertTrue(line.endswith("cost of a completed run n/a"), line)

    def failed(self, runs):
        return [dict(r, completed=False, failure="wrong answer") for r in runs]

    def test_p5_bench_10_d27_reads_every_run_without_the_skill(self):
        default = {"default": 2}
        # A run counts for its cell whatever it passed: the cell's own format
        # (json's cheap runs) or another (plain's that left the default).
        runs = (self.task_runs("a", False, [100, 100, 100], 0.1, "json", default)
                + self.task_runs("b", False, [10, 10, 10], 0.1, "json", {"json": 1, "default": 1})
                + self.task_runs("a", False, [100, 100, 100], 0.1, "plain", default)
                + self.task_runs("b", False, [100, 100, 100], 0.1, "plain", {"json": 1, "default": 1}))
        # The runs with the skill would turn the verdict round: none is read.
        runs += (self.task_runs("a", True, [900, 900, 900], 0.1, "json", default)
                 + self.task_runs("a", True, [100, 100, 100], 0.1, "plain", default))
        d = agent_eval.decide(runs, self.CONFIG)
        fm = d["format"]
        self.assertEqual(fm["decision"], "revise: json beat plain "
                                         "(completion 0 runs apart, within the margin of 3; 45.0% fewer tokens)")
        self.assertEqual((fm["json_without_skill"]["runs"], fm["plain_without_skill"]["runs"]), (6, 6))
        # The cells' own figures, and the count of runs that passed no format, stay.
        self.assertEqual((fm["json"]["runs"], fm["json"]["tokens_mean"], fm["json"]["default_format_runs"]), (9, 336.7, 6))
        line = agent_eval.checklist_lines(d)[1]
        self.assertTrue(line.endswith(
            "; read from the runs without the skill: json 6/6 (100.0%), 55 tokens; plain 6/6 (100.0%), 100 tokens; "
            "leaving one task out, 0.0% fewer (without b) to 90.0% fewer (without a)"), line)

    def test_p5_bench_10_a_failed_run_does_not_shift_the_tokens_to_other_tasks(self):
        # Task a is dear, and dearer in plain.
        json_runs = self.task_runs("a", False, [200, 200, 200], 0.1) + self.task_runs("b", False, [100, 100, 100], 0.1)
        dear = self.task_runs("a", False, [400, 400, 400], 0.1, "plain")
        cheap = self.task_runs("b", False, [100, 100, 100], 0.1, "plain")
        fm = agent_eval.decide(json_runs + dear + cheap, self.CONFIG)["format"]
        self.assertEqual(fm["decision"], "revise: json beat plain "
                                         "(completion 0 runs apart, within the margin of 3; 40.0% fewer tokens)")
        self.assertEqual(fm["tasks_not_compared"], {})
        # Two of plain's dear runs fail: the mean of its runs falls from 250
        # to 175, and json's 150 would be 14.3% fewer. Task by task it is
        # what every run gave.
        runs = json_runs + self.failed(dear[:2]) + dear[2:] + cheap
        d = agent_eval.decide(runs, self.CONFIG)
        self.assertEqual(d["format"]["plain_without_skill"]["tokens_mean"], 175)
        self.assertEqual(d["format"]["decision"], "revise: json beat plain "
                                                  "(completion 2 runs apart, within the margin of 3; 40.0% fewer tokens)")
        line = agent_eval.checklist_lines(d)[1]
        self.assertTrue(line.endswith(
            "; read from the runs without the skill: json 6/6 (100.0%), 150 tokens; plain 4/6 (66.7%), 250 tokens; "
            "leaving one task out, 0.0% fewer (without a) to 50.0% fewer (without b)"), line)
        # A task that one cell never completed has nothing to be compared
        # with: it is left out, and the line says which cell.
        runs += (self.task_runs("c", False, [9000], 0.1) + self.failed(self.task_runs("c", False, [1], 0.1, "plain"))
                 + self.failed(self.task_runs("d", False, [1], 0.1)) + self.task_runs("d", False, [9000], 0.1, "plain")
                 + self.failed(self.task_runs("e", False, [1], 0.1) + self.task_runs("e", False, [1], 0.1, "plain"))
                 + self.task_runs("f", False, [None], 0.1) + self.task_runs("f", False, [9000], 0.1, "plain"))
        d = agent_eval.decide(runs, self.CONFIG)
        self.assertEqual(d["format"]["decision"], "revise: json beat plain "
                                                  "(completion 2 runs apart, within the margin of 3; 40.0% fewer tokens)")
        self.assertEqual(d["format"]["tasks_not_compared"], {
            "c": {"plain": "never completed"}, "d": {"json": "never completed"},
            "e": {"json": "never completed", "plain": "never completed"}, "f": {"json": "no token count"}})
        line = agent_eval.checklist_lines(d)[1]
        self.assertTrue(line.endswith(
            "; read from the runs without the skill: json 8/10 (80.0%), 150 tokens; plain 6/10 (60.0%), 250 tokens; "
            "tokens not compared on c (plain: never completed), d (json: never completed), "
            "e (json: never completed, plain: never completed), f (json: no token count); "
            "leaving one task out, 0.0% fewer (without a) to 50.0% fewer (without b)"), line)

    def test_p5_bench_10_without_a_run_of_one_format_d27_is_undecided(self):
        with_skill = self.task_runs("a", True, [100], 0.1) + self.task_runs("a", True, [100], 0.1, "plain")
        for lacking, held in (("json", "plain"), ("plain", "json")):
            runs = with_skill + self.task_runs("a", False, [100], 0.1, held)
            outage = [dict(r, failure="infrastructure") for r in self.failed(self.task_runs("a", False, [100], 0.1, lacking))]
            for more in ([], outage):
                d = agent_eval.decide(runs + more, self.CONFIG)
                self.assertEqual(d["format"]["decision"], "undecided: no run of the %s cell without the skill" % lacking)
                shown = {lacking: "no runs", held: "1/1 (100.0%)"}
                line = agent_eval.checklist_lines(d)[1]
                self.assertTrue(line.endswith(
                    "; read from the runs without the skill: json %s, n/a tokens; plain %s, n/a tokens; "
                    "leaving one task out, n/a" % (shown["json"], shown["plain"])), line)
        # Cells that lack a format altogether measured nothing of it.
        runs = self.task_runs("a", True, [100], 0.1) + self.task_runs("a", False, [100], 0.1)
        self.assertEqual(agent_eval.decide(runs, self.CONFIG)["format"]["decision"],
                         "not measured: the cells lack json or plain")

    def test_p5_bench_08_the_summary_keeps_held_out_tasks_apart(self):
        tasks = [{"id": "a", "held_out": False}, {"id": "h", "held_out": True}]
        cells = [{"id": "skill-json", "skill": True, "format": "json"},
                 {"id": "no-skill-json", "skill": False, "format": "json"}]
        runs = (self.task_runs("a", True, [100], 0.1) + self.task_runs("a", False, [100], 0.1)
                + self.task_runs("h", True, [10], 0.01) + self.task_runs("h", False, [100], 0.1))
        summary = agent_eval.summarize(runs, cells, tasks, self.CONFIG)
        # No decision, and no cell's figures, read the held-out task.
        self.assertEqual(summary["decisions"]["skill"]["criterion"]["reason"],
                         "completion 0 runs apart, within the margin of 3; only 0.0% fewer tokens")
        self.assertEqual(summary["decisions"]["skill"]["decision"], self.OPTIONAL)
        self.assertEqual([summary["cells"][c["id"]]["runs"] for c in cells], [1, 1])
        self.assertEqual(summary["decisions"]["jq"]["runs"], 2)
        held = summary["held_out"]
        self.assertEqual(held["tasks"], ["h"])
        self.assertEqual((held["with"]["tokens_mean"], held["without"]["tokens_mean"]), (10, 100))
        self.assertEqual([held["cells"][c["id"]]["runs"] for c in cells], [1, 1])
        self.assertEqual(summary["tasks"], {"a": {"skill-json": "1/1", "no-skill-json": "1/1"},
                                            "h": {"skill-json": "1/1", "no-skill-json": "1/1"}})
        self.assertEqual(
            summary["checklist"][4],
            "Held out (tasks the briefing was not written for, read by no decision: h): completion with/without "
            "1/1 (100.0%) / 1/1 (100.0%) ; tokens 10 / 100 (mean per completed run, 90.0% fewer) ; cost of a "
            "completed run $0.0100 / $0.1000 (90.0% less)",
        )
        # Without held-out tasks there is no such block or line.
        summary = agent_eval.summarize([r for r in runs if r["task"] == "a"], cells, tasks[:1], self.CONFIG)
        self.assertIsNone(summary["held_out"])
        self.assertEqual(len(summary["checklist"]), 4)

    def test_p3_agt_03_one_run_passing_jq_revisits_its_absence(self):
        runs = [run_record(True, "json", True, 100, pipe=True) for _ in range(4)]
        d = agent_eval.decide(runs, self.CONFIG)["jq"]
        self.assertEqual((d["decision"], d["pipe_runs"]), ("confirmed: 0 of 4 runs passed --jq", 4))
        runs.append(run_record(False, "json", True, 100, jq=True))
        self.assertEqual(agent_eval.decide(runs, self.CONFIG)["jq"]["decision"], "revisit: agents passed --jq in 1 of 5 runs")

    def test_p3_agt_03_the_checklist_lines_carry_the_numbers_and_the_model(self):
        lines = agent_eval.checklist_lines(agent_eval.decide(self.runs(5, 4, 1000, 2000), self.CONFIG))
        self.assertEqual(
            lines[0],
            "Decision gate **skill recommendation** (P3-AGT-03, model `claude-sonnet-5-5`): completion with/without "
            "5/6 (83.3%) / 4/6 (66.7%), higher with a margin of 3 runs ; tokens 1,000 / 2,000 (mean per completed run) ; "
            "decision: recommended (completion 1 run apart, within the margin of 3; 50.0% fewer tokens)",
        )
        self.assertTrue(lines[1].startswith(
            "Decision gate **non-TTY default `plain`** (D27; P3-AGT-03, model `claude-sonnet-5-5`): confirmed/revised: "))
        # When both arms complete 58 of 60 or more, completion cannot separate them.
        lines = agent_eval.checklist_lines(agent_eval.decide(self.runs(59, 58, 100, 100, n=60), self.CONFIG))
        self.assertTrue(lines[0].endswith("; both arms completed 58 of 60 or more: the eval measured tokens alone"), lines[0])
        self.assertNotIn("measured tokens alone", agent_eval.checklist_lines(
            agent_eval.decide(self.runs(59, 57, 100, 100, n=60), self.CONFIG))[0])


class Committed(unittest.TestCase):
    """The committed result of 2026-11-16, read by this harness: the figures
    its runs give, apart from those its own summary holds."""

    PATH = os.path.join(EVAL, "results", "2026-11-16.json")

    @classmethod
    def setUpClass(cls):
        with open(cls.PATH, encoding="utf-8") as f:
            cls.result = json.load(f)
        r = cls.result
        cls.summary = agent_eval.summarize(r["runs"], r["cells"], r["tasks"], r["config"])

    def test_p5_bench_08_the_committed_result_gives_its_spread_and_its_cost(self):
        spread = self.summary["decisions"]["skill"]["criterion"]["spread"]
        self.assertEqual((spread["reduction_mean"], spread["reduction_median"]), (0.2953, 0.216))
        self.assertEqual(spread["tokens_range"], [[55290, 240985], [49202, 392140]])
        loto = spread["leave_one_task_out"]
        self.assertEqual(min(loto.items(), key=lambda kv: kv[1]), ("largest-files", 0.2062))
        self.assertEqual(max(loto.items(), key=lambda kv: kv[1]), ("explain-dir", 0.3231))
        self.assertEqual(spread["cost_reduction"], 0.0511)
        self.assertEqual(
            self.summary["checklist"][3],
            "Skill recommendation, the spread (P3-AGT-03, model `claude-sonnet-5-5`): tokens of a completed run "
            "with/without the skill, mean 103,684 / 147,133 (29.5% fewer), median 104,766 / 133,621 (21.6% fewer), "
            "range 55,290 to 240,985 / 49,202 to 392,140; leaving one task out, 20.6% (without largest-files) to "
            "32.3% (without explain-dir); cost of a completed run $0.0707 / $0.0745 (5.1% less), $4.24 / $4.47 in all",
        )
        # The verdict is the one the file records.
        self.assertEqual(self.summary["checklist"][0], self.result["summary"]["checklist"][0])

    def test_p5_bench_10_the_committed_result_keeps_plain_at_12_6_percent(self):
        fm = self.summary["decisions"]["format"]
        self.assertEqual((fm["json_without_skill"]["runs"], fm["plain_without_skill"]["runs"]), (30, 30))
        self.assertEqual(fm["decision"], "confirmed: json did not beat plain "
                                         "(completion 0 runs apart, within the margin of 3; only 12.6% fewer tokens)")
        # Every run completed: the mean of the tasks' means is that of the runs.
        self.assertEqual(fm["criterion"]["spread"]["tokens_mean"],
                         [fm["json_without_skill"]["tokens_mean"], fm["plain_without_skill"]["tokens_mean"]])
        self.assertEqual(
            self.summary["checklist"][1],
            "Decision gate **non-TTY default `plain`** (D27; P3-AGT-03, model `claude-sonnet-5-5`): confirmed/revised: "
            "confirmed: json did not beat plain (completion 0 runs apart, within the margin of 3; only 12.6% fewer "
            "tokens); json 60/60 (100.0%), 121,027 tokens, 10 of 60 runs passed no format; plain 60/60 (100.0%), "
            "129,790 tokens, 19 of 60 runs passed no format; read from the runs without the skill: json 30/30 "
            "(100.0%), 137,272 tokens; plain 30/30 (100.0%), 156,994 tokens; leaving one task out, 7.8% more "
            "(without largest-files) to 18.2% fewer (without sql-own-files)",
        )
        # The file's own line read every run of the cells.
        self.assertIn("only 6.8% fewer tokens", self.result["summary"]["checklist"][1])

    def test_p5_bench_10_the_skill_decision_is_as_it_was(self):
        sk = self.summary["decisions"]["skill"]
        self.assertEqual(sk["decision"], "recommended")
        # The mean of the runs, and each task left out of it, as before D27
        # was read task by task.
        self.assertEqual(sk["criterion"], {
            "verdict": "better",
            "reason": "completion 0 runs apart, within the margin of 3; 29.5% fewer tokens",
            "spread": {
                "tokens_mean": [103683.7, 147132.8],
                "reduction_mean": 0.2953,
                "tokens_median": [104765.5, 133621.0],
                "reduction_median": 0.216,
                "tokens_range": [[55290, 240985], [49202, 392140]],
                "tasks_compared": 10,
                "leave_one_task_out": {
                    "largest-dir": 0.3059, "largest-files": 0.2062, "cache-savings": 0.3065, "stale-large": 0.2727,
                    "tar-gz-total": 0.3142, "explain-dir": 0.3231, "diff-growth": 0.3041, "same-name": 0.2821,
                    "cleanup-plan": 0.3138, "sql-own-files": 0.317,
                },
                "cost_mean_usd": [0.070651, 0.074459],
                "cost_reduction": 0.0511,
                "cost_usd": [4.2391, 4.4675],
            },
        })
        self.assertEqual(
            self.summary["checklist"][0],
            "Decision gate **skill recommendation** (P3-AGT-03, model `claude-sonnet-5-5`): completion with/without "
            "60/60 (100.0%) / 60/60 (100.0%), higher with a margin of 3 runs ; tokens 103,684 / 147,133 (mean per "
            "completed run) ; decision: recommended (completion 0 runs apart, within the margin of 3; 29.5% fewer "
            "tokens); both arms completed 58 of 60 or more: the eval measured tokens alone",
        )
        self.assertEqual(
            self.summary["checklist"][3],
            "Skill recommendation, the spread (P3-AGT-03, model `claude-sonnet-5-5`): tokens of a completed run "
            "with/without the skill, mean 103,684 / 147,133 (29.5% fewer), median 104,766 / 133,621 (21.6% fewer), "
            "range 55,290 to 240,985 / 49,202 to 392,140; leaving one task out, 20.6% (without largest-files) to "
            "32.3% (without explain-dir); cost of a completed run $0.0707 / $0.0745 (5.1% less), $4.24 / $4.47 in all",
        )
        # With failed runs too it is the mean of the runs, not task by task.
        r = self.result
        runs = [dict(x, completed=False, failure="wrong answer")
                if (x["task"], x["cell"]) == ("largest-files", "no-skill-plain") and x["repeat"] < 2 else x
                for x in r["runs"]]
        sk = agent_eval.decide(runs, r["config"])["skill"]
        self.assertEqual(sk["criterion"]["spread"]["tokens_mean"], [103683.7, 139322.7])
        self.assertEqual(sk["criterion"]["reason"], "completion 2 runs apart, within the margin of 3; 25.6% fewer tokens")

    def test_p5_bench_08_a_file_without_the_hashes_is_read_and_called_unidentified(self):
        self.assertNotIn("sha256", self.result["duscope"])
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(agent_eval.main(["summary", self.PATH], {"PATH": "/usr/bin:/bin"}), 0)
        text = out.getvalue()
        self.assertIn("duscope 0.2.0 at commit 0065d7a2cfd2: binary and skill unidentified "
                      "(the file records no SHA-256 of them)", text)
        # Its runs are read again by this harness, which says so.
        self.assertIn("leaving one task out, 20.6% (without largest-files)", text)
        self.assertIn("the decisions are this harness's reading of the runs; the file's own summary differs", text)


class Setup(unittest.TestCase):
    def test_p3_agt_03_a_run_sees_only_its_home_the_shim_and_named_variables(self):
        d = scratch()
        try:
            layout = agent_eval.Layout(d)
            config = agent_eval.load_config()
            caller = {"HOME": "/Users/someone", "PATH": "/opt/x/bin:/usr/bin", "ANTHROPIC_API_KEY": "sk-secret",
                      "AWS_SECRET_ACCESS_KEY": "no", "LANG": "en_US.UTF-8", "CLAUDECODE": "1", "DUSCOPE_INDEX_DIR": "/real"}
            cell = {"id": "skill-plain", "skill": True, "format": "plain"}
            env = agent_eval.agent_env(layout, cell, config, caller, ["/opt/x/bin"], with_auth=True)
            self.assertEqual(env["HOME"], layout.home)
            self.assertEqual(env["DUSCOPE_FORMAT"], "plain")
            self.assertEqual(env["PATH"].split(os.pathsep)[:2], [layout.bin, "/opt/x/bin"])
            self.assertEqual((env["ANTHROPIC_API_KEY"], env["LANG"]), ("sk-secret", "en_US.UTF-8"))
            for name in ("AWS_SECRET_ACCESS_KEY", "CLAUDECODE", "DUSCOPE_INDEX_DIR"):
                self.assertNotIn(name, env)
            self.assertNotIn("ANTHROPIC_API_KEY", agent_eval.agent_env(layout, cell, config, caller, [], with_auth=False))
            truth = agent_eval.truth_env(layout, env)
            self.assertEqual(truth["XDG_CACHE_HOME"], layout.truth)
            self.assertNotIn("ANTHROPIC_API_KEY", truth)
            self.assertNotIn("DUSCOPE_FORMAT", truth)
        finally:
            shutil.rmtree(d)

    def test_p3_agt_03_the_scratch_home_turns_off_skills_synced_from_the_account(self):
        d = scratch()
        self.addCleanup(shutil.rmtree, d)
        layout = agent_eval.Layout(d)
        path = agent_eval.write_claude_settings(layout)
        self.assertEqual(path, os.path.join(layout.home, ".claude", "settings.json"))
        with open(path, encoding="utf-8") as f:
            self.assertEqual(json.load(f), {"syncClaudeAiSkills": False})

    def test_p3_agt_03_claude_runs_in_print_mode_with_the_pinned_model(self):
        config = agent_eval.load_config()
        argv = agent_eval.claude_argv(["claude"], config, "the prompt")
        self.assertEqual(argv[:3], ["claude", "-p", "the prompt"])
        joined = " ".join(argv)
        for part in ("--output-format stream-json", "--verbose", "--model claude-sonnet-5-5", "--max-turns 30",
                     "--allowedTools Bash(duscope:*),", "--disallowedTools Write,", "--strict-mcp-config"):
            self.assertIn(part, joined)

    def test_p3_agt_03_a_real_run_needs_a_credential_and_the_pinned_claude(self):
        d = scratch()
        try:
            marker = os.path.join(d, "claude-ran")
            claude = os.path.join(d, "claude")
            with open(claude, "w") as f:
                f.write("#!/bin/sh\ntouch '%s'\necho '2.0.1 (Claude Code)'\n" % marker)
            os.chmod(claude, 0o755)
            binary = os.path.join(d, "duscope")
            shutil.copy(claude, binary)
            args = ["run", "--claude", claude, "--duscope", binary, "--results-dir", d]
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                status = agent_eval.main(args, {"PATH": "/usr/bin:/bin"})
            self.assertEqual(status, 2)
            self.assertIn("neither ANTHROPIC_API_KEY nor CLAUDE_CODE_OAUTH_TOKEN", err.getvalue())
            self.assertFalse(os.path.exists(marker))
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                status = agent_eval.main(args, {"PATH": "/usr/bin:/bin", "CLAUDE_CODE_OAUTH_TOKEN": "t"})
            self.assertEqual(status, 2)
            self.assertIn("is not the pinned 2.1.319", err.getvalue())
            self.assertEqual([n for n in os.listdir(d) if n.endswith(".json")], [])
        finally:
            shutil.rmtree(d)


@unittest.skipIf(duscope_binary() is None, "no duscope binary: cargo build -p duscope, or set DUSCOPE_TEST_EVAL_BIN")
class Fake(unittest.TestCase):
    """The harness end to end, with the stub agent and a small tree."""

    def run_eval(self, *extra, status=0, fake=None, d=None):
        """Runs the eval in `d` (a new scratch directory when None) and
        returns the result file and `d`; its stderr is left in self.err."""
        if d is None:
            d = scratch()
            self.addCleanup(shutil.rmtree, d)
        out = os.path.join(d, "result.json")
        args = ["run", "--duscope", duscope_binary(), "--out", out, "--runs", "1", "--jobs", "4",
                "--scale", "0.015625", "--transcripts", os.path.join(d, "transcripts"), "--work-dir", d] + list(extra)
        environ = {"PATH": "/usr/bin:/bin"}
        if fake:
            environ["DUSCOPE_TEST_EVAL_FAKE"] = fake
        err = io.StringIO()
        with contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()):
            got = agent_eval.main(args, environ)
        self.err = err.getvalue()
        self.assertEqual(got, status, self.err)
        with open(out, encoding="utf-8") as f:
            return json.load(f), d

    def test_p3_agt_03_the_fake_agent_answering_right_completes_every_task(self):
        result, d = self.run_eval("--fake", "right", "--cells", "skill-json,no-skill-plain")
        self.assertTrue(result["complete"])
        self.assertEqual(result["mode"], "fake-right")
        # The row's ten tasks and the two held out, in two cells.
        self.assertEqual(len(result["runs"]), 24)
        for r in result["runs"]:
            self.assertTrue(r["completed"], (r["task"], r["cell"], r["check"]))
            self.assertEqual(r["skill_invoked"], r["skill"])
            self.assertEqual(r["skill_installed"], r["skill"])
            self.assertEqual(r["duscope"]["verbs"], {"top": 1})
            self.assertEqual((r["failed_tool_calls"], r["recovered"], r["tree_changes"]), (0, None, []))
            self.assertGreater(r["tokens"]["total"], 0)
            self.assertNotIn(d, json.dumps(r["check"]) + json.dumps(r["expected"]) + json.dumps(r["bash_commands"]))
            self.assertTrue(os.path.isfile(os.path.join(REPO, os.path.expanduser(r["transcript"]))), r["transcript"])
        diff = next(r for r in result["runs"] if r["task"] == "diff-growth")
        self.assertEqual(diff["expected"]["path"], "{root}/Projects/ml-notebook/checkpoints/model-v2.ckpt")
        self.assertGreater(diff["expected"]["net_growth_bytes"], 0)
        caches = next(r for r in result["runs"] if r["task"] == "cache-savings")
        self.assertEqual(
            caches["expected"]["caches"],
            ["{root}/Projects/ml-notebook/.venv", "{root}/Projects/ml-notebook/src/model/__pycache__",
             "{root}/Projects/rust-cli/target", "{root}/Projects/web-app/node_modules"],
        )
        decisions = result["summary"]["decisions"]
        # Equal completion; the stub spends a turn loading the skill.
        self.assertEqual(decisions["skill"]["decision"], "optional: the skill stays optional and its description is rewritten")
        self.assertEqual(decisions["jq"]["flag_runs"], 0)
        self.assertEqual(set(result["prompts"]), {t["id"] for t in result["tasks"]})
        self.assertIn("{root}", result["prompts"]["largest-dir"])

    def test_p3_agt_03_each_run_s_home_holds_the_claude_code_settings(self):
        _, d = self.run_eval("--fake", "right", "--cells", "skill-json,no-skill-json", "--tasks", "largest-dir",
                             "--keep-work")
        homes = [os.path.join(d, w, "home") for w in sorted(os.listdir(d)) if w.startswith("duscope-eval-")]
        self.assertEqual(len(homes), 2)
        for home in homes:
            with open(os.path.join(home, ".claude", "settings.json"), encoding="utf-8") as f:
                self.assertEqual(json.load(f), agent_eval.CLAUDE_SETTINGS)

    def test_p3_agt_03_notices_in_the_stream_leave_a_run_as_it_was(self):
        result, _ = self.run_eval("--fake", "right", "--cells", "skill-json", "--tasks", "largest-dir,cache-savings", fake="notices")
        self.assertTrue(result["complete"])
        self.assertEqual([(r["task"], r["completed"], r["infrastructure"]) for r in result["runs"]],
                         [("largest-dir", True, None), ("cache-savings", True, None)])

    def test_p3_agt_03_a_stream_the_reader_cannot_read_is_an_outage_kept_for_resume(self):
        real = agent_eval.evaltranscript.summarize_stream

        def broken(parsed, model):
            if parsed["messages"]:
                raise AttributeError("'str' object has no attribute 'get'")
            return real(parsed, model)

        with mock.patch.object(agent_eval.evaltranscript, "summarize_stream", side_effect=broken):
            result, d = self.run_eval("--fake", "right", "--cells", "skill-json", "--tasks", "largest-dir", status=1)
        self.assertFalse(result["complete"])
        (r,) = result["runs"]
        self.assertEqual(r["failure"], "infrastructure")
        self.assertIn("the transcript could not be read: AttributeError", r["infrastructure"])
        self.assertTrue(os.path.isfile(os.path.join(REPO, os.path.expanduser(r["transcript"]))), r["transcript"])
        # --resume makes it again with a reader that works.
        result, _ = self.run_eval("--fake", "right", "--cells", "skill-json", "--tasks", "largest-dir",
                                  "--resume", os.path.join(d, "result.json"), d=d)
        self.assertTrue(result["complete"])
        self.assertTrue(result["runs"][0]["completed"])

    def test_p3_agt_03_the_fake_agent_answering_wrong_completes_none(self):
        result, _ = self.run_eval("--fake", "wrong", "--cells", "no-skill-json")
        # The row's ten tasks and the two held out; the decisions read the ten.
        self.assertEqual(len(result["runs"]), 12)
        for r in result["runs"]:
            self.assertFalse(r["completed"], r["task"])
            self.assertEqual(r["failure"], "wrong answer")
            self.assertTrue(r["check"]["reasons"])
            # A --jq duscope does not have, then a command that works.
            self.assertEqual((r["failed_tool_calls"], r["recovered"], r["duscope"]["jq_flag"]), (1, True, 1))
        self.assertEqual(result["summary"]["decisions"]["jq"]["decision"], "revisit: agents passed --jq in 10 of 10 runs")

    def test_p3_agt_03_a_resumed_run_keeps_its_runs_and_does_the_rest(self):
        result, d = self.run_eval("--fake", "right", "--cells", "skill-json", "--tasks", "largest-dir,sql-own-files")
        first = os.path.join(d, "result.json")
        resumed = os.path.join(d, "resumed.json")
        kept = dict(result, runs=result["runs"][:1], complete=False)
        with open(first, "w", encoding="utf-8") as f:
            json.dump(kept, f)
        args = ["run", "--duscope", duscope_binary(), "--fake", "right", "--cells", "skill-json", "--runs", "1",
                "--tasks", "largest-dir,sql-own-files", "--scale", "0.015625", "--no-transcripts",
                "--resume", first, "--out", resumed, "--work-dir", d]
        err = io.StringIO()
        with contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(agent_eval.main(args, {"PATH": "/usr/bin:/bin"}), 0, err.getvalue())
        with open(resumed, encoding="utf-8") as f:
            again = json.load(f)
        self.assertTrue(again["complete"])
        self.assertEqual(again["runs"][0], kept["runs"][0])
        self.assertEqual([r["task"] for r in again["runs"]], ["largest-dir", "sql-own-files"])
        self.assertEqual(err.getvalue().count("eval: ["), 1)

    def test_p3_agt_03_a_second_start_refuses_an_existing_result_file(self):
        common = ("--fake", "right", "--cells", "skill-json", "--tasks", "largest-dir")
        result, d = self.run_eval(*common)
        out = os.path.join(d, "result.json")
        with open(out, "rb") as f:
            before = f.read()
        self.run_eval(*common, status=2, d=d)
        self.assertIn("result.json exists: --resume", self.err)
        with open(out, "rb") as f:
            self.assertEqual(f.read(), before)
        # Nor does another file take the first one's transcripts.
        other = os.path.join(d, "other.json")
        self.run_eval(*common, "--out", other, status=2, d=d)
        self.assertIn("holds the transcripts of another run", self.err)
        self.assertFalse(os.path.exists(other))
        # --resume continues the file, and has nothing left to run.
        again, _ = self.run_eval(*common, "--resume", out, d=d)
        self.assertEqual((again["runs"], again["complete"]), (result["runs"], True))
        self.assertNotIn("eval: [", self.err)

    def test_p3_agt_03_resume_refuses_another_commit_or_duscope_version(self):
        common = ("--fake", "right", "--cells", "skill-json", "--tasks", "largest-dir,sql-own-files")
        result, d = self.run_eval(*common)
        for key, field, said in (("harness", "commit", "at another commit"), ("duscope", "version", "with another duscope")):
            old = json.loads(json.dumps(result))
            old["runs"] = old["runs"][:1]
            old[key][field] = "something else"
            path = os.path.join(d, "old-%s.json" % field)
            with open(path, "w", encoding="utf-8") as f:
                json.dump(old, f)
            self.run_eval(*common, "--resume", path, "--out", path, status=2, d=d)
            self.assertIn(said, self.err)
            self.assertNotIn("eval: [", self.err)

    def test_p5_bench_08_the_header_identifies_the_binary_copy_and_the_skill_it_wrote(self):
        result, d = self.run_eval("--fake", "right", "--cells", "skill-json", "--tasks", "largest-dir", "--keep-work")
        self.assertEqual(result["duscope"]["sha256"], agent_eval.sha256_file(duscope_binary()))
        # The skill the run found in its HOME is the one the header names.
        (work,) = [w for w in os.listdir(d) if w.startswith("duscope-eval-")]
        skill = os.path.join(d, work, "home", ".claude", "skills", "duscope")
        self.assertEqual(result["duscope"]["skill"], {
            "SKILL.md": agent_eval.sha256_file(os.path.join(skill, "SKILL.md")),
            "references/sql.md": agent_eval.sha256_file(os.path.join(skill, "references", "sql.md")),
        })
        text = agent_eval.format_summary(result)
        self.assertIn("binary sha256 %s; SKILL.md sha256 %s" % (result["duscope"]["sha256"], result["duscope"]["skill"]["SKILL.md"]), text)
        self.assertNotIn("this harness's reading", text)

    def test_p5_bench_08_resume_refuses_another_binary_or_skill(self):
        common = ("--fake", "right", "--cells", "skill-json", "--tasks", "largest-dir,sql-own-files")
        result, d = self.run_eval(*common)
        other = {"SKILL.md": "0" * 64, "references/sql.md": result["duscope"]["skill"]["references/sql.md"]}
        for name, change, said in (
            ("binary", {"sha256": "0" * 64}, "was run with another duscope binary (sha256 " + "0" * 64),
            ("skill", {"skill": other}, "was run with another skill (SKILL.md sha256 " + "0" * 64),
            ("unidentified", None, "does not identify the duscope binary and skill it measured"),
        ):
            old = json.loads(json.dumps(result))
            old["runs"] = old["runs"][:1]
            if change is None:
                del old["duscope"]["sha256"], old["duscope"]["skill"]
            else:
                old["duscope"].update(change)
            path = os.path.join(d, "old-%s.json" % name)
            with open(path, "w", encoding="utf-8") as f:
                json.dump(old, f)
            self.run_eval(*common, "--resume", path, "--out", path, status=2, d=d)
            self.assertIn(said, self.err)
            self.assertNotIn("eval: [", self.err)

    def test_p5_bench_08_the_fake_agent_answers_the_held_out_tasks_and_the_summary_keeps_them_apart(self):
        result, _ = self.run_eval("--fake", "right", "--cells", "skill-json,no-skill-json",
                                  "--tasks", "largest-dir,oldest-file,untouched-dir")
        self.assertTrue(result["complete"])
        self.assertEqual([r["task"] for r in result["runs"] if r["completed"]],
                         ["largest-dir"] * 2 + ["oldest-file"] * 2 + ["untouched-dir"] * 2)
        self.assertEqual([t["held_out"] for t in result["tasks"]], [False, True, True])
        self.assertEqual(result["tasks"][1]["row"], None)
        summary = result["summary"]
        self.assertEqual(summary["held_out"]["tasks"], ["oldest-file", "untouched-dir"])
        self.assertEqual((summary["decisions"]["skill"]["with"]["runs"], summary["held_out"]["with"]["runs"]), (1, 2))
        self.assertTrue(summary["checklist"][4].startswith(
            "Held out (tasks the briefing was not written for, read by no decision: oldest-file, untouched-dir): "
            "completion with/without 2/2 (100.0%) / 2/2 (100.0%)"), summary["checklist"][4])
        text = agent_eval.format_summary(result)
        self.assertIn("held out, read by no decision:", text)
        self.assertIn("oldest-file (held out)", text)

    def test_p5_bench_08b_a_resume_that_selects_fewer_tasks_keeps_the_held_out_runs_apart(self):
        common = ("--fake", "right", "--cells", "skill-json,no-skill-json")
        result, d = self.run_eval(*common, "--tasks", "largest-dir,oldest-file")
        first = os.path.join(d, "result.json")
        # The eval stopped before one run of the row's task; it is resumed
        # with a --tasks that leaves the held-out task out.
        left = [r for r in result["runs"] if (r["task"], r["cell"]) != ("largest-dir", "no-skill-json")]
        with open(first, "w", encoding="utf-8") as f:
            json.dump(dict(result, runs=left, complete=False), f)
        again, _ = self.run_eval(*common, "--tasks", "largest-dir", "--resume", first, d=d)
        self.assertEqual(self.err.count("eval: ["), 1)
        self.assertEqual(sorted((r["task"], r["cell"]) for r in again["runs"]),
                         sorted((r["task"], r["cell"]) for r in result["runs"]))
        # The file still describes the held-out task its runs are of, and the
        # decisions read the row's runs alone.
        self.assertEqual([(t["id"], t["held_out"]) for t in again["tasks"]], [("largest-dir", False), ("oldest-file", True)])
        self.assertEqual(set(again["prompts"]), {"largest-dir", "oldest-file"})
        for summary in (result["summary"], again["summary"]):
            self.assertEqual(summary["held_out"]["tasks"], ["oldest-file"])
            self.assertEqual((summary["held_out"]["with"]["runs"], summary["held_out"]["without"]["runs"]), (1, 1))
            skill = summary["decisions"]["skill"]
            self.assertEqual((skill["with"]["runs"], skill["without"]["runs"]), (1, 1))
            self.assertEqual(summary["decisions"]["format"]["json"]["runs"], 2)
            self.assertEqual(summary["decisions"]["jq"]["runs"], 2)
            self.assertEqual(len(summary["checklist"]), 5)
            self.assertTrue(summary["checklist"][4].startswith("Held out ("), summary["checklist"][4])
        # `summary FILE` reads the file the same way.
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(agent_eval.main(["summary", first], {"PATH": "/usr/bin:/bin"}), 0)
        self.assertIn("held out, read by no decision: oldest-file", out.getvalue())
        self.assertIn("- Held out (", out.getvalue())
        self.assertNotIn("this harness's reading", out.getvalue())

    def test_p5_bench_08b_resume_compares_every_file_of_the_skill(self):
        common = ("--fake", "right", "--cells", "skill-json", "--tasks", "largest-dir")
        result, d = self.run_eval(*common)
        skill = result["duscope"]["skill"]
        self.assertEqual(sorted(skill), ["SKILL.md", "references/sql.md"])
        # The same binary, so only the skill's files can tell the file apart.
        for name, recorded, said in (
            ("sql", dict(skill, **{"references/sql.md": "0" * 64}),
             "references/sql.md sha256 %s; this binary writes %s" % ("0" * 64, skill["references/sql.md"])),
            ("fewer", {"SKILL.md": skill["SKILL.md"]},
             "references/sql.md sha256 none; this binary writes %s" % skill["references/sql.md"]),
            ("more", dict(skill, **{"references/more.md": "0" * 64}),
             "references/more.md sha256 %s; this binary writes none" % ("0" * 64)),
        ):
            old = json.loads(json.dumps(result))
            old["duscope"]["skill"] = recorded
            path = os.path.join(d, "old-%s.json" % name)
            with open(path, "w", encoding="utf-8") as f:
                json.dump(old, f)
            self.run_eval(*common, "--resume", path, "--out", path, status=2, d=d)
            self.assertIn("was run with another skill (" + said, self.err)
            self.assertNotIn("eval: [", self.err)

    def test_p5_bench_08b_duscope_answers_each_held_out_task(self):
        d = scratch()
        self.addCleanup(shutil.rmtree, d)
        root = os.path.join(os.path.realpath(d), "alex")
        now = time.time()
        evaltree.build(root, now, 0.015625)
        ctx = evalchecks.Context(root, now, 0.015625)
        env = {"PATH": "/usr/bin:/bin", "HOME": os.path.join(d, "home"), "TMPDIR": d}
        for name in ("CACHE", "CONFIG", "DATA", "STATE"):
            env["XDG_%s_HOME" % name] = os.path.join(d, name.lower())
        os.makedirs(env["HOME"])

        def duscope(*args):
            return agent_eval.run_duscope(duscope_binary(), list(args), env, d)

        def query(sql):
            result = duscope("query", root, "--sql", sql)["result"]
            return [dict(zip(result["columns"], row)) for row in result["rows"]]

        def check(task_id, answer):
            task = next(t for t in agent_eval.load_tasks()[1] if t["id"] == task_id)
            self.assertTrue(task["held_out"], task_id)
            truth = evalchecks.TRUTHS[task["truth"]](ctx, task["params"])
            self.assertEqual(evalchecks.CHECKS[task["check"]](answer, truth, task["tolerance"], ctx), [], task_id)

        duscope("scan", root, "--save", "--treemap", "never")
        # The oldest file: top's files sorted by modification time, oldest first.
        (row,) = duscope("top", root, "--files", "--sort", "mtime", "-r", "--limit", "1")["entries"]
        check("oldest-file", {"path": row["path"], "bytes": row["allocated_bytes"]})
        # The directory left untouched longest: the newest file under each
        # directory, in SQL that joins dirs to files.
        sql = ("SELECT path(d.id) AS path, d.cum_allocated AS bytes FROM dirs d JOIN files f "
               "ON f.id BETWEEN d.id AND d.last_id WHERE d.id > :root_id AND d.id <= :root_last "
               "GROUP BY d.id ORDER BY max(f.mtime) LIMIT 1")
        (row,) = query(sql)
        check("untouched-dir", {"path": row["path"], "bytes": row["bytes"]})
        # A directory's max_mtime counts its own modification time, the
        # build's: it cannot tell the directories apart on this tree.
        (row,) = query("SELECT min(max_mtime) AS oldest FROM dirs")
        self.assertGreater(row["oldest"], (now - evaltree.DAY) * 1e9)

    def test_p3_agt_03_an_outage_is_recorded_apart_and_left_out_of_the_figures(self):
        result, _ = self.run_eval("--fake", "right", "--cells", "skill-json", "--jobs", "1",
                                  "--tasks", "largest-dir,largest-files,sql-own-files",
                                  status=1, fake="largest-dir:api-error,sql-own-files:crash")
        runs = {r["task"]: r for r in result["runs"]}
        self.assertEqual([runs[t]["failure"] for t in ("largest-dir", "largest-files", "sql-own-files")],
                         ["infrastructure", None, "infrastructure"])
        self.assertIn("rate_limit_error", runs["largest-dir"]["infrastructure"])
        self.assertIn("status 3", runs["sql-own-files"]["infrastructure"])
        self.assertIsNone(runs["largest-files"]["infrastructure"])
        cell = result["summary"]["cells"]["skill-json"]
        self.assertEqual((cell["runs"], cell["completed"], cell["infrastructure"]), (1, 1, 2))
        self.assertEqual(cell["tokens_mean"], runs["largest-files"]["tokens"]["total"])
        self.assertEqual(result["summary"]["tasks"]["largest-dir"]["skill-json"], "0/0")
        self.assertFalse(result["complete"])
        self.assertIn("2 runs failed for the infrastructure", self.err)

    def test_p3_agt_03_three_outages_in_a_row_stop_the_eval_and_resume_retries_them(self):
        tasks = "largest-dir,largest-files,tar-gz-total,same-name,sql-own-files"
        common = ("--fake", "right", "--cells", "skill-json", "--jobs", "1", "--tasks", tasks)
        result, d = self.run_eval(*common, status=1, fake="api-error")
        self.assertIn("stopped after 3 infrastructure failures in a row", self.err)
        # The third stops it; a fourth may end as it stops, and is kept.
        self.assertIn(len(result["runs"]), (3, 4))
        self.assertEqual({r["failure"] for r in result["runs"]}, {"infrastructure"})
        self.assertFalse(result["complete"])
        again, _ = self.run_eval(*common, "--resume", os.path.join(d, "result.json"), d=d)
        self.assertTrue(again["complete"])
        self.assertEqual([r["completed"] for r in again["runs"]], [True] * 5)
        self.assertEqual(self.err.count("eval: ["), 5)

    def test_p3_agt_03_another_model_or_an_unlisted_skill_fails_as_infrastructure(self):
        result, _ = self.run_eval("--fake", "right", "--cells", "no-skill-json,skill-json", "--jobs", "1",
                                  "--tasks", "largest-dir,sql-own-files", status=1,
                                  fake="largest-dir:model=claude-haiku-5-5,sql-own-files:no-skills")
        runs = {(r["task"], r["cell"]): r for r in result["runs"]}
        for cell in ("no-skill-json", "skill-json"):
            r = runs[("largest-dir", cell)]
            self.assertEqual(r["failure"], "infrastructure", cell)
            self.assertIn("claude-haiku-5-5", r["infrastructure"])
        r = runs[("sql-own-files", "skill-json")]
        self.assertEqual(r["failure"], "infrastructure")
        self.assertIn("lists no duscope skill", r["infrastructure"])
        self.assertTrue(runs[("sql-own-files", "no-skill-json")]["completed"])

    def test_p3_agt_03_a_field_the_stream_lacks_is_recorded_as_null(self):
        result, _ = self.run_eval("--fake", "right", "--cells", "no-skill-json", "--tasks", "largest-dir", fake="bare")
        r = result["runs"][0]
        self.assertTrue(r["completed"], r["check"])
        self.assertGreater(r["tokens"]["input_tokens"], 0)
        self.assertEqual((r["tokens"]["cache_read_input_tokens"], r["tokens"]["total"]), (None, None))
        self.assertEqual((r["cost_usd"], r["permission_denials"]), (None, None))
        self.assertIsNone(result["summary"]["cells"]["no-skill-json"]["tokens_mean"])


def gone(pid, wait=10.0):
    """Whether process `pid` has ended (waiting up to `wait` seconds)."""
    deadline = time.time() + wait
    while True:
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return True
        except PermissionError:
            return False
        if time.time() > deadline:
            return False
        time.sleep(0.05)


@unittest.skipIf(duscope_binary() is None, "no duscope binary: cargo build -p duscope, or set DUSCOPE_TEST_EVAL_BIN")
class Stop(unittest.TestCase):
    """The harness as a person runs it, stopped from the terminal."""

    def test_p3_agt_03_ctrl_c_ends_the_running_agents_and_cancels_the_queue(self):
        d = scratch()
        self.addCleanup(shutil.rmtree, d, True)
        work = os.path.join(d, "work")
        os.makedirs(work)
        out = os.path.join(d, "result.json")
        argv = [sys.executable, "-B", "-E", "-s", os.path.join(EVAL, "agent_eval.py"), "run",
                "--duscope", duscope_binary(), "--fake", "right", "--cells", "skill-json",
                "--tasks", "largest-dir,largest-files,tar-gz-total,sql-own-files", "--runs", "1", "--jobs", "2",
                "--scale", "0.015625", "--no-transcripts", "--out", out, "--work-dir", work, "--keep-work"]
        env = {"PATH": "/usr/bin:/bin", "DUSCOPE_TEST_EVAL_FAKE": "hang"}
        # A shell's background job inherits Ctrl-C ignored; a terminal's does not.
        proc = subprocess.Popen(argv, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                preexec_fn=lambda: signal.signal(signal.SIGINT, signal.SIG_DFL))
        pids = []

        def kill_all():
            for pid in pids + [proc.pid]:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            proc.communicate()

        self.addCleanup(kill_all)
        # Both agents are running, each in a command it waits on.
        deadline = time.time() + 120
        while len(pids) < 4:
            self.assertLess(time.time(), deadline, "the two agents never started")
            self.assertIsNone(proc.poll(), "the eval ended before the agents started")
            time.sleep(0.1)
            pids = []
            for run in os.listdir(work):
                path = os.path.join(work, run, "out", "fake.pids")
                if os.path.exists(path):
                    with open(path) as f:
                        pids += [int(p) for p in f.read().split()]
        proc.send_signal(signal.SIGINT)
        try:
            _, err = proc.communicate(timeout=60)
        except subprocess.TimeoutExpired:
            self.fail("the eval went on after Ctrl-C")
        err = err.decode()
        self.assertEqual(proc.returncode, 130, err)
        for pid in pids:
            self.assertTrue(gone(pid), "process %d outlived the eval" % pid)
        # The queue was cancelled: the two other tasks never started.
        self.assertEqual(len([n for n in os.listdir(work) if n.startswith("duscope-eval-")]), 2)
        with open(out, encoding="utf-8") as f:
            result = json.load(f)
        self.assertEqual((result["runs"], result["complete"]), ([], False))
        self.assertIn("2 runs cut short", err)
        self.assertIn("--resume " + out, err)


if __name__ == "__main__":
    unittest.main()
