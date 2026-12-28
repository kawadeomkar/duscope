#!/usr/bin/python3 -I
"""view-drive.py: drive `duscope view` in an 80x24 pseudo-terminal, as a person at a terminal does.

    view-drive.py ROOT NAME [--cols 80] [--rows 24] [--timeout 30] -s STEP [-s STEP ...] -- BIN view [ARG ...]

Runs `env.sh run ROOT BIN view ...` (the run's cleared environment) in a new pseudo-terminal, then
the steps in order. The command must be the viewer (`view`, or `scan -i`), and BIN a debug build
(`env.sh debug`): the viewer's mark pane (`D`, then a typed `yes`) moves items to the Trash,
which only a debug build keeps to the run. A test knob may come first:
`-- env DUSCOPE_TEST_X=VALUE BIN view TREE`. The driver always sets DUSCOPE_TEST_OPENER (to
NAME.opened.txt in the evidence directory, unless the command sets it), so `o` writes the command
line it would start there and never opens a file manager.

    wait:TEXT    wait until the screen shows TEXT
    gone:TEXT    wait until the screen no longer shows TEXT
    key:KEY      press a key: one character, or Enter, Esc, Tab, BackTab, Up, Down, Left, Right,
                 Home, End, PageUp, PageDown, Backspace, Space, Ctrl-<c>
    type:TEXT    type TEXT, one key a character
    snap:LABEL   write the screen to the evidence directory as NAME.LABEL.screen.txt
    exit:CODE    wait for the viewer to end; its exit status must be CODE, and the terminal must be
                 given back (main screen, cursor shown, no mouse reporting, no bracketed paste)

Waits are on screen text, never on a fixed time: a check reads the screen once the viewer has
written nothing for 50 ms, so it reads a whole frame, and fails after --timeout. After each key the
driver waits the same way before the next step, as a person's next key comes later: sent at once,
Esc and the key after it reach the viewer in one read, which it takes for Alt and that key. Wait on
text that does not hold the run root's path: at 80 columns the viewer cuts a long path with "…".
The screen is the terminal's as a person sees it: a small emulator of the escapes the viewer
writes; it answers the queries a terminal answers (DA1, DA2, the cursor position, OSC 10 and 11
colours) and names any other query, and any OSC 52 clipboard write, in the transcript.

Evidence, in the run's evidence directory (`env.sh evidence ROOT`):
    NAME.transcript.txt   the command, each step with its time and outcome, the screen after each
                          wait, the queries answered, the exit status and the terminal's state
    NAME.final.txt        the last screen
    NAME.raw.txt          what the viewer wrote, escapes made visible (the first 512 KiB)
    NAME.opened.txt       the command lines `o` would have started, if it was pressed
Exit 0 when every step passed; 1 when one failed (the screen is printed on stderr); 2 on bad usage.
"""
import argparse
import codecs
import fcntl
import os
import re
import select
import signal
import struct
import sys
import termios
import time
import unicodedata

HERE = os.path.dirname(os.path.realpath(__file__))
ENV_SH = os.path.join(HERE, "env.sh")
MARKER = ".verify-duscope-run"
RAW_CAP = 512 * 1024
# How long the viewer must write nothing before a frame counts as drawn: an upper bound on the
# gap between the writes of one frame, not a wait for the viewer to do anything.
QUIET = 0.05

KEYS = {
    "Enter": b"\r", "Esc": b"\x1b", "Tab": b"\t", "BackTab": b"\x1b[Z",
    "Up": b"\x1b[A", "Down": b"\x1b[B", "Right": b"\x1b[C", "Left": b"\x1b[D",
    "Home": b"\x1b[H", "End": b"\x1b[F", "PageUp": b"\x1b[5~", "PageDown": b"\x1b[6~",
    "Backspace": b"\x7f", "Space": b" ",
}


def width(ch):
    if unicodedata.combining(ch) or ch in "\u200b\u200c\u200d\ufe0e\ufe0f":
        return 0
    return 2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1


