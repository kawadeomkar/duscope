---
name: verify-index-roundtrip
description: Check that a saved index reads back as the scan that wrote it. Property tests and a bounded exhaustive pass generate trees, scan them with the real walk, save them with the real writer, open them with the real reader, and hold every column of every table and every way the verbs read a saved scan to the scan's own values. Use before merging any change to crates/duscope-core/src/index/ (the writer, the reader and its range reads, schema.sql), to the arena or roll-up fields the writer reads (crates/duscope-core/src/arena.rs, rollup.rs, accounting.rs), to docs/index-format.md, to the export walk or the ncdu and .gpscan exporters and importers in crates/duscope-core/src/interchange.rs and interchange/, or to a query plan that reads the file with SQL of its own (crates/duscope-core/src/query/).
---

# Verify that a saved index reads back as the scan that wrote it

## The promise, and the harm when it breaks

**Property.** For every tree the generator makes, the index `IndexWriter::write` saves, opened again with
`Index::open`, holds that scan: each table and column as docs/index-format.md lays it out, and each answer the
reader gives (entries, names, children, volumes, exclusions, errors, tallies, and the answers of `summary`,
`by-type`, `top` and `tree`, limited and page by page) equal to what the scan itself holds. An import is held to
what the importer read: the scan exported as ncdu's JSON or a `.gpscan` and imported again.

**Harm.** A fact the writer drops or the reader misreads is a wrong answer, with exit 0, from every verb that
reads a saved scan (`top --scan`, `diff`, `explain`, `scans`, the viewer, the MCP tools), and nothing else
in the test suite compares the two sides field by field.

## Does the change touch the verified code?

Last confirmed against: the commit `P5-TEST-11: …` squash-merges as on main, 2026-12-31; the code it read is
its branch's, whose base is 96bb4c54. Run, with
`base=$(git log -1 --format=%h --grep='^P5-TEST-11: ' origin/main)`:

    git diff --stat "$base" -- crates/duscope-core/src/index.rs crates/duscope-core/src/index/ \
      crates/duscope-core/src/arena.rs crates/duscope-core/src/rollup.rs crates/duscope-core/src/accounting.rs \
      crates/duscope-core/src/interchange.rs crates/duscope-core/src/interchange/ crates/duscope-core/src/query/ \
      crates/duscope-walk/src/entry.rs docs/index-format.md

If it lists nothing but `index/roundtrip*`, the check still describes the code. Otherwise run it (next
section): a column, a reader field or a table the check does not name fails it on its own (see "Extend").
Then read the diff for a new way into the reader, a new writer of an index, or a new fact of the arena that
the writer stores; each needs a line in the coverage record below and a comparison.

Move "Last confirmed against" forward only after the check passes on the commit you name and the coverage
record names every writer, access path and stored fact at that commit; never because the tests passed alone.

## Run it

    cargo test -p duscope-core --lib index::roundtrip   # the part `just check` runs
    just verify-index                                   # that part, then the deeper run

In debug, as `just check` builds them, measured 2026-12-31 with no other build or test running: the first part's ten
tests take 4.09 to 4.11 s on macOS (Apple silicon, n = 3) and 8.32 to 12.50 s on Linux (8 cores, n = 12, in two
sessions an hour apart), `p5_test_11_every_tree_of_up_to_three_entries_reads_back` setting the time; the deeper
run's three tests take 4.1 min on macOS (n = 1) and 10.3 min on Linux (n = 1).
`just test-pkg P5-TEST-11` runs the first part too, after building every test of the workspace. Run the deeper
run before merging a change to the writer, the reader, the schema or the importers. Its three tests are
`#[ignore]`d and named in the recipe, which fails if any goes missing. No workflow runs it yet: run it by hand.

