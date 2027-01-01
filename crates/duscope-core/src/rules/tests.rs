//! P1-CORE-04: the vendored tables against the fixture tree, the loaders'
//! errors, the compiled cache rules and the examples in `docs/rules.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use duscope_testkit::TestEnv;
use duscope_walk::{DirId, Kind, ScanEvent, WalkOptions, walk};

use super::{Caches, Class, Classes, Confirm, MarkersIn, Regenerable, ext};
use crate::CoreError;
use crate::config::{CHECKED_GLOB_TEXT, CHECKED_GLOBS};

/// The fixture tree: every directory as its path's components below the
/// root, and the names of the files in each directory.
struct Tree {
    dirs: Vec<Vec<Vec<u8>>>,
    files: BTreeMap<Vec<Vec<u8>>, BTreeSet<Vec<u8>>>,
    root: PathBuf,
}

fn fixture_tree(env: &TestEnv) -> Tree {
    let root = env.fixtures().root();
    let mut paths: BTreeMap<DirId, Vec<Vec<u8>>> = BTreeMap::new();
    let mut dirs = Vec::new();
    let mut files: BTreeMap<Vec<Vec<u8>>, BTreeSet<Vec<u8>>> = BTreeMap::new();
    walk(&root, &WalkOptions::default(), |event| {
        if let ScanEvent::Entry(entry) = event {
            if entry.dir == Some(DirId::ROOT) {
                paths.insert(DirId::ROOT, Vec::new());
                return;
            }
            let mut path = paths[&entry.parent].clone();
            path.push(entry.name.as_bytes().to_vec());
            match entry.dir {
                Some(id) => {
                    paths.insert(id, path.clone());
                    dirs.push(path);
                }
                None if entry.kind != Kind::Dir => {
                    files
                        .entry(paths[&entry.parent].clone())
                        .or_default()
                        .insert(entry.name.as_bytes().to_vec());
                }
                None => {}
            }
        }
    })
    .unwrap();
    Tree { dirs, files, root }
}

impl Tree {
    /// Whether a directory strictly above `dir` holds a file `name`.
    fn has_marker(&self, dir: &[Vec<u8>], name: &str) -> bool {
        (0..dir.len()).any(|len| {
            self.files
                .get(&dir[..len])
                .is_some_and(|names| names.contains(name.as_bytes()))
        })
    }

    /// Whether `dir` holds a `CACHEDIR.TAG` that starts with the signature.
    fn cachedir_tag(&self, dir: &[Vec<u8>]) -> bool {
        let mut path = self.root.clone();
        for part in dir {
            path.push(std::str::from_utf8(part).unwrap_or("?"));
        }
        fs::read(path.join("CACHEDIR.TAG"))
            .is_ok_and(|bytes| bytes.starts_with(b"Signature: 8a477f597d28d172789f06886806bc55"))
    }
}

/// A `/`-separated path as components.
fn path(p: &str) -> Vec<&[u8]> {
    p.split('/').map(str::as_bytes).collect()
}

fn parts(path: &[Vec<u8>]) -> Vec<&[u8]> {
    path.iter().map(Vec::as_slice).collect()
}

/// Directory rules the fixture tree has no directory for yet; each is
/// checked by `p1_core_04_the_proposal_examples_classify_as_listed`.
const NOT_IN_FIXTURE: [&str; 1] = ["*.dSYM"];

#[test]
fn p1_core_04_the_fixture_tree_exercises_every_rule() {
    let env = TestEnv::new();
    let tree = fixture_tree(&env);
    let caches = Caches::vendored();
    for rule in caches.rules() {
        let hit = tree.dirs.iter().any(|dir| {
            rule.matches(
                &parts(dir),
                |m| tree.has_marker(dir, m),
                tree.cachedir_tag(dir),
            )
        });
        assert!(
            hit,
            "no fixture directory exercises the cache rule {:?} {:?}",
            rule.name, rule.confirm
        );
    }
    let classes = Classes::vendored();
    for key in classes.dir_rules() {
        let single = Classes::parse(&format!("[dir]\n{key:?} = \"data\"\n"), "test").unwrap();
        let hit = tree
            .dirs
            .iter()
            .any(|dir| single.of_dir(&parts(dir)).is_some());
        if NOT_IN_FIXTURE.contains(&key) {
            assert!(
                !hit,
                "the fixture tree now exercises {key:?}: take it out of NOT_IN_FIXTURE"
            );
            continue;
        }
        assert!(
            hit,
            "no fixture directory exercises the directory rule {key:?}"
        );
    }
    // A name without its marker is not a cache: go-mod/vendor has no
    // composer.json.
    let go_vendor: Vec<Vec<u8>> = ["home", "Projects", "go-mod", "vendor"]
        .map(|s| s.as_bytes().to_vec())
        .to_vec();
    assert!(tree.dirs.contains(&go_vendor));
    assert!(
        caches
            .matching(
                &parts(&go_vendor),
                |m| tree.has_marker(&go_vendor, m),
                false
            )
            .is_none()
    );
}

