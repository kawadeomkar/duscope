//! P3-MCP-03: the roots helper's refusals and what it lets through.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use duscope_testkit::TestEnv;

use super::*;

/// A temporary tree: `root/{inside/file, outside_link -> ../elsewhere}` and
/// `elsewhere/secret`, all canonical.
struct Tree {
    _env: TestEnv,
    base: PathBuf,
}

impl Tree {
    fn new() -> Tree {
        let env = TestEnv::new();
        let base = env.work_dir().canonicalize().unwrap();
        fs::create_dir_all(base.join("root/inside")).unwrap();
        fs::write(base.join("root/inside/file"), b"x").unwrap();
        fs::create_dir_all(base.join("elsewhere")).unwrap();
        fs::write(base.join("elsewhere/secret"), b"x").unwrap();
        fs::create_dir_all(base.join("rootish")).unwrap();
        symlink(base.join("elsewhere"), base.join("root/outside_link")).unwrap();
        symlink(base.join("root/inside"), base.join("root/inside_link")).unwrap();
        Tree { _env: env, base }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.base.join(rel)
    }

    fn roots(&self) -> Roots {
        Roots::new([self.path("root")]).unwrap()
    }
}

fn refused(result: Result<PathBuf, Refusal>) -> Refusal {
    let refusal = result.expect_err("the path should be refused");
    assert_eq!(refusal.code, "refused_path", "{refusal}");
    refusal
}

#[test]
fn p3_mcp_03_roots_refuse_an_escape_by_dot_dot() {
    let tree = Tree::new();
    let roots = tree.roots();
    let escape = tree.path("root/inside/../../elsewhere/secret");
    let refusal = refused(roots.bound_path(&escape, None));
    assert!(refusal.message.contains("`..`"), "{refusal}");
    // Even one that would stay inside: the rule is the component, not
    // where it leads.
    refused(roots.bound_path(&tree.path("root/inside/../inside/file"), None));
    // Relative to a scan root too.
    refused(roots.bound_path(Path::new("../elsewhere"), Some(&tree.path("root"))));
}

#[test]
fn p3_mcp_03_roots_refuse_a_link_that_leads_out() {
    let tree = Tree::new();
    let roots = tree.roots();
    let refusal = refused(roots.bound_path(&tree.path("root/outside_link/secret"), None));
    assert!(
        !refusal
            .message
            .contains(&tree.path("elsewhere").display().to_string()),
        "the message names nothing of where the link leads: {refusal}"
    );
    refused(roots.bound_path(&tree.path("root/outside_link"), None));
    // A link that stays inside resolves to its target.
    assert_eq!(
        roots
            .bound_path(&tree.path("root/inside_link/file"), None)
            .unwrap(),
        tree.path("root/inside/file")
    );
}

#[test]
fn p3_mcp_03_roots_refuse_an_index_file_for_a_scan() {
    let tree = Tree::new();
    let roots = tree.roots();
    for selector in [
        "/elsewhere/scans/0123456789ab.db",
        "./0123456789ab.db",
        "../0123456789ab",
        "0123456789ab.db",
        "abc",
        "LATEST",
        "0123456789AB",
        "",
    ] {
        let refusal = roots
            .scan_selector("scan_id", selector)
            .expect_err(selector);
        assert_eq!(refusal.code, "refused_path", "{selector}");
    }
    for selector in ["latest", "0123", "0123456789ab"] {
        assert_eq!(roots.scan_selector("scan_id", selector), Ok(selector));
    }
}

#[test]
fn p3_mcp_03_roots_take_paths_under_them() {
    let tree = Tree::new();
    let roots = tree.roots();
    let root = tree.path("root");
    assert_eq!(roots.bound_path(&root, None).unwrap(), root);
    assert_eq!(
        roots
            .bound_path(&tree.path("root/inside/file"), None)
            .unwrap(),
        tree.path("root/inside/file")
    );
    // Relative to the scan root, and `.` changes nothing.
    assert_eq!(
        roots
            .bound_path(Path::new("./inside/file"), Some(&root))
            .unwrap(),
        tree.path("root/inside/file")
    );
    // A file deleted since the scan is still a path under the root.
    assert_eq!(
        roots
            .bound_path(&tree.path("root/inside/gone/file"), None)
            .unwrap(),
        tree.path("root/inside/gone/file")
    );
}

#[test]
fn p3_mcp_03_roots_refuse_paths_outside_them() {
    let tree = Tree::new();
    let roots = tree.roots();
    refused(roots.bound_path(&tree.path("elsewhere/secret"), None));
    refused(roots.bound_path(&tree.path("elsewhere/gone"), None));
    // A sibling whose name starts with the root's is not under it.
    refused(roots.bound_path(&tree.path("rootish"), None));
    refused(roots.bound_path(&tree.base, None));
    refused(roots.bound_path(Path::new("/"), None));
    // A relative path needs a scan root to be read from.
    let refusal = refused(roots.bound_path(Path::new("inside/file"), None));
    assert!(refusal.message.contains("relative"), "{refusal}");
}

#[test]
fn p3_mcp_03_roots_are_canonical_and_kept_once() {
    let tree = Tree::new();
    let roots = Roots::new([
        tree.path("root/inside_link"),
        tree.path("root/inside"),
        tree.path("elsewhere/../root/inside/."),
        tree.path("elsewhere"),
    ])
    .unwrap();
    assert_eq!(
        roots.paths(),
        [tree.path("elsewhere"), tree.path("root/inside")]
    );
    assert_eq!(roots.default_path(), None);
    assert_eq!(
        tree.roots().default_path(),
        Some(tree.path("root").as_path())
    );
    // Several roots: a path under either passes.
    assert!(
        roots
            .bound_path(&tree.path("elsewhere/secret"), None)
            .is_ok()
    );
    assert!(
        roots
            .bound_path(&tree.path("root/inside/file"), None)
            .is_ok()
    );
    refused(roots.bound_path(&tree.path("root"), None));
}

#[test]
fn p3_mcp_03_a_root_must_be_a_directory_there_is() {
    let tree = Tree::new();
    let missing = Roots::new([tree.path("nowhere")]).unwrap_err();
    assert_eq!(missing.path, tree.path("nowhere"));
    let file = Roots::new([tree.path("root/inside/file")]).unwrap_err();
    assert!(file.to_string().contains("not a directory"), "{file}");
}

#[test]
fn p3_mcp_03_a_saved_scan_is_seen_through_the_roots() {
    let tree = Tree::new();
    let roots = Roots::new([tree.path("root/inside"), tree.path("elsewhere")]).unwrap();
    assert_eq!(
        roots.visibility(&tree.path("root/inside")),
        Visibility::Inside
    );
    assert_eq!(
        roots.visibility(&tree.path("root/inside/deeper")),
        Visibility::Inside
    );
    assert_eq!(
        roots.visibility(&tree.path("root")),
        Visibility::Above(vec![tree.path("root/inside")])
    );
    assert_eq!(
        roots.visibility(&tree.base),
        Visibility::Above(vec![tree.path("elsewhere"), tree.path("root/inside")])
    );
    assert_eq!(roots.visibility(&tree.path("rootish")), Visibility::Hidden);
    assert_eq!(roots.visibility(Path::new("/nowhere")), Visibility::Hidden);
}

