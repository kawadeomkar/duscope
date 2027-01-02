"""duscope's benchmark harness: `bench/run.sh` (and `just bench`) run this.

    run [options]      build the trees, install the tools, measure, write the result
    build [options]    build the trees only
    install [options]  install the pinned tools only
    verify [options]   walk built trees and compare them with their stamps
    tools              list the pinned tools and how each installs per platform
    show FILE          print a result file as a table
    save               scan --save end to end and the write per entry (bench/indexbench.py)
    rescan             the rescan by phase at each share of directories changed (bench/rescanbench.py)
    timings            the timing tests on the trees, in release, and their figures (P5-BENCH-09B)
    acceptance         the 1.0 acceptance run on this machine (bench/acceptance.py)
    judge [FILE...]    the goal-1 and goal-2 targets against the 1.0 files
    crosscheck ...     a hosted runner's ratios against bench-linux's (DEV-157)

`run` is the default. bench/README.md documents every option and the result
file. Standard library only; Python 3.9 or later.
"""

from __future__ import annotations

import argparse
import glob
import json
import os
import platform as platform_module
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
from typing import Dict, List, NamedTuple, Optional, Tuple

if sys.version_info < (3, 9):  # pragma: no cover - the message is the point
    sys.exit("bench: Python 3.9 or later is needed")

import acceptance
import crosscheck
import measure
import indexbench
import redraw
import rescanbench
import sweep
import tools
import trees

BENCH = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(BENCH)
SCHEMA_VERSION = 1


class UsageError(Exception):
    """A bad combination of options (exit status 2)."""


def log(message: str) -> None:
    print(f"bench: {message}", file=sys.stderr, flush=True)


# --- Options -------------------------------------------------------------------


def _names(value: str, known, what: str, allow_none: bool = False) -> List[str]:
    if value == "all":
        return list(known)
    if allow_none and value == "none":
        return []
    names = [n.strip() for n in value.split(",") if n.strip()]
    unknown = [n for n in names if n not in known]
    if unknown or not names:
        raise UsageError(f"unknown {what} {', '.join(unknown) or repr(value)}: choose from {', '.join(known)} or all")
    return list(dict.fromkeys(names))


def _pairs(values: Optional[List[str]], flag: str) -> Dict[str, str]:
    out: Dict[str, str] = {}
    for value in values or []:
        name, sep, rest = value.partition("=")
        if not sep or not name or not rest:
            raise UsageError(f"{flag} takes NAME=VALUE, not {value!r}")
        out[name] = rest
    return out


def _tree_options(p: argparse.ArgumentParser, default: str = "T1", exports: bool = False) -> None:
    named = "T1, T2, T3, T4" if exports else "T1, T2, T3"
    p.add_argument("--trees", default=default, help=f"{named}, a comma-separated list, or all: T1-T3 (default {default})")
    p.add_argument("--scale", type=float, default=1.0, help="build the trees scaled by this factor, 0 < F <= 1 (default 1)")
    p.add_argument("--trees-dir", default=os.path.join(BENCH, ".trees"), help="where the trees live (default bench/.trees)")


def _jobs_option(p: argparse.ArgumentParser) -> None:
    p.add_argument("--jobs", type=int, default=min(4, os.cpu_count() or 1), help="processes that create files (default 4)")


def _tool_options(p: argparse.ArgumentParser, default_competitors: str) -> None:
    p.add_argument(
        "--competitors", default=default_competitors,
        help=f"pinned tools to pair with the subject: a comma-separated list, all or none (default {default_competitors})",
    )
    p.add_argument("--tools-dir", default=os.path.join(BENCH, ".tools"), help="where pinned tools install (default bench/.tools)")
    p.add_argument("--tool-path", action="append", metavar="NAME=PATH", help="use this executable for a pinned tool (repeatable)")


