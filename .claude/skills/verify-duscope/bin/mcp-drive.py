#!/usr/bin/python3 -I
"""mcp-drive.py: drive `duscope mcp` over stdio, as an MCP client does.

    mcp-drive.py ROOT NAME [--timeout 60] [--call TOOL ARGS_JSON | --call-error TOOL ARGS_JSON CODE] ...
                 -- BIN mcp --roots TREE [FLAG ...]

Runs `env.sh run ROOT BIN mcp ...` (the run's cleared environment) with pipes, and sends, one
newline-framed JSON-RPC message a line, each waiting for its answer by id:
    id 1   initialize (protocol 2025-11-25), then notifications/initialized
    id 2   tools/list
    id 3…  tools/call, one per --call or --call-error, in the order given: TOOL with ARGS_JSON as
           its arguments, where @TREE@ stands for the run's tree (ROOT/work/tree), written as a
           JSON string's text. A --call must answer isError false; a --call-error must answer
           isError true with error.code CODE (an expected refusal).
Then it closes stdin and waits for the server to end.

The command passes gate.py first, as every driver's does, and runs only if it holds: it starts with
the duscope binary (no `env NAME=VALUE` in front: the run's variables are its whole environment);
it is the server (`mcp`) with `--roots` the run's tree alone, every path argument inside the tree
as written and resolved whole; and with `--allow-delete`, BIN is a debug build (`env.sh debug`),
the only kind that keeps the Trash to the run. A `duscope_delete` call with `dry_run` other than
true may name only items strictly inside the run's tree, by the same rule: checked before the gate
(so such a call never starts the binary) and again after it, once the gate's debug scan is done.

Evidence, in the run's evidence directory (`env.sh evidence ROOT`):
    NAME.jsonl         every message, one a line: {"dir": "sent"|"received", "at": seconds,
                       "matched_id": the request id it answers (received), "message": ...}
    NAME.summary.txt   the command, the tools listed, each call's id, isError and the first
                       fields of its structuredContent, the exit status
    NAME.stderr.txt    the server's log (stderr)
Exit 0 when every request got its answer, every called tool was listed and each call answered as
expected; 1 otherwise; 2 on bad usage or a command the gate refused (it never starts).
"""
import argparse
import json
import os
import re
import select
import signal
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.realpath(__file__))
ENV_SH = os.path.join(HERE, "env.sh")
MARKER = ".verify-duscope-run"
PROTOCOL = "2025-11-25"


class Failed(Exception):
    pass


def evidence_dir(root):
    try:
        with open(os.path.join(root, MARKER), encoding="utf-8") as f:
            for line in f:
                if line.startswith("evidence="):
                    return line[len("evidence="):].rstrip("\n")
    except OSError as e:
        sys.exit(f"mcp-drive.py: {root} is not a run root: {e}")
    sys.exit(f"mcp-drive.py: no evidence directory in {root}/{MARKER}")


