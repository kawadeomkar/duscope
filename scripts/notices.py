#!/usr/bin/env python3
"""Write THIRD-PARTY-NOTICES, the licence texts of the crates the duscope binary ships.

  scripts/notices.py [--root DIR]
      Write DIR/THIRD-PARTY-NOTICES from the crates of
      `cargo tree -p duscope -e normal --target all` and the licence files of
      their packages. DIR defaults to the repository this script is in.

  scripts/notices.py --check [--root DIR]
      Exit 1, naming the crates that differ, unless DIR/THIRD-PARTY-NOTICES is
      what the first form would write. Where the packages of some targets are
      not on this machine (`cargo fetch --locked` downloads every target's),
      only the crates of this machine's own target are checked, and a note on
      stderr says so.

Every cargo call is `--locked --offline`: the script reads the packages cargo
has already downloaded and never the network. `$CARGO` names the cargo to run
(cargo sets it for the tests that run this script), else `cargo` from PATH.

The crates listed are the third-party ones, each under the licence expression
its manifest declares, with every licence file its package carries, at its top
or below it (the licences of bundled C code or data tables): LICENSE*,
LICENCE*, COPYING*, COPYRIGHT*, NOTICE*, UNLICENSE*, and the manifest's
`license-file`; never a source file so named, nor one in a hidden directory.
A package with no licence file at all is listed with the source its manifest
names and the MIT licence's text, where its licence lets it be used under MIT;
any other such package stops the script, for a text to be chosen by hand. Each
distinct text appears once, under a tag made of the first eight hex digits of
its SHA-256, after line endings are made LF and trailing blanks removed.

Where no licence text of a crate holds a copyright notice (a line that begins
"Copyright" and then ©, (c) or a year), its entry gives one and says where it
comes from: the notices its package's other files hold; else one made from its
manifest's authors; else one made from the authors of a crate of the same
repository that it depends on (on every target); else it says there is none.

Standard library only; runs on Python 3.9 and later.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

NOTICES = "THIRD-PARTY-NOTICES"
BINARY = "duscope"

# A licence file's name: one of these words, alone or followed by a separator
# and more (LICENSE-MIT, COPYING.txt, LICENSE-Apache-2.0_WITH_LLVM-exception),
# but not a source file that happens to be named so (license.rs, copyright.h).
LICENCE_FILE = re.compile(r"(licen[cs]e|copying|copyright|notice|unlicense)([-_.].*)?", re.IGNORECASE)
CODE = {"c", "cc", "cpp", "css", "go", "h", "hpp", "html", "in", "js", "json", "py", "rb", "rs", "sh", "toml", "xml", "yml"}
# A copyright notice: "Copyright" then ©, (c) or a year, after a comment's
# leader if any ("The above copyright notice" and NSCopyrightKey are not one).
NOTICE_LINE = re.compile(
    r"\s*(?://+!?|/\*+!?|\*+|#+|--|;+)?\s*(copyright\s+(?:©|\(c\)|[0-9]{4}).*?)\s*(?:\*/)?\s*",
    re.IGNORECASE,
)
TREE_LINE = re.compile(r"(\S+) v(\S+)")
CRATE_HEAD = re.compile(r"(\S+) (\S+) \(.*\)")
TEXT_HEAD = re.compile(r"==== text ([0-9a-f]{8}) ====")
CRATES = "CRATES"
NOT_CRATES_HEADING = "C CODE THAT IS NOT A CRATE"
TEXTS = "LICENCE TEXTS"

# The MIT licence's text, for a package that carries none (its manifest names
# the licence) and for musl.
MIT = """\
MIT License

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
"""

HEADER = """\
THIRD-PARTY NOTICES FOR DUSCOPE

duscope's own code is under the MIT licence or the Apache License 2.0, at your
option (LICENSE-MIT and LICENSE-APACHE). The duscope binary also holds the code
of the third-party Rust crates listed below, each under the licence expression
its manifest declares, and, in the builds for Linux (the musl targets), the C
code of musl libc (listed after the crates) and of the mimalloc allocator (its
text comes with the libmimalloc-sys crate).

