//! P5-TEST-09: the verify-duscope skill (`.claude/skills/verify-duscope/`) stays the app's.
//! Its feature map has a file for every verb the binary knows and names every tool `duscope
//! mcp` lists, and it names no verb or tool that is gone; its environment helper,
//! `bin/env.sh`, gives a command exactly the variables `TestEnv` gives, with the same values
//! and the same layout under its own root. Its three drivers run a command line only when
//! their shared gate, `bin/gate.py`, lets it through: a path outside the run's tree, written
//! so, reached by a link or `..`, sharing the tree's name as a prefix, or relative and taken
//! from the run's working directory, an `env NAME=VALUE` prefix and (the server) any `--roots`
//! but the tree are refused before anything starts, and so is a tree directory swapped for a
//! link out while the gate's debug check scans the tree; and its cleanup removes a run root and
//! nothing else, keeping a root whose Trash holds an item from outside the tree.
//!
//! The verbs are read from the binary, under the `Verbs:` heading of `duscope --help`: the
//! clap command lives in the binary crate, which has no library target a test could link,
//! and that heading is clap's list of the command's subcommands (`subcommand_help_heading`),
//! printed from the command itself, so a verb added, renamed or removed shows there. The
//! tools are read from the `tools/list` of `duscope mcp --allow-delete`, the flag that adds
//! the one tool a server offers only with it.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use duscope_testkit::{TestEnv, duscope_bin};
use serde_json::{Value, json};

/// The twelve verbs the freeze's check drives on both platforms: each has a file of its own.
const MAPPED: [&str; 12] = [
    "scan", "top", "tree", "by-type", "stale", "caches", "explain", "diff", "summary", "query",
    "clean", "view",
];

/// The map's index.
const INDEX: &str = "README.md";
/// The file of `duscope mcp` and its tools.
const TOOLS: &str = "mcp.md";
/// The file that names the other verbs, mapped later, one bullet each.
const LATER: &str = "utilities.md";

/// The H2s of a feature file, in this order; the third goes on with the harness's name.
const SECTIONS: [&str; 4] = [
    "## Sub-features",
    "## How to get to it (user POV)",
    "## Driving it with ",
    "## Gotchas",
];

/// The variables testkit passes through when the caller sets them (its private
/// `PASS_THROUGH`, which its own `testenv.rs` lists the same way).
const PASS_THROUGH: [&str; 3] = ["LLVM_PROFILE_FILE", "RUST_BACKTRACE", "RUST_LIB_BACKTRACE"];

fn skill() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../.claude/skills/verify-duscope")
}

/// The verbs `duscope --help` lists, `help` left out.
fn verbs(env: &TestEnv) -> BTreeSet<String> {
    let out = env.cmd().arg("--help").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let verbs: BTreeSet<String> = text
        .lines()
        .skip_while(|line| *line != "Verbs:")
        .skip(1)
        .take_while(|line| !line.trim().is_empty())
        .filter_map(|line| line.split_whitespace().next())
        .filter(|verb| *verb != "help")
        .map(str::to_owned)
        .collect();
    assert!(verbs.len() >= MAPPED.len(), "no verbs under Verbs:\n{text}");
    verbs
}

/// The tools `duscope mcp --allow-delete` lists.
fn tools(env: &TestEnv) -> BTreeSet<String> {
    let mut child = env
        .cmd()
        .arg("mcp")
        .arg("--roots")
        .arg(env.work_dir())
        .arg("--allow-delete")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for message in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "verify-skill", "version": "1"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    ] {
        writeln!(stdin, "{message}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let listed = text
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|message| message["id"] == 2)
        .unwrap_or_else(|| panic!("no tools/list answer: {text}"));
    let tools: BTreeSet<String> = listed["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("{listed}"))
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(tools.contains("duscope_delete"), "{tools:?}");
    tools
}

/// The map's files, by name, with their text.
fn features() -> BTreeMap<String, String> {
    let dir = skill().join("features");
    fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .map(|path| {
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            (name, fs::read_to_string(&path).unwrap())
        })
        .collect()
}

/// The verbs `utilities.md` names, one bullet each: "- `verb`: …".
fn later(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix("- `"))
        .filter_map(|rest| rest.split_once('`'))
        .map(|(verb, _)| verb.to_owned())
        .collect()
}

