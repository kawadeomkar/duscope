//! P5-SEC-07: a tool call's verb reads the path the server bound, the saved
//! scans the roots show, and the tree through descriptors, whatever happens
//! to the tree after the path was bound.
//!
//! Each test runs a tool as the server runs it: the tool binds its
//! arguments (`Tool::invocation`, which `Prepared::run` calls), then a
//! directory on the bound path, `R/flip`, is swapped for a symbolic link to
//! a tree outside the roots that a newer saved scan holds, then the verb
//! runs bound to the roots (`CallSignals::bound`, which `Prepared::run`
//! passes). Nothing in a reply may name or measure the outside tree: its
//! directory is `private-outside`, its files are `secret*.leak`, and each is
//! 777,777 bytes, a size nothing inside has.

use std::ffi::OsString;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};

use duscope_core::handle::{Handle, Key};
use duscope_core::query::clock;
use duscope_mcp::roots::Roots;
use duscope_mcp::tools::{Context, Invocation, Runner, Tool, shipped};
use duscope_mcp::worker::CallSignals;
use duscope_testkit::TestEnv;
use serde_json::{Map, Value, json};

use super::VerbRunner;

/// What only the outside tree holds, in a name or a size.
const OUTSIDE: [&str; 4] = ["private-outside", "secret", ".leak", "777777"];

/// The runner the server builds, with the test's index directory and no
/// configuration file.
fn runner(env: &TestEnv) -> VerbRunner {
    VerbRunner {
        index_dir: env.index_dir(),
        max_chars: None,
        config: Some("none".into()),
    }
}

/// The tree: the root `R`, holding `flip` (`deeper/diary.txt`, 3,000 bytes,
/// `notes.txt`, 1,000, and a `node_modules` beside a `package.json`) and
/// `kept.txt`; and outside it, `private-outside/sub`, holding the same
/// names and more, each file 777,777 bytes.
struct Tree {
    /// The directory both lie in.
    base: PathBuf,
    /// The root the server is given.
    root: PathBuf,
    /// `R/flip`, the directory swapped for a link.
    flip: PathBuf,
    /// `private-outside`, outside the roots.
    outside: PathBuf,
    /// `private-outside/sub`, where the link leads.
    target: PathBuf,
}

impl Tree {
    fn new(env: &TestEnv) -> Tree {
        let base = env.work_dir().canonicalize().unwrap().join("tree");
        let root = base.join("R");
        let flip = root.join("flip");
        let outside = base.join("private-outside");
        let target = outside.join("sub");
        let big = vec![7u8; 777_777];
        for dir in [&flip, &target] {
            std::fs::create_dir_all(dir.join("deeper")).unwrap();
            std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        }
        std::fs::write(flip.join("deeper/diary.txt"), vec![1u8; 3000]).unwrap();
        std::fs::write(flip.join("notes.txt"), vec![2u8; 1000]).unwrap();
        std::fs::write(flip.join("package.json"), b"{}").unwrap();
        std::fs::write(flip.join("node_modules/pkg/index.js"), vec![3u8; 2000]).unwrap();
        std::fs::write(root.join("kept.txt"), vec![4u8; 500]).unwrap();
        std::fs::write(target.join("deeper/diary.txt"), &big).unwrap();
        std::fs::write(target.join("deeper/secret-diary.leak"), &big).unwrap();
        std::fs::write(target.join("secret.leak"), &big).unwrap();
        std::fs::write(target.join("package.json"), &big).unwrap();
        std::fs::write(target.join("node_modules/pkg/secret.leak"), &big).unwrap();
        Tree {
            base,
            root,
            flip,
            outside,
            target,
        }
    }

    /// The roots the server is started with: `R` alone.
    fn roots(&self) -> Roots {
        Roots::new([&self.root]).unwrap()
    }

    /// Swaps `R/flip` for a symbolic link to the outside directory; its
    /// directory is kept beside it as `flip.d`.
    fn swap(&self) {
        std::fs::rename(&self.flip, self.root.join("flip.d")).unwrap();
        symlink(&self.target, &self.flip).unwrap();
    }

    /// Puts `R/flip` back as the directory it was.
    fn unswap(&self) {
        std::fs::remove_file(&self.flip).unwrap();
        std::fs::rename(self.root.join("flip.d"), &self.flip).unwrap();
    }
}

/// Saves a scan of `path` started at `at`, as from a shell; its id.
fn save(env: &TestEnv, path: &Path, at: &str) -> String {
    let argv: Vec<OsString> = vec![
        "duscope".into(),
        "scan".into(),
        "--save".into(),
        "--test-now".into(),
        at.into(),
        "--json".into(),
        "--index-dir".into(),
        env.index_dir().into(),
        "--config".into(),
        "none".into(),
        path.into(),
    ];
    let (code, written) = crate::run_captured(argv);
    let envelope: Value = serde_json::from_slice(&written).unwrap();
    assert_eq!(code, 0, "{envelope}");
    envelope["scan"]["id"].as_str().unwrap().to_owned()
}

/// The saved scans: an older and a newer one of the root, and the newest,
/// of the outside directory, which the roots hide.
struct Saved {
    older: String,
    newer: String,
    hidden: String,
}

fn saved(env: &TestEnv, tree: &Tree) -> Saved {
    Saved {
        older: save(env, &tree.root, "2026-01-01T00:00:00Z"),
        newer: save(env, &tree.root, "2026-01-02T00:00:00Z"),
        hidden: save(env, &tree.outside, "2026-01-03T00:00:00Z"),
    }
}

/// The shipped tool `name`.
fn tool(name: &str) -> Box<dyn Tool> {
    shipped()
        .into_iter()
        .find(|tool| tool.name() == name)
        .unwrap()
}

/// The command line the tool `name` makes of `arguments`, bound under
/// `roots`, as the server checks them.
fn bind(env: &TestEnv, roots: &Roots, name: &str, arguments: &Value) -> Invocation {
    let index_dir = env.index_dir();
    let context = Context {
        roots,
        index_dir: &index_dir,
    };
    let arguments: Map<String, Value> = arguments.as_object().unwrap().clone();
    tool(name)
        .invocation(&arguments, &context)
        .unwrap_or_else(|refusal| panic!("{name}: {refusal:?}"))
}