def parser() -> argparse.ArgumentParser:
    top = argparse.ArgumentParser(prog="bench/run.sh", description="duscope's benchmark harness (bench/README.md)")
    sub = top.add_subparsers(dest="subcommand", required=True)

    run = sub.add_parser("run", help="measure the subject and the competitors on the trees")
    _tree_options(run)
    _jobs_option(run)
    run.add_argument("--subject", default="du", help="the tool every competitor is paired with (default du)")
    _tool_options(run, "diskus")
    run.add_argument("--command", action="append", metavar="NAME=CMD", help="also pair this command line with the subject; {tree} is the tree (repeatable)")
    run.add_argument("--mode", choices=("warm", "cold", "both"), default="warm", help="warm caches, cold caches, or both (default warm)")
    run.add_argument("--cold-cmd", default=shlex.quote(os.path.join(BENCH, "drop-caches.sh")), help="the command that drops the caches before each cold run (default bench/drop-caches.sh)")
    run.add_argument("--cold-trees-dir", help="where the trees the cold runs measure live (default --trees-dir)")
    run.add_argument("--cold-competitors", help="the pinned tools paired with the subject in cold runs: a comma-separated list, all or none (default --competitors)")
    run.add_argument("--runs", type=int, default=10, help="measured runs of each tool in each pair (default 10)")
    run.add_argument("--warmup", type=int, default=2, help="warm-up runs of each tool at the start of each warm pair (default 2)")
    run.add_argument("--results-dir", default=os.path.join(BENCH, "results"), help="where the result file goes (default bench/results)")
    run.add_argument("--out", help="the result file (default <results-dir>/<date>-<platform>.json)")
    run.add_argument("--hyperfine", default="hyperfine", help="the hyperfine command (default hyperfine on PATH)")
    run.add_argument("--keep-raw", action="store_true", help="keep hyperfine's per-round exports under bench/.runs/")

    build = sub.add_parser("build", help="build the trees")
    _tree_options(build, exports=True)
    _jobs_option(build)
    build.add_argument("--force", action="store_true", help="rebuild even when the stamp matches")

    install = sub.add_parser("install", help="install the pinned tools")
    _tool_options(install, "all")

    verify = sub.add_parser("verify", help="walk built trees and compare their digests with the stamps")
    _tree_options(verify, exports=True)

    sub.add_parser("tools", help="list the pinned tools, one tab-separated line each")

    show = sub.add_parser("show", help="print a result file as a table")
    show.add_argument("file")

    swept = sub.add_parser("sweep", help="measure duscope at each thread count (P1-BENCH-01)")
    _tree_options(swept)
    _jobs_option(swept)
    swept.add_argument("--duscope", required=True, metavar="PATH", help="the duscope executable to measure")
    swept.add_argument("--threads", default=",".join(map(str, sweep.THREADS)), help="the thread counts, comma-separated (default 1 to 8, then the steps up to 64)")
    swept.add_argument("--qos", choices=("default",), help="macOS: let the walk workers keep the QoS class they start with, as one arm of an A/B (needs a build with debug assertions)")
    swept.add_argument("--mode", choices=("warm", "cold", "both"), default="both", help="warm caches, cold caches, or both (default both)")
    swept.add_argument("--cold-cmd", default=shlex.quote(os.path.join(BENCH, "drop-caches.sh")), help="the command that drops the caches before each cold run (default bench/drop-caches.sh)")
    swept.add_argument("--cold-trees-dir", help="where the trees the cold runs measure live (default --trees-dir)")
    swept.add_argument("--runs", type=int, default=5, help="measured runs at each thread count (default 5)")
    swept.add_argument("--warmup", type=int, default=1, help="warm-up runs before each warm count (default 1)")
    swept.add_argument("--tools-dir", default=os.path.join(BENCH, ".tools"), help=argparse.SUPPRESS)
    swept.add_argument("--results-dir", default=os.path.join(BENCH, "results"), help="where the result file goes (default bench/results)")
    swept.add_argument("--out", help="the result file (default <results-dir>/thread-sweep-<platform>-<arch>.json)")
    swept.add_argument("--hyperfine", default="hyperfine", help="the hyperfine command (default hyperfine on PATH)")

    index = sub.add_parser("index", help="measure a saved scan's write, queries and size, and the D34 comparison (P2-BENCH-01)")
    _tree_options(index, "T2")
    _jobs_option(index)
    index.add_argument("--duscope", required=True, metavar="PATH", help="the duscope executable to measure")
    _tool_options(index, ",".join(indexbench.COMPETITORS))
    index.add_argument("--mode", choices=("warm", "cold", "both"), default="both", help="warm caches, cold caches, or both (default both)")
    index.add_argument("--cold-cmd", default=shlex.quote(os.path.join(BENCH, "drop-caches.sh")), help="the command that drops the caches before each cold run (default bench/drop-caches.sh)")
    index.add_argument("--cold-trees-dir", help="where the trees the cold runs measure live, their saved scans beside them (default --trees-dir)")
    index.add_argument("--runs", type=int, default=20, help="measured runs of each write, query and pair (default 20)")
    index.add_argument("--warmup", type=int, default=2, help="warm-up runs before each warm measurement (default 2)")
    index.add_argument("--results-dir", default=os.path.join(BENCH, "results"), help="where the result file goes (default bench/results)")
    index.add_argument("--out", help="the result file (default <results-dir>/<date>-<platform>-index.json)")
    index.add_argument("--hyperfine", default="hyperfine", help="the hyperfine command (default hyperfine on PATH)")
    saved = sub.add_parser("save", help="time scan --save end to end and the write per entry, T4's through import (P5-BENCH-04)")
    _tree_options(saved, indexbench.SAVE_TREES, exports=True)
    _jobs_option(saved)
    saved.add_argument("--duscope", required=True, metavar="PATH", help="the duscope executable to measure")
    saved.add_argument("--mode", choices=("warm", "cold", "both"), default="both", help="warm caches, cold caches, or both (default both)")
    saved.add_argument("--cold-cmd", default=shlex.quote(os.path.join(BENCH, "drop-caches.sh")), help="the command that drops the caches before each cold run (default bench/drop-caches.sh)")
    saved.add_argument("--cold-trees-dir", help="where the trees the cold runs measure live, their saved scans written beside them (default --trees-dir)")
    saved.add_argument("--runs", type=int, default=10, help="measured saves of each tree in each mode (default 10)")
    saved.add_argument("--warmup", type=int, default=2, help="unmeasured saves before each warm tree's (default 2)")
    saved.add_argument("--results-dir", default=os.path.join(BENCH, "results"), help="where the result file goes (default bench/results)")
    saved.add_argument("--out", help="the result file (default <results-dir>/<date>-<platform>-save.json)")

    rescanned = sub.add_parser("rescan", help="time the rescan by phase at each share of directories changed (P5-BENCH-04)")
    _tree_options(rescanned, "T1,T2")
    _jobs_option(rescanned)
    rescanned.add_argument("--duscope", required=True, metavar="PATH", help="the duscope executable to measure")
    rescanned.add_argument("--levels", default=",".join(f"{p:g}" for p in rescanbench.LEVELS), help="the shares of the directories each level changes, in percent, comma-separated (default 0,0.1,1,10)")
    rescanned.add_argument("--runs", type=int, default=10, help="recorded rounds at each level (default 10)")
    rescanned.add_argument("--warmup", type=int, default=1, help="unrecorded rounds before each level's (default 1)")
    rescanned.add_argument("--settle", type=float, default=rescanbench.SETTLE_S, help=f"seconds a round waits for the change history after its change, where there is one (default {rescanbench.SETTLE_S:g})")
    rescanned.add_argument("--results-dir", default=os.path.join(BENCH, "results"), help="where the result file goes (default bench/results)")
    rescanned.add_argument("--out", help="the result file (default <results-dir>/<date>-<platform>-rescan.json)")

    drawn = sub.add_parser("redraw", help="measure the viewer's redraw at 120x40 on T2 (P4-TEST-01)")
    _tree_options(drawn, "T2")
    _jobs_option(drawn)
    drawn.add_argument("--duscope", required=True, metavar="PATH", help="the duscope executable to measure")
    drawn.add_argument("--rounds", type=int, default=30, help="cycles of each kind's keys (default 30)")
    drawn.add_argument("--frame-wait", type=float, default=redraw.FRAME_WAIT_S, help=f"seconds a press waits for a frame's first byte before it counts as changing nothing (default {redraw.FRAME_WAIT_S:g})")
    drawn.add_argument("--tree-path", help="measure this tree as --trees' one name, neither built nor verified: for a tree that must stay as it is")
    drawn.add_argument("--tools-dir", default=os.path.join(BENCH, ".tools"), help=argparse.SUPPRESS)
    drawn.add_argument("--results-dir", default=os.path.join(BENCH, "results"), help="where the result file goes (default bench/results)")
    drawn.add_argument("--out", help="the result file (default <results-dir>/<date>-<platform>-redraw.json)")
    drawn.add_argument("--note", help="free text kept in the result file, such as where a provisional number was measured")

    timed = sub.add_parser("timings", help="run the timing tests on T1, T2 and T3, in release, and print their figures (P5-BENCH-09B)")
    timed.add_argument("--duscope", required=True, metavar="PATH", help="the duscope executable that saves the scan of T2 the query tests read")
    timed.add_argument("--trees-dir", default=os.path.join(BENCH, ".trees"), help="where the built trees live (default bench/.trees)")

    accepted = sub.add_parser("acceptance", help="the 1.0 acceptance run on this machine (P5-BENCH-01)")
    accepted.add_argument("--duscope", required=True, metavar="PATH", help="the duscope executable to measure")
    accepted.add_argument("--platform", choices=acceptance.PLATFORMS, help="refuse to run unless this machine is this platform")
    _tree_options(accepted, "all")
    _jobs_option(accepted)
    _tool_options(accepted, "all")
    accepted.add_argument("--cold-competitors", help="the pinned tools paired with duscope in cold runs (default --competitors)")
    accepted.add_argument("--mode", choices=("warm", "cold", "both"), default="both", help="warm caches, cold caches, or both (default both)")
    accepted.add_argument("--cold-cmd", default=shlex.quote(os.path.join(BENCH, "drop-caches.sh")), help="the command that drops the caches before each cold run (default bench/drop-caches.sh)")
    accepted.add_argument("--cold-trees-dir", help="where the trees the cold runs measure live (default --trees-dir)")
    accepted.add_argument("--runs", type=int, default=10, help="measured runs of each pair, and rounds of the rescans (default 10)")
    accepted.add_argument("--warmup", type=int, default=2, help="warm-up runs of each warm pair and measurement (default 2)")
    accepted.add_argument("--index-runs", type=int, default=20, help="measured runs of each index measurement (default 20)")
    accepted.add_argument("--settle", type=float, default=rescanbench.SETTLE_S, help=f"seconds a rescan round waits for the change history after its change (default {rescanbench.SETTLE_S:g})")
    accepted.add_argument("--changed-dirs", type=int, default=rescanbench.CHANGED_DIRS, help=f"directories a rescan round's change touches, at most 1%% of a tree's (default {rescanbench.CHANGED_DIRS})")
    accepted.add_argument("--out-dir", default=acceptance.OUT_DIR, help="where the result file goes (default bench/results/1.0)")
    accepted.add_argument("--out", help="the result file (default <out-dir>/<platform>.json)")
    accepted.add_argument("--hyperfine", default="hyperfine", help="the hyperfine command (default hyperfine on PATH)")

    judged = sub.add_parser("judge", help="the goal-1 and goal-2 targets against the 1.0 result files (P5-BENCH-01)")
    judged.add_argument("files", nargs="*", metavar="FILE", help="acceptance files (default linux.json and macos.json in --dir)")
    judged.add_argument("--dir", default=acceptance.OUT_DIR, help="where the acceptance files are (default bench/results/1.0)")
    judged.add_argument("--nightlies", metavar="DIR", help="the Linux nightlies goal 1 is judged on (default nightlies/ beside the files, when it is there)")
    judged.add_argument("--summary", metavar="FILE", help="also write the Markdown summary of the files to FILE")

    # crosscheck takes its own command line (bench/crosscheck.py); main hands
    # it over before this parser reads it, and this entry lists it in --help.
    sub.add_parser("crosscheck", add_help=False, help="a hosted runner's ratios against bench-linux's latest nightly (DEV-157)")
    return top