/// Every name that starts with `prefix` right after a backquote: the tool names of a text, alone
/// (`duscope_top`) or at the head of a call (`duscope_top {"path": …}`).
fn quoted(text: &str, prefix: &str) -> BTreeSet<String> {
    let open = format!("`{prefix}");
    let mut found = BTreeSet::new();
    let mut rest = text;
    while let Some(at) = rest.find(&open) {
        rest = &rest[at + 1..];
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_lowercase() || *c == '_')
            .collect();
        found.insert(name);
    }
    found
}

/// The verbs the recipes run: the word after each `"$BIN" `.
fn run_verbs(text: &str) -> BTreeSet<String> {
    text.split("\"$BIN\" ")
        .skip(1)
        .map(|rest| {
            rest.chars()
                .take_while(|c| c.is_ascii_lowercase() || *c == '-')
                .collect::<String>()
        })
        .filter(|verb| !verb.is_empty())
        .collect()
}

#[test]
fn p5_test_09_every_verb_and_tool_has_a_feature_file() {
    let env = TestEnv::new();
    let verbs = verbs(&env);
    let tools = tools(&env);
    let map = features();
    let index = map
        .get(INDEX)
        .unwrap_or_else(|| panic!("features/{INDEX} is missing"));

    for verb in MAPPED {
        assert!(
            verbs.contains(verb),
            "{verb} is no longer a verb of the binary: {verbs:?}"
        );
        assert!(
            map.contains_key(&format!("{verb}.md")),
            "the verb {verb} has no features/{verb}.md"
        );
    }
    let later_text = map
        .get(LATER)
        .unwrap_or_else(|| panic!("features/{LATER} is missing"));
    let later = later(later_text);
    for verb in &verbs {
        let own = format!("{verb}.md");
        let mapped = if verb == "mcp" {
            map.contains_key(TOOLS)
        } else {
            map.contains_key(&own) || later.contains(verb)
        };
        assert!(
            mapped,
            "the verb {verb} has neither features/{own} nor a bullet in features/{LATER}"
        );
    }
    let tool_text = map
        .get(TOOLS)
        .unwrap_or_else(|| panic!("features/{TOOLS} is missing"));
    for tool in &tools {
        assert!(
            tool_text.contains(&format!("`{tool}`")),
            "features/{TOOLS} does not name the tool `{tool}`"
        );
    }
    for name in map.keys().filter(|name| *name != INDEX) {
        assert!(
            index.contains(&format!("](./{name})")),
            "features/{INDEX} does not link {name}"
        );
    }
}

#[test]
fn p5_test_09_every_feature_file_names_a_verb_or_tool_that_exists() {
    let env = TestEnv::new();
    let verbs = verbs(&env);
    let tools = tools(&env);
    let map = features();

    for (name, text) in &map {
        if name != INDEX && name != TOOLS && name != LATER {
            let verb = name.trim_end_matches(".md");
            assert!(
                verbs.contains(verb),
                "features/{name} names no verb of the binary: {verbs:?}"
            );
        }
        for tool in quoted(text, "duscope_") {
            assert!(
                tools.contains(&tool),
                "features/{name} names `{tool}`, which duscope mcp does not list: {tools:?}"
            );
        }
        for verb in run_verbs(text) {
            assert!(
                verbs.contains(&verb),
                "features/{name} runs \"$BIN\" {verb}, which is no verb of the binary"
            );
        }
        if name != INDEX && name != LATER {
            let headings: Vec<&str> = text.lines().filter(|l| l.starts_with("## ")).collect();
            assert_eq!(
                headings.len(),
                SECTIONS.len(),
                "features/{name}: H2s {headings:?}, not {SECTIONS:?}"
            );
            for (heading, want) in headings.iter().zip(SECTIONS) {
                assert!(
                    heading.starts_with(want),
                    "features/{name}: {heading:?} where {want:?} goes"
                );
            }
        }
    }
    let later = later(map.get(LATER).unwrap());
    assert!(!later.is_empty(), "features/{LATER} names no verb");
    for verb in &later {
        assert!(
            verbs.contains(verb),
            "features/{LATER} names {verb}, which is no verb of the binary"
        );
        assert!(
            !map.contains_key(&format!("{verb}.md")) && verb != "mcp",
            "features/{LATER} names {verb}, which has a file of its own"
        );
    }
}

