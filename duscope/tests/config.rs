//! P2-CORE-02: the configuration file, the environment, and what goes to
//! stderr (`-v`, `-vv`, `--debug`, `-q`); P5-WALK-04: the walk's counters on
//! `-v` and `-vv`.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use duscope_testkit::{TestEnv, golden};

/// Writes `text` as the configuration file the environment's
/// `XDG_CONFIG_HOME` points at, and returns its path.
fn config(env: &TestEnv, text: &str) -> PathBuf {
    let dir = env.xdg_config_home().join("duscope");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    fs::write(&path, text).unwrap();
    path
}

/// A small tree of its own: two files in `a/`, one in `b/`.
fn tree(env: &TestEnv) -> PathBuf {
    let root = env.work_dir().join("tree");
    fs::create_dir_all(root.join("a")).unwrap();
    fs::create_dir_all(root.join("b")).unwrap();
    fs::write(root.join("a/one.bin"), vec![1u8; 40_000]).unwrap();
    fs::write(root.join("a/two.txt"), b"two").unwrap();
    fs::write(root.join("b/three.bin"), vec![3u8; 9_000]).unwrap();
    root
}

fn run(env: &TestEnv, args: &[&str], vars: &[(&str, &str)]) -> Output {
    env.cmd()
        .args(args)
        .envs(vars.iter().copied())
        .output()
        .unwrap()
}

fn json(out: &Output) -> serde_json::Value {
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!("{e}: {}", String::from_utf8_lossy(&out.stdout));
    })
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn p2_core_02_the_precedence_matrix() {
    // Flag > environment > file > built-in, for a value each of the three
    // can set (--threads, DUSCOPE_THREADS, [defaults] threads), in every
    // combination; thread_count reports the winner.
    let env = TestEnv::new();
    let root = tree(&env);
    let root = root.to_str().unwrap();
    let builtin = json(&run(
        &env,
        &["top", root, "--json", "--config", "none", "--no-save"],
        &[],
    ));
    let builtin = builtin["scan"]["thread_count"].as_u64().unwrap();
    for flag in [false, true] {
        for var in [false, true] {
            for file in [false, true] {
                config(
                    &env,
                    if file {
                        "[defaults]\nthreads = 3\n"
                    } else {
                        ""
                    },
                );
                // Each case scans: a saved scan would answer with the
                // thread count it was taken with (P2-IDX-03).
                let mut args = vec!["top", root, "--json", "--no-save"];
                if flag {
                    args.extend(["--threads", "7"]);
                }
                let vars: &[(&str, &str)] = if var {
                    &[("DUSCOPE_THREADS", "5")]
                } else {
                    &[]
                };
                let expected = if flag {
                    7
                } else if var {
                    5
                } else if file {
                    3
                } else {
                    builtin
                };
                let got = json(&run(&env, &args, vars))["scan"]["thread_count"].clone();
                assert_eq!(got, expected, "flag {flag}, environment {var}, file {file}");
            }
        }
    }
    // The format: --plain > DUSCOPE_FORMAT > an agent's variable > the file
    // > plain off a terminal.
    config(&env, "[defaults]\nformat = \"json\"\nsize = \"apparent\"\n");
    let from_file = json(&run(&env, &["top", root], &[]));
    assert_eq!(from_file["scan"]["size_kind"], "apparent");
    let out = run(&env, &["top", root], &[("DUSCOPE_FORMAT", "plain")]);
    assert!(serde_json::from_slice::<serde_json::Value>(&out.stdout).is_err());
    let out = run(
        &env,
        &["top", root, "--plain"],
        &[("DUSCOPE_FORMAT", "json")],
    );
    assert!(serde_json::from_slice::<serde_json::Value>(&out.stdout).is_err());
    config(&env, "[defaults]\nformat = \"plain\"\n");
    json(&run(&env, &["top", root], &[("CLAUDECODE", "1")]));
    // --size and --apparent-size beat the file's size.
    config(&env, "[defaults]\nsize = \"apparent\"\n");
    let flag = json(&run(
        &env,
        &["top", root, "--json", "--size", "allocated"],
        &[],
    ));
    assert_eq!(flag["scan"]["size_kind"], "allocated");
}