/// Saves under `index_dir` a scan of `root`, one file, whose recorded
/// options are `options` and whose id is salted with `salt`: its id.
fn saved_with_options(index_dir: &Path, root: &Path, options: &str, salt: u8) -> String {
    use duscope_core::arena::Arena;
    use duscope_core::index::{IndexWriter, ScanId, ScanMeta};
    use duscope_core::rollup::roll_up;
    use duscope_walk::{Attrs, MemProvider, WalkOptions, walk_with};

    let mut tree = MemProvider::new(root);
    tree.file("file", 1);
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(&tree, tree.root_path(), &WalkOptions::default(), |e| {
        arena.push(e).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    let bytes = root.as_os_str().as_encoded_bytes().to_vec();
    let meta = ScanMeta {
        scan_id: ScanId::new(&bytes, 1, [salt; 8]),
        root: bytes.clone(),
        root_as_given: bytes,
        started_at: 1,
        finished_at: 2,
        options: options.to_owned(),
        platform: "test".to_owned(),
        scanning_uid: 501,
        thread_count: 1,
        size_kind: "allocated",
        volume_total: 1 << 40,
        volume_free: 1 << 39,
        unaccounted_bytes: None,
        error_count: 0,
        vanished_count: 0,
        excluded_count: 0,
        clones_unavailable: false,
        incremental: false,
        parent_scan_id: None,
        source: "scan".to_owned(),
        tool_version: "0.0.0".to_owned(),
    };
    IndexWriter::write(&arena, &rollup, &meta, index_dir).unwrap();
    meta.scan_id.to_string()
}

#[test]
fn p5_sec_13_a_scan_that_followed_links_is_hidden_wherever_its_root_lies() {
    let tree = Tree::new();
    let index_dir = tree.path("index");
    let roots = tree.roots();
    let plain = saved_with_options(&index_dir, &tree.path("root"), "{}", 1);
    let followed = r#"{"follow_symlinks":true}"#;
    let inside = saved_with_options(&index_dir, &tree.path("root"), followed, 2);
    let above = saved_with_options(&index_dir, &tree.base, followed, 3);
    // Options that do not read as a scan's say nothing of what it holds.
    let unread = saved_with_options(&index_dir, &tree.path("root/inside"), "[", 4);
    let seen = roots.saved_scan(&index_dir, "scan_id", &plain).unwrap();
    assert_eq!(seen.visibility, Visibility::Inside);
    for id in [&inside, &above, &unread] {
        for given in [id.as_str(), &id[..MIN_PREFIX]] {
            let refusal = roots.saved_scan(&index_dir, "scan_id", given).unwrap_err();
            assert_eq!(refusal.code, "scan_not_found", "{given}: {refusal}");
            assert_eq!(
                refusal.message,
                format!("no saved scan {given} under the roots"),
                "{given}"
            );
        }
        let file = duscope_core::index::index_path(
            &index_dir,
            &duscope_core::index::ScanId::parse(id).unwrap(),
        );
        let index = Index::open(&file).unwrap();
        assert_eq!(roots.scan_visibility(&index), Visibility::Hidden, "{id}");
    }
    // By its root alone, each would be seen.
    assert_eq!(
        roots.visibility(&tree.base),
        Visibility::Above(vec![tree.path("root")])
    );
}

/// `binds_to(path, to)` answers whether `bound_path` with no base binds
/// `path` to `to`, for each way a path is refused and for each that is
/// read: through a link, and in part by name, past a part that is not
/// there, which binds to that name and to nothing the part led to before.
#[test]
fn p5_sec_13_binds_to_is_where_bound_path_binds() {
    let tree = Tree::new();
    let roots = tree.roots();
    let long = format!("/{}", "d/".repeat(MAX_PATH_BYTES));
    let paths = [
        tree.path("root/inside/file"),
        tree.path("root/inside_link/file"),
        tree.path("root"),
        tree.path("root/gone/file"),
        tree.path("root/outside_link/secret"),
        tree.path("root/inside/../inside/file"),
        tree.path("elsewhere"),
        tree.base.clone(),
        PathBuf::from("root/inside"),
        PathBuf::from(long),
    ];
    for path in &paths {
        for to in &paths {
            assert_eq!(
                roots.binds_to(path, to),
                roots.bound_path(path, None).as_ref() == Ok(to),
                "{path:?} to {to:?}"
            );
        }
    }
    let file = tree.path("root/inside/file");
    assert!(roots.binds_to(&tree.path("root/inside_link/file"), &file));
    assert!(!roots.binds_to(&tree.path("root/inside_link/file"), &tree.path("root")));
    let gone = tree.path("root/gone/file");
    assert!(roots.binds_to(&gone, &gone));
    assert!(!roots.binds_to(&gone, &file));
    assert!(!roots.binds_to(
        &tree.path("root/outside_link/secret"),
        &tree.path("elsewhere/secret")
    ));
}

/// With `/` among the roots, alone or beside another, nothing lies outside
/// them: a scan that followed links, or whose options do not read, is seen
/// as any scan of its root, as `scan_meta` is then read.
#[test]
fn p5_sec_13_with_slash_among_the_roots_a_scan_that_followed_links_is_seen() {
    let tree = Tree::new();
    let index_dir = tree.path("index");
    let followed = r#"{"follow_symlinks":true}"#;
    let inside = saved_with_options(&index_dir, &tree.path("root"), followed, 2);
    let above = saved_with_options(&index_dir, &tree.base, followed, 3);
    let unread = saved_with_options(&index_dir, &tree.path("root/inside"), "[", 4);
    assert!(tree.roots().anything_outside());
    for roots in [
        Roots::new(["/"]).unwrap(),
        Roots::new([PathBuf::from("/"), tree.path("root")]).unwrap(),
    ] {
        assert!(!roots.anything_outside(), "{roots:?}");
        for id in [&inside, &above, &unread] {
            let seen = roots.saved_scan(&index_dir, "scan_id", id).unwrap();
            assert_eq!(seen.visibility, Visibility::Inside, "{roots:?} {id}");
        }
    }
}

/// A saved scan whose root holds `..` is hidden, whatever the roots, `/`
/// among them too: by its name `root/../elsewhere` lies under `root` while
/// it says `elsewhere`, and a client's path is refused for a `..` alike.
/// So is one whose `..` never leaves the root, and one whose root is not
/// absolute. The same roots without the `..` are judged as before.
#[test]
fn p5_sec_13_a_saved_scan_whose_root_holds_dot_dot_is_hidden() {
    let tree = Tree::new();
    let index_dir = tree.path("index");
    let climbs = tree.path("root/../elsewhere");
    let stays = tree.path("root/inside/..");
    let saved = [
        saved_with_options(&index_dir, &climbs, "{}", 1),
        saved_with_options(&index_dir, &stays, "{}", 2),
        saved_with_options(&index_dir, &tree.path("root/../root/inside"), "{}", 3),
    ];
    for roots in [
        tree.roots(),
        Roots::new([tree.path("root"), tree.path("elsewhere")]).unwrap(),
        Roots::new(["/"]).unwrap(),
    ] {
        for root in [
            climbs.as_path(),
            &stays,
            &tree.path("root/inside/../../.."),
            Path::new("root/inside"),
            Path::new(""),
        ] {
            assert_eq!(
                roots.visibility(root),
                Visibility::Hidden,
                "{roots:?} {root:?}"
            );
        }
        for id in &saved {
            let refusal = roots.saved_scan(&index_dir, "scan_id", id).unwrap_err();
            assert_eq!(refusal.code, "scan_not_found", "{roots:?} {id}: {refusal}");
        }
    }
    let roots = tree.roots();
    assert_eq!(
        roots.visibility(&tree.path("root/inside")),
        Visibility::Inside
    );
    assert_eq!(
        roots.visibility(&tree.path("elsewhere")),
        Visibility::Hidden
    );
    assert_eq!(
        roots.visibility(&tree.base),
        Visibility::Above(vec![tree.path("root")])
    );
}

#[test]
fn p3_mcp_03_a_scan_id_no_saved_scan_has_is_not_found() {
    let tree = Tree::new();
    let refusal = tree
        .roots()
        .saved_scan(&tree.path("no-index-dir"), "scan_id", "0123")
        .unwrap_err();
    assert_eq!(refusal.code, "scan_not_found", "{refusal}");
}

#[test]
fn p5_sec_01_the_saved_scans_of_a_linked_scans_are_refused_as_the_verbs_refuse_them() {
    let tree = Tree::new();
    let index_dir = tree.path("index");
    fs::create_dir_all(&index_dir).unwrap();
    symlink(tree.path("elsewhere"), index_dir.join("scans")).unwrap();
    let refusal = tree
        .roots()
        .saved_scan(&index_dir, "scan_id", "0123")
        .unwrap_err();
    assert_eq!(refusal.code, "untrusted_index", "{refusal}");
    assert_eq!(
        refusal.message,
        format!(
            "{} is a symbolic link, not the index directory's own folder of saved scans",
            index_dir.join("scans").display()
        )
    );
    assert_eq!(refusal.hint, duscope_core::index::LINKED_SCANS_HINT);
}

#[test]
fn p5_mcp_01_an_item_whose_folder_became_a_link_out_of_the_roots_is_refused() {
    let tree = Tree::new();
    let roots = tree.roots();
    let item = tree.path("root/inside/file");
    assert_eq!(roots.bound_item(&item), Ok(()));
    // After a handle named it, its folder moved out of the roots and a
    // link to it took its place: the same path, and the same entry, now
    // outside them.
    fs::rename(tree.path("root/inside"), tree.path("elsewhere/inside")).unwrap();
    symlink(tree.path("elsewhere/inside"), tree.path("root/inside")).unwrap();
    let refusal = roots.bound_item(&item).expect_err("the item lies outside");
    assert_eq!(refusal.code, "refused_path", "{refusal}");
    assert!(
        !refusal
            .message
            .contains(&tree.path("elsewhere").display().to_string()),
        "the message names nothing of where the item now is: {refusal}"
    );
    // The link itself lies inside, and is judged there.
    assert_eq!(roots.bound_item(&tree.path("root/inside")), Ok(()));
}

// P5-SEC-05: a path's length, and what resolving one costs.

/// A path of exactly `bytes` bytes under `base`, of one-letter parts that do
/// not exist.
fn long_path(base: &Path, bytes: usize) -> PathBuf {
    let base = base.as_os_str().to_str().unwrap();
    let mut path = format!("{base}/");
    while path.len() + 2 <= bytes {
        path.push_str("a/");
    }
    if path.len() < bytes {
        path.push('b');
    } else {
        path.pop();
        path.push('b');
    }
    assert_eq!(path.len(), bytes);
    PathBuf::from(path)
}

#[test]
fn p5_sec_05_a_path_past_the_limit_is_refused_by_its_length() {
    let tree = Tree::new();
    let roots = tree.roots();
    // As long as a message allows: bisection or not, it is refused before
    // anything looks at it.
    for bytes in [MAX_PATH_BYTES + 1, crate::transport::MAX_MESSAGE_BYTES] {
        let path = long_path(&tree.path("root"), bytes);
        let refused = roots.bound_path(&path, None).unwrap_err();
        assert_eq!(refused.code, "refused_path");
        assert!(
            refused.message.contains(&format!("{bytes} bytes")),
            "{refused}"
        );
        assert!(
            refused.message.len() < 200,
            "the path is not repeated: {refused}"
        );
        let refused = roots.bound_item(&path).unwrap_err();
        assert_eq!(refused.code, "refused_path");
        assert!(
            refused.message.contains(&format!("{bytes} bytes")),
            "{refused}"
        );
    }
}

#[test]
fn p5_sec_05_a_path_at_the_limit_is_read() {
    let tree = Tree::new();
    let roots = tree.roots();
    let path = long_path(&tree.path("root"), MAX_PATH_BYTES);
    let bound = roots.bound_path(&path, None).unwrap();
    assert!(bound.starts_with(tree.path("root")), "{}", bound.display());
    assert_eq!(bound.components().count(), path.components().count());
}

#[test]
fn p5_sec_05_a_relative_path_is_measured_once_joined_to_its_scan_root() {
    let tree = Tree::new();
    let roots = tree.roots();
    let root = tree.path("root");
    let relative = "a/".repeat(MAX_PATH_BYTES / 2 - 1);
    assert!(relative.len() < MAX_PATH_BYTES);
    assert!(root.join(&relative).as_os_str().len() > MAX_PATH_BYTES);
    let refused = roots
        .bound_path(Path::new(&relative), Some(&root))
        .unwrap_err();
    assert_eq!(refused.code, "refused_path");
    assert!(refused.message.contains("bytes long"), "{refused}");
}

#[test]
fn p5_sec_05_resolving_a_path_takes_a_logarithmic_number_of_looks() {
    // A path of 2,000 parts, of which the first five exist.
    let path = PathBuf::from(format!("/{}", vec!["d"; 2000].join("/")));
    let exists = PathBuf::from("/d/d/d/d/d");
    let mut looks = 0;
    let resolved = resolve_with(&path, |part| {
        looks += 1;
        if exists.starts_with(part) {
            Ok(Path::new("/real").join(part.strip_prefix("/").unwrap()))
        } else {
            Err(io::Error::from(io::ErrorKind::NotFound))
        }
    });
    assert!(looks <= 13, "{looks} looks for 2,000 parts");
    let tail = vec!["d"; 1995].join("/");
    assert_eq!(resolved, Path::new("/real/d/d/d/d/d").join(tail));
}

#[test]
fn p5_sec_05_resolving_keeps_what_the_tree_says() {
    let tree = Tree::new();
    // Every part exists: no remainder, and nothing is added to it.
    let whole = resolve(&tree.path("root/inside/file"));
    assert_eq!(whole, tree.path("root/inside/file"));
    assert_eq!(whole.as_os_str(), tree.path("root/inside/file").as_os_str());
    // Below a link, as the file system resolves it.
    let below = resolve(&tree.path("root/outside_link/gone/deeper"));
    assert_eq!(below, tree.path("elsewhere/gone/deeper"));
    // Doubled separators and `.` in the remainder are not kept.
    let tidy = resolve(Path::new(&format!(
        "{}//gone/./deeper",
        tree.path("root/inside").display()
    )));
    assert_eq!(tidy, tree.path("root/inside/gone/deeper"));
    assert_eq!(
        tidy.as_os_str(),
        tree.path("root/inside/gone/deeper").as_os_str()
    );
}

#[test]
fn p5_sec_05_a_search_the_tree_changed_under_stops_at_a_part_that_resolves() {
    // The bisection saw the deeper part resolve, and it is gone by the time
    // it is read: the part above it answers, not the path as written.
    let path = Path::new("/a/b/c");
    let mut first = true;
    let resolved = resolve_with(path, |part| {
        if part == Path::new("/a/b") {
            let then = first;
            first = false;
            if then {
                return Ok(PathBuf::from("/real/a/b"));
            }
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        if part == path {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        Ok(Path::new("/real").join(part.strip_prefix("/").unwrap()))
    });
    assert_eq!(resolved, Path::new("/real/a/b/c"));
}

// P5-SEC-07: what a bound call reads is held to the same length.

#[test]
fn p5_sec_07_a_path_that_resolves_past_the_limit_is_refused() {
    let tree = Tree::new();
    let roots = tree.roots();
    let root = tree.path("root");
    // A link inside the root to a directory with a longer path than its own.
    let far = root.join("f".repeat(200)).join("g".repeat(200));
    fs::create_dir_all(&far).unwrap();
    symlink(&far, root.join("l")).unwrap();
    let named = long_path(&root.join("l"), MAX_PATH_BYTES);
    let refused = roots.bound_path(&named, None).unwrap_err();
    assert_eq!(refused.code, "refused_path");
    assert!(
        refused.message.contains(&format!(
            "resolves to one of {} bytes",
            MAX_PATH_BYTES + 400
        )),
        "{refused}"
    );
    assert!(refused.message.len() < 200, "not repeated: {refused}");
    // Named where it lies, the same depth is read.
    let at = long_path(&far, MAX_PATH_BYTES);
    assert!(roots.bound_path(&at, None).unwrap().starts_with(&far));
}

#[test]
fn p5_sec_07_a_path_that_resolves_outside_is_refused_as_outside_whatever_its_length() {
    let tree = Tree::new();
    let roots = tree.roots();
    let root = tree.path("root");
    // A link inside the root to a directory outside it with a longer path.
    let far = tree
        .path("elsewhere")
        .join("f".repeat(200))
        .join("g".repeat(200));
    fs::create_dir_all(&far).unwrap();
    symlink(&far, root.join("away")).unwrap();
    let named = long_path(&root.join("away"), MAX_PATH_BYTES);
    let refused = roots.bound_path(&named, None).unwrap_err();
    assert_eq!(refused.code, "refused_path");
    assert!(
        refused.message.contains("is outside the roots"),
        "{refused}"
    );
    assert!(!refused.message.contains("bytes, past"), "{refused}");
}

// P5-SEC-08: a refusal says nothing the file system told the server about
// the outside: not what a path resolves to, not its stored spelling, not
// where a link leads, and not whether anything is there.

/// The one refusal of a path outside the roots: `sent`, as the client sent
/// it, and nothing else.
fn outside(sent: &Path) -> Refusal {
    Refusal {
        code: "refused_path",
        message: format!("{} is outside the roots", sent.display()),
        hint: "Name a path under one of the roots, or start duscope mcp with its directory in \
               --roots, spelled as the path spells it"
            .to_owned(),
    }
}

/// Asserts that `roots` refuse `sent` as a path and as a handle's item with
/// [`outside`] alone, and that no part of the refusal names `marks`.
fn refused_as_sent(roots: &Roots, sent: &Path, marks: &[&str]) {
    for refusal in [
        roots.bound_path(sent, None).map(|_| ()),
        roots.bound_item(sent),
    ] {
        let refusal = refusal.expect_err(&sent.display().to_string());
        assert_eq!(refusal, outside(sent));
        let shown = refusal.to_string().replace(&sent.display().to_string(), "");
        for mark in marks {
            assert!(!shown.contains(mark), "{mark}: {refusal}");
        }
    }
}

/// Whether names in `dir` are compared without case: macOS's default
/// volume.
fn folds_case(dir: &Path) -> bool {
    fs::write(dir.join("Folds"), b"").unwrap();
    let folds = dir.join("FOLDS").exists();
    fs::remove_file(dir.join("Folds")).unwrap();
    folds
}

#[test]
fn p5_sec_08_an_outside_path_in_another_case_is_refused_as_sent() {
    let tree = Tree::new();
    if !folds_case(&tree.base) {
        eprintln!("skipped: this volume compares names with their case");
        return;
    }
    let roots = tree.roots();
    let base = &tree.base;
    // The stored spelling of what exists outside never comes back, nor
    // where the link inside the root leads.
    for sent in [
        base.join("ELSEWHERE/SECRET"),
        base.join("ELSEWHERE/NO-SUCH-FILE"),
        base.join("Elsewhere"),
        base.join("root/OUTSIDE_LINK/SECRET"),
        base.join("root/OUTSIDE_LINK/NO-SUCH-FILE"),
    ] {
        refused_as_sent(&roots, &sent, &["elsewhere", "secret"]);
    }
}

#[test]
fn p5_sec_08_an_outside_path_is_refused_alike_whether_it_exists_or_not() {
    let tree = Tree::new();
    let roots = tree.roots();
    for (there, not_there) in [
        ("elsewhere/secret", "elsewhere/gone"),
        ("elsewhere", "nowhere/at/all"),
        ("root/outside_link/secret", "root/outside_link/gone/deeper"),
        ("rootish", "rootish/gone"),
    ] {
        refused_as_sent(&roots, &tree.path(there), &["resolves"]);
        refused_as_sent(&roots, &tree.path(not_there), &["resolves"]);
    }
}

#[test]
fn p5_sec_08_a_link_out_of_the_roots_is_refused_alike_whether_its_target_exists_or_not() {
    let tree = Tree::new();
    let roots = tree.roots();
    let probe = tree.path("root/probe");
    let elsewhere = tree.path("elsewhere");
    // Where `root/probe` leads: what exists outside, then what does not,
    // named absolute, relative, past a part that does not exist, and
    // through another link inside the root that leads nowhere.
    let targets: [PathBuf; 7] = [
        elsewhere.join("secret"),
        elsewhere.clone(),
        elsewhere.join("nothing"),
        tree.path("nowhere/at/all"),
        PathBuf::from("../elsewhere/nothing"),
        PathBuf::from("missing/../../elsewhere/nothing"),
        PathBuf::from("hop"),
    ];
    symlink(elsewhere.join("nothing"), tree.path("root/hop")).unwrap();
    for target in &targets {
        let _ = fs::remove_file(&probe);
        symlink(target, &probe).unwrap();
        let marks = ["elsewhere", "nowhere", "resolves"];
        assert_eq!(
            roots.bound_path(&probe, None),
            Err(outside(&probe)),
            "{}",
            target.display()
        );
        refused_as_sent(&roots, &probe.join("x"), &marks);
        refused_as_sent(&roots, &probe.join("x/y"), &marks);
        // The link itself lies inside, and a handle's item is judged where
        // it lies.
        assert_eq!(roots.bound_item(&probe), Ok(()), "{}", target.display());
    }
}

#[test]
fn p5_sec_08_a_link_that_leads_nowhere_inside_the_roots_is_read_as_written() {
    let tree = Tree::new();
    let roots = tree.roots();
    let root = tree.path("root");
    symlink(root.join("inside/gone"), root.join("dangling")).unwrap();
    symlink("inside/gone/deeper", root.join("relative")).unwrap();
    symlink("loop", root.join("loop")).unwrap();
    symlink("ping", root.join("pong")).unwrap();
    symlink("pong", root.join("ping")).unwrap();
    for name in ["dangling", "relative", "loop", "ping"] {
        for path in [root.join(name), root.join(name).join("x")] {
            assert_eq!(roots.bound_path(&path, None), Ok(path.clone()));
            assert_eq!(roots.bound_item(&path), Ok(()));
        }
    }
}

#[test]
fn p5_sec_08_an_outside_link_is_refused_without_its_target() {
    let tree = Tree::new();
    let roots = tree.roots();
    let elsewhere = tree.path("elsewhere");
    symlink(tree.path("rootish"), elsewhere.join("away")).unwrap();
    symlink(tree.path("rootish/deep/nothing"), elsewhere.join("astray")).unwrap();
    for sent in [
        elsewhere.join("away"),
        elsewhere.join("away/x"),
        elsewhere.join("astray"),
        elsewhere.join("astray/x"),
    ] {
        refused_as_sent(&roots, &sent, &["rootish", "resolves"]);
    }
    // One that leads into a root lies outside, and is refused where it
    // lies, as the directory it is in would be.
    symlink(tree.path("root/inside"), elsewhere.join("in")).unwrap();
    refused_as_sent(&roots, &elsewhere.join("in/file"), &["inside", "resolves"]);
}

#[cfg(target_os = "linux")]
#[test]
fn p5_sec_08_linux_a_refusal_of_a_proc_link_names_only_the_path_sent() {
    use std::os::fd::AsRawFd;
    let tree = Tree::new();
    let roots = tree.roots();
    // The working directory and an open file of a process of the user's,
    // here this one, each outside the roots.
    let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
    assert!(roots.root_of(&cwd).is_none(), "{}", cwd.display());
    let open = fs::File::open(tree.path("elsewhere/secret")).unwrap();
    let pid = std::process::id();
    let fd = open.as_raw_fd();
    let cwd_shown = cwd.display().to_string();
    let marks = [cwd_shown.as_str(), "elsewhere", "secret", "resolves"];
    for sent in [
        PathBuf::from("/proc/self/cwd"),
        PathBuf::from("/proc/self/cwd/x"),
        PathBuf::from(format!("/proc/{pid}/cwd")),
        PathBuf::from(format!("/proc/{pid}/cwd/x")),
        PathBuf::from(format!("/proc/self/fd/{fd}")),
        PathBuf::from(format!("/proc/{pid}/fd/{fd}")),
    ] {
        refused_as_sent(&roots, &sent, &marks);
    }
    drop(open);
}

// P5-SEC-08: a path is walked part by part, through
// descriptors, and refused at the first part that lies neither under a
// root, nor above one, nor on the way to one as it was given, before
// anything below that part is looked at.

/// A tree: the root `root/inside`, and outside the roots
/// `out/dir/a/b`, `out/file`, and `out/lnk`, a link to `out/dir/a/b`.
struct Verified {
    _env: TestEnv,
    base: PathBuf,
    root: PathBuf,
    out: PathBuf,
}

fn out_tree() -> Verified {
    let env = TestEnv::new();
    let base = env.work_dir().canonicalize().unwrap();
    fs::create_dir_all(base.join("root/inside")).unwrap();
    fs::create_dir_all(base.join("out/dir/a/b")).unwrap();
    fs::write(base.join("out/file"), b"").unwrap();
    symlink(base.join("out/dir/a/b"), base.join("out/lnk")).unwrap();
    Verified {
        _env: env,
        root: base.join("root"),
        out: base.join("out"),
        base,
    }
}

/// What a client reads of `link`: as a path, below it, and as the folder of
/// a handle's item.
fn answers(roots: &Roots, link: &Path) -> String {
    let below = link.join("x");
    format!(
        "{:?} {:?} {:?}",
        roots.bound_path(link, None),
        roots.bound_path(&below, None),
        roots.bound_item(&below)
    )
}

/// `link`, made again to lead to `target`.
fn relink(target: &Path, link: &Path) {
    let _ = fs::remove_file(link);
    symlink(target, link).unwrap();
}

/// A chain of `n` links in `dir`, `c1` to `cn`, each to the next by a
/// relative name and the last to `target`: `c1`.
fn chain(dir: &Path, n: usize, target: &Path) -> PathBuf {
    for i in 1..n {
        relink(
            Path::new(&format!("c{}", i + 1)),
            &dir.join(format!("c{i}")),
        );
    }
    relink(target, &dir.join(format!("c{n}")));
    dir.join("c1")
}

#[test]
fn p5_sec_08_a_link_that_passes_outside_and_comes_back_is_answered_alike() {
    let t = out_tree();
    let roots = Roots::new([&t.root]).unwrap();
    let probe = t.root.join("probe");
    let back = "../".repeat(40)
        + t.root
            .join("inside")
            .strip_prefix("/")
            .unwrap()
            .to_str()
            .unwrap();
    let of = |name: &str| {
        relink(&t.out.join(name).join(&back), &probe);
        answers(&roots, &probe)
    };
    let gone = of("gone");
    for name in [
        "dir",
        "dir/a",
        "dir/gone",
        "lnk",
        "lnk/../../a",
        "lnk/../../gone",
    ] {
        assert_eq!(of(name), gone, "{name}");
    }
    // And that answer is the refusal of the path as sent.
    refused_as_sent(&roots, &probe.join("x"), &[]);
    assert_eq!(roots.bound_path(&probe, None), Err(outside(&probe)));
}

#[test]
fn p5_sec_08_a_chain_of_links_out_is_answered_alike_whatever_its_length() {
    let t = out_tree();
    let roots = Roots::new([&t.root]).unwrap();
    for n in [1, 2, 31, 32, 33, 39, 40, 41, 42, 60, 73, 74, 81, 90] {
        let of = |name: &str| answers(&roots, &chain(&t.root, n, &t.out.join(name)));
        assert_eq!(of("dir"), of("gone"), "{n} links");
    }
}

#[test]
fn p5_sec_08_a_target_that_passes_the_path_limit_once_joined_is_answered_alike() {
    let t = out_tree();
    let roots = Roots::new([&t.root]).unwrap();
    symlink(t.out.join("dir"), t.root.join("away")).unwrap();
    let probe = t.root.join("probe");
    // The longest target a link may hold.
    let max = if symlink("a".repeat(1100), t.base.join("long")).is_ok() {
        4095
    } else {
        1023
    };
    let of = |name: &str| {
        let end = format!("away/../{name}");
        let padded = "inside/../".repeat((max - 8 - end.len()) / 10) + &end;
        relink(Path::new(&padded), &probe);
        answers(&roots, &probe)
    };
    assert_eq!(of("file"), of("gone"));
}

#[test]
fn p5_sec_08_past_the_link_limit_a_path_is_read_as_written() {
    let t = out_tree();
    let roots = Roots::new([&t.root]).unwrap();
    let limit = duscope_walk::CheckedDir::LINK_LIMIT;
    // As many links as the system follows, the last leading out: refused
    // there, as the system would reach it.
    let first = chain(&t.root, limit, &t.out.join("dir"));
    assert!(first.is_dir(), "the system follows {limit} links");
    refused_as_sent(&roots, &first.join("x"), &[]);
    assert_eq!(roots.bound_path(&first, None), Err(outside(&first)));
    // One more, which the system does not follow: the path as written,
    // whatever the last link leads to.
    for target in [t.out.join("dir"), t.out.join("gone"), t.root.join("inside")] {
        let first = chain(&t.root, limit + 1, &target);
        assert!(!first.is_dir(), "the system follows no more than {limit}");
        for sent in [first.clone(), first.join("x")] {
            assert_eq!(roots.bound_path(&sent, None), Ok(sent.clone()));
            assert_eq!(roots.bound_item(&sent), Ok(()));
        }
    }
}

/// The device and inode of `path`, not following a link, as
/// [`CheckedDir::ident`] gives them.
fn ident(path: &Path) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path).unwrap();
    (meta.dev(), meta.ino())
}

/// The directories a walk under `roots` may look in, by device and inode:
/// each one under a root or a root, each above one, and each of `ways`.
fn admitted(roots: &[PathBuf], ways: &[PathBuf]) -> std::collections::HashSet<(u64, u64)> {
    let mut admitted = std::collections::HashSet::new();
    for root in roots {
        admitted.extend(root.ancestors().skip(1).map(ident));
        let mut dirs = vec![root.clone()];
        while let Some(dir) = dirs.pop() {
            admitted.insert(ident(&dir));
            for entry in fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    dirs.push(entry.path());
                }
            }
        }
    }
    admitted.extend(ways.iter().map(|way| ident(way)));
    admitted
}

