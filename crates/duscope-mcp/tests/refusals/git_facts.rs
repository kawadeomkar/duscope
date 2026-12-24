//! P5-SEC-08: `duscope_explain`'s git facts under `--roots`. What a
//! repository's own files name is read only within the roots, so nothing
//! outside them changes an answer, and no reply holds text read from a file.
//! An ignore file holding a pattern with more than 8 `**` fails the lookup,
//! in a call with one text whichever line and cap, and a stopped call tries
//! no more of a file's patterns.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use duscope_testkit::TestEnv;
use serde_json::{Value, json};

use super::{Server, folds_case};

/// Text no reply may hold: longer than one name may be, so that a read of a
/// path built from it fails.
fn mark() -> String {
    "outside-text-".repeat(40)
}

/// A git index of `version` listing `paths`, then a `link` extension naming
/// the shared index `shared`, its checksum zeros.
fn index(version: u32, paths: &[&str], shared: Option<[u8; 20]>) -> Vec<u8> {
    let mut bytes = b"DIRC".to_vec();
    bytes.extend(version.to_be_bytes());
    bytes.extend(u32::try_from(paths.len()).unwrap().to_be_bytes());
    for path in paths {
        let start = bytes.len();
        bytes.extend([0; 60]);
        bytes.extend(u16::try_from(path.len()).unwrap().to_be_bytes());
        bytes.extend(path.as_bytes());
        let len = bytes.len() - start;
        bytes.resize(start + ((len + 8) & !7), 0);
    }
    if let Some(hash) = shared {
        bytes.extend(b"link");
        bytes.extend(20u32.to_be_bytes());
        bytes.extend(hash);
    }
    bytes.extend([0; 20]);
    bytes
}

/// The shared index's hash in the tests that split one.
const SHARED: [u8; 20] = [0xab; 20];

fn shared_name() -> String {
    format!("sharedindex.{}", "ab".repeat(20))
}

