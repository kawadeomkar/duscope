//! P5-CORE-24B: what the list verbs tell a person about times and rows. A
//! table's or `--plain`'s footer says how many of the rows matched it shows
//! when the list was cut, on `scan`, `rescan`, `import` and `diff` as on the
//! list verbs, and a saved scan's time with its zone; `--since` and
//! `--until` take a day alone or a time with its offset, nothing else; a
//! date past the range, an age in minutes and a `TZ` the system cannot read
//! are each refused or warned of in the grammar's own words; and the help
//! says what the rows of `top`, `stale` and `by-type` add up to.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::Path;
use std::process::Output;

use duscope_testkit::TestEnv;
use serde_json::Value;

fn run(env: &TestEnv, args: &[&str]) -> Output {
    env.cmd().args(args).output().unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn ok(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        stderr(out)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", stdout(out)))
}

/// The error of a command that exits 2 with `usage`.
fn usage(out: &Output) -> Value {
    assert_eq!(out.status.code(), Some(2), "{}", stderr(out));
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer["error"]["code"], "usage", "{answer}");
    answer["error"].clone()
}

/// A tree of five directories, each one file larger than the last, saved;
/// its path, resolved.
fn saved_tree(env: &TestEnv) -> String {
    let root = env.work_dir().join("tree");
    for (i, dir) in ["a", "b", "c", "d", "e"].into_iter().enumerate() {
        fs::create_dir_all(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("f"), vec![b'x'; 10_000 * (i + 1)]).unwrap();
    }
    let root = fs::canonicalize(root).unwrap();
    let root = root.to_str().unwrap().to_owned();
    ok(&run(env, &["scan", &root, "--save", "--json"]));
    root
}

/// `text` with every run of blanks one space: help as clap wraps it.
fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn p5_core_24b_a_cut_list_says_how_many_of_its_rows_it_shows() {
    let env = TestEnv::new();
    let root = saved_tree(&env);
    let all = ok(&run(&env, &["top", &root, "--json"]));
    assert_eq!(all["total_count"], 5, "{all}");
    // The table, built whole: its footer is its last line.
    let table = run(&env, &["top", &root, "--limit", "2", "--format", "table"]);
    assert!(table.status.success(), "{}", stderr(&table));
    let text = stdout(&table);
    assert_eq!(text.lines().count(), 4, "{text}");
    let footer = text.lines().last().unwrap();
    assert!(footer.starts_with("2 of 5 rows shown · "), "{text}");
    // --plain, whose rows stream: the footer on stderr.
    let plain = run(&env, &["top", &root, "--limit", "2", "--plain"]);
    assert!(plain.status.success(), "{}", stderr(&plain));
    assert_eq!(stdout(&plain).lines().count(), 2);
    assert!(
        stderr(&plain).starts_with("2 of 5 rows shown · "),
        "{}",
        stderr(&plain)
    );
    // The other list verbs say it alike; a count is a cut of no rows.
    for (args, said) in [
        (
            &["top", &root, "--files", "--limit", "3", "--plain"][..],
            "3 of 5",
        ),
        // tree's rows: the root, its five directories and their files.
        (&["tree", &root, "--limit", "4", "--plain"], "4 of 11"),
        (
            &[
                "stale",
                &root,
                "--older-than",
                "0h",
                "--min-size",
                "1",
                "--limit",
                "1",
                "--plain",
            ],
            "1 of 5",
        ),
        (&["top", &root, "--limit", "0", "--plain"], "0 of 5"),
    ] {
        let out = run(&env, args);
        assert!(out.status.success(), "{args:?}: {}", stderr(&out));
        let footer = stderr(&out);
        assert!(
            footer.starts_with(&format!("{said} rows shown · ")),
            "{args:?}: {footer}"
        );
    }
    // A list shown whole says nothing of it.
    for args in [
        &["top", &root, "--format", "table"][..],
        &["top", &root, "--limit", "5", "--plain"],
        &["top", &root, "--all", "--plain"],
    ] {
        let out = run(&env, args);
        assert!(out.status.success(), "{args:?}: {}", stderr(&out));
        let said = format!("{}{}", stdout(&out), stderr(&out));
        assert!(!said.contains(" rows shown"), "{args:?}: {said}");
    }
}