/// What the verb of `invocation` writes, run as the server runs it for a
/// call bound to `roots`.
fn run_bound(env: &TestEnv, roots: &Roots, invocation: &Invocation) -> (bool, Value) {
    let outcome = runner(env).run_call(invocation, &CallSignals::default().bound(roots));
    (outcome.ok, serde_json::from_str(&outcome.json).unwrap())
}

/// Fails when `reply` names or measures anything outside the roots.
fn assert_inside(tool: &str, reply: &Value) {
    let text = reply.to_string();
    for mark in OUTSIDE {
        assert!(!text.contains(mark), "{tool} leaked {mark}: {reply:#}");
    }
}

/// The reply of the tool `name` called with `arguments`, its path bound
/// before `R/flip` became a link and its verb run after.
fn swapped_call(env: &TestEnv, tree: &Tree, name: &str, arguments: &Value) -> (bool, Value) {
    let roots = tree.roots();
    let invocation = bind(env, &roots, name, arguments);
    tree.swap();
    let reply = run_bound(env, &roots, &invocation);
    tree.unswap();
    reply
}

/// A saved-scan tool answers after the swap from the newest scan the roots
/// show, at the bound path: the scan's root is `R`, the query's path is
/// `R/flip`.
fn assert_from_visible(name: &str, tree: &Tree, saved: &Saved, ok: bool, reply: &Value) {
    assert_inside(name, reply);
    assert!(ok, "{name}: {reply:#}");
    assert_eq!(
        reply["scan"]["id"],
        saved.newer.as_str(),
        "{name}: {reply:#}"
    );
    assert_eq!(
        reply["scan"]["root"],
        tree.root.to_str().unwrap(),
        "{name}: {reply:#}"
    );
}

/// The arguments naming `R/flip`, as `key`.
fn named(key: &str, tree: &Tree) -> Value {
    let mut arguments = Map::new();
    arguments.insert(key.to_owned(), Value::from(tree.flip.to_str().unwrap()));
    Value::Object(arguments)
}

fn path_of(tree: &Tree) -> Value {
    named("path", tree)
}

#[test]
fn p5_sec_07_top_reads_the_bound_path_not_what_a_link_put_there_leads_to() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let saved = saved(&env, &tree);
    let arguments = json!({"path": tree.flip.to_str().unwrap(), "files": true});
    let (ok, reply) = swapped_call(&env, &tree, "duscope_top", &arguments);
    assert_from_visible("top", &tree, &saved, ok, &reply);
    assert_eq!(reply["query"]["path"], tree.flip.to_str().unwrap());
    let names: Vec<&str> = reply["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["name"].as_str())
        .collect();
    assert!(names.contains(&"diary.txt"), "{names:?}");
    // The same command line run as from a shell resolves the path again
    // and reaches the outside tree, which the scan the tool named does not
    // hold: what the swap is made to show.
    let invocation = bind(&env, &tree.roots(), "duscope_top", &arguments);
    tree.swap();
    let shell = runner(&env).run(&invocation);
    tree.unswap();
    assert!(shell.json.contains("private-outside"), "{}", shell.json);
    assert!(!shell.json.contains(&saved.hidden), "{}", shell.json);
}

#[test]
fn p5_sec_07_by_type_reads_the_bound_path_not_what_a_link_put_there_leads_to() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let saved = saved(&env, &tree);
    let (ok, reply) = swapped_call(&env, &tree, "duscope_by_type", &path_of(&tree));
    assert_from_visible("by_type", &tree, &saved, ok, &reply);
}

#[test]
fn p5_sec_07_stale_reads_the_bound_path_not_what_a_link_put_there_leads_to() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let saved = saved(&env, &tree);
    let (ok, reply) = swapped_call(&env, &tree, "duscope_stale", &path_of(&tree));
    assert_from_visible("stale", &tree, &saved, ok, &reply);
}

#[test]
fn p5_sec_07_caches_reads_the_bound_path_not_what_a_link_put_there_leads_to() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let saved = saved(&env, &tree);
    let (ok, reply) = swapped_call(&env, &tree, "duscope_caches", &path_of(&tree));
    assert_from_visible("caches", &tree, &saved, ok, &reply);
}

#[test]
fn p5_sec_07_summary_reads_the_bound_path_not_what_a_link_put_there_leads_to() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let saved = saved(&env, &tree);
    let (ok, reply) = swapped_call(&env, &tree, "duscope_summary", &path_of(&tree));
    assert_from_visible("summary", &tree, &saved, ok, &reply);
    // R/flip as the scan saw it: its 4 files, 6,002 bytes, and its 4
    // directories' own sizes (4 KiB each on ext4); no outside file.
    assert_eq!(reply["result"]["file_count"], 4, "{reply:#}");
    assert!(
        reply["result"]["apparent_bytes"].as_u64().unwrap() < 777_777,
        "{reply:#}"
    );
}

#[test]
fn p5_sec_07_diff_reads_the_bound_path_not_what_a_link_put_there_leads_to() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let saved = saved(&env, &tree);
    let arguments = json!({
        "path": tree.flip.to_str().unwrap(),
        "old": saved.older,
        "new": "latest",
    });
    let (ok, reply) = swapped_call(&env, &tree, "duscope_diff", &arguments);
    assert_inside("diff", &reply);
    assert!(ok, "{reply:#}");
    assert_eq!(reply["diff"]["old_scan"], saved.older.as_str(), "{reply:#}");
    assert_eq!(reply["diff"]["new_scan"], saved.newer.as_str(), "{reply:#}");
}

#[test]
fn p5_sec_07_schema_reads_the_bound_path_not_what_a_link_put_there_leads_to() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let saved = saved(&env, &tree);
    let (ok, reply) = swapped_call(&env, &tree, "duscope_schema", &path_of(&tree));
    assert_inside("schema", &reply);
    assert!(ok, "{reply:#}");
    assert_eq!(reply["scan"]["id"], saved.newer.as_str(), "{reply:#}");
}

