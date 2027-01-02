"""The 1.0 acceptance run (P5-BENCH-01) and its judgement.

    bench/run.sh acceptance --duscope PATH [--platform linux|macos] [options]
    bench/run.sh judge [FILE...] [--dir bench/results/1.0] [--summary FILE]

`acceptance` runs, on this machine, what the 1.0 targets are judged on, and
writes one file, `<out-dir>/<platform>.json`:

- `run`: the harness (`bench/run.sh run`) with duscope as the subject, on
  T1-T3, warm and cold, against every pinned competitor (goal 1);
- `index`: the index measurements on T2 (`bench/run.sh index`), whose warm
  write per entry goal 2 holds;
- `rescan`: the incremental rescan's cost against a full one
  (bench/rescanbench.py), which macOS can measure and Linux cannot;
- `diskus`: the harness again, duscope paired with diskus at `-j` = the
  logical CPUs and twice them, in each mode a diskus target binds this
  platform in, so that the judge holds duscope to diskus at its best of those
  two and its default, three threads a CPU (P5-BENCH-04, DEV-213);
- `pick`: the candidates of each target that names more than one, timed
  alone in rounds of their own (diskus at its three counts; pdu and fdu),
  which choose the one the target is judged against. The choice is made on
  other rounds than the ratio it reads, since the largest of several noisy
  ratios is biased high.

`judge` reads the result files (by default `linux.json` and `macos.json` in
`bench/results/1.0/`), prints each goal-1 and goal-2 target with the number
and `met` or `MISSED`, and with `--summary` writes the summary the README links
to, generated from the same files. A target is met only on everything it
names: both of pdu and fdu, diskus at its default and its other two counts. A
file whose run failed somewhere (`failures`) or was not measured as the
targets name it (a scaled run, another filesystem, a Mac off Apple silicon)
meets none. With a directory of Linux nightlies (`nightlies/` beside the
files: a checkout of the `bench-results` branch or a copy of its files), Linux's
goal-1 targets are judged on the median of the quiet nightlies of the 14 days
before the acceptance run (plan/SPEC.md, Gate 5 -> 1.0), one run a date, with
the range, the nights over the limit and the run's own figure beside it. It
exits 0 when every target is met, 1 when one is missed or not measured, and 2
when a file cannot be read.

Standard library only; runs on Python 3.9 and later.
"""

from __future__ import annotations

import contextlib
import datetime
import json
import os
import platform as platform_module
import shlex
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field, replace
from typing import Dict, List, Optional, Sequence, Set, Tuple

import compare
import indexbench
import measure
import rescanbench
import sweep
import tools
import trees

BENCH = os.path.dirname(os.path.abspath(__file__))
OUT_DIR = os.path.join(BENCH, "results", "1.0")
PLATFORMS = ("linux", "macos")
TREES = ("T1", "T2", "T3")
# The test that holds goal 2's other half: the write starts after the output.
WRITE_AFTER_OUTPUT_TEST = "p2_idx_02_the_write_starts_after_the_output"


@dataclass(frozen=True)
class Target:
    """One goal-1 or goal-2 target: what it holds, on which platform and in
    which mode, the limit, and where the plan states it."""

    goal: int
    platform: str
    mode: str
    # The competitors duscope's time is held to; for more than one, the one
    # the pick part timed fastest, in rounds of its own, whose ratio need not
    # be the largest. Empty for the index write.
    against: Tuple[str, ...]
    limit: float
    what: str
    source: str
    trees: Tuple[str, ...] = TREES


_LINUX = "plan/PROPOSAL.md goal 1 and 1.0 acceptance target (1); Gate 1 → 2"
_MACOS = "plan/PROPOSAL.md goal 1 and 1.0 acceptance target (2); Gate 1 → 2, deferred to 1.0 by DEV-52"

# Goal 1: scan speed on the three seeded trees against the pinned competitors,
# p50 at duscope's default threads, the ratio the harness pairs (each
# competitor's `subject_ratio_p50`). Goal 2: the index write per entry, warm,
# on Linux, read from T2 as Gate 2 -> 3 reads it.
TARGETS: Tuple[Target, ...] = (
    Target(1, "linux", "warm", ("diskus",), 1.2, "Linux warm p50 ≤ 1.2× diskus", _LINUX),
    Target(1, "linux", "warm", ("pdu", "fdu"), 1.15, "Linux warm p50 ≤ 1.15× the faster of pdu and fdu", _LINUX),
    Target(1, "linux", "cold", ("diskus",), 1.15, "Linux cold p50 ≤ 1.15× diskus", _LINUX),
    Target(1, "macos", "warm", ("diskus",), 1.0, "macOS warm p50 ≤ 1.0× diskus", _MACOS),
    Target(1, "macos", "warm", ("dua",), 1.2, "macOS warm p50 ≤ 1.2× dua", _MACOS),
    Target(1, "macos", "warm", ("dumac",), 1.3, "macOS warm p50 ≤ 1.3× dumac", _MACOS),
    Target(1, "macos", "cold", ("dua",), 1.2, "macOS cold p50 ≤ 1.2× dua", _MACOS),
    Target(
        2, "linux", "warm", (), 2.75, "Linux warm index write ≤ 2.75 µs per entry",
        "plan/PROPOSAL.md goal 2 and 1.0 acceptance target (3); DEV-107; Gate 2 → 3", ("T2",),
    ),
)


# diskus, whose default is three threads a logical CPU, is far from its best
# on many cores (sharkdp/diskus#38): the acceptance run also measures it at
# these multiples of the logical CPUs, and a diskus target reads the fastest.
DISKUS = "diskus"
DISKUS_THREADS = (1, 2)
DISKUS_DEFAULT_PER_CPU = 3


def diskus_name(threads: int) -> str:
    """The harness's name for diskus at `-j threads`."""
    return f"{DISKUS}-j{threads}"


def _at(name: str) -> str:
    """How a line names a diskus candidate: `its default` or `-j 20`."""
    return "its default" if name == DISKUS else f"-j {name[len(DISKUS) + 2:]}"


