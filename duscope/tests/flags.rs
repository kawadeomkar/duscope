//! P5-CLI-09: each verb takes the flags it acts on. A verb that prints text
//! of its own refuses the output flags; `--fields` and `--detail` belong to
//! the verbs that list rows, `--cursor` to those that page; a former flag's
//! name works with a warning; a mistyped verb is a usage error; and the next
//! page's hint never keeps `-o`.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use duscope_testkit::TestEnv;
use serde_json::Value;

fn run(env: &TestEnv, args: &[&str]) -> Output {
    env.cmd().args(args).stdin(Stdio::null()).output().unwrap()
}

fn stdout(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{e}: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

/// The error of a command that exits 2, as its envelope says it.
fn refused(env: &TestEnv, args: &[&str]) -> Value {
    let out = run(env, args);
    assert_eq!(
        out.status.code(),
        Some(2),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout(&out)["error"].clone()
}

/// A tree of three directories of one file each, under the temporary
/// directory: its path.
fn small_tree(env: &TestEnv) -> PathBuf {
    let root = env.tmp_dir().canonicalize().unwrap().join("t");
    for (dir, size) in [("a", 3000), ("b", 2000), ("c", 1000)] {
        fs::create_dir_all(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("f"), vec![b'x'; size]).unwrap();
    }
    root
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn p5_cli_09_a_verb_of_text_of_its_own_refuses_the_output_flags() {
    let env = TestEnv::new();
    let roots = env.tmp_dir().canonicalize().unwrap();
    let file = roots.join("written");
    let verbs: [(&[&str], &str); 4] = [
        (&["agent"], "agent prints the briefing as Markdown"),
        (&["man"], "man prints the manual page in roff"),
        (
            &["completions", "bash"],
            "completions prints a shell's completion script",
        ),
        (
            &["mcp", "--roots", text(&roots)],
            "mcp speaks MCP on stdin and stdout",
        ),
    ];
    let flags: [&[&str]; 9] = [
        &["--json"],
        &["--plain"],
        &["--format", "plain"],
        &["-o", text(&file)],
        &["--max-chars", "100"],
        &["--fields", "path"],
        &["--detail"],
        &["--header"],
        &["-0"],
    ];
    for (verb, does) in verbs {
        for flag in flags {
            if verb[0] == "mcp" && flag[0] == "--max-chars" {
                continue;
            }
            let args = [verb, flag].concat();
            let out = run(&env, &args);
            assert_eq!(out.status.code(), Some(2), "{args:?}");
            let message = format!("{does}, and takes no {}", flag[0]);
            let hint = format!("Run duscope {} without {}", verb[0], flag[0]);
            if flag[0] == "--json" && verb[0] != "mcp" {
                let error = stdout(&out)["error"].clone();
                assert_eq!(error["code"], "usage", "{args:?}");
                assert_eq!(error["message"], message.as_str(), "{args:?}");
                assert_eq!(error["hint"], hint.as_str(), "{args:?}");
            } else {
                // Not a byte on stdout; the refusal on stderr.
                assert!(out.stdout.is_empty(), "{args:?}");
                let said = String::from_utf8_lossy(&out.stderr);
                assert!(said.contains(&message), "{args:?}: {said}");
                assert!(said.contains(&hint), "{args:?}: {said}");
            }
            assert!(!file.exists(), "{args:?} wrote {}", file.display());
        }
    }
    // agent --skill takes --json, for its failures, and refuses the rest.
    let project = roots.join("project");
    fs::create_dir(&project).unwrap();
    let skill = ["agent", "--skill", "--force", "--dir", text(&project)];
    let out = run(&env, &[&skill[..], &["-o", text(&file)]].concat());
    assert_eq!(out.status.code(), Some(2));
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        said.contains("agent --skill lists the files it writes, and takes no -o"),
        "{said}"
    );
    assert!(
        said.contains("Run duscope agent --skill without -o"),
        "{said}"
    );
    assert!(!project.join(".agents").exists());
    for json in [&["--json"][..], &["--format", "json"]] {
        let out = run(&env, &[&skill[..], json].concat());
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert!(project.join(".agents/skills/duscope/SKILL.md").is_file());
    // mcp caps its results with --max-chars.
    let out = run(
        &env,
        &["mcp", "--roots", text(&roots), "--max-chars", "4000"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Each says so in its help.
    for verb in ["agent", "man", "completions"] {
        let out = run(&env, &[verb, "--help"]);
        let help = String::from_utf8(out.stdout).unwrap();
        assert!(
            help.contains("It prints text of its own, to stdout: --json, --plain, --format, -o,"),
            "{verb}: {help}"
        );
    }
    let help = String::from_utf8(run(&env, &["mcp", "--help"]).stdout).unwrap();
    assert!(
        help.contains(
            "It speaks MCP on stdin and stdout: --json, --plain, --format, -o,\n\
             --fields, --detail, --header and -0 are refused, the error on stderr"
        ),
        "{help}"
    );
}

#[test]
fn p5_cli_09_agent_skill_answers_json_with_the_files_written() {
    let env = TestEnv::new();
    let project = env.tmp_dir().canonicalize().unwrap().join("project");
    fs::create_dir(&project).unwrap();
    let skill = ["agent", "--skill", "--force", "--dir", text(&project)];
    let files: Vec<String> = [".agents", ".claude"]
        .iter()
        .flat_map(|client| {
            ["SKILL.md", "references/sql.md"].map(|file| {
                let path = project.join(client).join("skills/duscope").join(file);
                path.to_str().unwrap().to_owned()
            })
        })
        .collect();
    for json in [&["--json"][..], &["--format", "json"]] {
        let out = run(&env, &[&skill[..], json].concat());
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let answer = stdout(&out);
        let keys: Vec<&str> = answer
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "next",
                "ok",
                "schema_version",
                "tool",
                "warnings",
                "written"
            ],
            "{answer}"
        );
        assert_eq!(answer["ok"], true);
        assert_eq!(answer["schema_version"], "0.2");
        assert_eq!(answer["tool"]["name"], "duscope");
        assert_eq!(answer["warnings"], Value::Array(Vec::new()));
        assert_eq!(answer["next"], Value::Array(Vec::new()));
        let mut written: Vec<String> = answer["written"]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| path.as_str().unwrap().to_owned())
            .collect();
        written.sort();
        assert_eq!(written, files, "{answer}");
        for path in &written {
            assert!(Path::new(path).is_file(), "{path}");
        }
        assert_eq!(out.stdout.last(), Some(&b'\n'));
    }
    // For people, a path a line, as before.
    let out = run(&env, &skill);
    assert!(out.status.success());
    let mut listed: Vec<String> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    listed.sort();
    assert_eq!(listed, files);
}

#[test]
fn p5_cli_09_fields_belong_to_the_verbs_that_list_rows() {
    let env = TestEnv::new();
    let root = small_tree(&env);
    for (args, verb, flag) in [
        (
            &["explain", text(&root), "--fields", "path", "--json"][..],
            "explain PATH",
            "--fields",
        ),
        (
            &["explain", text(&root), "--fields", "help", "--json"],
            "explain PATH",
            "--fields",
        ),
        (
            &["summary", text(&root), "--detail", "--json"],
            "summary",
            "--detail",
        ),
        (
            &["schema", "--fields", "help", "--json"],
            "schema",
            "--fields",
        ),
        (
            &["clean", text(&root), "--fields", "path", "--json"],
            "clean",
            "--fields",
        ),
    ] {
        let error = refused(&env, args);
        assert_eq!(error["code"], "usage", "{args:?}");
        assert_eq!(
            error["message"],
            format!("{verb} lists no rows, whose fields {flag} would choose").as_str(),
            "{args:?}"
        );
    }
    // Nothing was scanned, saved or moved.
    assert!(!env.index_dir().join("scans").exists());
    assert!(root.join("a").join("f").exists());
    // A verb's fields, in the envelope's shape.
    let out = run(&env, &["diff", "a", "b", "--fields", "help", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let listed = stdout(&out);
    assert_eq!(listed["ok"], true);
    assert_eq!(listed["command"], "diff");
    assert_eq!(listed["tool"]["name"], "duscope");
    assert_eq!(listed["warnings"], serde_json::json!([]));
    assert_eq!(listed["next"], serde_json::json!([]));
    let fields: Vec<&str> = listed["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap())
        .collect();
    assert!(fields.contains(&"delta_bytes"), "{fields:?}");
    // Outside --json, one name a line.
    let out = run(&env, &["top", "--fields", "help"]);
    assert!(out.status.success());
    let names = String::from_utf8(out.stdout).unwrap();
    assert_eq!(names.lines().next(), Some("path"), "{names}");
    // The help says which verbs take them.
    let out = run(&env, &["top", "--help"]);
    let help = String::from_utf8(out.stdout).unwrap();
    assert!(
        help.contains("the verbs that answer one object or text refuse it"),
        "{help}"
    );
}

#[test]
fn p5_cli_09_a_verb_that_does_not_page_takes_no_cursor() {
    let env = TestEnv::new();
    let root = small_tree(&env);
    for (args, verb) in [
        (
            &["tree", text(&root), "--cursor", "x", "--json"][..],
            "tree",
        ),
        (&["by-type", text(&root), "--cursor=x", "--json"], "by-type"),
        (
            &["summary", text(&root), "--cursor", "x", "--json"],
            "summary",
        ),
        (&["scan", text(&root), "--cursor", "x", "--json"], "scan"),
        (&[text(&root), "--cursor", "x", "--json"], "scan"),
        (&["--cursor", "x", "--json"], "scan"),
    ] {
        let error = refused(&env, args);
        assert_eq!(error["code"], "invalid_cursor", "{args:?}");
        assert_eq!(
            error["message"],
            format!("{verb} does not page: --cursor pages top, stale and caches").as_str(),
            "{args:?}"
        );
    }
    let error = refused(
        &env,
        &[
            "caches",
            text(&root),
            "--by-project",
            "--cursor",
            "x",
            "--json",
        ],
    );
    assert_eq!(error["code"], "invalid_cursor");
    assert!(!env.index_dir().join("scans").exists());
    for (verb, pages) in [
        ("top", true),
        ("stale", true),
        ("caches", true),
        ("tree", false),
    ] {
        let help = String::from_utf8(run(&env, &[verb, "--help"]).stdout).unwrap();
        assert_eq!(help.contains("--cursor"), pages, "{verb}: {help}");
    }
}

#[test]
fn p5_cli_09_a_former_flag_s_name_works_with_a_warning() {
    let env = TestEnv::new();
    let root = small_tree(&env);
    let codes = |answer: &Value| -> Vec<String> {
        answer["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["code"].as_str().unwrap().to_owned())
            .collect()
    };
    let former = run(&env, &["explain", text(&root), "--clones", "--json"]);
    let former = stdout(&former);
    assert_eq!(former["ok"], true, "{former}");
    assert!(
        codes(&former).contains(&"deprecated_flag".to_owned()),
        "{former}"
    );
    let warning = former["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["code"] == "deprecated_flag")
        .unwrap();
    assert_eq!(
        warning["hint"],
        "Run duscope explain with --extents in place of --clones"
    );
    let named = stdout(&run(&env, &["explain", text(&root), "--extents", "--json"]));
    assert_eq!(named["ok"], true, "{named}");
    assert!(
        !codes(&named).contains(&"deprecated_flag".to_owned()),
        "{named}"
    );
    let help = String::from_utf8(run(&env, &["explain", "--help"]).stdout).unwrap();
    assert!(help.contains("--extents"), "{help}");
    let help = String::from_utf8(run(&env, &["mcp", "--help"]).stdout).unwrap();
    assert!(!help.contains("--log-level"), "{help}");
    assert!(help.contains("-q errors alone,"), "{help}");
    assert!(
        help.contains("-v what the server does, --debug every message"),
        "{help}"
    );
}

/// P5-CLI-12B: `mcp --log-level`, which set the server's log before `-q`,
/// `-v` and `--debug` did, is an argument `mcp` does not take: the command
/// line is refused as with any unknown flag, and nothing is served, whatever
/// level it names and whichever verbosity flag stands beside it.
#[test]
fn p5_cli_12b_mcp_refuses_log_level_as_any_unknown_flag() {
    let env = TestEnv::new();
    let roots = env.tmp_dir().canonicalize().unwrap();
    let refusal = |flag: &[&str]| {
        let args = [&["mcp", "--roots", text(&roots)], flag].concat();
        let out = run(&env, &args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        let said = String::from_utf8(out.stderr).unwrap();
        assert!(!said.contains("serving on stdin"), "{args:?}: {said}");
        assert!(!said.contains("deprecated"), "{args:?}: {said}");
        said
    };
    let unknown = refusal(&["--no-such-flag"]);
    assert!(
        unknown.starts_with("error: unexpected argument '--no-such-flag' found"),
        "{unknown}"
    );
    for flag in [
        &["--log-level", "warn"][..],
        &["--log-level", "debug", "-q"],
        &["--log-level=info"],
        &["-v", "--log-level", "error"],
    ] {
        let said = refusal(flag);
        assert_eq!(
            said.lines().next(),
            Some("error: unexpected argument '--log-level' found"),
            "{flag:?}: {said}"
        );
    }
}

/// P5-CLI-12B: a command line of `mcp` that it cannot take is refused on
/// stderr, in the words a person reads, whatever the environment or the
/// flags ask for: its stdout is the protocol's, and a client keeps what the
/// server says on stderr. Only `mcp`'s: another verb's refusal is the
/// envelope on stdout where JSON is asked for, a path or a flag's value
/// named `mcp` included.
#[test]
fn p5_cli_12b_mcp_answers_a_refused_command_line_on_stderr_alone() {
    let env = TestEnv::new();
    let roots = env.tmp_dir().canonicalize().unwrap();
    let roots = text(&roots);
    let dir = env.index_dir();
    let dir = text(&dir);
    let run = |args: &[&str], vars: &[(&str, &str)]| {
        let mut command = env.cmd();
        command.args(args).envs(vars.iter().copied());
        command.output().unwrap()
    };
    // An agent's environment, and one that asks for JSON by name.
    let json: [&[(&str, &str)]; 3] = [
        &[("CLAUDECODE", "1")],
        &[("DUSCOPE_FORMAT", "json")],
        &[("DUSCOPE_FORMAT", "ndjson")],
    ];
    let refused: [(&[&str], &str); 8] = [
        (
            &["mcp", "--roots", roots, "--nosuch"],
            "unexpected argument '--nosuch' found",
        ),
        // The argument not given is named.
        (&["mcp"], "--roots <DIR>..."),
        (&["mcp", "--json"], "--roots <DIR>..."),
        (
            &["mcp", "--roots", roots, "--max-chars", "many"],
            "invalid value 'many' for '--max-chars",
        ),
        (
            &["mcp", "--roots", roots, "--cursor", "x"],
            "unexpected argument '--cursor' found",
        ),
        // A flag every verb takes, before the verb.
        (
            &["--index-dir", dir, "mcp", "--nosuch"],
            "unexpected argument '--nosuch' found",
        ),
        (
            &["--max-chars", "100", "mcp", "--log-level", "warn"],
            "unexpected argument '--log-level' found",
        ),
        // A flag of another verb's there, which duscope refuses itself.
        (
            &["--save", "mcp", "--roots", roots],
            "--save comes before the verb",
        ),
    ];
    for (args, said) in refused {
        let plain = run(args, &[]);
        for vars in json {
            let out = run(args, vars);
            assert_eq!(out.status.code(), Some(2), "{args:?} {vars:?}");
            let (stdout, stderr) = (
                String::from_utf8(out.stdout).unwrap(),
                String::from_utf8(out.stderr).unwrap(),
            );
            assert_eq!(stdout, "", "{args:?} {vars:?}");
            assert!(stderr.contains(said), "{args:?} {vars:?}: {stderr}");
            assert_eq!(
                stderr,
                String::from_utf8_lossy(&plain.stderr),
                "{args:?} {vars:?}"
            );
        }
    }
    // Another verb's, and a command line's without one: the envelope.
    let others: [&[&str]; 4] = [
        &["top", "mcp", "--nosuch", "--json"],
        &["--index-dir", "mcp", "top", "--nosuch"],
        &["scan", "mcp", "--nosuch"],
        &["./mcp", "--nosuch"],
    ];
    for args in others {
        for vars in json {
            let out = run(args, vars);
            assert_eq!(out.status.code(), Some(2), "{args:?} {vars:?}");
            assert!(out.stderr.is_empty(), "{args:?} {vars:?}: {out:?}");
            let error = stdout(&out)["error"].clone();
            assert_eq!(error["code"], "usage", "{args:?} {vars:?}");
            assert_eq!(
                error["message"], "unexpected argument '--nosuch' found",
                "{args:?} {vars:?}"
            );
        }
    }
    // The help a person or an agent asks for is no refusal.
    for vars in json {
        let out = run(&["mcp", "--help"], vars);
        assert!(out.status.success(), "{vars:?}: {out:?}");
        let help = String::from_utf8(out.stdout).unwrap();
        assert!(help.contains("--roots <DIR>"), "{vars:?}: {help}");
        assert!(out.stderr.is_empty(), "{vars:?}");
    }
}

/// What clap's refusal of `arg`, an argument `top` does not take, shows on
/// stderr, by the rule people's text is shown by.
fn clap_refusal(env: &TestEnv, arg: &str) -> String {
    let out = run(env, &["top", arg]);
    assert_eq!(out.status.code(), Some(2), "{arg:?}");
    assert!(out.stdout.is_empty(), "{arg:?}");
    let shown = String::from_utf8(out.stderr).unwrap();
    assert!(shown.contains("error: unexpected argument '"), "{shown}");
    assert!(shown.contains("Usage:"), "{shown}");
    shown
}

#[test]
fn p5_cli_09_clap_s_refusal_shows_a_bidi_character_as_its_escape() {
    let env = TestEnv::new();
    let shown = clap_refusal(&env, "--bogus\u{202e}exe.txt");
    assert!(!shown.contains('\u{202e}'), "{shown:?}");
    assert!(shown.contains("'--bogus\\x202eexe.txt'"), "{shown}");
}

#[test]
fn p5_cli_09_clap_s_refusal_shows_a_zero_width_character_as_its_escape() {
    let env = TestEnv::new();
    let shown = clap_refusal(&env, "--bo\u{200b}gus");
    assert!(!shown.contains('\u{200b}'), "{shown:?}");
    assert!(shown.contains("'--bo\\x200bgus'"), "{shown}");
}

#[test]
fn p5_cli_09_clap_s_refusal_tells_a_backslash_from_an_escape() {
    let env = TestEnv::new();
    // The four characters `\x1b`, typed, and the escape character itself.
    let typed = clap_refusal(&env, "--bo\\x1bgus");
    let escape = clap_refusal(&env, "--bo\x1bgus");
    assert!(typed.contains("'--bo\\\\x1bgus'"), "{typed}");
    assert!(escape.contains("'--bo\\x1bgus'"), "{escape}");
    assert!(!escape.contains('\x1b'), "{escape:?}");
    assert_ne!(typed, escape);
}

#[test]
fn p5_cli_09_a_mistyped_verb_is_a_usage_error() {
    let env = TestEnv::new();
    let error = refused(&env, &["tpo", "--json"]);
    assert_eq!(error["code"], "usage");
    assert_eq!(error["message"], "tpo is neither a verb nor a path");
    assert_eq!(error["hint"], "Run duscope top");
    // A path that says it is one is looked for as one.
    let out = run(&env, &["./tpo", "--json"]);
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(stdout(&out)["error"]["code"], "scan_not_found");
    let out = run(&env, &["quarterly", "--json"]);
    assert_eq!(out.status.code(), Some(3));
    // A directory of that name is scanned.
    fs::create_dir(env.work_dir().join("tpo")).unwrap();
    let out = run(&env, &["tpo", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn p5_cli_09_no_scan_says_which_saved_scans_it_takes() {
    let env = TestEnv::new();
    let root = small_tree(&env);
    let out = run(&env, &["top", text(&root), "--no-scan", "--json"]);
    assert_eq!(out.status.code(), Some(3));
    let error = stdout(&out)["error"].clone();
    assert_eq!(error["code"], "scan_not_found");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("taken with this command's scan options"),
        "{message}"
    );
    assert_eq!(
        error["hint"],
        format!(
            "Run duscope scans {} to list its saved scans and name one with --scan, or drop --no-scan",
            root.display()
        )
        .as_str()
    );
}

#[test]
fn p5_cli_09_the_next_page_s_hint_leaves_out_the_output_file() {
    let env = TestEnv::new();
    let root = small_tree(&env);
    let file = env.tmp_dir().canonicalize().unwrap().join("page.json");
    for spelled in [
        vec!["-qo".to_owned(), text(&file).to_owned()],
        vec![format!("--output={}", file.display())],
        vec![format!("-o{}", file.display())],
    ] {
        let mut args = vec!["top", text(&root), "--limit", "1", "--json"];
        args.extend(spelled.iter().map(String::as_str));
        let out = run(&env, &args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let page: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert!(page["next_cursor"].is_string(), "{page}");
        let next: Vec<&str> = page["next"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap())
            .collect();
        let hint = next
            .iter()
            .find(|n| n.contains("--cursor"))
            .unwrap_or_else(|| panic!("{next:?}"));
        assert!(hint.starts_with(&format!("duscope top {} --limit 1 --json", root.display())));
        assert!(
            !hint.contains(" -o") && !hint.contains("--output"),
            "{hint}"
        );
        assert!(!hint.contains("page.json"), "{hint}");
        fs::remove_file(&file).unwrap();
    }
}

#[test]
fn p5_cli_09_a_suggested_command_pastes_with_a_quote_in_its_path() {
    let env = TestEnv::new();
    let root = env.tmp_dir().canonicalize().unwrap().join("it's a 'tree'");
    for (dir, size) in [("a", 3000), ("b", 2000), ("c", 1000)] {
        fs::create_dir_all(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("f"), vec![b'x'; size]).unwrap();
    }
    let first = stdout(&run(&env, &["top", text(&root), "--limit", "1", "--json"]));
    let hint = first["next"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .find(|n| n.contains("--cursor"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    // A single quote is quoted without a backslash, which a display that
    // escapes backslashes would double.
    assert!(!hint.contains('\\'), "{hint}");
    assert!(hint.contains(r#"'"'"'"#), "{hint}");
    // Run as a shell reads it, the hint reaches the same tree.
    let bin = duscope_testkit::duscope_bin();
    let path = format!(
        "{}:{}",
        bin.parent().unwrap().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = env
        .command("sh")
        .arg("-c")
        .arg(&hint)
        .env("PATH", path)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let second = stdout(&out);
    assert_eq!(second["ok"], true, "{second}");
    assert_eq!(second["query"]["path"], first["query"]["path"]);
    assert_eq!(second["query"]["path"], text(&root));
    assert_ne!(second["entries"], first["entries"]);
}