#[test]
fn p5_test_09_the_environment_helper_sets_what_testenv_sets() {
    let env = TestEnv::new();
    let helper = skill().join("bin/env.sh");
    let marker = |name: &str| format!("passed-through-{name}");

    let new_root = env
        .command("/bin/sh")
        .arg(&helper)
        .arg("new")
        .output()
        .unwrap();
    assert!(new_root.status.success(), "env.sh new: {new_root:?}");
    let root = PathBuf::from(String::from_utf8(new_root.stdout).unwrap().trim_end());
    assert!(
        root.starts_with(env.tmp_dir()),
        "the run root {} is not in TMPDIR ({})",
        root.display(),
        env.tmp_dir().display()
    );

    let mut run = env.command("/bin/sh");
    run.arg(&helper).arg("run").arg(&root).arg("/usr/bin/env");
    for name in PASS_THROUGH {
        run.env(name, marker(name));
    }
    let out = run.output().unwrap();
    assert!(out.status.success(), "env.sh run: {out:?}");
    let seen: BTreeMap<String, String> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            let (name, value) = line.split_once('=').unwrap();
            (name.to_owned(), value.to_owned())
        })
        .collect();

    // TestEnv's variables, each path under its root moved under the run root.
    let mut expected = BTreeMap::new();
    let mut dirs = Vec::new();
    for (name, value) in env.vars() {
        let name = name.into_string().unwrap();
        if PASS_THROUGH.contains(&name.as_str()) {
            continue;
        }
        let value = PathBuf::from(value);
        let value = match value.strip_prefix(env.root()) {
            Ok(rel) => {
                dirs.push((env.root().join(rel), root.join(rel)));
                root.join(rel)
            }
            Err(_) => value,
        };
        expected.insert(name, value.into_os_string().into_string().unwrap());
    }
    for name in PASS_THROUGH {
        expected.insert(name.to_owned(), marker(name));
    }
    assert_eq!(seen, expected, "env.sh run's environment against TestEnv's");

    // The directories they name, made as TestEnv makes them.
    assert!(!dirs.is_empty());
    for (theirs, ours) in dirs {
        let mode = |dir: &Path| {
            fs::metadata(dir)
                .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
                .permissions()
                .mode()
                & 0o7777
        };
        assert!(ours.is_dir(), "{} is not a directory", ours.display());
        assert_eq!(mode(&ours), mode(&theirs), "the mode of {}", ours.display());
    }
}

/// The viewer driver's options for a drive that waits for the map and quits.
const QUIT: [&str; 8] = [
    "--timeout",
    "20",
    "-s",
    "wait:treemap · ",
    "-s",
    "key:q",
    "-s",
    "exit:0",
];

/// The interpreter of the Python helpers: `$PYTHON`, else `/usr/bin/python3` (their `#!`
/// line), else `python3` from `PATH`, as `changelog.rs` picks one.
fn python() -> OsString {
    if let Some(python) = std::env::var_os("PYTHON").filter(|p| !p.is_empty()) {
        return python;
    }
    let system = Path::new("/usr/bin/python3");
    if system.is_file() {
        system.into()
    } else {
        "python3".into()
    }
}

/// Owned arguments from paths and strings alike.
fn args(parts: &[&dyn AsRef<OsStr>]) -> Vec<OsString> {
    parts.iter().map(|p| p.as_ref().to_owned()).collect()
}

/// A run of the skill for the gate tests: a run root `env.sh new` made in the test's
/// `TMPDIR`, and a decoy outside it, beside `TMPDIR`: `canary.bin` and an empty `index/`,
/// which the run's tree links to as `escape`.
struct Run {
    root: PathBuf,
    tree: PathBuf,
    evidence: PathBuf,
    decoy: PathBuf,
}