Under each crate are the licence files its package carries. Each text appears
once, in LICENCE TEXTS at the end, under the tag the list gives it. Where none
of a crate's texts holds a copyright notice, its entry gives the notices its
package's other files hold, or else one made from the authors its manifest
names (or those of a dependency from the same repository), and says which.

The crates are those of `cargo tree -p duscope -e normal --target all`, with
the default features: every target's, so the list also names crates of targets
duscope is not built for (Windows, UEFI), and it leaves out the crates a build
with the `pixels` feature adds. scripts/notices.py writes this file from that
tree and the crates' packages in the local cargo registry, offline, and a test
fails when the file falls behind the tree (duscope/tests/notices.rs). Do not
edit it by hand.
"""

# C code the binary holds that no crate's package carries: the musl targets'
# C library, which the Rust toolchain links into the static binary.
NOT_CRATES = [
    (
        "musl libc (MIT), the C library the Rust toolchain links into the builds for the musl targets",
        [
            "Copyright © 2005-2020 Rich Felker, et al.",
            "Source: https://musl.libc.org (the COPYRIGHT file of its source names the contributors,",
            "and the few files under other permissive terms)",
        ],
        MIT,
    ),
]


class NoticesError(Exception):
    """A reason to stop with nothing written."""


class OtherTargetsMissing(NoticesError):
    """cargo would need the network: the packages of some targets are not here."""


def cargo(root: Path, args: list[str]) -> str:
    command = [os.environ.get("CARGO") or "cargo", *args]
    try:
        done = subprocess.run(command, cwd=root, capture_output=True, text=True, check=False)
    except OSError as e:
        raise NoticesError(f"cannot run {command[0]}: {e}") from e
    if done.returncode != 0:
        message = f"`cargo {' '.join(args)}` failed:\n{done.stderr.strip()}"
        # cargo's words when a package it needs is not downloaded.
        if "--offline" in done.stderr:
            raise OtherTargetsMissing(message)
        raise NoticesError(message)
    return done.stdout


def shipped(root: Path, all_targets: bool) -> list[tuple[str, str]]:
    """The (name, version) of every crate in the binary's normal-edge tree."""
    args = ["tree", "--locked", "--offline", "-p", BINARY, "-e", "normal"]
    if all_targets:
        args += ["--target", "all"]
    args += ["--prefix", "none", "--format", "{p}"]
    crates = set()
    for line in cargo(root, args).splitlines():
        if line.strip():
            found = TREE_LINE.match(line)
            if not found:
                raise NoticesError(f"cannot read this line of cargo tree: {line!r}")
            crates.add((found.group(1), found.group(2)))
    if not crates:
        raise NoticesError("cargo tree listed no crate")
    return sorted(crates, key=crate_order)


def host(root: Path) -> str:
    for line in cargo(root, ["-vV"]).splitlines():
        if line.startswith("host: "):
            return line[len("host: ") :].strip()
    raise NoticesError("cargo -vV names no host")


def packages(root: Path, all_targets: bool) -> tuple[dict[tuple[str, str], list[dict]], set[str]]:
    """The packages of cargo metadata by (name, version), and the workspace members' ids."""
    args = ["metadata", "--locked", "--offline", "--format-version", "1"]
    if not all_targets:
        args += ["--filter-platform", host(root)]
    try:
        metadata = json.loads(cargo(root, args))
    except json.JSONDecodeError as e:
        raise NoticesError(f"cargo metadata printed no JSON: {e}") from e
    by_key: dict[tuple[str, str], list[dict]] = {}
    for package in metadata["packages"]:
        by_key.setdefault((package["name"], package["version"]), []).append(package)
    return by_key, set(metadata["workspace_members"])


def crate_order(crate: tuple[str, str]) -> tuple:
    name, version = crate
    release = re.match(r"[0-9.]+", version)
    numbers = [int(n) for n in release.group(0).split(".") if n] if release else []
    return (name, numbers, version)