# Gate 5 judges Linux's goal 1 on the nightlies (plan/SPEC.md, Gate 5 -> 1.0):
# the median of the quiet ones among those of the NIGHTLY_DAYS days before
# the acceptance run, fewer than MIN_QUIET judging nothing. A night is quiet
# when each competitor no Linux target names (du, dua, dust, gdu, ncdu) ran its
# warm scan of every tree within QUIET_WITHIN of its second-fastest night in
# the window (the second, so that one night faster than the rest moves no
# bound): a rule that reads neither duscope nor the tools the targets hold it
# to. In every 14-day window of bench-linux's nights from 2026-11-17 to 12-22,
# no night's slowest such scan fell between 13.2% and 20.9% over that bound.
# A date (UTC, of `started_at`) counts once, by the first run started on it that
# is of the acceptance run's machine and trees, holds every row the targets read
# (`nightly_rows`) and measured the same builds of the competitors they name
# (`compare.build`). That is settled before the quiet rule reads any run,
# and by which rows are there, never by how fast one is: a second run of a date
# would weigh as a second night, and a rerun could be chosen for its figures.
NIGHTLIES = "nightlies"
NIGHTLY_DAYS = 14
QUIET_WITHIN = 0.15
MIN_QUIET = 3


def ascii(text: str) -> str:
    """`text` for a terminal that may not take UTF-8."""
    for wide, narrow in (("≤", "<="), ("×", "x"), ("µ", "u"), ("→", "->")):
        text = text.replace(wide, narrow)
    return text


@dataclass(frozen=True)
class Verdict:
    target: Target
    tree: str
    value: Optional[float]
    status: str  # met | MISSED | not measured | VOID
    note: str = ""


# --- Reading the files --------------------------------------------------------------


class InputError(Exception):
    """A result file that cannot be judged."""


def load(path: str) -> dict:
    try:
        with open(path, encoding="utf-8") as f:
            doc = json.load(f)
    except (OSError, ValueError) as e:
        raise InputError(f"{path}: cannot read an acceptance file: {e}") from e
    if not isinstance(doc, dict) or doc.get("kind") != "acceptance" or doc.get("platform") not in PLATFORMS:
        raise InputError(f"{path}: not an acceptance file (`bench/run.sh acceptance` writes them)")
    return doc


def _ratio(run: dict, tree: str, mode: str, tool: str) -> Optional[float]:
    for r in run.get("results") or []:
        if (r.get("tree"), r.get("mode"), r.get("tool"), r.get("paired_with")) == (tree, mode, tool, run.get("subject")):
            value = r.get("subject_ratio_p50")
            return float(value) if isinstance(value, (int, float)) else None
    return None


def _why_not(run: dict, tool: str, tree: str, mode: str) -> str:
    """Why the run has no ratio of `tool` on `tree` in `mode`."""
    for entry in run.get("tools") or []:
        if entry.get("name") != tool:
            continue
        if entry.get("status") != "measured":
            return f"{tool} {entry.get('status')}: {entry.get('reason')}"
        return f"{tool} was not paired with duscope on {tree} {mode}"
    return f"{tool} was not among the run's competitors"


def _listed(items: Sequence[str]) -> str:
    """`a`, `a and b`, `a, b and c`."""
    return items[0] if len(items) == 1 else ", ".join(items[:-1]) + " and " + items[-1]


def diskus_ratios(doc: dict, tree: str, mode: str) -> Tuple[Dict[str, float], Optional[str]]:
    """duscope's ratio to diskus at each other thread count the file's
    `diskus` part measured on `tree` in `mode`, by its label (`diskus -j 20`),
    and why there is none when there is not."""
    part = doc.get("diskus")
    if not isinstance(part, dict) or not part.get("run"):
        reason = part.get("reason") if isinstance(part, dict) else None
        return {}, reason or "the file measured diskus at no other -j"
    found = {}
    threads = [int(n) for n in part.get("threads") or []]
    for n in threads:
        value = _ratio(part["run"], tree, mode, diskus_name(n))
        if value is not None:
            found[f"{DISKUS} -j {n}"] = value
    if found:
        return found, None
    return found, f"diskus at {_listed([f'-j {n}' for n in threads] or ['no other -j'])} was not paired with duscope on {tree} {mode}"


def candidates(target: Target, doc: dict) -> Tuple[str, ...]:
    """What a target chooses among: diskus at its default and its other
    counts, or the competitors it names."""
    if target.against != (DISKUS,):
        return target.against
    part = doc.get("pick") if isinstance(doc.get("pick"), dict) else doc.get("diskus")
    threads = (part or {}).get("threads") or []
    return (DISKUS, *(diskus_name(int(n)) for n in threads))


def _choose(target: Target, tree: str, doc: dict) -> Tuple[Optional[str], str]:
    """The competitor `target` holds duscope to on `tree`, and the line's
    note; None and why when nothing can be chosen. A target of one
    competitor needs no choice; the others take the candidate the pick part
    timed fastest, which needs every candidate timed there."""
    names = candidates(target, doc)
    if len(names) == 1 and target.against != (DISKUS,):
        return names[0], ""
    if target.against == (DISKUS,) and len(names) == 1:
        return None, "the file measured diskus at no other -j than its default, and the target takes it at its best"
    part = doc.get("pick")
    if not isinstance(part, dict) or not part.get("results"):
        why = part.get("reason") if isinstance(part, dict) else None
        return None, f"no pick part to choose {_listed(list(names))} by: {why or 'the file has none'}"
    timed: Dict[str, float] = {}
    for r in part["results"]:
        value = r.get("p50_s")
        if (r.get("tree"), r.get("mode")) == (tree, target.mode) and r.get("tool") in names \
                and isinstance(value, (int, float)) and value > 0:
            timed[r["tool"]] = float(value)
    missing = [n for n in names if n not in timed]
    if missing:
        shown = f"diskus at {_listed([_at(n) for n in missing])}" if target.against == (DISKUS,) else _listed(missing)
        return None, f"the pick part did not time {shown} on {tree} {target.mode}"
    chosen = min(names, key=lambda n: (timed[n], names.index(n)))
    if target.against == (DISKUS,):
        return chosen, f"diskus at {_at(chosen)}, the fastest of {_listed([_at(n) for n in names])}"
    return chosen, f"against {chosen}, the faster"