fn write(path: &Path, text: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn link(to: &Path, at: &Path) {
    fs::create_dir_all(at.parent().unwrap()).unwrap();
    symlink(to, at).unwrap();
}

fn excludes(file: &Path) -> String {
    format!("[core]\n\texcludesFile = {}\n", file.display())
}

/// `root`, which the server serves, with `root/repo/f` in it; and `out`,
/// beside it and outside the roots.
struct Place {
    root: PathBuf,
    out: PathBuf,
}

impl Place {
    fn new(env: &TestEnv) -> Place {
        let base = env.work_dir().canonicalize().unwrap();
        let place = Place {
            root: base.join("served"),
            out: base.join("elsewhere"),
        };
        place.clear();
        place
    }

    /// Both made anew, and what `fill` puts above the root gone.
    fn clear(&self) {
        for dir in [&self.root, &self.out] {
            if dir.exists() {
                fs::remove_dir_all(dir).unwrap();
            }
            fs::create_dir_all(dir).unwrap();
        }
        let above = self.root.parent().unwrap();
        let _ = fs::remove_file(above.join("index"));
        let _ = fs::remove_dir_all(above.join("info"));
        write(&self.file(), "f");
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn file(&self) -> PathBuf {
        self.repo().join("f")
    }
}

/// What `duscope_explain` says of git at `path`: the facts, and the evidence
/// and confidence the lookup gives.
fn explained(server: &mut Server, path: &Path) -> Value {
    let reply = server.call("duscope_explain", &json!({"path": path}));
    let result = &reply["structuredContent"]["result"];
    assert!(result.is_object(), "{reply}");
    json!([result["git"], result["confidence"], result["evidence"]])
}

/// The same, of `duscope explain` run from a shell.
fn from_a_shell(env: &TestEnv, path: &Path) -> Value {
    let out = env
        .cmd()
        .args(["explain", "--json"])
        .arg(path)
        .output()
        .unwrap();
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    let result = &reply["result"];
    json!([result["git"], result["confidence"], result["evidence"]])
}

/// What lies in `out` when it holds anything: a whole git directory, each
/// of whose files changes what git says of `f`, and an ignore file.
fn fill(place: &Place) {
    let gd = place.out.join("gd");
    write(&gd.join("info/exclude"), "f\n");
    write(&gd.join("index"), index(2, &["f"], None));
    write(&gd.join("split"), index(2, &[], Some(SHARED)));
    write(&gd.join(shared_name()), index(2, &["f"], None));
    write(&gd.join("config"), excludes(&place.root.join("all")));
    write(
        &gd.join("commondir"),
        place.root.join("common").display().to_string(),
    );
    write(&place.out.join("ignore"), "f\n");
    // The directory above the root, which the roots do not hold either.
    let above = place.root.parent().unwrap();
    write(&above.join("index"), index(2, &["repo/f", "f"], None));
    write(&above.join("info/exclude"), "f\n");
    let common = place.root.join("common");
    write(
        &place.out.join("dotgit"),
        format!("gitdir: {}\n", common.display()),
    );
}

/// A way a repository in the roots may name a file outside them.
type Route = (&'static str, fn(&Place));

/// `repo/.git` naming `served/gd`, a git directory in the roots and outside
/// the repository, in which `name` is a link to `out`'s.
fn linked(place: &Place, name: &str, to: &str) {
    write(&place.repo().join(".git"), "gitdir: ../gd\n");
    link(
        &place.out.join("gd").join(to),
        &place.root.join("gd").join(name),
    );
}

const ROUTES: &[Route] = &[
    (".git, a link to a git directory", |p| {
        link(&p.out.join("gd"), &p.repo().join(".git"));
    }),
    (".git, a link to a file", |p| {
        link(&p.out.join("dotgit"), &p.repo().join(".git"));
    }),
    (".gitignore, a link", |p| {
        write(&p.repo().join(".git/info/exclude"), "");
        link(&p.out.join("ignore"), &p.repo().join(".gitignore"));
    }),
    ("gitdir", |p| {
        let text = format!("gitdir: {}\n", p.out.join("gd").display());
        write(&p.repo().join(".git"), text);
    }),
    ("gitdir through ..", |p| {
        write(&p.repo().join(".git"), "gitdir: ../../elsewhere/gd\n");
    }),
    ("gitdir through .. to above the roots", |p| {
        write(&p.repo().join(".git"), "gitdir: ../..\n");
    }),
    ("gitdir through a link", |p| {
        link(&p.out, &p.root.join("away"));
        write(&p.repo().join(".git"), "gitdir: ../away/gd\n");
    }),
    ("commondir", |p| {
        let text = p.out.join("gd").display().to_string();
        write(&p.repo().join(".git/commondir"), text);
    }),
    ("commondir through a link", |p| {
        link(&p.out, &p.root.join("away"));
        write(&p.repo().join(".git/commondir"), "../../away/gd\n");
    }),
    ("excludesFile", |p| {
        let text = excludes(&p.out.join("ignore"));
        write(&p.repo().join(".git/config"), text);
    }),
    ("excludesFile through a link", |p| {
        link(&p.out, &p.root.join("away"));
        let text = excludes(&p.root.join("away/ignore"));
        write(&p.repo().join(".git/config"), text);
    }),
    ("excludesFile, a link", |p| {
        link(&p.out.join("ignore"), &p.root.join("ignore"));
        let text = excludes(&p.root.join("ignore"));
        write(&p.repo().join(".git/config"), text);
    }),
    ("excludesFile, and no room left", |p| {
        let text = excludes(&p.out.join("ignore"));
        write(&p.repo().join(".git/config"), text);
        write(&p.repo().join(".git/info/exclude"), "#".repeat(1 << 20));
    }),
    ("commondir, a link", |p| linked(p, "commondir", "commondir")),
    ("config, a link", |p| linked(p, "config", "config")),
    ("info, a link", |p| linked(p, "info", "info")),
    ("info/exclude, a link", |p| {
        linked(p, "info/exclude", "info/exclude");
    }),
    ("index, a link", |p| linked(p, "index", "index")),
    ("sharedindex, a link", |p| {
        linked(p, &shared_name(), &shared_name());
        write(&p.root.join("gd/index"), index(2, &[], Some(SHARED)));
    }),
];

#[test]
fn p5_sec_08_nothing_outside_the_roots_that_a_repository_names_changes_an_answer() {
    let env = TestEnv::new();
    let place = Place::new(&env);
    let mut server = Server::start(&env, &place.root, &[]);
    let mut told = Vec::new();
    for (route, set) in ROUTES {
        let [there, gone] = [true, false].map(|there| {
            place.clear();
            write(&place.root.join("all"), "f\n");
            write(&place.root.join("common/info/exclude"), "f\n");
            if there {
                fill(&place);
            }
            set(&place);
            explained(&mut server, &place.file())
        });
        if there != gone {
            told.push(format!("{route}:\n  there {there}\n  gone  {gone}"));
        }
    }
    assert!(told.is_empty(), "{}", told.join("\n"));
    server.stop();
}

/// A way a reply may come to hold text read from a file.
const TEXTS: &[Route] = &[
    ("commondir, a link out of the roots", |p| {
        write(&p.out.join("secret"), mark());
        write(&p.repo().join(".git"), "gitdir: ../gd\n");
        link(&p.out.join("secret"), &p.root.join("gd/commondir"));
    }),
    ("commondir, a hard link to a file outside the roots", |p| {
        write(&p.out.join("secret"), mark());
        write(&p.repo().join(".git/info/exclude"), "");
        fs::hard_link(p.out.join("secret"), p.repo().join(".git/commondir")).unwrap();
    }),
    ("gitdir", |p| {
        let text = format!("gitdir: ../{}\n", mark());
        write(&p.repo().join(".git"), text);
    }),
    ("gitdir, to nothing", |p| {
        let text = format!("gitdir: ../{}\n", &mark()[..200]);
        write(&p.repo().join(".git"), text);
    }),
    ("commondir, a hard link to one short line", |p| {
        write(&p.out.join("secret"), &mark()[..200]);
        write(&p.repo().join(".git/info/exclude"), "");
        fs::hard_link(p.out.join("secret"), p.repo().join(".git/commondir")).unwrap();
    }),
    ("gitdir, whose index is none", |p| {
        let name = &mark()[..200];
        write(&p.repo().join(".git"), format!("gitdir: ../{name}\n"));
        write(&p.root.join(name).join("index"), "none");
    }),
    ("excludesFile", |p| {
        let text = excludes(&p.root.join(mark()));
        write(&p.repo().join(".git/config"), text);
    }),
    ("excludesFile, too long to read", |p| {
        let file = p.root.join(&mark()[..200]);
        write(&file, "#".repeat((1 << 20) + 1));
        write(&p.repo().join(".git/config"), excludes(&file));
    }),
    (".git, a hard link to a file that is no text", |p| {
        write(&p.out.join("secret"), b"gitdir: \xff\n");
        fs::hard_link(p.out.join("secret"), p.repo().join(".git")).unwrap();
    }),
    ("a split index", |p| {
        write(&p.repo().join(".git/index"), index(2, &[], Some(SHARED)));
    }),
    ("an index's version", |p| {
        let version = u32::from_be_bytes(*b"MARK");
        write(&p.repo().join(".git/index"), index(version, &[], None));
    }),
];

#[test]
fn p5_sec_08_no_git_fact_holds_text_read_from_a_file() {
    let env = TestEnv::new();
    let place = Place::new(&env);
    let mut server = Server::start(&env, &place.root, &[]);
    let version = u32::from_be_bytes(*b"MARK").to_string();
    let mut told = Vec::new();
    for (route, set) in TEXTS {
        place.clear();
        set(&place);
        let reply = explained(&mut server, &place.file()).to_string();
        for text in ["outside-text-", "from index", &"ab".repeat(20), &version] {
            if reply.contains(text) {
                told.push(format!("{route}: {reply}"));
            }
        }
    }
    assert!(told.is_empty(), "{}", told.join("\n"));
    server.stop();
}

#[test]
fn p5_sec_08_a_failed_lookup_names_a_file_only_where_the_client_could() {
    let env = TestEnv::new();
    let place = Place::new(&env);
    let mut server = Server::start(&env, &place.root, &[]);
    let names = |reply: &Value, file: &Path| {
        assert_eq!(reply[0], Value::Null, "{reply}");
        reply.to_string().contains(file.to_str().unwrap())
    };
    // A `.git` and a `.gitignore` on the path the client sent.
    write(&place.repo().join(".git"), "none");
    let reply = explained(&mut server, &place.file());
    assert!(names(&reply, &place.repo().join(".git")), "{reply}");
    fs::remove_file(place.repo().join(".git")).unwrap();
    fs::create_dir(place.repo().join(".git")).unwrap();
    let ignore = place.repo().join(".gitignore");
    write(&ignore, "#".repeat((1 << 20) + 1));
    let reply = explained(&mut server, &place.file());
    assert!(names(&reply, &ignore), "{reply}");
    // The user's own ignore file, and a `.git` above the roots.
    fs::remove_file(&ignore).unwrap();
    let users = env.xdg_config_home().join("git/ignore");
    write(&users, "#".repeat((1 << 20) + 1));
    let reply = explained(&mut server, &place.file());
    assert!(!names(&reply, &users), "{reply}");
    fs::remove_dir(place.repo().join(".git")).unwrap();
    let above = place.root.with_file_name(".git");
    write(&above, "none");
    let reply = explained(&mut server, &place.file());
    assert!(!names(&reply, &above), "{reply}");
    server.stop();
}

#[test]
fn p5_sec_08_a_git_directory_a_client_names_fails_alike_however_long() {
    let env = TestEnv::new();
    let place = Place::new(&env);
    let mut server = Server::start(&env, &place.root, &[]);
    // A text a client wrote, or hard-linked from a file it cannot read: past
    // the 4,096 bytes a read descends, or a directory that is not there,
    // the lookup fails with the same words.
    let long = "d/".repeat(2100);
    let dot_git = place.repo().join(".git");
    let mut said = Vec::new();
    for named in ["gone", long.as_str()] {
        write(&dot_git, format!("gitdir: {named}\n"));
        said.push(explained(&mut server, &place.file()));
        fs::remove_file(&dot_git).unwrap();
        write(&dot_git.join("commondir"), named);
        said.push(explained(&mut server, &place.file()));
        fs::remove_dir_all(&dot_git).unwrap();
    }
    assert_eq!(said[0], said[2], "gitdir");
    assert_eq!(said[1], said[3], "commondir");
    assert_eq!(said[0][0], Value::Null, "{}", said[0]);
    server.stop();
}

#[test]
fn p5_sec_08_what_lies_outside_the_roots_takes_no_room_from_what_lies_within() {
    let env = TestEnv::new();
    let place = Place::new(&env);
    let mut server = Server::start(&env, &place.root, &[]);
    // The user's own ignore file, and one that fills a lookup's room.
    write(&env.xdg_config_home().join("git/ignore"), "f\n");
    write(&place.repo().join(".git/info/exclude"), "#".repeat(1 << 20));
    let reply = explained(&mut server, &place.file());
    assert_eq!(reply[0]["ignored"], true, "{reply}");
    // The `.gitignore` of a repository above the roots, and one within.
    place.clear();
    let above = place.root.parent().unwrap();
    fs::create_dir(above.join(".git")).unwrap();
    write(&above.join(".gitignore"), "g\n");
    write(&place.root.join(".gitignore"), "#".repeat(1 << 20));
    let reply = explained(&mut server, &place.file());
    assert_eq!(reply[0]["ignored"], true, "{reply}");
    server.stop();
}

#[test]
fn p5_sec_08_git_facts_within_the_roots_are_those_of_a_shell() {
    let env = TestEnv::new();
    let place = Place::new(&env);
    let main = place.root.join("main");
    let (sub, tree) = (main.join("sub"), place.root.join("tree"));
    let sub_git = main.join(".git/modules/sub");
    let tree_git = main.join(".git/worktrees/tree");
    // A submodule; a linked worktree, whose git directory is named through a
    // link within the roots; and an ignore file the configuration names.
    write(&sub.join(".git"), "gitdir: ../.git/modules/sub\n");
    write(&sub_git.join("index"), index(2, &["tracked"], None));
    write(&sub_git.join("info/exclude"), "ignored\n");
    write(&sub_git.join("config"), excludes(&place.root.join("more")));
    link(&main, &place.root.join("alias"));
    let named = place.root.join("alias/.git/worktrees/tree");
    write(&tree.join(".git"), format!("gitdir: {}\n", named.display()));
    write(&tree_git.join("commondir"), "../..\n");
    write(&tree_git.join("index"), index(2, &[], Some(SHARED)));
    write(&tree_git.join(shared_name()), index(2, &["tracked"], None));
    write(&main.join(".git/info/exclude"), "ignored\n");
    write(
        &main.join(".git/config"),
        excludes(&place.root.join("more")),
    );
    write(&place.root.join("more"), "by-name\n");
    let mut server = Server::start(&env, &place.root, &[]);
    for dir in [&sub, &tree] {
        for name in ["tracked", "ignored", "by-name", "other"] {
            let path = dir.join(name);
            write(&path, "x");
            let reply = explained(&mut server, &path);
            assert_eq!(reply, from_a_shell(&env, &path), "{path:?}");
            let ignored = name == "ignored" || name == "by-name";
            assert_eq!(reply[0]["ignored"], ignored, "{path:?}: {reply}");
            assert_eq!(reply[0]["tracked_inside"], name == "tracked", "{path:?}");
        }
    }
    server.stop();
}

#[test]
fn p5_sec_08_a_git_file_above_the_roots_leads_where_it_says() {
    let env = TestEnv::new();
    let place = Place::new(&env);
    // A linked worktree outside the roots, whose git directory lies in its
    // main repository's; the server serves a directory in it.
    let (main, tree) = (place.out.join("main"), place.out.join("tree"));
    let tree_git = main.join(".git/worktrees/tree");
    write(
        &tree.join(".git"),
        format!("gitdir: {}\n", tree_git.display()),
    );
    write(&tree_git.join("commondir"), "../..\n");
    write(&tree_git.join("index"), index(2, &["inside/tracked"], None));
    write(&main.join(".git/info/exclude"), "ignored\n");
    let inside = tree.join("inside");
    for name in ["tracked", "ignored", "other"] {
        write(&inside.join(name), "x");
    }
    let mut server = Server::start(&env, &inside, &[]);
    for name in ["tracked", "ignored", "other"] {
        let path = inside.join(name);
        let reply = explained(&mut server, &path);
        assert_eq!(reply, from_a_shell(&env, &path), "{path:?}");
        assert_eq!(reply[0]["ignored"], name == "ignored", "{path:?}: {reply}");
        assert_eq!(reply[0]["tracked_inside"], name == "tracked", "{path:?}");
    }
    server.stop();
    // Served at the worktree itself, its `.git` lies in the roots: what that
    // names outside them is not read.
    let mut server = Server::start(&env, &tree, &[]);
    let reply = explained(&mut server, &inside.join("ignored"));
    assert_eq!(reply[0], Value::Null, "{reply}");
    server.stop();
}

/// Whether `duscope_explain` says git ignores `place`'s file.
fn ignored(server: &mut Server, place: &Place) -> bool {
    let reply = explained(server, &place.file());
    reply[0]["ignored"].as_bool().unwrap()
}

#[test]
fn p5_sec_08_the_users_git_configuration_is_read_as_from_a_shell() {
    let env = TestEnv::new();
    let place = Place::new(&env);
    fs::create_dir(place.repo().join(".git")).unwrap();
    let mut server = Server::start(&env, &place.root, &[]);
    assert!(!ignored(&mut server, &place));
    // `~/.gitconfig`, a link, naming an ignore file, another; neither in the
    // roots.
    write(&place.out.join("dot/ignore"), "f\n");
    link(&place.out.join("dot"), &env.home().join("dots"));
    write(
        &place.out.join("dot/gitconfig"),
        "[core]\n\texcludesFile = ~/dots/ignore\n",
    );
    link(Path::new("dots/gitconfig"), &env.home().join(".gitconfig"));
    assert!(ignored(&mut server, &place));
    let shell = from_a_shell(&env, &place.file());
    assert_eq!(explained(&mut server, &place.file()), shell);
    // The default ignore file, kept in the roots and linked to from outside.
    fs::remove_file(env.home().join(".gitconfig")).unwrap();
    assert!(!ignored(&mut server, &place));
    write(&place.root.join("dot/ignore"), "f\n");
    let git = env.xdg_config_home().join("git");
    link(&place.root.join("dot"), &git);
    assert!(ignored(&mut server, &place));
    // The same file, a link a client could have made: it leads nowhere out.
    fs::remove_file(place.root.join("dot/ignore")).unwrap();
    link(
        &place.out.join("dot/ignore"),
        &place.root.join("dot/ignore"),
    );
    assert!(!ignored(&mut server, &place));
    // Nor where the link from outside spells the root in another case.
    if folds_case(place.root.parent().unwrap()) {
        fs::remove_file(&git).unwrap();
        link(&place.root.with_file_name("SERVED").join("dot"), &git);
        assert!(!ignored(&mut server, &place));
    }
    server.stop();
}

#[test]
fn p5_sec_08_the_users_git_configuration_in_the_roots_leads_only_within_them() {
    let env = TestEnv::new();
    let out = Place::new(&env).out;
    let home = env.home();
    let place = Place {
        root: home.clone(),
        out,
    };
    write(&place.file(), "f");
    fs::create_dir(place.repo().join(".git")).unwrap();
    write(&place.out.join("ignore"), "f\n");
    write(&home.join("ignore"), "f\n");
    let mut server = Server::start(&env, &home, &[]);
    let config = home.join(".gitconfig");
    write(&config, "[core]\n\texcludesFile = ~/ignore\n");
    assert!(ignored(&mut server, &place));
    write(&config, excludes(&place.out.join("ignore")));
    assert!(!ignored(&mut server, &place), "an ignore file outside");
    // A link out of the roots, to a configuration that names one within.
    write(&place.out.join("gitconfig"), excludes(&home.join("ignore")));
    fs::remove_file(&config).unwrap();
    link(&place.out.join("gitconfig"), &config);
    assert!(!ignored(&mut server, &place), "a configuration outside");
    server.stop();
}

/// What a tool call's reply gives for an ignore file holding a pattern past
/// the caps, whichever file, line and cap: the line of a file outside the
/// roots would tell what it holds. A shell names the line and the cap.
const PAST_CAPS: &str = "it holds a pattern past the caps on gitignore patterns";

/// The ignore files a lookup of a path in `place` reads, each with what a
/// call's reply names it by, and whether its repository lies above the
/// roots: a `.gitignore` within them, `info/exclude`, the user's excludes
/// file, and the `.gitignore` of a repository above the roots.
fn ignore_files(env: &TestEnv, place: &Place) -> [(PathBuf, String, bool); 4] {
    let gitignore = place.repo().join(".gitignore");
    [
        (gitignore.clone(), gitignore.display().to_string(), false),
        (
            place.repo().join(".git/info/exclude"),
            "info/exclude".to_owned(),
            false,
        ),
        (
            env.xdg_config_home().join("git/ignore"),
            "the excludes file".to_owned(),
            false,
        ),
        (
            place.root.parent().unwrap().join(".gitignore"),
            ".gitignore".to_owned(),
            true,
        ),
    ]
}

/// The repository's git directory made within the roots, or above them.
fn repository_above(place: &Place, above: bool) {
    let (make, gone) = (place.repo().join(".git"), place.root.with_file_name(".git"));
    let (make, gone) = if above { (gone, make) } else { (make, gone) };
    let _ = fs::remove_dir_all(gone);
    fs::create_dir_all(make).unwrap();
}

/// `repo/a/.../a/f`, `depth` directories below the repository, in a
/// repository whose git directory is made by hand.
fn deep_file(place: &Place, depth: usize) -> PathBuf {
    let mut file = place.repo();
    for _ in 0..depth {
        file.push("a");
    }
    file.push("f");
    write(&file, "f");
    fs::create_dir_all(place.repo().join(".git")).unwrap();
    file
}

#[test]
fn p5_sec_08_an_ignore_file_past_8_star_stars_fails_the_lookup_at_once() {
    // gix-glob's wildmatch may double its work with each `**` a pattern
    // holds: over 64 levels, one line of 26 ran explain to its 30 s
    // deadline and kept the next call waiting 35 s more, and one of 34 had
    // not ended minutes later. A file holding a pattern past 8 fails the
    // lookup, which explain answers at once with low confidence, naming the
    // file as it may, and its line and the cap only from a shell (the
    // excludes file and the `.gitignore` above the roots lie outside them);
    // a pattern of 8 matches as before.
    let env = TestEnv::new();
    let place = Place::new(&env);
    let file = deep_file(&place, 16);
    let mut server = Server::start_in(&env, &place.root, &[], |command| {
        command.env("DUSCOPE_TEST_MCP_DEADLINE_MS", "2000");
    });
    let line = |count: usize, last: &str| format!("{}{last}\n", "a/**/".repeat(count));
    for (at, named, above) in ignore_files(&env, &place) {
        repository_above(&place, above);
        for (count, last) in [(9, "f"), (40, "b")] {
            write(&at, format!("x\n{}", line(count, last)));
            let reply = explained(&mut server, &file);
            assert_eq!(reply[0], Value::Null, "{named} {count}: {reply}");
            assert_eq!(reply[1], "low", "{reply}");
            let said = format!("git: the lookup failed: {named}: {PAST_CAPS}");
            assert!(
                reply[2].as_array().unwrap().contains(&json!(said)),
                "{named} {count}: {reply}"
            );
            let shell = from_a_shell(&env, &file);
            let said = format!(
                "git: the lookup failed: {}: line 2: the pattern holds more than 8 `**`",
                at.display()
            );
            assert!(
                shell[2].as_array().unwrap().contains(&json!(said)),
                "{named} {count}: {shell}"
            );
        }
        // Anchored where the file lies: above the roots, at the repository.
        let at_repo = if above { "served/repo/" } else { "" };
        write(&at, format!("{at_repo}{}", line(8, "f")));
        let reply = explained(&mut server, &file);
        assert_eq!(reply[0]["ignored"], true, "{named}: {reply}");
        fs::remove_file(&at).unwrap();
    }
    server.stop();
}

#[test]
fn p5_sec_08_an_ignore_line_past_4096_bytes_fails_the_lookup_at_once() {
    // Each `**` aside, one match costs in proportion to the pattern's
    // length, as a class's members are read each time it is tried: with 8
    // `**`, an 800 KB line took 21 s over 2,048 levels. A file holding a
    // pattern on a line longer than 4,096 bytes, as written, fails the
    // lookup, naming its line only from a shell; one of 4,096 matches as
    // before.
    let env = TestEnv::new();
    let place = Place::new(&env);
    let file = deep_file(&place, 16);
    let mut server = Server::start_in(&env, &place.root, &[], |command| {
        command.env("DUSCOPE_TEST_MCP_DEADLINE_MS", "2000");
    });
    let class = |n: usize| format!("[{}]", "f".repeat(n));
    for (at, named, above) in ignore_files(&env, &place) {
        repository_above(&place, above);
        // 4,097 bytes each: a class, a negated one, an escaped `#`.
        for long in [
            class(4095),
            format!("!{}", class(4094)),
            format!("\\#{}", "x".repeat(4095)),
        ] {
            write(&at, format!("# {}\n{long}\n", "x".repeat(8192)));
            let reply = explained(&mut server, &file);
            assert_eq!(reply[0], Value::Null, "{named}: {reply}");
            assert_eq!(reply[1], "low", "{reply}");
            let said = format!("git: the lookup failed: {named}: {PAST_CAPS}");
            assert!(
                reply[2].as_array().unwrap().contains(&json!(said)),
                "{named}: {reply}"
            );
            let shell = from_a_shell(&env, &file);
            let said = format!(
                "git: the lookup failed: {}: line 2: the pattern is longer than 4096 bytes",
                at.display()
            );
            assert!(
                shell[2].as_array().unwrap().contains(&json!(said)),
                "{named}: {shell}"
            );
        }
        write(&at, format!("\\#{}\n{}\n", "x".repeat(4094), class(4094)));
        let reply = explained(&mut server, &file);
        assert_eq!(reply[0]["ignored"], true, "{named}: {reply}");
        fs::remove_file(&at).unwrap();
    }
    server.stop();
}

#[test]
fn p5_sec_08_a_call_says_the_same_of_any_line_and_cap_an_ignore_file_passes() {
    // Which line of an ignore file holds a pattern past the caps, and which
    // cap it passes, told a client what a file outside the roots holds, a
    // line at a time. In a call every such file fails the lookup with one
    // text; from a shell it names the line and the cap.
    let env = TestEnv::new();
    let place = Place::new(&env);
    let file = place.file();
    let mut server = Server::start(&env, &place.root, &[]);
    let past = [
        (
            format!("{}f", "a/**/".repeat(9)),
            "the pattern holds more than 8 `**`",
        ),
        (
            format!("[{}]", "f".repeat(4095)),
            "the pattern is longer than 4096 bytes",
        ),
        (
            "[a[:]".to_owned(),
            "the pattern holds a `[:` that opens no character class",
        ),
    ];
    for (at, named, above) in ignore_files(&env, &place) {
        repository_above(&place, above);
        let mut said = Vec::new();
        for (pattern, cap) in &past {
            for line in [1, 12] {
                let before = "n\n".repeat(line - 1);
                write(&at, format!("{before}{pattern}\nf\n"));
                let reply = explained(&mut server, &file);
                assert_eq!(reply[1], "low", "{named} {line}: {reply}");
                said.push(reply);
                let shell = from_a_shell(&env, &file);
                let why = format!(
                    "git: the lookup failed: {}: line {line}: {cap}",
                    at.display()
                );
                assert!(
                    shell[2].as_array().unwrap().contains(&json!(why)),
                    "{named} {line}: {shell}"
                );
            }
        }
        let why = format!("git: the lookup failed: {named}: {PAST_CAPS}");
        assert!(
            said[0][2].as_array().unwrap().contains(&json!(why)),
            "{}",
            said[0]
        );
        assert!(
            said.iter().all(|reply| *reply == said[0]),
            "{named}: {said:?}"
        );
        fs::remove_file(&at).unwrap();
    }
    server.stop();
}

#[test]
fn p5_sec_08_explain_past_its_deadline_tries_no_more_ignore_patterns() {
    // The lookup matched every pattern against each directory on the path
    // and read no stop: 1,000 patterns of 8 `**` over 64 levels took 21 s
    // from a debug build, all of it past a 300 ms deadline, and the next
    // call waited. It stops before the next pattern.
    let env = TestEnv::new();
    let place = Place::new(&env);
    let file = deep_file(&place, 64);
    let line = format!("{}b\n", "a/**/".repeat(8));
    write(&place.repo().join(".gitignore"), line.repeat(1_000));
    let mut server = Server::start_in(&env, &place.root, &[], |command| {
        command.env("DUSCOPE_TEST_MCP_DEADLINE_MS", "300");
    });
    let started = Instant::now();
    let reply = server.call("duscope_explain", &json!({"path": file}));
    let code = &reply["structuredContent"]["error"]["code"];
    assert_eq!(code, "deadline_exceeded", "{reply}");
    let reply = server.call("duscope_scans", &json!({}));
    assert_eq!(reply["isError"], false, "{reply}");
    let waited = started.elapsed();
    assert!(waited < Duration::from_secs(5), "{waited:?}");
    server.stop();
}
