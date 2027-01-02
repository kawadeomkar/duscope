"""Unit tests of bench/compare.py; duscope/tests/nightly_bench.rs runs them as
`p0_bench_02_compare_unit_tests` (and `p0_bench_01_python_unit_tests` finds them
with the other test_*.py files):

    python3 -B -m unittest discover -s bench -p 'test_compare.py'
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import tempfile
import unittest
from typing import Dict, List, Optional
from unittest import mock

import compare

DIGEST = "a1ddf1f022c8aca72a18b689a9952357"


def result(
    p50: Dict[str, float],
    started_at: str = "2026-10-25T10:00:00Z",
    platform: str = "macos",
    arch: str = "arm64",
    digest: str = DIGEST,
    tool: str = "du",
    subject: str = "du",
    tree: str = "T1",
    cpu: Optional[str] = "Apple M5 Pro",
    cpus: int = 18,
    ratios: Optional[Dict[str, float]] = None,
    competitor_p50: Optional[Dict[str, float]] = None,
) -> dict:
    """A result file with `tool`'s p50 on `tree` in each mode of `p50`, and for
    each `mode/competitor` in `ratios` the competitor's entry with that
    `subject_ratio_p50` and its p50 from `competitor_p50` (1 s by default),
    trimmed to the fields compare.py reads."""
    pairs = [
        {"tree": tree, "mode": key.split("/")[0], "tool": key.split("/")[1], "paired_with": tool,
         "p50_s": (competitor_p50 or {}).get(key, 1.0), "subject_ratio_p50": value}
        for key, value in (ratios or {}).items()
    ]
    return {
        "schema_version": 1,
        "started_at": started_at,
        "platform": platform,
        "subject": subject,
        "host": {"arch": arch, "cpu": cpu, "logical_cpus": cpus},
        "trees": [{"name": tree, "digest": digest}],
        "results": [{"tree": tree, "mode": mode, "tool": tool, "p50_s": value} for mode, value in p50.items()]
        + pairs,
    }


class Compare(unittest.TestCase):
    def setUp(self) -> None:
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.count = 0

    def write(self, data: dict, name: Optional[str] = None) -> str:
        self.count += 1
        path = os.path.join(self.dir.name, name or f"r{self.count:02d}.json")
        with open(path, "w", encoding="utf-8") as f:
            json.dump(data, f)
        return path

    def baselines(self, values: List[float], **kwargs) -> List[str]:
        """One baseline per value, a day apart, oldest first."""
        return [
            self.write(result({"warm": v}, started_at=f"2026-10-{10 + i:02d}T10:00:00Z", **kwargs))
            for i, v in enumerate(values)
        ]

    def run_compare(self, args: List[str], github: bool = False) -> "tuple[int, str]":
        out = io.StringIO()
        env = {"GITHUB_ACTIONS": "true"} if github else {}
        with mock.patch.dict(os.environ, env, clear=False), contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            if not github:
                os.environ.pop("GITHUB_ACTIONS", None)
            code = compare.main(args)
        return code, out.getvalue()

    def test_p0_bench_02_a_regression_beyond_the_tolerance_fails(self):
        base = self.baselines([1.0, 1.0, 1.0, 1.0, 1.0])
        for p50, want in [(1.10, 0), (1.15, 0), (1.16, 1), (2.0, 1), (0.5, 0)]:
            current = self.write(result({"warm": p50}, started_at="2026-10-25T10:00:00Z"))
            code, out = self.run_compare([current, *base])
            self.assertEqual(code, want, f"p50 {p50}: {out}")
            self.assertIn("over 5 results", out)
            self.assertIn("regression" if want else "ok", out)

    def test_p0_bench_02_the_baseline_is_the_median_of_the_last_five(self):
        # The two oldest are much faster and fall outside the last five; the
        # median of the last five ignores the one slow outlier among them.
        base = self.baselines([0.2, 0.2, 1.0, 1.0, 3.0, 1.0, 1.0])
        current = self.write(result({"warm": 1.1}, started_at="2026-10-25T10:00:00Z"))
        code, out = self.run_compare([current, *base])
        self.assertEqual(code, 0, out)
        self.assertIn("median of 1.000 s over 5 results", out)
        code, out = self.run_compare([current, *base, "--last", "7"])
        self.assertEqual(code, 0, out)
        self.assertIn("over 7 results", out)

    def test_p0_bench_02_only_the_same_machine_and_tree_count(self):
        others = (
            self.baselines([0.5] * 3, platform="linux")
            + self.baselines([0.5] * 3, arch="x86_64")
            + self.baselines([0.5] * 3, digest="ffffffffffffffffffffffffffffffff")
        )
        current = self.write(result({"warm": 1.0}, started_at="2026-10-25T10:00:00Z"))
        code, out = self.run_compare([current, *others])
        self.assertEqual(code, 0, out)
        self.assertIn("no baseline", out)
        same = self.baselines([0.5] * 2)
        code, out = self.run_compare([current, *others, *same])
        self.assertEqual(code, 1, out)
        self.assertIn("over 2 results", out)

    def test_p0_bench_02_absolute_baselines_need_the_same_cpu(self):
        others = self.baselines([0.5] * 3, cpu="Apple M4") + self.baselines([0.5] * 3, cpus=10)
        current = self.write(result({"warm": 1.0}, started_at="2026-10-25T10:00:00Z"))
        code, out = self.run_compare([current, *others])
        self.assertEqual(code, 0, out)
        self.assertIn("no baseline", out)

    def test_p0_bench_02_ratios_need_the_same_cpu_too(self):
        # Five earlier runs on another CPU of the kind, du at 0.5x diskus, as
        # on the shared runners' faster model: neither their times nor their
        # ratios count, so a slower model's 0.6x is no regression.
        other = self.baselines([0.5] * 5, cpu="Intel Xeon", cpus=4, ratios={"warm/diskus": 0.5})
        current = self.write(result({"warm": 1.0}, started_at="2026-10-25T10:00:00Z", ratios={"warm/diskus": 0.6}))
        code, out = self.run_compare([current, *other])
        self.assertEqual(code, 0, out)
        self.assertIn("T1 warm du: no baseline", out)
        self.assertIn("T1 warm du/diskus: no baseline (no earlier result on this machine and tree)", out)
        # On the same CPU, the ratio is held to that CPU's earlier ratios.
        same = self.baselines([1.0] * 5, ratios={"warm/diskus": 0.5})
        for ratio, want in [(0.55, 0), (0.6, 1)]:
            current = self.write(
                result({"warm": 1.0}, started_at="2026-10-25T10:00:00Z", ratios={"warm/diskus": ratio})
            )
            code, out = self.run_compare([current, *other, *same])
            self.assertEqual(code, want, out)
            self.assertIn(f"T1 warm du/diskus: ratio {ratio:.3f} against a median of 0.500 over 5 results", out)
        # Another platform's ratios do not count.
        linux = self.baselines([0.5] * 5, platform="linux", ratios={"warm/diskus": 0.5})
        current = self.write(result({"warm": 1.0}, started_at="2026-10-25T10:00:00Z", ratios={"warm/diskus": 1.3}))
        code, out = self.run_compare([current, *linux])
        self.assertEqual(code, 0, out)
        self.assertIn("T1 warm du/diskus: no baseline", out)

    def test_p0_bench_02_a_slower_machine_warns_and_the_ratio_decides(self):
        """A competitor that slowed as much in the same rounds excuses the
        tool's p50; the ratio is still checked."""
        def run(competitor_now: float, ratio_now: float) -> "tuple[int, str]":
            base = [
                self.write(result({"warm": 1.0}, started_at=f"2026-10-{10 + i:02d}T10:00:00Z",
                                  ratios={"warm/diskus": 0.66}, competitor_p50={"warm/diskus": 1.5}))
                for i in range(5)
            ]
            current = self.write(result({"warm": 1.3}, started_at="2026-10-20T10:00:00Z",
                                        ratios={"warm/diskus": ratio_now},
                                        competitor_p50={"warm/diskus": competitor_now}))
            return self.run_compare([current, *base], github=True)

        # diskus slowed by 40% too, and the ratio held: a warning, exit 0.
        status, out = run(2.1, 0.62)
        self.assertEqual(status, 0, out)
        self.assertIn("diskus slowed +40.0% in the same rounds", out)
        self.assertIn("::warning title=bench-regression::", out)
        self.assertNotIn("::error", out)
        # diskus held its time: the tool's p50 is a regression.
        status, out = run(1.5, 0.87)
        self.assertEqual(status, 1, out)
        self.assertIn("regression beyond 15%", out)
        # diskus slowed, but the tool slowed more: the ratio fails.
        status, out = run(2.1, 0.9)
        self.assertEqual(status, 1, out)
        self.assertIn("warm du/diskus: ratio 0.900", out)

    def test_p0_bench_02_each_mode_is_checked(self):
        base = [
            self.write(result({"warm": 1.0, "cold": 2.0}, started_at=f"2026-10-1{i}T10:00:00Z")) for i in range(5)
        ]
        current = self.write(result({"warm": 1.05, "cold": 2.6}, started_at="2026-10-25T10:00:00Z"))
        code, out = self.run_compare([current, *base])
        self.assertEqual(code, 1, out)
        self.assertRegex(out, r"T1 warm du: .* ok")
        self.assertRegex(out, r"T1 cold du: .* regression beyond 15%")
        code, out = self.run_compare([current, *base, "--tolerance", "0.5"])
        self.assertEqual(code, 0, out)

    def test_p0_bench_02_the_tool_defaults_to_the_subject(self):
        base = [
            self.write(result({"warm": 1.0}, tool="diskus", started_at=f"2026-10-1{i}T10:00:00Z")) for i in range(3)
        ]
        current = self.write(result({"warm": 9.0}, tool="diskus", started_at="2026-10-25T10:00:00Z"))
        # The subject (du) has no result on T1 in these files.
        code, out = self.run_compare([current, *base])
        self.assertEqual(code, 2, out)
        self.assertIn("no du result on T1", out)
        code, out = self.run_compare([current, *base, "--tool", "diskus"])
        self.assertEqual(code, 1, out)
        self.assertIn("T1 warm diskus", out)

    def test_p0_bench_02_a_directory_of_baselines_skips_the_current_file(self):
        self.baselines([1.0] * 5)
        current = self.write(result({"warm": 1.0}, started_at="2026-10-25T10:00:00Z"), name="2026-10-25-macos.json")
        code, out = self.run_compare([current, self.dir.name])
        self.assertEqual(code, 0, out)
        self.assertIn("over 5 results", out)

    def test_p0_bench_02_unusable_input_exits_2(self):
        bad = os.path.join(self.dir.name, "bad.json")
        with open(bad, "w", encoding="utf-8") as f:
            f.write("{not json")
        old = self.write({"schema_version": 99})
        code, out = self.run_compare([bad])
        self.assertEqual(code, 2, out)
        code, out = self.run_compare([old])
        self.assertEqual(code, 2, out)
        self.assertIn("schema_version", out)
        # An unreadable baseline is reported and left out, not fatal.
        current = self.write(result({"warm": 1.0}, started_at="2026-10-25T10:00:00Z"))
        base = self.baselines([1.0] * 2)
        code, out = self.run_compare([current, bad, *base])
        self.assertEqual(code, 0, out)
        self.assertIn("bad.json", out)
        self.assertIn("over 2 results", out)
        for args in ([current, "--tolerance", "-0.1"], [current, "--last", "0"]):
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as raised:
                compare.main(args)
            self.assertEqual(raised.exception.code, 2)

    def test_p0_bench_02_annotations_in_github_actions(self):
        base = self.baselines([1.0] * 5)
        current = self.write(result({"warm": 2.0}, started_at="2026-10-25T10:00:00Z"))
        code, out = self.run_compare([current, *base], github=True)
        self.assertEqual(code, 1, out)
        self.assertIn("::error title=bench-regression::T1 warm du", out)
        lone = self.write(result({"warm": 2.0}, platform="linux", started_at="2026-10-25T10:00:00Z"))
        code, out = self.run_compare([lone, *base], github=True)
        self.assertEqual(code, 0, out)
        self.assertIn("::notice title=bench-regression::T1 warm du: no baseline", out)