#[test]
fn p1_core_04_the_vendored_tables_load() {
    let classes = Classes::vendored();
    assert_eq!(classes.of_ext("tar.gz"), Some(Class::Archives));
    assert_eq!(classes.of_ext("rs"), Some(Class::Code));
    assert_eq!(classes.of_ext("nope"), None);
    assert_eq!(classes.of_dir(&path("x/node_modules")), Some(Class::Code));
    assert_eq!(
        classes.of_dir(&path("repo/.git/objects")),
        Some(Class::Data)
    );
    assert_eq!(
        classes.of_dir(&path("A/Sparkle.framework")),
        Some(Class::Binaries)
    );
    assert_eq!(
        classes.of_dir(&path("Example.app/Contents/MacOS")),
        Some(Class::Binaries)
    );
    assert_eq!(
        classes.of_dir(&path("Example.app/Contents/Resources")),
        None
    );
    // Every extension key is one the ext rule produces, and every class is
    // used.
    let used: BTreeSet<Class> = classes.ext_rules().map(|(_, class)| class).collect();
    assert!(
        Class::ALL
            .iter()
            .filter(|c| **c != Class::Other)
            .all(|c| used.contains(c))
    );

    let caches = Caches::vendored();
    assert_eq!(caches.rules().len(), 20);
    let tag = caches
        .rules()
        .iter()
        .filter(|r| r.confirm == Confirm::CachedirTag)
        .count();
    assert_eq!(tag, 1);
    assert!(
        caches
            .rules()
            .iter()
            .all(|r| r.regenerable_by != Regenerable::Unknown || r.confirm == Confirm::CachedirTag)
    );
}

#[test]
fn p1_core_04_the_proposal_examples_classify_as_listed() {
    // The examples column of the proposal's class table.
    let classes = Classes::vendored();
    let by_ext = [
        (Class::Code, ["js", "py", "h", "wasm"].as_slice()),
        (Class::Media, &["jpg", "heic", "mp4", "mp3"]),
        (Class::Archives, &["tar.gz", "dmg", "whl", "zip"]),
        (Class::Data, &["db", "cache", "json", "vmdk", "qcow2"]),
        (Class::Binaries, &["dylib", "o"]),
        (Class::Docs, &["log", "eml", "mbox", "txt", "pdf"]),
    ];
    for (class, exts) in by_ext {
        for e in exts {
            assert_eq!(classes.of_ext(e), Some(class), "{e}");
        }
    }
    let by_dir = [
        (Class::Code, "p/node_modules"),
        (Class::Data, "Default/IndexedDB"),
        (Class::Binaries, "Xcode/DerivedData"),
        (Class::Binaries, "Frameworks/Sparkle.framework"),
        (Class::Binaries, "Products/Example.app.dSYM"),
    ];
    for (class, dir) in by_dir {
        assert_eq!(classes.of_dir(&path(dir)), Some(class), "{dir}");
    }
    // Symbols are a directory bundle (Example.app.dSYM/Contents/Resources/
    // DWARF/Example), so the directory rule classifies them; no file has a
    // dsym extension.
    assert_eq!(classes.of_ext("dsym"), None);
}

#[test]
fn p1_core_04_the_ext_rule() {
    assert_eq!(ext(b"photo-dump.tar.gz"), "tar.gz");
    assert_eq!(ext(b"BACKUP.TAR.ZST"), "tar.zst");
    assert_eq!(ext(b"report.PDF"), "pdf");
    assert_eq!(ext(b"archive.tgz"), "tgz");
    assert_eq!(ext(b".bashrc"), "");
    assert_eq!(ext(b"Makefile"), "");
    assert_eq!(ext(b"trailing."), "");
    assert_eq!(
        ext(b".tar.gz"),
        "gz",
        "a dotfile has no stem to keep tar.gz whole on"
    );
    assert_eq!(ext(b"x.abcdefghijklmnop"), "abcdefghijklmnop");
    assert_eq!(ext(b"x.abcdefghijklmnopq"), "", "more than 16 bytes");
    assert_eq!(ext(b"x.c++"), "c++");
    assert_eq!(ext(b"x.a_b"), "", "outside [A-Za-z0-9+~-]");
    assert_eq!(ext(b"caf\xc3\xa9.\xc3\xa9"), "", "non-ASCII");
}

fn rules_error(result: Result<impl std::fmt::Debug, CoreError>) -> (usize, String) {
    match result {
        Err(CoreError::Rules { line, message, .. }) => (line, message),
        other => panic!("not a rules error: {other:?}"),
    }
}

