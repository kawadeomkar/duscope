//! P5-SEC-08: a tool's refusal of a path, or of a handle's item, outside the
//! roots, through the `duscope mcp` binary over its stdin and stdout. The
//! reply names the path as the client sent it (or as the handle names it)
//! and nothing the file system told the server about the outside: not what
//! the path resolves to, not its stored spelling, not where a link leads.
//! And it is the same reply whatever exists there, so neither its code nor
//! its text tells the client whether an outside path exists.
//!
//! The binary is the one the build put beside this test: `cargo build -p
//! duscope` first, or run the workspace's tests, as for the conformance
//! suite.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use duscope_core::query::cursor::{After, Cursor};
use duscope_testkit::TestEnv;
use serde_json::{Value, json};

#[path = "refusals/configuration.rs"]
mod configuration;
#[path = "refusals/git_facts.rs"]
mod git_facts;
#[path = "refusals/globs.rs"]
mod globs;

/// The hint of every refusal of a path outside the roots.
const HINT: &str = "Name a path under one of the roots, or start duscope mcp with its directory \
                    in --roots, spelled as the path spells it";

/// Every tool that binds a path, the argument it binds, and the other
/// arguments it needs.
fn path_tools() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        ("duscope_summary", "path", json!({})),
        ("duscope_top", "path", json!({"files": true})),
        ("duscope_by_type", "path", json!({})),
        ("duscope_stale", "path", json!({})),
        ("duscope_caches", "path", json!({})),
        ("duscope_explain", "path", json!({})),
        ("duscope_schema", "path", json!({})),
        ("duscope_query", "path", json!({"sql": "SELECT 1"})),
        (
            "duscope_diff",
            "path",
            json!({"old": "latest", "new": "latest"}),
        ),
        ("duscope_scan", "root", json!({})),
    ]
}

/// `duscope mcp ARGS` under `env`, its stderr in a file, after the
/// handshake.
struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr: PathBuf,
    next: u64,
}

impl Server {
    fn start(env: &TestEnv, root: &Path, extra: &[&str]) -> Server {
        Server::start_in(env, root, extra, |_| {})
    }

    /// [`Server::start`], its command set up by `setup` too: its working
    /// directory, `PWD`.
    fn start_in(
        env: &TestEnv,
        root: &Path,
        extra: &[&str],
        setup: impl FnOnce(&mut Command),
    ) -> Server {
        let stderr = env.root().join(format!("server-{}.log", extra.join("")));
        let mut args = vec![OsString::from("mcp"), "--roots".into(), root.into()];
        args.extend(extra.iter().map(OsString::from));
        let mut command = env.cmd();
        setup(&mut command);
        let mut child = command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(File::create(&stderr).unwrap())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut server = Server {
            child,
            stdin,
            stdout,
            stderr,
            next: 1,
        };
        server.send(
            &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "refusals", "version": "1"}}}),
        );
        server.recv();
        server.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        server
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.stdin, "{message}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn recv(&mut self) -> Value {
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    /// `tool` called with `arguments`: the whole result.
    fn call(&mut self, tool: &str, arguments: &Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": tool, "arguments": arguments}}));
        let mut reply = self.recv();
        assert_eq!(reply["id"], id, "{reply}");
        reply["result"].take()
    }

    /// Closes stdin and waits for the server: what it wrote to stderr.
    fn stop(self) -> String {
        let Server {
            mut child,
            stdin,
            stderr,
            ..
        } = self;
        drop(stdin);
        assert!(child.wait().unwrap().success());
        fs::read_to_string(stderr).unwrap()
    }
}

/// The whole result of a call refused because `sent` lies outside the
/// roots: `sent` as given, and nothing else of it.
fn outside(sent: &str) -> Value {
    let message = format!("{sent} is outside the roots");
    json!({
        "content": [{"type": "text", "text": format!("{message}. {HINT}")}],
        "structuredContent": {
            "ok": false,
            "schema_version": "0.2",
            "tool": {"name": "duscope", "version": env!("CARGO_PKG_VERSION")},
            "error": {
                "code": "refused_path",
                "message": message,
                "hint": HINT,
                "retryable": false,
                "fixable_by": "agent",
            },
        },
        "isError": true,
    })
}

