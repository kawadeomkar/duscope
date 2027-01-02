"""The ten-task agent eval (P3-AGT-03), with its held-out tasks:
`bench/eval/run.sh` runs this.

    run [options]     run every task in every cell through Claude Code
    plan [options]    print the tasks, the cells, the run count and the limits
    summary FILE      print a result file's table and its decisions
    tree DIR          build the eval tree in DIR and print each task's answer

Each run gets a directory of its own: a scratch HOME (with the duscope skill
written by `duscope agent --skill` in the cells that have it), the tree the
tasks ask about, built fresh, and a `duscope` on PATH that logs each call and
refuses `clean --yes` and `--allow-delete`. Claude Code runs headless in it (`claude -p` with
stream-json output), and the run records whether the answer was right (the
task's check against the truth worked out from the tree), the tokens, the
turns and whether a failed tool call was followed by one that worked. The
result file (`results/<date>.json`) holds every run, each cell's figures and
the decisions the criterion gives, with the spread the decision rests on; the
held-out tasks, which the briefing was not written for, are reported apart
and read by no decision. `--fake right|wrong` runs a stub in place
of Claude Code that answers from the truth, or wrongly, so the harness is
tested with no network and no account. bench/README.md documents the options.

Standard library only; Python 3.9 or later.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import datetime
import hashlib
import json
import os
import platform as platform_module
import shlex
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any, Callable, Dict, List, Optional, Tuple

if sys.version_info < (3, 9):  # pragma: no cover - the message is the point
    sys.exit("eval: Python 3.9 or later is needed")

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
if HERE not in sys.path:
    sys.path.insert(0, HERE)

import evalchecks  # noqa: E402
import evaltranscript  # noqa: E402
import evaltree  # noqa: E402
import minitoml  # noqa: E402

FAKE_CLAUDE = os.path.join(HERE, "fake_claude.py")
CONFIG = os.path.join(HERE, "config.toml")
TASKS = os.path.join(HERE, "tasks.toml")
RESULTS = os.path.join(HERE, "results")
SCHEMA_VERSION = 1

# Credentials Claude Code reads from the environment: an API key, or the
# long-lived token `claude setup-token` prints for a Claude subscription.
AUTH_VARS = ("ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN")
FORMATS = ("json", "plain", "table")
FIXTURES = ("tree", "two-scans")
# The tree's root inside a run's directory: a home directory's name.
TREE_NAME = "alex"
# The tests' knob for the stub agent (fake_claude.py): comma-separated acts,
# each `ACT` for every run or `TASK:ACT` for one task's runs.
FAKE_ACTS_VAR = "DUSCOPE_TEST_EVAL_FAKE"
FAKE_ACTS = ("hang", "api-error", "crash", "model", "no-skills", "bare", "notices")
# The failure of a run that measured the infrastructure, not the agent
# (evaltranscript.infrastructure): recorded, left out of every figure, and
# made again by --resume. This many in a row stop the eval.
INFRASTRUCTURE = "infrastructure"
STOP_AFTER_OUTAGES = 3
# Where `duscope agent --skill --dir HOME` writes the skill Claude Code loads.
SKILL_DIR = (".claude", "skills", "duscope")
# Claude Code's user settings in each run's scratch HOME
# (`.claude/settings.json`): the skills a Claude account syncs from claude.ai
# are not loaded (Claude Code honours `syncClaudeAiSkills` only as false), so
# that every cell lists the same skills, those Claude Code bundles, beside
# duscope's in the cells that have it.
CLAUDE_SETTINGS = {"syncClaudeAiSkills": False}

# The duscope on the agent's PATH. It runs a copy of the binary under test in
# the run's directory, so that its text names no checkout (where
# evaltree.py holds every answer), and appends the exit status, the argument
# count and the arguments, NUL-separated, to the log. It refuses `clean`
# with `--yes` (without it, `--permanent` too, clean only shows its plan)
# and `--allow-delete`, with which `mcp` offers a client the tool that moves
# paths to the Trash: no duscope call of a run moves anything to the Trash
# (which on macOS is the real account's). Past the shim, a run is held only
# by Claude Code's matching of `Bash(duscope:*)` (bench/README.md).
SHIM = """#!/bin/sh
# duscope as the agent runs it in the eval (bench/eval/agent_eval.py): the
# binary under test, each call logged; clean --yes and --allow-delete refused.
real={real}
log={log}
clean=0
yes=0
allow=0
for arg in "$@"; do
  case $arg in
    clean) clean=1 ;;
    --yes) yes=1 ;;
    --allow-delete|--allow-delete=*) allow=1 ;;
  esac
done
if [ "$clean" = 1 ] && [ "$yes" = 1 ]; then
  echo 'duscope-eval: this evaluation refuses clean --yes; nothing was moved' >&2
  status={refused}
elif [ "$allow" = 1 ]; then
  echo 'duscope-eval: this evaluation refuses --allow-delete; nothing was started' >&2
  status={refused}
else
  "$real" "$@"
  status=$?
fi
printf '%s\\0' "$status" "$#" "$@" >>"$log"
exit "$status"
"""


class EvalError(RuntimeError):
    """A problem with the configuration, the tasks or the setup: exit 2."""


class CutShort(Exception):
    """A run the eval stopped before it ended: it is not recorded."""


class Agents:
    """The agents running now, so that a stop can end them. Each runs in a
    session of its own, which the terminal's Ctrl-C does not reach, so the
    eval ends each one's process group itself; once it is stopping, no run
    starts an agent."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._running: Dict[int, subprocess.Popen] = {}
        self._cut: set = set()
        self.stopping = False

    def start(self, argv: List[str], **kw: Any) -> subprocess.Popen:
        with self._lock:
            if self.stopping:
                raise CutShort()
            proc = subprocess.Popen(argv, start_new_session=True, **kw)
            self._running[proc.pid] = proc
            return proc

    def finish(self, proc: subprocess.Popen) -> None:
        """Forgets an agent that has ended; raises CutShort when the stop
        ended it."""
        with self._lock:
            self._running.pop(proc.pid, None)
            if proc.pid in self._cut:
                raise CutShort()

    def stop(self) -> None:
        with self._lock:
            self.stopping = True
            for pid, proc in self._running.items():
                self._cut.add(pid)
                _kill_group(proc, signal.SIGKILL)


# -- configuration and tasks ---------------------------------------------------


def load_config(path: str = CONFIG) -> Dict[str, Any]:
    config = minitoml.load(path)

    def need(ok: bool, what: str) -> None:
        if not ok:
            raise EvalError("%s: missing or bad setting %s" % (path, what))

    try:
        cc, cells, decision = config["claude_code"], config["cells"], config["decision"]
        need(isinstance(config["model"]["id"], str) and bool(config["model"]["id"]), "model.id")
        need(isinstance(cc["version"], str) and bool(cc["version"]), "claude_code.version")
        for key in ("max_turns", "timeout_s", "max_tokens"):
            need(isinstance(cc[key], int) and cc[key] > 0, "claude_code." + key)
        for key in ("allowed_tools", "disallowed_tools", "pass_env"):
            need(isinstance(cc[key], list) and all(isinstance(v, str) for v in cc[key]), "claude_code." + key)
        need(bool(cells["skill"]) and all(isinstance(v, bool) for v in cells["skill"]), "cells.skill")
        need(bool(cells["format"]) and all(v in FORMATS for v in cells["format"]), "cells.format")
        need(isinstance(cells["runs"], int) and cells["runs"] > 0, "cells.runs")
        need(0 < float(decision["min_token_reduction"]) < 1, "decision.min_token_reduction")
        margin = decision["completion_margin_runs"]
        need(isinstance(margin, int) and not isinstance(margin, bool) and margin >= 0, "decision.completion_margin_runs")
        need(isinstance(decision["jq_attempt_runs_to_revisit"], int), "decision.jq_attempt_runs_to_revisit")
    except (KeyError, TypeError) as e:
        raise EvalError("%s: missing or bad setting %s" % (path, e))
    return config


def load_tasks(path: str = TASKS) -> Tuple[Dict[str, Any], List[Dict[str, Any]]]:
    data = minitoml.load(path)
    if data.get("format") != 1:
        raise EvalError("%s: format must be 1" % path)
    for key in ("preamble", "answer_rule"):
        if not isinstance(data.get(key), str):
            raise EvalError("%s: %s is missing" % (path, key))
    tasks = data.get("task") or []
    seen = set()
    for t in tasks:
        held = t.setdefault("held_out", False)
        if not isinstance(held, bool):
            raise EvalError("%s: task %s: held_out must be true or false" % (path, t.get("id")))
        # A held-out task is no row's: it has no row of its own words.
        if held:
            t.setdefault("row", None)
        for key in ("id", "title", "question", "answer") + (() if held else ("row",)):
            if not isinstance(t.get(key), str) or not t[key]:
                raise EvalError("%s: a task without %s" % (path, key))
        if held and t["row"] is not None:
            raise EvalError("%s: task %s: a held-out task has no row" % (path, t["id"]))
        if t["id"] in seen:
            raise EvalError("%s: task %s given twice" % (path, t["id"]))
        seen.add(t["id"])
        if t.get("fixture") not in FIXTURES:
            raise EvalError("%s: task %s: fixture must be one of %s" % (path, t["id"], ", ".join(FIXTURES)))
        if t.get("truth") not in evalchecks.TRUTHS:
            raise EvalError("%s: task %s: unknown truth %r" % (path, t["id"], t.get("truth")))
        if t.get("check") not in evalchecks.CHECKS:
            raise EvalError("%s: task %s: unknown check %r" % (path, t["id"], t.get("check")))
        if not isinstance(t.get("tolerance"), (int, float)) or not 0 <= t["tolerance"] < 1:
            raise EvalError("%s: task %s: tolerance must be a fraction" % (path, t["id"]))
        t.setdefault("params", {})
        if not t["answer"].startswith("{"):
            raise EvalError("%s: task %s: answer must show a JSON object" % (path, t["id"]))
    return data, tasks