#[test]
fn p5_sec_07_query_reads_the_bound_path_not_what_a_link_put_there_leads_to() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let saved = saved(&env, &tree);
    let arguments = json!({
        "path": tree.flip.to_str().unwrap(),
        "sql": "SELECT CAST(name AS TEXT) AS name, apparent FROM files",
    });
    let (ok, reply) = swapped_call(&env, &tree, "duscope_query", &arguments);
    assert_inside("query", &reply);
    assert!(ok, "{reply:#}");
    assert_eq!(reply["scan"]["id"], saved.newer.as_str(), "{reply:#}");
    // The rows are the root's scan's, each file of R: diary.txt among them.
    assert!(reply.to_string().contains("diary.txt"), "{reply:#}");
}

#[test]
fn p5_sec_07_explain_fails_closed_when_a_directory_on_the_bound_path_is_a_link() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let _saved = saved(&env, &tree);
    let file = tree.flip.join("deeper/diary.txt");
    let arguments = json!({"path": file.to_str().unwrap()});
    let (ok, reply) = swapped_call(&env, &tree, "duscope_explain", &arguments);
    assert_inside("explain", &reply);
    assert!(!ok, "{reply:#}");
    assert_eq!(reply["error"]["code"], "path_changed", "{reply:#}");
    // With no saved scan, from a fresh stat: the same.
    std::fs::remove_dir_all(env.index_dir().join("scans")).unwrap();
    let (ok, reply) = swapped_call(&env, &tree, "duscope_explain", &arguments);
    assert_inside("explain", &reply);
    assert!(!ok, "{reply:#}");
    assert_eq!(reply["error"]["code"], "path_changed", "{reply:#}");
}

#[test]
fn p5_sec_07_explain_of_a_link_itself_describes_the_link() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    // No saved scan: the facts come from the tree, read now.
    let roots = tree.roots();
    let invocation = bind(&env, &roots, "duscope_explain", &path_of(&tree));
    tree.swap();
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    let link = std::fs::symlink_metadata(&tree.flip).unwrap();
    tree.unswap();
    // R/flip is the link now: explain speaks of the link, not of what it
    // leads to.
    assert_inside("explain", &reply);
    assert!(ok, "{reply:#}");
    assert_eq!(reply["result"]["kind"], "symlink", "{reply:#}");
    assert_eq!(reply["result"]["apparent_bytes"], link.len(), "{reply:#}");
}

#[test]
fn p5_sec_07_scan_saves_nothing_when_the_bound_root_is_a_link() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let count = || {
        std::fs::read_dir(env.index_dir().join("scans"))
            .map_or(0, |entries| entries.filter_map(Result::ok).count())
    };
    let (ok, reply) = swapped_call(&env, &tree, "duscope_scan", &named("root", &tree));
    assert_inside("scan", &reply);
    assert!(!ok, "{reply:#}");
    assert_eq!(reply["error"]["code"], "path_changed", "{reply:#}");
    assert_eq!(count(), 0);
    // A directory on the way swapped: the same.
    let deeper = tree.flip.join("deeper");
    let arguments = json!({"root": deeper.to_str().unwrap()});
    let (ok, reply) = swapped_call(&env, &tree, "duscope_scan", &arguments);
    assert_inside("scan", &reply);
    assert!(!ok, "{reply:#}");
    assert_eq!(reply["error"]["code"], "path_changed", "{reply:#}");
    assert_eq!(count(), 0);
    // Unchanged, the scan is of the bound directory and saved at its path.
    let roots = tree.roots();
    let invocation = bind(&env, &roots, "duscope_scan", &named("root", &tree));
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    assert!(ok, "{reply:#}");
    assert_eq!(reply["scan"]["root"], tree.flip.to_str().unwrap());
    assert_eq!(reply["scan"]["file_count"], 4, "{reply:#}");
    assert_eq!(count(), 1);
}

#[test]
fn p5_sec_07_the_scan_chosen_is_the_newest_the_roots_show() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let saved = saved(&env, &tree);
    let roots = tree.roots();
    // `latest` and no scan_id choose alike: the newer scan of the root.
    for arguments in [
        json!({"path": tree.flip.to_str().unwrap()}),
        json!({"path": tree.flip.to_str().unwrap(), "scan_id": "latest"}),
    ] {
        let invocation = bind(&env, &roots, "duscope_top", &arguments);
        let (ok, reply) = run_bound(&env, &roots, &invocation);
        assert!(ok, "{reply:#}");
        assert_eq!(reply["scan"]["id"], saved.newer.as_str(), "{arguments}");
    }
    // A verb bound to the roots never takes a scan they hide, even for a
    // path outside them that the hidden scan alone holds (which the server
    // never binds): the answer is that no saved scan holds it.
    let outside = Invocation {
        verb: "top",
        args: vec!["--no-scan".into(), tree.target.clone().into()],
    };
    let (ok, reply) = run_bound(&env, &roots, &outside);
    assert!(!ok, "{reply:#}");
    assert_eq!(reply["error"]["code"], "scan_not_found", "{reply:#}");
    assert_inside("top", &reply["scan"]);
    // Named by id, the same.
    let named = Invocation {
        verb: "top",
        args: vec![
            "--no-scan".into(),
            "--scan".into(),
            saved.hidden.clone().into(),
            tree.target.clone().into(),
        ],
    };
    let (ok, reply) = run_bound(&env, &roots, &named);
    assert!(!ok, "{reply:#}");
    assert_eq!(reply["error"]["code"], "scan_not_found", "{reply:#}");
    // As from a shell, the hidden scan answers.
    let (_, shell) = (true, runner(&env).run(&outside));
    assert!(shell.json.contains(&saved.hidden), "{}", shell.json);
}

#[test]
fn p5_sec_07_a_visible_scan_is_chosen_over_a_newer_hidden_one() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    // A scan of the directory above the root holds the outside directory
    // too; a newer scan of the outside directory, which the roots hide,
    // also holds it. A verb bound to the roots, at a path both hold, takes
    // the visible one.
    let above = save(&env, &tree.base, "2026-01-01T00:00:00Z");
    let hidden = save(&env, &tree.outside, "2026-01-02T00:00:00Z");
    let roots = tree.roots();
    let invocation = Invocation {
        verb: "summary",
        args: vec!["--no-scan".into(), tree.target.clone().into()],
    };
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    assert!(ok, "{reply:#}");
    assert_eq!(reply["scan"]["id"], above.as_str(), "{reply:#}");
    let shell: Value = serde_json::from_str(&runner(&env).run(&invocation).json).unwrap();
    assert_eq!(shell["scan"]["id"], hidden.as_str(), "{shell:#}");
}