#[test]
fn p2_core_02_a_duscope_toml_inside_the_tree_is_ignored() {
    let env = TestEnv::new();
    let root = tree(&env);
    fs::write(
        root.join(".duscope.toml"),
        "[defaults]\nsize = \"apparent\"\nlimit = 1\n\n[excludes]\npatterns = [\"a\"]\n",
    )
    .unwrap();
    fs::write(
        root.join("a/.duscope.toml"),
        "[defaults]\nsize = \"apparent\"\n",
    )
    .unwrap();
    let envelope = json(&run(&env, &["top", root.to_str().unwrap(), "--json"], &[]));
    assert_eq!(envelope["scan"]["size_kind"], "allocated");
    assert_eq!(envelope["scan"]["excluded_count"], 0);
    assert!(envelope["entries"].as_array().unwrap().len() > 1);
}

#[test]
fn p2_core_02_debug_output_shape() {
    let env = TestEnv::new();
    let fixtures = env.fixtures();
    if !fixtures.unreadable_effective() {
        duscope_testkit::skip("running as root, the mode-000 directory is readable");
        return;
    }
    let root = fixtures.case_root("unreadable");
    // Two workers, so the shape has two worker lines on every machine.
    let out = run(
        &env,
        &[
            "scan",
            root.to_str().unwrap(),
            "--debug",
            "--json",
            "--threads",
            "2",
        ],
        &[],
    );
    json(&out);
    let real = fs::canonicalize(&root).unwrap();
    let shape: String = stderr(&out)
        .lines()
        .filter(|line| line.starts_with("duscope: "))
        .map(|line| shape(line, &real, &root) + "\n")
        .collect();
    // Linux's walk is a listing line and a stat line (P5-WALK-04).
    let os = std::env::consts::OS;
    golden(&format!("scan_stderr_debug@{os}.snap"), &shape);
}

/// `line` with the root as `<root>`, the volume's mount point and type as
/// `<mount>` and `<type>`, and every number as `N`.
fn shape(line: &str, real: &Path, given: &Path) -> String {
    let mut line = line
        .replace(real.to_str().unwrap(), "<root>")
        .replace(given.to_str().unwrap(), "<root>");
    if let Some(rest) = line.strip_prefix("duscope: volume ")
        && let Some((_, after)) = rest.split_once(": ")
        && let Some((_, after)) = after.split_once(", ")
    {
        line = format!("duscope: volume <mount>: <type>, {after}");
    }
    let mut shaped = String::new();
    let mut in_number = false;
    for c in line.chars() {
        let digit = c.is_ascii_digit() || (in_number && matches!(c, ',' | '.'));
        if digit && !in_number {
            shaped.push('N');
        } else if !digit {
            shaped.push(c);
        }
        in_number = digit;
    }
    shaped
}

#[test]
fn p2_core_02_v_prints_phase_timings_and_stdout_stays_the_envelope() {
    let env = TestEnv::new();
    let root = tree(&env);
    let root = root.to_str().unwrap();
    let out = run(&env, &["scan", root, "-v", "--json"], &[]);
    json(&out);
    let err = stderr(&out);
    // On Linux the walk is two lines (P5-WALK-04).
    assert!(
        err.contains("duscope: walk: 6 entries, 3 directories")
            || err.contains("duscope: stat: 6 entries"),
        "{err}"
    );
    assert!(err.contains("duscope: roll-up: "), "{err}");
    assert!(
        !err.contains("duscope: workers: "),
        "-v leaves -vv's figures out: {err}"
    );
    let out = run(&env, &["scan", root, "-vv", "--json"], &[]);
    json(&out);
    let err = stderr(&out);
    assert!(err.contains("duscope: workers: "), "{err}");
    assert!(err.contains("duscope: volume "), "{err}");
    // The environment's filter, when no flag is given.
    let out = run(&env, &["scan", root, "--json"], &[("DUSCOPE_LOG", "info")]);
    assert!(stderr(&out).contains("duscope: roll-up: "));
    let out = run(&env, &["scan", root, "--json"], &[("RUST_LOG", "info")]);
    assert!(stderr(&out).contains("duscope: roll-up: "));
    let out = run(&env, &["scan", root, "--json"], &[]);
    assert!(!stderr(&out).contains("duscope: roll-up: "));
}