/// `arguments` with `name` set to `sent`.
fn with(arguments: &Value, name: &str, sent: &str) -> Value {
    let mut arguments = arguments.clone();
    arguments[name] = json!(sent);
    arguments
}

/// The tree: `base/served/inside/file` under the root `served`, with
/// `served/outside_link -> base/elsewhere`; `base/elsewhere/secret`, and
/// `base/elsewhere/away`, a link to `base/rootish`, outside it.
fn tree(env: &TestEnv) -> (PathBuf, PathBuf) {
    let base = env.work_dir().canonicalize().unwrap();
    let root = base.join("served");
    fs::create_dir_all(root.join("inside")).unwrap();
    fs::write(root.join("inside/file"), b"in").unwrap();
    fs::create_dir_all(base.join("elsewhere")).unwrap();
    fs::write(base.join("elsewhere/secret"), vec![7u8; 7_777]).unwrap();
    fs::create_dir_all(base.join("rootish")).unwrap();
    symlink(base.join("elsewhere"), root.join("outside_link")).unwrap();
    symlink(base.join("rootish"), base.join("elsewhere/away")).unwrap();
    (base, root)
}

/// Whether names in `dir` are compared without case: macOS's default
/// volume.
fn folds_case(dir: &Path) -> bool {
    fs::write(dir.join("Folds"), b"").unwrap();
    let folds = dir.join("FOLDS").exists();
    fs::remove_file(dir.join("Folds")).unwrap();
    folds
}

/// Calls every tool that binds a path with `sent` and asserts each whole
/// reply is [`outside`] of it.
fn assert_refused_as_sent(server: &mut Server, sent: &Path) {
    let sent = sent.to_str().unwrap();
    for (tool, name, arguments) in path_tools() {
        let reply = server.call(tool, &with(&arguments, name, sent));
        assert_eq!(reply, outside(sent), "{tool}");
    }
}

#[test]
fn p5_sec_08_a_tool_refuses_an_outside_path_as_sent_whatever_is_there() {
    let env = TestEnv::new();
    let (base, root) = tree(&env);
    let mut server = Server::start(&env, &root, &[]);
    // What exists outside and what does not, named directly, below a link
    // inside the root that leads out, and through a link outside.
    let mut sent = vec![
        base.join("elsewhere/secret"),
        base.join("elsewhere/gone"),
        base.join("nowhere/at/all"),
        root.join("outside_link/secret"),
        root.join("outside_link/gone"),
        base.join("elsewhere/away"),
        base.join("elsewhere/away/x"),
    ];
    // In another case than the one stored: no stored spelling comes back.
    if folds_case(&base) {
        sent.extend([
            base.join("ELSEWHERE/SECRET"),
            base.join("ELSEWHERE/GONE"),
            root.join("OUTSIDE_LINK/SECRET"),
        ]);
    }
    for path in &sent {
        assert_refused_as_sent(&mut server, path);
    }
    // A link inside the root that leads out: one reply, whether or not what
    // it leads to exists. duscope_explain alone takes the link itself, as
    // the command line does: it describes the link from its own lstat and
    // names nothing where the link leads: its answer is the same whatever
    // the link leads to, apart from what the link's own lstat gives (its
    // size, the length of the target's text; its times and inode, in its
    // handle).
    let probe = root.join("probe");
    let mut explained = Vec::new();
    for target in [
        base.join("elsewhere/secret"),
        base.join("elsewhere/gone"),
        base.join("elsewhere"),
        PathBuf::from("../elsewhere/gone"),
    ] {
        let _ = fs::remove_file(&probe);
        symlink(&target, &probe).unwrap();
        let sent = probe.to_str().unwrap();
        for (tool, name, arguments) in path_tools() {
            let reply = server.call(tool, &with(&arguments, name, sent));
            if tool != "duscope_explain" {
                assert_eq!(reply, outside(sent), "{tool}");
                continue;
            }
            assert_eq!(reply["isError"], false, "{reply}");
            let result = &reply["structuredContent"]["result"];
            assert_eq!(result["kind"], "symlink", "{reply}");
            let link = fs::symlink_metadata(&probe).unwrap();
            assert_eq!(result["apparent_bytes"], link.len(), "{reply}");
            let text = reply.to_string();
            for mark in ["elsewhere", "secret", "gone"] {
                assert!(!text.contains(mark), "{mark}: {reply}");
            }
            let mut answer = reply["structuredContent"].clone();
            for own in [
                "apparent_bytes",
                "allocated_bytes",
                "freeable_now_bytes",
                "handle",
                "atime",
                "btime",
                "ctime",
                "mtime",
            ] {
                answer["result"].as_object_mut().unwrap().remove(own);
            }
            explained.push(answer);
        }
        assert_refused_as_sent(&mut server, &probe.join("x"));
    }
    assert!(
        explained.windows(2).all(|pair| pair[0] == pair[1]),
        "{explained:#?}"
    );
    server.stop();
}

