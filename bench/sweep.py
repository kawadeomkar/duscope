"""The thread sweep (P1-BENCH-01): duscope alone at each thread count, on each
tree and mode, and the fixed rules that turn the curves into a platform's
default thread count.

    bench/run.sh sweep --duscope target/release/duscope [--trees all]
                       [--mode both] [--threads 1,2,4,...] [--runs 5]

The result file (`bench/results/thread-sweep-<platform>-<arch>.json` unless
`--out` says otherwise) holds the usual header (host, harness, trees), one row
per tree, mode and thread count, and `default`: the rule's verdict. A run on
scaled trees (`--scale` below 1) is a smoke run: its file is named
`…-x<scale>.json` and its `default` is null. Files from
the bench runners are committed; the providers' `default_threads` cite them.

`--qos default` is one arm of the A/B over macOS's QoS class: the walk workers
keep the class they start with (DUSCOPE_TEST_QOS), which only a build with debug
assertions reads, so both arms are release builds with them on
(bench/README.md, "The thread sweep"). `duscope.debug_assertions` and
`harness.qos` say so in the file, and the arm sets no default.

The counts run in rounds: each round runs every count once, in one hyperfine
invocation, the order turned around every other round, so that a machine that
drifts over the sweep slows every count alike rather than the last ones.

The rules: P1-BENCH-01's, among the warm T1 rows the smallest thread count
whose p50 is within 5% of the best p50, rounded to the nearest of 4, 8, 16 and
32 (ties to the smaller), which Linux's file records (DEV-54 keeps its count at
twice the logical CPUs within the rule's bound). macOS's file records Gate 5's
(plan/SPEC.md, Gate 5 -> 1.0): its fixed count, 16, stays unless 16 is more
than 5% slower in wall time than the best count on warm T1 or on warm T2; then
the default is the smallest count within 5% of the best on both trees. The run
prints each count's margin over the best on both trees.

Standard library only; runs on Python 3.9 and later.
"""

from __future__ import annotations

import os
import shlex
import shutil
import tempfile
import time
from typing import Dict, List, Optional, Sequence, Tuple

import measure
import tools
import trees

# The thread counts swept by default: every count up to 8, then the steps
# between the rounding targets, up to 64.
THREADS = (1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 16, 20, 24, 32, 48, 64)
# A thread count within this share of the best p50 is as good as the best.
WITHIN = 0.05
# The counts a default is rounded to.
ROUNDED = (4, 8, 16, 32)
# The count macOS's provider runs (`default_threads` in
# crates/duscope-walk/src/platform/macos/mod.rs), which Gate 5's rule keeps
# unless the sweep has it too slow, and the warm trees the rule reads.
MACOS_DEFAULT = 16
GATE5_TREES = ("T1", "T2")
# What a binary built with debug assertions holds and a shipped one does not:
# the names of duscope's test variables. And the one `--qos` sets.
TEST_VARIABLES = b"DUSCOPE_TEST_"
QOS_VARIABLE = "DUSCOPE_TEST_QOS"


def _warm(rows: Sequence[Dict[str, object]], tree: str) -> Dict[int, float]:
    return {
        int(r["threads"]): float(r["p50_s"])  # type: ignore[arg-type]
        for r in rows
        if r["tree"] == tree and r["mode"] == "warm"
    }


def gate5_default(rows: Sequence[Dict[str, object]], current: int = MACOS_DEFAULT) -> Optional[int]:
    """Gate 5's default for macOS from these sweep rows: `current` when it is
    within 5% of the best p50 on warm T1 and on warm T2, else the smallest
    count within 5% of the best on both; None without both trees' warm rows,
    or when no count is within 5% on both."""
    curves = [_warm(rows, tree) for tree in GATE5_TREES]
    if not all(curves):
        return None
    best = [min(curve.values()) for curve in curves]

    def near(n: int) -> bool:
        return all(n in curve and curve[n] <= b * (1 + WITHIN) for curve, b in zip(curves, best))

    if near(current):
        return current
    return next((n for n in sorted(set(curves[0]) & set(curves[1])) if near(n)), None)