class Screen:
    """The subset of a VT terminal a ratatui/crossterm program uses."""

    def __init__(self, cols, rows):
        self.cols, self.rows = cols, rows
        self.main = self.blank_grid()
        self.alt = self.blank_grid()
        self.alternate = False
        self.x = self.y = 0
        self.saved = (0, 0)
        self.wrap_pending = False
        self.autowrap = True
        self.top, self.bottom = 0, rows - 1
        self.cursor_visible = True
        self.mouse = set()
        self.bracketed_paste = False
        self.state = "ground"
        self.buf = ""
        self.answers = []   # bytes to write back to the program
        self.notes = []     # what the transcript should say (queries, clipboard)

    def blank_grid(self):
        return [[" "] * self.cols for _ in range(self.rows)]

    @property
    def grid(self):
        return self.alt if self.alternate else self.main

    def text(self):
        return "\n".join("".join(row).rstrip() for row in self.grid)

    # -- printing and movement
    def put(self, ch):
        w = width(ch)
        if w == 0:
            px = self.x - 1 if not self.wrap_pending else self.x
            if px >= 0:
                self.grid[self.y][px] += ch
            return
        if self.wrap_pending and self.autowrap:
            self.x = 0
            self.index()
        self.wrap_pending = False
        if w == 2 and self.x == self.cols - 1:
            if self.autowrap:
                self.grid[self.y][self.x] = " "
                self.x = 0
                self.index()
            else:
                return
        row = self.grid[self.y]
        if row[self.x] == "" and self.x > 0:
            row[self.x - 1] = " "
        row[self.x] = ch
        if w == 2:
            row[self.x + 1] = ""
        elif self.x + 1 < self.cols and row[self.x + 1] == "":
            row[self.x + 1] = " "
        self.x += w
        if self.x >= self.cols:
            self.x = self.cols - 1
            self.wrap_pending = True

    def index(self):
        if self.y == self.bottom:
            self.scroll_up(1)
        elif self.y < self.rows - 1:
            self.y += 1

    def reverse_index(self):
        if self.y == self.top:
            self.scroll_down(1)
        elif self.y > 0:
            self.y -= 1

    def scroll_up(self, n):
        g = self.grid
        for _ in range(n):
            del g[self.top]
            g.insert(self.bottom, [" "] * self.cols)

    def scroll_down(self, n):
        g = self.grid
        for _ in range(n):
            del g[self.bottom]
            g.insert(self.top, [" "] * self.cols)

    def move(self, x, y):
        self.x = max(0, min(self.cols - 1, x))
        self.y = max(0, min(self.rows - 1, y))
        self.wrap_pending = False

    def erase(self, y, x0, x1):
        row = self.grid[y]
        for i in range(max(0, x0), min(self.cols, x1)):
            row[i] = " "

    # -- input
    def feed(self, text):
        for ch in text:
            self.step(ch)

    def step(self, ch):
        st = self.state
        if st == "ground":
            if ch == "\x1b":
                self.state, self.buf = "esc", ""
            elif ch == "\r":
                self.x, self.wrap_pending = 0, False
            elif ch in "\n\x0b\x0c":
                self.index()
                self.wrap_pending = False
            elif ch == "\b":
                self.move(self.x - 1, self.y)
            elif ch == "\t":
                self.move((self.x // 8 + 1) * 8, self.y)
            elif ch < " " or ch == "\x7f":
                pass
            else:
                self.put(ch)
        elif st == "esc":
            self.state = "ground"
            if ch == "[":
                self.state, self.buf = "csi", ""
            elif ch == "]":
                self.state, self.buf = "osc", ""
            elif ch in "P_^X":
                self.state, self.buf = "string", ""
            elif ch in "()*+#%":
                self.state = "skip1"
            elif ch == "7":
                self.saved = (self.x, self.y)
            elif ch == "8":
                self.move(*self.saved)
            elif ch == "M":
                self.reverse_index()
            elif ch == "D":
                self.index()
            elif ch == "E":
                self.x = 0
                self.index()
            elif ch == "c":
                self.__init__(self.cols, self.rows)
        elif st == "skip1":
            self.state = "ground"
        elif st == "csi":
            if "\x40" <= ch <= "\x7e":
                self.state = "ground"
                self.csi(self.buf, ch)
            elif ch == "\x1b":
                self.state = "esc"
            else:
                self.buf += ch
        elif st in ("osc", "string"):
            if ch == "\x07":
                self.end_string(st)
            elif ch == "\x1b":
                self.state = st + "-esc"
            else:
                self.buf += ch
        elif st in ("osc-esc", "string-esc"):
            kind = st[:-4]
            if ch == "\\":
                self.end_string(kind)
            else:
                self.buf += "\x1b" + ch
                self.state = kind

    def end_string(self, kind):
        self.state = "ground"
        if kind != "osc":
            return
        num, _, rest = self.buf.partition(";")
        if num in ("10", "11") and rest == "?":
            rgb = "ffff/ffff/ffff" if num == "10" else "0000/0000/0000"
            self.answer(f"\x1b]{num};rgb:{rgb}\x1b\\", f"OSC {num} (colour)")
        elif num == "52":
            self.notes.append(f"OSC 52 clipboard write: {rest[:200]!r}")
        elif num not in ("0", "1", "2", "8"):
            self.notes.append(f"OSC {num} not answered: {rest[:80]!r}")

    def answer(self, text, what):
        self.answers.append(text.encode())
        self.notes.append(f"answered {what}: {text!r}")

    def csi(self, params, final):
        private = ""
        if params and params[0] in "?><=":
            private, params = params[0], params[1:]
        inter = ""
        while params and "\x20" <= params[-1] <= "\x2f":
            inter, params = params[-1] + inter, params[:-1]
        nums = []
        for p in params.split(";") if params else []:
            p = p.split(":")[0]
            nums.append(int(p) if p.isdigit() else 0)

        def arg(i, default=1):
            v = nums[i] if i < len(nums) else 0
            return v if v else default

        if inter:
            return  # DECSCUSR (cursor shape) and the like: nothing to draw
        if private == "?" and final in "hl":
            on = final == "h"
            for m in nums:
                if m in (1049, 1047, 47):
                    if on and not self.alternate:
                        if m == 1049:
                            self.saved = (self.x, self.y)
                        self.alternate = True
                        self.alt = self.blank_grid()
                    elif not on and self.alternate:
                        self.alternate = False
                        if m == 1049:
                            self.move(*self.saved)
                elif m == 25:
                    self.cursor_visible = on
                elif m in (9, 1000, 1001, 1002, 1003, 1005, 1006, 1015, 1016):
                    (self.mouse.add if on else self.mouse.discard)(m)
                elif m == 2004:
                    self.bracketed_paste = on
                elif m == 7:
                    self.autowrap = on
            return
        if private == "?" and final == "u":
            self.notes.append("keyboard enhancement query (CSI ? u): not answered, as a terminal without it")
            return
        if final == "c":
            if private == ">":
                self.answer("\x1b[>0;0;0c", "DA2")
            elif private == "":
                self.answer("\x1b[?62;22c", "DA1")
            return
        if final == "n" and private == "":
            if arg(0, 0) == 5:
                self.answer("\x1b[0n", "DSR status")
            elif arg(0, 0) == 6:
                self.answer(f"\x1b[{self.y + 1};{self.x + 1}R", "DSR cursor position")
            return
        if private:
            return
        if final == "A":
            self.move(self.x, max(self.y - arg(0), 0))
        elif final == "B":
            self.move(self.x, self.y + arg(0))
        elif final == "C":
            self.move(self.x + arg(0), self.y)
        elif final == "D":
            self.move(self.x - arg(0), self.y)
        elif final == "E":
            self.move(0, self.y + arg(0))
        elif final == "F":
            self.move(0, self.y - arg(0))
        elif final == "G" or final == "`":
            self.move(arg(0) - 1, self.y)
        elif final == "d":
            self.move(self.x, arg(0) - 1)
        elif final in "Hf":
            self.move(arg(1) - 1, arg(0) - 1)
        elif final == "J":
            mode = arg(0, 0)
            if mode == 0:
                self.erase(self.y, self.x, self.cols)
                for y in range(self.y + 1, self.rows):
                    self.erase(y, 0, self.cols)
            elif mode == 1:
                for y in range(0, self.y):
                    self.erase(y, 0, self.cols)
                self.erase(self.y, 0, self.x + 1)
            else:
                for y in range(self.rows):
                    self.erase(y, 0, self.cols)
        elif final == "K":
            mode = arg(0, 0)
            if mode == 0:
                self.erase(self.y, self.x, self.cols)
            elif mode == 1:
                self.erase(self.y, 0, self.x + 1)
            else:
                self.erase(self.y, 0, self.cols)
        elif final == "X":
            self.erase(self.y, self.x, self.x + arg(0))
        elif final == "P":
            row = self.grid[self.y]
            n = min(arg(0), self.cols - self.x)
            del row[self.x:self.x + n]
            row.extend([" "] * n)
        elif final == "@":
            row = self.grid[self.y]
            n = min(arg(0), self.cols - self.x)
            for _ in range(n):
                row.insert(self.x, " ")
            del row[self.cols:]
        elif final in "LM" and self.top <= self.y <= self.bottom:
            g = self.grid
            for _ in range(arg(0)):
                if final == "L":
                    del g[self.bottom]
                    g.insert(self.y, [" "] * self.cols)
                else:
                    del g[self.y]
                    g.insert(self.bottom, [" "] * self.cols)
        elif final == "S":
            self.scroll_up(arg(0))
        elif final == "T":
            self.scroll_down(arg(0))
        elif final == "r":
            top, bottom = arg(0) - 1, arg(1, self.rows) - 1
            if 0 <= top < bottom < self.rows:
                self.top, self.bottom = top, bottom
                self.move(0, 0)
        elif final == "s":
            self.saved = (self.x, self.y)
        elif final == "u":
            self.move(*self.saved)
        elif final == "t":
            if arg(0, 0) == 18:
                self.answer(f"\x1b[8;{self.rows};{self.cols}t", "the size in cells")
            else:
                self.notes.append(f"window query CSI {params}t not answered")
        # m (colours and attributes) and the rest change nothing a text check reads.


class Failed(Exception):
    pass


class Driver:
    def __init__(self, root, name, cols, rows, timeout, cmd):
        self.root, self.name, self.timeout = root, name, timeout
        self.evidence = evidence_dir(root)
        self.screen = Screen(cols, rows)
        self.decoder = codecs.getincrementaldecoder("utf-8")(errors="replace")
        self.raw = bytearray()
        self.log = []
        self.start = time.monotonic()
        self.eof = False
        self.status = None
        self.cmd = [ENV_SH, "run", root] + cmd
        self.note(f"command: {' '.join(self.cmd)}")
        self.note(f"terminal: {cols}x{rows}")
        pid, fd = os.forkpty()
        if pid == 0:
            try:
                fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
                os.execv(self.cmd[0], self.cmd)
            finally:
                os._exit(127)
        self.pid, self.fd = pid, fd
        self.pidfile = os.path.join(root, "pids", str(pid))
        os.makedirs(os.path.dirname(self.pidfile), exist_ok=True)
        with open(self.pidfile, "w") as f:
            f.write(f"{name}\n")
        self.note(f"pid: {pid}")

    def note(self, text):
        self.log.append(f"[{time.monotonic() - self.start:7.3f}s] {text}")

    def pump(self, wait):
        """Reads what the viewer wrote within `wait` seconds; whether anything came."""
        if self.eof:
            return False
        ready, _, _ = select.select([self.fd], [], [], wait)
        if not ready:
            return False
        try:
            data = os.read(self.fd, 65536)
        except OSError:
            data = b""
        if not data:
            self.eof = True
            return False
        if len(self.raw) < RAW_CAP:
            self.raw += data[: RAW_CAP - len(self.raw)]
        self.screen.feed(self.decoder.decode(data))
        for answer in self.screen.answers:
            os.write(self.fd, answer)
        self.screen.answers.clear()
        for n in self.screen.notes:
            self.note(n)
        self.screen.notes.clear()
        return True

    def settle(self, limit=2.0):
        """Reads until the viewer has written nothing for QUIET seconds, so that a check reads
        a whole frame, not the first rows of one; at most LIMIT seconds, for a viewer that
        keeps drawing (a scan's progress)."""
        end = time.monotonic() + limit
        while self.pump(QUIET) and time.monotonic() < end:
            pass

    def until(self, what, cond):
        deadline = time.monotonic() + self.timeout
        while True:
            self.settle()
            if cond(self.screen.text()):
                return
            if self.eof or time.monotonic() >= deadline:
                why = "the viewer ended" if self.eof else f"{self.timeout} s passed"
                raise Failed(f"{what}: {why} first")
            self.pump(min(0.1, max(0.0, deadline - time.monotonic())))

    def send(self, data):
        os.write(self.fd, data)

    def run_step(self, step):
        kind, sep, value = step.partition(":")
        if not sep:
            raise Failed(f"step {step!r}: no ':'")
        if kind == "wait":
            self.until(f"wait for {value!r}", lambda t: value in t)
            self.note(f"wait:{value} -> shown")
            self.log.append(indent(self.screen.text()))
        elif kind == "gone":
            self.until(f"wait for {value!r} to go", lambda t: value not in t)
            self.note(f"gone:{value} -> not shown")
            self.log.append(indent(self.screen.text()))
        elif kind == "key":
            self.send(key_bytes(value))
            self.note(f"key:{value}")
            # A person's next key comes later: without the pause the viewer reads Esc and the
            # next key in one read, as Alt and that key.
            self.settle()
        elif kind == "type":
            for ch in value:
                self.send(ch.encode())
            self.note(f"type:{value}")
        elif kind == "snap":
            self.settle()
            if not re.fullmatch(r"[A-Za-z0-9._-]+", value):
                raise Failed(f"snap label {value!r}: letters, digits, dot, dash, underscore")
            path = os.path.join(self.evidence, f"{self.name}.{value}.screen.txt")
            write(path, self.screen.text() + "\n")
            self.note(f"snap:{value} -> {path}")
        elif kind == "exit":
            want = int(value)
            self.finish(self.timeout)
            if self.status is None:
                raise Failed(f"exit:{want}: the viewer did not end within {self.timeout} s")
            s = self.screen
            restored = (not s.alternate and s.cursor_visible and not s.mouse
                        and not s.bracketed_paste)
            self.note(f"exit status {self.status}; terminal given back: main screen "
                      f"{not s.alternate}, cursor shown {s.cursor_visible}, mouse reporting "
                      f"{sorted(s.mouse) or 'off'}, bracketed paste {s.bracketed_paste}")
            if self.status != want:
                raise Failed(f"exit:{want}: the viewer ended with {self.status}")
            if not restored:
                raise Failed("the viewer ended without giving the terminal back")
        else:
            raise Failed(f"step {step!r}: unknown kind {kind!r}")

    def finish(self, wait):
        deadline = time.monotonic() + wait
        while not self.eof and time.monotonic() < deadline:
            self.pump(0.1)
        while self.status is None and time.monotonic() < deadline + 2:
            done, st = os.waitpid(self.pid, os.WNOHANG)
            if done:
                self.status = os.waitstatus_to_exitcode(st)
                break
            time.sleep(0.05)
        if self.status is not None:
            remove(self.pidfile)

    def stop(self):
        """Ends the viewer this driver started, if it still runs: SIGTERM, then SIGKILL."""
        if self.status is not None:
            return
        for sig, wait in ((signal.SIGTERM, 3.0), (signal.SIGKILL, 3.0)):
            try:
                os.kill(self.pid, sig)
            except ProcessLookupError:
                pass
            self.note(f"sent {signal.Signals(sig).name} to {self.pid}")
            self.finish(wait)
            if self.status is not None:
                return

    def write_evidence(self):
        write(os.path.join(self.evidence, f"{self.name}.transcript.txt"), "\n".join(self.log) + "\n")
        write(os.path.join(self.evidence, f"{self.name}.final.txt"), self.screen.text().rstrip("\n") + "\n")
        visible = repr(bytes(self.raw))[2:-1].replace("\\x1b", "\nESC")
        write(os.path.join(self.evidence, f"{self.name}.raw.txt"), visible + "\n")


def binary_and_verb(cmd):
    """The binary and its verb in CMD, past a leading `env NAME=VALUE …` that sets a test knob."""
    i = 0
    if os.path.basename(cmd[0]) == "env":
        i = 1
        while i < len(cmd) and "=" in cmd[i] and not cmd[i].startswith("-"):
            i += 1
    if i + 1 >= len(cmd):
        return None, None
    return cmd[i], cmd[i + 1]


def debug_build(root, binary):
    """Whether BINARY is a debug build, which alone honours the Trash guard (env.sh debug)."""
    import subprocess
    return subprocess.run([ENV_SH, "debug", root, binary], stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL).returncode == 0


def key_bytes(name):
    if name in KEYS:
        return KEYS[name]
    if name.startswith("Ctrl-") and len(name) == 6:
        return bytes([ord(name[5].lower()) & 0x1F])
    if len(name) == 1:
        return name.encode()
    raise Failed(f"key {name!r}: one character, Ctrl-<c>, or one of {', '.join(KEYS)}")


def indent(text):
    return "\n".join("    | " + line for line in text.split("\n"))


def write(path, text):
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)


def remove(path):
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass


def evidence_dir(root):
    try:
        with open(os.path.join(root, MARKER), encoding="utf-8") as f:
            for line in f:
                if line.startswith("evidence="):
                    return line[len("evidence="):].rstrip("\n")
    except OSError as e:
        sys.exit(f"view-drive.py: {root} is not a run root made by env.sh new: {e}")
    sys.exit(f"view-drive.py: no evidence directory in {root}/{MARKER}")


def main():
    p = argparse.ArgumentParser(description="Drive duscope view in a pseudo-terminal.")
    p.add_argument("root")
    p.add_argument("name")
    p.add_argument("--cols", type=int, default=80)
    p.add_argument("--rows", type=int, default=24)
    p.add_argument("--timeout", type=float, default=30.0)
    p.add_argument("-s", "--step", action="append", default=[])
    argv = sys.argv[1:]
    if "--" not in argv:
        p.error("no command: put it after --")
    cut = argv.index("--")
    a, cmd = p.parse_args(argv[:cut]), argv[cut + 1:]
    if not cmd:
        p.error("no command after --")
    if not re.fullmatch(r"[A-Za-z0-9._-]+", a.name):
        p.error("NAME: letters, digits, dot, dash, underscore")
    root = os.path.realpath(a.root)
    binary, verb = binary_and_verb(cmd)
    if verb not in ("view", "scan") or (verb == "scan" and not {"-i", "--interactive"} & set(cmd)):
        p.error("the command must be the viewer: BIN view …, or BIN scan -i …")
    if not debug_build(root, binary):
        p.error(f"{binary} is not a debug build: the viewer's mark pane moves items to the Trash, "
                "and only a debug build keeps that to the run (DUSCOPE_TEST_TRASH)")
    if not any(arg.startswith("DUSCOPE_TEST_OPENER=") for arg in cmd[:cmd.index(binary)]):
        # `o` would start the real file manager; with the knob it writes the command line here.
        opened = os.path.join(evidence_dir(root), f"{a.name}.opened.txt")
        cmd = ["env", f"DUSCOPE_TEST_OPENER={opened}"] + (cmd[1:] if os.path.basename(cmd[0]) == "env" else cmd)
    d = Driver(root, a.name, a.cols, a.rows, a.timeout, cmd)
    failed = None
    try:
        for step in a.step:
            d.run_step(step)
    except Failed as e:
        failed = str(e)
        d.note(f"FAILED: {failed}")
        d.log.append(indent(d.screen.text()))
    finally:
        d.stop()
        if d.status is not None:
            d.note(f"ended with status {d.status}")
        d.write_evidence()
    if failed:
        print(f"view-drive.py: {failed}\n{d.screen.text()}", file=sys.stderr)
        sys.exit(1)
    print(f"view-drive.py: {len(a.step)} steps passed; evidence in {d.evidence}/{a.name}.*")


if __name__ == "__main__":
    main()