# --- Host facts ----------------------------------------------------------------


def _output(argv: List[str]) -> Optional[str]:
    try:
        done = subprocess.run(argv, capture_output=True, text=True, timeout=10, errors="replace")
    except (OSError, subprocess.TimeoutExpired):
        return None
    return done.stdout.strip() if done.returncode == 0 and done.stdout.strip() else None


def platform_name() -> str:
    return tools.platform_key().split("-")[0]


def host() -> Dict[str, object]:
    uname = os.uname()
    cpu: Optional[str] = None
    memory: Optional[int] = None
    if sys.platform == "darwin":
        name = _output(["sw_vers", "-productName"]) or "macOS"
        version = _output(["sw_vers", "-productVersion"]) or platform_module.mac_ver()[0]
        build = _output(["sw_vers", "-buildVersion"])
        os_name = f"{name} {version}" + (f" ({build})" if build else "")
        cpu = _output(["sysctl", "-n", "machdep.cpu.brand_string"])
        memsize = _output(["sysctl", "-n", "hw.memsize"])
        memory = int(memsize) if memsize and memsize.isdigit() else None
    else:
        os_name = "Linux"
        try:
            with open("/etc/os-release", encoding="utf-8") as f:
                for line in f:
                    if line.startswith("PRETTY_NAME="):
                        os_name = line.split("=", 1)[1].strip().strip('"')
        except OSError:
            pass
        try:
            with open("/proc/cpuinfo", encoding="utf-8", errors="replace") as f:
                for line in f:
                    if line.lower().startswith("model name"):
                        cpu = line.split(":", 1)[1].strip()
                        break
        except OSError:
            pass
        if cpu is None:
            for line in (_output(["lscpu"]) or "").splitlines():
                if line.startswith("Model name:"):
                    # lscpu prints "-" when the kernel does not name the core.
                    cpu = line.split(":", 1)[1].strip().strip("-").strip() or None
                    break
        try:
            with open("/proc/meminfo", encoding="utf-8") as f:
                for line in f:
                    if line.startswith("MemTotal:"):
                        memory = int(line.split()[1]) * 1024
                        break
        except (OSError, ValueError):
            pass
    return {
        "os": os_name,
        "kernel": f"{uname.sysname} {uname.release}",
        "arch": uname.machine,
        "cpu": cpu,
        "logical_cpus": os.cpu_count() or 1,
        "memory_bytes": memory,
    }