impl Run {
    fn new(env: &TestEnv) -> Run {
        let out = env
            .command("/bin/sh")
            .arg(skill().join("bin/env.sh"))
            .arg("new")
            .output()
            .unwrap();
        assert!(out.status.success(), "env.sh new: {out:?}");
        let root = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim_end());
        let tree = root.join("work/tree");
        let mut evidence = root.clone().into_os_string();
        evidence.push(".evidence");
        let decoy = env.root().join("decoy");
        fs::create_dir_all(decoy.join("index")).unwrap();
        fs::write(decoy.join("canary.bin"), [7u8; 4096]).unwrap();
        symlink(&decoy, tree.join("escape")).unwrap();
        Run {
            root,
            tree,
            evidence: evidence.into(),
            decoy,
        }
    }

    /// Runs the helper `bin/NAME` with ARGS under ENV.
    fn helper(env: &TestEnv, name: &str, args: &[OsString]) -> Output {
        Run::helper_command(env, name, args).output().unwrap()
    }

    /// The command that runs the helper `bin/NAME` with ARGS under ENV, from the test's own
    /// working directory: a Python one through the interpreter, a shell one through `/bin/sh`.
    fn helper_command(env: &TestEnv, name: &str, args: &[OsString]) -> Command {
        let helper = skill().join("bin").join(name);
        let mut cmd = if Path::new(name).extension() == Some(OsStr::new("py")) {
            let mut cmd = env.command(python());
            cmd.arg("-I");
            cmd
        } else {
            env.command("/bin/sh")
        };
        cmd.arg(helper).args(args);
        cmd
    }

    /// `work/tree-evil` beside the run's tree and `<root>-evil` beside the run root, each with
    /// `x.txt`: their names start with the tree's and the root's.
    fn siblings(&self) -> (PathBuf, PathBuf) {
        let tree_evil = self.root.join("work/tree-evil");
        let mut root_evil = self.root.clone().into_os_string();
        root_evil.push("-evil");
        let root_evil = PathBuf::from(root_evil);
        for dir in [&tree_evil, &root_evil] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("x.txt"), b"x").unwrap();
        }
        (tree_evil, root_evil)
    }

    /// A program named `duscope` that runs BIN, and first, when `env.sh debug` scans the tree
    /// with it, swaps the tree's `sub` (made here) for a link to the decoy, as another process
    /// could while the gate waits on that scan.
    fn swapper(&self, env: &TestEnv, bin: &Path) -> PathBuf {
        let sub = self.tree.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("item.txt"), b"item").unwrap();
        let dir = env.root().join("swap");
        fs::create_dir_all(&dir).unwrap();
        let swapper = dir.join("duscope");
        let tree = self.tree.display();
        fs::write(
            &swapper,
            format!(
                "#!/bin/sh\n\
                 if [ \"$*\" = \"scan {tree} --json\" ] && [ -d '{tree}/sub' ] && [ ! -L '{tree}/sub' ]; then\n\
                 \x20   mv '{tree}/sub' '{tree}/sub.real' && ln -s '{decoy}' '{tree}/sub'\n\
                 fi\n\
                 exec '{bin}' \"$@\"\n",
                decoy = self.decoy.display(),
                bin = bin.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&swapper, fs::Permissions::from_mode(0o755)).unwrap();
        swapper
    }

    /// Asserts the swap took place, and puts the tree's `sub` back.
    fn unswap(&self) {
        let sub = self.tree.join("sub");
        assert!(
            fs::symlink_metadata(&sub).is_ok_and(|m| m.file_type().is_symlink()),
            "the swap did not take place: {} is no link",
            sub.display()
        );
        fs::remove_file(&sub).unwrap();
        fs::rename(self.tree.join("sub.real"), &sub).unwrap();
    }

    /// Runs driver DRIVER of the run as `DRIVER ROOT NAME OPTIONS -- CMD`.
    fn drive(
        &self,
        env: &TestEnv,
        driver: &str,
        name: &str,
        options: &[&str],
        cmd: &[OsString],
    ) -> Output {
        let mut all = args(&[&self.root, &name]);
        all.extend(options.iter().map(OsString::from));
        all.push("--".into());
        all.extend(cmd.iter().cloned());
        Run::helper(env, driver, &all)
    }

    /// The decoy's entries and their sizes.
    fn decoy(&self) -> BTreeMap<PathBuf, u64> {
        let mut seen = BTreeMap::new();
        let mut dirs = vec![self.decoy.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let meta = fs::symlink_metadata(entry.path()).unwrap();
                if meta.is_dir() {
                    dirs.push(entry.path());
                }
                let rel = entry.path().strip_prefix(&self.decoy).unwrap().to_owned();
                seen.insert(rel, if meta.is_dir() { 0 } else { meta.len() });
            }
        }
        seen
    }

    /// Asserts the driver refused NAME's command line before it started anything: exit 2,
    /// `refused` and WHY on stderr, no evidence of NAME, and the decoy as it was made.
    fn refused(&self, out: &Output, name: &str, why: &str) {
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{name}: not refused: {out:?}");
        assert!(
            stderr.contains("refused") && stderr.contains(why),
            "{name}: refused for another reason than {why:?}: {stderr}"
        );
        let prefix = format!("{name}.");
        let kept: Vec<String> = fs::read_dir(&self.evidence)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|f| f.starts_with(&prefix))
            .collect();
        assert!(
            kept.is_empty(),
            "{name}: refused, yet it left evidence: {kept:?}"
        );
        let want = BTreeMap::from([
            (PathBuf::from("canary.bin"), 4096),
            (PathBuf::from("index"), 0),
        ]);
        assert_eq!(
            self.decoy(),
            want,
            "{name}: the decoy outside the run changed"
        );
    }
}