def margins(rows: Sequence[Dict[str, object]]) -> List[str]:
    """Each count's p50 over the best count's on the trees Gate 5 reads, a
    line a count (`16 threads: +5.8% on T1, +4.0% on T2`)."""
    curves = {tree: _warm(rows, tree) for tree in GATE5_TREES}
    best = {tree: min(curve.values()) for tree, curve in curves.items() if curve}
    counts = sorted({n for curve in curves.values() for n in curve})
    return [
        f"{n} threads: " + ", ".join(
            f"{curves[tree][n] / best[tree] - 1:+.1%} on {tree}" for tree in GATE5_TREES if n in curves[tree]
        )
        for n in counts
    ]


def interleaved(session: measure.Session, candidates: Sequence[tools.Resolved]) -> Dict[str, List[measure.Run]]:
    """Each candidate's runs over `session.runs` rounds, each round one
    hyperfine invocation running every candidate once, the order turned
    around every other round; the warm-up, on a warm tree, in the first."""
    got: Dict[str, List[measure.Run]] = {c.tool.name: [] for c in candidates}
    for r in range(session.runs):
        order = list(candidates) if r % 2 == 0 else list(candidates)[::-1]
        warmup = session.warmup if (r == 0 and session.mode == "warm") else 0
        # Session's own rounds pair two tools; a round of every candidate is
        # its one-invocation step with all of them.
        runs = session._invoke(order, f"round-r{r:02d}", warmup)
        for c in order:
            got[c.tool.name].append(runs[c.tool.name])
        session.log(
            f"{session.tree} {session.mode}, round {r + 1}/{session.runs}: "
            + ", ".join(f"{c.tool.name} {runs[c.tool.name].wall:.3f} s" for c in order)
        )
    return got


def default_threads(rows: Sequence[Dict[str, object]]) -> Optional[int]:
    """The rule's default for these sweep rows; None without warm T1 rows."""
    warm = sorted(
        (int(r["threads"]), float(r["p50_s"]))  # type: ignore[arg-type]
        for r in rows
        if r["tree"] == "T1" and r["mode"] == "warm"
    )
    if not warm:
        return None
    best = min(p50 for _, p50 in warm)
    smallest = next(n for n, p50 in warm if p50 <= best * (1 + WITHIN))
    return min(ROUNDED, key=lambda target: (abs(target - smallest), target))


def _holds(path: str, text: bytes) -> bool:
    with open(path, "rb") as f:
        return text in f.read()


def _threads(value: str) -> List[int]:
    counts = []
    for part in value.split(","):
        part = part.strip()
        if not part.isdigit() or int(part) < 1:
            raise ValueError(f"--threads takes a comma-separated list of counts of at least 1, not {value!r}")
        counts.append(int(part))
    return sorted(set(counts))