/// A look the walk made: the directory it looked in, by device and inode
/// and by the path it was opened at, and the name it looked at.
type Look = ((u64, u64), PathBuf, std::ffi::OsString);

/// The looks the walk makes while `f` runs.
fn looks(f: impl FnOnce()) -> Vec<Look> {
    use std::cell::RefCell;
    use std::rc::Rc;
    let seen: Rc<RefCell<Vec<Look>>> = Rc::default();
    let record = Rc::clone(&seen);
    let guard = hook::on_look(move |dir, name| {
        let look = (dir.ident().unwrap(), dir.path().to_owned(), name.to_owned());
        record.borrow_mut().push(look);
    });
    f();
    drop(guard);
    seen.take()
}

#[test]
fn p5_sec_08_every_look_is_at_a_name_in_a_directory_the_roots_admit() {
    let t = out_tree();
    let limit = duscope_walk::CheckedDir::LINK_LIMIT;
    // The root, and the same root given through a link in a directory
    // neither above it nor under it.
    fs::create_dir_all(t.base.join("home/u")).unwrap();
    symlink(&t.root, t.base.join("home/u/proj")).unwrap();
    let walked = std::cell::Cell::new(0);
    let ways = [t.base.join("home"), t.base.join("home/u")];
    for (roots, ways) in [
        (Roots::new([&t.root]).unwrap(), &[][..]),
        (Roots::new([t.base.join("home/u/proj")]).unwrap(), &ways[..]),
    ] {
        let admitted = admitted(std::slice::from_ref(&t.root), ways);
        let probe = t.root.join("probe");
        let mut sent: Vec<PathBuf> = Vec::new();
        let mut call = |path: PathBuf| {
            let seen = looks(|| {
                let _ = roots.bound_path(&path, None);
                let _ = roots.bound_item(&path);
                let _ = roots.bound_path(&path.join("x/y"), None);
                let _ = roots.bound_item(&path.join("x/y"));
            });
            walked.set(walked.get() + seen.len());
            for (dir, at, name) in seen {
                assert!(
                    admitted.contains(&dir),
                    "{}: a look at {name:?} in {}",
                    path.display(),
                    at.display()
                );
            }
            sent.push(path);
        };
        // Paths outside, named directly, in another case, and through
        // links outside, in it and in a directory above it.
        for path in [
            "out/dir/a/b",
            "out/gone",
            "OUT/DIR",
            "out/lnk/c",
            "home/u/other",
        ] {
            call(t.base.join(path));
        }
        relink(&t.out.join("dir"), &t.base.join("up"));
        call(t.base.join("up/a"));
        // A link in the root that passes outside and comes back.
        let back = "../".repeat(40)
            + t.root
                .join("inside")
                .strip_prefix("/")
                .unwrap()
                .to_str()
                .unwrap();
        for name in ["dir", "dir/a", "gone", "lnk/../../a"] {
            relink(&t.out.join(name).join(&back), &probe);
            call(probe.clone());
        }
        // Chains up to the limit and past it, and a padded target.
        for n in [1, limit, limit + 1, limit + 10] {
            call(chain(&t.root, n, &t.out.join("dir/a")));
        }
        relink(
            Path::new(&("inside/../".repeat(90) + "../out/dir/a")),
            &probe,
        );
        call(probe.clone());
        // A link in the root to a deep path outside, and to one through
        // a link there.
        relink(&t.out.join("dir/a/b/c/d/e"), &probe);
        call(probe.clone());
        relink(&t.out.join("lnk/../../a/b"), &probe);
        call(probe.clone());
        assert!(sent.len() > 10);
    }
    assert!(walked.get() > 100, "{} looks", walked.get());
}

