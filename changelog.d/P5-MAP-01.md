### Changed

- The built-in packs' `--color-by folder`, `level` and `age` colours, and Gruvbox's data colour and the light pack's link colour, changed so that no tile is filled in the colour the viewer draws its cursor in (`accent`) or the borders of its path (`link`), and no border colour equals a class colour at 256 colours. Mocha's cycle takes red and rosewater where it had yellow and sapphire, and its age ramp mauve where it had yellow; Tokyo Night, Dracula and Gruvbox change likewise. `docs/rules.md`'s example theme is the new Mocha.
- A theme file (`--theme PATH`, `DUSCOPE_THEME`) is refused with `usage` (exit 2) where a class, `cycle` or `age` colour, or the tint every second sibling takes of one, equals `accent` or `link`, naming each clash (`cycle colour 7 = accent`). Both this rule and the one that keeps border colours off the class colours now compare colours at 256 colours too, as the map is drawn where `COLORTERM` does not say the terminal has 24-bit colour (`link = data at 256 colours`).
- Under `--pool-files` a folder's files tile follows `--color-by`: its top-level folder's colour, its depth's, or the newest file's age, where it always took its files' class colour. The viewer's "by top folder" legend gives the root's files tile the colour the map draws it in.

### Fixed

- A name holding an emoji variation selector (`❤️`, `☀️`), a skin-tone modifier (`👍🏽`) or a zero-width joiner sequence no longer moves the rest of its row in the map or garbles its label in the viewer: a selector or modifier that would change how wide the emoji is drawn is left out, so the glyph takes the columns it was counted in whether the terminal measures each character or the whole sequence.
- A name cut from the front (the viewer's paths) no longer leaves a combining accent on the `…`.
- The map's `next:` line is measured in columns, so a path in wide characters or holding a control character no longer cuts a command in the middle; a first command too long for the row ends in `…`.
- The pooled sum under `--pool-files` saturates where files' sizes add past 16 EiB, where a debug build panicked and a release build wrapped.
- Labels: a pooled tile of one file reads `1 file`; a size that rounds to 1024 of a unit is the next one (`1.0M` for 1,048,575 bytes, not `1024K`); sizes reach `E` (`16E`, not `16384P`); a box with room for no character of its name draws its outline without a lone `…`, and a `no-color` leaf the class letter alone.