def cmd_sweep(args, harness) -> int:
    """`bench/run.sh sweep`: `harness` is the harness module, for its helpers."""
    if args.runs < 1 or args.warmup < 0:
        raise harness.UsageError("--runs must be at least 1 and --warmup at least 0")
    try:
        counts = _threads(args.threads)
    except ValueError as e:
        raise harness.UsageError(str(e)) from None
    key = tools.platform_key()
    plat, arch = key.split("-")
    modes = ["warm", "cold"] if args.mode == "both" else [args.mode]
    tree_list = harness._trees(args)
    scaled = any(float(t.scale) != 1.0 for t in tree_list)
    # Cold rows can read trees in a directory of their own, as in `run`
    # (bench/README.md, "Cold runs").
    tree_dirs = {"warm": args.trees_dir, "cold": args.cold_trees_dir or args.trees_dir}
    hyperfine = shlex.split(args.hyperfine)
    if "cold" in modes and not args.cold_cmd.strip():
        raise harness.UsageError("--cold-cmd is empty: a cold run needs the command that drops the caches before every run")
    if args.qos and plat != "macos":
        raise harness.UsageError("--qos is macOS's: no other system's walk workers ask for a QoS class")
    started = time.gmtime()
    hyperfine_version = measure.hyperfine_version(hyperfine)
    if "cold" in modes:
        measure.check_cold(args.cold_cmd)
    duscope = tools.resolve(tools.PINS["duscope"], key, args.tools_dir, False, args.duscope, harness.log)
    if duscope.status != "ready" or duscope.path is None:
        raise measure.MeasureError(f"duscope at {args.duscope} is unavailable: {duscope.reason}")
    if args.qos and not _holds(duscope.path, QOS_VARIABLE.encode()):
        raise harness.UsageError(
            f"--qos sets {QOS_VARIABLE}, which {args.duscope} does not read: build both arms with "
            "CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true cargo build --release --locked -p duscope"
        )
    # The trees in each directory a mode measures; the first mode's describe them
    # in the result file.
    dirs = list(dict.fromkeys(tree_dirs[m] for m in modes))
    built = {d: [trees.build(t, d, args.jobs, log=harness.log) for t in tree_list] for d in dirs}
    stamps = built[dirs[0]]

    # The arm's variable for every run below, and none a caller has set.
    os.environ.pop(QOS_VARIABLE, None)
    if args.qos:
        os.environ[QOS_VARIABLE] = args.qos
    rows: List[Dict[str, object]] = []
    raw_dir = tempfile.mkdtemp(prefix="duscope-sweep-")
    try:
        for t in tree_list:
            for mode in modes:
                path = trees.tree_root(t, tree_dirs[mode])
                session = measure.Session(
                    hyperfine, t.name, path, mode, args.runs, args.warmup, args.cold_cmd, raw_dir, harness.log
                )
                swept: List[Tuple[int, tools.Resolved]] = []
                for n in counts:
                    command = (
                        f"{shlex.quote(duscope.path)} scan --json --treemap never --threads {n} {{tree}}"
                    )
                    tool = tools.ad_hoc(f"duscope-t{n}", command)
                    measure.smoke(tool, path)
                    swept.append((n, tool))
                runs = interleaved(session, [tool for _, tool in swept])
                for n, tool in swept:
                    row = measure.row(t.name, mode, tool.tool.name, tool.command(), runs[tool.tool.name])
                    row["threads"] = n
                    rows.append(row)
    finally:
        shutil.rmtree(raw_dir, ignore_errors=True)
    finished = time.gmtime()
    if plat == "macos":
        rule: Dict[str, object] = {
            "name": "gate 5",
            "trees": list(GATE5_TREES),
            "mode": "warm",
            "within": WITHIN,
            "stays": MACOS_DEFAULT,
        }
        default = gate5_default(rows)
    else:
        rule = {"name": "P1-BENCH-01", "tree": "T1", "mode": "warm", "within": WITHIN, "rounded_to": list(ROUNDED)}
        default = default_threads(rows)
    for line in margins(rows):
        harness.log(f"warm {line}")

    result = {
        "schema_version": harness.SCHEMA_VERSION,
        "date": time.strftime("%Y-%m-%d", started),
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", started),
        "finished_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", finished),
        "platform": plat,
        "subject": "duscope",
        "host": harness.host(),
        "harness": {
            "commit": harness.git_commit(),
            "hyperfine": hyperfine_version,
            "runs": args.runs,
            "warmup": args.warmup,
            "cold_command": args.cold_cmd if "cold" in modes else None,
            "order": "rounds: every count once a round, the order turned around every other round",
            "qos": args.qos,
        },
        "duscope": {
            "path": duscope.path,
            "version": duscope.version,
            "debug_assertions": _holds(duscope.path, TEST_VARIABLES),
        },
        "trees": [
            {
                "name": t.name,
                "scale": float(t.scale),
                "dirs": t.dirs,
                "files": t.files,
                "digest": stamp["digest"],
                "filesystem": harness.filesystem(trees.tree_root(t, dirs[0])),
                "cold_filesystem": harness.filesystem(trees.tree_root(t, dirs[1])) if len(dirs) > 1 else None,
            }
            for t, stamp in zip(tree_list, stamps)
        ],
        "threads": counts,
        "rule": rule,
        # A scaled tree is a smoke run and `--qos` an experiment: neither sets a
        # default, and its file is not the one the providers' are held to.
        "default": None if scaled or args.qos else default,
        "results": rows,
    }
    name = f"thread-sweep-{plat}-{arch}" + (f"-qos-{args.qos}" if args.qos else "") + (f"-x{float(args.scale):g}" if scaled else "")
    out = args.out or os.path.join(args.results_dir, f"{name}.json")
    harness.write_result(result, out)
    harness.log(f"default threads by {rule['name']}'s rule: {result['default']}")
    print(out)
    return 0