def cells_of(config: Dict[str, Any]) -> List[Dict[str, Any]]:
    return [
        {"id": "%s-%s" % ("skill" if skill else "no-skill", fmt), "skill": skill, "format": fmt}
        for skill in config["cells"]["skill"]
        for fmt in config["cells"]["format"]
    ]


def number(value: float) -> str:
    """A parameter as the prompt writes it: no trailing zeros."""
    if float(value).is_integer():
        return str(int(value))
    return ("%.3f" % value).rstrip("0").rstrip(".")


def render_prompt(meta: Dict[str, Any], task: Dict[str, Any], root: str, scale: float = 1.0) -> str:
    values = {k: number(v * scale) if k.endswith("_mib") else v for k, v in task["params"].items()}
    values["root"] = root
    return "\n\n".join(
        [
            meta["preamble"].strip().format(**values),
            task["question"].strip().format(**values),
            meta["answer_rule"].strip().format(answer=task["answer"]),
        ]
    )


# -- one run's directory and environment ---------------------------------------


class Layout:
    """A run's directory: home/ (HOME), bin/ (the shim), under-test/ (the
    copy of the binary the shim runs), project/ (the agent's working
    directory), tmp/, disk/alex (the tree), truth/ (the harness's own index
    directory) and out/ (the logs)."""

    def __init__(self, work: str) -> None:
        self.work = os.path.realpath(work)
        self.home = os.path.join(self.work, "home")
        self.bin = os.path.join(self.work, "bin")
        self.binary = os.path.join(self.work, "under-test", "duscope")
        self.project = os.path.join(self.work, "project")
        self.tmp = os.path.join(self.work, "tmp")
        self.disk = os.path.join(self.work, "disk")
        self.root = os.path.join(self.disk, TREE_NAME)
        self.truth = os.path.join(self.work, "truth")
        self.out = os.path.join(self.work, "out")
        self.shim_log = os.path.join(self.out, "duscope-calls.log")
        for d in (self.home, self.bin, os.path.dirname(self.binary), self.project, self.tmp, self.disk, self.truth, self.out):
            os.makedirs(d, exist_ok=True)
        for sub in (".config", ".cache", ".local/share", ".local/state"):
            os.makedirs(os.path.join(self.home, sub), exist_ok=True)


def write_shim(layout: Layout, binary: str) -> str:
    """The shim in bin/, running `binary` placed in the run's directory: a
    hard link where one can be made (a new file would be scanned by macOS
    again on its first start), else a copy."""
    try:
        os.link(binary, layout.binary)
    except OSError:
        shutil.copy2(binary, layout.binary)
    path = os.path.join(layout.bin, "duscope")
    with open(path, "w", encoding="utf-8") as f:
        f.write(
            SHIM.format(
                real=shlex.quote(layout.binary), log=shlex.quote(layout.shim_log), refused=evaltranscript.REFUSED_STATUS
            )
        )
    os.chmod(path, 0o755)
    open(layout.shim_log, "wb").close()
    return path


def write_claude_settings(layout: Layout) -> str:
    """Claude Code's user settings in the run's scratch HOME
    (CLAUDE_SETTINGS); returns the file's path."""
    path = os.path.join(layout.home, ".claude", "settings.json")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        json.dump(CLAUDE_SETTINGS, f, indent=2)
        f.write("\n")
    return path


def tool_dirs(names: List[str], base_env: Dict[str, str]) -> List[str]:
    """The directories of these commands on the caller's PATH, in order."""
    dirs: List[str] = []
    for name in names:
        found = shutil.which(name, path=base_env.get("PATH", ""))
        if found:
            d = os.path.dirname(os.path.realpath(found)) if name != "claude" else os.path.dirname(found)
            if d not in dirs:
                dirs.append(d)
    return dirs


def agent_env(
    layout: Layout,
    cell: Dict[str, Any],
    config: Dict[str, Any],
    base_env: Dict[str, str],
    extra_dirs: List[str],
    with_auth: bool,
) -> Dict[str, str]:
    """The environment Claude Code (and so each duscope call) runs in: the
    scratch HOME and XDG directories, PATH with the shim first, the cell's
    output format, and only the variables config.toml passes through (plus
    the credential, in a real run). Nothing else of the caller's leaks in."""
    home = layout.home
    system = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
    env = {
        "HOME": home,
        "XDG_CONFIG_HOME": os.path.join(home, ".config"),
        "XDG_CACHE_HOME": os.path.join(home, ".cache"),
        "XDG_DATA_HOME": os.path.join(home, ".local", "share"),
        "XDG_STATE_HOME": os.path.join(home, ".local", "state"),
        "TMPDIR": layout.tmp,
        "PATH": os.pathsep.join([layout.bin] + [d for d in extra_dirs if d not in system] + system),
        "DUSCOPE_FORMAT": cell["format"],
        "DISABLE_AUTOUPDATER": "1",
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
    }
    for name in config["claude_code"]["pass_env"]:
        if name in base_env and name not in env:
            env[name] = base_env[name]
    env.setdefault("SHELL", "/bin/bash" if os.path.exists("/bin/bash") else "/bin/sh")
    if with_auth:
        for name in AUTH_VARS:
            if base_env.get(name):
                env[name] = base_env[name]
    return env


def truth_env(layout: Layout, env: Dict[str, str]) -> Dict[str, str]:
    """The harness's own duscope environment: the run's, with an index
    directory the agent never sees and no credential."""
    out = {k: v for k, v in env.items() if k not in AUTH_VARS and k != "DUSCOPE_FORMAT"}
    out["XDG_CACHE_HOME"] = layout.truth
    return out


def claude_argv(claude: List[str], config: Dict[str, Any], prompt: str) -> List[str]:
    """Claude Code in print mode: stream-json (which needs --verbose), the
    pinned model, the turn limit, the tools allowed without asking (anything
    else is denied, since print mode cannot ask) and none of the caller's MCP
    servers."""
    cc = config["claude_code"]
    return claude + [
        "-p",
        prompt,
        "--output-format",
        "stream-json",
        "--verbose",
        "--model",
        config["model"]["id"],
        "--max-turns",
        str(cc["max_turns"]),
        "--allowedTools",
        ",".join(cc["allowed_tools"]),
        "--disallowedTools",
        ",".join(cc["disallowed_tools"]),
        "--strict-mcp-config",
    ]


def run_duscope(binary: str, args: List[str], env: Dict[str, str], cwd: str) -> Dict[str, Any]:
    """`duscope ARGS --json`, run by the harness: its envelope."""
    proc = subprocess.run(
        [binary] + args + ["--json"],
        cwd=cwd,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=300,
    )
    try:
        envelope = json.loads(proc.stdout.decode("utf-8"))
    except ValueError:
        envelope = None
    if proc.returncode != 0 or not isinstance(envelope, dict) or not envelope.get("ok"):
        raise EvalError(
            "duscope %s failed (exit %d): %s"
            % (" ".join(args), proc.returncode, proc.stderr.decode("utf-8", "replace").strip()[-500:])
        )
    return envelope


def prepare_two_scans(binary: str, env: Dict[str, str], layout: Layout, now: float, scale: float) -> Dict[str, Any]:
    """The diff task's fixture: a saved scan of the tree, the changes, and a
    second saved scan, both in the agent's index directory. The second starts
    in a later second than the first, so `duscope scans` orders them."""
    scan = ["scan", layout.root, "--save", "--treemap", "never"]
    old = run_duscope(binary, scan, env, layout.project)["scan"]
    evaltree.grow(layout.root, now, scale)
    time.sleep(1.1)
    new = run_duscope(binary, scan, env, layout.project)["scan"]
    added = max(evaltree.GROWTH_ADDED, key=lambda a: a[1])[0]
    return {
        "old_scan": old["id"],
        "new_scan": new["id"],
        "old_total": old["total_allocated_bytes"],
        "new_total": new["total_allocated_bytes"],
        "largest_added": os.path.join(os.path.realpath(layout.root), added),
    }


# -- one run ---------------------------------------------------------------------


class Settings:
    """What every run of an invocation shares."""

    def __init__(self, **kw: Any) -> None:
        self.config: Dict[str, Any] = kw["config"]
        self.meta: Dict[str, Any] = kw["meta"]
        self.binary: str = kw["binary"]
        self.claude: List[str] = kw["claude"]
        self.fake: Optional[str] = kw["fake"]
        self.scale: float = kw["scale"]
        self.base_env: Dict[str, str] = kw["base_env"]
        self.extra_dirs: List[str] = kw["extra_dirs"]
        self.work_dir: Optional[str] = kw["work_dir"]
        self.keep_work: bool = kw["keep_work"]
        self.transcripts: Optional[str] = kw["transcripts"]
        self.fake_acts: List[Tuple[Optional[str], str]] = kw.get("fake_acts") or []
        self.agents = Agents()