/// A call a client makes, named, and its answer.
type Call<'a> = (&'static str, Box<dyn Fn() -> String + 'a>);

#[test]
fn p5_sec_08_a_directory_swapped_for_a_link_out_mid_walk_is_read_where_it_was() {
    use std::cell::Cell;
    use std::rc::Rc;
    let t = out_tree();
    let roots = Roots::new([&t.root]).unwrap();
    let d = t.root.join("d");
    let moved = t.root.join("d-moved");
    fs::create_dir(&d).unwrap();
    fs::create_dir(t.out.join("dir/present")).unwrap();
    let probe = t.root.join("probe");
    // `root/probe -> d/N/../../inside`. Just as the walk is to look at `N`
    // in `root/d`, `root/d` is swapped for a link to `out/dir`, where
    // `present` is and `missing` is not.
    let answer = |name: &'static str, call: &dyn Fn() -> String| {
        if fs::symlink_metadata(&moved).is_ok() {
            fs::remove_file(&d).unwrap();
            fs::rename(&moved, &d).unwrap();
        }
        relink(Path::new(&format!("d/{name}/../../inside")), &probe);
        let swapped = Rc::new(Cell::new(false));
        let guard = {
            let (swapped, d, moved, out) = (
                Rc::clone(&swapped),
                d.clone(),
                moved.clone(),
                t.out.join("dir"),
            );
            hook::on_look(move |_, looked| {
                if looked == name && !swapped.get() {
                    swapped.set(true);
                    fs::rename(&d, &moved).unwrap();
                    symlink(&out, &d).unwrap();
                }
            })
        };
        let answer = call();
        drop(guard);
        assert!(swapped.get(), "{name}: the walk looked at it");
        answer
    };
    let calls: [Call<'_>; 3] = [
        (
            "path",
            Box::new(|| format!("{:?}", roots.bound_path(&probe, None))),
        ),
        (
            "below",
            Box::new(|| format!("{:?}", roots.bound_path(&probe.join("x"), None))),
        ),
        (
            "item",
            Box::new(|| format!("{:?}", roots.bound_item(&probe.join("x")))),
        ),
    ];
    for (what, call) in &calls {
        let present = answer("present", call.as_ref());
        let missing = answer("missing", call.as_ref());
        assert_eq!(present, missing, "{what}");
    }
    // The walk read the directory it had opened, where `N` is not: the
    // path as written.
    assert_eq!(
        answer("present", calls[0].1.as_ref()),
        format!("{:?}", Ok::<_, Refusal>(probe.clone()))
    );
}