#[test]
fn p5_sec_07_a_scan_above_the_root_is_read_at_the_bound_path_only() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    // The scan above the root, named by id, saw R/flip as a directory.
    let above = save(&env, &tree.base, "2026-01-01T00:00:00Z");
    let arguments = json!({
        "path": tree.flip.to_str().unwrap(),
        "scan_id": above,
        "files": true,
    });
    let (ok, reply) = swapped_call(&env, &tree, "duscope_top", &arguments);
    assert!(ok, "{reply:#}");
    assert_eq!(reply["scan"]["id"], above.as_str());
    assert_eq!(reply["query"]["path"], tree.flip.to_str().unwrap());
    // Its rows are R/flip's, as the scan saw it; not the outside tree's,
    // which the same scan holds elsewhere.
    for row in reply["entries"].as_array().unwrap() {
        let path = row["path"].as_str().unwrap();
        assert!(path.starts_with(tree.flip.to_str().unwrap()), "{row:#}");
        assert_inside("top", row);
    }
}

#[test]
fn p5_sec_07_no_handle_names_or_identifies_an_object_outside() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let file = tree.flip.join("deeper/diary.txt");
    let arguments = json!({"path": file.to_str().unwrap()});
    let key = || Key::open(&env.index_dir()).unwrap();
    // A handle is for the object inside: its path and its (dev, ino), from
    // a fresh stat (no saved scan) and from a saved scan.
    for with_scan in [false, true] {
        if with_scan {
            save(&env, &tree.root, "2026-01-01T00:00:00Z");
        }
        let roots = tree.roots();
        let invocation = bind(&env, &roots, "duscope_explain", &arguments);
        let (ok, reply) = run_bound(&env, &roots, &invocation);
        assert!(ok, "{reply:#}");
        let token = reply["result"]["handle"].as_str().unwrap();
        let payload = Handle::verify(&key(), token, clock::now()).unwrap();
        let inside = std::fs::symlink_metadata(&file).unwrap();
        assert_eq!(payload.path, file.as_os_str().as_encoded_bytes());
        assert_eq!((payload.dev, payload.ino), (inside.dev(), inside.ino()));
        // After the swap, none is issued: the reply is an error.
        let (ok, reply) = swapped_call(&env, &tree, "duscope_explain", &arguments);
        assert!(!ok, "{reply:#}");
        assert!(reply["result"]["handle"].is_null(), "{reply:#}");
        assert_inside("explain", &reply);
        // And the handle issued before it cannot reach the outside file:
        // delete refuses a handle whose path now leads out of the roots.
        let index_dir = env.index_dir();
        let context = Context {
            roots: &roots,
            index_dir: &index_dir,
        };
        let delete = json!({"items": [{"path": file, "handle": token, "expect_bytes": 4096}]});
        tree.swap();
        let refused = tool("duscope_delete")
            .invocation(delete.as_object().unwrap(), &context)
            .unwrap_err();
        tree.unswap();
        assert_eq!(refused.code, "refused_path", "{refused:?}");
    }
}

#[test]
fn p5_sec_07_a_verb_run_from_a_shell_resolves_as_it_always_has() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    // Through a link, from a shell, the path is resolved and read where it
    // leads: the link's target, from the scan that holds it.
    let hidden = save(&env, &tree.outside, "2026-01-01T00:00:00Z");
    let link = tree.root.join("to-outside");
    symlink(&tree.target, &link).unwrap();
    let invocation = Invocation {
        verb: "summary",
        args: vec!["--no-scan".into(), link.into()],
    };
    let shell: Value = serde_json::from_str(&runner(&env).run(&invocation).json).unwrap();
    assert_eq!(shell["scan"]["id"], hidden.as_str(), "{shell:#}");
    assert_eq!(shell["query"]["path"], tree.target.to_str().unwrap());
    // And outside any call, nothing reads through descriptors.
    assert!(!duscope_core::live::is_checked());
    assert!(super::bound_roots().is_none());
}

/// Runs `change` on the tree after the bound verb's first read of it: after
/// `explain` reads the bound path, after `scan` holds its root
/// ([`super::super::source::between_reads`]).
fn between_reads(change: impl FnOnce() + 'static) {
    super::super::source::BETWEEN_READS.with(|hook| *hook.borrow_mut() = Some(Box::new(change)));
}

/// Swaps the directory `dir` for a symbolic link to `target`, keeping it
/// beside it as `<dir>.d`.
fn swap_for_link(dir: &Path, target: &Path) {
    let mut kept = dir.as_os_str().to_owned();
    kept.push(".d");
    std::fs::rename(dir, &kept).unwrap();
    symlink(target, dir).unwrap();
}

/// The saved scans in the index directory.
fn saved_count(env: &TestEnv) -> usize {
    std::fs::read_dir(env.index_dir().join("scans"))
        .map_or(0, |entries| entries.filter_map(Result::ok).count())
}

#[test]
fn p5_sec_07_a_scan_reads_the_root_it_holds_when_its_path_changes_after() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let roots = tree.roots();
    let deeper = tree.flip.join("deeper");
    let arguments = json!({"root": deeper.to_str().unwrap()});
    // A directory on the way swapped for a link once the root is held,
    // before the walk: the walk reads the directory it holds.
    let invocation = bind(&env, &roots, "duscope_scan", &arguments);
    let (flip, target) = (tree.flip.clone(), tree.target.clone());
    between_reads(move || swap_for_link(&flip, &target));
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    tree.unswap();
    assert_inside("scan", &reply);
    assert!(ok, "{reply:#}");
    assert_eq!(reply["scan"]["root"], deeper.to_str().unwrap(), "{reply:#}");
    assert_eq!(reply["scan"]["file_count"], 1, "{reply:#}");
    assert_eq!(
        reply["scan"]["total_apparent_bytes"],
        3000 + dir_bytes(&deeper),
        "{reply:#}"
    );
    assert_eq!(saved_count(&env), 1);
    // What was saved is the directory held, read back at the bound path.
    let invocation = bind(
        &env,
        &roots,
        "duscope_top",
        &json!({"path": deeper.to_str().unwrap()}),
    );
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    assert_inside("top", &reply);
    assert!(ok, "{reply:#}");
}