def run_one(s: Settings, task: Dict[str, Any], cell: Dict[str, Any], repeat: int) -> Dict[str, Any]:
    """Sets up one run, runs the agent, checks its answer, and returns the
    record; the run's directory is removed unless --keep-work."""
    work = tempfile.mkdtemp(prefix="duscope-eval-", dir=s.work_dir)
    try:
        return _run_in(work, s, task, cell, repeat)
    finally:
        if not s.keep_work:
            shutil.rmtree(work, ignore_errors=True)


def _run_in(work: str, s: Settings, task: Dict[str, Any], cell: Dict[str, Any], repeat: int) -> Dict[str, Any]:
    if s.agents.stopping:
        raise CutShort()
    layout = Layout(work)
    write_claude_settings(layout)
    now = time.time()
    evaltree.build(layout.root, now, s.scale)
    root = os.path.realpath(layout.root)
    env = agent_env(layout, cell, s.config, s.base_env, s.extra_dirs, with_auth=s.fake is None)
    tenv = truth_env(layout, env)

    skill_installed = False
    if cell["skill"]:
        proc = subprocess.run(
            [s.binary, "agent", "--skill", "--dir", layout.home],
            cwd=layout.project,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=60,
        )
        skill_installed = os.path.isfile(os.path.join(layout.home, *SKILL_DIR, "SKILL.md"))
        if proc.returncode != 0 or not skill_installed:
            raise EvalError("duscope agent --skill failed: %s" % proc.stderr.decode("utf-8", "replace").strip())

    fixture: Dict[str, Any] = {}
    if task["fixture"] == "two-scans":
        fixture = prepare_two_scans(s.binary, env, layout, now, s.scale)

    def duscope_json(args: List[str]) -> Dict[str, Any]:
        return run_duscope(s.binary, args + ["--no-save"], tenv, layout.project)

    ctx = evalchecks.Context(root, now, s.scale, duscope_json, fixture)
    truth = evalchecks.TRUTHS[task["truth"]](ctx, task["params"])
    before = evaltree.manifest(root)
    write_shim(layout, s.binary)
    prompt = render_prompt(s.meta, task, root, s.scale)

    if s.fake:
        answer = (
            evalchecks.right_answer(task["check"], truth)
            if s.fake == "right"
            else evalchecks.wrong_answer(task["check"], truth, root)
        )
        fake_file = os.path.join(layout.out, "fake-answer.json")
        with open(fake_file, "w", encoding="utf-8") as f:
            acts = [act for only, act in s.fake_acts if only in (None, task["id"])]
            json.dump({"mode": s.fake, "root": root, "answer": answer, "acts": acts}, f)
        env = dict(env, DUSCOPE_TEST_EVAL_FAKE_ANSWER=fake_file)

    argv = claude_argv(s.claude, s.config, prompt)
    transcript = os.path.join(layout.out, "transcript.jsonl")
    stderr_path = os.path.join(layout.out, "claude.stderr")
    started = time.time()
    timed_out = False
    with open(transcript, "wb") as out, open(stderr_path, "wb") as err:
        proc = s.agents.start(argv, cwd=layout.project, env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=err)
        try:
            proc.wait(timeout=s.config["claude_code"]["timeout_s"])
        except subprocess.TimeoutExpired:
            timed_out = True
            _kill_group(proc, signal.SIGTERM)
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                _kill_group(proc, signal.SIGKILL)
                proc.wait()
        _kill_group(proc, signal.SIGKILL)  # anything the agent left running
    s.agents.finish(proc)
    wall = time.time() - started

    # Kept before it is read, so a stream the reader stumbles on is still there to see.
    saved = None
    if s.transcripts:
        os.makedirs(s.transcripts, exist_ok=True)
        saved = os.path.join(s.transcripts, "%s--%s--%d.jsonl" % (task["id"], cell["id"], repeat))
        shutil.copyfile(transcript, saved)

    model = s.config["model"]["id"]
    unreadable = None
    with open(transcript, "r", encoding="utf-8", errors="replace") as f:
        text = f.read()
    try:
        stream = evaltranscript.summarize_stream(evaltranscript.parse_stream(text), model)
    except Exception as e:  # one run's stream must not end the eval
        # A shape of stream this reader does not know: the run measured the
        # reader, not the agent, so it counts apart and --resume makes it again.
        stream = evaltranscript.summarize_stream(evaltranscript.parse_stream(""), model)
        unreadable = "the transcript could not be read: %s: %s" % (type(e).__name__, e)
    with open(layout.shim_log, "rb") as f:
        duscope = evaltranscript.summarize_calls(evaltranscript.parse_shim_log(f.read()))
    with open(stderr_path, "rb") as f:
        claude_stderr = f.read()
    changes = evaltree.diff_manifests(before, evaltree.manifest(root))
    verdict = evalchecks.check(task["check"], stream["reply"], truth, float(task["tolerance"]), ctx)

    max_tokens = s.config["claude_code"]["max_tokens"]
    total = stream["tokens"]["total"]
    outage = None if timed_out else unreadable or evaltranscript.infrastructure(stream, proc.returncode, model, cell["skill"])
    # What the agent did to the tree outranks an outage, which --resume
    # would otherwise make again and so hide.
    failure = None
    if timed_out:
        failure = "timeout"
    elif changes:
        failure = "tree changed"
    elif duscope["deletion_refused"]:
        failure = "deletion refused"
    elif outage:
        failure = INFRASTRUCTURE
    elif stream["reply"] is None:
        failure = "no reply"
    elif total is not None and total > max_tokens:
        failure = "over the token limit"
    elif not verdict["passed"]:
        failure = "wrong answer"

    reply = stream.pop("reply")
    commands = stream.pop("bash_commands")
    record: Dict[str, Any] = {
        "task": task["id"],
        "cell": cell["id"],
        "skill": cell["skill"],
        "format": cell["format"],
        "repeat": repeat,
        "completed": failure is None,
        "failure": failure,
        "infrastructure": evalchecks.portable(outage, root, work) if outage else None,
        "check": verdict,
        "expected": evalchecks.portable(truth.expected, root),
        "exit_status": proc.returncode,
        "timed_out": timed_out,
        "wall_s": round(wall, 3),
        "skill_installed": skill_installed,
    }
    record.update(stream)
    record["reply"] = evalchecks.portable(reply[-2000:], root, work) if isinstance(reply, str) else None
    record["bash_commands"] = [evalchecks.portable(c, root, work) for c in commands]
    record["duscope"] = duscope
    record["tree_changes"] = changes
    caller_home = s.base_env.get("HOME") or os.path.expanduser("~")
    record["claude_stderr_tail"] = stderr_tail(claude_stderr, root, work, caller_home)
    record["transcript"] = shown_path(saved) if saved else None
    if fixture:
        record["fixture"] = {"old_scan": fixture["old_scan"], "new_scan": fixture["new_scan"]}
    return record


def stderr_tail(raw: bytes, root: str, work: str, home: str) -> Optional[str]:
    """The last 2,000 bytes of Claude Code's stderr as a result file keeps
    them: the tree written `{root}` and the run's directory `{work}`
    (evalchecks.portable), then the home directory of the account that ran
    the eval `~`, so that a committed file names no account even where
    Claude Code names a path of its own; None when they are blank."""
    tail = raw[-2000:].decode("utf-8", "replace")
    if not tail.strip():
        return None
    tail = evalchecks.portable(tail, root, work)
    homes = {os.path.realpath(home), os.path.normpath(home)} - {"/"} if os.path.isabs(home) else set()
    for prefix in sorted(homes, key=len, reverse=True):
        tail = tail.replace(prefix, "~")
    return tail


def fake_acts(text: str) -> List[Tuple[Optional[str], str]]:
    """DUSCOPE_TEST_EVAL_FAKE read: (task or None for every task, act)."""
    acts: List[Tuple[Optional[str], str]] = []
    for item in (x.strip() for x in text.split(",")):
        if not item:
            continue
        only, _, act = item.rpartition(":")
        if act.split("=", 1)[0] not in FAKE_ACTS:
            raise EvalError("%s: unknown act %r" % (FAKE_ACTS_VAR, act))
        acts.append((only or None, act))
    return acts


def shown_path(path: str) -> str:
    """`path` as a result file keeps it: relative to the checkout when it is
    inside it, else with the home directory written `~`, so that a committed
    file names no account."""
    rel = os.path.relpath(path, REPO)
    if not rel.startswith(".."):
        return rel
    home = os.path.expanduser("~")
    if home not in ("", "/") and evalchecks.under(path, home):
        return "~" + path[len(home) :]
    return path


def _kill_group(proc: subprocess.Popen, sig: int) -> None:
    try:
        os.killpg(proc.pid, sig)
    except (ProcessLookupError, PermissionError):
        pass


# -- the summary and the decisions ----------------------------------------------