#[test]
fn p5_sec_08_a_root_given_through_a_link_is_read_in_that_spelling() {
    let env = TestEnv::new();
    let base = env.work_dir().canonicalize().unwrap();
    let real = base.join("vol/proj");
    fs::create_dir_all(real.join("inside/sub")).unwrap();
    fs::write(real.join("inside/file"), b"x").unwrap();
    fs::create_dir_all(base.join("home/u/other")).unwrap();
    let given = base.join("home/u/proj");
    symlink(&real, &given).unwrap();
    let roots = Roots::new([&given]).unwrap();
    assert_eq!(roots.paths(), std::slice::from_ref(&real));
    // Named as it was given: read where it is.
    assert_eq!(
        roots.bound_path(&given.join("inside/file"), None),
        Ok(real.join("inside/file"))
    );
    assert_eq!(roots.bound_path(&given, None), Ok(real.clone()));
    assert_eq!(roots.bound_item(&given.join("inside/file")), Ok(()));
    // A link in the root written in that spelling.
    symlink(given.join("inside/sub"), real.join("alias")).unwrap();
    assert_eq!(
        roots.bound_path(&real.join("alias/x"), None),
        Ok(real.join("inside/sub/x"))
    );
    // The way leads to the root, and to nothing beside it.
    let marks = [real.display().to_string()];
    let marks: Vec<&str> = marks.iter().map(String::as_str).collect();
    for sent in [
        base.join("home/u"),
        base.join("home/u/other"),
        base.join("home/u/other/x"),
        base.join("home/gone"),
    ] {
        refused_as_sent(&roots, &sent, &marks);
    }
    // Given where it is, the link's spelling lies outside.
    let canonical = Roots::new([&real]).unwrap();
    refused_as_sent(&canonical, &given.join("inside/file"), &marks);
    // Given in another case, where the volume folds it: the way is the
    // volume's spelling.
    if folds_case(&base) {
        let roots = Roots::new([base.join("HOME/U/PROJ")]).unwrap();
        assert_eq!(
            roots.bound_path(&given.join("inside/file"), None),
            Ok(real.join("inside/file"))
        );
        assert_eq!(
            roots.bound_path(&base.join("Home/u/Proj/inside"), None),
            Ok(real.join("inside"))
        );
    }
}