def _ratio_of(doc: dict, tree: str, mode: str, name: str) -> Tuple[Optional[float], str]:
    """duscope's ratio to `name` on `tree` in `mode`: from the harness part,
    or for diskus at another count from the diskus part; and why not."""
    run = doc.get("run") or {}
    if name.startswith(DISKUS + "-j"):
        others, why = diskus_ratios(doc, tree, mode)
        value = others.get(f"{DISKUS} {_at(name)}")
        return value, "" if value is not None else (why or f"diskus at {_at(name)} was not paired with duscope on {tree} {mode}")
    value = _ratio(run, tree, mode, name)
    return value, "" if value is not None else _why_not(run, name, tree, mode)


def judge_one(target: Target, tree: str, doc: Optional[dict], nightlies: Optional["Nightlies"] = None) -> Verdict:
    if doc is None:
        return Verdict(target, tree, None, "not measured", f"no {target.platform} result file")
    if not target.against:
        index = doc.get("index") or {}
        gate = next((g for g in index.get("gates") or [] if g.get("name") == "write_us_per_entry_warm_p50"), None)
        value = gate.get("value") if gate and index.get("gates_tree") == tree else None
        if not isinstance(value, (int, float)):
            return Verdict(target, tree, None, "not measured", "the index part did not measure T2's warm write")
        return Verdict(target, tree, float(value), "met" if value <= target.limit else "MISSED")
    run = doc.get("run")
    if not run:
        return Verdict(target, tree, None, "not measured", "the harness part did not run")
    if run.get("subject") != "duscope":
        return Verdict(target, tree, None, "not measured", f"the subject is {run.get('subject')}, not duscope")
    # Every competitor the target names, measured: a target over two is not
    # met against the one that was.
    missing = [_why_not(run, c, tree, target.mode) for c in target.against if _ratio(run, tree, target.mode, c) is None]
    if missing and target.against == (DISKUS,):
        missing = [f"diskus at its default: {why}" for why in missing]
    if missing:
        return Verdict(target, tree, None, "not measured", "; ".join(missing))
    chosen, note = _choose(target, tree, doc)
    if chosen is None:
        return Verdict(target, tree, None, "not measured", note)
    value, why = _ratio_of(doc, tree, target.mode, chosen)
    if value is None:
        return Verdict(target, tree, None, "not measured", "; ".join(n for n in (note, why) if n))
    if nightlies is not None and target.platform == "linux" and target.goal == 1:
        return _nightly(target, tree, chosen, note, value, nightlies)
    return Verdict(target, tree, value, "met" if value <= target.limit else "MISSED", note)


def _nightly(target: Target, tree: str, chosen: str, note: str, run_value: float, nightlies: "Nightlies") -> Verdict:
    """The target on the median of the quiet nightlies, against `chosen`, with
    the range, the nights over the limit and the run's own `run_value`."""
    beside = f"this run {run_value:.3f}" + (f"; {note}" if note else "")
    got = []
    for name, night in nightlies.quiet:
        value = _ratio(night, tree, target.mode, chosen)
        if value is not None:
            got.append((night_day(name, night), value))
    if len(got) < MIN_QUIET:
        return Verdict(target, tree, None, "not measured",
                       f"{len(got)} quiet nightlies with {chosen} on {tree} {target.mode}, fewer than {MIN_QUIET}; {beside}")
    values = [v for _, v in got]
    median = statistics.median(values)
    over = [day for day, v in got if v > target.limit]
    days = sorted(day for day, _ in got)
    text = (f"median of {len(got)} quiet nightlies {days[0]} to {days[-1]}, range {min(values):.3f}-{max(values):.3f}"
            + (f", over the limit on {_listed(over)}" if over else "") + f"; {beside}")
    return Verdict(target, tree, round(median, 9), "met" if median <= target.limit else "MISSED", text)


# The status of a figure from a file that is not the acceptance run (`void`):
# shown, neither met nor missed.
VOID = "not the acceptance run"


def verdicts(docs: Dict[str, Optional[dict]], nightlies: Optional["Nightlies"] = None) -> List[Verdict]:
    """Every target on every tree it names, from each platform's file (None
    when there is none), Linux's goal 1 on the nightlies when given; a figure
    from a void file is VOID."""
    found = []
    for t in TARGETS:
        voided = bool(void(docs.get(t.platform)))
        for tree in t.trees:
            v = judge_one(t, tree, docs.get(t.platform), nightlies)
            found.append(replace(v, status=VOID) if voided and v.status in ("met", "MISSED") else v)
    return found


def alone(docs: Dict[str, Optional[dict]], nightlies: Optional["Nightlies"]) -> Optional[str]:
    """What the judge says when Linux's goal 1 is judged on the run alone."""
    if docs.get("linux") is None or nightlies is not None or void(docs.get("linux")):
        return None
    return (f"goal 1 judged on this run alone: no {NIGHTLIES}/ beside the files, and Gate 5 judges it on "
            f"the median of the quiet Linux nightlies (bench/README.md, \"Judging it\")")


def void(doc: Optional[dict]) -> List[str]:
    """Why no target is met from this file: what its conditions say of the
    targets', and the parts its run failed to measure."""
    if doc is None:
        return []
    failures = [str(f) for f in doc.get("failures") or []]
    return conditions(doc) + ([f"its run failed: {'; '.join(failures)}"] if failures else [])


# --- The nightlies ------------------------------------------------------------------


@dataclass
class Nightlies:
    """The Linux nightlies Gate 5 reads beside an acceptance file."""

    directory: str
    commit: Optional[str]  # of the bench-results checkout, when it is one
    since: str  # the window's first day
    until: str  # the acceptance run's day
    nights: List[Tuple[str, dict]] = field(default_factory=list)  # the run that counts for each date of the window
    quiet: List[Tuple[str, dict]] = field(default_factory=list)
    rule_tools: Tuple[str, ...] = ()
    # The window's other harness results, each with why it does not count.
    left_out: List[Tuple[str, dict, str]] = field(default_factory=list)


def night_day(name: str, night: dict) -> str:
    return str(night.get("started_at") or name)[:10]


def _started(doc: dict) -> Optional[datetime.datetime]:
    try:
        return compare.started(doc)
    except compare.InputError:
        return None