#[test]
fn p1_core_04_a_malformed_user_table_fails_with_a_line_number() {
    let (line, _) = rules_error(Classes::parse(
        "[ext]\nrs = \"code\"\nbad line\n",
        "user.toml",
    ));
    assert_eq!(line, 3);
    let (line, message) = rules_error(Classes::parse(
        "[ext]\nrs = \"code\"\npy = \"snakes\"\n",
        "user.toml",
    ));
    assert_eq!(line, 3, "{message}");
    let (line, message) = rules_error(Classes::parse(
        "[ext]\n\"tar.foo.bar\" = \"code\"\n",
        "user.toml",
    ));
    assert_eq!(line, 2, "{message}");
    let (line, message) = rules_error(Classes::parse(
        "[dir]\n\n\"a//b\" = \"data\"\n",
        "user.toml",
    ));
    assert_eq!(line, 3, "{message}");
    let (line, message) = rules_error(Classes::parse("[colors]\nx = 1\n", "user.toml"));
    assert_eq!(line, 1, "{message}");

    let both = "[[rule]]\nname = \"a\"\nregenerable_by = \"npm install\"\nmarkers = [\"p\"]\n\n[[rule]]\nname = \"b\"\nmarkers = [\"q\"]\nunder = \"x/y\"\nregenerable_by = \"npm install\"\n";
    let (line, message) = rules_error(Caches::parse(both, "user.toml"));
    assert_eq!(line, 6, "{message}");
    let free_text = "[[rule]]\nname = \"a\"\nmarkers = [\"p\"]\nregenerable_by = \"make\"\n";
    let (line, _) = rules_error(Caches::parse(free_text, "user.toml"));
    assert_eq!(line, 4, "regenerable_by is from the fixed set");
    let error = Caches::parse(free_text, "user.toml")
        .unwrap_err()
        .to_string();
    assert!(error.starts_with("user.toml:4: "), "{error}");
}

#[test]
fn p5_sec_08_a_classes_table_past_its_globs_fails_a_checked_call_before_compiling() {
    // Keys of 16 path components: 64 of them are the 1,024 a checked call
    // compiles at most. The key past them, last in the table's order, is
    // no glob.
    assert_eq!(CHECKED_GLOBS, 1024);
    let mut keys = String::new();
    for i in 0..CHECKED_GLOBS / 16 {
        writeln!(keys, "\"k{i:03}{}\" = \"media\"", "/*".repeat(15)).unwrap();
    }
    let at_bound = format!("[dir]\n{keys}");
    assert!(crate::live::checked(|| Classes::parse(&at_bound, "user.toml")).is_ok());
    let past = format!("{at_bound}\"z/[\" = \"media\"\n");
    // In a checked call the bound fails the table at the key past it,
    // which is not compiled.
    let checked = crate::live::checked(|| Classes::parse(&past, "user.toml"));
    let (line, message) = rules_error(checked);
    assert_eq!(line, CHECKED_GLOBS / 16 + 2, "{message}");
    assert!(
        message.contains("more than 1024 path components"),
        "{message}"
    );
    // From a shell the whole table is compiled, as before: that key fails
    // as no glob, and a table past the bound is read.
    let (line, message) = rules_error(Classes::parse(&past, "user.toml"));
    assert_eq!(line, CHECKED_GLOBS / 16 + 2, "{message}");
    assert!(!message.contains("1024"), "{message}");
    let past = format!("{at_bound}\"z/x\" = \"media\"\n");
    assert!(Classes::parse(&past, "user.toml").is_ok());
}

/// `n` keys or names of `len` bytes each, `x` then digits then `y`s, each a
/// glob of no wildcard.
fn plain(n: usize, len: usize) -> Vec<String> {
    (0..n)
        .map(|i| {
            let mut name = format!("x{i}");
            name.push_str(&"y".repeat(len - name.len()));
            name
        })
        .collect()
}

fn classes_table(keys: &[String]) -> String {
    let mut table = String::from("[dir]\n");
    for key in keys {
        writeln!(table, "\"{key}\" = \"media\"").unwrap();
    }
    table
}

fn caches_table(names: &[String]) -> String {
    let mut table = String::new();
    for name in names {
        writeln!(
            table,
            "[[rule]]\nname = \"{name}\"\nmarkers = [\"m\"]\nregenerable_by = \"unknown\""
        )
        .unwrap();
    }
    table
}