#[test]
fn p5_sec_08_a_directory_above_a_root_may_be_named_in_another_case_or_form() {
    let env = TestEnv::new();
    let base = env.work_dir().canonicalize().unwrap();
    // Stored decomposed, as a Mac's keyboard need not type it.
    let root = base.join("Cafe\u{301}/Proj");
    fs::create_dir_all(root.join("inside")).unwrap();
    fs::write(root.join("inside/file"), b"x").unwrap();
    let roots = Roots::new([&root]).unwrap();
    for sent in [
        base.join("Caf\u{e9}/Proj/inside/file"),
        base.join("CAFE\u{301}/Proj/inside/file"),
        base.join("Cafe\u{301}/PROJ/inside/file"),
    ] {
        if fs::symlink_metadata(&sent).is_ok() {
            // The volume's spelling, which the saved scans hold.
            assert_eq!(
                roots.bound_path(&sent, None),
                Ok(root.join("inside/file")),
                "{}",
                sent.display()
            );
            assert_eq!(roots.bound_item(&sent), Ok(()));
        } else {
            refused_as_sent(&roots, &sent, &[]);
        }
    }
}

#[test]
fn p5_sec_08_paths_answered_by_the_first_round_and_refused_now() {
    let tree = Tree::new();
    let roots = tree.roots();
    let base = &tree.base;
    let marks = [
        tree.path("root").display().to_string(),
        tree.path("elsewhere").display().to_string(),
    ];
    let marks: Vec<&str> = marks.iter().map(String::as_str).collect();
    // A root named through a link it was not given by...
    fs::create_dir_all(base.join("home")).unwrap();
    symlink(tree.path("root"), base.join("home/proj")).unwrap();
    refused_as_sent(&roots, &base.join("home/proj/inside/file"), &marks);
    // ... read once it is given in that spelling as well.
    let both = Roots::new([tree.path("root"), base.join("home/proj")]).unwrap();
    assert_eq!(both.paths(), [tree.path("root")]);
    assert_eq!(
        both.bound_path(&base.join("home/proj/inside/file"), None),
        Ok(tree.path("root/inside/file"))
    );
    // A link outside the roots that leads in...
    symlink(tree.path("root/inside"), tree.path("elsewhere/in")).unwrap();
    refused_as_sent(&roots, &tree.path("elsewhere/in/file"), &marks);
    // ... unless it lies directly in a directory above a root.
    symlink(tree.path("root/inside"), base.join("in")).unwrap();
    assert_eq!(
        roots.bound_path(&base.join("in/file"), None),
        Ok(tree.path("root/inside/file"))
    );
    // A link in a root that goes out and comes back in: to a directory
    // outside that links back (`npm link`), or by `..`.
    symlink(tree.path("elsewhere/in"), tree.path("root/npm")).unwrap();
    symlink("../elsewhere/../root/inside", tree.path("root/dots")).unwrap();
    for sent in ["root/npm", "root/npm/file", "root/dots", "root/dots/file"] {
        assert_eq!(
            roots.bound_path(&tree.path(sent), None),
            Err(outside(&tree.path(sent)))
        );
    }
    refused_as_sent(&roots, &tree.path("root/npm/file"), &marks);
    refused_as_sent(&roots, &tree.path("root/dots/file"), &marks);
}