def checkout_commit(directory: str) -> Optional[str]:
    """The commit `directory` has checked out when it is the top of a git
    work tree (a checkout of bench-results), else None."""
    try:
        top = subprocess.run(["git", "-C", directory, "rev-parse", "--show-toplevel"], capture_output=True, text=True)
        if top.returncode != 0 or os.path.realpath(top.stdout.strip()) != os.path.realpath(directory):
            return None
        head = subprocess.run(["git", "-C", directory, "rev-parse", "HEAD"], capture_output=True, text=True)
    except OSError:
        return None
    return head.stdout.strip() or None if head.returncode == 0 else None


def nightly_rows(doc: dict) -> List[Tuple[str, str, str]]:
    """The (tree, mode, competitor) ratios a nightly holds to count beside the
    acceptance file `doc`: each competitor Linux's goal-1 targets name, on
    each of their trees, and where the pick part chose diskus at another
    count, that one."""
    rows: Dict[Tuple[str, str, str], None] = {}
    for t in TARGETS:
        if t.platform != "linux" or t.goal != 1:
            continue
        for tree in t.trees:
            chosen, _ = _choose(t, tree, doc)
            for c in (*t.against, *([chosen] if chosen else [])):
                rows[(tree, t.mode, c)] = None
    return list(rows)


def linux_named() -> Set[str]:
    """The competitors the Linux targets hold duscope to."""
    return {c for t in TARGETS if t.platform == "linux" for c in t.against}


def _unlike(night: dict, run: dict) -> Optional[str]:
    """Why `night` was not measured as the acceptance file's harness part
    `run` was, None when it was: the machine, the trees and their scale."""
    if not run:
        return "the acceptance file has no harness part to compare it with"
    if compare.machine(night) != compare.machine(run):
        return f"another machine ({night['host'].get('cpu')}, {night['host'].get('logical_cpus')} CPUs)"
    if {t.get("name") for t in night["trees"]} != set(TREES) or any(
        float(t.get("scale", 1)) != 1.0 or compare.digest(night, t.get("name")) != compare.digest(run, t.get("name"))
        for t in night["trees"]
    ):
        return "other trees, or not at full scale"
    return None


def read_nightlies(doc: dict, directory: str) -> Nightlies:
    """The Linux nightlies in `directory` of the NIGHTLY_DAYS days before the
    acceptance file `doc` started, one run a date: the first started of its
    machine and its trees, at full scale, that holds every row the targets
    read, of the same builds of the competitors they name; the quiet ones
    among them by the fixed rule; and the runs left out, with why."""
    run = doc.get("run") or {}
    start = _started(doc) or _started(run)
    if start is None:
        raise InputError("the acceptance file has no started_at to count the nightlies' days from")
    since = start - datetime.timedelta(days=NIGHTLY_DAYS)
    found = Nightlies(directory, checkout_commit(directory), since.strftime("%Y-%m-%d"), start.strftime("%Y-%m-%d"))
    runs: List[Tuple[str, dict]] = []
    for path in compare.result_files([directory]):
        try:
            night = compare.load(path)
        except compare.InputError:
            continue  # not a result file of this schema
        when = _started(night)
        if night.get("kind") is not None or night.get("platform") != "linux" or night.get("subject") != "duscope" \
                or when is None or not since <= when < start:
            continue
        runs.append((os.path.basename(path), night))
    runs.sort(key=lambda n: (n[1]["started_at"], n[0]))
    rows = nightly_rows(doc)
    counted: Dict[str, str] = {}
    for name, night in runs:
        day = night_day(name, night)
        why = _unlike(night, run)
        missing = [f"{tool} on {tree} {mode}" for tree, mode, tool in rows if _ratio(night, tree, mode, tool) is None]
        if why is None and missing:
            why = f"no {missing[0]}" + (f" and {len(missing) - 1} more" if len(missing) > 1 else "")
        if why is None:
            other = [c for c in sorted(linux_named()) if compare.build(night, c) != compare.build(run, c)]
            why = f"another build of {_listed(other)} than the acceptance run's" if other else None
        if why is None and day in counted:
            why = f"{day} counts once, by its first whole run, {counted[day]}"
        if why is not None:
            found.left_out.append((name, night, why))
            continue
        counted[day] = name
        found.nights.append((name, night))
    found.quiet, found.rule_tools = quiet_nights(found.nights)
    return found


def quiet_nights(nights: List[Tuple[str, dict]]) -> Tuple[List[Tuple[str, dict]], Tuple[str, ...]]:
    """The quiet nights among `nights` by the fixed rule, and the tools it
    read them by: none a Linux target holds duscope to, so diskus at no
    count."""
    named = linux_named()
    rule_tools = None
    for _, night in nights:
        measured = {r.get("tool") for r in night["results"] if r.get("mode") == "warm" and r.get("paired_with")}
        rule_tools = measured if rule_tools is None else rule_tools & measured
    tools_ = tuple(sorted(t for t in (rule_tools or set()) - named - {"duscope"} if not t.startswith(DISKUS + "-j")))
    if not tools_:
        return [], ()
    times: Dict[Tuple[str, str], List[float]] = {}
    for _, night in nights:
        for tree in TREES:
            for tool in tools_:
                value = compare.p50(night, tree, "warm", tool)
                if isinstance(value, (int, float)) and value > 0:
                    times.setdefault((tree, tool), []).append(float(value))
    # Each tool's second-fastest night on each tree (its fastest when it has one).
    second = {k: sorted(v)[min(1, len(v) - 1)] for k, v in times.items()}
    quiet = []
    for name, night in nights:
        ok = True
        for (tree, tool), best in second.items():
            value = compare.p50(night, tree, "warm", tool)
            if not isinstance(value, (int, float)) or value > best * (1 + QUIET_WITHIN):
                ok = False
        if ok:
            quiet.append((name, night))
    return quiet, tools_