def normalise(raw: bytes, where: str) -> str:
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as e:
        raise NoticesError(f"{where} is not UTF-8: {e}") from e
    text = text.lstrip("\ufeff").replace("\r\n", "\n").replace("\r", "\n")
    lines = [line.rstrip() for line in text.split("\n")]
    while lines and not lines[0]:
        lines.pop(0)
    while lines and not lines[-1]:
        lines.pop()
    if not lines:
        raise NoticesError(f"{where} is empty")
    for line in lines:
        if TEXT_HEAD.fullmatch(line):
            raise NoticesError(f"{where} holds a line that reads as a text's tag: {line!r}")
    return "\n".join(lines) + "\n"


def tag(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()[:8]


def is_licence_file(path: Path) -> bool:
    return (
        LICENCE_FILE.fullmatch(path.name) is not None
        and path.suffix[1:].lower() not in CODE
        and path.is_file()
    )


def package_files(top: Path):
    """Every file of a package, in a fixed order, but those in hidden directories."""
    for directory, subdirectories, files in os.walk(top):
        subdirectories[:] = sorted(d for d in subdirectories if not d.startswith("."))
        for name in sorted(files):
            yield Path(directory) / name


def licence_files(package: dict) -> list[str]:
    """The licence files of a package, at its top and below it, as paths relative to its directory."""
    top = Path(package["manifest_path"]).parent
    found = {path.relative_to(top).as_posix() for path in package_files(top) if is_licence_file(path)}
    if package.get("license_file"):
        named = top / package["license_file"]
        if not named.is_file():
            raise NoticesError(f"{package['name']} {package['version']}: no file {named}")
        found.add(os.path.relpath(named, top))
    return sorted(found)


def notices_in(text: str) -> list[tuple[int, str]]:
    """The copyright notices of a text, each with its line number."""
    lines = text.replace("\r\n", "\n").replace("\r", "\n").split("\n")
    return [(number, found.group(1)) for number, found in enumerate(map(NOTICE_LINE.fullmatch, lines), 1) if found]


def source_notices(top: Path) -> list[str]:
    """Each distinct copyright notice the package's files hold, with where it first appears."""
    where: dict[str, str] = {}
    for path in package_files(top):
        try:
            text = path.read_bytes().decode("utf-8") if path.is_file() else ""
        except (OSError, UnicodeDecodeError):
            continue  # not text: a library, an image
        for number, notice in notices_in(text):
            where.setdefault(notice, f"{path.relative_to(top).as_posix()}:{number}")
    return [f"{notice} ({place})" for notice, place in where.items()]


def author_names(package: dict) -> list[str]:
    names = [re.sub(r"\s*<[^>]*>", "", a).strip() for a in package.get("authors") or []]
    return [name for name in names if name]


def repository(package: dict) -> str:
    url = (package.get("repository") or "").strip().rstrip("/")
    return url[: -len(".git")] if url.endswith(".git") else url


def kin(package: dict, by_name: dict[str, list[dict]]) -> dict | None:
    """A crate of the same repository that names authors and that the package
    depends on whatever the target: shipped wherever the package is."""
    if not repository(package):
        return None
    for dependency in package.get("dependencies") or []:
        if dependency.get("kind") is not None or dependency.get("target") is not None:
            continue
        for other in sorted(by_name.get(dependency["name"], []), key=lambda p: crate_order((p["name"], p["version"]))):
            if repository(other) == repository(package) and author_names(other):
                return other
    return None


def holder_notes(package: dict, texts: list[str], by_name: dict[str, list[dict]]) -> list[str]:
    """The note lines that give a crate a copyright notice its licence texts lack, and say whence."""
    if any(notices_in(text) for text in texts):
        return []
    found = source_notices(Path(package["manifest_path"]).parent)
    if found:
        return ["Copyright notices from its sources (its licence files hold none):"] + [
            f"  {notice}" for notice in found
        ]
    names = author_names(package)
    if names:
        return [
            "Copyright notice made from its manifest's authors (its licence files and sources hold none):",
            f"  Copyright (c) {', '.join(names)}",
        ]
    other = kin(package, by_name)
    if other:
        return [
            f"Copyright notice made from the authors of {other['name']} {other['version']}, a dependency from the same",
            "repository (its licence files and sources hold none, and its manifest names no authors):",
            f"  Copyright (c) {', '.join(author_names(other))}",
        ]
    return [
        "No copyright notice: its licence files and sources hold none, and neither its manifest nor a",
        "dependency from the same repository names authors.",
    ]


def allows_mit(expression: str) -> bool:
    """Whether the SPDX expression lets the crate be used under MIT alone."""
    tokens = re.split(r"[\s()/]+", expression)
    return "MIT" in tokens and "AND" not in tokens and "WITH" not in tokens


class Entry:
    """One item of the list: its heading, its note lines and its texts by file."""

    def __init__(self, head: str) -> None:
        self.head = head
        self.notes: list[str] = []
        self.files: list[tuple[str, str]] = []  # (label, text)

    def render(self) -> str:
        lines = [self.head]
        lines += [f"  {note}" for note in self.notes]
        lines += [f"  {label}: text {tag(text)}" for label, text in self.files]
        return "\n".join(lines) + "\n"


def crate_entry(name: str, version: str, package: dict, by_name: dict[str, list[dict]]) -> Entry:
    expression = package.get("license") or "no licence expression in its manifest"
    entry = Entry(f"{name} {version} ({expression})")
    top = Path(package["manifest_path"]).parent
    for relative in licence_files(package):
        where = f"{name} {version}: {relative}"
        entry.files.append((relative, normalise((top / relative).read_bytes(), where)))
    if not entry.files:
        if not allows_mit(package.get("license") or ""):
            raise NoticesError(
                f"{name} {version} carries no licence file and its licence ({expression}) is not "
                "MIT alone or MIT among alternatives: choose its text by hand"
            )
        entry.notes += [
            "The package carries no licence file: the text given is the MIT licence's, which its",
            "licence allows.",
        ]
        entry.notes += holder_notes(package, [], by_name)
        if package.get("repository"):
            entry.notes.append(f"Source: {package['repository']}")
        entry.files.append(("MIT, the licence's text", MIT))
    else:
        entry.notes += holder_notes(package, [text for _, text in entry.files], by_name)
    return entry


def entries(root: Path, all_targets: bool) -> list[Entry]:
    crates = shipped(root, all_targets)
    by_key, members = packages(root, all_targets)
    chosen = []
    for name, version in crates:
        candidates = by_key.get((name, version), [])
        if len(candidates) != 1:
            raise NoticesError(
                f"cargo metadata has {len(candidates)} packages named {name} {version}, not one"
            )
        chosen.append(candidates[0])
    by_name: dict[str, list[dict]] = {}
    for package in chosen:
        by_name.setdefault(package["name"], []).append(package)
    return [
        crate_entry(package["name"], package["version"], package, by_name)
        for package in chosen
        if package["id"] not in members
    ]


def not_crates() -> list[Entry]:
    out = []
    for head, notes, text in NOT_CRATES:
        entry = Entry(head)
        entry.notes = list(notes)
        entry.files.append(("MIT, the licence's text", normalise(text.encode("utf-8"), head)))
        out.append(entry)
    return out


def text_blocks(items: list[Entry]) -> dict[str, str]:
    """Each distinct text by its tag, in the order of first use."""
    blocks: dict[str, str] = {}
    for entry in items:
        for label, text in entry.files:
            key = tag(text)
            if blocks.setdefault(key, text) != text:
                raise NoticesError(f"two texts share the tag {key}: {entry.head}, {label}")
    return blocks


def block(key: str, text: str) -> str:
    return f"==== text {key} ====\n\n{text}"


def render(crates: list[Entry], others: list[Entry]) -> str:
    parts = [HEADER, f"{CRATES} ({len(crates)})\n"]
    parts += [entry.render() for entry in crates]
    parts.append(f"{NOT_CRATES_HEADING}\n")
    parts += [entry.render() for entry in others]
    parts.append(f"{TEXTS}\n")
    parts += [block(key, text) for key, text in text_blocks(crates + others).items()]
    return "\n".join(parts)


def listed(text: str) -> set[str]:
    """The `name version` of each crate a notices file lists."""
    names = set()
    inside = False
    for line in text.splitlines():
        if line.startswith(f"{CRATES} ("):
            inside = True
        elif line in (NOT_CRATES_HEADING, TEXTS):
            inside = False
        elif inside and CRATE_HEAD.fullmatch(line):
            name, version = line.split(" ")[:2]
            names.add(f"{name} {version}")
    return names


def texts_of(text: str) -> dict[str, str]:
    """The texts a notices file holds, by tag, as they were before rendering."""
    blocks: dict[str, list[str]] = {}
    lines: list[str] | None = None
    start = text.find(f"\n{TEXTS}\n")
    for line in text[start + len(TEXTS) + 2 :].split("\n") if start >= 0 else []:
        head = TEXT_HEAD.fullmatch(line)
        if head:
            lines = blocks.setdefault(head.group(1), [])
        elif lines is not None:
            lines.append(line)
    out = {}
    for key, lines in blocks.items():
        while lines and not lines[0]:
            lines.pop(0)
        while lines and not lines[-1]:
            lines.pop()
        out[key] = "\n".join(lines) + "\n"
    return out


def head_name(entry: Entry) -> str:
    return " ".join(entry.head.split(" ")[:2])


def differences(committed: str, crates: list[Entry], others: list[Entry], whole: bool) -> list[str]:
    """What the committed file lacks or holds otherwise, of the given entries; with
    `whole`, also the crates it lists that are not among them."""
    problems = []
    names = listed(committed)
    texts = texts_of(committed)
    for entry in crates + others:
        name = head_name(entry)
        if entry in crates and name not in names:
            problems.append(f"missing: {name}")
        # An entry is a paragraph: a blank line before it and after it.
        elif f"\n\n{entry.render()}\n" not in committed:
            problems.append(f"differs: {entry.head}")
        else:
            for label, text in entry.files:
                if texts.get(tag(text)) != text:
                    problems.append(f"differs: {name}, the text of {label}")
    if whole:
        wanted = {head_name(entry) for entry in crates}
        problems += [f"not shipped: {name}" for name in sorted(names - wanted)]
    return problems


def write_atomically(path: Path, text: str) -> None:
    fd, temporary = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as f:
            f.write(text)
        os.chmod(temporary, 0o644)
        os.replace(temporary, path)
    except BaseException:
        os.unlink(temporary)
        raise


def check(root: Path) -> int:
    path = root / NOTICES
    try:
        committed = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as e:
        raise NoticesError(f"cannot read {path}: {e}") from e
    others = not_crates()
    try:
        crates = entries(root, all_targets=True)
        whole = True
    except OtherTargetsMissing as e:
        crates = entries(root, all_targets=False)
        whole = False
        print(
            f"notices.py: checked only the {len(crates)} crates of this machine's target: the packages of "
            "the other targets are not here (`cargo fetch --locked` downloads them).\n"
            f"{e}",
            file=sys.stderr,
        )
    if whole and committed == render(crates, others):
        problems = []
    else:
        problems = differences(committed, crates, others, whole)
        if whole and not problems:
            problems.append("the text around the list differs")
    if problems:
        print(f"notices.py: {path} is not what scripts/notices.py writes:", file=sys.stderr)
        for problem in problems:
            print(f"  {problem}", file=sys.stderr)
        print("notices.py: run scripts/notices.py to rewrite it", file=sys.stderr)
        return 1
    print(f"notices.py: {path} lists the {len(crates)} crates{'' if whole else ' of this target'}")
    return 0


def write(root: Path) -> int:
    try:
        crates = entries(root, all_targets=True)
    except OtherTargetsMissing as e:
        raise NoticesError(
            f"{e}\nThe file lists every target's crates, whose packages must be on this machine: "
            "run `cargo fetch --locked` and try again"
        ) from e
    path = root / NOTICES
    write_atomically(path, render(crates, not_crates()))
    print(f"notices.py: wrote {path}: {len(crates)} crates")
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        prog="notices.py",
        description="Write THIRD-PARTY-NOTICES, the licence texts of the crates the duscope binary ships.",
    )
    parser.add_argument(
        "--check", action="store_true", help="fail unless the file is what this script writes"
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="the workspace root (default: the repository this script is in)",
    )
    args = parser.parse_args(argv)
    try:
        return check(args.root) if args.check else write(args.root)
    except NoticesError as e:
        print(f"notices.py: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
