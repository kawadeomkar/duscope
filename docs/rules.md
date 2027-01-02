# Rule tables, theme files and exclude patterns

duscope reads three kinds of TOML data file:
- `classes.toml` gives the file classes that `by-type` groups by and the treemap colours with.
- `caches.toml` gives the cache rules that `caches` reports and `scan --exclude-caches` does not enter.
- A user theme file recolours the treemap.

The vendored tables are in `crates/duscope-core/src/rules/` and are the canonical examples. They are reviewed like code, so a rule change is a pull request of its own. A user table is merged over the vendored one:
- `by-type --classes FILE` merges a classes table;
- `[classes] extra = "<path>"` and `[caches] extra = "<path>"` in the config file merge tables for every command.

An error in a table names its file and line, as in `rules.toml:3: unknown variant "snakes"`.

`scan`'s exclude patterns, which the command line, pattern files and the config file give, are under [Exclude patterns](#exclude-patterns).

## classes.toml

There are seven classes: `code`, `media`, `archives`, `data`, `binaries`, `docs` and `other`. A file whose extension no rule lists is `other`.

| Table | Key | Value |
| --- | --- | --- |
| `[ext]` | an extension, as the ext rule below produces it | a class |
| `[dir]` | a directory name or glob, or several joined by `/` that must match the directory's last path components | a class |

**The ext rule.** A name's extension is its last suffix, lower-cased, at most 16 bytes of `[A-Za-z0-9+~-]`. The five suffixes `tar.gz`, `tar.bz2`, `tar.xz`, `tar.zst` and `tar.lz4` are kept whole. A dotfile (`.bashrc`), an undotted name and a trailing dot have no extension. A key that the rule could never produce, such as `"tar.foo.bar"`, is an error.

**Directory rules** win over the extension of every file beneath the directory. When rules overlap, a user table's rules are tried before the vendored ones. Within one table the most specific rule is tried first: a rule of more path components before one of fewer, then a rule with fewer glob components (`foobar` before `foo*`), then the keys in byte order. In a user table, an `[ext]` key replaces the vendored key of the same name; an empty key is an error.

```toml classes
[ext]
"tar.gz" = "archives"
rs = "code"
heic = "media"

[dir]
node_modules = "code"
".git/objects" = "data"
"*.app/Contents/MacOS" = "binaries"
```

## caches.toml

Each `[[rule]]` names a directory and what confirms that it is a cache:

| Field | Meaning |
| --- | --- |
| `name` | the directory's name, or a glob over it (one path component) |
| `markers` | file names, any one of which, where `markers_in` says, confirms the directory; the directory holding it is its project |
| `markers_in` | where `markers` are looked for: `parent`, only in the directory's parent, where a tool puts its cache beside its marker; or `ancestors`, in every ancestor, the nearest holding one being its project, the search stopping at an ancestor of the rule's own name, which a marker beyond it confirms instead (a `node_modules` inside a project's `node_modules` is part of that one). Optional: a rule that does not say is `parent`. Only with `markers` |
| `under` | a path that the directory's parent must end with (`Library/Developer/Xcode`) |
| `cachedir_tag` | `true`: any directory holding a valid `CACHEDIR.TAG`, whatever its name; the rule takes no `name`, `markers` or `under` |
| `regenerable_by` | what rebuilds it, from a fixed set |

A named rule takes either `markers` or `under`. A name without its marker is not reported (precision over recall) unless `--loose` is given.

A name that a source folder takes too is `parent` in the vendored table: `target` (`Cargo.toml`), `venv`, `build` (gradle's and CMake's), `Pods` and `vendor`. Each tool writes its cache beside its marker, while a project's own folders of those names lie deeper: the `cc` crate's `src/target` modules, a Java package `build`, CMake's `scripts/build`, Laravel's `resources/views/vendor` and `lang/vendor`, a Go module's checked-in `vendor`. None of those is a cache, and none is reported. The names only a tool gives are `ancestors`: `node_modules`, `__pycache__`, `.venv`, `.gradle` and the other tools' directories, found below their marker without one beside them.

`regenerable_by` is one of `npm install`, `cargo build`, `pip install`, `gradle build`, `cmake --build`, `pod install`, `composer install`, `xcodebuild` or `unknown`. It is never free text, and anything else is an error.

A user table's rules are tried before the vendored ones, so a user rule can claim a name for another marker.

```toml caches
[[rule]]
name = "node_modules"
markers = ["package.json"]
markers_in = "ancestors"
regenerable_by = "npm install"

[[rule]]
name = "target"
markers = ["Cargo.toml"]
markers_in = "parent"
regenerable_by = "cargo build"

[[rule]]
name = "DerivedData"
under = "Library/Developer/Xcode"
regenerable_by = "xcodebuild"

[[rule]]
cachedir_tag = true
regenerable_by = "unknown"
```

**At scan time.** `scan --exclude-caches` passes each rule confirmed by `markers` to the scanner as a name and its markers, which it looks for in the directory's parent listing. For a `parent` rule, `caches`, `explain`, `clean`'s plan and `scan --exclude-caches` therefore agree. A rule confirmed by `under` is reported by `caches` but not excluded at scan time: the scanner checks a directory's parent listing, not its ancestors' path. The `CACHEDIR.TAG` rule is the scanner's own check: it reads the first 43 bytes of the tag.

So `caches` and `scan --exclude-caches` can disagree on a nested cache of an `ancestors` rule. Take `monorepo/tools/scratch/node_modules` with `package.json` in `monorepo/` and none in `scratch/`: `caches` reports it, because the marker is in an ancestor, but `scan --exclude-caches` enters it, because the marker is not in its parent.

A user rule whose cache its tool writes beside the marker needs no `markers_in`. One whose cache may lie deeper says `markers_in = "ancestors"`; give it only to a name that no source folder takes, since every folder of that name below the marker is then reported as a cache.

## Exclude patterns

`scan --exclude PATTERN`, each line of an `--exclude-from` file and each string of `[excludes] patterns` in the config file name what a scan leaves out: a directory a pattern matches is listed but not entered, so nothing under it is counted, and a file it matches is left out. (`--ignore-from` takes gitignore files instead, negations included.)

A pattern is matched against each entry's path below the scan's root, `/`-separated (`src/main.rs`), byte for byte, so case-sensitively on every volume:
- A pattern that starts with `/` or `./` is anchored at the root: `/build` leaves out `build`, not `src/build`. Any other matches at every depth: `*.tmp` leaves out `a/b/c.tmp`, and `src/build` leaves out `x/src/build` too.
- A pattern that ends in `/` leaves out directories only: `build/` leaves out a directory named `build`, not a file or a symbolic link of that name, and `{build,dist}/` leaves out both directories. Under `--follow-symlinks` a link is matched as what it leads to, so `build/` leaves out a link named `build` to a directory. An entry whose kind is not known, as one that could not be read, is left out by a pattern that matches it, with the `/` or without, and its error is not reported.
- No pattern negates: a leading `!` is part of the name, and so is a leading `#` but on a line of an `--exclude-from` file, where it starts a comment.
- A pattern that names nothing below the root (empty, `/`, `.` or `./`) fails with `usage`.

Each pattern, its trailing `/` aside, is a glob, as the globset crate reads one whose `*` stays within a component:

| Syntax | Matches |
| --- | --- |
| `*` | any run of bytes but `/` |
| `?` | one byte but `/` |
| `**` | as a whole component (`**/a`, `a/**/b`, `a/**`), any number of components; elsewhere, as `*` |
| `[ab]`, `[a-z]` | one byte of the class; `[!ab]` or `[^ab]`, one not in it. A `]` first, or a `-` first or last, is a member, and so are a `\`, a `[` and a `:`, so `[[:digit:]]` is a class of `[`, `:` and the letters of `digit`, followed by a `]`, and matches no digit. A range whose end comes before its start (`[c-a]`) fails with `usage` |
| `{a,b}` | what either glob matches; a `{` never closed, or a `}` with no `{` before it, fails with `usage` |
| `\` | the next character as itself: `\*` matches `*`, `\{a,b\}` matches `{a,b}`. A `\` at the end fails with `usage` |

`?` and a class match one byte, and a character outside ASCII is two to four: `caf??` matches `café`, and `caf[é]` matches nothing. A line feed or a carriage return given on the command line or in the config file is a byte of a name like any other; a line of an `--exclude-from` file holds none.

An `--exclude-from` file holds one pattern a line, LF or CRLF; blank lines, lines that start with `#`, and the blanks around a pattern are skipped.

## User theme files

`--theme PATH` (or `DUSCOPE_THEME=PATH`) loads a theme from a TOML file. Every colour is `#rrggbb`. The file has four parts:

| Part | Contents |
| --- | --- |
| `[roles]` | the thirteen roles: `base`, `mantle`, `crust`, `surface1`, `surface2`, `overlay1`, `subtext`, `text`, `accent`, `title`, `link`, `red` (warnings), `green` (success) |
| `[classes]` | one colour for each of the seven classes |
| `cycle` | ten colours, for `--color-by folder` and `--color-by level` |
| `age` | five colours, newest to oldest, for `--color-by age` |

The colours drawn as borders or fills (`link`, `overlay1`, `surface1`, `surface2`, `accent`) must differ from the seven class colours. No tile may be filled like the viewer's cursor, drawn in `accent`, or the borders of its path, drawn in `link`: neither may equal a class, `cycle` or `age` colour, nor the tint of one that every second sibling takes (20% toward `base`). Colours are compared as written and as the 256-colour palette draws them, which is how the map is drawn when `COLORTERM` does not say the terminal has 24-bit colour, so two colours that differ can still clash. A file that breaks either rule is refused, and the error names each clash:

```
duscope: --theme t.toml: a tile colour equals a colour the viewer's cursor or path is drawn in: cycle colour 7 = accent, age colour 3 = accent at 256 colours
```

This example is Catppuccin Mocha, the default:

```toml theme
cycle = ["#89b4fa", "#f5c2e7", "#fab387", "#94e2d5", "#cba6f7", "#a6e3a1", "#f38ba8", "#eba0ac", "#f5e0dc", "#b4befe"]
age = ["#a6e3a1", "#94e2d5", "#cba6f7", "#fab387", "#f38ba8"]

[roles]
base = "#1e1e2e"
mantle = "#181825"
crust = "#11111b"
surface1 = "#45475a"
surface2 = "#585b70"
overlay1 = "#7f849c"
subtext = "#a6adc8"
text = "#cdd6f4"
accent = "#f9e2af"
title = "#b4befe"
link = "#74c7ec"
red = "#f38ba8"
green = "#a6e3a1"

[classes]
code = "#89b4fa"
media = "#f5c2e7"
archives = "#fab387"
data = "#94e2d5"
binaries = "#cba6f7"
docs = "#a6e3a1"
other = "#6c7086"
```