def filesystem(path: str) -> Optional[str]:
    """The filesystem type of the volume holding `path`."""
    real = os.path.realpath(path)
    mounts = []
    if sys.platform == "darwin":
        for line in (_output(["mount"]) or "").splitlines():
            m = re.match(r"^.* on (.*) \(([^,)]+)", line)
            if m:
                mounts.append((m.group(1), m.group(2)))
    else:
        try:
            with open("/proc/self/mounts", encoding="utf-8", errors="replace") as f:
                for line in f:
                    fields = line.split()
                    if len(fields) >= 3:
                        point = re.sub(r"\\([0-7]{3})", lambda m: chr(int(m.group(1), 8)), fields[1])
                        mounts.append((point, fields[2]))
        except OSError:
            return None
    best = None
    for point, kind in mounts:
        inside = real == point or real.startswith(point.rstrip("/") + "/")
        if inside and (best is None or len(point) >= len(best[0])):
            best = (point, kind)
    return best[1] if best else None


def git_commit() -> Optional[str]:
    return _output(["git", "-C", REPO, "rev-parse", "HEAD"])


# --- Commands ------------------------------------------------------------------


def _trees(args, exports: bool = False) -> List[trees.Tree]:
    """The trees `--trees` names; `all` is the three on disk, and T4, the
    generated scan, is taken where `exports` allows it and only by name."""
    known = {**trees.SPECS, **trees.EXPORTS} if exports else trees.SPECS
    names = list(trees.SPECS) if args.trees == "all" else _names(args.trees, known, "tree")
    try:
        return [trees.tree(n, args.scale, exports) for n in names]
    except trees.TreeError as e:
        raise UsageError(str(e)) from None


def _resolve_tools(args, names: List[str], key: str) -> List[tools.Resolved]:
    overrides = _pairs(args.tool_path, "--tool-path")
    unknown = [n for n in overrides if n not in tools.PINS]
    if unknown:
        raise UsageError(f"--tool-path names unknown tools: {', '.join(unknown)}")
    return [
        tools.resolve(tools.PINS[n], key, args.tools_dir, True, overrides.get(n), log)
        for n in names
    ]


def cmd_build(args) -> int:
    for t in _trees(args, exports=True):
        trees.build(t, args.trees_dir, args.jobs, force=args.force, log=log)
    return 0


def cmd_install(args) -> int:
    key = tools.platform_key()
    names = _names(args.competitors, tools.PINS, "tool", allow_none=True)
    failed = 0
    for r in _resolve_tools(args, names, key):
        detail = r.version or r.reason or ""
        print(f"{r.tool.name}\t{r.status}\t{r.source}\t{r.path or '-'}\t{detail}")
        failed += r.status == "failed"
    return 1 if failed else 0