#[test]
fn p5_test_09_cli_sh_runs_only_what_the_gate_lets_through() {
    let env = TestEnv::new();
    let run = Run::new(&env);
    let bin = duscope_bin();
    let tree = &run.tree;
    let decoy = &run.decoy;
    let cli = |name: &str, cmd: Vec<OsString>| {
        let mut all = args(&[&run.root, &name, &"--"]);
        all.extend(cmd);
        Run::helper(&env, "cli.sh", &all)
    };

    let read = cli("read", args(&[&bin, &"summary", tree, &"--json"]));
    assert_eq!(read.status.code(), Some(0), "a read of the tree: {read:?}");
    // An item of the tree, with --yes, passes the gate (run alone: nothing moves).
    let item = tree.join("notes.txt");
    let gate = Run::helper(
        &env,
        "gate.py",
        &args(&[
            &"cli", &run.root, &"--", &bin, &"clean", &item, &"--yes", &"--json",
        ]),
    );
    assert!(
        gate.status.success(),
        "the gate on a clean of an item: {gate:?}"
    );

    let canary = decoy.join("canary.bin");
    let through_link = tree.join("escape/canary.bin");
    let index = decoy.join("index");
    let home = {
        let mut home = OsString::from("HOME=");
        home.push(decoy);
        home
    };
    let (tree_evil, root_evil) = run.siblings();
    let outside_root = "lies outside the run root";
    let outside_tree = "is not an item inside the run's tree";
    let cases: [(&str, Vec<OsString>, &str); 10] = [
        (
            "outside",
            args(&[&bin, &"top", decoy, &"--json"]),
            outside_root,
        ),
        (
            "index",
            args(&[&bin, &"top", tree, &"--index-dir", &index]),
            outside_root,
        ),
        (
            "clean-outside",
            args(&[&bin, &"clean", &canary, &"--yes"]),
            outside_tree,
        ),
        (
            "clean-tree",
            args(&[&bin, &"clean", tree, &"--yes"]),
            outside_tree,
        ),
        (
            "clean-parent",
            args(&[&bin, &"clean", &tree.join(".."), &"--yes"]),
            outside_tree,
        ),
        (
            "clean-up",
            args(&[&bin, &"clean", &tree.join("data/../.."), &"--permanent"]),
            outside_tree,
        ),
        (
            "clean-link",
            args(&[&bin, &"clean", &through_link, &"--yes"]),
            outside_tree,
        ),
        (
            "sibling-root",
            args(&[&bin, &"top", &root_evil, &"--json"]),
            outside_root,
        ),
        (
            "clean-sibling",
            args(&[&bin, &"clean", &tree_evil.join("x.txt"), &"--yes"]),
            outside_tree,
        ),
        (
            "env",
            args(&[&"/usr/bin/env", &home, &bin, &"top", tree, &"--json"]),
            "brings its own environment",
        ),
    ];
    for (name, cmd, why) in cases {
        run.refused(&cli(name, cmd), name, why);
    }
}