/// The number before `what` in the stderr line that starts with `prefix`.
fn count_in(err: &str, prefix: &str, what: &str) -> Option<u64> {
    let line = err.lines().find(|line| line.starts_with(prefix))?;
    let before = line.split(what).next()?;
    let number = before.rsplit(' ').next()?;
    number.replace(',', "").parse().ok()
}

#[test]
fn p5_walk_04_vv_prints_one_line_per_worker() {
    let env = TestEnv::new();
    let root = tree(&env);
    let root = root.to_str().unwrap();
    let out = run(
        &env,
        &["scan", root, "-vv", "--threads", "3", "--json"],
        &[],
    );
    json(&out);
    let err = stderr(&out);
    let workers: Vec<&str> = err
        .lines()
        .filter(|line| line.starts_with("duscope: worker "))
        .collect();
    assert_eq!(workers.len(), 3, "{err}");
    for (n, line) in workers.iter().enumerate() {
        assert!(
            line.starts_with(&format!("duscope: worker {n}: ")),
            "{line}"
        );
        assert!(line.contains(" s busy of "), "{line}");
    }
    // The workers delivered every entry but the root, which the walk reads.
    let delivered: u64 = workers
        .iter()
        .map(|line| count_in(line, "duscope: worker ", " entries").unwrap())
        .sum();
    let entries = count_in(&err, "duscope: walk: ", " entries")
        .or_else(|| count_in(&err, "duscope: stat: ", " entries"))
        .unwrap();
    assert_eq!((delivered, entries), (5, 6), "{err}");
    // -v leaves them out.
    let out = run(&env, &["scan", root, "-v", "--json"], &[]);
    assert!(
        !stderr(&out).contains("duscope: worker "),
        "{}",
        stderr(&out)
    );
}

#[test]
fn p5_walk_04_on_linux_v_prints_a_listing_line_and_a_stat_line() {
    let env = TestEnv::new();
    let root = tree(&env);
    let out = run(&env, &["scan", root.to_str().unwrap(), "-v", "--json"], &[]);
    json(&out);
    let err = stderr(&out);
    let walk = err.contains("duscope: walk: ");
    let split = err.contains("duscope: listing: 3 directories in ")
        && err.contains("duscope: stat: 6 entries, 0 MB in ");
    if std::env::consts::OS == "linux" {
        assert!(
            split && !walk,
            "listing and stat in place of the walk: {err}"
        );
    } else {
        // macOS lists and reads attributes in one call: one walk line.
        assert!(walk && !split, "{err}");
    }
}

#[test]
fn p2_core_02_q_keeps_warnings_off_stderr() {
    let env = TestEnv::new();
    let fixtures = env.fixtures();
    if !fixtures.unreadable_effective() {
        duscope_testkit::skip("running as root, the mode-000 directory is readable");
        return;
    }
    let root = fixtures.case_root("unreadable");
    let root = root.to_str().unwrap();
    let out = run(&env, &["scan", root, "--plain"], &[]);
    assert!(stderr(&out).contains("warning: "), "{}", stderr(&out));
    let out = run(&env, &["scan", root, "--plain", "-q"], &[]);
    assert!(out.status.success());
    assert!(!stderr(&out).contains("warning: "), "{}", stderr(&out));
    // The envelope keeps them.
    let envelope = json(&run(&env, &["scan", root, "--json", "-q"], &[]));
    assert_eq!(envelope["warnings"][0]["code"], "partial_read");
}