def cmd_verify(args) -> int:
    bad = 0
    for t in _trees(args, exports=True):
        observed, expected = trees.verify(t, args.trees_dir)
        ok = observed == expected
        bad += not ok
        log(f"{t.dirname}: {'matches' if ok else 'DIFFERS FROM'} its stamp (walk {observed}, stamp {expected})")
    return 1 if bad else 0


def cmd_tools(_args) -> int:
    print("\t".join(["name", "pinned", "command", *tools.PLATFORMS]))
    for tool in tools.PINS.values():
        sources = [tools.source_for(tool, key)[0] for key in tools.PLATFORMS]
        print("\t".join([tool.name, tool.pinned or "-", " ".join(tool.args), *sources]))
    return 0


def cmd_show(args, out=None) -> int:
    with open(args.file, encoding="utf-8") as f:
        result = json.load(f)

    def say(line: str = "") -> None:
        print(line, file=out or sys.stdout)

    h = result["host"]
    say(f"{result['date']} {result['platform']}: {h['os']}, {h['cpu'] or h['arch']}, {h['logical_cpus']} CPUs")
    say(f"subject {result['subject']}; hyperfine {result['harness']['hyperfine']}, {result['harness']['runs']} runs per pair")
    for t in result["trees"]:
        say(f"{t['name']} (scale {t['scale']:g}): {t['dirs']:,} directories, {t['files']:,} files on {t['filesystem'] or 'unknown'}, digest {t['digest']}")
    for tool in result["tools"]:
        if tool["status"] != "measured":
            say(f"{tool['name']}: {tool['status']}: {tool['reason']}")
    subject = result["subject"]
    current = None
    for r in result["results"]:
        if (r["tree"], r["mode"]) != current:
            current = (r["tree"], r["mode"])
            say(f"\n{r['tree']} {r['mode']}{'':<16}{'p50':>10}{'p95':>10}{subject + ' / tool':>16}")
        ratio = f"{r['subject_ratio_p50']:.2f}x" if r["subject_ratio_p50"] is not None else "-"
        say(f"  {r['tool']:<22}{r['p50_s']:>9.3f}s{r['p95_s']:>9.3f}s{ratio:>16}")
    return 0


