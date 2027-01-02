# view

`view` opens the interactive viewer on a path in the terminal: a header with four tabs (treemap,
list, largest, types), the path's breadcrumb, the current pane, a `selected` panel with the
selection's facts, and a key line. A user moves on the map, zooms, filters, marks items for the
Trash and reviews them, and quits with the terminal as it was.

## Sub-features

- `view-tabs` switches the pane with `1` `2` `3` `4`: `treemap · `, `list · `, `largest · `, `types · `.
- `view-move` moves the selection with the arrows or `hjkl`, `⏎` opens, `⌫` goes up, `z`/`Z`/`0` zoom.
- `view-uncharged` marks a file whose bytes count at another hard link or clone `uncharged`, with a
  share of 0: in the list and the largest files in the bar's place, in the `selected` panel after
  the size.
- `view-help` shows the keys with `?` (the `keys` box, `this help`), and closes on `?` or Esc.
- `view-facts` shows the selection's full facts with `i`.
- `view-copy` copies the path with `y` (OSC 52, and `copied …` on the key line).
- `view-reveal` shows the selection in the file manager with `o`.
- `view-mark` marks the selection with `d` (`✕` before its name, `N marked · SIZE` on the key
  line).
- `view-review` opens the mark pane with `D` (`mark pane · N marked`, `Type yes to move them to
  the Trash`); Esc closes it and keeps the marks.
- `view-filter` filters by a glob with `/`.
- `view-rescan` rescans the root and reloads with `r`.
- `view-quit` quits with `q` or Ctrl-C, exit 0, the terminal restored.
- `view-refuse` refuses to start off a terminal (exit 2).

## How to get to it (user POV)

- `duscope view PATH` in a terminal; `duscope view` reads the newest saved scan.
- `duscope scan -i PATH`.

## Driving it with verify-duscope

Preconditions:

- A fresh run root and `BIN` from `doctor.sh` (a debug build: `view-drive.py` refuses another).
- The viewer names `$TREE` or a path inside it; `view-drive.py` refuses any other path, a
  command line without one, and an `env` prefix.
- Every key the viewer gets goes through `view-drive.py`; it answers the terminal's questions
  (colour, device attributes, cursor position) the way a terminal does.

- **Open and look.** Run
  `"$V"/view-drive.py "$ROOT" map -s 'wait:treemap · ' -s 'wait:big.bin' -s snap:map -s key:q -s exit:0 -- "$BIN" view "$TREE"`.
  It passes 5 steps; `map.map.screen.txt` shows the header's `1 treemap  2 list  3 largest  4 types`,
  a frame `data · ` holding `big.bin · 256K`, and the `selected` panel naming `big.bin`.
- **Tabs and help.** Steps `wait:treemap · `, `key:3`, `wait:largest · `, `wait:big.again`,
  `key:?`, `wait:this help`, `key:?`, `gone:this help`, `key:q`, `exit:0`. The largest pane
  lists the 8 files, `big.bin` first; the help box lists `q Ctrl-C    quit`; the exit step
  records the main screen, the cursor shown, mouse and bracketed paste off.
- **A hard link counted elsewhere.** `twice/big.again` is a link of `data/big.bin`, which carries
  the bytes. Steps `wait:treemap · `, `key:3`, `wait:largest · `, `wait:uncharged  0%`, `key:j`,
  `wait:256 KiB · uncharged`, `wait:0.0%`, `snap:uncharged`, `key:q`, `exit:0`. In the largest pane
  `big.bin` has its bar and share; `big.again`, the row under it, has the same size, `256K`, and
  `uncharged  0%`; the `selected` panel gives it `parent` and `scan` `0.0%`, as
  `tree "$TREE" --json` gives it `pct_of_parent` and `pct_of_root` 0.0 and the flag `uncharged`.
- **Facts.** After `wait:treemap · `, `key:i` then `wait:--attrs full`: the facts panel's last
  line, `attrs     basic · --attrs full`.
- **Copy.** `key:y`, `wait:copied `: `NAME.transcript.txt` holds `OSC 52 clipboard write`
  with the path in base64.
- **Reveal, never for real.** `key:o` after `wait:treemap · `. `view-drive.py` always sets
  `DUSCOPE_TEST_OPENER`, so the viewer writes the command it would start to `NAME.opened.txt` in
  the evidence directory: `open -R <path>` on macOS,
  `dbus-send --session --print-reply … org.freedesktop.FileManager1.ShowItems array:string:file://<path> string:`
  on Linux; nothing opens.
- **Mark and review, move nothing.** `wait:treemap · `, `key:3`, `wait:largest · `, `key:d`,
  `wait:1 marked · 256K`, `wait:✕ big.bin`, `key:D`, `wait:mark pane · 1 marked`,
  `wait:Type yes to move them to the Trash`, `snap:review`, `key:Esc`, `gone:mark pane`,
  `key:q`, `exit:0`. The review lists `trash  256.0 KiB    0 B` and the path (the hard link keeps
  the bytes: nothing is freed); `data/big.bin` is still there.
- **Off a terminal.** `"$V"/cli.sh "$ROOT" view-pipe -- "$BIN" view "$TREE"`: exit 2,
  `view-pipe.stderr.txt` says `the viewer draws on a terminal, and stdout is not one`.

## Gotchas

- Wait on text that does not depend on the run root's path. At 80 columns the header, the
  pane's title and the `selected` panel cut the path with `…` (a macOS `$TMPDIR` is long:
  `/var/folders/…/T/…`), so a wait on `$TREE` never matches; `treemap · `, `largest · `,
  `big.bin`, `this help` do on both platforms.
- `o` without `DUSCOPE_TEST_OPENER` starts the real file manager (Finder on macOS, the session's
  file manager over D-Bus on Linux); the knob works in debug builds alone. `view-drive.py` sets
  it, and refuses any build but debug and any path outside `$TREE`; never drive the viewer
  another way.
- `D` and a typed `yes` with `⏎` move the marked items to the Trash. Like `clean --yes`, only a
  debug build keeps that to the run: on macOS it refuses (`trash_unavailable`), on Linux the item
  goes to `$ROOT/xdg/data/Trash`. The recipes here stop at the review.
- A step's text is matched on the whole screen once the viewer has drawn nothing for 50 ms; a
  word that appears in two panes matches the first. Pick text of one pane (`largest · `, not
  `largest`).
- The viewer reads the newest saved scan of the path, the one saved last, though the run's clock
  makes every scan show the same start: for an earlier one, pass its id (`view --scan ID`).
- The viewer asks the terminal its background colour; `view-drive.py` answers dark. A light
  answer changes the theme, not the text.
- macOS and Linux draw the same text; the reveal command and the Trash's end state differ, as
  above.
