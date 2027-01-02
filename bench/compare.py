#!/usr/bin/env python3
"""Compare a benchmark result with the results before it: the regression check
that ci.yml's `bench-regression` job runs from phase 1 (plan/SPEC.md, "CI/CD").

    bench/compare.py CURRENT [BASELINE...] [--tree T1|all] [--tool NAME]
                     [--last 5] [--tolerance 0.15] [--drift-tolerance D]
                     [--window-days N] [--annotate error|warning]

CURRENT is a result file (bench/README.md, "Result file"). Each BASELINE is a
result file or a directory of them: a checkout of the `bench-results` branch,
or the job's downloaded artifacts. CURRENT itself is never its own baseline, so
a directory may hold it, and only results of CURRENT's `kind` are baselines (a
harness result has none; the index, main path, rescan and redraw files beside
it on `bench-results` have theirs). Two checks run in each mode CURRENT
measured the tool in, each against the median of the newest `--last` results
from the same machine (the same `platform`, `host.arch`, `host.cpu` and
`host.logical_cpus`) and tree (equal `trees[].digest`), by `started_at`, and
each regresses beyond `--tolerance`:

- the tool's p50, since an absolute time is only comparable on the hardware
  that measured it. A shared runner of one CPU model still runs faster on some
  days than on others: when a competitor paired with the tool in CURRENT slowed
  beyond the tolerance too, against its own p50 on the same machine, the
  machine was slower, and the tool's p50 beyond the tolerance is a warning, not
  a regression; the ratio check below still holds the tool to the competitor;
- for each competitor CURRENT paired with the tool, the pair's
  `subject_ratio_p50` (the tool's time over the competitor's). A ratio cancels
  a machine's speed only in part: duscope's parallel walk and a competitor
  scale differently with the CPU, and on the shared ubuntu-24.04 runners
  duscope/diskus on T1 ran at 0.51 on one CPU model and 0.60 to 0.67 on
  another, with four CPUs each. The tool defaults to
CURRENT's subject.

A competitor is compared within one build alone: its version and the archive it
was installed from (`build`). Two builds of one version can differ by more than
any regression, diskus 0.9.0's two for x86_64 Linux by more than four times. A
result that measured another build is no baseline of its ratio, nor of its own
p50, which tells a slower machine above.

A rolling median moves with the results: four steps of 14%, each within the
tolerance of the five before it, add up to 69%. So with `--drift-tolerance D`
and more than `--last` baselines, each check is also held to the median of the
oldest `--last` of them, and drifts when it is more than D above it; the p50's
drift is a warning, not a drift, when a paired competitor drifted as far
against its own oldest results. The oldest roll with the baselines, so a
creep slow enough that they never span more than D of it still adds up
unseen. Without the option
there is no drift check. `--window-days N` takes the baselines started in the
N days before CURRENT alone, which sets how old the oldest are. `--tree all`
checks every tree CURRENT measured; one that cannot be compared (no row of the
tool's there) is named on stderr, and the others are checked all the same.

One line per check goes to stdout; inside GitHub Actions (GITHUB_ACTIONS=true)
a regression or a drift is also an annotation, an error unless `--annotate
warning` (the nightly's, whose job does not fail on one), and a check with no
baseline a notice. A baseline file that cannot be read is reported on stderr
and left out.

Exit status: 0 when no mode regressed or drifted (including when there is no
baseline yet), 1 when one did, 2 when CURRENT cannot be compared, or with
`--tree all` one of its trees, whatever the others gave.

Standard library only; runs on Python 3.9 and later.
"""

from __future__ import annotations

import argparse
import datetime
import json
import os
import statistics
import sys
from typing import Dict, List, NamedTuple, Optional, Tuple

SCHEMA_VERSION = 1


class InputError(Exception):
    """A result file that cannot be compared."""