| Test | What it scans | Cases |
|---|---|---|
| `p5_test_11_a_saved_index_reads_back_as_the_scan_that_wrote_it` | proptest: a tree of up to 40 entries, a scene, the metadata, a scan or an import | 40, plus the saved cases |
| `p5_test_11_every_tree_of_up_to_three_entries_reads_back` | every tree of up to 3 entries of 5 kinds (a directory, a file, a hard link, an unreadable directory, an excluded one) | 241 trees |
| `p5_test_11_a_stopped_save_leaves_no_index` | `IndexWriter::write_until` stopped before it starts: no file is left | 1 |
| `p5_test_11_the_round_trip_names_every_column_of_the_schema` | the schema's tables and columns against the check's list | 1 |
| `p5_test_11_equal_files_rank_by_path_on_every_page` | 20 files, most of one size, in nested directories whose path order is not their id order: `top --files` at each limit, page by page, and each plan | 1 |
| `p5_test_11_a_saved_import_with_modes_reads_back` | a fixed ncdu import with modes: files without an extension, with an execute bit and without, beside files of four other classes | 1 |
| `p5_test_11_a_saved_imports_allocated_by_type_puts_an_executable_without_an_extension_in_other`, `p5_test_11_a_saved_scans_subvolume_share_counts_a_bind_mount_on_its_own_device`, `p5_test_11_a_saved_import_reads_a_mount_its_file_left_unentered_as_entered`, `p5_test_11_a_saved_scan_ranks_a_file_allocated_past_2_63_bytes_last` | the four answers held out, pinned (see "Held out until fixed") | 1 each |
| `p5_test_11_deeper_a_saved_index_reads_back_as_the_scan_that_wrote_it` | proptest: up to 120 entries (`just verify-index`) | 1,500 |
| `p5_test_11_deeper_every_tree_of_up_to_five_entries_reads_back` | every tree of up to 5 entries of the same 5 kinds (`just verify-index`) | 13,901 trees |
| `p5_test_11_deeper_deep_and_wide_trees_read_back` | a chain of 300 directories, past the reader's block of 256 ids, and 600 files in the last (`just verify-index`) | 1 |

The tree counts are worked out apart from the enumeration (1 + 5 + 30 + 205 + 1,530 + 12,130), so a change to
it shows. A failing proptest case is saved in crates/duscope-core/proptest-regressions/index/roundtrip.txt and
replayed first on every run; commit it.

## What "the same" means