#[test]
fn p5_sec_08_a_walk_looks_a_few_times_per_part() {
    let tree = Tree::new();
    let roots = tree.roots();
    let deep = (0..300).fold(tree.path("root/inside"), |path, _| path.join("d"));
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("file"), b"x").unwrap();
    // Down and back up by a link's `..`, 300 levels.
    symlink("../".repeat(300) + "file", deep.join("up")).unwrap();
    for sent in [deep.join("file"), deep.join("gone/x/y"), deep.join("up")] {
        let parts = sent.components().count() + 300;
        let seen = looks(|| {
            roots.bound_path(&sent, None).unwrap();
        });
        assert!(seen.len() >= 300, "{} looks: it walked", seen.len());
        assert!(
            seen.len() <= 3 * parts,
            "{} looks for {parts} parts",
            seen.len()
        );
    }
}

// The walk goes up only to the directory it came by. Here the directory it
// stands in moves within the root, as a confined client may have it moved.
#[test]
fn p5_sec_08_r2_a_directory_moved_up_mid_walk_does_not_lead_the_walk_out() {
    use std::cell::Cell;
    use std::rc::Rc;
    let t = out_tree();
    let roots = Roots::new([&t.root]).unwrap();
    let (d, moved) = (t.root.join("1/2/3/d"), t.root.join("d-moved"));
    fs::create_dir_all(&d).unwrap();
    let probe = t.root.join("probe");
    // `probe -> 1/2/3/d/../../out/NAME`: by name that is `root/1/2/out/NAME`. Just as the walk is to go up
    // from `d`, `d` is moved to `root/d-moved`, from which `../..` is the root's parent, where `out` lies.
    let answer = |name: &str| {
        if fs::symlink_metadata(&moved).is_ok() {
            fs::rename(&moved, &d).unwrap();
        }
        relink(Path::new(&format!("1/2/3/d/../../out/{name}")), &probe);
        let done = Rc::new(Cell::new(false));
        let outside = Rc::new(Cell::new(0));
        let guard = {
            let (done, outside, d, moved) = (
                Rc::clone(&done),
                Rc::clone(&outside),
                d.clone(),
                moved.clone(),
            );
            let out = ident(&t.out);
            hook::on_look(move |dir, looked| {
                if looked == ".." && !done.get() {
                    done.set(true);
                    fs::rename(&d, &moved).unwrap();
                }
                if dir.ident().unwrap() == out {
                    outside.set(outside.get() + 1);
                }
            })
        };
        let answer = format!("{:?}", roots.bound_path(&probe, None));
        drop(guard);
        assert!(done.get(), "the walk went up");
        (answer, outside.get())
    };
    let there = answer("dir");
    let gone = answer("gone");
    eprintln!("there: {there:?}\ngone:  {gone:?}");
    assert_eq!(there, gone);
    assert_eq!(there.1, 0, "a look in `out`");
}

#[test]
fn p5_sec_08_r2_the_path_read_is_spelled_byte_for_byte() {
    let tree = Tree::new();
    let roots = tree.roots();
    let root = tree.path("root").display().to_string();
    for (sent, read) in [
        ("inside/file", "inside/file"),
        ("inside//gone/./deeper", "inside/gone/deeper"),
        ("inside/./file/", "inside/file"),
        // A part that is not there, below a link inside the root.
        ("inside_link/gone/deeper", "inside/gone/deeper"),
    ] {
        let answer = roots
            .bound_path(Path::new(&format!("{root}//{sent}")), None)
            .unwrap();
        assert_eq!(
            answer.as_os_str(),
            format!("{root}/{read}").as_str(),
            "{sent}"
        );
    }
}

#[test]
fn p5_sec_08_r2_a_directory_gone_between_its_lookup_and_its_opening_is_read_as_written() {
    use std::cell::Cell;
    use std::rc::Rc;
    let tree = Tree::new();
    let roots = tree.roots();
    let d = tree.path("root/d");
    fs::create_dir_all(&d).unwrap();
    let looks = Rc::new(Cell::new(0));
    let guard = {
        let (looks, d) = (Rc::clone(&looks), d.clone());
        hook::on_look(move |_, name| {
            if name == "d" {
                looks.set(looks.get() + 1);
                if looks.get() == 2 {
                    fs::remove_dir(&d).unwrap();
                }
            }
        })
    };
    assert_eq!(roots.bound_path(&d.join("x"), None), Ok(d.join("x")));
    drop(guard);
    assert_eq!(looks.get(), 2, "looked at, then opened");
}