def nightly_lines(nightlies: Nightlies) -> List[str]:
    """What the judge says of the nightlies it read: where from, which, and
    the rule, and the files it left out, with why; the file names are what a
    gate line cites, with the commit."""
    where = f"bench-results at {nightlies.commit}" if nightlies.commit else \
        "not a git checkout: cite the bench-results commit the files came from"
    left = len(nightlies.left_out)
    lines = [
        f"linux nightlies: {nightlies.directory} ({where}): {len(nightlies.nights)} of this machine and these trees "
        f"from {nightlies.since} to the acceptance run's {nightlies.until}, one run a date"
        + (f", {left} file{'s' if left > 1 else ''} left out" if left else "")
        + f"; {len(nightlies.quiet)} quiet, with {_listed(list(nightlies.rule_tools) or ['no competitor'])} each "
        f"within {QUIET_WITHIN:.0%} of its second-fastest night on every tree, warm",
    ]

    def named(name: str, night: dict) -> str:
        run_id = (night.get("github_run") or {}).get("id")
        return name + (f" (run {run_id})" if run_id is not None else "")

    for name, night in nightlies.nights:
        quiet = any(name == q for q, _ in nightlies.quiet)
        lines.append(f"  {'quiet' if quiet else 'noisy'}: {named(name, night)}")
    lines += [f"  left out: {named(name, night)}: {why}" for name, night, why in nightlies.left_out]
    return lines


def conditions(doc: dict) -> List[str]:
    """What the file says of the conditions the targets name, where they differ:
    a smoke run, Linux off ext4, macOS off APFS or off Apple silicon."""
    notes = []
    run = doc.get("run") or {}
    scales = sorted({float(t.get("scale", 1)) for t in run.get("trees") or []})
    if any(s != 1 for s in scales):
        notes.append(f"a smoke run at scale {', '.join(f'{s:g}' for s in scales)}: not the acceptance run")
    want = "ext4" if doc["platform"] == "linux" else "apfs"
    for t in run.get("trees") or []:
        for key in ("filesystem", "cold_filesystem"):
            fs = t.get(key)
            if fs is not None and fs != want:
                notes.append(f"{t.get('name')}'s {'cold ' if key == 'cold_filesystem' else ''}copy is on {fs}, where the target names {want}")
    if doc["platform"] == "macos" and (doc.get("host") or {}).get("arch") != "arm64":
        notes.append(f"measured on {(doc.get('host') or {}).get('arch')}, where the target names Apple silicon")
    return notes


def header(name: str, doc: dict) -> str:
    host = doc.get("host") or {}
    commit = ((doc.get("harness") or {}).get("commit") or "unknown")[:12]
    return (
        f"{doc['platform']}: {name}, {doc.get('date')}, {host.get('cpu') or host.get('arch')}, "
        f"{host.get('logical_cpus')} CPUs, {host.get('os')}, {(doc.get('duscope') or {}).get('version')} at {commit}"
    )


def _shown(value: Optional[float]) -> str:
    return "-" if value is None else f"{value:.3f}"


def report(
    docs: Dict[str, Optional[dict]], names: Dict[str, str], platforms: Sequence[str] = PLATFORMS,
    nightlies: Optional[Nightlies] = None,
) -> Tuple[List[str], bool]:
    """The judge's lines for the targets of `platforms`, and whether each of
    them is met."""
    lines = []
    for plat in platforms:
        doc = docs.get(plat)
        if doc is None:
            lines.append(f"{plat}: no result file")
            continue
        lines.append(header(names[plat], doc))
        lines += [f"  note: {n}" for n in void(doc)]
        if plat == "linux" and nightlies is not None:
            lines += nightly_lines(nightlies)
        if plat == "linux" and alone(docs, nightlies):
            lines.append(f"  note: {alone(docs, nightlies)}")
    found = [v for v in verdicts(docs, nightlies) if v.target.platform in platforms]
    current = None
    for v in found:
        if v.target is not current:
            current = v.target
            lines.append(f"goal {v.target.goal}: {v.target.what} ({v.target.source})")
        lines.append(f"  {v.tree}: {_shown(v.value)} {v.status}" + (f" ({v.note})" if v.note else ""))
    lines.append(
        "goal 2: the write starts only after the treemap or JSON is out: held by the test "
        f"{WRITE_AFTER_OUTPUT_TEST} on every platform (DEV-108), not by these files"
    )
    share = _cold_share(docs.get("linux")) if "linux" in platforms else None
    if share is not None:
        lines.append(f"goal 2: the write's share of a cold T2 scan on Linux, recorded and no target (DEV-108): {share:.3f}")
    voided = {plat: void(docs.get(plat)) for plat in platforms}
    met = sum(v.status == "met" for v in found)
    missed = sum(v.status == "MISSED" for v in found)
    unmeasured = sum(v.status == "not measured" for v in found)
    off = sum(v.status == VOID for v in found)
    last = f"{met} of {len(found)} targets met, {missed} missed, {unmeasured} not measured" + (f", {off} {VOID}" if off else "")
    for plat, why in voided.items():
        if why:
            last += f"; {plat}: not the acceptance run, so none of its targets is met ({'; '.join(why)})"
    lines.append(last)
    return [ascii(line) for line in lines], met == len(found)


def _cold_share(doc: Optional[dict]) -> Optional[float]:
    if not doc:
        return None
    for t in (doc.get("index") or {}).get("trees") or []:
        if t.get("name") == "T2":
            share = (((t.get("write") or {}).get("cold") or {}).get("share_of_scan") or {}).get("p50")
            return float(share) if isinstance(share, (int, float)) else None
    return None


# --- The summary ----------------------------------------------------------------------


def _cell(v: Verdict) -> str:
    if v.value is None:
        return "not measured"
    unit = " µs" if not v.target.against else "×"
    return f"{v.value:.2f}{unit} {'met' if v.status == 'met' else VOID if v.status == VOID else '**missed**'}"


def _md(text: object) -> str:
    """`text` for a table cell or a list item."""
    return str(text).replace("|", "\\|")