def cmd_run(args) -> int:
    if args.runs < 1 or args.warmup < 0:
        raise UsageError("--runs must be at least 1 and --warmup at least 0")
    key = tools.platform_key()
    plat = key.split("-")[0]
    modes = ["warm", "cold"] if args.mode == "both" else [args.mode]
    tree_list = _trees(args)
    competitors = _names(args.competitors, tools.COMPETITORS + ("du",), "competitor", allow_none=True)
    cold_competitors = competitors
    if args.cold_competitors is not None:
        cold_competitors = _names(args.cold_competitors, tools.COMPETITORS + ("du",), "competitor", allow_none=True)
    commands = _pairs(args.command, "--command")
    if args.subject not in tools.PINS:
        raise UsageError(f"unknown subject {args.subject!r}: choose from {', '.join(tools.PINS)}")
    competitors = [c for c in competitors if c != args.subject]
    cold_competitors = [c for c in cold_competitors if c != args.subject]
    # Each mode's tools and trees: cold runs can measure fewer tools, on trees in
    # a directory of their own (bench/README.md, "Cold runs").
    wanted = {"warm": set(competitors) | set(commands), "cold": set(cold_competitors) | set(commands)}
    tree_dirs = {"warm": args.trees_dir, "cold": args.cold_trees_dir or args.trees_dir}
    clash = [n for n in commands if n in tools.PINS or n == args.subject]
    if clash:
        raise UsageError(f"--command names clash with pinned tools: {', '.join(clash)}")
    hyperfine = shlex.split(args.hyperfine)

    if "cold" in modes and not args.cold_cmd.strip():
        raise UsageError("--cold-cmd is empty: a cold run needs the command that drops the caches before every run")

    started = time.gmtime()
    hyperfine_version = measure.hyperfine_version(hyperfine)
    if "cold" in modes:
        measure.check_cold(args.cold_cmd)

    subject = _resolve_tools(args, [args.subject], key)[0]
    if subject.status != "ready":
        raise measure.MeasureError(f"the subject {subject.tool.name} is unavailable: {subject.reason}")
    # The tools of the modes this run measures, in the order they were named.
    names: List[str] = []
    for mode in modes:
        names += [c for c in (competitors if mode == "warm" else cold_competitors) if c not in names]
    others = _resolve_tools(args, names, key)
    for name, command in commands.items():
        try:
            others.append(tools.ad_hoc(name, command, args.tools_dir))
        except tools.ToolError as e:
            raise UsageError(str(e)) from None
    for r in others:
        if r.status != "ready":
            log(f"{r.tool.name}: {r.status}: {r.reason}")

    # The trees in each directory a mode measures; the first mode's describe them
    # in the result file.
    dirs = list(dict.fromkeys(tree_dirs[m] for m in modes))
    built = {d: [trees.build(t, d, args.jobs, log=log) for t in tree_list] for d in dirs}
    stamps = built[dirs[0]]

    # hyperfine's per-round exports go to a temporary directory, removed however
    # the run ends; --keep-raw keeps them under bench/.runs/ instead.
    raw_parent = os.path.join(BENCH, ".runs") if args.keep_raw else None
    if raw_parent:
        os.makedirs(raw_parent, exist_ok=True)
    raw_dir = tempfile.mkdtemp(prefix=time.strftime("%Y%m%dT%H%M%SZ-", started), dir=raw_parent)
    try:
        failures: Dict[str, str] = {}
        results: List[Dict[str, object]] = []
        measured = set()
        smoked = set()
        for t in tree_list:
            for mode in modes:
                # Each tool runs once on each tree it is measured on before hyperfine
                # does, so a failure names the tool.
                path = trees.tree_root(t, tree_dirs[mode])
                if (subject.tool.name, path) not in smoked:
                    measure.smoke(subject, path)
                    smoked.add((subject.tool.name, path))
                ready = []
                for r in others:
                    if r.status != "ready" or r.tool.name in failures or r.tool.name not in wanted[mode]:
                        continue
                    if (r.tool.name, path) not in smoked:
                        try:
                            measure.smoke(r, path)
                        except measure.MeasureError as e:
                            failures[r.tool.name] = str(e)
                            log(f"{r.tool.name}: failed on {t.name}: {e}")
                            continue
                        smoked.add((r.tool.name, path))
                    ready.append(r)
                session = measure.Session(hyperfine, t.name, path, mode, args.runs, args.warmup, args.cold_cmd, raw_dir, log)
                subject_command = subject.command()
                if not ready:
                    results.append(measure.row(t.name, mode, subject.tool.name, subject_command, session.alone(subject)))
                    measured.add(subject.tool.name)
                    continue
                subject_runs: List[measure.Run] = []
                rows = []
                for r in ready:
                    if r.tool.name in failures:
                        continue
                    try:
                        s_runs, o_runs = session.pair(subject, r)
                    except measure.MeasureError as e:
                        failures[r.tool.name] = str(e)
                        log(f"{r.tool.name}: failed on {t.name} {mode}: {e}")
                        continue
                    subject_runs += s_runs
                    rows.append(measure.row(t.name, mode, r.tool.name, r.command(), o_runs, subject.tool.name, s_runs))
                    measured.add(r.tool.name)
                if not subject_runs:
                    subject_runs = session.alone(subject)
                results.append(measure.row(t.name, mode, subject.tool.name, subject_command, subject_runs))
                results.extend(rows)
                measured.add(subject.tool.name)
    finally:
        if not args.keep_raw:
            shutil.rmtree(raw_dir, ignore_errors=True)
    finished = time.gmtime()

    def tool_entry(r: tools.Resolved) -> Dict[str, object]:
        name = r.tool.name
        if name in failures:
            status, reason = "failed", failures[name]
        elif name in measured:
            status, reason = "measured", None
        else:
            status, reason = ("skipped", r.reason) if r.status == "skipped" else ("failed", r.reason)
        return {
            "name": name,
            "pinned": r.tool.pinned,
            "version": r.version,
            "source": r.source,
            "path": r.path,
            "built_with": r.built_with,
            "archive": r.archive,
            "status": status,
            "reason": reason,
        }

    date = time.strftime("%Y-%m-%d", started)
    result = {
        "schema_version": SCHEMA_VERSION,
        "date": date,
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", started),
        "finished_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", finished),
        "platform": plat,
        "subject": subject.tool.name,
        "host": host(),
        "harness": {
            "commit": git_commit(),
            "hyperfine": hyperfine_version,
            "python": platform_module.python_version(),
            "runs": args.runs,
            "warmup": args.warmup,
            "cold_command": args.cold_cmd if "cold" in modes else None,
            "cold_competitors": cold_competitors if "cold" in modes and args.cold_competitors is not None else None,
        },
        "trees": [
            {
                "name": t.name,
                "shape": t.spec.shape,
                "seed": t.spec.seed,
                "scale": float(t.scale),
                "dirs": t.dirs,
                "files": t.files,
                "apparent_bytes": stamp["apparent_bytes"],
                "digest": stamp["digest"],
                "filesystem": filesystem(trees.tree_root(t, dirs[0])),
                "cold_filesystem": filesystem(trees.tree_root(t, dirs[1])) if len(dirs) > 1 else None,
                "build_s": float(stamp["build_s"]),
            }
            for t, stamp in zip(tree_list, stamps)
        ],
        "tools": [tool_entry(r) for r in [subject, *others]],
        "results": results,
    }
    out = args.out or os.path.join(args.results_dir, f"{date}-{plat}.json")
    write_result(result, out)
    if sys.stderr.isatty():
        cmd_show(argparse.Namespace(file=out), out=sys.stderr)
    print(out)
    failed = [e["name"] for e in result["tools"] if e["status"] == "failed"]
    if failed:
        log(f"not measured: {', '.join(failed)} (see `tools` in the result file)")
        return 1
    return 0


# --- The timing tests ------------------------------------------------------------


class TimingTest(NamedTuple):
    """A Rust test, ignored by default, that times duscope on the trees."""

    package: str
    target: Tuple[str, ...]  # cargo's option for the test binary
    name: str  # the test's whole name in that binary
    # The messages its bound's `assert!`s panic with, as its source writes
    # them; none for a test that prints figures and bounds nothing.
    missed: Tuple[str, ...] = ()

    @property
    def source(self) -> str:
        """The file that holds the test, as a panic in it names it."""
        if self.target[0] == "--test":
            return f"{self.package}/tests/{self.target[1]}.rs"
        return f"crates/{self.package}/src/{'/'.join(self.name.split('::')[:-1])}.rs"