#[test]
fn p5_sec_08_a_handles_item_outside_the_roots_is_refused_as_named_whatever_is_there() {
    let env = TestEnv::new();
    let (base, root) = tree(&env);
    let victim = root.join("sub/victim.bin");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(&victim, vec![8u8; 2_000]).unwrap();
    let scanned = env
        .cmd()
        .args(["scan", "--save", "--json"])
        .arg(&base)
        .output()
        .unwrap();
    assert!(scanned.status.success(), "{scanned:?}");
    let out = env
        .cmd()
        .args(["explain", "--json"])
        .arg(&victim)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let explained: Value = serde_json::from_slice(&out.stdout).unwrap();
    let handle = explained["result"]["handle"].as_str().unwrap().to_owned();
    let frees = explained["result"]["freeable_now_bytes"].as_u64().unwrap();
    let arguments = json!({"items": [{
        "path": explained["query"]["path"],
        "handle": handle,
        "expect_bytes": frees,
    }]});
    // After the handle was issued, the item's folder moved out of the
    // roots, and a link took its place: to where it went, then to where
    // nothing is.
    let moved = base.join("elsewhere/sub");
    fs::rename(root.join("sub"), &moved).unwrap();
    let mut server = Server::start(&env, &root, &["--allow-delete"]);
    for target in [moved.clone(), base.join("elsewhere/nothing")] {
        let _ = fs::remove_file(root.join("sub"));
        symlink(&target, root.join("sub")).unwrap();
        let reply = server.call("duscope_delete", &arguments);
        assert_eq!(
            reply,
            outside(victim.to_str().unwrap()),
            "{}",
            target.display()
        );
    }
    server.stop();
    assert!(moved.join("victim.bin").exists());
}

#[test]
fn p5_sec_08_what_a_refused_path_resolves_to_goes_to_the_debug_log_alone() {
    let env = TestEnv::new();
    let (base, root) = tree(&env);
    let sent = root.join("outside_link/secret");
    let resolved = base.join("elsewhere/secret");
    let resolved = resolved.to_str().unwrap();
    for (extra, logged) in [
        (&[][..], false),
        (&["--log-level", "info"][..], false),
        (&["--log-level", "debug"][..], true),
    ] {
        let mut server = Server::start(&env, &root, extra);
        let reply = server.call("duscope_summary", &json!({"path": sent}));
        assert_eq!(reply, outside(sent.to_str().unwrap()));
        assert!(!reply.to_string().contains(resolved), "{reply}");
        let log = server.stop();
        assert_eq!(log.contains(resolved), logged, "{extra:?}: {log}");
        assert_eq!(
            log.contains(&format!("it leads to {resolved}, outside the roots")),
            logged,
            "{extra:?}: {log}"
        );
    }
}