class Check(NamedTuple):
    mode: str
    competitor: Optional[str]  # None for the tool's own p50
    value: float  # the p50 in seconds, or the pair's ratio
    median: Optional[float]
    count: int
    # For the tool's p50: each paired competitor's own p50 change against
    # its baseline median on the same machine, where it has one.
    machine: Tuple[Tuple[str, float], ...] = ()
    # The median of the oldest `--last` baselines, when there are more than
    # `--last` of them, and how many it took.
    anchor: Optional[float] = None
    anchor_count: int = 0
    # For the tool's p50: each paired competitor's own p50 change against
    # its oldest baselines.
    machine_drift: Tuple[Tuple[str, float], ...] = ()
    tree: str = "T1"
    # For a ratio: the results that measured another build of the competitor.
    other_builds: int = 0

    @property
    def change(self) -> Optional[float]:
        return None if self.median is None else self.value / self.median - 1

    @property
    def drift(self) -> Optional[float]:
        return None if self.anchor is None else self.value / self.anchor - 1


def load(path: str) -> dict:
    try:
        with open(path, encoding="utf-8") as f:
            data = json.load(f)
    except (OSError, ValueError) as e:
        raise InputError(f"{path}: cannot read a result file: {e}") from e
    if not isinstance(data, dict) or data.get("schema_version") != SCHEMA_VERSION:
        raise InputError(f"{path}: not a result file with schema_version {SCHEMA_VERSION}")
    try:
        kind(data)
        data["trees"], data["results"], data["started_at"]
    except (KeyError, TypeError) as e:
        raise InputError(f"{path}: a result file without {e}") from e
    return data


def result_files(paths: List[str]) -> List[str]:
    files = []
    for path in paths:
        if os.path.isdir(path):
            files += sorted(os.path.join(path, n) for n in os.listdir(path) if n.endswith(".json"))
        else:
            files.append(path)
    return files


def kind(data: dict) -> Tuple[str, str]:
    """The machine's kind: the OS and the architecture."""
    return data["platform"], data["host"]["arch"]


def machine(data: dict) -> Tuple[str, str, Optional[str], Optional[int]]:
    """The machine results compare on: the kind, the CPU and its count."""
    return (*kind(data), data["host"].get("cpu"), data["host"].get("logical_cpus"))


def digest(data: dict, tree: str) -> Optional[str]:
    return next((t.get("digest") for t in data["trees"] if t.get("name") == tree), None)


def p50(data: dict, tree: str, mode: str, tool: str) -> Optional[float]:
    for r in data["results"]:
        if r.get("tree") == tree and r.get("mode") == mode and r.get("tool") == tool:
            return r.get("p50_s")
    return None


def ratios(data: dict, tree: str, mode: str, tool: str) -> Dict[str, float]:
    """Each competitor paired with `tool` on `tree` in `mode`, and the pair's ratio."""
    found = {}
    for r in data["results"]:
        ratio = r.get("subject_ratio_p50")
        if (r.get("tree"), r.get("mode"), r.get("paired_with")) == (tree, mode, tool) and isinstance(ratio, (int, float)):
            found[r.get("tool")] = ratio
    return found


def build(data: dict, tool: str) -> Tuple[Optional[str], Optional[str]]:
    """Which build of `tool` a result measured: its version, and the archive
    it was installed from. A file from before `archive` was recorded names
    none, so it holds another build than one that does; a tool that comes
    from no archive is known by its version alone."""
    entry = next((t for t in data.get("tools") or [] if t.get("name") == tool), {})
    return entry.get("version"), entry.get("archive")


def baseline(values: List[Tuple[str, float]], last: int) -> Tuple[Optional[float], int]:
    """The median of the newest `last` of (started_at, value), and how many it took."""
    newest = [v for _, v in sorted(values)[-last:]]
    return (statistics.median(newest) if newest else None), len(newest)


def anchor(values: List[Tuple[str, float]], last: int) -> Tuple[Optional[float], int]:
    """The median of the oldest `last` of (started_at, value) when there are
    more than `last`, so that it is not the rolling baseline itself, and how
    many it took."""
    if len(values) <= last:
        return None, 0
    oldest = [v for _, v in sorted(values)[:last]]
    return statistics.median(oldest), len(oldest)


def started(data: dict) -> datetime.datetime:
    try:
        return datetime.datetime.strptime(data["started_at"], "%Y-%m-%dT%H:%M:%SZ")
    except (TypeError, ValueError) as e:
        raise InputError(f"started_at is no RFC 3339 UTC time: {data.get('started_at')!r}") from e