/// The apparent size of the directory `dir` itself.
fn dir_bytes(dir: &Path) -> u64 {
    std::fs::symlink_metadata(dir).unwrap().len()
}

#[test]
fn p5_sec_07_a_scans_volume_is_the_held_roots_when_its_path_changes_after() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let roots = tree.roots();
    let arguments = named("root", &tree);
    let volumes = |reply: &Value| -> Vec<(Value, Value)> {
        reply["scan"]["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| (v["mount_point"].clone(), v["fs_type"].clone()))
            .collect()
    };
    let invocation = bind(&env, &roots, "duscope_scan", &arguments);
    let (ok, reference) = run_bound(&env, &roots, &invocation);
    assert!(ok, "{reference:#}");
    assert!(!volumes(&reference).is_empty(), "{reference:#}");
    // The root itself swapped for a link to /dev once it is held: the
    // volume is still the held directory's, not /dev's.
    let invocation = bind(&env, &roots, "duscope_scan", &arguments);
    let flip = tree.flip.clone();
    between_reads(move || swap_for_link(&flip, Path::new("/dev")));
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    std::fs::remove_file(&tree.flip).unwrap();
    std::fs::rename(tree.root.join("flip.d"), &tree.flip).unwrap();
    assert!(ok, "{reply:#}");
    assert_eq!(volumes(&reply), volumes(&reference), "{reply:#}");
    assert_eq!(
        reply["scan"]["fs_type"], reference["scan"]["fs_type"],
        "{reply:#}"
    );
}

#[test]
fn p5_sec_07_a_path_below_a_directory_gone_since_the_scan_answers_from_the_scan() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let saved = saved(&env, &tree);
    let roots = tree.roots();
    std::fs::remove_dir_all(tree.flip.join("deeper")).unwrap();
    let diary = tree.flip.join("deeper/diary.txt");
    // explain answers from the saved scan, with no handle.
    let invocation = bind(
        &env,
        &roots,
        "duscope_explain",
        &json!({"path": diary.to_str().unwrap()}),
    );
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    assert!(ok, "{reply:#}");
    assert_eq!(reply["scan"]["id"], saved.newer.as_str(), "{reply:#}");
    assert_eq!(reply["result"]["apparent_bytes"], 3000, "{reply:#}");
    assert!(reply["result"]["handle"].is_null(), "{reply:#}");
    // schema: nothing there, as before.
    let below = tree.flip.join("deeper/below");
    let index_dir = env.index_dir();
    let context = Context {
        roots: &roots,
        index_dir: &index_dir,
    };
    let refusal = tool("duscope_schema")
        .invocation(
            json!({"path": below.to_str().unwrap()})
                .as_object()
                .unwrap(),
            &context,
        )
        .unwrap_err();
    assert_eq!(refusal.code, "scan_not_found", "{refusal:?}");
    // A file in a directory's place is still changed.
    std::fs::write(tree.flip.join("deeper"), b"a file").unwrap();
    let invocation = bind(
        &env,
        &roots,
        "duscope_explain",
        &json!({"path": diary.to_str().unwrap()}),
    );
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    assert!(!ok, "{reply:#}");
    assert_eq!(reply["error"]["code"], "path_changed", "{reply:#}");
}

#[test]
fn p5_sec_07_explain_fails_when_the_entry_changes_between_its_two_reads() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let roots = tree.roots();
    let notes = tree.flip.join("notes.txt");
    let invocation = bind(
        &env,
        &roots,
        "duscope_explain",
        &json!({"path": notes.to_str().unwrap()}),
    );
    // Unchanged, the second read agrees and the handle is issued.
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    assert!(ok, "{reply:#}");
    assert!(reply["result"]["handle"].is_string(), "{reply:#}");
    // Another file put in its place after the first read: path_changed.
    let (at, old) = (notes.clone(), tree.flip.join("notes.old"));
    between_reads(move || {
        std::fs::rename(&at, &old).unwrap();
        std::fs::write(&at, vec![2u8; 1000]).unwrap();
    });
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    assert!(!ok, "{reply:#}");
    assert_eq!(reply["error"]["code"], "path_changed", "{reply:#}");
}

/// A git index of version 2 listing `paths`, its checksum zeros.
fn git_index(paths: &[&str]) -> Vec<u8> {
    let mut bytes = b"DIRC".to_vec();
    bytes.extend(2u32.to_be_bytes());
    bytes.extend(u32::try_from(paths.len()).unwrap().to_be_bytes());
    for path in paths {
        let start = bytes.len();
        bytes.extend(vec![0u8; 60]);
        bytes.extend(u16::try_from(path.len()).unwrap().to_be_bytes());
        bytes.extend(path.as_bytes());
        let len = bytes.len() - start;
        bytes.resize(start + ((len + 8) & !7), 0);
    }
    bytes.extend(vec![0u8; 20]);
    bytes
}