_LIB = ("--lib",)
# What `timings` runs: the tests that hold a stated time (or the arena's bytes)
# on the full trees, and the ones that print the figures beside them. A CI
# runner is too noisy for them, and no other job runs them.
TIMINGS = (
    TimingTest("duscope-core", _LIB, "query::plan::tests::p2_qry_01_timings"),
    TimingTest("duscope-core", _LIB, "query::plan::tests::p5_bench_09b_the_plan_each_subtree_gets_answers_within_its_time_on_t2",
               ("{what} took {took:?}, over {bound:?}",)),
    TimingTest("duscope-core", _LIB, "query::plan::tests::p2_qry_10_timings"),
    TimingTest("duscope-core", _LIB, "rollup::tests::p1_core_02_a_million_siblings_roll_up_within_100_ms", ("{elapsed:?}",)),
    TimingTest("duscope-core", _LIB, "arena::tests::p1_core_01_arena_bytes_per_entry_on_the_bench_trees",
               ("{tree}: {shown} bytes per entry",)),
    TimingTest("duscope", ("--test", "diff"), "p2_qry_06_t2_against_itself_under_two_seconds", ("{secs:.2} s",)),
    TimingTest("duscope-tui", _LIB, "cursor::tests::p4_tui_03_a_descend_costs_at_most_2_ms_on_t2",
               ("descend p50 {p50} µs, p99 {p99} µs", "descend max {max} µs")),
    TimingTest("duscope-tui", _LIB, "cursor::tests::p4_tui_03_in_pixels_a_zoom_out_keeps_the_picture_on_t2",
               ("{name}: Z p50 {out} µs against a first frame of {first:?}",)),
    TimingTest("duscope-tui", _LIB, "panes::facts::tests::p4_tui_04_i_on_a_400k_entry_directory_answers_under_50_ms_on_t2",
               ("i on a 400k-entry folder took {worst:?}", "i took {max} µs at most")),
    TimingTest("duscope-tui", _LIB, "views::tests::p4_tui_05_the_tables_and_a_mask_on_t2"),
    TimingTest("duscope-tui", _LIB, "views::tests::p4_tui_05_a_folder_of_a_million_files_on_t3"),
)
# What a message's `{...}` may hold: a figure, or for these names some words.
_FIGURE = r"\d+(?:\.\d+)?(?:ns|µs|ms|s)?"
_WORDS = {"what": r"[\w -]+", "name": r"[\w -]+", "tree": r"T\d"}


def missed_pattern(message: str) -> "re.Pattern[str]":
    """The whole panic message `message` (a Rust format string) gives."""
    parts = re.split(r"\{(\w+)(?::[^}]*)?\}", message)
    return re.compile("".join(re.escape(p) if i % 2 == 0 else _WORDS.get(p, _FIGURE) for i, p in enumerate(parts)))


def timing_outcome(test: TimingTest, status: int, stdout: str, stderr: str) -> Tuple[str, str, List[str]]:
    """What a run of `test` alone came to: `met` (its bound held, or it has
    none), `missed` with the message its bound gave, or `failed` with why, and
    the lines it printed. A missed bound is told from any other failure by
    the test's own message, whole, from its own file, as its one panic."""
    lines = stderr.splitlines()
    # cargo's lines end with the one naming the test binary it runs.
    began = max((i for i, line in enumerate(lines) if re.match(r" +Running ", line)), default=-1) + 1
    panics = [i for i, line in enumerate(lines) if re.match(r"thread '.*' (?:\(\d+\) )?panicked at ", line)]
    # The testkit's own notes, such as where it makes its directories, are no figures.
    figures = [line for line in lines[began:panics[0] if panics else None]
               if line.strip() and not line.startswith("duscope-testkit: ")]
    if status == 0:
        if not re.search(r"^test result: ok\. 1 passed; 0 failed; ", stdout, re.M):
            return "failed", "no test has this name", figures
        if not figures or any(line.startswith("skipped: ") for line in figures):
            return "failed", "it passed without measuring anything", figures
        return "met", "", figures
    if re.search(r"^test result: FAILED\. 0 passed; 1 failed; ", stdout, re.M) and len(panics) == 1:
        at = panics[0]
        said = []
        for line in lines[at + 1:]:
            if line == "stack backtrace:" or line.startswith("note: run with `RUST_BACKTRACE="):
                break
            said.append(line)
        message = "\n".join(said).strip("\n")
        if re.search(rf"panicked at {re.escape(test.source)}:\d+:\d+:$", lines[at]) \
                and any(missed_pattern(m).fullmatch(message) for m in test.missed):
            return "missed", message, figures
        return "failed", f"it panicked: {message.splitlines()[0] if message else lines[at]}", figures
    return "failed", f"cargo test exited {status}", figures


def _cargo(args: List[str], env: Optional[Dict[str, str]] = None) -> "subprocess.CompletedProcess[str]":
    log("cargo " + " ".join(args))
    done = subprocess.run(["cargo", *args], cwd=REPO, env=env, stdin=subprocess.DEVNULL, capture_output=True,
                          encoding="utf-8", errors="replace")
    sys.stderr.write(done.stdout + done.stderr)
    sys.stderr.flush()
    return done