def within_days(current: dict, baselines: List[dict], days: Optional[int]) -> List[dict]:
    """The baselines started in the `days` days before CURRENT (all of them
    when `days` is None)."""
    if days is None:
        return baselines
    now = started(current)
    since = now - datetime.timedelta(days=days)
    kept = []
    for b in baselines:
        try:
            if since <= started(b) < now:
                kept.append(b)
        except InputError:
            continue
    return kept


def compare(current: dict, baselines: List[dict], tree: str, tool: str, last: int) -> List[Check]:
    modes = sorted({r.get("mode") for r in current["results"] if r.get("tree") == tree and r.get("tool") == tool})
    if not modes:
        raise InputError(f"no {tool} result on {tree} to compare")
    same_kind = [b for b in baselines if b.get("kind") == current.get("kind")]
    same_tree = [b for b in same_kind if digest(b, tree) == digest(current, tree)]
    same_machine = [b for b in same_tree if machine(b) == machine(current)]
    checks = []
    for mode in modes:
        now = p50(current, tree, mode, tool)
        if not isinstance(now, (int, float)) or now <= 0:
            raise InputError(f"the {tool} p50 on {tree} {mode} is not a positive time: {now!r}")
        prior = [(b["started_at"], p50(b, tree, mode, tool)) for b in same_machine if p50(b, tree, mode, tool)]
        median, count = baseline(prior, last)
        oldest, oldest_count = anchor(prior, last)
        slowed, drifted = [], []
        for competitor in sorted(ratios(current, tree, mode, tool)):
            theirs = p50(current, tree, mode, competitor)
            before = [(b["started_at"], p50(b, tree, mode, competitor)) for b in same_machine
                      if p50(b, tree, mode, competitor) and build(b, competitor) == build(current, competitor)]
            their_median, _ = baseline(before, last)
            their_oldest, _ = anchor(before, last)
            if isinstance(theirs, (int, float)) and their_median:
                slowed.append((competitor, theirs / their_median - 1))
            if isinstance(theirs, (int, float)) and their_oldest:
                drifted.append((competitor, theirs / their_oldest - 1))
        checks.append(Check(mode, None, now, median, count, tuple(slowed), oldest, oldest_count, tuple(drifted), tree))
        for competitor, ratio in sorted(ratios(current, tree, mode, tool).items()):
            measured = [b for b in same_machine if competitor in ratios(b, tree, mode, tool)]
            prior = [(b["started_at"], ratios(b, tree, mode, tool)[competitor]) for b in measured
                     if build(b, competitor) == build(current, competitor)]
            checks.append(Check(mode, competitor, ratio, *baseline(prior, last), (), *anchor(prior, last), (), tree,
                                len(measured) - len(prior)))
    return checks


def in_github_actions() -> bool:
    return os.environ.get("GITHUB_ACTIONS") == "true"