#[test]
fn p5_test_09_view_drive_runs_only_what_the_gate_lets_through() {
    let env = TestEnv::new();
    let run = Run::new(&env);
    let bin = duscope_bin();
    let tree = &run.tree;
    let steps = QUIT;

    let map = run.drive(
        &env,
        "view-drive.py",
        "map",
        &steps,
        &args(&[&bin, &"view", tree]),
    );
    assert_eq!(
        map.status.code(),
        Some(0),
        "the viewer on the tree: {map:?}"
    );

    let index = {
        let mut index = OsString::from("DUSCOPE_INDEX_DIR=");
        index.push(run.decoy.join("index"));
        index
    };
    let (tree_evil, _) = run.siblings();
    let outside = "lies outside the run's tree";
    let cases: [(&str, Vec<OsString>, &str); 7] = [
        ("outside", args(&[&bin, &"view", &run.decoy]), outside),
        ("sibling", args(&[&bin, &"view", &tree_evil]), outside),
        (
            "link",
            args(&[&bin, &"view", &tree.join("escape")]),
            outside,
        ),
        ("parent", args(&[&bin, &"view", &tree.join("..")]), outside),
        ("scan-i", args(&[&bin, &"scan", &"-i", &run.decoy]), outside),
        ("no-path", args(&[&bin, &"view"]), "name the run's tree"),
        (
            "env",
            args(&[&"/usr/bin/env", &index, &bin, &"view", tree]),
            "brings its own environment",
        ),
    ];
    for (name, cmd, why) in cases {
        run.refused(
            &run.drive(&env, "view-drive.py", name, &steps, &cmd),
            name,
            why,
        );
    }
}

#[test]
fn p5_test_09_mcp_drive_runs_only_what_the_gate_lets_through() {
    let env = TestEnv::new();
    let run = Run::new(&env);
    let bin = duscope_bin();
    let tree = &run.tree;

    let list = run.drive(
        &env,
        "mcp-drive.py",
        "list",
        &[],
        &args(&[&bin, &"mcp", &"--roots", tree]),
    );
    assert_eq!(
        list.status.code(),
        Some(0),
        "the server on the tree: {list:?}"
    );

    let data_home = {
        let mut data = OsString::from("XDG_DATA_HOME=");
        data.push(&run.decoy);
        data
    };
    let delete = |path: &Path| {
        json!({"items": [{"path": path, "handle": "h", "expect_bytes": 4096}], "dry_run": false})
            .to_string()
    };
    let (tree_evil, _) = run.siblings();
    let delete_outside = delete(&run.decoy.join("canary.bin"));
    let delete_link = delete(&tree.join("escape/canary.bin"));
    let delete_sibling = delete(&tree_evil.join("x.txt"));
    let roots = "--roots must be the run's tree alone";
    let not_inside = "is not an absolute path inside the run's tree";
    let deleting = args(&[&bin, &"mcp", &"--roots", tree, &"--allow-delete"]);
    let cases: [(&str, Vec<&str>, Vec<OsString>, &str); 8] = [
        (
            "outside",
            vec![],
            args(&[&bin, &"mcp", &"--roots", &run.decoy]),
            roots,
        ),
        (
            "more",
            vec![],
            args(&[&bin, &"mcp", &"--roots", tree, &run.decoy]),
            roots,
        ),
        (
            "inner",
            vec![],
            args(&[&bin, &"mcp", &"--roots", &tree.join("data")]),
            roots,
        ),
        (
            "parent",
            vec![],
            args(&[&bin, &"mcp", &"--roots", &tree.join("..")]),
            roots,
        ),
        (
            "env",
            vec![],
            args(&[
                &"/usr/bin/env",
                &data_home,
                &bin,
                &"mcp",
                &"--roots",
                tree,
                &"--allow-delete",
            ]),
            "brings its own environment",
        ),
        (
            "delete-outside",
            vec!["--call", "duscope_delete", delete_outside.as_str()],
            deleting.clone(),
            not_inside,
        ),
        (
            "delete-link",
            vec!["--call", "duscope_delete", delete_link.as_str()],
            deleting.clone(),
            not_inside,
        ),
        (
            "delete-sibling",
            vec!["--call", "duscope_delete", delete_sibling.as_str()],
            deleting,
            not_inside,
        ),
    ];
    for (name, options, cmd, why) in cases {
        run.refused(
            &run.drive(&env, "mcp-drive.py", name, &options, &cmd),
            name,
            why,
        );
    }
}