#[test]
fn p5_sec_08_a_table_past_its_glob_text_fails_a_checked_call_before_compiling() {
    assert_eq!(CHECKED_GLOB_TEXT, 64 << 10);
    // 64 KiB of keys, of 256 bytes each, then one byte more; and 64 KiB
    // of cache names in 1,024 rules, then one byte more.
    let mut keys = plain(256, 256);
    let at_bound = classes_table(&keys);
    assert!(crate::live::checked(|| Classes::parse(&at_bound, "user.toml")).is_ok());
    keys.push("z".to_owned());
    let past = classes_table(&keys);
    let (line, message) = rules_error(crate::live::checked(|| Classes::parse(&past, "user.toml")));
    assert_eq!(line, 258, "{message}");
    assert!(
        message.contains("more than 65536 bytes of globs"),
        "{message}"
    );
    assert!(Classes::parse(&past, "user.toml").is_ok());

    let mut names = plain(CHECKED_GLOBS, 64);
    let at_bound = caches_table(&names);
    assert!(crate::live::checked(|| Caches::parse(&at_bound, "user.toml")).is_ok());
    names[0].push('y');
    let past = caches_table(&names);
    let (line, message) = rules_error(crate::live::checked(|| Caches::parse(&past, "user.toml")));
    assert_eq!(line, 4 * (CHECKED_GLOBS - 1) + 1, "{message}");
    assert!(
        message.contains("more than 65536 bytes of globs"),
        "{message}"
    );
    assert!(Caches::parse(&past, "user.toml").is_ok());
}

#[test]
fn p5_sec_08_a_caches_table_past_its_names_fails_a_checked_call_before_compiling() {
    // 1,024 named rules, and a CACHEDIR.TAG rule, which names nothing; one
    // more named rule is past the bound.
    let mut names = plain(CHECKED_GLOBS, 8);
    let tag = "[[rule]]\ncachedir_tag = true\nregenerable_by = \"unknown\"\n";
    let at_bound = format!("{tag}{}", caches_table(&names));
    assert!(crate::live::checked(|| Caches::parse(&at_bound, "user.toml")).is_ok());
    names.push("[".to_owned());
    let past = format!("{tag}{}", caches_table(&names));
    // In a checked call the rule past the bound fails the table, its name
    // not compiled (it is no glob).
    let (line, message) = rules_error(crate::live::checked(|| Caches::parse(&past, "user.toml")));
    assert_eq!(line, 4 * CHECKED_GLOBS + 4, "{message}");
    assert!(message.contains("more than 1024 names"), "{message}");
    // From a shell the whole table is compiled, as before.
    let (line, message) = rules_error(Caches::parse(&past, "user.toml"));
    assert_eq!(line, 4 * CHECKED_GLOBS + 4, "{message}");
    assert!(!message.contains("1024"), "{message}");
    names.pop();
    names.push("z".to_owned());
    assert!(Caches::parse(&format!("{tag}{}", caches_table(&names)), "user.toml").is_ok());
}

#[test]
fn p5_sec_08_a_glob_past_the_nfa_limit_fails_the_table_and_panics_nothing() {
    // `*a` repeated takes about 50 bytes of automaton for each byte. Of
    // 240 KB, past a shell's 10 MiB (and past a tool call's 64 KiB of glob
    // text, which fails first); of 2 KB, past a tool call's limit of 16 KiB
    // for a glob, within a shell's.
    for (units, shell) in [(120_000, false), (1_000, true)] {
        let glob = format!("g{}", "*a".repeat(units));
        let classes = format!("[dir]\n\"{glob}\" = \"media\"\n");
        let caches = caches_table(&[glob]);
        for checked in [true, false] {
            let parse = || {
                (
                    Classes::parse(&classes, "user.toml").map(drop),
                    Caches::parse(&caches, "user.toml").map(drop),
                )
            };
            let (classes, caches) = if checked {
                crate::live::checked(parse)
            } else {
                parse()
            };
            if checked || !shell {
                let (line, message) = rules_error(classes);
                assert_eq!(line, 2, "{message}");
                assert!(message.contains("bytes"), "{message}");
                let (line, message) = rules_error(caches);
                assert_eq!(line, 1, "{message}");
                assert!(message.contains("bytes"), "{message}");
            } else {
                assert!(classes.is_ok() && caches.is_ok());
            }
        }
    }
}

#[test]
fn p1_core_04_user_tables_merge_over_the_vendored_ones() {
    let user = Classes::parse(
        "[ext]\nrs = \"docs\"\n\n[dir]\nnode_modules = \"data\"\n",
        "user",
    )
    .unwrap();
    let classes = Classes::vendored().merged(user);
    assert_eq!(classes.of_ext("rs"), Some(Class::Docs));
    assert_eq!(classes.of_ext("py"), Some(Class::Code));
    assert_eq!(
        classes.of_dir(&[b"node_modules".as_slice()]),
        Some(Class::Data)
    );

    let user = Caches::parse("[[rule]]\nname = \"node_modules\"\nmarkers = [\"deno.json\"]\nregenerable_by = \"unknown\"\n", "user").unwrap();
    let caches = Caches::vendored().merged(user);
    let path = [b"app".as_slice(), b"node_modules".as_slice()];
    let rule = caches
        .matching(&path, |m| m == "deno.json" || m == "package.json", false)
        .unwrap();
    assert_eq!(
        rule.regenerable_by,
        Regenerable::Unknown,
        "the user's rule is tried first"
    );
}