def summary(docs: Dict[str, Optional[dict]], names: Dict[str, str], nightlies: Optional[Nightlies] = None) -> str:
    """The Markdown summary of the files, every figure from them."""
    found = verdicts(docs, nightlies)
    out = [
        "# The 1.0 acceptance run",
        "",
        "Generated by `bench/run.sh judge --summary` from the result files in this directory; do",
        "not edit it by hand. `bench/README.md` (\"The 1.0 acceptance run\") says how they are made.",
        "",
        "| Platform | File | Date | Machine | duscope |",
        "| --- | --- | --- | --- | --- |",
    ]
    for plat in PLATFORMS:
        doc = docs.get(plat)
        if doc is None:
            out.append(f"| {plat} | none | | | |")
            continue
        host = doc.get("host") or {}
        machine = f"{host.get('cpu') or host.get('arch')}, {host.get('logical_cpus')} CPUs, {host.get('os')}"
        commit = ((doc.get("harness") or {}).get("commit") or "unknown")[:12]
        version = (doc.get("duscope") or {}).get("version")
        out.append(f"| {plat} | `{names[plat]}` | {doc.get('date')} | {_md(machine)} | {version} at `{commit}` |")
    notes = [f"{plat}: {n}" for plat in PLATFORMS for n in void(docs.get(plat))]
    notes += [f"linux: {alone(docs, nightlies)}"] if alone(docs, nightlies) else []
    if notes:
        out += ["", *[f"- {n}" for n in notes]]
    if nightlies is not None and docs.get("linux") is not None:
        out += ["", *[f"- {_md(line.strip())}" for line in nightly_lines(nightlies)]]
    for goal, title in ((1, "Goal 1: scan speed"), (2, "Goal 2: the index write")):
        out += ["", f"## {title}", "", "| Target | " + " | ".join(TREES) + " | Source |", "| --- |" + " --- |" * (len(TREES) + 1)]
        notes = []
        for target in (t for t in TARGETS if t.goal == goal):
            mine = [v for v in found if v.target is target]
            cells = {v.tree: _cell(v) for v in mine}
            row = [_md(target.what), *[cells.get(tree, "") for tree in TREES], _md(target.source)]
            out.append("| " + " | ".join(row) + " |")
            # Each note once, with the trees it holds for; a missing file is
            # said once, in the table of files above.
            said: Dict[str, List[str]] = {}
            for v in mine:
                if v.note and docs.get(target.platform) is not None:
                    said.setdefault(v.note, []).append(v.tree)
            notes += [f"- {_md(target.what)}, {', '.join(trees_)}: {_md(note)}" for note, trees_ in said.items()]
        if notes:
            out += ["", *notes]
    out += [
        "",
        f"The write starts only after the treemap or JSON is out: `{WRITE_AFTER_OUTPUT_TEST}` holds it on",
        "every platform (DEV-108).",
    ]
    share = _cold_share(docs.get("linux"))
    if share is not None:
        out.append(f"Its share of a cold T2 scan on Linux, recorded and no target: {share:.2f}.")
    out += [
        "",
        "## The incremental rescan against a full one",
        "",
        "| Platform | Tree | Directories changed | Directories read again | Incremental p50 | Full p50 | Incremental / full |",
        "| --- | --- | --- | --- | --- | --- | --- |",
    ]
    reasons: Dict[Tuple[str, str], List[str]] = {}
    for plat in PLATFORMS:
        doc = docs.get(plat)
        part = (doc or {}).get("rescan") or {}
        for t in part.get("trees") or []:
            if t.get("status") == "measured":
                read = t.get("rescanned_dirs") or [0]
                span = f"{min(read)}" if min(read) == max(read) else f"{min(read)}–{max(read)}"
                out.append(
                    f"| {plat} | {t['name']} | {t.get('changed_dirs')} of {t.get('dir_count')} | {span} | "
                    f"{t['incremental_p50_s']:.3f} s | {t['full_p50_s']:.3f} s | {t['incremental_over_full_p50']:.2f} |"
                )
            else:
                out.append(f"| {plat} | {t.get('name')} | not measured | | | | |")
            if t.get("reason"):
                reasons.setdefault((plat, str(t["reason"])), []).append(str(t.get("name")))
    if reasons:
        out += ["", *[f"- {plat} {', '.join(names_)}: {_md(reason)}" for (plat, reason), names_ in reasons.items()]]
    met = sum(v.status == "met" for v in found)
    out += ["", f"{met} of {len(found)} targets met.", ""]
    return "\n".join(out)


def cmd_judge(args, harness) -> int:
    paths = args.files or [os.path.join(args.dir, f"{p}.json") for p in PLATFORMS if os.path.exists(os.path.join(args.dir, f"{p}.json"))]
    docs: Dict[str, Optional[dict]] = {p: None for p in PLATFORMS}
    names: Dict[str, str] = {}
    try:
        for path in paths:
            doc = load(path)
            if docs[doc["platform"]] is not None:
                raise harness.UsageError(f"two {doc['platform']} files: {names[doc['platform']]} and {path}")
            docs[doc["platform"]] = doc
            names[doc["platform"]] = os.path.basename(path)
        # The nightlies Gate 5 reads beside the files (bench/README.md, "Judging it").
        given = getattr(args, "nightlies", None)
        beside = os.path.dirname(os.path.abspath(paths[0])) if args.files else args.dir
        directory = given or os.path.join(beside, NIGHTLIES)
        nightlies = None
        if given and not os.path.isdir(given):
            raise InputError(f"{given}: no directory of nightlies")
        if docs["linux"] is not None and os.path.isdir(directory):
            nightlies = read_nightlies(docs["linux"], directory)
    except InputError as e:
        print(f"bench: {e}", file=sys.stderr)
        return 2
    lines, all_met = report(docs, names, PLATFORMS, nightlies)
    for line in lines:
        print(line)
    if args.summary:
        with open(args.summary + ".tmp", "w", encoding="utf-8") as f:
            f.write(summary(docs, names, nightlies))
        os.replace(args.summary + ".tmp", args.summary)
        harness.log(f"wrote {args.summary}")
    return 0 if all_met else 1


# --- The run -----------------------------------------------------------------------------


def _part(what: str, failures: List[str], harness, run_it) -> Optional[dict]:
    """Runs one measuring subcommand with its stdout (the file's path) on
    stderr, and reads the file it wrote; None, and a failure, when it could
    not."""
    try:
        with contextlib.redirect_stdout(sys.stderr):
            status, out = run_it()
        with open(out, encoding="utf-8") as f:
            doc = json.load(f)
    except (measure.MeasureError, tools.ToolError, trees.TreeError, OSError, ValueError) as e:
        failures.append(f"{what}: {e}")
        harness.log(f"{what}: not measured: {e}")
        return None
    if status != 0:
        failures.append(f"{what}: exited {status}; the file's `tools` and `failures` say what was not measured")
    return doc


