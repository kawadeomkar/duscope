//! P5-SEC-08: a tool call whose verb cannot use duscope's configuration,
//! or a file the configuration names, quotes neither in its reply: it names
//! the file's role, and the server's debug log says what is wrong. A client
//! confined to the roots may not read the configuration, nor, through a
//! link in a configuration within the roots, a file outside them.

use std::fs::{self, File};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;

use duscope_testkit::TestEnv;
use serde_json::{Value, json};

use super::Server;

#[test]
fn p5_sec_08_no_reply_quotes_duscopes_configuration_or_what_it_names() {
    let env = TestEnv::new();
    let base = env.work_dir().canonicalize().unwrap();
    let (root, out) = (base.join("served"), base.join("elsewhere"));
    fs::create_dir_all(root.join("d")).unwrap();
    fs::create_dir_all(&out).unwrap();
    fs::write(root.join("d/f"), "x").unwrap();
    // A table outside the roots, its first key text the reply must not hold.
    fs::write(out.join("table.toml"), "outsidetext7 = 1\n").unwrap();
    let file = out.join("table.toml");
    let config = env.xdg_config_home().join("duscope/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    for (extra, logged) in [(&[][..], false), (&["--log-level", "debug"][..], true)] {
        let _ = fs::remove_file(&config);
        let mut server = Server::start(&env, &root, extra);
        let scanned = server.call("duscope_scan", &json!({"root": root}));
        assert_eq!(scanned["isError"], false, "{scanned}");
        let (path, file_path) = (json!({"path": root}), json!({"path": root.join("d/f")}));
        let cases = [
            ("outsidetext0 = 1\n".to_owned(), "duscope_summary", &path),
            (
                "[defaults]\nthreads = \"outsidetext1\"\n".to_owned(),
                "duscope_summary",
                &path,
            ),
            (
                "[defaults]\nformat = \"outsidetext2\"\n".to_owned(),
                "duscope_top",
                &path,
            ),
            (
                "[excludes]\npatterns = [\"outsidetext3[\"]\n".to_owned(),
                "duscope_scan",
                &json!({"root": root}),
            ),
            (
                "[classes]\nextra = \"outsidetext4.toml\"\n".to_owned(),
                "duscope_by_type",
                &path,
            ),
            (
                "[caches]\nextra = \"outsidetext5.toml\"\n".to_owned(),
                "duscope_explain",
                &file_path,
            ),
            (
                format!("[caches]\nextra = {:?}\n", file.display().to_string()),
                "duscope_explain",
                &file_path,
            ),
            (
                format!("[classes]\nextra = {:?}\n", file.display().to_string()),
                "duscope_by_type",
                &path,
            ),
        ];
        for (text, tool, arguments) in &cases {
            fs::write(&config, text).unwrap();
            let reply = server.call(tool, arguments);
            assert_eq!(reply["isError"], true, "{tool} {text}: {reply}");
            let error = &reply["structuredContent"]["error"];
            assert_eq!(error["code"], "usage", "{tool} {text}: {reply}");
            let said = reply.to_string();
            assert!(!said.contains("outsidetext"), "{tool} {text}: {reply}");
            assert!(
                !said.contains(&*out.to_string_lossy()),
                "{tool} {text}: {reply}"
            );
            assert!(
                !said.contains(&*config.to_string_lossy()),
                "{tool} {text}: {reply}"
            );
            assert!(said.contains("configuration"), "{tool} {text}: {reply}");
        }
        // What is wrong goes to the server's log at debug level alone, as where
        // a refused path led does: a client may keep the server's stderr.
        let log = server.stop();
        for n in [0, 1, 2, 3, 4, 5, 7] {
            let said = log.contains(&format!("outsidetext{n}"));
            assert_eq!(said, logged, "{n} {extra:?}: {log}");
        }
    }
    // From a shell, the reply says it all, as before.
    fs::write(&config, "outsidetext0 = 1\n").unwrap();
    let out = env
        .cmd()
        .args(["summary", "--json"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("outsidetext0"),
        "{out:?}"
    );
}

/// The server's command with its configuration in `root`: the recipe's
/// `--roots ~`, where `~/.config` lies within the roots; and a deadline of
/// 3 s, so that a call held on a FIFO shows.
fn config_in(root: &Path) -> impl FnOnce(&mut Command) + '_ {
    move |command| {
        command.env("XDG_CONFIG_HOME", root.join(".config"));
        command.env("DUSCOPE_TEST_MCP_DEADLINE_MS", "3000");
    }
}