#[test]
fn p5_sec_07_explain_reads_no_git_fact_through_a_link_under_the_root() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let roots = tree.roots();
    // R/.git a repository whose index is a link to an outside index that
    // lists a file under R/flip.
    let git = tree.root.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    let index = tree.outside.join("index");
    std::fs::write(&index, git_index(&["flip/notes.txt"])).unwrap();
    symlink(&index, git.join("index")).unwrap();
    let arguments = json!({"path": tree.flip.to_str().unwrap()});
    let tracked = |reply: &Value| reply["result"]["git"]["tracked_inside"] == true;
    // From a shell the link is followed, as git follows it.
    let argv: Vec<OsString> = vec![
        "duscope".into(),
        "explain".into(),
        "--json".into(),
        "--index-dir".into(),
        env.index_dir().into(),
        "--config".into(),
        "none".into(),
        tree.flip.clone().into(),
    ];
    let (_, written) = crate::run_captured(argv);
    let shell: Value = serde_json::from_slice(&written).unwrap();
    assert!(tracked(&shell), "{shell:#}");
    // Bound to the roots, nothing is read through it.
    let invocation = bind(&env, &roots, "duscope_explain", &arguments);
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    assert!(ok, "{reply:#}");
    assert!(!tracked(&reply), "{reply:#}");
    // R/.git itself a link to an outside repository: the same.
    std::fs::rename(&git, tree.outside.join("dot-git")).unwrap();
    std::fs::remove_file(tree.outside.join("dot-git/index")).unwrap();
    std::fs::rename(&index, tree.outside.join("dot-git/index")).unwrap();
    symlink(tree.outside.join("dot-git"), &git).unwrap();
    let invocation = bind(&env, &roots, "duscope_explain", &arguments);
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    assert!(ok, "{reply:#}");
    assert!(!tracked(&reply), "{reply:#}");
}

#[test]
fn p5_sec_07_a_cancelled_bound_call_reads_nothing_past_its_first_level() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let roots = tree.roots();
    let file = tree.flip.join("deeper/diary.txt");
    let invocation = bind(
        &env,
        &roots,
        "duscope_explain",
        &json!({"path": file.to_str().unwrap()}),
    );
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    assert!(ok, "{reply:#}");
    // Its flag set, as a cancellation or the deadline sets it: the call's
    // descent stops before the first directory below `/`, so the verb's
    // reads of the tree end there.
    let signals = CallSignals::default().bound(&roots);
    signals
        .cancel
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let outcome = runner(&env).run_call(&invocation, &signals);
    let reply: Value = serde_json::from_str(&outcome.json).unwrap();
    assert!(!outcome.ok, "{reply:#}");
    let message = reply["error"]["message"].as_str().unwrap();
    assert!(message.contains("the call was cancelled"), "{reply:#}");
}

#[test]
fn p5_sec_07_a_delete_plan_that_cannot_hold_a_directory_says_why() {
    use std::os::unix::fs::PermissionsExt;

    let env = TestEnv::new();
    let tree = Tree::new(&env);
    // Root reads any directory, whatever its mode.
    if duscope_walk::effective_uid() == 0 {
        return;
    }
    save(&env, &tree.root, "2026-01-01T00:00:00Z");
    let dir = tree.flip.join("deeper");
    let roots = tree.roots();
    let explain = bind(
        &env,
        &roots,
        "duscope_explain",
        &json!({"path": dir.to_str().unwrap()}),
    );
    let (ok, reply) = run_bound(&env, &roots, &explain);
    assert!(ok, "{reply:#}");
    let token = reply["result"]["handle"].as_str().unwrap().to_owned();
    let bytes = reply["result"]["allocated_bytes"].as_u64().unwrap();
    // Searched, not listed: the plan reads the entry and cannot hold it.
    let mode = |mode| {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o111);
    let delete = bind(
        &env,
        &roots,
        "duscope_delete",
        &json!({"items": [{"path": dir, "handle": token, "expect_bytes": bytes}], "dry_run": true}),
    );
    let (ok, reply) = run_bound(&env, &roots, &delete);
    mode(0o755);
    assert!(!ok, "{reply:#}");
    assert_eq!(reply["error"]["code"], "permission_denied", "{reply:#}");
    assert!(
        !reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("replaced"),
        "{reply:#}"
    );
}

#[test]
fn p5_sec_07_explain_answers_for_a_submodule_as_from_a_shell() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let roots = tree.roots();
    // R/app, a superproject, and R/app/sub, a submodule as `git submodule
    // add` leaves it: its `.git` a file naming `../.git/modules/sub`.
    let app = tree.root.join("app");
    let modules = app.join(".git/modules/sub");
    std::fs::create_dir_all(modules.join("info")).unwrap();
    std::fs::write(app.join(".git/HEAD"), b"ref: refs/heads/main\n").unwrap();
    std::fs::write(app.join(".git/index"), git_index(&["sub"])).unwrap();
    std::fs::write(modules.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    std::fs::write(modules.join("index"), git_index(&["lib.txt"])).unwrap();
    let sub = app.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join(".git"), b"gitdir: ../.git/modules/sub\n").unwrap();
    std::fs::write(sub.join(".gitignore"), b"*.tmp\n").unwrap();
    std::fs::write(sub.join("lib.txt"), b"lib").unwrap();
    std::fs::write(sub.join("scratch.tmp"), b"tmp").unwrap();
    for (name, tracked, ignored) in [("lib.txt", true, false), ("scratch.tmp", false, true)] {
        let path = sub.join(name);
        let argv: Vec<OsString> = vec![
            "duscope".into(),
            "explain".into(),
            "--json".into(),
            "--index-dir".into(),
            env.index_dir().into(),
            "--config".into(),
            "none".into(),
            path.clone().into(),
        ];
        let (_, written) = crate::run_captured(argv);
        let shell: Value = serde_json::from_slice(&written).unwrap();
        let invocation = bind(
            &env,
            &roots,
            "duscope_explain",
            &json!({"path": path.to_str().unwrap()}),
        );
        let (ok, reply) = run_bound(&env, &roots, &invocation);
        assert!(ok, "{reply:#}");
        let git = &reply["result"]["git"];
        assert_eq!(git["repo_root"], sub.to_str().unwrap(), "{name}: {reply:#}");
        assert_eq!(git["tracked_inside"], tracked, "{name}: {reply:#}");
        assert_eq!(git["ignored"], ignored, "{name}: {reply:#}");
        assert_eq!(git, &shell["result"]["git"], "{name}: {shell:#}");
        assert_eq!(
            reply["result"]["confidence"], shell["result"]["confidence"],
            "{name}: {reply:#}"
        );
    }
}