def diskus_modes(plat: str, requested: Sequence[str], cold: bool) -> List[str]:
    """The modes of `requested` a diskus target binds `plat` in; cold only
    where diskus is paired cold (`cold`)."""
    binds = {t.mode for t in TARGETS if t.platform == plat and DISKUS in t.against}
    return [m for m in requested if m in binds and (m == "warm" or cold)]


def _diskus_part(args, harness, plat: str, key: str, duscope: str, overrides: Dict[str, str], common: List[str],
                 work: str, failures: List[str]) -> dict:
    """diskus at `-j` = the logical CPUs and twice them, each paired with
    duscope as the harness pairs a competitor, on the run's trees, in the
    modes a diskus target binds this platform in: the part's object, its
    `run` the harness's result file or None with the reason."""
    cores = os.cpu_count() or 1
    threads = [k * cores for k in DISKUS_THREADS]
    requested = ["warm", "cold"] if args.mode == "both" else [args.mode]
    cold = args.cold_competitors is None or DISKUS in harness._names(
        args.cold_competitors, tools.COMPETITORS + ("du",), "competitor", allow_none=True)
    modes = diskus_modes(plat, requested, cold)
    part: dict = {"threads": threads, "default_threads": DISKUS_DEFAULT_PER_CPU * cores, "modes": modes,
                  "version": None, "run": None, "reason": None}
    if not modes:
        part["reason"] = f"no diskus target binds {plat} in the modes this run measured"
        return part
    diskus = tools.resolve(tools.PINS[DISKUS], key, args.tools_dir, True, overrides.get(DISKUS), harness.log)
    part["version"] = diskus.version
    if diskus.status != "ready" or diskus.path is None:
        part["reason"] = f"diskus {diskus.status}: {diskus.reason}"
        return part
    out = os.path.join(work, "diskus.json")
    mode = modes[0] if len(modes) == 1 else "both"
    at = common.index("--mode") + 1
    argv = ["run", "--subject", "duscope", "--tool-path", f"duscope={duscope}", "--trees", args.trees,
            "--competitors", "none", "--runs", str(args.runs), "--out", out, *common[:at], mode, *common[at + 1:]]
    # The tree first: diskus takes its options after the path as well.
    for n in threads:
        argv += ["--command", f"{diskus_name(n)}={shlex.quote(diskus.path)} {{tree}} -j {n}"]
    run_args = harness.parser().parse_args(argv)
    harness.log("diskus at its other thread counts: " + " ".join(argv))
    part["run"] = _part("diskus", failures, harness, lambda: (harness.cmd_run(run_args), out))
    if part["run"] is None:
        part["reason"] = "the harness could not measure diskus at its other thread counts; see failures"
    return part


def pick_candidates(plat: str, mode: str, competitors: Sequence[str], cores: int) -> List[str]:
    """What the pick part times on `plat` in `mode`: the candidates of each
    target there that chooses among more than one, of the competitors the
    run measures."""
    out: List[str] = []
    for t in TARGETS:
        if t.platform != plat or t.mode != mode or not (t.against == (DISKUS,) or len(t.against) > 1):
            continue
        names = [DISKUS, *(diskus_name(k * cores) for k in DISKUS_THREADS)] if t.against == (DISKUS,) else list(t.against)
        out += [n for n in names if n not in out and (n.split("-j")[0] if n.startswith(DISKUS) else n) in competitors]
    return out


def _pick_part(args, harness, plat: str, key: str, overrides: Dict[str, str], competitors: Sequence[str],
               failures: List[str]) -> dict:
    """The candidates of each target that chooses among more than one, timed
    alone on each tree in rounds of their own (bench/sweep.py's), whose p50s
    choose the competitor the judge holds duscope to: so that the choice is
    made on other rounds than the ratio judged. The part's object."""
    cores = os.cpu_count() or 1
    requested = ["warm", "cold"] if args.mode == "both" else [args.mode]
    cold_competitors = competitors if args.cold_competitors is None else harness._names(
        args.cold_competitors, tools.COMPETITORS + ("du",), "competitor", allow_none=True)
    plan = {m: pick_candidates(plat, m, competitors if m == "warm" else cold_competitors, cores) for m in requested}
    modes = [m for m in requested if plan[m]]
    part: dict = {"threads": [k * cores for k in DISKUS_THREADS], "modes": modes, "runs": args.runs,
                  "tools": [], "results": [], "reason": None}
    if not modes:
        part["reason"] = f"no target on {plat} chooses among competitors this run measures"
        return part
    resolved: Dict[str, tools.Resolved] = {}
    for name in dict.fromkeys(n for m in modes for n in plan[m]):
        pinned = name.split("-j")[0] if name.startswith(DISKUS) else name
        if pinned not in resolved:
            resolved[pinned] = tools.resolve(tools.PINS[pinned], key, args.tools_dir, True, overrides.get(pinned), harness.log)
        found = resolved[pinned]
        part["tools"].append({"name": name, "status": found.status, "version": found.version, "reason": found.reason})
    ready = {e["name"] for e in part["tools"] if e["status"] == "ready"}

    def tool(name: str) -> tools.Resolved:
        if not name.startswith(DISKUS + "-j"):
            return resolved[name]
        path = resolved[DISKUS].path or DISKUS
        # The tree first: diskus takes its options after the path as well.
        return tools.ad_hoc(name, f"{shlex.quote(path)} {{tree}} -j {name[len(DISKUS) + 2:]}")

    tree_list = harness._trees(args)
    tree_dirs = {"warm": args.trees_dir, "cold": args.cold_trees_dir or args.trees_dir}
    raw_dir = tempfile.mkdtemp(prefix="duscope-pick-")
    try:
        for d in dict.fromkeys(tree_dirs[m] for m in modes):
            for t in tree_list:
                trees.build(t, d, args.jobs, log=harness.log)
        for t in tree_list:
            for mode in modes:
                chosen = [tool(n) for n in plan[mode] if n in ready]
                if not chosen:
                    continue
                path = trees.tree_root(t, tree_dirs[mode])
                for c in chosen:
                    measure.smoke(c, path)
                session = measure.Session(shlex.split(args.hyperfine), t.name, path, mode, args.runs, args.warmup,
                                          args.cold_cmd, raw_dir, harness.log)
                harness.log(f"the pick part, {t.name} {mode}: " + ", ".join(c.tool.name for c in chosen))
                runs = sweep.interleaved(session, chosen)
                part["results"] += [measure.row(t.name, mode, c.tool.name, c.command(), runs[c.tool.name]) for c in chosen]
    except (measure.MeasureError, tools.ToolError, trees.TreeError, OSError) as e:
        failures.append(f"pick: {e}")
        harness.log(f"pick: not measured: {e}")
        part["reason"] = f"the candidates could not be timed: {e}"
    finally:
        shutil.rmtree(raw_dir, ignore_errors=True)
    return part