class Client:
    def __init__(self, root, name, timeout, cmd):
        self.root, self.name, self.timeout = root, name, timeout
        self.evidence = evidence_dir(root)
        self.start = time.monotonic()
        self.lines = []
        self.summary = []
        self.pending = b""
        self.received = []
        self.cmd = [ENV_SH, "run", root] + cmd
        self.err = open(os.path.join(self.evidence, f"{name}.stderr.txt"), "wb")
        self.proc = subprocess.Popen(self.cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     stderr=self.err)
        self.pidfile = os.path.join(root, "pids", str(self.proc.pid))
        os.makedirs(os.path.dirname(self.pidfile), exist_ok=True)
        with open(self.pidfile, "w") as f:
            f.write(f"{name}\n")
        self.summary.append(f"command: {' '.join(self.cmd)}")
        self.summary.append(f"pid: {self.proc.pid}")

    def at(self):
        return round(time.monotonic() - self.start, 3)

    def send(self, message):
        line = json.dumps(message, ensure_ascii=False)
        self.lines.append({"dir": "sent", "at": self.at(), "message": message})
        self.proc.stdin.write(line.encode() + b"\n")
        self.proc.stdin.flush()

    def read_line(self, deadline):
        fd = self.proc.stdout.fileno()
        while b"\n" not in self.pending:
            left = deadline - time.monotonic()
            if left <= 0:
                return None
            ready, _, _ = select.select([fd], [], [], left)
            if not ready:
                return None
            chunk = os.read(fd, 65536)
            if not chunk:
                return None
            self.pending += chunk
        line, _, self.pending = self.pending.partition(b"\n")
        return line

    def answer(self, rid):
        """Reads messages until the answer to request `rid`; notifications on the way are kept."""
        deadline = time.monotonic() + self.timeout
        while True:
            line = self.read_line(deadline)
            if line is None:
                raise Failed(f"no answer to request {rid} within {self.timeout} s, or the server ended")
            try:
                message = json.loads(line)
            except ValueError:
                self.lines.append({"dir": "received", "at": self.at(), "not_json": line.decode("utf-8", "replace")})
                raise Failed(f"a line that is not JSON on stdout: {line[:200]!r}")
            matched = message.get("id") if isinstance(message, dict) else None
            entry = {"dir": "received", "at": self.at(), "message": message}
            if matched is not None:
                entry["matched_id"] = matched
            self.lines.append(entry)
            if matched == rid:
                if "error" in message:
                    raise Failed(f"request {rid} answered a JSON-RPC error: {message['error']}")
                return message.get("result", {})

    def request(self, rid, method, params):
        self.send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
        return self.answer(rid)

    def close(self):
        if self.proc.stdin and not self.proc.stdin.closed:
            self.proc.stdin.close()
        try:
            self.proc.wait(timeout=self.timeout)
        except subprocess.TimeoutExpired:
            self.summary.append("the server did not end after its stdin closed: SIGTERM")
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
        rest = self.proc.stdout.read() if self.proc.stdout else b""
        for line in (self.pending + rest).splitlines():
            if line.strip():
                self.lines.append({"dir": "received", "at": self.at(), "after_close": line.decode("utf-8", "replace")})
        self.err.close()
        try:
            os.unlink(self.pidfile)
        except FileNotFoundError:
            pass
        self.summary.append(f"exit status: {self.proc.returncode}")

    def write_evidence(self):
        with open(os.path.join(self.evidence, f"{self.name}.jsonl"), "w", encoding="utf-8") as f:
            for entry in self.lines:
                f.write(json.dumps(entry, ensure_ascii=False) + "\n")
        with open(os.path.join(self.evidence, f"{self.name}.summary.txt"), "w", encoding="utf-8") as f:
            f.write("\n".join(self.summary) + "\n")


def load_gate():
    """gate.py, the check every driver runs on its command line, loaded from beside this file."""
    import importlib.util
    sys.dont_write_bytecode = True  # no __pycache__ beside the helpers
    spec = importlib.util.spec_from_file_location("verify_duscope_gate", os.path.join(HERE, "gate.py"))
    gate = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(gate)
    return gate


def brief(value, width=160):
    text = json.dumps(value, ensure_ascii=False)
    return text if len(text) <= width else text[:width] + "…"


def deletes_inside(gate, calls, tree):
    """Exits 2, refused, unless every item of each duscope_delete call whose dry_run is other than
    true is an absolute path strictly inside TREE, as written and resolved whole."""
    for tool, args, _ in calls:
        if tool == "duscope_delete" and args.get("dry_run", True) is not True:
            items = args.get("items")
            for item in items if isinstance(items, list) else [items]:
                path = item.get("path") if isinstance(item, dict) else None
                if not (isinstance(path, str) and os.path.isabs(path)
                        and gate.within(path, tree, tree, strict=True)):
                    print(f"mcp-drive.py: refused: duscope_delete with dry_run other than true: "
                          f"{path!r} is not an absolute path inside the run's tree ({tree})",
                          file=sys.stderr)
                    sys.exit(2)