class Drift(unittest.TestCase):
    """P5-BENCH-09a: a slowdown in steps each within the tolerance of the
    rolling baseline is caught against the oldest results with the nightly's
    `--drift-tolerance 0.3` (and not without the option), only results of
    the current file's kind are baselines, and the nightly's publish job
    compares every tree with warnings."""

    DRIFT = ["--drift-tolerance", "0.3"]  # what nightly-bench.yml's publish step passes

    setUp = Compare.setUp
    write = Compare.write
    run_compare = Compare.run_compare

    def night(self, day: int, warm: float, **kwargs) -> dict:
        return result({"warm": warm}, started_at=f"2026-11-{day:02d}T10:00:00Z", **kwargs)

    def test_p5_bench_09_a_slow_creep_is_caught_against_the_oldest_results(self):
        # Five nights at 1.0, then three steps of 14%, five nights each; the
        # fourth step's first night is within 15% of the median of the five
        # before it, and 68.9% slower than the first five.
        values = [1.0] * 5 + [1.14 ** step for step in range(1, 4) for _ in range(5)]
        base = [self.write(self.night(1 + i, v)) for i, v in enumerate(values)]
        current = self.write(self.night(21, 1.14 ** 4))
        code, out = self.run_compare([current, *base, *self.DRIFT])
        self.assertEqual(code, 1, out)
        self.assertIn("over 5 results (+14.0%)", out)
        self.assertIn("against the oldest 5, a median of 1.000 s (+68.9%): drift beyond 30%", out)
        # Without --drift-tolerance there is no drift check, as bench-regression
        # in ci.yml calls it: the rolling check alone, which passes the creep.
        code, out = self.run_compare([current, *base])
        self.assertEqual(code, 0, out)
        self.assertIn("over 5 results (+14.0%): ok", out)
        self.assertNotIn("oldest", out)
        # Two steps of 14% are +30.0%, within the drift tolerance.
        code, out = self.run_compare([self.write(self.night(11, 1.14 ** 2)), *base[:10], *self.DRIFT])
        self.assertEqual(code, 0, out)
        self.assertIn("against the oldest 5, a median of 1.000 s (+30.0%): ok", out)
        # --drift-tolerance sets the bound; --window-days takes the days
        # before the current result alone, which moves the oldest results.
        code, out = self.run_compare([current, *base, "--drift-tolerance", "0.7"])
        self.assertEqual(code, 0, out)
        code, out = self.run_compare([current, *base, "--window-days", "5", *self.DRIFT])
        self.assertEqual(code, 0, out)
        self.assertIn("over 5 results (+14.0%): ok", out)
        self.assertNotIn("oldest", out)
        # A ratio drifts the same way.
        ratios = [0.5] * 5 + [0.5 * 1.14 ** step for step in range(1, 4) for _ in range(5)]
        base = [self.write(self.night(1 + i, 1.0, ratios={"warm/diskus": r})) for i, r in enumerate(ratios)]
        current = self.write(self.night(21, 1.0, ratios={"warm/diskus": 0.5 * 1.14 ** 4}))
        code, out = self.run_compare([current, *base, *self.DRIFT])
        self.assertEqual(code, 1, out)
        self.assertIn("T1 warm du/diskus: ratio 0.844 against a median of 0.741 over 5 results (+14.0%)", out)
        self.assertIn("against the oldest 5, a median of 0.500 (+68.9%): drift beyond 30%", out)
        self.assertIn("T1 warm du: p50 1.000 s against a median of 1.000 s over 5 results (+0.0%), "
                      "against the oldest 5, a median of 1.000 s (+0.0%): ok", out)

    def test_p5_bench_09_a_competitor_that_drifted_as_far_makes_the_drift_a_warning(self):
        # duscope and diskus both creep in the same four steps of 14%: the
        # machine slowed, not duscope, and the ratio, which holds, decides.
        steps = [1.0] * 5 + [1.14 ** step for step in range(1, 4) for _ in range(5)]
        base = [self.write(self.night(1 + i, v, ratios={"warm/diskus": 1.0}, competitor_p50={"warm/diskus": v}))
                for i, v in enumerate(steps)]
        now = 1.14 ** 4
        current = self.write(self.night(21, now, ratios={"warm/diskus": 1.0}, competitor_p50={"warm/diskus": now}))
        code, out = self.run_compare([current, *base, *self.DRIFT], github=True)
        self.assertEqual(code, 0, out)
        self.assertIn("(+68.9%): drift beyond 30% of the oldest 5, but diskus drifted +68.9% as well: "
                      "the machine was slower, and the ratio decides", out)
        self.assertIn("::warning title=bench-regression::T1 warm du: p50 1.689 s", out)
        self.assertIn("T1 warm du/diskus: ratio 1.000 against a median of 1.000 over 5 results (+0.0%), "
                      "against the oldest 5, a median of 1.000 (+0.0%): ok", out)
        self.assertNotIn("::error", out)
        # diskus steady: the same drift of duscope's is its own.
        base = [self.write(self.night(1 + i, v, ratios={"warm/diskus": v})) for i, v in enumerate(steps)]
        current = self.write(self.night(21, now, ratios={"warm/diskus": now}))
        code, out = self.run_compare([current, *base, *self.DRIFT], github=True)
        self.assertEqual(code, 1, out)
        self.assertIn("::error title=bench-regression::T1 warm du: p50 1.689 s", out)

    def test_p5_bench_09_only_results_of_the_same_kind_are_baselines(self):
        # A bench-results checkout holds the index, save and rescan files
        # beside the harness's; their rows name duscope on T1 warm too.
        base = [self.write(self.night(1 + i, 1.0)) for i in range(5)]
        for i in range(5):
            other = self.night(10 + i, 0.2)
            other["kind"] = "save"
            self.write(other)
        current = self.write(self.night(20, 1.0))
        code, out = self.run_compare([current, self.dir.name])
        self.assertEqual(code, 0, out)
        self.assertIn("median of 1.000 s over 5 results (+0.0%): ok", out)
        self.assertEqual(len(base), 5)

    def test_p5_bench_09_every_tree_with_warnings_for_the_nightly(self):
        trees_ = []
        for tree, now in (("T1", 1.0), ("T2", 2.0)):
            trees_.append((tree, [self.write(result({"warm": 1.0}, tree=tree, digest=f"d{tree}",
                                                   started_at=f"2026-11-0{1 + i}T10:00:00Z")) for i in range(5)]))
        current = result({"warm": 1.0}, tree="T1", digest="dT1", started_at="2026-11-09T10:00:00Z")
        current["trees"].append({"name": "T2", "digest": "dT2"})
        current["results"].append({"tree": "T2", "mode": "warm", "tool": "du", "p50_s": 2.0})
        path = self.write(current)
        code, out = self.run_compare([path, *trees_[0][1], *trees_[1][1], "--tree", "all", "--annotate", "warning"],
                                     github=True)
        self.assertEqual(code, 1, out)
        self.assertIn("T1 warm du: p50 1.000 s against a median of 1.000 s over 5 results (+0.0%): ok", out)
        self.assertIn("::warning title=bench-regression::T2 warm du: p50 2.000 s", out)
        self.assertNotIn("::error", out)