#[test]
fn p2_core_02_a_bad_file_is_a_usage_error_naming_its_line() {
    let env = TestEnv::new();
    let root = tree(&env);
    let root = root.to_str().unwrap();
    let path = config(&env, "[defaults]\nthreads = 2\nsize = \"huge\"\n");
    let out = run(&env, &["top", root, "--json"], &[]);
    assert_eq!(out.status.code(), Some(2));
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(envelope["error"]["code"], "usage");
    let message = envelope["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with(&format!("{}:3: [defaults] size: ", path.display())),
        "{message}"
    );
    config(&env, "[defaults]\ncolour = \"age\"\n");
    let out = run(&env, &["top", root, "--json"], &[]);
    assert_eq!(out.status.code(), Some(2));
    // --config none and DUSCOPE_CONFIG=none read no file.
    json(&run(
        &env,
        &["top", root, "--json", "--config", "none"],
        &[],
    ));
    json(&run(
        &env,
        &["top", root, "--json"],
        &[("DUSCOPE_CONFIG", "none")],
    ));
    // A file the user names must be there.
    let out = run(
        &env,
        &[
            "top",
            root,
            "--json",
            "--config",
            "/nonexistent/duscope.toml",
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(2));
    let other = env.work_dir().join("other.toml");
    fs::write(&other, "[defaults]\nsize = \"apparent\"\n").unwrap();
    let named = json(&run(
        &env,
        &["top", root, "--json"],
        &[("DUSCOPE_CONFIG", other.to_str().unwrap())],
    ));
    assert_eq!(named["scan"]["size_kind"], "apparent");
}

#[test]
fn p2_core_02_excludes_and_extra_tables_apply_to_every_scan() {
    let env = TestEnv::new();
    let root = tree(&env);
    let root = root.to_str().unwrap();
    let dir = env.xdg_config_home().join("duscope");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("classes.toml"), "[ext]\nbin = \"media\"\n").unwrap();
    config(
        &env,
        "[excludes]\npatterns = [\"b\"]\n\n[classes]\nextra = \"classes.toml\"\n",
    );
    let top = json(&run(&env, &["top", root, "--json"], &[]));
    assert_eq!(top["scan"]["excluded_count"], 1);
    let by_type = json(&run(&env, &["by-type", root, "--json"], &[]));
    let media = by_type["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["class"] == "media")
        .unwrap_or_else(|| panic!("no media row: {by_type}"));
    assert_eq!(media["file_count"], 1);
}

/// The theme file `docs/rules.md` gives, with its base colour `base` and,
/// where `hidden`, its seventh cycle colour the accent the viewer's cursor
/// is drawn in, which P5-MAP-01 refuses.
fn theme_file(base: &str, hidden: bool) -> String {
    let doc = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/rules.md")).unwrap();
    let from = doc.find("```toml theme\n").unwrap() + "```toml theme\n".len();
    let to = from + doc[from..].find("```").unwrap();
    let theme = doc[from..to].replace("base = \"#1e1e2e\"", &format!("base = \"{base}\""));
    if hidden {
        theme.replacen("\"#f38ba8\", \"#eba0ac\"", "\"#f9e2af\", \"#eba0ac\"", 1)
    } else {
        theme
    }
}

/// The error envelope of a command that failed with a usage error.
fn usage_error(out: &Output) -> serde_json::Value {
    assert_eq!(out.status.code(), Some(2), "{}", stderr(out));
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!("{e}: {}", String::from_utf8_lossy(&out.stdout));
    });
    assert_eq!(envelope["error"]["code"], "usage");
    envelope["error"].clone()
}