/// `scan`, `rescan` and `import` list their 25 largest directories, with no
/// flag for more: each says how many of the tree's 30 those are.
#[test]
fn p5_core_24b_a_scan_a_rescan_and_an_import_say_how_many_rows_they_show() {
    let env = TestEnv::new();
    let root = env.work_dir().join("tree");
    for i in 0..30 {
        let dir = root.join(format!("d{i:02}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("f"), vec![b'x'; 5_000 * (i + 1)]).unwrap();
    }
    let root = fs::canonicalize(root).unwrap();
    let root = root.to_str().unwrap();
    let saved = ok(&run(&env, &["scan", root, "--save", "--json"]));
    assert_eq!(
        (&saved["returned_count"], &saved["total_count"]),
        (&Value::from(25), &Value::from(30)),
        "{saved}"
    );
    let id = saved["scan"]["id"].as_str().unwrap();
    let export = env.tmp_dir().join("tree.ncdu.json");
    let export = export.to_str().unwrap();
    let out = run(
        &env,
        &["export", "--scan", id, "--format", "ncdu", "-o", export],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let mut wrong = Vec::new();
    for args in [
        &["scan", root, "--format", "table"][..],
        &["scan", root, "--plain"],
        &["rescan", "--scan", id, "--format", "table"],
        &["rescan", "--scan", id, "--plain"],
        // import's --format is the file's: its table is a terminal's alone.
        &["import", export, "--plain"],
    ] {
        let out = run(&env, args);
        assert!(out.status.success(), "{args:?}: {}", stderr(&out));
        // The table's footer ends stdout, --plain's goes to stderr.
        let said = format!("{}{}", stdout(&out), stderr(&out));
        if !said
            .lines()
            .any(|line| line.starts_with("25 of 30 rows shown · "))
        {
            wrong.push(format!("{args:?}: {said}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `diff`'s footer gives the envelope's counts when `--limit` cut its list,
/// beside the totals, which count what the rows leave out.
#[test]
fn p5_core_24b_a_cut_diff_says_how_many_of_its_changes_it_shows() {
    let env = TestEnv::new();
    let root = saved_tree(&env);
    for (i, dir) in ["a", "b", "c", "d"].into_iter().enumerate() {
        let grown = vec![b'x'; 100_000 * (i + 1)];
        fs::write(Path::new(&root).join(dir).join("new"), grown).unwrap();
    }
    let scans = ok(&run(&env, &["scans", "--json"]));
    let old = scans["entries"][0]["id"].as_str().unwrap();
    let saved = ok(&run(&env, &["scan", &root, "--save", "--json"]));
    let new = saved["scan"]["id"].as_str().unwrap();
    let diff = |extra: &[&str]| {
        let out = run(
            &env,
            &[&["diff", old, new, "--min-delta", "1"][..], extra].concat(),
        );
        assert!(out.status.success(), "{extra:?}: {}", stderr(&out));
        out
    };
    let cut = ok(&diff(&["--limit", "2", "--json"]));
    assert_eq!(cut["returned_count"], 2, "{cut}");
    let total = cut["total_count"].as_u64().unwrap();
    assert!(total > 2, "{cut}");
    // The table, built whole, and --plain, whose rows stream.
    let table = stdout(&diff(&["--limit", "2", "--format", "table"]));
    let plain = diff(&["--limit", "2", "--plain"]);
    assert_eq!(stdout(&plain).lines().count(), 2);
    let said = format!("2 of {total} rows shown · +");
    for footer in [table.lines().last().unwrap(), &stderr(&plain)] {
        assert!(footer.starts_with(&said), "{said}: {footer}");
        assert!(footer.contains(" added · -"), "{footer}");
    }
    // A diff shown whole says nothing of it.
    let limit = total.to_string();
    for extra in [
        &["--format", "table"][..],
        &["--limit", &limit, "--plain"],
        &["--all", "--plain"],
    ] {
        let out = diff(extra);
        let said = format!("{}{}", stdout(&out), stderr(&out));
        assert!(said.contains(" added · -"), "{extra:?}: {said}");
        assert!(!said.contains(" rows shown"), "{extra:?}: {said}");
    }
}

#[test]
fn p5_core_24b_a_saved_scans_footer_time_names_its_zone() {
    let env = TestEnv::new();
    let root = saved_tree(&env);
    let scans = ok(&run(&env, &["scans", "--json"]));
    // `2037-01-01T00:00:00Z` to the minute, as people read it.
    let finished = scans["entries"][0]["finished_at"].as_str().unwrap();
    let minute = format!("{}Z", finished[..16].replace('T', " "));
    for zone in ["UTC", "America/Los_Angeles", "Asia/Kathmandu"] {
        let out = env
            .cmd()
            .env("TZ", zone)
            .args(["top", &root, "--format", "table"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{zone}: {}", stderr(&out));
        let text = stdout(&out);
        let footer = text.lines().last().unwrap();
        assert!(
            footer.ends_with(&format!(" from {minute}")),
            "{zone}: {footer}"
        );
    }
}

#[test]
fn p5_core_24b_a_time_without_an_offset_is_refused_with_the_offset_form() {
    let env = TestEnv::new();
    let root = saved_tree(&env);
    for (flag, date) in [
        ("--since", "2026-12-23T09:00"),
        ("--until", "2026-12-23 09:00"),
        ("--since", "2026-12-23T23:59:59"),
    ] {
        let error = usage(&run(&env, &["top", &root, "--files", "--json", flag, date]));
        assert_eq!(
            error["message"],
            format!("{flag} {date:?} is not a date: use RFC 3339 or YYYY-MM-DD"),
            "{error}"
        );
        let hint = error["hint"].as_str().unwrap();
        assert!(
            hint.contains(&format!("{flag} 2026-12-23T09:00:00Z")),
            "{hint}"
        );
    }
    // The two forms still answer, the day alone at its midnight.
    for date in [
        "2026-12-23",
        "2026-12-23T09:00:00Z",
        "2026-12-23T09:00:00+01:00",
    ] {
        ok(&run(
            &env,
            &["top", &root, "--files", "--json", "--since", date],
        ));
    }
}

#[test]
fn p5_core_24b_a_date_past_the_range_is_refused_in_the_grammars_words() {
    let env = TestEnv::new();
    let root = saved_tree(&env);
    for date in ["9999-12-31", "9999-12-31T00:00:00Z"] {
        let error = usage(&run(&env, &["top", &root, "--json", "--until", date]));
        assert_eq!(
            error["message"],
            format!(
                "--until {date:?} is later than the last instant duscope reads, \
                 9999-12-30T22:00:00Z"
            ),
            "{error}"
        );
    }
}

#[test]
fn p5_core_24b_an_age_in_minutes_names_the_units_an_age_takes() {
    let env = TestEnv::new();
    let root = saved_tree(&env);
    let error = usage(&run(&env, &["top", &root, "--json", "--older-than", "30m"]));
    assert_eq!(
        error["message"],
        "--older-than \"30m\": m is ambiguous; use a whole number of h, d, w or y \
         (the smallest unit is an hour; a month is 30d)",
        "{error}"
    );
    let error = usage(&run(
        &env,
        &["top", &root, "--json", "--newer-than", "0.5h"],
    ));
    assert_eq!(
        error["message"],
        "--newer-than \"0.5h\" is not an age: use a whole number of h, d, w or y (180d)",
        "{error}"
    );
}

/// `tz_unavailable`'s hint where `TZ` is set: a typo in its name and a
/// system that lacks the zone read alike, and it covers both.
const TZ_HINT: &str = "Check the zone's name, install the tzdata package if the system has no \
                       zoneinfo, or give dates in RFC 3339";

#[test]
fn p5_core_24b_an_unreadable_tz_is_named_not_taken_for_missing_zoneinfo() {
    let env = TestEnv::new();
    let root = saved_tree(&env);
    let out = env
        .cmd()
        .env("TZ", "Nowhere/Bogus")
        .args(["top", &root, "--files", "--json", "--since", "2020-01-01"])
        .output()
        .unwrap();
    let answer = ok(&out);
    let warnings = answer["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{answer}");
    assert_eq!(warnings[0]["code"], "tz_unavailable");
    assert_eq!(
        warnings[0]["message"],
        "TZ=\"Nowhere/Bogus\" names no zone the system can read; dates were read as UTC"
    );
    assert_eq!(warnings[0]["hint"], TZ_HINT);
    // A person reads the same on stderr.
    let out = env
        .cmd()
        .env("TZ", "Nowhere/Bogus")
        .args(["top", &root, "--files", "--since", "2020-01-01"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("TZ=\"Nowhere/Bogus\" names no zone the system can read"),
        "{}",
        stderr(&out)
    );
}

/// A real zone on a system without it, as a slim container is given its
/// zone by `TZ` and holds no tzdata: the name is right, so the hint must
/// name the package, never a zone to set `TZ` to.
#[test]
fn p5_core_24b_a_real_tz_without_its_zoneinfo_is_told_of_tzdata() {
    let env = TestEnv::new();
    let root = saved_tree(&env);
    // A zoneinfo directory that holds one zone, and not this one.
    let zoneinfo = env.tmp_dir().join("zoneinfo");
    fs::create_dir_all(zoneinfo.join("Etc")).unwrap();
    fs::write(zoneinfo.join("Etc/Other"), b"").unwrap();
    let warnings = |since: &str| {
        let out = env
            .cmd()
            .env("TZ", "Europe/Paris")
            .env("TZDIR", &zoneinfo)
            .args(["top", &root, "--files", "--json", "--since", since])
            .output()
            .unwrap();
        ok(&out)["warnings"].as_array().unwrap().clone()
    };
    let warned = warnings("2020-01-01");
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert_eq!(warned[0]["code"], "tz_unavailable");
    assert_eq!(
        warned[0]["message"],
        "TZ=\"Europe/Paris\" names no zone the system can read; dates were read as UTC"
    );
    assert_eq!(warned[0]["hint"], TZ_HINT);
    // The hint's other way out: RFC 3339 needs no zone.
    assert!(warnings("2020-01-01T00:00:00Z").is_empty());
}

#[test]
fn p5_core_24b_the_help_says_what_the_rows_add_up_to_and_what_filters_judge() {
    let env = TestEnv::new();
    let help = |verb: &str| words(&stdout(&run(&env, &[verb, "--help"])));
    let top = help("top");
    for said in [
        "The filters judge the row listed, never a directory passed",
        "--exclude judges the directories above a row too: it leaves out a directory with \
         everything in it",
        "--no-cut-through lists and judges each directory itself",
        "With --files each hard link of a file is a row at the file's full size",
        "YYYY-MM-DD (local midnight), or RFC 3339 with its offset",
    ] {
        assert!(top.contains(said), "top: {said}: {top}");
    }
    let stale = help("stale");
    assert!(
        stale.contains("Each hard link of a file is a row at the file's full size"),
        "{stale}"
    );
    let by_type = help("by-type");
    assert!(
        by_type.contains("a directory's own bytes are in none"),
        "{by_type}"
    );
}