#[test]
fn p5_sec_07_explain_reads_an_excludes_file_named_with_dot_dot_as_from_a_shell() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let roots = tree.roots();
    // R/app, whose configuration names its excludes file through `..`.
    let app = tree.root.join("app");
    std::fs::create_dir_all(app.join(".git/info")).unwrap();
    std::fs::create_dir_all(app.join("sub")).unwrap();
    std::fs::write(app.join(".git/HEAD"), b"ref: refs/heads/main\n").unwrap();
    std::fs::write(app.join(".git/index"), git_index(&["a.txt"])).unwrap();
    std::fs::write(
        app.join(".git/config"),
        format!(
            "[core]\n\texcludesfile = {}\n",
            app.join("sub/../ign").display()
        ),
    )
    .unwrap();
    std::fs::write(app.join("ign"), b"*.log\n").unwrap();
    std::fs::write(app.join("a.txt"), b"a").unwrap();
    std::fs::write(app.join("b.log"), b"b").unwrap();
    let path = app.join("b.log");
    let argv: Vec<OsString> = vec![
        "duscope".into(),
        "explain".into(),
        "--json".into(),
        "--index-dir".into(),
        env.index_dir().into(),
        "--config".into(),
        "none".into(),
        path.clone().into(),
    ];
    let (_, written) = crate::run_captured(argv);
    let shell: Value = serde_json::from_slice(&written).unwrap();
    let invocation = bind(
        &env,
        &roots,
        "duscope_explain",
        &json!({"path": path.to_str().unwrap()}),
    );
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    assert!(ok, "{reply:#}");
    let git = &reply["result"]["git"];
    assert_eq!(git["repo_root"], app.to_str().unwrap(), "{reply:#}");
    assert_eq!(git["ignored"], true, "{reply:#}");
    assert_eq!(git, &shell["result"]["git"], "{shell:#}");
    assert_eq!(
        reply["result"]["confidence"], shell["result"]["confidence"],
        "{reply:#}"
    );
}

#[test]
fn p5_mcp_06_explain_of_a_link_out_of_the_roots_describes_the_link_alone() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let roots = tree.roots();
    let arguments = path_of(&tree);
    let key = || Key::open(&env.index_dir()).unwrap();
    // R/flip is a link to the outside tree when the call comes: the call
    // binds the link itself, and its verb reads the link, never what it
    // leads to; nothing in the reply names or measures the outside.
    tree.swap();
    let link = std::fs::symlink_metadata(&tree.flip).unwrap();
    // From a fresh stat, then from a scan saved with the link in it.
    for with_scan in [false, true] {
        let scan = with_scan.then(|| save(&env, &tree.root, "2026-01-05T00:00:00Z"));
        let invocation = bind(&env, &roots, "duscope_explain", &arguments);
        assert_eq!(invocation.args.last(), Some(&OsString::from(&tree.flip)));
        let (ok, reply) = run_bound(&env, &roots, &invocation);
        assert_inside("explain", &reply);
        assert!(ok, "{reply:#}");
        assert_eq!(reply["query"]["path"], tree.flip.to_str().unwrap());
        assert_eq!(reply["result"]["kind"], "symlink", "{reply:#}");
        assert_eq!(reply["result"]["apparent_bytes"], link.len(), "{reply:#}");
        assert!(reply["result"]["git"].is_null(), "{reply:#}");
        assert_eq!(reply["scan"]["id"].as_str(), scan.as_deref(), "{reply:#}");
        // Its handle names the link, by the link's own device and inode.
        let token = reply["result"]["handle"].as_str().unwrap();
        let payload = Handle::verify(&key(), token, clock::now()).unwrap();
        assert_eq!(payload.path, tree.flip.as_os_str().as_encoded_bytes());
        assert_eq!((payload.dev, payload.ino), (link.dev(), link.ino()));
    }
    // A link out to where nothing is: the same answer.
    std::fs::remove_file(&tree.flip).unwrap();
    symlink(tree.outside.join("gone"), &tree.flip).unwrap();
    let invocation = bind(&env, &roots, "duscope_explain", &arguments);
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    assert_inside("explain", &reply);
    assert!(ok, "{reply:#}");
    assert_eq!(reply["result"]["kind"], "symlink", "{reply:#}");
    tree.unswap();
}

#[test]
fn p5_mcp_06_a_call_without_a_path_under_nested_roots_reads_the_outer_root() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let id = save(&env, &tree.root, "2026-01-01T00:00:00Z");
    // R/flip lies under R: given beside it, R alone is served.
    let roots = Roots::new([&tree.flip, &tree.root]).unwrap();
    assert_eq!(roots.paths(), std::slice::from_ref(&tree.root));
    for name in ["duscope_summary", "duscope_top", "duscope_explain"] {
        let invocation = bind(&env, &roots, name, &json!({}));
        let (ok, reply) = run_bound(&env, &roots, &invocation);
        assert!(ok, "{name}: {reply:#}");
        assert_inside(name, &reply);
        assert_eq!(
            reply["query"]["path"],
            tree.root.to_str().unwrap(),
            "{name}: {reply:#}"
        );
        assert_eq!(reply["scan"]["id"], id.as_str(), "{name}: {reply:#}");
    }
}

/// `secs` after the epoch, as the envelope writes a time.
fn iso(secs: i64) -> String {
    duscope_core::query::timegrammar::iso8601(secs * 1_000_000_000)
}

/// Sets `path`'s access and modification times to 2001-09-09, a time
/// nothing the test makes has.
fn age(path: &Path) {
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    std::fs::File::open(path)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_accessed(old)
                .set_modified(old),
        )
        .unwrap();
}