def main():
    p = argparse.ArgumentParser(description="Drive duscope mcp over stdio.")
    p.add_argument("root")
    p.add_argument("name")
    p.add_argument("--timeout", type=float, default=60.0)
    p.add_argument("--call", nargs=2, action="append", dest="calls", default=[],
                   metavar=("TOOL", "ARGS_JSON"))
    p.add_argument("--call-error", nargs=3, action="append", dest="calls",
                   metavar=("TOOL", "ARGS_JSON", "CODE"))
    argv = sys.argv[1:]
    if "--" not in argv:
        p.error("no command: put it after --")
    cut = argv.index("--")
    a, cmd = p.parse_args(argv[:cut]), argv[cut + 1:]
    if not cmd:
        p.error("no command after --")
    if not re.fullmatch(r"[A-Za-z0-9._-]+", a.name):
        p.error("NAME: letters, digits, dot, dash, underscore")
    gate = load_gate()
    try:
        root, tree = gate.run_tree(a.root)
    except gate.Refused as e:
        print(f"mcp-drive.py: refused: {e}", file=sys.stderr)
        sys.exit(2)
    calls = []
    for tool, args, *code in a.calls:
        try:
            args = json.loads(args.replace("@TREE@", json.dumps(tree)[1:-1]))
        except ValueError as e:
            p.error(f"--call {tool}: ARGS_JSON is not JSON: {e}")
        if not isinstance(args, dict):
            p.error(f"--call {tool}: ARGS_JSON must be an object")
        calls.append((tool, args, code[0] if code else None))

    deletes_inside(gate, calls, tree)
    try:
        gate.check("mcp", root, cmd)
    except gate.Refused as e:
        print(f"mcp-drive.py: refused: {e}", file=sys.stderr)
        sys.exit(2)
    deletes_inside(gate, calls, tree)
    c = Client(root, a.name, a.timeout, cmd)
    failed = None
    try:
        init = c.request(1, "initialize", {
            "protocolVersion": PROTOCOL, "capabilities": {},
            "clientInfo": {"name": "verify-duscope", "version": "1"}})
        server = init.get("serverInfo", {})
        c.summary.append(f"initialize (id 1): protocol {init.get('protocolVersion')}, server "
                         f"{server.get('name')} {server.get('version')}")
        c.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        listed = [t.get("name") for t in c.request(2, "tools/list", {}).get("tools", [])]
        c.summary.append(f"tools/list (id 2): {len(listed)} tools: {', '.join(listed)}")
        for rid, (tool, args, code) in enumerate(calls, start=3):
            if tool not in listed:
                raise Failed(f"{tool} is not among the tools listed")
            result = c.request(rid, "tools/call", {"name": tool, "arguments": args})
            content = result.get("structuredContent")
            c.summary.append(f"tools/call (id {rid}) {tool} {brief(args)}: isError "
                             f"{result.get('isError')}")
            if isinstance(content, dict):
                for key in ("ok", "scan", "query", "result", "entries", "error"):
                    if key in content:
                        c.summary.append(f"    {key}: {brief(content[key])}")
            else:
                text = [b.get("text", "") for b in result.get("content", []) if isinstance(b, dict)]
                c.summary.append(f"    content: {brief(text)}")
            error = content.get("error") if isinstance(content, dict) else None
            got = error.get("code") if isinstance(error, dict) else None
            if code is None and result.get("isError"):
                raise Failed(f"tools/call {tool} (id {rid}) answered isError ({got})")
            if code is not None and not (result.get("isError") and got == code):
                raise Failed(f"tools/call {tool} (id {rid}) answered isError "
                             f"{result.get('isError')} with {got}, not the error {code}")
    except Failed as e:
        failed = str(e)
        c.summary.append(f"FAILED: {failed}")
    finally:
        c.close()
        c.write_evidence()
    if failed:
        print(f"mcp-drive.py: {failed}", file=sys.stderr)
        sys.exit(1)
    print(f"mcp-drive.py: initialize, tools/list and {len(calls)} calls answered; evidence in "
          f"{c.evidence}/{a.name}.*")


if __name__ == "__main__":
    main()