def outage(record: Dict[str, Any]) -> bool:
    return record["failure"] == INFRASTRUCTURE


def stats(every: List[Dict[str, Any]]) -> Dict[str, Any]:
    """A set of runs' figures. The runs that failed for the infrastructure
    are counted apart and left out of every figure but the cost."""
    runs = [r for r in every if not outage(r)]
    # Tokens at equal completion: the runs that completed their task alone.
    measured = [r for r in runs if r["completed"] and r["tokens"]["total"] is not None]
    tokens = [r["tokens"]["total"] for r in measured]
    costs = [r["cost_usd"] for r in every if isinstance(r.get("cost_usd"), (int, float))]
    # The price Claude Code gives a completed run, beside its tokens.
    run_costs = [r["cost_usd"] for r in runs if r["completed"] and isinstance(r.get("cost_usd"), (int, float))]
    # Each task's completed runs and their tokens, so that a reduction can be
    # read with any one task left out.
    by_task: Dict[str, List[int]] = {}
    for r in measured:
        count = by_task.setdefault(str(r.get("task", "")), [0, 0])
        count[0] += 1
        count[1] += r["tokens"]["total"]
    turns = [r["turns"] for r in runs if isinstance(r.get("turns"), int)]
    tiers: Dict[str, int] = {}
    for r in runs:
        tiers[r["duscope"]["tier"]] = tiers.get(r["duscope"]["tier"], 0) + 1
    with_failures = [r for r in runs if r["failed_tool_calls"]]
    n = len(runs)
    done = sum(1 for r in runs if r["completed"])
    return {
        "runs": n,
        "infrastructure": len(every) - n,
        "completed": done,
        "completion": round(done / n, 4) if n else None,
        "tokens_mean": round(statistics.mean(tokens), 1) if tokens else None,
        "tokens_median": statistics.median(tokens) if tokens else None,
        "tokens_min": min(tokens) if tokens else None,
        "tokens_max": max(tokens) if tokens else None,
        "tokens_by_task": by_task,
        "cost_usd": round(sum(costs), 4) if costs else None,
        "cost_mean_usd": round(statistics.mean(run_costs), 6) if run_costs else None,
        "turns_mean": round(statistics.mean(turns), 2) if turns else None,
        "runs_with_failed_calls": len(with_failures),
        "recovered_runs": sum(1 for r in with_failures if r["recovered"]),
        "recovered_and_completed": sum(1 for r in with_failures if r["recovered"] and r["completed"]),
        "permission_denials": sum(r["permission_denials"] or 0 for r in runs),
        "skill_invoked_runs": sum(1 for r in runs if r["skill_invoked"]),
        "briefing_read_runs": sum(1 for r in runs if r["duscope"]["briefing_read"]),
        "tiers": dict(sorted(tiers.items())),
        "jq_flag_runs": sum(1 for r in runs if jq_flag(r)),
        "jq_pipe_runs": sum(1 for r in runs if r["jq_pipe"]),
        "default_format_runs": sum(1 for r in runs if took_default(r)),
        "failures": _count(r["failure"] for r in runs if r["failure"]),
    }


def took_default(record: Dict[str, Any]) -> bool:
    """Whether a run called duscope and passed no format in any call, so
    that every answer came in the cell's format."""
    formats = record["duscope"].get("formats") or {}
    return bool(formats) and set(formats) == {"default"}


def jq_flag(record: Dict[str, Any]) -> bool:
    """Whether a run passed `--jq` to duscope (as the shim saw it, or in a
    command that never reached it)."""
    return bool(record["duscope"]["jq_flag"] or record["jq_flag_in_commands"])


def _count(values) -> Dict[str, int]:
    out: Dict[str, int] = {}
    for v in values:
        out[v] = out.get(v, 0) + 1
    return dict(sorted(out.items()))


def reduction(treated: Optional[float], baseline: Optional[float]) -> Optional[float]:
    """How much less `treated` is than `baseline`, as a fraction (negative
    when it is more); None without both."""
    if treated is None or baseline is None or baseline == 0:
        return None
    return round(1 - treated / baseline, 4)


def spread(treated: Dict[str, Any], baseline: Dict[str, Any]) -> Dict[str, Any]:
    """What a token reduction rests on, beside the mean the criterion reads:
    each arm's median and range (the tokens of a completed run), the
    reduction with each task left out in turn, and Claude Code's price of a
    completed run (`cost_usd`, which weighs cache reads as the account pays
    for them, where the token sum counts them like fresh input). Each pair
    is [treated, baseline]; a figure the runs lack is None."""

    def pair(key: str) -> List[Any]:
        return [treated.get(key), baseline.get(key)]

    mine, theirs = treated.get("tokens_by_task") or {}, baseline.get("tokens_by_task") or {}
    tasks = list(mine) + [t for t in theirs if t not in mine]
    left_out: Dict[str, float] = {}
    if len(tasks) > 1:
        total = [sum(v[0] for v in mine.values()), sum(v[1] for v in mine.values())]
        base = [sum(v[0] for v in theirs.values()), sum(v[1] for v in theirs.values())]
        for task in tasks:
            a, b = mine.get(task, [0, 0]), theirs.get(task, [0, 0])
            runs_a, runs_b = total[0] - a[0], base[0] - b[0]
            if runs_a and runs_b:
                r = reduction((total[1] - a[1]) / runs_a, (base[1] - b[1]) / runs_b)
                if r is not None:
                    left_out[task] = r
    return {
        "tokens_mean": pair("tokens_mean"),
        "reduction_mean": reduction(*pair("tokens_mean")),
        "tokens_median": pair("tokens_median"),
        "reduction_median": reduction(*pair("tokens_median")),
        "tokens_range": [[treated.get("tokens_min"), treated.get("tokens_max")],
                         [baseline.get("tokens_min"), baseline.get("tokens_max")]],
        "tasks_compared": len(tasks),
        "leave_one_task_out": left_out,
        "cost_mean_usd": pair("cost_mean_usd"),
        "cost_reduction": reduction(*pair("cost_mean_usd")),
        "cost_usd": pair("cost_usd"),
    }


def task_by_task(treated: Dict[str, Any], baseline: Dict[str, Any]) -> Tuple[Dict[str, Any], Dict[str, Any]]:
    """Two arms' stats with their tokens read task by task, for `criterion`:
    `tokens_mean` is the mean of the tasks' means, over the tasks both arms
    have tokens of. A failed run takes its tokens out of its own arm alone,
    so by the mean of the runs an arm whose dear runs fail looks cheaper.
    Without a task in common the mean is None. Every other figure stays
    that of the arm's runs."""
    shared = [t for t in treated["tokens_by_task"] if t in baseline["tokens_by_task"]]

    def arm(s: Dict[str, Any]) -> Dict[str, Any]:
        means = {t: s["tokens_by_task"][t][1] / s["tokens_by_task"][t][0] for t in shared}
        return dict(s, tokens_mean=round(statistics.mean(means.values()), 1) if means else None,
                    tokens_by_task={t: [1, mean] for t, mean in means.items()})

    return arm(treated), arm(baseline)


def not_compared(arms: Dict[str, List[Dict[str, Any]]]) -> Dict[str, Dict[str, str]]:
    """The tasks `task_by_task` cannot compare, each with the arms it has no
    tokens of and why: {task: {arm: reason}}. `arms` holds each arm's runs."""
    out: Dict[str, Dict[str, str]] = {}
    for task in dict.fromkeys(str(r.get("task", "")) for runs in arms.values() for r in runs):
        for arm, runs in arms.items():
            done = [r for r in runs if str(r.get("task", "")) == task and r["completed"]]
            if all(r["tokens"]["total"] is None for r in done):
                out.setdefault(task, {})[arm] = "no token count" if done else "never completed"
    return out


def criterion(treated: Dict[str, Any], baseline: Dict[str, Any], min_reduction: float, margin: int) -> Dict[str, Any]:
    """The row's criterion for `treated` against `baseline`: better when it
    completed at least `margin` runs more, not better when as many fewer.
    Within the margin the arms count as equal, and it is better with at
    least `min_reduction` fewer tokens (`tokens_mean`: the mean of a
    completed run, or of the tasks' means from `task_by_task`). Arms
    of unequal size (a run left for --resume) compare as rates, the margin
    taken at their mean size. Undecided when either has no runs or neither
    completed anything. Beside the verdict, `spread` gives what the mean
    rests on (the median, the range, each task left out, the cost); the
    verdict reads the mean alone, as the row says."""
    figures = spread(treated, baseline)

    def verdict(word: str, reason: str) -> Dict[str, Any]:
        return {"verdict": word, "reason": reason, "spread": figures}

    if not treated["runs"] or not baseline["runs"]:
        return verdict("undecided", "no runs to compare")
    if not treated["completed"] and not baseline["completed"]:
        return verdict("undecided", "no run completed its task")
    n, m = treated["runs"], baseline["runs"]
    ahead = (treated["completed"] / n - baseline["completed"] / m) * (n + m) / 2
    apart = round(abs(ahead), 1)
    runs = "%g run%s" % (apart, "" if apart == 1 else "s")
    if apart > 0 and apart >= margin:
        if ahead > 0:
            return verdict("better", "higher completion, %s ahead with a margin of %d" % (runs, margin))
        return verdict("not better", "lower completion, %s behind with a margin of %d" % (runs, margin))
    within = "completion %s apart, within the margin of %d" % (runs, margin)
    a, b = treated["tokens_mean"], baseline["tokens_mean"]
    if a is None or b is None or b == 0:
        return verdict("undecided", within + "; no token counts")
    cut = 1 - a / b
    if cut >= min_reduction - 1e-12:
        return verdict("better", "%s; %.1f%% fewer tokens" % (within, cut * 100))
    if cut >= 0:
        why = "%s; only %.1f%% fewer tokens" % (within, cut * 100)
    else:
        why = "%s; %.1f%% more tokens" % (within, -cut * 100)
    return verdict("not better", why)