def cmd_acceptance(args, harness) -> int:
    key = tools.platform_key()
    plat = key.split("-")[0]
    if args.platform and args.platform != plat:
        raise harness.UsageError(f"--platform {args.platform}, but this machine is {plat}: its file would be the wrong platform's")
    if args.runs < 1 or args.index_runs < 1 or args.changed_dirs < 1 or args.warmup < 0 or args.settle < 0:
        raise harness.UsageError(
            "--runs, --index-runs and --changed-dirs must be at least 1, --warmup and --settle at least 0"
        )
    overrides = harness._pairs(args.tool_path, "--tool-path")
    if "duscope" in overrides:
        raise harness.UsageError("--tool-path duscope=...: acceptance measures the --duscope it is given")
    unknown = [n for n in overrides if n not in tools.PINS]
    if unknown:
        raise harness.UsageError(f"--tool-path names unknown tools: {', '.join(unknown)}")
    tree_list = harness._trees(args)
    competitors = harness._names(args.competitors, tools.COMPETITORS + ("du",), "competitor", allow_none=True)
    if args.cold_competitors is not None:
        harness._names(args.cold_competitors, tools.COMPETITORS + ("du",), "competitor", allow_none=True)
    # What would stop a part hours in stops the run before it starts.
    measure.hyperfine_version(shlex.split(args.hyperfine))
    if args.mode != "warm":
        if not args.cold_cmd.strip():
            raise harness.UsageError("--cold-cmd is empty: a cold run needs the command that drops the caches before every run")
        measure.check_cold(args.cold_cmd)
    duscope = tools.resolve(tools.PINS["duscope"], key, args.tools_dir, False, args.duscope, harness.log)
    if duscope.status != "ready" or duscope.path is None:
        raise measure.MeasureError(f"duscope at {args.duscope} is unavailable: {duscope.reason}")
    scaled = any(float(t.scale) != 1.0 for t in tree_list)
    out = args.out or os.path.join(args.out_dir, f"{plat}" + (f"-x{float(args.scale):g}" if scaled else "") + ".json")

    common = ["--scale", str(args.scale), "--jobs", str(args.jobs), "--mode", args.mode, "--cold-cmd", args.cold_cmd,
              "--warmup", str(args.warmup), "--trees-dir", args.trees_dir, "--tools-dir", args.tools_dir,
              "--hyperfine", args.hyperfine]
    if args.cold_trees_dir:
        common += ["--cold-trees-dir", args.cold_trees_dir]
    started = time.gmtime()
    failures: List[str] = []
    work = tempfile.mkdtemp(prefix="duscope-acceptance-")
    try:
        run_out = os.path.join(work, "run.json")
        argv = ["run", "--subject", "duscope", "--tool-path", f"duscope={duscope.path}", "--trees", args.trees,
                "--competitors", args.competitors, "--runs", str(args.runs), "--out", run_out, *common]
        if args.cold_competitors is not None:
            argv += ["--cold-competitors", args.cold_competitors]
        for name, path in overrides.items():
            argv += ["--tool-path", f"{name}={path}"]
        run_args = harness.parser().parse_args(argv)
        harness.log("the harness: " + " ".join(argv))
        run_doc = _part("run", failures, harness, lambda: (harness.cmd_run(run_args), run_out))

        diskus_doc = None
        if DISKUS in competitors:
            diskus_doc = _diskus_part(args, harness, plat, key, duscope.path, overrides, common, work, failures)
        pick_doc = _pick_part(args, harness, plat, key, overrides, competitors, failures)

        index_doc = None
        if any(t.name == "T2" for t in tree_list):
            index_out = os.path.join(work, "index.json")
            d34 = ",".join(c for c in indexbench.COMPETITORS if c in competitors) or "none"
            argv = ["index", "--duscope", duscope.path, "--trees", "T2", "--competitors", d34,
                    "--runs", str(args.index_runs), "--out", index_out, *common]
            for name, path in overrides.items():
                if name in indexbench.COMPETITORS:
                    argv += ["--tool-path", f"{name}={path}"]
            index_args = harness.parser().parse_args(argv)
            harness.log("the index measurements: " + " ".join(argv))
            index_doc = _part("index", failures, harness, lambda: (indexbench.cmd_index(index_args, harness), index_out))
        else:
            harness.log("the index measurements read T2, which --trees leaves out: not measured")

        harness.log(f"the rescans, on the warm trees in {args.trees_dir}")
        rescan_doc, lost = rescanbench.measure_rescans(
            duscope.path, tree_list, args.trees_dir, args.runs, args.settle, args.changed_dirs, harness.log
        )
        failures += lost
    finally:
        shutil.rmtree(work, ignore_errors=True)
    finished = time.gmtime()
    doc = {
        "schema_version": harness.SCHEMA_VERSION,
        "kind": "acceptance",
        "date": time.strftime("%Y-%m-%d", started),
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", started),
        "finished_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", finished),
        "platform": plat,
        "host": harness.host(),
        "harness": {"commit": harness.git_commit(), "python": platform_module.python_version(), "scale": float(args.scale)},
        "duscope": {"path": duscope.path, "version": duscope.version},
        "run": run_doc,
        "index": index_doc,
        "rescan": rescan_doc,
        "diskus": diskus_doc,
        "pick": pick_doc,
        "failures": failures,
    }
    harness.write_result(doc, out)
    for line in report({plat: doc}, {plat: os.path.basename(out)}, (plat,))[0]:
        harness.log(line)
    for failure in failures:
        harness.log(f"not measured: {failure}")
    print(out)
    return 1 if failures else 0