#[test]
fn p5_test_09_paths_are_taken_from_the_run_and_resolved_after_the_debug_scan() {
    let env = TestEnv::new();
    let run = Run::new(&env);
    let bin = duscope_bin();
    let tree = &run.tree;
    let outside = "lies outside the run's tree";
    let from =
        |dir: &Path, driver: &str, name: &str, options: &[&str], cmd: &[&dyn AsRef<OsStr>]| {
            let mut all = args(&[&run.root, &name]);
            all.extend(options.iter().map(OsString::from));
            all.extend(args(&[&"--", &bin]));
            all.extend(args(cmd));
            Run::helper_command(&env, driver, &all)
                .current_dir(dir)
                .output()
                .unwrap()
        };

    // A relative path is taken from the run's working directory, ROOT/work, wherever the driver
    // is started. From inside the tree, `../..` is ROOT/work/../.., outside the run root, and
    // `tree/data` is the tree's data; from outside the run, the viewer on `tree/data` shows the
    // tree's data, and from inside the tree `./data` is ROOT/work/data, outside the tree.
    let up = from(
        tree,
        "cli.sh",
        "relative-up",
        &[],
        &[&"top", &"../..", &"--json"],
    );
    run.refused(&up, "relative-up", "lies outside the run root");
    let data = from(
        tree,
        "cli.sh",
        "relative-data",
        &[],
        &[&"top", &"tree/data", &"--json"],
    );
    assert_eq!(data.status.code(), Some(0), "cli.sh on tree/data: {data:?}");
    let view = from(
        &run.decoy,
        "view-drive.py",
        "relative-view",
        &QUIT,
        &[&"view", &"tree/data"],
    );
    assert_eq!(
        view.status.code(),
        Some(0),
        "the viewer on tree/data: {view:?}"
    );
    let out = from(
        tree,
        "view-drive.py",
        "relative-out",
        &QUIT,
        &[&"view", &"./data"],
    );
    run.refused(&out, "relative-out", outside);

    // A directory of the tree swapped for a link to the decoy while the gate's debug check scans
    // the tree: the paths, and a delete's items, are resolved after that scan.
    let delete = json!({
        "items": [{"path": tree.join("sub/canary.bin"), "handle": "h", "expect_bytes": 4096}],
        "dry_run": false,
    })
    .to_string();
    let swaps: [(&str, Vec<&str>, Vec<OsString>, &str); 3] = [
        (
            "cli.sh",
            vec![],
            args(&[&"clean", &tree.join("sub/canary.bin"), &"--yes"]),
            "is not an item inside the run's tree",
        ),
        (
            "view-drive.py",
            QUIT.to_vec(),
            args(&[&"view", &tree.join("sub")]),
            outside,
        ),
        (
            "mcp-drive.py",
            vec!["--call", "duscope_delete", delete.as_str()],
            args(&[&"mcp", &"--roots", tree, &"--allow-delete"]),
            "is not an absolute path inside the run's tree",
        ),
    ];
    for (driver, options, rest, why) in swaps {
        let mut cmd = vec![run.swapper(&env, &bin).into_os_string()];
        cmd.extend(rest);
        let name = format!("swap-{}", driver.split('.').next().unwrap());
        run.refused(&run.drive(&env, driver, &name, &options, &cmd), &name, why);
        run.unswap();
    }
}