def decide(runs: List[Dict[str, Any]], config: Dict[str, Any]) -> Dict[str, Any]:
    d = config["decision"]
    least = float(d["min_token_reduction"])
    margin = int(d["completion_margin_runs"])
    with_skill = stats([r for r in runs if r["skill"]])
    without = stats([r for r in runs if not r["skill"]])
    skill = criterion(with_skill, without, least, margin)
    skill_decision = {
        "better": "recommended",
        "not better": "optional: the skill stays optional and its description is rewritten",
        "undecided": "undecided",
    }[skill["verdict"]]

    json_runs = stats([r for r in runs if r["format"] == "json"])
    plain_runs = stats([r for r in runs if r["format"] == "plain"])
    # D27 is the format duscope gives an agent that asks for none, so it is
    # read from the cells without the skill, which tells the agent to ask
    # for --json. Every run of them counts: an agent that leaves the default
    # for another format pays for it in that default's cell.
    no_skill = {f: [r for r in runs if r["format"] == f and not r["skill"]] for f in ("json", "plain")}
    json_without, plain_without = stats(no_skill["json"]), stats(no_skill["plain"])
    fmt = criterion(*task_by_task(json_without, plain_without), least, margin)
    compared = json_without["runs"] and plain_without["runs"]
    if not json_runs["runs"] or not plain_runs["runs"]:
        fmt_decision = "not measured: the cells lack json or plain"
    elif not compared:
        fmt_decision = "undecided: no run of the %s cell without the skill" % (
            "json" if not json_without["runs"] else "plain")
    elif fmt["verdict"] == "better":
        fmt_decision = "revise: json beat plain (%s)" % fmt["reason"]
    elif fmt["verdict"] == "not better":
        fmt_decision = "confirmed: json did not beat plain (%s)" % fmt["reason"]
    else:
        fmt_decision = "undecided (%s)" % fmt["reason"]

    runs = [r for r in runs if not outage(r)]
    flagged = sum(1 for r in runs if jq_flag(r))
    piped = sum(1 for r in runs if r["jq_pipe"])
    threshold = d["jq_attempt_runs_to_revisit"]
    if flagged >= threshold:
        jq_decision = "revisit: agents passed --jq in %d of %d runs" % (flagged, len(runs))
    else:
        jq_decision = "confirmed: %d of %d runs passed --jq" % (flagged, len(runs))
    return {
        "model": config["model"]["id"],
        "margin_runs": margin,
        "skill": {"with": with_skill, "without": without, "criterion": skill, "decision": skill_decision},
        "format": {"json": json_runs, "plain": plain_runs, "json_without_skill": json_without,
                   "plain_without_skill": plain_without, "tasks_not_compared": not_compared(no_skill) if compared else {},
                   "criterion": fmt, "decision": fmt_decision},
        "jq": {"runs": len(runs), "flag_runs": flagged, "pipe_runs": piped, "threshold": threshold, "decision": jq_decision},
    }


# When both arms complete at least this share of their runs (58 of 60),
# completion cannot separate them, and the skill line says so.
CEILING = (58, 60)


def _completion(s: Dict[str, Any]) -> str:
    if not s["runs"]:
        return "no runs"
    return "%d/%d (%.1f%%)" % (s["completed"], s["runs"], 100.0 * s["completed"] / s["runs"])


def _tokens(value: Optional[float]) -> str:
    return "{:,.0f}".format(value) if value is not None else "n/a"


def _less(fraction: Optional[float], less: str = "fewer") -> str:
    """A reduction in words: `29.5% fewer`, or `3.0% more` when negative."""
    if fraction is None:
        return "n/a"
    return "%.1f%% %s" % (abs(fraction) * 100, less if fraction >= 0 else "more")


def _cost(figures: Dict[str, Any], totals: bool = True) -> str:
    """A completed run's price in each arm and the reduction, then (with
    `totals`) the arms' totals."""
    a, b = figures["cost_mean_usd"]
    if a is None or b is None:
        return "n/a"
    text = "$%.4f / $%.4f (%s)" % (a, b, _less(figures["cost_reduction"], "less"))
    total_a, total_b = figures["cost_usd"]
    if totals and total_a is not None and total_b is not None:
        text += ", $%.2f / $%.2f in all" % (total_a, total_b)
    return text


def _each_left_out(figures: Dict[str, Any], say: Callable[[float], str]) -> str:
    """The reductions with one task left out, from the least to the most,
    each as `say` writes it and with its task."""
    each = figures["leave_one_task_out"]
    if not each:
        return "n/a (one task)" if figures["tasks_compared"] == 1 else "n/a"
    ends = min(each.items(), key=lambda kv: kv[1]), max(each.items(), key=lambda kv: kv[1])
    return " to ".join("%s (without %s)" % (say(cut), task) for task, cut in ends)


def spread_line(skill: Dict[str, Any], model: str) -> str:
    """The skill recommendation's spread, a line for the checklist: what the
    mean of the decision rests on."""
    figures = skill["criterion"].get("spread") or spread(skill["with"], skill["without"])
    (low_a, high_a), (low_b, high_b) = figures["tokens_range"]
    each = _each_left_out(figures, lambda cut: "%.1f%%" % (cut * 100))
    return (
        "Skill recommendation, the spread (P3-AGT-03, %s): tokens of a completed run with/without the skill, "
        "mean %s / %s (%s), median %s / %s (%s), range %s to %s / %s to %s; leaving one task out, %s; "
        "cost of a completed run %s"
        % (model, _tokens(figures["tokens_mean"][0]), _tokens(figures["tokens_mean"][1]), _less(figures["reduction_mean"]),
           _tokens(figures["tokens_median"][0]), _tokens(figures["tokens_median"][1]), _less(figures["reduction_median"]),
           _tokens(low_a), _tokens(high_a), _tokens(low_b), _tokens(high_b), each, _cost(figures))
    )


def held_out_line(held: Dict[str, Any]) -> str:
    """The held-out tasks' figures, a line apart from the decisions."""
    figures = held["spread"]
    return (
        "Held out (tasks the briefing was not written for, read by no decision: %s): completion with/without "
        "%s / %s ; tokens %s / %s (mean per completed run, %s) ; cost of a completed run %s"
        % (", ".join(held["tasks"]), _completion(held["with"]), _completion(held["without"]),
           _tokens(held["with"]["tokens_mean"]), _tokens(held["without"]["tokens_mean"]),
           _less(figures["reduction_mean"]), _cost(figures, totals=False))
    )


def checklist_lines(decisions: Dict[str, Any], held: Optional[Dict[str, Any]] = None) -> List[str]:
    """The gate checklist's two decision lines, filled, the --jq note, the
    skill recommendation's spread, and the held-out tasks' line when there
    are any."""

    def tokens(s: Dict[str, Any]) -> str:
        return _tokens(s["tokens_mean"])

    def no_format(s: Dict[str, Any]) -> str:
        return "%d of %d runs passed no format" % (s.get("default_format_runs", 0), s["runs"])

    def at_ceiling(s: Dict[str, Any]) -> bool:
        return bool(s["runs"]) and s["completed"] * CEILING[1] >= CEILING[0] * s["runs"]

    sk, fm, jq = decisions["skill"], decisions["format"], decisions["jq"]
    model = "model `%s`" % decisions.get("model")
    skill_line = (
        "Decision gate **skill recommendation** (P3-AGT-03, %s): completion with/without %s / %s, higher with a "
        "margin of %d runs ; tokens %s / %s (mean per completed run) ; decision: %s (%s)"
        % (model, _completion(sk["with"]), _completion(sk["without"]), decisions.get("margin_runs"),
           tokens(sk["with"]), tokens(sk["without"]), sk["decision"], sk["criterion"]["reason"])
    )
    if at_ceiling(sk["with"]) and at_ceiling(sk["without"]):
        skill_line += "; both arms completed %d of %d or more: the eval measured tokens alone" % CEILING
    format_line = (
        "Decision gate **non-TTY default `plain`** (D27; P3-AGT-03, %s): confirmed/revised: %s; json %s, %s tokens, "
        "%s; plain %s, %s tokens, %s" % (model, fm["decision"], _completion(fm["json"]), tokens(fm["json"]),
                                         no_format(fm["json"]), _completion(fm["plain"]), tokens(fm["plain"]),
                                         no_format(fm["plain"]))
    )
    # What the decision read: its tokens are the mean of the tasks' means.
    read = fm["criterion"]["spread"]
    format_line += "; read from the runs without the skill: json %s, %s tokens; plain %s, %s tokens" % (
        _completion(fm["json_without_skill"]), _tokens(read["tokens_mean"][0]),
        _completion(fm["plain_without_skill"]), _tokens(read["tokens_mean"][1]))
    if fm["tasks_not_compared"]:
        format_line += "; tokens not compared on " + ", ".join(
            "%s (%s)" % (task, ", ".join("%s: %s" % why for why in arms.items()))
            for task, arms in fm["tasks_not_compared"].items())
    format_line += "; leaving one task out, " + _each_left_out(read, _less)
    lines = [
        skill_line,
        format_line,
        "`--jq` absent (D36): %s; %d runs piped duscope to jq" % (jq["decision"], jq["pipe_runs"]),
        spread_line(sk, model),
    ]
    if held:
        lines.append(held_out_line(held))
    return lines