#[test]
fn p1_core_04_compiled_cache_rules_match_the_walker_contract() {
    let caches = Caches::vendored();
    let compiled = caches.compile();
    // The rules confirmed by markers compile: the walker checks a name and
    // the parent listing, so an ancestor-path rule has nothing to check
    // (and its name alone would exclude every directory so named), and the
    // CACHEDIR.TAG rule is the scanner's own.
    let with_markers = || {
        caches
            .rules()
            .iter()
            .filter(|r| matches!(r.confirm, Confirm::Markers(_)))
    };
    assert_eq!(compiled.len(), with_markers().count());
    assert!(compiled.iter().all(|r| !r.markers.is_empty()));
    assert!(
        !compiled
            .iter()
            .any(|r| r.name.glob().glob() == "DerivedData")
    );
    for (rule, walk_rule) in with_markers().zip(&compiled) {
        assert_eq!(Some(walk_rule.name.glob().glob()), rule.name.as_deref());
        let markers: Vec<String> = walk_rule
            .markers
            .iter()
            .map(|m| m.to_string_lossy().into_owned())
            .collect();
        let Confirm::Markers(expected) = &rule.confirm else {
            unreachable!()
        };
        assert_eq!(&markers, expected);
        assert!(walk_rule.name.is_match(rule.name.as_deref().unwrap()));
    }
}

#[test]
fn p1_core_04_the_examples_in_docs_rules_md_parse() {
    let doc = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/rules.md"))
        .unwrap();
    let mut counts = BTreeMap::new();
    let mut lines = doc.lines().enumerate();
    while let Some((index, line)) = lines.next() {
        // Every TOML block is an example that must parse, so each names its
        // kind; a bare ```toml fence would otherwise go unchecked.
        let fence = line.trim_start();
        if !fence
            .get(..7)
            .is_some_and(|f| f.eq_ignore_ascii_case("```toml"))
        {
            continue;
        }
        let kind = fence[7..].trim();
        assert!(
            !kind.is_empty(),
            "docs/rules.md:{}: a toml block without its kind (classes, caches or theme)",
            index + 1
        );
        let block: Vec<&str> = lines
            .by_ref()
            .map(|(_, l)| l)
            .take_while(|l| *l != "```")
            .collect();
        let text = block.join("\n");
        match kind {
            "classes" => {
                Classes::parse(&text, "docs/rules.md").unwrap();
            }
            "caches" => {
                Caches::parse(&text, "docs/rules.md").unwrap();
            }
            "theme" => check_theme(&text),
            other => panic!(
                "docs/rules.md:{}: unknown example kind {other:?}",
                index + 1
            ),
        }
        *counts.entry(kind.to_owned()).or_insert(0) += 1;
    }
    assert_eq!(
        counts.keys().map(String::as_str).collect::<Vec<_>>(),
        ["caches", "classes", "theme"]
    );
}

/// The user theme file's shape: thirteen roles, seven classes, a ten-colour
/// cycle and a five-step age ramp, every colour `#rrggbb`. P1-MAP-02 reads
/// it; until then this test holds the documented example to the schema.
fn check_theme(text: &str) {
    let table: toml::Table = toml::from_str(text).unwrap();
    let hex = |v: &toml::Value| {
        let s = v.as_str().unwrap();
        assert!(
            s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit()),
            "{s}"
        );
    };
    let roles = table["roles"].as_table().unwrap();
    let names = [
        "base", "mantle", "crust", "surface1", "surface2", "overlay1", "subtext", "text", "accent",
        "title", "link", "red", "green",
    ];
    assert_eq!(
        roles.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        names.into_iter().collect()
    );
    roles.values().for_each(hex);
    let classes = table["classes"].as_table().unwrap();
    assert_eq!(classes.len(), 7);
    for class in Class::ALL {
        hex(&classes[class.as_str()]);
    }
    let cycle = table["cycle"].as_array().unwrap();
    assert_eq!(cycle.len(), 10);
    cycle.iter().for_each(hex);
    let age = table["age"].as_array().unwrap();
    assert_eq!(age.len(), 5);
    age.iter().for_each(hex);
}