def main(argv: List[str]) -> int:
    parser = argparse.ArgumentParser(
        prog="compare.py", description="Compare a benchmark result file with the results before it."
    )
    parser.add_argument("current", metavar="CURRENT", help="the result file to check")
    parser.add_argument("baselines", metavar="BASELINE", nargs="*", help="earlier result files, or directories of them")
    parser.add_argument("--tree", default="T1", help="the tree to compare on, or `all` for every tree CURRENT measured (default T1)")
    parser.add_argument("--tool", help="the tool to compare (default: CURRENT's subject)")
    parser.add_argument("--last", type=int, default=5, help="how many of the newest baselines to take (default 5)")
    parser.add_argument(
        "--tolerance", type=float, default=0.15, help="the slowdown allowed over the baseline median (default 0.15)"
    )
    parser.add_argument(
        "--drift-tolerance", type=float,
        help="the slowdown allowed over the median of the oldest --last baselines (default: no drift check)",
    )
    parser.add_argument("--window-days", type=int, help="take only the baselines started in the N days before CURRENT")
    parser.add_argument(
        "--annotate", choices=("error", "warning"), default="error",
        help="the annotation a regression or a drift is inside GitHub Actions (default error)",
    )
    args = parser.parse_args(argv)
    if args.last < 1:
        parser.error("--last must be at least 1")
    if args.tolerance < 0 or (args.drift_tolerance is not None and args.drift_tolerance < 0):
        parser.error("--tolerance and --drift-tolerance may not be negative")
    if args.window_days is not None and args.window_days < 1:
        parser.error("--window-days must be at least 1")

    try:
        current = load(args.current)
        tool = args.tool or current.get("subject")
        if not tool:
            raise InputError(f"{args.current}: no subject; pass --tool")
        baselines = []
        here = os.path.realpath(args.current)
        for path in result_files(args.baselines):
            if os.path.realpath(path) == here:
                continue
            try:
                baselines.append(load(path))
            except InputError as e:
                print(f"compare.py: left out {e}", file=sys.stderr)
        names = [t.get("name") for t in current["trees"]] if args.tree == "all" else [args.tree]
        checks: List[Check] = []
        uncompared = False
        try:
            baselines = within_days(current, baselines, args.window_days)
        except InputError as e:
            raise InputError(f"{args.current}: {e}") from e
        for name in names:
            try:
                checks += compare(current, baselines, name, tool, args.last)
            except InputError as e:
                if args.tree != "all":
                    raise InputError(f"{args.current}: {e}") from e
                # One tree without a figure hides no other tree's regression.
                print(f"compare.py: {args.current}: {e}", file=sys.stderr)
                uncompared = True
    except InputError as e:
        print(f"compare.py: {e}", file=sys.stderr)
        return 2

    regressed = False
    for c in checks:
        if c.competitor is None:
            what, now, unit, scope = f"{c.tree} {c.mode} {tool}", f"p50 {c.value:.3f} s", " s", "this machine"
        else:
            what, now, unit, scope = (
                f"{c.tree} {c.mode} {tool}/{c.competitor}", f"ratio {c.value:.3f}", "", "this machine"
            )
        if c.median is None:
            why = f"no earlier result on {scope} and tree"
            if c.other_builds:
                why = (f"{c.other_builds} earlier result{'s' if c.other_builds > 1 else ''} on {scope} and tree, "
                       f"none with this build of {c.competitor}")
            line = f"{what}: no baseline ({why}); {now}"
            print(line)
            if in_github_actions():
                print(f"::notice title=bench-regression::{line}")
            continue
        change = c.change or 0.0
        verdict = "ok"
        annotation = None
        if change > args.tolerance:
            slower = [(name, their) for name, their in c.machine if their > args.tolerance]
            if slower:
                verdict = f"beyond {args.tolerance:.0%}, but " + ", ".join(
                    f"{name} slowed {their:+.1%}" for name, their in slower
                ) + " in the same rounds: the machine was slower, and the ratio decides"
                annotation = "warning"
            else:
                verdict = f"regression beyond {args.tolerance:.0%}"
                annotation = args.annotate
                regressed = True
        elif args.drift_tolerance is not None and c.drift is not None and c.drift > args.drift_tolerance:
            slower = [(name, their) for name, their in c.machine_drift if their > args.drift_tolerance]
            if slower:
                verdict = f"drift beyond {args.drift_tolerance:.0%} of the oldest {c.anchor_count}, but " + ", ".join(
                    f"{name} drifted {their:+.1%}" for name, their in slower
                ) + " as well: the machine was slower, and the ratio decides"
                annotation = "warning"
            else:
                verdict = f"drift beyond {args.drift_tolerance:.0%} of the oldest {c.anchor_count} results"
                annotation = args.annotate
                regressed = True
        against = ""
        if args.drift_tolerance is not None and c.anchor is not None:
            against = f", against the oldest {c.anchor_count}, a median of {c.anchor:.3f}{unit} ({c.drift or 0.0:+.1%})"
        line = (
            f"{what}: {now} against a median of {c.median:.3f}{unit} over {c.count} results "
            f"({change:+.1%}){against}: {verdict}"
        )
        print(line)
        if annotation and in_github_actions():
            print(f"::{annotation} title=bench-regression::{line}")
    return 2 if uncompared else 1 if regressed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