def cmd_timings(args) -> int:
    """Each of TIMINGS alone, by its exact name, in release. A missed bound is
    a warning and no failure; a build that fails, a name no test has and any
    other panic are failures. Every figure goes to stdout and, in GitHub
    Actions, to the run's summary."""
    trees_dir = os.path.realpath(args.trees_dir)
    duscope = shutil.which(args.duscope)
    if duscope is None:
        raise UsageError(f"--duscope {args.duscope}: no such executable")
    in_actions = os.environ.get("GITHUB_ACTIONS") == "true"
    # The viewer's tests save their scans with the release binary beside them.
    builds = [["build", "--release", "--locked", "-p", "duscope"]]
    for package, target in dict.fromkeys((t.package, t.target) for t in TIMINGS):
        builds.append(["test", "--release", "--locked", "-p", package, *target, "--no-run"])
    for build in builds:
        if _cargo(build).returncode != 0:
            raise measure.MeasureError(f"the timing tests were not built: cargo {' '.join(build)} failed")
    # P1-CORE-01's test reads its trees at bench/.trees and nowhere else.
    link = os.path.join(BENCH, ".trees")
    linked = not os.path.lexists(link)
    if not linked and os.path.realpath(link) != trees_dir:
        raise UsageError(f"{link} is there and is not {trees_dir}, where a timing test would read other trees")
    outcomes = []
    scratch = tempfile.mkdtemp(prefix="duscope-timings-", dir=os.environ.get("RUNNER_TEMP"))
    try:
        if linked:
            os.symlink(trees_dir, link)
        t2 = os.path.join(trees_dir, "T2")
        scan = subprocess.run([duscope, "scan", t2, "--save", "--treemap", "never", "--index-dir", scratch],
                              stdin=subprocess.DEVNULL, capture_output=True, text=True, errors="replace")
        saved = glob.glob(os.path.join(scratch, "scans", "*.db"))
        if scan.returncode != 0 or len(saved) != 1:
            raise measure.MeasureError(f"saving a scan of {t2} exited {scan.returncode}: {scan.stderr.strip()[-300:]}")
        env = dict(os.environ, DUSCOPE_TEST_PLATFORM="1", DUSCOPE_BENCH_TREES=trees_dir, DUSCOPE_BENCH_INDEX=saved[0])
        for test in TIMINGS:
            done = _cargo(["test", "--release", "--locked", "-p", test.package, *test.target, "--",
                           "--ignored", "--exact", "--nocapture", test.name], env)
            outcomes.append((test, *timing_outcome(test, done.returncode, done.stdout, done.stderr)))
    finally:
        if linked and os.path.islink(link):
            os.unlink(link)
        shutil.rmtree(scratch, ignore_errors=True)
    said = ["### Timing tests", ""]
    for test, outcome, why, figures in outcomes:
        name = test.name.split("::")[-1]
        said += [f"`{name}`: " + (f"{outcome}: {why}" if why else outcome if test.missed else "figures"),
                 "", "```", *figures, "```", ""]
        if in_actions and outcome != "met":
            kind = "warning" if outcome == "missed" else "error"
            print(f"::{kind} title=nightly-bench::{name}: {outcome}: {why}")
    print("\n".join(said))
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as f:
            f.write("\n".join(said) + "\n")
    return 1 if any(outcome == "failed" for _, outcome, _, _ in outcomes) else 0


def write_result(result: Dict[str, object], out: str) -> None:
    """Writes a result file whole, or not at all."""
    os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)
    with open(out + ".tmp", "w", encoding="utf-8") as f:
        json.dump(result, f, indent=2)
        f.write("\n")
    os.replace(out + ".tmp", out)
    log(f"wrote {out}")


COMMANDS = {
    "sweep": lambda args: sweep.cmd_sweep(args, sys.modules[__name__]),
    "index": lambda args: indexbench.cmd_index(args, sys.modules[__name__]),
    "save": lambda args: indexbench.cmd_save(args, sys.modules[__name__]),
    "rescan": lambda args: rescanbench.cmd_rescan(args, sys.modules[__name__]),
    "redraw": lambda args: redraw.cmd_redraw(args, sys.modules[__name__]),
    "timings": cmd_timings,
    "acceptance": lambda args: acceptance.cmd_acceptance(args, sys.modules[__name__]),
    "judge": lambda args: acceptance.cmd_judge(args, sys.modules[__name__]),
    "run": cmd_run,
    "build": cmd_build,
    "install": cmd_install,
    "verify": cmd_verify,
    "tools": cmd_tools,
    "show": cmd_show,
}


def main(argv: List[str]) -> int:
    if not argv or argv[0].startswith("-") and argv[0] not in ("-h", "--help"):
        argv = ["run", *argv]
    if argv[0] == "crosscheck":
        return crosscheck.main(argv[1:])
    args = parser().parse_args(argv)
    try:
        return COMMANDS[args.subcommand](args)
    except UsageError as e:
        print(f"bench: {e}", file=sys.stderr)
        return 2
    except (measure.MeasureError, tools.ToolError, trees.TreeError, OSError) as e:
        print(f"bench: {e}", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        return 130


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