/// The whole result of a call refused because its cursor pages no saved
/// scan under the roots, whatever the cursor names instead.
fn forged() -> Value {
    let message = "the cursor pages no saved scan under the roots";
    let hint = "Call the tool again without cursor for the first page";
    json!({
        "content": [{"type": "text", "text": format!("{message}. {hint}")}],
        "structuredContent": {
            "ok": false,
            "schema_version": "0.2",
            "tool": {"name": "duscope", "version": env!("CARGO_PKG_VERSION")},
            "error": {
                "code": "invalid_cursor",
                "message": message,
                "hint": hint,
                "retryable": false,
                "fixable_by": "agent",
            },
        },
        "isError": true,
    })
}

/// A page cursor whose scan is `scan`, encoded as the verbs encode one.
fn cursor(scan: &str) -> String {
    Cursor {
        scan: scan.to_owned(),
        after: After {
            value: 0,
            id: 0,
            seen: 0,
        },
        filters: "0".repeat(16),
    }
    .encode()
}

/// `duscope scan --save DIR` under `env`: the saved scan's id and index
/// file.
fn saved(env: &TestEnv, dir: &Path) -> (String, String) {
    let out = env
        .cmd()
        .args(["scan", "--save", "--json"])
        .arg(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let out = env.cmd().args(["scans", "--json"]).output().unwrap();
    let scans: Value = serde_json::from_slice(&out.stdout).unwrap();
    let scan = scans["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|scan| scan["root"] == json!(dir))
        .unwrap();
    let field = |name: &str| scan[name].as_str().unwrap().to_owned();
    (field("id"), field("index_path"))
}

#[test]
fn p5_sec_08_a_cursor_pages_no_scan_but_one_under_the_roots() {
    let env = TestEnv::new();
    let (base, root) = tree(&env);
    fs::write(root.join("inside/second"), vec![2u8; 9_000]).unwrap();
    let (shown, _) = saved(&env, &root);
    // A scan of a directory outside the root, which the roots hide.
    let (hidden, hidden_file) = saved(&env, &base.join("elsewhere"));
    let mut server = Server::start(&env, &root, &[]);
    // A cursor the server issued pages the scan it read.
    let first = json!({"path": root, "files": true, "limit": 1});
    let page = server.call("duscope_top", &first);
    assert_eq!(
        page["structuredContent"]["scan"]["id"],
        json!(shown),
        "{page}"
    );
    let next = page["structuredContent"]["next_cursor"].clone();
    assert!(next.is_string(), "{page}");
    let page = server.call(
        "duscope_top",
        &with(&first, "cursor", next.as_str().unwrap()),
    );
    assert_eq!(page["structuredContent"]["ok"], json!(true), "{page}");
    // A cursor that names anything else, by id, prefix or file, gets one
    // reply, which names none of it.
    let absent = "000000000000";
    assert!(absent != shown && absent != hidden);
    for scan in [
        hidden.as_str(),
        &hidden[..6],
        &hidden_file,
        base.join("elsewhere/secret").to_str().unwrap(),
        base.join("elsewhere/gone").to_str().unwrap(),
        "elsewhere/secret",
        "latest",
        absent,
    ] {
        for tool in ["duscope_top", "duscope_stale", "duscope_caches"] {
            let arguments = json!({"path": root, "cursor": cursor(scan)});
            let reply = server.call(tool, &arguments);
            assert_eq!(reply, forged(), "{tool} {scan}");
        }
    }
    server.stop();
}

#[cfg(target_os = "linux")]
#[test]
fn p5_sec_08_linux_a_tool_refuses_another_process_s_proc_links_as_sent() {
    use std::os::fd::AsRawFd;
    let env = TestEnv::new();
    let (base, root) = tree(&env);
    let mut server = Server::start(&env, &root, &[]);
    // The working directory and an open file of another process of the
    // user's, this test's, each outside the roots.
    let open = File::open(base.join("elsewhere/secret")).unwrap();
    let pid = std::process::id();
    let fd = open.as_raw_fd();
    for sent in [
        PathBuf::from(format!("/proc/{pid}/cwd")),
        PathBuf::from(format!("/proc/{pid}/cwd/x")),
        PathBuf::from(format!("/proc/{pid}/fd/{fd}")),
        PathBuf::from("/proc/self/cwd/x"),
    ] {
        assert_refused_as_sent(&mut server, &sent);
    }
    drop(open);
    server.stop();
}

#[test]
fn p5_sec_08_a_cursor_names_its_scan_by_its_whole_id() {
    let env = TestEnv::new();
    let (base, root) = tree(&env);
    fs::write(root.join("inside/second"), vec![2u8; 9_000]).unwrap();
    let (shown, shown_file) = saved(&env, &root);
    // A scan the roots hide, whose id shares its first eight digits with
    // the shown one's.
    let (_, hidden_file) = saved(&env, &base.join("elsewhere"));
    let twin = format!(
        "{}{}",
        &shown[..8],
        if shown.ends_with("0000") {
            "ffff"
        } else {
            "0000"
        }
    );
    let twin_file = Path::new(&shown_file).with_file_name(format!("{twin}.db"));
    fs::rename(&hidden_file, &twin_file).unwrap();
    let mut server = Server::start(&env, &root, &[]);
    let first = json!({"path": root, "files": true, "limit": 1});
    let page = server.call("duscope_top", &first);
    let next = page["structuredContent"]["next_cursor"].as_str().unwrap();
    let page = server.call("duscope_top", &with(&first, "cursor", next));
    assert_eq!(page["structuredContent"]["ok"], json!(true), "{page}");
    // A prefix of the shown scan's id, one the hidden scan shares and one
    // it does not, and the hidden scan's whole id: one reply.
    for scan in [&shown[..8], &shown[..4], &shown[..11], twin.as_str()] {
        for tool in ["duscope_top", "duscope_stale", "duscope_caches"] {
            let arguments = json!({"path": root, "cursor": cursor(scan)});
            assert_eq!(server.call(tool, &arguments), forged(), "{tool} {scan}");
        }
    }
    server.stop();
}

#[test]
fn p5_sec_08_roots_dot_from_a_linked_directory_reads_paths_spelled_as_pwd() {
    let env = TestEnv::new();
    let base = env.work_dir().canonicalize().unwrap();
    let real = base.join("vol/proj");
    fs::create_dir_all(real.join("inside")).unwrap();
    fs::write(real.join("inside/file"), b"in").unwrap();
    fs::create_dir_all(base.join("home/u")).unwrap();
    let linked = base.join("home/u/proj");
    symlink(&real, &linked).unwrap();
    saved(&env, &real);
    let sent = linked.join("inside");
    // `PWD` naming the working directory through the link, then naming
    // another directory, then not set.
    for (pwd, read) in [
        (Some(linked.clone()), true),
        (Some(base.join("home/u")), false),
        (None, false),
    ] {
        let mut server = Server::start_in(&env, Path::new("."), &[], |command| {
            command.current_dir(&real);
            if let Some(pwd) = &pwd {
                command.env("PWD", pwd);
            }
        });
        let reply = server.call("duscope_summary", &json!({"path": sent}));
        if read {
            assert_eq!(reply["structuredContent"]["ok"], json!(true), "{reply}");
            assert_eq!(
                reply["structuredContent"]["query"]["path"],
                json!(real.join("inside")),
                "{reply}"
            );
        } else {
            assert_eq!(reply, outside(sent.to_str().unwrap()), "{pwd:?}");
        }
        // The root is read as it is, whatever `PWD` says.
        let reply = server.call("duscope_summary", &json!({"path": real.join("inside")}));
        assert_eq!(reply["structuredContent"]["ok"], json!(true), "{reply}");
        server.stop();
    }
}