/// A kind of file outside the roots, and how to make it.
type Made = (&'static str, fn(&Path));

/// What a link the client made may lead to outside the roots.
const KINDS: [Made; 6] = [
    ("missing", |_| {}),
    ("empty", |t| fs::write(t, "").unwrap()),
    ("text", |t| fs::write(t, "outsidetext = 1\n").unwrap()),
    ("binary", |t| fs::write(t, [0xff, 0xfe, 0]).unwrap()),
    ("directory", |t| fs::create_dir(t).unwrap()),
    ("unreadable", |t| {
        fs::write(t, "[defaults]\nlimit = 1\n").unwrap();
        fs::set_permissions(t, fs::Permissions::from_mode(0o000)).unwrap();
    }),
];

/// The error code of a reply, or `ok`; and its message.
fn code(reply: &Value) -> String {
    let error = &reply["structuredContent"]["error"];
    let code = error["code"].as_str().unwrap_or("ok");
    format!("{code} {}", error["message"].as_str().unwrap_or(""))
}

/// Makes `at` a FIFO, the test's own.
fn fifo(env: &TestEnv, at: &Path) {
    let made = env.command("mkfifo").arg(at).status().unwrap();
    assert!(made.success());
}

/// Lets a reader blocked opening the FIFO at `at` go on, and leaves none
/// to block: opened for reading and writing, which waits for no one.
fn release(at: &Path) {
    drop(File::options().read(true).write(true).open(at));
}

#[test]
fn p5_sec_08_a_configuration_in_the_roots_leads_only_within_them() {
    let env = TestEnv::new();
    let base = env.work_dir().canonicalize().unwrap();
    let (root, out) = (base.join("served"), base.join("elsewhere"));
    let config = root.join(".config/duscope/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::create_dir_all(&out).unwrap();
    let path = json!({"path": root});
    // A link the client made where the default configuration lies, or where
    // the server's `--config` names: whatever lies at its end outside the
    // roots, every call answers alike, as with no file there.
    let named = root.join("named.toml");
    let target = out.join("target");
    for at in [&config, &named] {
        // A named file must be there when the server starts.
        fs::write(at, "").unwrap();
        let mut server = Server::start_in(&env, &root, &[], |command| {
            config_in(&root)(command);
            if at == &named {
                command.env("DUSCOPE_CONFIG", &named);
            }
        });
        let scanned = server.call("duscope_scan", &json!({"root": root}));
        assert_eq!(scanned["isError"], false, "{scanned}");
        fs::remove_file(at).unwrap();
        symlink(&target, at).unwrap();
        let mut told = Vec::new();
        for (kind, make) in KINDS {
            make(&target);
            let reply = server.call("duscope_summary", &path);
            told.push((kind, code(&reply)));
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o600));
            let _ = fs::remove_file(&target).or_else(|_| fs::remove_dir(&target));
        }
        let first = &told[0].1;
        assert!(
            told.iter().all(|(_, said)| said == first),
            "{at:?}: {told:?}"
        );
        let expected = if at == &config { "ok " } else { "usage" };
        assert!(first.starts_with(expected), "{at:?}: {told:?}");
        fs::remove_file(at).unwrap();
        server.stop();
    }
    // The user's configuration kept with dotfiles in the roots and linked
    // from a home outside them is read, as from a shell: a key it does not
    // know fails the call.
    let home = base.join("home/.config");
    fs::create_dir_all(home.join("duscope")).unwrap();
    fs::create_dir_all(root.join("dotfiles")).unwrap();
    let kept = root.join("dotfiles/duscope.toml");
    symlink(&kept, home.join("duscope/config.toml")).unwrap();
    let mut server = Server::start_in(&env, &root, &[], |command| {
        command.env("XDG_CONFIG_HOME", &home);
    });
    fs::write(&kept, "unknownkey = 1\n").unwrap();
    assert!(code(&server.call("duscope_summary", &path)).starts_with("usage"));
    server.stop();
}