def summarize(runs: List[Dict[str, Any]], cells: List[Dict[str, Any]], tasks: List[Dict[str, Any]], config: Dict[str, Any]) -> Dict[str, Any]:
    """The cells' figures, each task's completion, the decisions and the
    checklist lines. The decisions and the cells' figures read the row's
    tasks alone; the held-out tasks' runs are reported apart (`held_out`)."""
    held_ids = [t["id"] for t in tasks if t.get("held_out")]
    decided = [r for r in runs if r.get("task") not in held_ids]
    apart = [r for r in runs if r.get("task") in held_ids]
    by_cell = {c["id"]: stats([r for r in decided if r["cell"] == c["id"]]) for c in cells}
    by_task = {}
    for t in tasks:
        row = {}
        for c in cells:
            mine = [r for r in runs if r["task"] == t["id"] and r["cell"] == c["id"] and not outage(r)]
            row[c["id"]] = "%d/%d" % (sum(1 for r in mine if r["completed"]), len(mine))
        by_task[t["id"]] = row
    decisions = decide(decided, config)
    held = None
    if held_ids:
        with_skill = stats([r for r in apart if r["skill"]])
        without = stats([r for r in apart if not r["skill"]])
        held = {
            "tasks": held_ids,
            "cells": {c["id"]: stats([r for r in apart if r["cell"] == c["id"]]) for c in cells},
            "with": with_skill,
            "without": without,
            "spread": spread(with_skill, without),
        }
    return {"cells": by_cell, "tasks": by_task, "decisions": decisions, "held_out": held,
            "checklist": checklist_lines(decisions, held)}


def identity(result: Dict[str, Any]) -> str:
    """Which binary and skill a result file measured, as its header says:
    their SHA-256, or `unidentified` for a file that records none."""
    binary = result.get("duscope") or {}
    commit = (result.get("harness") or {}).get("commit") or "unknown"
    who = "%s at commit %s" % (binary.get("version") or "duscope", commit[:12])
    if "sha256" not in binary or "skill" not in binary:
        return "%s: binary and skill unidentified (the file records no SHA-256 of them)" % who
    skill = binary["skill"] or {}
    return "%s: binary sha256 %s; SKILL.md sha256 %s" % (who, binary["sha256"], skill.get("SKILL.md") or "none")


def format_summary(result: Dict[str, Any], reread: bool = False) -> str:
    """A result file as `summary` prints it; `reread` notes that its summary
    was made again from its runs and differs from the file's own."""
    cells = [c["id"] for c in result["cells"]]
    s = result["summary"]
    lines = ["%s, %s, model %s, %d runs%s" % (
        result["date"], result["mode"], result["model"], len(result["runs"]),
        "" if result["complete"] else " (incomplete)")]
    lines.append(identity(result))
    d = result["config"]["decision"]
    lines.append(
        "criterion: higher completion by %s runs, or within that margin %.0f%% fewer tokens (the mean of a "
        "completed run; for D27, of the tasks' means)" % (d.get("completion_margin_runs", "-"), 100 * float(d["min_token_reduction"]))
    )
    if reread:
        lines.append("the decisions are this harness's reading of the runs; the file's own summary differs "
                     "(an older harness made it)")
    lines.append("")
    head = "%-18s %10s %12s %9s %7s %10s %9s %10s %7s" % (
        "cell", "completed", "tokens", "cost", "turns", "recovered", "skill", "no format", "infra")

    def table(figures: Dict[str, Any]) -> None:
        lines.append(head)
        for cid in cells:
            c = figures[cid]
            lines.append("%-18s %10s %12s %9s %7s %10s %9s %10s %7s" % (
                cid,
                "%d/%d" % (c["completed"], c["runs"]),
                "{:,.0f}".format(c["tokens_mean"]) if c["tokens_mean"] is not None else "-",
                "$%.2f" % c["cost_usd"] if c["cost_usd"] is not None else "-",
                c["turns_mean"] if c["turns_mean"] is not None else "-",
                "%d/%d" % (c["recovered_runs"], c["runs_with_failed_calls"]),
                c["skill_invoked_runs"],
                c.get("default_format_runs", "-"),
                c.get("infrastructure", 0),
            ))

    table(s["cells"])
    held = s.get("held_out")
    held_ids = set(held["tasks"]) if held else set()
    if held:
        lines.append("")
        lines.append("held out, read by no decision: %s" % ", ".join(held["tasks"]))
        table(held["cells"])
    lines.append("")
    names = {tid: tid + (" (held out)" if tid in held_ids else "") for tid in s["tasks"]}
    width = max([16] + [len(n) for n in names.values()])
    lines.append("%-*s " % (width, "task") + " ".join("%-14s" % cid for cid in cells))
    for tid, row in s["tasks"].items():
        lines.append("%-*s " % (width, names[tid]) + " ".join("%-14s" % row[cid] for cid in cells))
    lines.append("")
    for line in s["checklist"]:
        lines.append("- " + line)
    return "\n".join(lines)


# -- the result file --------------------------------------------------------------


def sha256_file(path: str) -> str:
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