/// A usage error on stderr alone, as people are told it: stdout stays
/// empty.
fn told(out: &Output) -> String {
    assert_eq!(out.status.code(), Some(2), "{}", stderr(out));
    assert!(
        out.stdout.is_empty(),
        "stdout: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    stderr(out)
}

/// The hint of every error the configuration file is the cause of.
const FIX_THE_FILE: &str = "Fix the configuration file, or run duscope with --config none";

#[test]
fn p5_cli_12a_an_exported_but_empty_variable_is_unset() {
    let env = TestEnv::new();
    let root = tree(&env);
    let root = root.to_str().unwrap();
    // DUSCOPE_INDEX_DIR: every verb runs, and saves where no variable
    // names a directory.
    let empty: &[(&str, &str)] = &[("DUSCOPE_INDEX_DIR", "")];
    let top = json(&run(&env, &["top", root, "--json"], empty));
    let id = top["scan"]["id"].as_str().unwrap();
    let saved = env.xdg_cache_home().join("duscope/scans");
    assert!(saved.join(format!("{id}.db")).is_file(), "{top}");
    // The hints name the scan as a command without --index-dir reads it.
    let hints: Vec<&str> = top["next"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|hint| hint.as_str())
        .collect();
    assert!(
        hints.iter().any(|hint| hint.contains("--scan ")),
        "{hints:?}"
    );
    assert!(
        hints.iter().all(|hint| !hint.contains("--index-dir")),
        "{hints:?}"
    );
    for args in [
        &["scans", "--json"][..],
        &["scan", root, "--json"],
        &["schema", "--envelope", "top"],
        &["man"],
        &["completions", "zsh"],
        &["agent"],
    ] {
        let out = run(&env, args, empty);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", stderr(&out));
    }
    // The MCP server starts, and ends with its input.
    let out = env
        .cmd()
        .args(["mcp", "--roots", root])
        .env("DUSCOPE_INDEX_DIR", "")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    // The file's index_dir comes next.
    config(&env, "[defaults]\nindex_dir = \"indexes\"\n");
    let top = json(&run(&env, &["top", root, "--json"], empty));
    let id = top["scan"]["id"].as_str().unwrap();
    let configured = env.xdg_config_home().join("duscope/indexes/scans");
    assert!(configured.join(format!("{id}.db")).is_file(), "{top}");
    // DUSCOPE_THREADS: the file's threads.
    config(&env, "[defaults]\nthreads = 3\n");
    let top = json(&run(
        &env,
        &["top", root, "--json", "--no-save"],
        &[("DUSCOPE_THREADS", "")],
    ));
    assert_eq!(top["scan"]["thread_count"], 3);
    // DUSCOPE_THEME: the file's theme draws scan's map.
    let theme = env.xdg_config_home().join("duscope/mine.toml");
    fs::write(&theme, theme_file("#010203", false)).unwrap();
    config(
        &env,
        &format!("[defaults]\ntheme = \"{}\"\n", theme.display()),
    );
    let map = ["scan", root, "--treemap", "always", "--color", "always"];
    let truecolor = [("COLORTERM", "truecolor")];
    let unset = run(&env, &map, &truecolor);
    assert_eq!(unset.status.code(), Some(0), "{}", stderr(&unset));
    let base = "2;1;2;3m";
    let drawn = String::from_utf8_lossy(&unset.stdout).into_owned();
    assert!(drawn.contains(base), "the file's theme: {drawn}");
    let out = run(&env, &map, &[truecolor[0], ("DUSCOPE_THEME", "")]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(String::from_utf8_lossy(&out.stdout).contains(base));
    // A set one beats the file's: Gruvbox's base, not the file's.
    let out = run(&env, &map, &[truecolor[0], ("DUSCOPE_THEME", "gruvbox")]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let drawn = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(drawn.contains("2;40;40;40m"), "Gruvbox's base: {drawn}");
    assert!(!drawn.contains(base), "not the file's theme: {drawn}");
}

#[test]
fn p5_cli_12a_a_configuration_error_answers_as_the_flags_and_environment_ask() {
    let env = TestEnv::new();
    let root = tree(&env);
    let root = root.to_str().unwrap();
    // A bad key after the format: off a terminal, no flag and no variable
    // ask for JSON, so the error is a line on stderr.
    let path = config(&env, "[defaults]\nformat = \"json\"\nthreads = 5000\n");
    let threads = format!("{}:3: [defaults] threads: at most 1024", path.display());
    let err = told(&run(&env, &["top", root], &[]));
    assert!(err.contains(&threads), "{err}");
    assert!(err.contains(FIX_THE_FILE), "{err}");
    // As --json or DUSCOPE_FORMAT asks: the envelope.
    for (args, vars) in [
        (&["top", root, "--json"][..], &[][..]),
        (&["top", root], &[("DUSCOPE_FORMAT", "json")]),
    ] {
        let error = usage_error(&run(&env, args, vars));
        assert_eq!(error["message"], threads.as_str(), "{args:?} {vars:?}");
    }
    // A value refused where it is used is the file's error too.
    let path = config(&env, "[defaults]\nformat = \"json\"\nlimit = 500\n");
    let err = told(&run(&env, &["top", root], &[]));
    let limit = format!(
        "{}:3: [defaults] limit: 500 is more than the 100 rows a list returns",
        path.display()
    );
    assert!(err.contains(&limit), "{err}");
    let error = usage_error(&run(&env, &["top", root, "--json"], &[]));
    assert_eq!(error["message"], limit.as_str());
    // A failure that is not the file's takes the file's format.
    config(&env, "[defaults]\nformat = \"json\"\n");
    let missing = env.work_dir().join("missing");
    let out = run(&env, &["top", missing.to_str().unwrap()], &[]);
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(envelope["error"]["code"], "scan_not_found");
}

#[test]
fn p5_cli_12a_a_configured_value_refused_at_use_names_its_line() {
    let env = TestEnv::new();
    let root = tree(&env);
    let root = root.to_str().unwrap();
    let path = config(&env, "[defaults]\nlimit = 500\n");
    let error = usage_error(&run(&env, &["top", root, "--json"], &[]));
    assert_eq!(
        error["message"],
        format!(
            "{}:2: [defaults] limit: 500 is more than the 100 rows a list returns",
            path.display()
        )
    );
    assert_eq!(error["hint"], FIX_THE_FILE);
    // A verb that takes no --limit runs; a file takes any number of rows.
    json(&run(&env, &["scan", root, "--json"], &[]));
    let file = env.work_dir().join("rows.json");
    let out = run(
        &env,
        &["top", root, "--json", "-o", file.to_str().unwrap()],
        &[],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    // A --limit typed is the flag's.
    let error = usage_error(&run(&env, &["top", root, "--json", "--limit", "500"], &[]));
    let message = error["message"].as_str().unwrap();
    assert!(message.starts_with("--limit 500 "), "{message}");
    // A theme: checked only where the map is drawn.
    let path = config(&env, "[defaults]\ntheme = \"nosuch\"\n");
    let err = told(&run(&env, &["scan", root, "--treemap", "always"], &[]));
    assert!(
        err.contains(&format!("{}:2: [defaults] theme: ", path.display())),
        "{err}"
    );
    assert!(!err.contains("--theme"), "{err}");
    assert!(err.contains(FIX_THE_FILE), "{err}");
    json(&run(&env, &["scan", root, "--json"], &[]));
}

#[test]
fn p5_cli_12a_a_misspelt_theme_fails_alike_in_scan_and_render() {
    let env = TestEnv::new();
    let root = tree(&env);
    let root = root.to_str().unwrap();
    let path = config(&env, "");
    let dir = path.parent().unwrap();
    let scan = ["scan", root, "--treemap", "always"];
    let render = ["render", root, "--format", "svg"];
    let line = format!("{}:2: [defaults] theme: ", path.display());
    let variable: &[(&str, &str)] = &[("DUSCOPE_THEME", "draculla")];
    for (vars, text, named) in [
        (variable, "", "DUSCOPE_THEME=draculla: "),
        (&[][..], "[defaults]\ntheme = \"draculla\"\n", line.as_str()),
    ] {
        config(&env, text);
        for args in [&scan[..], &render[..]] {
            let err = told(&run(&env, args, vars));
            assert!(err.contains(named), "{args:?} {vars:?}: {err}");
            assert!(err.contains("not a theme name"), "{err}");
        }
    }
    // render passes over a pack without colours, from the file or the
    // variable, and draws Mocha.
    config(&env, "[defaults]\ntheme = \"terminal-native\"\n");
    for vars in [&[][..], &[("DUSCOPE_THEME", "no-color")]] {
        let out = run(&env, &render, vars);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        assert!(String::from_utf8_lossy(&out.stdout).contains("fill=\"#1e1e2e\""));
    }
    // A bare file name is the file beside config.toml, wherever duscope
    // runs; one in the working directory alone is not read.
    fs::write(dir.join("mine.toml"), theme_file("#010203", false)).unwrap();
    config(&env, "[defaults]\ntheme = \"mine.toml\"\n");
    for args in [&scan[..], &render[..]] {
        let out = run(&env, args, &[]);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", stderr(&out));
    }
    let out = run(&env, &render, &[]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("fill=\"#010203\""));
    fs::write(
        env.work_dir().join("here.toml"),
        theme_file("#010203", false),
    )
    .unwrap();
    config(&env, "[defaults]\ntheme = \"here.toml\"\n");
    for args in [&scan[..], &render[..]] {
        let err = told(&run(&env, args, &[]));
        assert!(err.contains(&line), "{args:?}: {err}");
    }
    // A theme file that hides the viewer's cursor is refused by every route.
    let hidden = dir.join("hidden.toml");
    fs::write(&hidden, theme_file("#1e1e2e", true)).unwrap();
    let clash = "cycle colour 7 = accent";
    config(&env, "[defaults]\ntheme = \"hidden.toml\"\n");
    for args in [&scan[..], &render[..]] {
        let err = told(&run(&env, args, &[]));
        assert!(
            err.contains(&line) && err.contains(clash),
            "{args:?}: {err}"
        );
    }
    config(&env, "");
    let named = format!("DUSCOPE_THEME={}: ", hidden.display());
    for args in [&scan[..], &render[..]] {
        let err = told(&run(
            &env,
            args,
            &[("DUSCOPE_THEME", hidden.to_str().unwrap())],
        ));
        assert!(
            err.contains(&named) && err.contains(clash),
            "{args:?}: {err}"
        );
    }
}

#[test]
fn p5_cli_12a_a_configured_limit_never_cuts_a_stream() {
    let env = TestEnv::new();
    let root = tree(&env);
    let root = root.to_str().unwrap();
    config(&env, "[defaults]\nlimit = 1\n");
    // Where the built-in 25 applies, the file's limit replaces it.
    let listed = json(&run(&env, &["top", root, "--files", "--json"], &[]));
    assert_eq!(listed["entries"].as_array().unwrap().len(), 1);
    // ndjson has no default limit: every row streams.
    for args in [
        &["top", root, "--files", "--format", "ndjson"][..],
        &["top", root, "--files", "--all"],
    ] {
        let out = run(&env, args, &[]);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        let entries = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|line| line.contains("\"type\":\"entry\""))
            .count();
        assert_eq!(entries, 3, "{args:?}");
    }
}

#[test]
fn p5_cli_12a_a_relative_home_is_no_base_directory() {
    let env = TestEnv::new();
    let root = tree(&env);
    let relative = env.work_dir().join("relative/dir");
    let configured = relative.join(".config/duscope");
    fs::create_dir_all(&configured).unwrap();
    fs::write(
        configured.join("config.toml"),
        "[defaults]\nsize = \"apparent\"\n",
    )
    .unwrap();
    let out = env
        .cmd()
        .args(["top", root.to_str().unwrap(), "--json"])
        .env("HOME", "relative/dir")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("DUSCOPE_INDEX_DIR")
        .output()
        .unwrap();
    let top = json(&out);
    // No configuration read, and nothing saved, under the working
    // directory.
    assert_eq!(top["scan"]["size_kind"], "allocated");
    let entries: Vec<String> = fs::read_dir(&relative)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, [".config"]);
}

#[test]
fn p5_cli_12a_a_size_needs_a_digit_and_a_config_path_a_name() {
    let env = TestEnv::new();
    let root = tree(&env);
    let root = root.to_str().unwrap();
    for size in [".", ".K", "K", ""] {
        let err = told(&run(&env, &["top", root, "--min-size", size], &[]));
        assert!(err.contains("is not a size"), "{size:?}: {err}");
    }
    // A fraction with no whole part is still a size: 0.5K is 512 bytes.
    let listed = json(&run(
        &env,
        &[
            "top",
            root,
            "--files",
            "--json",
            "--size",
            "apparent",
            "--min-size",
            ".5K",
        ],
        &[],
    ));
    assert_eq!(listed["entries"].as_array().unwrap().len(), 2);
    let err = told(&run(&env, &["top", root, "--config", ""], &[]));
    assert!(err.contains("'--config <FILE>'"), "{err}");
}

#[test]
fn p5_cli_12a_diff_takes_the_configured_limit_as_a_list_verb_does() {
    let env = TestEnv::new();
    let root = env.work_dir().join("grown");
    fs::create_dir_all(&root).unwrap();
    let names = ["a.bin", "b.bin", "c.bin"];
    for name in names {
        fs::write(root.join(name), vec![1u8; 1 << 20]).unwrap();
    }
    let root = fs::canonicalize(&root).unwrap();
    let save = || {
        let args = ["scan", root.to_str().unwrap(), "--save", "--json"];
        let saved = json(&run(&env, &args, &[]));
        saved["scan"]["id"].as_str().unwrap().to_owned()
    };
    let before = save();
    for name in names {
        fs::write(root.join(name), vec![2u8; 3 << 20]).unwrap();
    }
    let after = save();
    let diff = |more: &[&str]| {
        let mut args = vec!["diff", before.as_str(), after.as_str(), "--min-delta", "1"];
        args.extend_from_slice(more);
        run(&env, &args, &[])
    };
    // Where the built-in 25 applies, the file's limit replaces it.
    config(&env, "[defaults]\nlimit = 1\n");
    let listed = json(&diff(&["--json"]));
    assert_eq!(listed["entries"].as_array().unwrap().len(), 1, "{listed}");
    // A stream has no default limit: every row.
    let out = diff(&["--format", "ndjson"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let rows = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.contains("\"type\":\"entry\""))
        .count();
    assert!(rows >= names.len(), "{rows} rows");
    // Past 100 rows, the file's limit is refused naming its line, and a
    // typed one naming the flag.
    let path = config(&env, "[defaults]\nlimit = 500\n");
    let error = usage_error(&diff(&["--json"]));
    assert_eq!(
        error["message"],
        format!(
            "{}:2: [defaults] limit: 500 is more than the 100 rows a list returns",
            path.display()
        )
    );
    assert_eq!(error["hint"], FIX_THE_FILE);
    let error = usage_error(&diff(&["--json", "--limit", "500"]));
    let message = error["message"].as_str().unwrap();
    assert!(message.starts_with("--limit 500 "), "{message}");
}