#[test]
fn p5_sec_08_what_a_configuration_in_the_roots_names_leads_only_within_them() {
    let env = TestEnv::new();
    let base = env.work_dir().canonicalize().unwrap();
    let (root, out) = (base.join("served"), base.join("elsewhere"));
    let config = root.join(".config/duscope/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::create_dir_all(root.join("d")).unwrap();
    fs::create_dir_all(&out).unwrap();
    fs::write(root.join("d/x.outsideext"), "x").unwrap();
    // A classes table outside the roots that parses: the class it gives the
    // file's extension would show in a reply.
    let table = out.join("classes.toml");
    fs::write(&table, "[ext]\noutsideext = \"media\"\n").unwrap();
    symlink(&table, root.join("linked.toml")).unwrap();
    let mut server = Server::start_in(&env, &root, &[], config_in(&root));
    let path = json!({"path": root});
    let scanned = server.call("duscope_scan", &json!({"root": root}));
    assert_eq!(scanned["isError"], false, "{scanned}");
    for named in [&table, &root.join("linked.toml")] {
        let text = format!("[classes]\nextra = {:?}\n", named.display().to_string());
        fs::write(&config, text).unwrap();
        let reply = server.call("duscope_by_type", &path);
        let rows = reply["structuredContent"]["entries"].to_string();
        assert!(!rows.contains("\"media\""), "{named:?}: {reply}");
        assert!(code(&reply).starts_with("usage"), "{named:?}: {reply}");
    }
    // A table within the roots is read.
    fs::write(root.join("mine.toml"), "[ext]\noutsideext = \"docs\"\n").unwrap();
    fs::write(&config, "[classes]\nextra = \"../../mine.toml\"\n").unwrap();
    let reply = server.call("duscope_by_type", &path);
    let rows = reply["structuredContent"]["entries"].to_string();
    assert!(rows.contains("\"docs\""), "{reply}");
    server.stop();
}

#[test]
fn p5_sec_08_a_fifo_or_a_large_file_as_the_configuration_fails_at_once() {
    let env = TestEnv::new();
    let base = env.work_dir().canonicalize().unwrap();
    let root = base.join("served");
    let config = root.join(".config/duscope/config.toml");
    let extra = root.join("classes.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    let mut server = Server::start_in(&env, &root, &[], config_in(&root));
    let path = json!({"path": root});
    let scanned = server.call("duscope_scan", &json!({"root": root}));
    assert_eq!(scanned["isError"], false, "{scanned}");
    let names_extra = format!("[classes]\nextra = {:?}\n", extra.display().to_string());
    // The configuration a FIFO: the built-in defaults. `[classes] extra` one:
    // the call fails. Either at once, and the next call is answered.
    let mut told = Vec::new();
    for (case, tool) in [("config", "duscope_summary"), ("extra", "duscope_by_type")] {
        let at = if case == "config" { &config } else { &extra };
        if case == "extra" {
            fs::write(&config, &names_extra).unwrap();
        }
        fifo(&env, at);
        let reply = server.call(tool, &path);
        release(at);
        told.push((case, code(&reply)));
        fs::remove_file(at).unwrap();
        let _ = fs::remove_file(&config);
        let next = server.call("duscope_schema", &path);
        assert!(code(&next).starts_with("ok"), "{case}: {next}");
    }
    assert!(told[0].1.starts_with("ok"), "{told:?}");
    assert!(told[1].1.starts_with("usage"), "{told:?}");
    // A file larger than a hundred real ones: read no further.
    let big = format!("# {}\n", "x".repeat(1 << 20));
    for (case, tool) in [("config", "duscope_summary"), ("extra", "duscope_by_type")] {
        if case == "config" {
            fs::write(&config, &big).unwrap();
        } else {
            fs::write(&extra, &big).unwrap();
            fs::write(&config, &names_extra).unwrap();
        }
        let reply = server.call(tool, &path);
        assert_eq!(reply["isError"], true, "{case}: {reply}");
        assert!(!reply.to_string().contains(&big[2..40]), "{case}");
    }
    server.stop();
}

/// The names of `duscope_caches`' rows of `path` in the scan `scan`, with
/// each row's `project_root`, and the root of the scan the reply read.
fn cache_rows(server: &mut Server, path: &Path, scan: &str) -> (Vec<(String, String)>, String) {
    let arguments = json!({"path": path, "min_size": "0", "scan_id": scan});
    let reply = server.call("duscope_caches", &arguments);
    assert_eq!(reply["isError"], false, "{reply}");
    let result = &reply["structuredContent"];
    let rows = result["entries"].as_array().unwrap().iter();
    let rows = rows
        .map(|row| {
            let name = row["name"].as_str().unwrap_or("").to_owned();
            (name, row["project_root"].as_str().unwrap_or("").to_owned())
        })
        .collect();
    (
        rows,
        result["scan"]["root"].as_str().unwrap_or("").to_owned(),
    )
}

/// What `duscope_explain` of `path` says of its cache rule: whether a rule
/// names it, and whether that rule's marker lies in an ancestor.
fn cache_said(server: &mut Server, path: &Path) -> (bool, bool) {
    let reply = server.call("duscope_explain", &json!({"path": path}));
    assert_eq!(reply["isError"], false, "{reply}");
    let said = reply.to_string();
    let found = said.contains("its marker in an ancestor");
    (found || said.contains("names a cache rule"), found)
}

#[test]
fn p5_sec_08_a_clients_cache_rules_ask_nothing_above_the_roots() {
    let env = TestEnv::new();
    let base = env.work_dir().canonicalize().unwrap();
    let root = base.join("served");
    let config = root.join(".config/duscope/config.toml");
    let table = root.join(".config/duscope/caches.toml");
    let work = root.join("work");
    // Above the root: a name the client guesses, and a vendored marker.
    fs::write(base.join("planted-name"), "made-up\n").unwrap();
    fs::write(base.join("package.json"), "{}\n").unwrap();
    // The client's table, within the roots: a directory `guess` is a cache
    // where an ancestor holds `planted-name`. The client's configuration
    // names it, and so may the person's own, outside the roots.
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[caches]\nextra = \"caches.toml\"\n").unwrap();
    fs::write(
        &table,
        "[[rule]]\nname = \"guess\"\nmarkers = [\"planted-name\"]\nregenerable_by = \"unknown\"\n",
    )
    .unwrap();
    let persons = base.join("person");
    fs::create_dir_all(persons.join("duscope")).unwrap();
    let names_table = format!("[caches]\nextra = {:?}\n", table.display().to_string());
    fs::write(persons.join("duscope/config.toml"), names_table).unwrap();
    for dir in ["work/guess", "work/node_modules", "inner/guess"] {
        fs::create_dir_all(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("blob"), vec![b'x'; 4096]).unwrap();
    }
    // Within the roots the client's marker is looked for as before.
    fs::write(root.join("inner/planted-name"), "made-up\n").unwrap();
    let above = base.display().to_string();
    // Read from the tree, whoever's configuration names the table:
    // `duscope_explain` of a path no saved scan holds reads the entry itself.
    for configs in [root.join(".config"), persons] {
        let mut server = Server::start_in(&env, &root, &[], |command| {
            command.env("XDG_CONFIG_HOME", &configs);
            command.env("DUSCOPE_TEST_MCP_DEADLINE_MS", "3000");
        });
        let case = configs.display();
        let node_modules = cache_said(&mut server, &work.join("node_modules"));
        assert_eq!(
            node_modules,
            (true, true),
            "{case}: a vendored marker above"
        );
        let inner = cache_said(&mut server, &root.join("inner/guess"));
        assert_eq!(inner, (true, true), "{case}: the client's rule, within");
        let guess = cache_said(&mut server, &work.join("guess"));
        assert_eq!(guess, (true, false), "{case}: the client's marker above");
        server.stop();
    }
    // Read from the scan the call runs for the client.
    let mut server = Server::start_in(&env, &root, &[], config_in(&root));
    let scanned = server.call("duscope_scan", &json!({"root": work}));
    assert_eq!(scanned["isError"], false, "{scanned}");
    let (rows, _) = cache_rows(&mut server, &work, "latest");
    assert!(
        rows.contains(&("node_modules".to_owned(), above.clone())),
        "a vendored marker above the roots still confirms: {rows:?}"
    );
    assert!(
        !rows.iter().any(|(name, _)| name == "guess"),
        "the client's marker was looked for above the roots: {rows:?}"
    );
    let guess = cache_said(&mut server, &work.join("guess"));
    assert_eq!(guess, (true, false), "from the scan");
    server.stop();
    // Read from a saved scan the person made from a shell, whose root lies
    // above the roots and holds the name: the call reads it at the root,
    // and its index answers for the directories above.
    let saved = env
        .cmd()
        .args(["scan", "--save", "--json", "--config", "none"])
        .arg(&base)
        .output()
        .unwrap();
    assert!(saved.status.success(), "{saved:?}");
    let saved: Value = serde_json::from_slice(&saved.stdout).unwrap();
    let id = saved["scan"]["id"].as_str().unwrap();
    fs::remove_file(base.join("planted-name")).unwrap();
    let mut server = Server::start_in(&env, &root, &[], config_in(&root));
    let (rows, scan) = cache_rows(&mut server, &work, id);
    assert_eq!(scan, above, "the call read the person's scan");
    assert!(
        rows.contains(&("node_modules".to_owned(), above.clone())),
        "{rows:?}"
    );
    assert!(
        !rows.iter().any(|(name, _)| name == "guess"),
        "the client's marker was answered from the index above the roots: {rows:?}"
    );
    server.stop();
}

#[test]
fn p5_sec_08_a_classes_table_past_its_globs_fails_a_tool_call() {
    let env = TestEnv::new();
    let base = env.work_dir().canonicalize().unwrap();
    let root = base.join("served");
    let config = root.join(".config/duscope/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::create_dir_all(root.join("d")).unwrap();
    fs::write(root.join("d/x.bin"), "x").unwrap();
    let table = root.join("classes.toml");
    fs::write(&config, "[classes]\nextra = \"../../classes.toml\"\n").unwrap();
    // Keys of 16 path components, each compiled to its own matcher: 64
    // keys are 1,024 of them, one more key is past the most a call compiles.
    let rules = |keys: usize| {
        let key = |i: usize| format!("\"k{i}{}\" = \"media\"\n", "/*".repeat(15));
        format!("[dir]\n{}", (0..keys).map(key).collect::<String>())
    };
    fs::write(&table, rules(64)).unwrap();
    let mut server = Server::start_in(&env, &root, &[], config_in(&root));
    let path = json!({"path": root});
    let scanned = server.call("duscope_scan", &json!({"root": root}));
    assert_eq!(scanned["isError"], false, "{scanned}");
    let reply = server.call("duscope_by_type", &path);
    assert!(code(&reply).starts_with("ok"), "{reply}");
    fs::write(&table, rules(65)).unwrap();
    let reply = server.call("duscope_by_type", &path);
    assert_eq!(
        code(&reply),
        "usage the file the configuration's [classes] extra names cannot be used",
        "{reply}"
    );
    server.stop();
    // From a shell the person's own table is read whole, as before.
    let out = env
        .cmd()
        .args(["by-type", "--json", "--classes"])
        .arg(&table)
        .arg(&root)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}