Each side is held to the scan's own values (the arena, the roll-up, `ScanMeta`, the tree's volumes), worked out
in crates/duscope-core/src/index/roundtrip/want.rs and tables.rs from the format's words: literal flag bits
(`want::storage_bits` maps each storage flag by its name to the format's bit, `sparse` 1 to `subvolume` 128, never
through the walk's `Flags` values, and stops on a flag the format does not name; 4096 for a later link, never
the writer's `LATER_LINK`), kind and reason texts, the `files.ext` rule as a table of names and their
extensions, unsigned values as the signed integer with the same bits. No conversion the writer and the reader
share stands on both sides, so a bug in one cannot cancel out.

**The file** (roundtrip/tables.rs): every row of `scan_meta`, `scan_volumes`, `dirs`, `files`, `hardlinks`,
`clones`, `shared_members`, `scan_errors` and `type_stats`, read with plain SQL, column by column, with the
columns in the schema's order. A difference names the table, the row's key, the column and both values.

**The reader** (roundtrip/reads.rs), through each way the verbs read a saved scan:

| Way in | Functions | Held to |
|---|---|---|
| open and metadata | `Index::open`, `Index::meta`, `version`, `attrs`, `full_attrs`, `imported`, `times_absent`, `holds_ctimes`, `size_measure`, `holds_modes`, `len`, `root_path`, `failure`, `quick_check` | `ScanMeta`, the arena |
| an entry by id | `TreeView::node` in order, then on a fresh `Index` in reverse, odd and even ids; `Index::read_alone`; `Index::read_in_block` apart and joined, from each block's start | the expected `Node`, field by field |
| names and paths | `TreeView::name`, `TreeView::path`, `Index::lookup`, `Index::below_root` | the arena's name bytes and paths |
| children | `TreeView::child_dirs`, `Index::dirs_in` (`DirRow`), `Index::files_named` (`FileRow`) | the arena's directories and files |
| range reads | `interchange::walk` over the whole scan (`Row`, `DirFacts`), which holds each row to its range (crates/duscope-core/src/index/reader/range.rs) | each entry, and each directory's totals |
| volumes and what was left out | `Index::volumes` (`IndexVolume`), `excluded`, `entered`, `unreadable_dirs`, `errors_under`, `scan_errors` | the tree's volumes, the arena's skips and errors |
| per-entry lookups | `Index::first_link`, `Index::dir_dev`, `TreeView::owner`, `Index::rows` | the roll-up's links, the devices, owners, row counts |
| subtree tallies | `TreeView::volume_roots`, `subvolume_roots`, `automount_points`, `dataless` (`VolumeRoot`) | the format's definitions: where `dirs.dev` changes, bit 7, bit 14, bit 2 |
| answers of each directory | `query::summary` and `query::by_type` (allocated and apparent bytes) of every directory's `Subtree` | the same query over `ArenaView` |
| answers of the whole scan | `query::by_type` by file count reversed with a limit, by newest file, by name and with a filter, which walk a saved scan's nodes where the default reads `type_stats`; `query::tree` to a depth with a limit, by file count reversed, by path with a filter and `min_pct`, by newest with a limit | the same query over `ArenaView` |
| ranked, page by page | `query::top`: the largest files at the default limit of 25 and at limits of 1, 2 and 3 that cut through runs of equal sizes; to depth 1; with these `query::Filters` alone, which the plans read as a cut: `kinds` file with `min_size` 1; `kinds` symlink and other; `max_size` 4,096 with `min_depth` 2 and `max_depth` 3; modification times from `after` 1 ns to `before` 13 ns; `before` 0 (before 1970); by path and reversed (two pages each); the directories at the verb's depth and to depths 2 and 3, cut through and not; each side following its own `next` cursor to the last page (24 at most). A saved scan ranks the files with `Index::largest_files_past` (crates/duscope-core/src/query/plan.rs) | the same pages over `ArenaView` |
| each plan | `Index::largest_files` with `Plan::Range`, `Plan::Walk` and `Plan::Dirs` forced, of the root and each directory with files of its own, to any depth and to depth 1, at a limit of 2 | `query::top_rows` of that directory's `Subtree` over `ArenaView` |

The reader's types are destructured whole, with no `..`: `Node`, `ScanMeta`, `IndexVolume`, `interchange::Row`,
`interchange::DirFacts`, `DirRow`, `FileRow`, `VolumeRoot`, `SummaryBytes`, and the arena's `EntryView`,
`DirRec` and the walk's `VolumeInfo` where the expectation is built.

### Different by design

Each of these is compared as the format states it, not skipped:

| What | The scan | The saved scan | Where it is stated |
|---|---|---|---|
| sockets, FIFOs, devices, unknown kinds | their kind | `files.kind` `other`, read as an unknown kind | docs/index-format.md, `files.kind` |
| a directory's sizes and counts | its own entry's | its subtree's totals; `dir_count` counts itself | `dirs` table |
| the root's name | the last component of its path | `dirs.name` holds the whole path; `TreeView::name` gives the last component | `dirs.name` |
| an import's change time, access and creation times | not held | `ctime`, `atime`, `btime` NULL; a node reads no change time | "An import holds what its file held" |
| an import's link count its file left out | not held | `nlink` NULL, read as 0; `hardlinks.nlink` the links it lists, at least 2 | `files.nlink` |
| an import's owners and modes | as its file gives them | kept, its `attrs` still `basic` | `scan_meta.attrs` |
| a volume whose sizes the scan did not read | sizes 0 (`total_bytes` 0 says so) | `total_bytes`, `free_bytes` and `used_bytes` NULL | docs/index-format.md, `scan_volumes`, the `total_bytes` row ("NULL where the scan read no sizes for it") |
| a node's flags | every storage flag | bits 0 to 7; the index's bits (256 and up) read as `upper_bound`, `unreadable`, `automount`, `linked_away` | the flags table |
| `Index::volumes` | every volume field | no `mnt_id`, case or normalization facts, no FSEvents mark; those are held in the file's columns | `scan_volumes` |

The tallies are held to the format's definitions rather than to `ArenaView`, which finds a volume's start by
the walk's crossings: the two agree except for a bind mount on its parent's device (the second answer below).

## Held out until fixed

Each answer below is held out of the comparison only where it shows, and a test pins it on a smallest tree
that shows it. When its fix lands, the pinning test fails: delete it and the function that holds the
answer out, as the test's doc says.

1. **`by-type` of a saved import that holds modes** (ncdu's `-e`), until by-type reads modes on every path: a
   file without an extension and with an execute bit is `other` in allocated bytes, which `by_type` reads from
   `type_stats` and gates on `full_attrs()` (an import's `attrs` is `basic`), and `binaries` in apparent bytes,
   a filter or the treemap's colours, which read each node's mode, as the import itself does. Held out by
   `reads::held_out_import_executables`, in the queries a saved scan answers from `type_stats` alone (allocated
   bytes, no filter, not by the newest file): where the two answers differ, the saved import's rows are held to
   the scan's with those files alone read without their execute bits (`reads::Reading::without_execute_bits`),
   so every other file's class is still compared; every other `by-type` query is compared as it is. Pinned by
   `p5_test_11_a_saved_imports_allocated_by_type_puts_an_executable_without_an_extension_in_other`.
2. **A bind mount in a saved scan**, until a volume starts at a mount root: a saved scan finds a volume's start
   where `dirs.dev` changes, so a mount on its parent's device (`mount_root` set) starts none; `summary` of a
   subvolume that holds one counts the mount's bytes in the subvolume's share, where the scan counts them out,
   and where the bytes below a directory pass 2^64 - 1, so that its totals stop there, the share of the
   mount's device differs too. Held out by `reads::held_out_bind_mounts` (`reads::BindHeldOut`): the
   subvolumes' shares where a subvolume at or below the directory holds such a mount, and the share of the
   mount's device where the totals stop; the rest of `summary` is compared. Pinned by
   `p5_test_11_a_saved_scans_subvolume_share_counts_a_bind_mount_on_its_own_device`.
3. **A mount an import's file left unentered**, until an import saves the mounts its file left unentered:
   ncdu's file marks a mount the tool did not enter (`excluded` `otherfs`, `kernfs` or `frmlnk`), the importer
   reads it so, and the saved import keeps no mark for it: `Index::entered` says it was entered, and the export
   drops the mark. Held out by `reads::held_out_import_unentered_mount`, for an import's skipped mounts alone,
   in both: `Index::entered`, and the export's `excluded`, whose expectation for an import is the importer's
   skip. Pinned by `p5_test_11_a_saved_import_reads_a_mount_its_file_left_unentered_as_entered`.
4. **A file's allocated size past 2^63 - 1**, until a file's allocated size is bounded below 2^63: the format
   bounds a file's apparent size (a signed `st_size`) and not its allocated size, which the walk takes from the
   platform's block count. A saved scan ranks its files in SQL, where such a size reads as less than 0, so
   `top --files` of a saved scan ranks the file last, below the empty files, and the scan ranks it first. Held
   out by `reads::held_out_allocated_past_signed`, in the rankings by allocated bytes alone: where the scan
   holds such a file, its files by allocated bytes are asked from a byte up on both sides and the scan's side
   reads those files as empty (`reads::Reading::allocated_as_zero`), so the rest of each ranking is compared.
   Pinned by `p5_test_11_a_saved_scan_ranks_a_file_allocated_past_2_63_bytes_last`.

## Coverage record

**Writers of an index.** Every production save goes through `IndexWriter::write_until`
(crates/duscope-core/src/index/writer.rs), by `write_index_with` in duscope/src/verbs/scan.rs:
- `scan` (`scan::save`, `scan::write_index`);
- the list verbs' implicit save and `query` (duscope/src/verbs/source.rs, duscope/src/verbs/query.rs);
- `rescan`, full or incremental (duscope/src/verbs/rescan.rs), and the viewer's rescan
  (`scan::write_index_in_viewer`): an incremental rescan splices the arena first and saves it with the same
  writer; the splice is held to a full scan by `p5_core_01_a_merged_index_equals_a_full_scan_after_scripted_changes`
  and `p5_core_08_a_merge_of_many_grafts_equals_a_full_scan` (crates/duscope-core/src/rescan/incremental/tests.rs);
- `import` (duscope/src/verbs/import.rs): the importers build an arena and save it with the same writer.

The check calls `IndexWriter::write` and `IndexWriter::write_until` directly, and for an import the importer
itself, `interchange::import::import`, on the scan's own export.

**The writer's functions it exercises:** `IndexWriter::write`, `write_until`, and the rows they write:
`meta_rows`, `volume_rows`, `entry_rows` (`insert_dir`, `dir_flags`, `signed`, `ctime`, `nlink`, `imported`,
and `query::kind_name` and `rules::ext`, which it borrows), the shared tables and `type_rows`, and the indexes
of schema.sql.

**The generator** (roundtrip/tree.rs) serves a tree from memory through the `Provider` trait to the real
`walk_with`, with `WalkOptions` as `scan` sets them (`Tree::options`): every kind of entry; names that are not
UTF-8 and every `files.ext` case; roots at `/r`, `/scan/r\xffoot` and `/`, and a file as the root; a file's
apparent size up to 2^63 - 1 (a signed `st_size`, docs/index-format.md) and its allocated size up to 2^64 - 4,096,
whose sums pass 2^64 - 1, and times before 1970; hard links of three inodes; clones and `may_share` files; storage
flags; `--attrs full` owners, modes and times or none; directories that cannot be read (EACCES, ENOENT, EIO) and
entries that cannot be examined or vanish; exclusions as `scan` makes them (an exclude glob, a `CACHEDIR.TAG`
under `--exclude-caches`, a home's containers under `--skip-containers`); mounts of the local, overlay, kernel and
network classes, bind mounts, firmlinks, subvolumes mounted or not, untriggered automount points; volumes with
sizes read or not.

An import (`Source::Import`) is the scan written by `interchange::ncdu::write` (its link counts or modification
times left out, as some files leave them) or by `interchange::gpscan::write`, and read back by
`interchange::import::import`; the saved import is held to the arena the importer built: no change time, one
size, a `.gpscan`'s names as it reads them. An import's root is a directory, as the ncdu importer requires, and
it holds no file near 2^63 bytes: an importer's sizes add up to 2^63 - 1 bytes at most.

**Not covered:**
- folder hard links, which a scan records now; a later package adds them to the check;
- files `import` reads that duscope's exporters do not write (other tools' ncdu and `.gpscan` files, gdu's
  JSON), which the importers' own tests cover;
- an incremental rescan's splice, held by the two tests named above;
- SQL of a verb's own outside the answers above: `explain`, `clean`, `stale`, `diff`, `scans --check`,
  `query --sql`, the viewer;
- `caches` and `projects`: the generator's names match no cache or project rule, so either verb would compare
  two empty answers; a generator that makes them is a follow-up;
- by-type's directory rules (the `[dir]` rules of crates/duscope-core/src/rules/classes.toml, such as
  `node_modules` or `*.framework`, which class every file below the directory): no generated name matches one,
  so a saved scan never reads them and a break in that read passes the check;
- the order `query::ties` gives rows whose keys tie, which both sides take from it: the check holds the saved
  scan to the arena's order (path order unlike id order, in the equal-files test), and the module's own tests
  hold the order;
- a bind mount that loops back (`bind_cycle`) and a firmlinked skip, which leave no mark in an index, nor in a
  live answer, and are not generated;
- skips a platform provider decides itself, beyond the walk's own exclusions;
- damaged or crafted files, which the `index_rows` fuzz target and the reader's tests cover.

## A real bug or a comparison error?

A difference is a real bug when the scan's value is what docs/index-format.md says the file holds and the reader
or the file says otherwise. It is a comparison error when the expectation in want.rs or tables.rs misreads the
format, or when the generator makes a tree no provider can report (a skip the walk does not count, a device no
mount has, a file whose apparent size is 2^63 bytes or more, past a signed `st_size`). A file whose allocated size
passes 2^63 - 1 is no such tree: the format does not bound it, and the fourth answer above is a real one. Fix a
comparison error in the check, and say what was wrong. Never weaken a comparison or narrow the generator to make a
real bug pass: report it with the shrunk counterexample in the code's words (the tree, the field, the two values),
hold it out only where it shows and pin it, as the answers above are held out and pinned, and leave product code
alone unless the user asks for a fix.

## Extend: when the format gains a field

- **A column**: `p5_test_11_the_round_trip_names_every_column_of_the_schema` fails until the column is in
  `tables::TABLES`, in the schema's order; then the row builder of its table in tables.rs (`meta_rows`,
  `volume_rows`, `entry_rows`, `shared_rows`, `error_rows`) must give its value from the scan's own facts, or
  every saved row fails on it. A `scan_meta` key goes in `meta_rows`.
- **A field of a reader type** (`Node`, `ScanMeta`, `IndexVolume`, `Row`, `DirFacts`, `DirRow`, `FileRow`,
  `VolumeRoot`): reads.rs and want.rs stop compiling where they destructure or build it; compare the field
  there against the arena's own value, not through the reader's conversion.
- **A new fact of the scan** (an `Entry`, `VolumeInfo` or arena field the writer stores): make the generator
  report it in tree.rs (`What`, `Tree::add`, `volume`), then expect it in want.rs.
- **A new way into the reader** that a verb uses: add a function to reads.rs, call it from `differences`, and
  add a row to the table above.
- **A new writer of an index**: add it to the coverage record; if it does not go through
  `IndexWriter::write_until`, it needs a comparison of its own.

## Each check is seen to fail

Each was applied as a scratch patch to the product code, caught by the part of the check in `just check`, and
reverted:

| Variant | Patch | Caught by |
|---|---|---|
| dropped column | `entry_rows` writes `files.gid` as NULL | `files … gid`, `export row … gid`, `owner` |
| two columns swapped | `file_from_row` reads `atime` and `btime` the other way round | `node … atime_ns`, `btime_ns` |
| off by one, first id | `automount_points` counts from `?1 + 1` | `automount_points` (proptest) |
| off by one, last id | `dataless` counts to `?2 - 1` | `dataless` (proptest) |
| signed and unsigned | `unsigned` reads a value past `i64::MAX` as 0 | `node … allocated`, `apparent` |
| a name not UTF-8 mangled | the files' `name` written through `String::from_utf8_lossy` | `files … name`, `name`, `path`, `lookup` |
| a helper the writer and reader share | `LATER_LINK` moved from 4096 to 32768 | `files … flags` alone: the reader reads it back through the same constant |
| two walk flags swapped | `Flags::SPARSE` and `Flags::COMPRESSED` swap bits in crates/duscope-walk/src/entry.rs | `files … flags` (the expectation maps each flag by name to its bit) |
| a ranked page off by one | `Index::largest_files_past` ranks with `LIMIT {cap} OFFSET 1` | `top files … page`, `Range`, `Walk` and `Dirs of …` (the equal-files test and the proptest) |
| an import's class misread | `by_type`'s `type_stats` read counts `.txt` as `other` in an import that holds modes | `by-type of 0 …, held out` in `p5_test_11_a_saved_import_with_modes_reads_back`, on each of 3 runs |
| by-type's walk gates modes as its `type_stats` read does | `by_type::classify` passes `view.full_attrs() && executable(node.mode)` | `by-type … in Apparent bytes`, by newest file, by name, in the import with modes, the pinned by-type test and the proptest, on each of 2 runs |
| a time window's start read as exclusive | the plans' `rest` (crates/duscope-core/src/query/plan.rs) writes `f.{time} > after` | `top files modified from 1 ns to before 13 ns` (the equal-files test and every tree of 3), on each of 2 runs |
| a time window's end read as inclusive | the plans' `rest` writes `f.{time} <= before` | `top files modified before 1970` and `… from 1 ns to before 13 ns`, in four of the ten tests |

A scratch field on `Node` and on `IndexVolume` stops reads.rs and want.rs from compiling (E0027 "pattern does
not mention field", E0063 "missing field").