#[test]
fn p1_core_04_errors_point_at_the_line_that_defines_the_key() {
    // The same key under another table, before the bad one.
    let text = "[dir]\nPNG = \"media\"\n\n[ext]\nPNG = \"media\"\n";
    let (line, message) = rules_error(Classes::parse(text, "user.toml"));
    assert_eq!(line, 5, "{message}");
    // A single-quoted key.
    let text = "[ext]\nrs = \"code\"\n'tar.foo.bar' = \"code\"\n";
    let (line, message) = rules_error(Classes::parse(text, "user.toml"));
    assert_eq!(line, 3, "{message}");
    // A table header with a comment.
    let text = "[ext] # mine\n\n\"tar.foo.bar\" = \"code\"\n";
    let (line, message) = rules_error(Classes::parse(text, "user.toml"));
    assert_eq!(line, 3, "{message}");
}

#[test]
fn p1_core_04_errors_name_the_key_line_in_every_toml_shape() {
    let cases = [
        // A byte-order mark, as some editors save the file.
        ("\u{feff}[ext]\n\"tar.foo.bar\" = \"code\"\n", 2),
        // An inline table.
        ("\n\next = { \"tar.foo.bar\" = \"code\" }\n", 3),
        // Dotted keys.
        ("ext.rs = \"code\"\next.\"tar.foo.bar\" = \"code\"\n", 2),
        // A key holding '#'.
        ("[dir]\nx = \"code\"\n\"#foo//\" = \"code\"\n", 3),
        // A dotted key under a table header.
        (
            "[dir]\nx = \"code\"\n\n[ext]\nrs = \"code\"\n\"a.b\" = \"code\"\n",
            6,
        ),
    ];
    for (text, expected) in cases {
        let (line, message) = rules_error(Classes::parse(text, "user.toml"));
        assert_eq!(line, expected, "{text:?}: {message}");
    }
}

#[test]
fn p1_core_04_an_empty_extension_key_is_an_error() {
    // Files without an extension are `other` (or `binaries` when
    // executable); no rule can reclassify them all.
    let (line, message) = rules_error(Classes::parse("[ext]\n\"\" = \"code\"\n", "user.toml"));
    assert_eq!(line, 2, "{message}");
}

#[test]
fn p1_core_04_the_most_specific_directory_rule_wins() {
    let user = Classes::parse(
        "[dir]\n\"foo*\" = \"data\"\nfoobar = \"code\"\n\"*/foo*\" = \"media\"\n\"a/foo*\" = \"docs\"\n",
        "user",
    )
    .unwrap();
    assert_eq!(
        user.dir_rules().collect::<Vec<_>>(),
        ["a/foo*", "*/foo*", "foobar", "foo*"]
    );
    assert_eq!(user.of_dir(&[b"foobar".as_slice()]), Some(Class::Code));
    assert_eq!(user.of_dir(&[b"foobaz".as_slice()]), Some(Class::Data));
    assert_eq!(
        user.of_dir(&[b"a".as_slice(), b"foobar".as_slice()]),
        Some(Class::Docs)
    );
    assert_eq!(
        user.of_dir(&[b"b".as_slice(), b"foobar".as_slice()]),
        Some(Class::Media)
    );
}

/// P2-QRY-09: the set of last components only skips rules that could not
/// match: a directory's class is the one trying every rule in turn gives.
mod last_components {
    use proptest::prelude::*;

    use super::super::{Class, Classes};

    /// The class trying every rule in precedence order gives.
    fn every_rule<C: AsRef<[u8]>>(classes: &Classes, path: &[C]) -> Option<Class> {
        classes
            .dir
            .iter()
            .find(|(pattern, _)| pattern.matches(path))
            .map(|&(_, class)| class)
    }

    fn classes() -> Classes {
        let user = Classes::parse(
            "[dir]\n\"{lib,out}*\" = \"data\"\n\"?x\" = \"code\"\n\"[ab]c/target\" = \"binaries\"\n\
             \"node_modules/*.app\" = \"media\"\n",
            "user",
        )
        .unwrap();
        Classes::vendored().merged(user)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn p2_qry_09_the_set_of_last_components_skips_only_rules_that_cannot_match(
            picks in prop::collection::vec(any::<u8>(), 0..5),
            raw in prop::collection::vec(any::<u8>(), 0..4),
        ) {
            const NAMES: [&[u8]; 16] = [
                b"node_modules", b".venv", b"site-packages", b".git", b"objects", b"IndexedDB",
                b"DerivedData", b"Sparkle.framework", b".framework", b"x.FRAMEWORK", b"A.dSYM",
                b"Tool.app", b"Contents", b"MacOS", b"libfoo", b"ac",
            ];
            let mut path: Vec<Vec<u8>> = picks
                .iter()
                .map(|&p| NAMES[usize::from(p) % NAMES.len()].to_vec())
                .collect();
            // Now and then a name that is not UTF-8.
            if raw.len() == 3 {
                path.push(raw);
            }
            for classes in [Classes::vendored(), classes()] {
                prop_assert_eq!(classes.of_dir(&path), every_rule(&classes, &path), "{:?}", path);
            }
        }
    }
}