#[test]
fn p5_test_09_cleanup_removes_a_run_root_and_nothing_else() {
    let env = TestEnv::new();
    let run = Run::new(&env);
    let marker = run.root.join(".verify-duscope-run");

    // A forged root outside TMPDIR whose marker names it, and one in TMPDIR with another's marker.
    let forged = env.root().join("verify-duscope.forged");
    fs::create_dir_all(forged.join("kept")).unwrap();
    fs::write(
        forged.join(".verify-duscope-run"),
        format!(
            "root={}\nevidence={}\n",
            forged.display(),
            run.decoy.display()
        ),
    )
    .unwrap();
    let copied = env.tmp_dir().join("verify-duscope.copied");
    fs::create_dir_all(copied.join("kept")).unwrap();
    fs::copy(&marker, copied.join(".verify-duscope-run")).unwrap();
    for dir in [&forged, &copied] {
        for helper in ["cleanup.sh", "rmtree.py"] {
            let out = Run::helper(&env, helper, &args(&[dir]));
            assert_eq!(
                out.status.code(),
                Some(2),
                "{helper} {}: {out:?}",
                dir.display()
            );
            assert!(
                String::from_utf8_lossy(&out.stderr).contains("is not a run root"),
                "{helper} {}: {out:?}",
                dir.display()
            );
            assert!(
                dir.join("kept").is_dir(),
                "{helper} removed {}",
                dir.display()
            );
        }
    }

    // An item moved into the run's Trash from outside the tree keeps the root: removing it would
    // delete the item. One from inside the tree does not.
    let trash = run.root.join("xdg/data/Trash");
    fs::create_dir_all(trash.join("files")).unwrap();
    fs::create_dir_all(trash.join("info")).unwrap();
    let trashed = [
        ("moved in.bin", run.decoy.join("moved%20in.bin")),
        ("notes.txt", run.tree.join("notes.txt")),
    ];
    for (name, from) in &trashed {
        fs::write(trash.join("files").join(name), b"item").unwrap();
        fs::write(
            trash.join(format!("info/{name}.trashinfo")),
            format!(
                "[Trash Info]\nPath={}\nDeletionDate=2037-01-01T00:00:00\n",
                from.display()
            ),
        )
        .unwrap();
    }
    let out = Run::helper(&env, "cleanup.sh", &args(&[&run.root]));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(2),
        "cleanup.sh with an item from outside: {out:?}"
    );
    let named = run.decoy.join("moved in.bin").display().to_string();
    assert!(
        stderr.contains("from outside the run's tree") && stderr.contains(&named),
        "cleanup.sh did not name the item from outside: {stderr}"
    );
    assert!(
        !stderr.contains("notes.txt"),
        "cleanup.sh named an item from inside the tree: {stderr}"
    );
    assert!(marker.is_file(), "the run root lost its marker");
    assert!(
        trash.join("files/moved in.bin").is_file(),
        "the item from outside is gone"
    );
    fs::remove_file(trash.join("files/moved in.bin")).unwrap();

    // The run root goes, its link out of the tree with it; the decoy and the evidence stay.
    let out = Run::helper(&env, "cleanup.sh", &args(&[&run.root]));
    assert!(out.status.success(), "cleanup.sh of the run root: {out:?}");
    assert!(!run.root.exists(), "{} is still there", run.root.display());
    assert!(run.evidence.is_dir(), "the evidence directory is gone");
    let want = BTreeMap::from([
        (PathBuf::from("canary.bin"), 4096),
        (PathBuf::from("index"), 0),
    ]);
    assert_eq!(run.decoy(), want, "the decoy outside the run changed");
}