class Builds(unittest.TestCase):
    """P5-BENCH-09B: two builds of one version of a competitor differ in speed
    by several times, so a competitor is compared within one build alone."""

    OLD = "https://example.org/diskus/v0.9.0/diskus-v0.9.0-x86_64-unknown-linux-musl.tar.gz"
    NEW = "https://example.org/diskus/v0.9.0/diskus-v0.9.0-x86_64-unknown-linux-gnu.tar.gz"

    setUp = Compare.setUp
    write = Compare.write
    run_compare = Compare.run_compare

    def file(self, day: int, warm: float, tool: str, ratio: float, seconds: float, **entry) -> str:
        """duscope at `warm` s paired with `tool` at `seconds`, and the tool's
        entry in the file with `entry`'s fields."""
        data = result({"warm": warm}, started_at=f"2026-11-{day:02d}T10:00:00Z", tool="duscope", subject="duscope",
                      ratios={f"warm/{tool}": ratio}, competitor_p50={f"warm/{tool}": seconds})
        name = tool.split("-j")[0]
        data["tools"] = [{"name": "duscope", "version": f"duscope 0.{day}.0", "archive": None},
                         {"name": tool, "version": None if "-j" in tool else f"{name} 0.9.0", **entry}]
        return self.write(data)

    def five(self, *args, **entry) -> List[str]:
        return [self.file(day, *args, **entry) for day in range(1, 6)]

    def test_p5_bench_09b_a_ratio_has_no_baseline_in_another_build_of_the_competitor(self):
        # diskus at another thread count is a --command row: it names the
        # archive of the binary it ran, and is held to it as diskus is.
        for tool in ("diskus", "diskus-j10"):
            musl = self.five(0.4, tool, 0.6, 0.66, archive=self.OLD)
            code, out = self.run_compare([self.file(20, 0.4, tool, 2.6, 0.15, archive=self.NEW), *musl], github=True)
            self.assertEqual(code, 0, out)
            self.assertIn(f"T1 warm duscope/{tool}: no baseline (5 earlier results on this machine and tree, "
                          f"none with this build of {tool}); ratio 2.600", out)
            self.assertIn(f"::notice title=bench-regression::T1 warm duscope/{tool}: no baseline", out)
            # Within one build the same step is a regression, whatever lies beside it.
            gnu = [self.file(day, 0.4, tool, 2.0, 0.2, archive=self.NEW) for day in (6, 7)]
            code, out = self.run_compare([self.file(20, 0.4, tool, 2.6, 0.15, archive=self.NEW), *musl, *gnu])
            self.assertEqual(code, 1, out)
            self.assertIn(f"T1 warm duscope/{tool}: ratio 2.600 against a median of 2.000 over 2 results (+30.0%): regression", out)

    def test_p5_bench_09b_a_file_that_names_no_archive_holds_another_build(self):
        before = self.five(0.4, "diskus", 0.6, 0.66)
        code, out = self.run_compare([self.file(20, 0.4, "diskus", 2.6, 0.15, archive=self.NEW), *before])
        self.assertEqual(code, 0, out)
        self.assertIn("T1 warm duscope/diskus: no baseline (5 earlier results", out)
        # A new version is another build as well, with or without an archive.
        for data in ({"version": "fdu 0.6.0"}, {"version": "fdu 0.6.0", "archive": None}):
            before = self.five(0.4, "fdu", 0.6, 0.66)
            code, out = self.run_compare([self.file(20, 0.4, "fdu", 2.6, 0.15, **data), *before])
            self.assertEqual(code, 0, out)

    def test_p5_bench_09b_duscopes_own_time_is_compared_whatever_it_was_paired_with(self):
        before = self.five(0.4, "diskus", 0.6, 0.66, archive=self.OLD)
        code, out = self.run_compare([self.file(20, 0.48, "diskus", 3.2, 0.15, archive=self.NEW), *before])
        self.assertEqual(code, 1, out)
        self.assertIn("T1 warm duscope: p50 0.480 s against a median of 0.400 s over 5 results (+20.0%): regression", out)

    def test_p5_bench_09b_a_slower_build_of_a_competitor_excuses_nothing(self):
        # The competitor's time rose by 4.4 times because its build changed, not
        # because the machine was slower.
        drift = ["--drift-tolerance", "0.3"]
        before = [self.file(day, 0.4, "diskus", 2.6, 0.15, archive=self.NEW) for day in range(1, 8)]
        for archive, want in ((self.OLD, 1), (self.NEW, 0)):
            code, out = self.run_compare([self.file(20, 0.56, "diskus", 0.85, 0.66, archive=archive), *before, *drift])
            self.assertEqual(code, want, out)
            self.assertEqual("the machine was slower" in out, want == 0, out)
            # The same by the drift alone, of both against their oldest results.
            code, out = self.run_compare([self.file(20, 0.56, "diskus", 0.85, 0.66, archive=archive), *before, *drift, "--tolerance", "inf"])
            self.assertEqual(code, want, out)

    def test_p5_bench_09b_a_tool_without_an_archive_is_compared_as_before(self):
        # fdu is built from source: no file names an archive, old or new.
        for now in ({}, {"archive": None}):
            before = self.five(0.4, "fdu", 1.0, 0.4)
            code, out = self.run_compare([self.file(20, 0.4, "fdu", 1.3, 0.31, **now), *before])
            self.assertEqual(code, 1, out)
            self.assertIn("T1 warm duscope/fdu: ratio 1.300 against a median of 1.000 over 5 results (+30.0%): regression", out)