/// P5-CLI-07D: the line a text's line starts give a span is the one
/// `line_of` counts.
mod line_starts {
    use proptest::prelude::*;

    use super::super::{LineStarts, line_of};

    /// Pieces of a TOML file: line ends of both kinds, a lone CR, comments,
    /// multi-line arrays and strings, non-ASCII text, empty lines.
    const PIECES: [&str; 14] = [
        "\n",
        "\r\n",
        "\r",
        "",
        "# a comment\n",
        "[excludes]\n",
        "patterns = [\n  \"*.tmp\",\r\n  # between\n  \"build/\"]\n",
        "patterns = [\"a\", \"b\"]",
        "'''\nnode_modules/'''",
        "\"\"\"\r\nx\r\n\"\"\"",
        "é",
        "日本",
        "\n\n\n",
        "threads = 2",
    ];

    /// A text of pieces and of any characters.
    fn text() -> impl Strategy<Value = String> {
        let piece = prop_oneof![
            prop::sample::select(&PIECES[..]).prop_map(str::to_owned),
            any::<char>().prop_map(String::from),
        ];
        prop::collection::vec(piece, 0..48).prop_map(|pieces| pieces.concat())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn p5_cli_07d_an_index_line_is_line_of_s_line(
            text in text(),
            at in prop::collection::vec(any::<prop::sample::Index>(), 0..16),
            past in 1_usize..4,
            len in 0_usize..8,
        ) {
            let starts = LineStarts::new(&text);
            // Any byte, on a char boundary or not; the end; past the end.
            let mut spans: Vec<usize> = at.iter().map(|i| i.index(text.len() + 1)).collect();
            spans.extend([0, text.len(), text.len() + past]);
            for start in spans {
                let span = start..start + len;
                prop_assert_eq!(
                    starts.line(&span),
                    line_of(&text, &span),
                    "{:?} at {}",
                    text,
                    start
                );
            }
        }
    }
}

/// P5-SEC-08: a tool call stopped (cancelled, past its deadline, or its
/// client gone) matches no more of a table's globs, whose answer has gone:
/// no directory rule and no cache rule. A call still running, or a shell,
/// matches them all.
#[test]
fn p5_sec_08_a_stopped_call_matches_no_more_of_a_tables_globs() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let classes = Classes::vendored();
    let caches = Caches::vendored();
    let dir = path("x/node_modules");
    let markers = |m: &str| m == "package.json";
    let answers = || {
        (
            classes.of_dir(&dir),
            caches.named(b"node_modules").count(),
            caches.matching(&dir, markers, false).is_some(),
        )
    };
    let matched = (Some(Class::Code), 1, true);
    assert_eq!(answers(), matched);
    let running = Arc::new(AtomicBool::new(false));
    assert_eq!(crate::live::checked_until(&running, answers), matched);
    let stopped = Arc::new(AtomicBool::new(true));
    assert_eq!(
        crate::live::checked_until(&stopped, answers),
        (None, 0, false)
    );
}

// P5-CORE-22: where a cache rule's markers are looked for (`markers_in`).

/// The vendored names whose rules look only in the parent: each is also a
/// source folder's name.
const IN_THE_PARENT: [&str; 5] = ["target", "venv", "build", "Pods", "vendor"];

#[test]
fn p5_core_22_markers_in_is_parent_or_ancestors_and_parent_by_default() {
    let table = Caches::parse(
        r#"
[[rule]]
name = "out"
markers = ["meson.build"]
regenerable_by = "unknown"

[[rule]]
name = "dist"
markers = ["deno.json"]
markers_in = "ancestors"
regenerable_by = "unknown"

[[rule]]
name = "obj"
markers = ["Makefile"]
markers_in = "parent"
regenerable_by = "unknown"
"#,
        "user.toml",
    )
    .unwrap();
    let within: Vec<MarkersIn> = table.rules().iter().map(|r| r.markers_in).collect();
    assert_eq!(
        within,
        [MarkersIn::Parent, MarkersIn::Ancestors, MarkersIn::Parent]
    );
    // The marker two levels up: only the rule that searches the ancestors
    // takes the directory.
    let two_up = |k: usize, _: &str| k == 1;
    assert!(table.taking(&path("p/src/out"), two_up, false).is_none());
    assert!(table.taking(&path("p/src/obj"), two_up, false).is_none());
    let (rule, at) = table.taking(&path("p/src/dist"), two_up, false).unwrap();
    assert_eq!((rule.name.as_deref(), at), (Some("dist"), Some(1)));
    // Beside it: each one.
    let beside = |k: usize, _: &str| k == 2;
    for name in ["out", "dist", "obj"] {
        let dir = format!("p/src/{name}");
        let (rule, at) = table.taking(&path(&dir), beside, false).unwrap();
        assert_eq!((rule.name.as_deref(), at), (Some(name), Some(2)));
    }
}

