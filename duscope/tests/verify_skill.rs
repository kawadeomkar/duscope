//! P5-TEST-09: the verify-duscope skill (`.claude/skills/verify-duscope/`) stays the app's.
//! Its feature map has a file for every verb the binary knows and names every tool `duscope
//! mcp` lists, and it names no verb or tool that is gone; its environment helper,
//! `bin/env.sh`, gives a command exactly the variables `TestEnv` gives, with the same values
//! and the same layout under its own root.
//!
//! The verbs are read from the binary, under the `Verbs:` heading of `duscope --help`: the
//! clap command lives in the binary crate, which has no library target a test could link,
//! and that heading is clap's list of the command's subcommands (`subcommand_help_heading`),
//! printed from the command itself, so a verb added, renamed or removed shows there. The
//! tools are read from the `tools/list` of `duscope mcp --allow-delete`, the flag that adds
//! the one tool a server offers only with it.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use duscope_testkit::TestEnv;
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