#[test]
fn p5_mcp_06_an_explained_links_sizes_times_and_handle_are_its_own() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let roots = tree.roots();
    let key = || Key::open(&env.index_dir()).unwrap();
    // `R/probe` leads out of the roots in turn to a file of 8 MiB, to a
    // directory and to nothing; the file and the directory are dated 2001.
    let big = tree.outside.join("big-secret.leak");
    std::fs::write(&big, vec![9u8; 8 << 20]).unwrap();
    age(&big);
    age(&tree.target);
    let gone = tree.outside.join("gone-secret");
    let probe = tree.root.join("probe");
    let arguments = json!({"path": probe.to_str().unwrap()});
    let mut checked = 0;
    for with_scan in [false, true] {
        for target in [&big, &tree.target, &gone] {
            let _ = std::fs::remove_file(&probe);
            symlink(target, &probe).unwrap();
            let scans = env.index_dir().join("scans");
            if scans.exists() {
                std::fs::remove_dir_all(&scans).unwrap();
            }
            let scan = with_scan.then(|| save(&env, &tree.root, "2026-01-05T00:00:00Z"));
            let invocation = bind(&env, &roots, "duscope_explain", &arguments);
            let (ok, reply) = run_bound(&env, &roots, &invocation);
            let link = std::fs::symlink_metadata(&probe).unwrap();
            let shown = format!("{} scan={with_scan}: {reply:#}", target.display());
            assert_inside("explain", &reply);
            assert!(ok, "{shown}");
            assert_eq!(reply["scan"]["id"].as_str(), scan.as_deref(), "{shown}");
            // Every figure the answer gives is the link's own lstat's: its
            // sizes, its times, and in its handle its device, inode and
            // allocated bytes.
            let result = &reply["result"];
            let allocated = link.blocks() * 512;
            assert_eq!(result["kind"], "symlink", "{shown}");
            assert_eq!(result["apparent_bytes"], link.len(), "{shown}");
            assert_eq!(result["allocated_bytes"], allocated, "{shown}");
            assert_eq!(result["freeable_now_bytes"], allocated, "{shown}");
            assert_eq!(result["mtime"], iso(link.mtime()), "{shown}");
            assert_eq!(result["ctime"], iso(link.ctime()), "{shown}");
            if !result["atime"].is_null() {
                assert_eq!(result["atime"], iso(link.atime()), "{shown}");
            }
            if !result["btime"].is_null() {
                let created = link
                    .created()
                    .unwrap()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs();
                let created = i64::try_from(created).unwrap();
                assert_eq!(result["btime"], iso(created), "{shown}");
            }
            let token = result["handle"].as_str().unwrap();
            let payload = Handle::verify(&key(), token, clock::now()).unwrap();
            assert_eq!(payload.path, probe.as_os_str().as_encoded_bytes());
            assert_eq!((payload.dev, payload.ino), (link.dev(), link.ino()));
            assert_eq!(payload.allocated, allocated, "{shown}");
            // None of them is where the link leads.
            if let Ok(led) = std::fs::metadata(target) {
                assert_ne!(result["mtime"], iso(led.mtime()), "{shown}");
                assert_ne!((payload.dev, payload.ino), (led.dev(), led.ino()));
                if led.is_file() {
                    assert_ne!(result["allocated_bytes"], led.blocks() * 512, "{shown}");
                    assert_ne!(result["apparent_bytes"], led.len(), "{shown}");
                }
            }
            checked += 1;
        }
    }
    assert_eq!(checked, 6);
}

/// A bound `duscope_scan` of the file `R/flip/notes.txt`, changed by
/// `change` once the call holds it: the call's error, nothing saved.
fn scan_of_a_changed_file(
    env: &TestEnv,
    tree: &Tree,
    change: impl FnOnce(&Path) + 'static,
) -> Value {
    let roots = tree.roots();
    let notes = tree.flip.join("notes.txt");
    let arguments = json!({"root": notes.to_str().unwrap()});
    let invocation = bind(env, &roots, "duscope_scan", &arguments);
    between_reads(move || change(&notes));
    let (ok, reply) = run_bound(env, &roots, &invocation);
    assert_inside("scan", &reply);
    assert!(!ok, "{reply:#}");
    assert_eq!(saved_count(env), 0, "{reply:#}");
    reply["error"].clone()
}

#[test]
fn p5_cli_12b_a_file_root_removed_once_it_is_held_is_said_to_be_gone() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let notes = tree.flip.join("notes.txt");
    // Unchanged, the file is scanned.
    let roots = tree.roots();
    let arguments = json!({"root": notes.to_str().unwrap()});
    let invocation = bind(&env, &roots, "duscope_scan", &arguments);
    let (ok, reply) = run_bound(&env, &roots, &invocation);
    assert!(ok, "{reply:#}");
    assert_eq!(reply["scan"]["total_apparent_bytes"], 1000, "{reply:#}");
    std::fs::remove_dir_all(env.index_dir().join("scans")).unwrap();
    // Removed, or renamed, once it is held: nothing stands in its place.
    for rename in [true, false] {
        let error = scan_of_a_changed_file(&env, &tree, move |notes| {
            if rename {
                std::fs::rename(notes, notes.with_extension("old")).unwrap();
            } else {
                std::fs::remove_file(notes).unwrap();
            }
        });
        assert_eq!(error["code"], "path_changed", "{error:#}");
        assert_eq!(
            error["message"],
            format!(
                "{} is no longer the file it was: it is gone; nothing was scanned",
                notes.display()
            )
        );
        assert_eq!(error["hint"], "Name the path again as it is now");
        // The file may be put back: the same call may pass.
        assert_eq!(error["retryable"], true, "{error:#}");
        if rename {
            std::fs::rename(notes.with_extension("old"), &notes).unwrap();
        }
    }
}

#[test]
fn p5_cli_12b_a_directory_in_a_file_roots_place_is_named() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let notes = tree.flip.join("notes.txt");
    let error = scan_of_a_changed_file(&env, &tree, |notes| {
        std::fs::remove_file(notes).unwrap();
        std::fs::create_dir(notes).unwrap();
    });
    assert_eq!(error["code"], "path_changed", "{error:#}");
    assert_eq!(
        error["message"],
        format!(
            "{} is no longer the file it was: a directory stands in its place; nothing was \
             scanned",
            notes.display()
        )
    );
    assert_eq!(error["hint"], "Name the path again as it is now");
    assert_eq!(error["retryable"], true, "{error:#}");
    // A symbolic link there is still said to be one, and every call finds
    // it: the path itself must change.
    std::fs::remove_dir(&notes).unwrap();
    std::fs::write(&notes, b"notes").unwrap();
    let secret = tree.target.join("secret.leak");
    let error = scan_of_a_changed_file(&env, &tree, move |notes| {
        std::fs::remove_file(notes).unwrap();
        symlink(&secret, notes).unwrap();
    });
    assert_eq!(error["code"], "path_changed", "{error:#}");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("a symbolic link stands in its place"),
        "{message}"
    );
    assert_eq!(error["retryable"], false, "{error:#}");
}