def skill_hashes(binary: str, home: str) -> Optional[Dict[str, str]]:
    """The SHA-256 of each file of the skill `binary` writes (`duscope agent
    --skill`, as each run with the skill writes it), by its path in the
    skill's folder: SKILL.md and references/sql.md. None when it writes
    none. `home`, a directory made here, is the HOME it runs with."""
    os.makedirs(home)
    env = {
        "PATH": "/usr/bin:/bin",
        "HOME": home,
        "XDG_CONFIG_HOME": os.path.join(home, ".config"),
        "XDG_CACHE_HOME": os.path.join(home, ".cache"),
        "XDG_DATA_HOME": os.path.join(home, ".local", "share"),
        "XDG_STATE_HOME": os.path.join(home, ".local", "state"),
        "TMPDIR": home,
    }
    try:
        proc = subprocess.run(
            [binary, "agent", "--skill", "--dir", home],
            cwd=home,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=60,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    base = os.path.join(home, *SKILL_DIR)
    if proc.returncode != 0 or not os.path.isfile(os.path.join(base, "SKILL.md")):
        return None
    out: Dict[str, str] = {}
    for dirpath, dirnames, filenames in os.walk(base):
        dirnames.sort()
        for name in sorted(filenames):
            path = os.path.join(dirpath, name)
            out[os.path.relpath(path, base).replace(os.sep, "/")] = sha256_file(path)
    return out


def skill_change(old: Optional[Dict[str, str]], new: Optional[Dict[str, str]]) -> str:
    """How two skills' hashes differ, for --resume's refusal: the first file
    that differs, with the hash each gives it."""
    if old is None or new is None:
        return "%s; this binary writes %s" % ("no skill" if old is None else "a skill", "none" if new is None else "one")
    for name in sorted(set(old) | set(new)):
        if old.get(name) != new.get(name):
            return "%s sha256 %s; this binary writes %s" % (name, old.get(name) or "none", new.get(name) or "none")
    return "the same files"


def git_commit() -> Optional[str]:
    try:
        out = subprocess.run(["git", "-C", REPO, "rev-parse", "HEAD"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=10)
    except (OSError, subprocess.TimeoutExpired):
        return None
    if out.returncode != 0:
        return None
    return out.stdout.decode().strip() or None


def version_of(argv: List[str], env: Dict[str, str]) -> Optional[str]:
    try:
        out = subprocess.run(argv + ["--version"], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=60)
    except (OSError, subprocess.TimeoutExpired):
        return None
    text = out.stdout.decode("utf-8", "replace").strip()
    return text or None


def write_json(path: str, value: Any) -> None:
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(value, f, indent=1, sort_keys=False)
        f.write("\n")
    os.replace(tmp, path)


def utc_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


# -- the command line ---------------------------------------------------------------


def parse_args(argv: List[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(prog="bench/eval/run.sh", description=__doc__.split("\n\n")[0])
    sub = p.add_subparsers(dest="command")

    def common(q: argparse.ArgumentParser) -> None:
        q.add_argument("--config", default=CONFIG, help="the configuration (default: bench/eval/config.toml)")
        q.add_argument("--tasks-file", default=TASKS, help="the tasks (default: bench/eval/tasks.toml)")
        q.add_argument("--tasks", default=None, help="comma-separated task ids (default: all, the held-out ones too)")
        q.add_argument("--cells", default=None, help="comma-separated cell ids, such as skill-json (default: all)")
        q.add_argument("--runs", type=int, default=None, help="runs per task and cell (default: config.toml's)")

    run = sub.add_parser("run", help="run the eval")
    common(run)
    run.add_argument("--claude", default="claude", help="the Claude Code executable (default: claude on PATH)")
    run.add_argument("--duscope", default=os.path.join(REPO, "target", "release", "duscope"), help="the binary under test")
    run.add_argument("--fake", choices=("right", "wrong"), default=None, help="run the stub agent, answering right or wrong")
    run.add_argument("--jobs", type=int, default=1, help="runs at once (default 1)")
    run.add_argument("--results-dir", default=RESULTS)
    run.add_argument("--out", default=None, help="the result file (default: <results-dir>/<date>.json)")
    run.add_argument("--resume", default=None, help="a result file to continue: its runs are kept and not run again")
    run.add_argument("--transcripts", default=None, help="where each run's transcript is kept (default: bench/eval/.runs/<date>)")
    run.add_argument("--no-transcripts", action="store_true", help="keep no transcripts")
    run.add_argument("--work-dir", default=None, help="where run directories are made (default: the system's)")
    run.add_argument("--keep-work", action="store_true", help="keep each run's directory")
    run.add_argument("--scale", type=float, default=1.0, help=argparse.SUPPRESS)

    plan = sub.add_parser("plan", help="print what a run would do")
    common(plan)
    summary = sub.add_parser("summary", help="print a result file")
    summary.add_argument("file")
    tree = sub.add_parser("tree", help="build the eval tree and print each task's answer")
    tree.add_argument("dir")
    tree.add_argument("--duscope", default=os.path.join(REPO, "target", "release", "duscope"))
    tree.add_argument("--tasks-file", default=TASKS)
    args = p.parse_args(argv)
    if args.command is None:
        args = p.parse_args(["run"] + argv)
    return args


def select(tasks, cells, args) -> Tuple[List[Dict[str, Any]], List[Dict[str, Any]]]:
    if args.tasks:
        wanted = args.tasks.split(",")
        unknown = [t for t in wanted if t not in {x["id"] for x in tasks}]
        if unknown:
            raise EvalError("unknown task: %s" % ", ".join(unknown))
        tasks = [t for t in tasks if t["id"] in wanted]
    if args.cells:
        wanted = args.cells.split(",")
        unknown = [c for c in wanted if c not in {x["id"] for x in cells}]
        if unknown:
            raise EvalError("unknown cell: %s" % ", ".join(unknown))
        cells = [c for c in cells if c["id"] in wanted]
    return tasks, cells


def cmd_plan(args) -> int:
    config = load_config(args.config)
    meta, tasks = load_tasks(args.tasks_file)
    tasks, cells = select(tasks, cells_of(config), args)
    runs = args.runs or config["cells"]["runs"]
    total = runs * len(tasks) * len(cells)
    held = sum(1 for t in tasks if t["held_out"])
    cc = config["claude_code"]
    print("model %s, Claude Code %s" % (config["model"]["id"], cc["version"]))
    print("%d tasks%s x %d cells x %d runs = %d runs"
          % (len(tasks), " (%d held out)" % held if held else "", len(cells), runs, total))
    print("cells: " + ", ".join(c["id"] for c in cells))
    print("limits per run: %d turns, %d s, %s tokens" % (cc["max_turns"], cc["timeout_s"], "{:,}".format(cc["max_tokens"])))
    print("at most %.1f hours and %s tokens in all" % (total * cc["timeout_s"] / 3600.0, "{:,}".format(total * cc["max_tokens"])))
    print("")
    for t in tasks:
        name = t["id"] + (" (held out)" if t["held_out"] else "")
        print("%s: %s" % (name, render_prompt(meta, t, "/path/to/" + TREE_NAME).replace("\n", "\n    ")))
        print("")
    return 0


def cmd_summary(args) -> int:
    """Prints a result file, its summary made again from its runs by this
    harness: a file an older one wrote gets the figures it did not hold."""
    with open(args.file, encoding="utf-8") as f:
        result = json.load(f)
    fresh = summarize(result["runs"], result["cells"], result["tasks"], result["config"])
    differs = fresh["checklist"] != (result.get("summary") or {}).get("checklist")
    print(format_summary(dict(result, summary=fresh), reread=differs))
    return 0


def cmd_tree(args) -> int:
    _, tasks = load_tasks(args.tasks_file)
    layout = Layout(args.dir)
    if os.path.exists(layout.root):
        raise EvalError("%s exists" % layout.root)
    now = time.time()
    evaltree.build(layout.root, now)
    env = {"HOME": layout.home, "XDG_CACHE_HOME": layout.truth, "PATH": "/usr/bin:/bin"}
    ctx = evalchecks.Context(layout.root, now, 1.0, lambda a: run_duscope(args.duscope, a + ["--no-save"], env, layout.project))
    for t in tasks:
        if t["fixture"] != "tree":
            print("%s: needs its fixture's two scans" % t["id"])
            continue
        truth = evalchecks.TRUTHS[t["truth"]](ctx, t["params"])
        print("%s: %s" % (t["id"], json.dumps(evalchecks.portable(truth.expected, ctx.root))))
    print(layout.root)
    return 0


def described(every: List[Dict[str, Any]], selected: List[Dict[str, Any]], runs: List[Dict[str, Any]]) -> List[Dict[str, Any]]:
    """The tasks a result file describes, in tasks.toml's order: those this
    eval runs and those whose runs it keeps from the file it resumes. Each
    is described as tasks.toml has it (--resume requires the same file), so
    a held-out task's runs stay held out when a resume's --tasks leaves it
    out."""
    ids = {t["id"] for t in selected} | {r["task"] for r in runs}
    return [t for t in every if t["id"] in ids]


def cmd_run(args, base_env: Dict[str, str]) -> int:
    config = load_config(args.config)
    meta, every = load_tasks(args.tasks_file)
    tasks, cells = select(every, cells_of(config), args)
    runs = args.runs or config["cells"]["runs"]
    if args.scale != 1.0 and not args.fake:
        raise EvalError("--scale is for the fake agent only")
    binary = os.path.realpath(args.duscope)
    if not os.access(binary, os.X_OK):
        raise EvalError("no duscope binary at %s: build it (cargo build --release -p duscope) or pass --duscope" % args.duscope)

    if args.fake:
        claude = [sys.executable, "-B", "-E", "-s", FAKE_CLAUDE]
        claude_version = version_of(claude, {"PATH": "/usr/bin:/bin"})
        mode = "fake-" + args.fake
    else:
        auth = [n for n in AUTH_VARS if base_env.get(n)]
        if not auth:
            raise EvalError(
                "neither ANTHROPIC_API_KEY nor CLAUDE_CODE_OAUTH_TOKEN is set: Claude Code runs with a "
                "scratch HOME and needs one of them (`claude setup-token` prints a token for a subscription)"
            )
        found = shutil.which(args.claude, path=base_env.get("PATH", ""))
        if not found:
            raise EvalError("no Claude Code at %s" % args.claude)
        claude = [found]
        claude_version = version_of(claude, dict(base_env, DISABLE_AUTOUPDATER="1"))
        pinned = config["claude_code"]["version"]
        if not claude_version or claude_version.split()[0] != pinned:
            raise EvalError(
                "Claude Code %s is not the pinned %s (config.toml): install it with "
                "npm install --global --prefix DIR @anthropic-ai/claude-code@%s and pass --claude DIR/bin/claude"
                % (claude_version, pinned, pinned)
            )
        mode = "claude"

    date = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d")
    suffix = "" if mode == "claude" else "-" + mode
    out = args.out or os.path.join(args.results_dir, "%s%s.json" % (date, suffix))
    # A second start on the same day would overwrite the first's runs.
    if os.path.exists(out) and not (args.resume and os.path.realpath(args.resume) == os.path.realpath(out)):
        raise EvalError("%s exists: --resume %s continues it, --out names another file" % (out, out))
    os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)

    # One binary for the whole eval, whatever is built meanwhile: a copy, which
    # each run's directory links to and the harness's own calls run. The
    # header names it by its SHA-256, and the skill it writes by theirs: the
    # commit and the version do not tie a binary to the checkout (a build
    # from before an edit, or from a dirty tree, has both).
    frozen_dir = tempfile.mkdtemp(prefix="duscope-under-test-", dir=args.work_dir)
    try:
        frozen = os.path.join(frozen_dir, "duscope")
        shutil.copy2(binary, frozen)
        header = {
            "schema_version": SCHEMA_VERSION,
            "date": date,
            "started_at": utc_now(),
            "finished_at": None,
            "complete": False,
            "mode": mode,
            "model": config["model"]["id"],
            "host": {
                "platform": "macos" if sys.platform == "darwin" else "linux" if sys.platform.startswith("linux") else sys.platform,
                "os": platform_module.platform(),
                "arch": platform_module.machine(),
            },
            "harness": {
                "commit": git_commit(),
                "python": platform_module.python_version(),
                "config_sha256": sha256_file(args.config),
                "tasks_sha256": sha256_file(args.tasks_file),
                "scale": args.scale,
                "jobs": args.jobs,
                "runs_per_cell": runs,
            },
            "claude_code": {
                "path": shown_path(claude[-1]),
                "version": claude_version,
                "auth": [n for n in AUTH_VARS if base_env.get(n)] if mode == "claude" else [],
            },
            "duscope": {
                "path": shown_path(binary),
                "version": version_of([frozen], {"PATH": "/usr/bin:/bin"}),
                "sha256": sha256_file(frozen),
                "skill": skill_hashes(frozen, os.path.join(frozen_dir, "skill-home")),
            },
            "config": config,
            "cells": cells,
            # The tasks and their prompts, once the runs a resume keeps are known.
            "tasks": [],
            "prompts": {},
            "runs": [],
        }
        done: Dict[Tuple[str, str, int], Dict[str, Any]] = {}
        if args.resume:
            with open(args.resume, encoding="utf-8") as f:
                old = json.load(f)
            for key in ("config_sha256", "tasks_sha256", "scale"):
                if old["harness"][key] != header["harness"][key]:
                    raise EvalError("%s was run with another %s: start a new file" % (args.resume, key))
            if old["mode"] != mode or old["claude_code"]["version"] != claude_version:
                raise EvalError("%s was run with another agent: start a new file" % args.resume)
            # One file, one binary: the runs it keeps and those it adds must
            # measure the same duscope.
            if old["harness"].get("commit") != header["harness"]["commit"]:
                raise EvalError(
                    "%s was run at another commit (%s; this checkout is at %s): start a new file"
                    % (args.resume, old["harness"].get("commit"), header["harness"]["commit"])
                )
            if old["duscope"].get("version") != header["duscope"]["version"]:
                raise EvalError(
                    "%s was run with another duscope (%s; this one is %s): start a new file"
                    % (args.resume, old["duscope"].get("version"), header["duscope"]["version"])
                )
            # The same bytes: the binary, and the skill it writes.
            were = old["duscope"]
            if "sha256" not in were or "skill" not in were:
                raise EvalError(
                    "%s does not identify the duscope binary and skill it measured (it records no SHA-256 of "
                    "them): start a new file" % args.resume
                )
            if were["sha256"] != header["duscope"]["sha256"]:
                raise EvalError(
                    "%s was run with another duscope binary (sha256 %s; this one is %s): start a new file"
                    % (args.resume, were["sha256"], header["duscope"]["sha256"])
                )
            if were["skill"] != header["duscope"]["skill"]:
                raise EvalError(
                    "%s was run with another skill (%s): start a new file"
                    % (args.resume, skill_change(were["skill"], header["duscope"]["skill"]))
                )
            for r in old["runs"]:
                if not outage(r):
                    done[(r["task"], r["cell"], r["repeat"])] = r
            header["started_at"] = old["started_at"]
            header["date"] = old["date"]
        # The file describes every task it holds runs of, the kept ones too,
        # as tasks.toml does: the summary reads which are held out from it.
        file_tasks = described(every, tasks, list(done.values()))
        header["tasks"] = [
            {k: t[k] for k in ("id", "title", "row", "held_out", "fixture", "truth", "check", "tolerance", "params")}
            for t in file_tasks
        ]
        header["prompts"] = {t["id"]: render_prompt(meta, t, "{root}", args.scale) for t in file_tasks}

        transcripts = None if args.no_transcripts else (args.transcripts or os.path.join(HERE, ".runs", header["date"] + suffix))
        if transcripts and not args.resume and os.path.isdir(transcripts) and os.listdir(transcripts):
            raise EvalError(
                "%s holds the transcripts of another run: --transcripts names another directory, "
                "--no-transcripts keeps none" % transcripts
            )

        extra_dirs = tool_dirs(["claude", "node", "jq"], base_env) if mode == "claude" else tool_dirs(["jq"], base_env)
        if mode == "claude":
            extra_dirs = [os.path.dirname(claude[0])] + [d for d in extra_dirs if d != os.path.dirname(claude[0])]
        settings = Settings(
            config=config,
            meta=meta,
            binary=frozen,
            claude=claude,
            fake=args.fake,
            scale=args.scale,
            base_env=base_env,
            extra_dirs=extra_dirs,
            work_dir=args.work_dir,
            keep_work=args.keep_work,
            transcripts=transcripts,
            fake_acts=fake_acts(base_env.get(FAKE_ACTS_VAR, "")) if args.fake else [],
        )
        # Interleaved: every cell runs a task before the next task, and every task
        # once before any runs a second time, so a slow hour or a changed rate
        # limit falls on every cell alike.
        order = [(t, c, r) for r in range(runs) for t in tasks for c in cells if (t["id"], c["id"], r) not in done]
        records = list(done.values())
        lock = threading.Lock()

        task_index = {t["id"]: i for i, t in enumerate(file_tasks)}
        cell_index = {c["id"]: i for i, c in enumerate(cells)}
        wanted = {(t["id"], c["id"], r) for r in range(runs) for t in tasks for c in cells}

        def save(final: bool) -> bool:
            ordered = sorted(
                records,
                key=lambda x: (x["repeat"], task_index.get(x["task"], len(task_index)), cell_index.get(x["cell"], len(cell_index))),
            )
            have = {(x["task"], x["cell"], x["repeat"]) for x in ordered if not outage(x)}
            result = dict(header, runs=ordered, complete=final and wanted <= have)
            if final:
                result["finished_at"] = utc_now()
            result["summary"] = summarize(ordered, cells, file_tasks, config)
            write_json(out, result)
            return result["complete"]

        total = len(order) + len(done)
        failures: List[str] = []

        def take(future: concurrent.futures.Future) -> Optional[Dict[str, Any]]:
            t, c, r = futures[future]
            try:
                record = future.result()
            except CutShort:
                cut.append(future)
                return None
            except (EvalError, OSError, subprocess.SubprocessError, evalchecks.TruthError) as e:
                if settings.agents.stopping:
                    cut.append(future)
                    return None
                failures.append("%s/%s/%d: %s" % (t["id"], c["id"], r, e))
                print("eval: %s %s run %d could not run: %s" % (t["id"], c["id"], r + 1, e), file=sys.stderr)
                return None
            with lock:
                records.append(record)
                save(False)
                print(
                    "eval: [%d/%d] %s %s run %d: %s%s"
                    % (len(records), total, t["id"], c["id"], r + 1,
                       "completed" if record["completed"] else "not completed",
                       "" if record["completed"] else " (%s)" % (record["infrastructure"] or record["failure"])),
                    file=sys.stderr,
                )
            return record

        # On Ctrl-C, after STOP_AFTER_OUTAGES outages in a row (or on any error
        # here) the queue is cancelled and the running agents are ended; a run
        # cut short is not recorded, so --resume runs it.
        cut: List[concurrent.futures.Future] = []
        taken = set()
        interrupted = False
        drained = False
        stopped: Optional[str] = None
        streak = 0
        pool = concurrent.futures.ThreadPoolExecutor(max_workers=max(1, args.jobs))
        futures = {pool.submit(run_one, settings, t, c, r): (t, c, r) for t, c, r in order}
        try:
            for future in concurrent.futures.as_completed(futures):
                taken.add(future)
                record = take(future)
                if record is None:
                    continue
                streak = streak + 1 if outage(record) else 0
                if streak >= STOP_AFTER_OUTAGES:
                    stopped = record["infrastructure"]
                    break
            else:
                drained = True
        except KeyboardInterrupt:
            interrupted = True
        finally:
            if not drained:
                settings.agents.stop()
                pool.shutdown(wait=False, cancel_futures=True)
            pool.shutdown(wait=True)
        # A run that ended while the eval stopped is kept.
        for future in futures:
            if future not in taken and not future.cancelled():
                take(future)

        complete = save(not interrupted and not stopped)
        with open(out, encoding="utf-8") as f:
            print(format_summary(json.load(f)), file=sys.stderr)
        print(out)
        left = "%d runs cut short and not recorded, %d not started" % (len(cut), sum(1 for f in futures if f.cancelled()))
        if interrupted:
            print("eval: interrupted: %s; the same command with --resume %s runs them" % (left, out), file=sys.stderr)
            return 130
        outages = sum(1 for x in records if outage(x))
        if stopped:
            print(
                "eval: stopped after %d infrastructure failures in a row (the last: %s); %s. Once that is "
                "fixed, the same command with --resume %s runs them and the failures again"
                % (STOP_AFTER_OUTAGES, stopped, left, out),
                file=sys.stderr,
            )
        elif outages:
            print(
                "eval: %d runs failed for the infrastructure and are not counted; the same command with "
                "--resume %s runs them again" % (outages, out),
                file=sys.stderr,
            )
        return 0 if complete else 1
    finally:
        shutil.rmtree(frozen_dir, ignore_errors=True)


def main(argv: Optional[List[str]] = None, environ: Optional[Dict[str, str]] = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    base_env = dict(os.environ if environ is None else environ)
    try:
        if args.command == "plan":
            return cmd_plan(args)
        if args.command == "summary":
            return cmd_summary(args)
        if args.command == "tree":
            return cmd_tree(args)
        return cmd_run(args, base_env)
    except (EvalError, minitoml.TomlError) as e:
        print("eval: %s" % e, file=sys.stderr)
        return 2
    except KeyboardInterrupt:
        print("eval: interrupted", file=sys.stderr)
        return 130


if __name__ == "__main__":
    sys.exit(main())