class EveryTree(unittest.TestCase):
    """P5-BENCH-09B: `--tree all` compares every tree it can. One that cannot
    be compared is named on stderr and sets the exit status; it hides no
    other tree's regression."""

    setUp = Compare.setUp
    write = Compare.write

    def run_compare(self, args: List[str], github: bool = False) -> "tuple[int, str, str]":
        out, err = io.StringIO(), io.StringIO()
        with mock.patch.dict(os.environ, {"GITHUB_ACTIONS": "true" if github else "false"}), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = compare.main(args)
        return code, out.getvalue(), err.getvalue()

    def nights(self, p50s: Dict[str, Optional[float]]) -> List[str]:
        """Five nights at 1 s on each tree of `p50s`, and, last, the current
        result: each tree at its p50, None for a tree without a row of the
        subject's."""
        def several(started_at: str, values: Dict[str, Optional[float]]) -> str:
            data = result({}, started_at=started_at)
            data["trees"] = [{"name": t, "digest": f"d{t}"} for t in values]
            data["results"] = [{"tree": t, "mode": "warm", "tool": "du", "p50_s": v} for t, v in values.items() if v is not None]
            return self.write(data)

        base = [several(f"2026-11-0{1 + i}T10:00:00Z", {t: 1.0 for t in p50s}) for i in range(5)]
        return [several("2026-11-09T10:00:00Z", p50s), *base]

    def test_p5_bench_09b_every_tree_is_compared_when_one_cannot_be(self):
        args = self.nights({"T1": 1.6, "T2": None, "T3": 1.0})
        code, out, err = self.run_compare([*args, "--tree", "all", "--annotate", "warning"], github=True)
        self.assertEqual(code, 2, out + err)
        slow = "T1 warm du: p50 1.600 s against a median of 1.000 s over 5 results (+60.0%): regression beyond 15%"
        self.assertIn(slow, out.splitlines())
        self.assertIn(f"::warning title=bench-regression::{slow}", out.splitlines())
        # The trees after it are compared too.
        self.assertIn("T3 warm du: p50 1.000 s against a median of 1.000 s over 5 results (+0.0%): ok", out.splitlines())
        self.assertEqual(err.splitlines(), [f"compare.py: {args[0]}: no du result on T2 to compare"])
        # A p50 that is no time is the same.
        with open(args[0], encoding="utf-8") as f:
            current = json.load(f)
        current["results"].append({"tree": "T2", "mode": "warm", "tool": "du", "p50_s": None})
        with open(args[0], "w", encoding="utf-8") as f:
            json.dump(current, f)
        code, out, err = self.run_compare([*args, "--tree", "all"])
        self.assertEqual(code, 2, out + err)
        self.assertIn(slow, out.splitlines())
        self.assertEqual(err.splitlines(), [f"compare.py: {args[0]}: the du p50 on T2 warm is not a positive time: None"])

    def test_p5_bench_09b_one_named_tree_answers_as_before(self):
        args = self.nights({"T1": 1.6, "T2": None, "T3": 1.0})
        self.assertEqual(self.run_compare([*args, "--tree", "T2"]),
                         (2, "", f"compare.py: {args[0]}: no du result on T2 to compare\n"))
        self.assertEqual(self.run_compare([*args, "--tree", "T1"])[0], 1)
        self.assertEqual(self.run_compare([*args, "--tree", "T3"])[0], 0)
        # And all of them, when each can be compared.
        self.assertEqual(self.run_compare([*self.nights({"T1": 1.0, "T3": 1.6}), "--tree", "all"])[0], 1)
        self.assertEqual(self.run_compare([*self.nights({"T1": 1.0, "T3": 1.0}), "--tree", "all"])[0], 0)


if __name__ == "__main__":
    unittest.main()