#[test]
fn p5_sec_08_r2_nothing_is_looked_at_below_a_missing_part() {
    let tree = Tree::new();
    let roots = tree.roots();
    let gone = tree.path("root/inside/gone");
    let near = looks(|| drop(roots.bound_path(&gone, None))).len();
    let far = looks(|| drop(roots.bound_path(&gone.join("x/".repeat(1000)), None))).len();
    assert_eq!(far, near);
}

#[test]
fn p5_sec_08_r2_a_path_below_a_file_or_an_empty_link_is_read_as_written() {
    let tree = Tree::new();
    let roots = tree.roots();
    let root = tree.path("root");
    // Below a file, `inside_link` is not the link beside the file.
    fs::write(root.join("file"), b"x").unwrap();
    let below = root.join("file/inside_link");
    assert_eq!(roots.bound_path(&below, None), Ok(below));
    // A link to the file, with a part below it: the link as written.
    symlink("file", root.join("tofile")).unwrap();
    let below = root.join("tofile/x");
    assert_eq!(roots.bound_path(&below, None), Ok(below));
    // macOS makes a link with an empty target, which leads nowhere; Linux
    // makes none.
    let empty = root.join("empty");
    let made = symlink("", &empty).is_ok();
    assert_eq!(made, cfg!(target_os = "macos"));
    assert_eq!(roots.bound_path(&empty, None), Ok(empty));
}

#[test]
fn p5_mcp_06_a_root_under_another_is_dropped_and_still_never_removed() {
    let tree = Tree::new();
    let root = tree.path("root");
    let inside = tree.path("root/inside");
    // Given either way round, and through a link to it.
    for given in [
        vec![inside.clone(), root.clone()],
        vec![root.clone(), inside.clone()],
        vec![root.clone(), tree.path("root/inside_link")],
    ] {
        let roots = Roots::new(&given).unwrap();
        assert_eq!(roots.paths(), std::slice::from_ref(&root), "{given:?}");
        // A call without a path reads the outer root.
        assert_eq!(roots.default_path(), Some(root.as_path()), "{given:?}");
        // A scan above both is read at the outer root alone.
        assert_eq!(
            roots.visibility(&tree.base),
            Visibility::Above(vec![root.clone()]),
            "{given:?}"
        );
        // What either holds passes, as it did.
        assert_eq!(
            roots.bound_path(&tree.path("root/inside/file"), None),
            Ok(tree.path("root/inside/file"))
        );
        // A root as given is never one a client may remove.
        let refusal = roots.bound_item(&inside).unwrap_err();
        assert!(refusal.message.contains("one of the roots"), "{refusal}");
        roots.bound_item(&tree.path("root/inside/file")).unwrap();
    }
    // Roots side by side are both kept, and a call names one.
    let both = Roots::new([tree.path("root"), tree.path("elsewhere")]).unwrap();
    assert_eq!(both.paths().len(), 2);
    assert_eq!(both.default_path(), None);
}

#[test]
fn p5_mcp_06_a_link_in_a_root_binds_as_the_entry_and_is_never_read() {
    let tree = Tree::new();
    let roots = tree.roots();
    let root = tree.path("root");
    let link = tree.path("root/outside_link");
    let elsewhere = ident(&tree.path("elsewhere"));
    // The link itself, where it lies: one look, at its name in the root,
    // and none at where it leads.
    let mut bound = None;
    let seen = looks(|| bound = Some(roots.bound_entry(&link, None)));
    assert_eq!(bound, Some(Ok(link.clone())));
    let names: Vec<&std::ffi::OsStr> = seen
        .iter()
        .filter(|(_, dir, _)| dir.as_path() == root)
        .map(|(_, _, name)| name.as_os_str())
        .collect();
    assert_eq!(names, ["outside_link"], "{seen:?}");
    assert!(seen.iter().all(|(dir, ..)| *dir != elsewhere), "{seen:?}");
    assert!(
        seen.iter()
            .all(|(_, dir, _)| dir.starts_with(&root) || root.starts_with(dir))
    );
    // As bound_path, which follows it, refuses it.
    refused(roots.bound_path(&link, None));
    // So is a link out that leads nowhere, or back in.
    let probe = tree.path("root/probe");
    for target in [
        tree.path("elsewhere/gone"),
        PathBuf::from("../elsewhere/secret"),
        tree.path("root/inside/file"),
        PathBuf::from("probe"),
    ] {
        let _ = fs::remove_file(&probe);
        symlink(&target, &probe).unwrap();
        let seen = looks(|| bound = Some(roots.bound_entry(&probe, None)));
        assert_eq!(bound, Some(Ok(probe.clone())), "{}", target.display());
        let at_probe = seen
            .iter()
            .filter(|(_, dir, name)| dir.as_path() == root && name == "probe")
            .count();
        assert_eq!(at_probe, 1, "{seen:?}");
        assert!(seen.iter().all(|(dir, ..)| *dir != elsewhere), "{seen:?}");
    }
    // Relative to a scan's root, and in a directory under the root.
    assert_eq!(
        roots.bound_entry(Path::new("outside_link"), Some(&root)),
        Ok(link.clone())
    );
    symlink(tree.path("elsewhere/secret"), tree.path("root/inside/out")).unwrap();
    assert_eq!(
        roots.bound_entry(&tree.path("root/inside/out"), None),
        Ok(tree.path("root/inside/out"))
    );
    // A link before the last part is followed, and refused where it leads
    // out, with the same refusal as bound_path's.
    for below in ["root/outside_link/secret", "root/outside_link/gone"] {
        let path = tree.path(below);
        assert_eq!(
            roots.bound_entry(&path, None),
            roots.bound_path(&path, None)
        );
        refused(roots.bound_entry(&path, None));
    }
    // What is not a link binds as bound_path binds it.
    for path in [
        "root",
        "root/inside",
        "root/inside/file",
        "root/inside/gone",
    ] {
        let path = tree.path(path);
        assert_eq!(
            roots.bound_entry(&path, None),
            roots.bound_path(&path, None)
        );
    }
    refused(roots.bound_entry(&tree.path("elsewhere/secret"), None));
    refused(roots.bound_entry(&tree.path("root/inside/../../elsewhere"), None));
}

#[test]
fn p5_mcp_06_a_link_outside_every_root_is_followed_as_before() {
    let tree = Tree::new();
    let base = &tree.base;
    // A link directly in a directory above a root, and one on the way to a
    // root as given, lie under no root: each is followed, as bound_path
    // follows it, to the root or into it.
    symlink(tree.path("root/inside"), base.join("in")).unwrap();
    fs::create_dir_all(base.join("home")).unwrap();
    symlink(tree.path("root"), base.join("home/proj")).unwrap();
    let roots = Roots::new([tree.path("root"), base.join("home/proj")]).unwrap();
    assert_eq!(
        roots.bound_entry(&base.join("in"), None),
        Ok(tree.path("root/inside"))
    );
    assert_eq!(
        roots.bound_entry(&base.join("home/proj"), None),
        Ok(tree.path("root"))
    );
    // A link outside the roots that leads in is refused.
    symlink(tree.path("root/inside"), tree.path("elsewhere/in")).unwrap();
    refused(roots.bound_entry(&tree.path("elsewhere/in"), None));
}

#[test]
fn p5_mcp_06_a_link_named_in_another_case_binds_in_the_stored_spelling() {
    let tree = Tree::new();
    if !folds_case(&tree.base) {
        eprintln!("skipped: this volume compares names with their case");
        return;
    }
    let roots = tree.roots();
    assert_eq!(
        roots.bound_entry(&tree.path("root/OUTSIDE_LINK"), None),
        Ok(tree.path("root/outside_link"))
    );
}