#[test]
fn p5_core_22_markers_in_goes_with_markers_and_takes_two_values() {
    let cases = [
        (
            "[[rule]]\nname = \"DerivedData\"\nunder = \"Library/Developer/Xcode\"\n\
             markers_in = \"parent\"\nregenerable_by = \"xcodebuild\"\n",
            1,
            "markers_in goes with markers",
        ),
        (
            "\n[[rule]]\ncachedir_tag = true\nmarkers_in = \"ancestors\"\nregenerable_by = \"unknown\"\n",
            2,
            "markers_in goes with markers",
        ),
        (
            "[[rule]]\nname = \"out\"\nmarkers = [\"meson.build\"]\nmarkers_in = \"siblings\"\n\
             regenerable_by = \"unknown\"\n",
            4,
            "unknown variant",
        ),
        (
            "[[rule]]\nname = \"out\"\nmarkers = [\"meson.build\"]\nmarkers_in = \"Parent\"\n\
             regenerable_by = \"unknown\"\n",
            4,
            "unknown variant",
        ),
    ];
    for (text, expected, said) in cases {
        let (line, message) = rules_error(Caches::parse(text, "user.toml"));
        assert_eq!(line, expected, "{text:?}: {message}");
        assert!(message.contains(said), "{text:?}: {message}");
    }
}

#[test]
fn p5_core_22_the_vendored_rules_say_where_their_markers_are() {
    let caches = Caches::vendored();
    for rule in caches.rules() {
        let Some(name) = rule.name.as_deref() else {
            continue;
        };
        if !matches!(rule.confirm, Confirm::Markers(_)) {
            continue;
        }
        let expected = if IN_THE_PARENT.contains(&name) {
            MarkersIn::Parent
        } else {
            MarkersIn::Ancestors
        };
        assert_eq!(rule.markers_in, expected, "{name}");
    }
    // Each marker rule of the file says so itself, not by the default.
    let text = super::CACHES_TOML;
    let records: Vec<&str> = text.split("\n[[rule]]\n").skip(1).collect();
    assert_eq!(records.len(), caches.rules().len());
    for record in records {
        let marked = record.contains("\nmarkers = ");
        let says = record.contains("\nmarkers_in = \"parent\"")
            || record.contains("\nmarkers_in = \"ancestors\"");
        assert_eq!(marked, says, "{record}");
    }
}

#[test]
fn p5_core_22_a_parent_rule_takes_what_exclude_caches_leaves_out() {
    // For each name a source folder takes too, the rule and the scanner's
    // compiled rule agree: the marker beside the directory confirms it, one
    // further up does not.
    let caches = Caches::vendored();
    let compiled = caches.compile();
    let with_markers = caches
        .rules()
        .iter()
        .filter(|r| matches!(r.confirm, Confirm::Markers(_)));
    let mut seen = BTreeSet::new();
    for (rule, walk_rule) in with_markers.zip(&compiled) {
        let name = rule.name.as_deref().unwrap();
        if rule.markers_in != MarkersIn::Parent {
            continue;
        }
        seen.insert(name);
        assert!(walk_rule.name.is_match(name));
        let Confirm::Markers(markers) = &rule.confirm else {
            unreachable!()
        };
        for marker in markers {
            let walked: Vec<String> = walk_rule
                .markers
                .iter()
                .map(|m| m.to_string_lossy().into_owned())
                .collect();
            assert!(walked.contains(marker), "{name}: {marker}");
            let dir = format!("p/src/{name}");
            let beside = |k: usize, m: &str| k == 2 && m == marker;
            assert!(rule.marker_at(&path(&dir), beside) == Some(2), "{name}");
            let above = |k: usize, m: &str| k < 2 && m == marker;
            assert!(rule.marker_at(&path(&dir), above).is_none(), "{name}");
        }
    }
    assert_eq!(seen, BTreeSet::from(IN_THE_PARENT));
}

#[test]
fn p5_core_22_a_user_rule_searches_the_ancestors_only_when_it_says_so() {
    // A user's meson build tree, nested below its marker: found with
    // `ancestors`, not by the default.
    let dir = path("proj/sub/builddir");
    let up = |k: usize, m: &str| k == 1 && m == "meson.build";
    for (within, found) in [("", false), ("markers_in = \"ancestors\"\n", true)] {
        let text = format!(
            "[[rule]]\nname = \"builddir\"\nmarkers = [\"meson.build\"]\n{within}regenerable_by = \"unknown\"\n"
        );
        let caches = Caches::vendored().merged(Caches::parse(&text, "user.toml").unwrap());
        assert_eq!(
            caches.taking(&dir, up, false).is_some(),
            found,
            "{within:?}"
        );
    }
}
