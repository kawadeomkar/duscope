//! P5-SEC-01: two writes a symbolic link planted by someone else turned
//! onto another of the user's files, since v0.2.0. Each test plants the
//! link as that person would and runs the binary.
//!
//! - `export -o FILE` writes the export to `.FILE.<pid>.part` beside the
//!   file first. It opened that name with `File::create`, which follows a
//!   link there, and the name is guessable, so in a directory others may
//!   write (`/tmp`) a link planted at it had the export overwrite the file
//!   it led to.
//! - `agent --skill`, a command made to run in a project folder, made its
//!   folders with `create_dir_all`, which goes through a linked `.claude`
//!   or `.agents` (or any folder below them), and wrote each file to
//!   `<file>.tmp-<pid>` with `fs::write`, which follows a link there. A
//!   folder someone else prepared (a cloned repository) can hold such
//!   links: the skill's text then overwrote any file the user may write,
//!   or its files were made wherever a link led, and the command exited 0.
//!
//! P5-SEC-09: the `-o FILE` of every other verb, since v0.2.0. It opened
//! FILE with `File::create`, which follows a symbolic link there and writes
//! through a hard link, so a link planted at FILE in a directory others may
//! write had the output overwrite the file it led to. `export` and `render`
//! replaced FILE through their temporary file, but chose that by a stat of
//! the path and then opened it again, so a link swapped in between was
//! written through, and their new file lost a private file's mode. Every
//! verb now writes FILE through one writer: FILE opened without waiting,
//! neither made nor emptied, and only a FIFO or a character device written
//! through that open; a regular file, or nothing, replaced through a
//! temporary file whose name carries random digits, with the regular file's
//! permission bits when it is the user's own, past the umask only when FILE
//! itself is that file, under its only name, in a folder that is not
//! shared. The names of the process's own descriptors (`/dev/stdout`,
//! `/dev/fd/N`) are written through, whatever they reach, when the process
//! was started with that descriptor; a block device or a raw disk is
//! refused, and so is another user's FIFO or file through a link at FILE,
//! wherever it leads, or named in a shared sticky folder: a FIFO whoever
//! owns the folder, a file unless the folder's owner owns it, as Linux's
//! `protected_regular` refused it when FILE was opened with `O_CREAT`; and
//! so is a character device that FILE, in a shared sticky folder, reaches
//! but is not itself, a terminal through anyone's link there
//! (`tests/pty/planted_links.rs`).

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use duscope_testkit::{TestEnv, duscope_bin};
use serde_json::Value;

/// What the victim of each test holds, before and, for the test to pass,
/// after.
const MINE: &[u8] = b"another file of the user's";

/// A file of the user's outside the folders the command writes to.
fn victim(env: &TestEnv) -> PathBuf {
    let victim = env.tmp_dir().join("victim");
    fs::write(&victim, MINE).unwrap();
    victim
}

/// The error object of a failed command run with `--json`, after checking
/// the exit code.
fn failure(out: &Output, exit: i32) -> Value {
    assert_eq!(
        out.status.code(),
        Some(exit),
        "stdout {} stderr {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let envelope: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(envelope["ok"], false);
    envelope["error"].clone()
}

/// The skill's files found under `dir`, links not followed.
fn skill_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return found;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        let meta = fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            found.extend(skill_files(&path));
        } else if meta.is_file() {
            found.push(path);
        }
    }
    found
}

#[test]
fn p5_sec_01_an_export_never_writes_through_a_link_at_its_temporary_name() {
    let env = TestEnv::new();
    let tree = env.tmp_dir().join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("sub/file.bin"), vec![b'x'; 10_000]).unwrap();
    let saved = env
        .cmd()
        .args(["scan", tree.to_str().unwrap(), "--save", "--json"])
        .output()
        .unwrap();
    assert!(saved.status.success());
    let shared = env.tmp_dir().join("shared");
    fs::create_dir_all(&shared).unwrap();
    let victim = victim(&env);
    // The shell plants the link at the name the export took before
    // P5-SEC-09, `.out.json.<pid>.part` of its own pid, then becomes
    // duscope, which keeps that pid. The name now carries random digits as
    // well, so the link is never met: the export is written, and the link
    // and the file it leads to are left as they were.
    let out = env
        .command("/bin/sh")
        .arg("-c")
        .arg(
            "ln -s \"$1\" \"$2/.out.json.$$.part\" && \
             exec \"$0\" export \"$3\" --format ncdu -o \"$2/out.json\"",
        )
        .arg(duscope_bin())
        .arg(&victim)
        .arg(&shared)
        .arg(&tree)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        fs::read(&victim).unwrap(),
        MINE,
        "the export wrote through the link: {stderr}"
    );
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    let written = fs::symlink_metadata(shared.join("out.json")).unwrap();
    assert!(written.is_file(), "{written:?}");
    let text = fs::read_to_string(shared.join("out.json")).unwrap();
    assert!(text.starts_with("[1,"), "{text}");
    // The planted link, the one link in the folder, still leads to the
    // victim.
    let links: Vec<PathBuf> = fs::read_dir(&shared)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| fs::symlink_metadata(path).unwrap().is_symlink())
        .collect();
    assert_eq!(links.len(), 1, "{links:?}");
    let name = links[0].file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with(".out.json.") && Path::new(&name).extension().is_some_and(|e| e == "part"),
        "{name}"
    );
    assert_eq!(fs::read_link(&links[0]).unwrap(), victim);
}

/// `duscope agent --skill --json ARGS` run in `cwd`.
fn skill(env: &TestEnv, cwd: &Path, args: &[&str]) -> Output {
    env.cmd()
        .current_dir(cwd)
        .args(["agent", "--skill", "--json"])
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn p5_sec_01_agent_skill_never_writes_through_a_linked_folder() {
    let env = TestEnv::new();
    // Each folder the skill's files go in, below the folder given.
    for (n, linked) in [
        ".claude",
        ".agents",
        ".claude/skills",
        ".agents/skills/duscope",
        ".claude/skills/duscope/references",
    ]
    .into_iter()
    .enumerate()
    {
        let project = env.work_dir().join(format!("project-{n}"));
        let elsewhere = env.tmp_dir().join(format!("elsewhere-{n}"));
        fs::create_dir_all(project.join(linked).parent().unwrap()).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        symlink(&elsewhere, project.join(linked)).unwrap();
        let out = skill(&env, &project, &[]);
        let written = skill_files(&elsewhere);
        assert!(written.is_empty(), "{linked}: wrote {written:?}");
        let error = failure(&out, 1);
        assert_eq!(error["code"], "refused_path", "{linked}: {error}");
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains(&project.join(linked).display().to_string()),
            "{linked}: {message}"
        );
        // Refused before anything was written, the other folder included.
        assert_eq!(skill_files(&project), Vec::<PathBuf>::new(), "{linked}");
        // --force replaces a skill, never a link.
        let out = skill(&env, &project, &["--force"]);
        assert_eq!(failure(&out, 1)["code"], "refused_path", "{linked}");
        assert!(skill_files(&elsewhere).is_empty(), "{linked}");
    }
}

#[test]
fn p5_sec_01_agent_skill_never_writes_through_a_link_at_its_temporary_name() {
    let env = TestEnv::new();
    for (n, file) in [
        ".agents/skills/duscope/SKILL.md",
        ".agents/skills/duscope/references/sql.md",
        ".claude/skills/duscope/SKILL.md",
        ".claude/skills/duscope/references/sql.md",
    ]
    .into_iter()
    .enumerate()
    {
        let project = env.work_dir().join(format!("project-{n}"));
        fs::create_dir_all(project.join(file).parent().unwrap()).unwrap();
        let victim = victim(&env);
        // The shell plants the link at the temporary name of the file, its
        // own pid's, then becomes duscope, which keeps that pid.
        let out = env
            .command("/bin/sh")
            .arg("-c")
            .arg("ln -s \"$1\" \"$2.tmp-$$\" && exec \"$0\" agent --skill --json")
            .arg(duscope_bin())
            .arg(&victim)
            .arg(file)
            .current_dir(&project)
            .output()
            .unwrap();
        assert_eq!(
            fs::read(&victim).unwrap(),
            MINE,
            "{file}: the skill was written through the link: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let target = fs::symlink_metadata(project.join(file));
        assert!(
            target.is_err() || target.is_ok_and(|m| m.is_file()),
            "{file} is the planted link"
        );
        // The error names the temporary file, whose name was taken.
        let error = failure(&out, 1);
        assert_eq!(error["code"], "io_error", "{file}: {error}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(&format!("{file}.tmp-")), "{message}");
    }
}

#[test]
fn p5_sec_01_agent_skill_refuses_a_link_at_a_skill_file() {
    let env = TestEnv::new();
    let victim = victim(&env);
    for (n, file) in [
        ".claude/skills/duscope/SKILL.md",
        ".agents/skills/duscope/references/sql.md",
    ]
    .into_iter()
    .enumerate()
    {
        let project = env.work_dir().join(format!("project-{n}"));
        let target = project.join(file);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        symlink(&victim, &target).unwrap();
        for args in [&[][..], &["--force"][..]] {
            let out = skill(&env, &project, args);
            let error = failure(&out, 1);
            assert_eq!(error["code"], "refused_path", "{file} {args:?}: {error}");
            let message = error["message"].as_str().unwrap();
            assert!(message.contains(&target.display().to_string()), "{message}");
            assert_eq!(fs::read(&victim).unwrap(), MINE, "{file} {args:?}");
            assert_eq!(fs::read_link(&target).unwrap(), victim, "{file} {args:?}");
            assert_eq!(skill_files(&project), Vec::<PathBuf>::new(), "{file}");
        }
    }
}

/// A tree of a folder holding a file, saved in the test's index directory
/// for the verbs to answer from.
fn saved_tree(env: &TestEnv) -> PathBuf {
    let tree = env.tmp_dir().join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("sub/file.bin"), vec![b'x'; 10_000]).unwrap();
    let saved = env
        .cmd()
        .args(["scan", tree.to_str().unwrap(), "--save", "--json"])
        .output()
        .unwrap();
    assert!(
        saved.status.success(),
        "{}",
        String::from_utf8_lossy(&saved.stderr)
    );
    tree
}

/// A folder others may write too, where the `-o` file goes.
fn shared(env: &TestEnv) -> PathBuf {
    let shared = env.tmp_dir().join("shared");
    fs::create_dir_all(&shared).unwrap();
    shared
}

/// duscope `args`, run with `-o file`.
fn to_file(env: &TestEnv, args: &[&str], file: &Path) -> Output {
    env.cmd().args(args).arg("-o").arg(file).output().unwrap()
}

/// Checks that `out`, of the run `what` names, exited 0.
fn succeeded(out: &Output, what: &str) {
    assert!(
        out.status.success(),
        "{what}: exit {:?}, stdout {} stderr {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The permission bits of `path`.
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

/// The names in `dir` that are a temporary file of an `-o` write
/// (`.<name>.<pid>.<digits>.part`).
fn temporary_files(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| {
            name.starts_with('.') && Path::new(name).extension().is_some_and(|e| e == "part")
        })
        .collect()
}

/// The link someone else plants at the `-o` file.
#[derive(Clone, Copy, Debug)]
enum Planted {
    Symbolic,
    Hard,
}

/// Runs duscope with `args` and `-o FILE`, FILE `name` in the shared
/// folder and a symbolic link to the victim, then a hard link to it, and
/// checks each time that the victim is as it was (its bytes, its inode, its
/// time and its one name) and that FILE is now a regular file of its own,
/// holding what `holds` takes for the output.
fn never_through_a_link(env: &TestEnv, args: &[&str], name: &str, holds: impl Fn(&str) -> bool) {
    let shared = shared(env);
    let file = shared.join(name);
    for planted in [Planted::Symbolic, Planted::Hard] {
        let what = format!("{args:?} -o a {planted:?} link to the victim");
        let victim = victim(env);
        let before = fs::metadata(&victim).unwrap();
        if fs::symlink_metadata(&file).is_ok() {
            fs::remove_file(&file).unwrap();
        }
        match planted {
            Planted::Symbolic => symlink(&victim, &file).unwrap(),
            Planted::Hard => fs::hard_link(&victim, &file).unwrap(),
        }
        succeeded(&to_file(env, args, &file), &what);
        assert_eq!(fs::read(&victim).unwrap(), MINE, "{what}: written through");
        let after = fs::metadata(&victim).unwrap();
        assert_eq!(
            (after.ino(), after.nlink(), after.modified().unwrap()),
            (before.ino(), 1, before.modified().unwrap()),
            "{what}"
        );
        let written = fs::symlink_metadata(&file).unwrap();
        assert!(written.is_file(), "{what}: {written:?}");
        assert_ne!(written.ino(), before.ino(), "{what}");
        let text = String::from_utf8_lossy(&fs::read(&file).unwrap()).into_owned();
        assert!(holds(&text), "{what}: {text}");
        assert_eq!(temporary_files(&shared), Vec::<String>::new(), "{what}");
    }
}

#[test]
fn p5_sec_09_a_list_verbs_json_never_goes_through_a_link_at_its_file() {
    let env = TestEnv::new();
    let tree = saved_tree(&env);
    never_through_a_link(
        &env,
        &["top", tree.to_str().unwrap(), "--json"],
        "top.json",
        |text| text.starts_with("{\"ok\":true"),
    );
}

#[test]
fn p5_sec_09_plain_records_never_go_through_a_link_at_their_file() {
    let env = TestEnv::new();
    let tree = saved_tree(&env);
    let path = tree.to_str().unwrap();
    never_through_a_link(&env, &["top", path, "--plain"], "top.tsv", |text| {
        text.contains(&format!("\tdir\t{path}/sub\n"))
    });
}

#[test]
fn p5_sec_09_schema_never_goes_through_a_link_at_its_file() {
    let env = TestEnv::new();
    // The layout for people, written as bytes.
    never_through_a_link(
        &env,
        &["schema", "--format", "table"],
        "schema.txt",
        |text| text.contains("index_version"),
    );
}

#[test]
fn p5_sec_09_a_scans_treemap_never_goes_through_a_link_at_its_file() {
    let env = TestEnv::new();
    let tree = saved_tree(&env);
    never_through_a_link(
        &env,
        &["scan", tree.to_str().unwrap(), "--treemap", "always"],
        "map.txt",
        |text| text.contains("sub"),
    );
}

#[test]
fn p5_sec_09_an_export_never_goes_through_a_link_at_its_file() {
    let env = TestEnv::new();
    let tree = saved_tree(&env);
    never_through_a_link(
        &env,
        &["export", tree.to_str().unwrap(), "--format", "ncdu"],
        "tree.json",
        |text| text.starts_with("[1,"),
    );
}

#[test]
fn p5_sec_09_a_render_never_goes_through_a_link_at_its_file() {
    let env = TestEnv::new();
    let tree = saved_tree(&env);
    never_through_a_link(
        &env,
        &["render", tree.to_str().unwrap(), "--format", "svg"],
        "tree.svg",
        |text| text.contains("<svg"),
    );
}

/// Makes a FIFO at `path`.
fn mkfifo(env: &TestEnv, path: &Path) {
    let made = env.command("mkfifo").arg(path).status().unwrap();
    assert!(made.success(), "mkfifo {}", path.display());
}

/// Reads the FIFO `fifo` to its end, on a thread of its own.
fn read_fifo(fifo: &Path) -> thread::JoinHandle<Vec<u8>> {
    let fifo = fifo.to_owned();
    thread::spawn(move || fs::read(fifo).unwrap())
}

/// What `reader` read from `fifo`. A reader no writer came for waits in its
/// open: an open for reading and writing, which never waits, and its close
/// let it read to the end.
fn fifo_read(reader: thread::JoinHandle<Vec<u8>>, fifo: &Path) -> Vec<u8> {
    while !reader.is_finished() {
        drop(
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(fifo)
                .unwrap(),
        );
        thread::sleep(Duration::from_millis(10));
    }
    reader.join().unwrap()
}

#[test]
fn p5_sec_09_a_fifo_a_device_and_stdout_are_still_written_directly() {
    let env = TestEnv::new();
    let tree = saved_tree(&env);
    let path = tree.to_str().unwrap();
    let shared = shared(&env);
    let mut runs = 0;
    for (args, start) in [
        (&["top", path, "--json"][..], "{\"ok\":true"),
        (&["export", path, "--format", "ncdu"][..], "[1,"),
    ] {
        // A FIFO with a reader, by its name and through a link, which
        // stays. A FIFO of its own for each run, so that nothing has read
        // it before: a FIFO read before can still have that reader after
        // its close, in a child that another test forked and that has not
        // started its program yet (`TestEnv::command`'s are forked). An
        // open that reaches that reader writes where nobody reads, or
        // fails with EPIPE.
        for linked in [false, true] {
            runs += 1;
            let fifo = shared.join(format!("pipe-{runs}"));
            mkfifo(&env, &fifo);
            let file = if linked {
                let link = shared.join(format!("linked-{runs}"));
                symlink(&fifo, &link).unwrap();
                link
            } else {
                fifo.clone()
            };
            let what = format!("{args:?} -o {}", file.display());
            let reader = read_fifo(&fifo);
            let out = to_file(&env, args, &file);
            let read = String::from_utf8_lossy(&fifo_read(reader, &fifo)).into_owned();
            succeeded(&out, &what);
            assert!(read.starts_with(start), "{what}: {read}");
            assert!(
                fs::symlink_metadata(&fifo).unwrap().file_type().is_fifo(),
                "{what}"
            );
            assert_eq!(
                fs::symlink_metadata(&file).unwrap().is_symlink(),
                linked,
                "{what}"
            );
            assert_eq!(temporary_files(&shared), Vec::<String>::new(), "{what}");
        }
        // A device.
        let what = format!("{args:?} -o /dev/null");
        let out = to_file(&env, args, Path::new("/dev/null"));
        succeeded(&out, &what);
        assert!(out.stdout.is_empty(), "{what}");
        // Stdout, a pipe here.
        let what = format!("{args:?} -o /dev/stdout");
        let out = to_file(&env, args, Path::new("/dev/stdout"));
        succeeded(&out, &what);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.starts_with(start), "{what}: {stdout}");
    }
}

#[test]
fn p5_sec_09_a_files_permission_bits_are_kept_and_a_new_file_has_the_usual_mode() {
    let env = TestEnv::new();
    let tree = saved_tree(&env);
    let path = tree.to_str().unwrap();
    let shared = shared(&env);
    // A new file's mode: 0666 less the umask.
    let reference = shared.join("reference");
    File::create(&reference).unwrap();
    let usual = mode(&reference);
    for args in [
        &["top", path, "--json"][..],
        &["export", path, "--format", "ncdu"],
    ] {
        let new = shared.join("new");
        if new.exists() {
            fs::remove_file(&new).unwrap();
        }
        succeeded(&to_file(&env, args, &new), &format!("{args:?}"));
        assert_eq!(mode(&new), usual, "{args:?}: a new file");
        // Private, readable by the group, writable by the group.
        for bits in [0o600, 0o640, 0o664] {
            let what = format!("{args:?} -o a {bits:o} file");
            let file = shared.join(format!("{bits:o}"));
            fs::write(&file, b"before").unwrap();
            fs::set_permissions(&file, Permissions::from_mode(bits)).unwrap();
            succeeded(&to_file(&env, args, &file), &what);
            assert_ne!(fs::read(&file).unwrap(), b"before", "{what}");
            assert_eq!(mode(&file), bits, "{what}");
        }
    }
}

/// What the file a run's descriptor is handed to holds first, where the
/// shell's redirect appends (`>> file`).
const LINE: &str = "a line the redirect appends to\n";

/// `file`, emptied (`> file`) or holding [`LINE`] and opened to append to
/// it (`>> file`), for a run's stdout or stderr.
fn redirected(file: &Path, appended: bool) -> Stdio {
    if appended {
        fs::write(file, LINE).unwrap();
        Stdio::from(OpenOptions::new().append(true).open(file).unwrap())
    } else {
        Stdio::from(File::create(file).unwrap())
    }
}

/// What `file` holds after the run `what`, which must have exited 0; the
/// output is in `file`, so its text is in the message.
fn handed(out: &Output, file: &Path, what: &str) -> String {
    let text = String::from_utf8_lossy(&fs::read(file).unwrap()).into_owned();
    assert!(
        out.status.success(),
        "{what}: exit {:?}, file {text} stdout {} stderr {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    text
}

#[test]
fn p5_sec_09_the_names_of_a_descriptor_write_through_it_onto_a_file() {
    let env = TestEnv::new();
    let tree = saved_tree(&env);
    let path = tree.to_str().unwrap();
    let file = env.tmp_dir().join("redirected");
    for (args, start) in [
        (&["top", path, "--json"][..], "{\"ok\":true"),
        (&["schema", "--format", "table"], "-- duscope index schema"),
        (&["scan", path, "--treemap", "always"], "┌─ sub"),
        (&["export", path, "--format", "ncdu"], "[1,"),
        (&["render", path, "--format", "svg"], "<?xml"),
    ] {
        for appended in [false, true] {
            let (before, redirect) = if appended { (LINE, ">>") } else { ("", ">") };
            // Stdout on a file, `> file` or `>> file`: nothing else goes
            // to stdout, so the file is what was there and the output.
            let what = format!("{args:?} -o /dev/stdout {redirect} file");
            let out = env
                .cmd()
                .args(args)
                .args(["-o", "/dev/stdout"])
                .stdout(redirected(&file, appended))
                .output()
                .unwrap();
            let text = handed(&out, &file, &what);
            let output = text.strip_prefix(before).unwrap_or_default();
            assert!(output.starts_with(start), "{what}: {text}");
            // Stderr on a file, appended to whether or not it held a line:
            // the run's own lines (its footer) go there too, and on Linux
            // `/dev/stderr` opens the file anew, so only an appending
            // redirect keeps every line and the output whole.
            let what = format!("{args:?} -o /dev/stderr 2>> file");
            fs::write(&file, before).unwrap();
            let out = env
                .cmd()
                .args(args)
                .args(["-o", "/dev/stderr"])
                .stderr(Stdio::from(
                    OpenOptions::new().append(true).open(&file).unwrap(),
                ))
                .output()
                .unwrap();
            let text = handed(&out, &file, &what);
            let output = text.strip_prefix(before).unwrap_or_default();
            assert!(output.contains(start), "{what}: {text}");
            // Descriptor 3 on a file, which only a shell hands a program.
            let what = format!("{args:?} -o /dev/fd/3 3{redirect} file");
            if appended {
                fs::write(&file, LINE).unwrap();
            }
            let out = env
                .command("/bin/sh")
                .arg("-c")
                .arg(format!(
                    "f=$1; shift; exec \"$0\" \"$@\" -o /dev/fd/3 3{redirect}\"$f\""
                ))
                .arg(duscope_bin())
                .arg(&file)
                .args(args)
                .output()
                .unwrap();
            let text = handed(&out, &file, &what);
            let output = text.strip_prefix(before).unwrap_or_default();
            assert!(output.starts_with(start), "{what}: {text}");
            // Written through, never replaced: the names are still the
            // system's links.
            for name in ["/dev/stdout", "/dev/stderr"] {
                let meta = fs::symlink_metadata(name).unwrap();
                assert!(meta.is_symlink(), "{what}: {name} is now {meta:?}");
            }
        }
    }
    // Any other name is a file's, even a link of the user's own to a
    // descriptor's name: the link is replaced, and stdout is not written.
    let own = env.tmp_dir().join("own-link");
    symlink("/dev/fd/1", &own).unwrap();
    let out = env
        .cmd()
        .args(["top", path, "--json", "-o"])
        .arg(&own)
        .stdout(redirected(&file, false))
        .output()
        .unwrap();
    assert_eq!(handed(&out, &file, "-o own-link > file"), "");
    let written = fs::symlink_metadata(&own).unwrap();
    assert!(written.is_file(), "{written:?}");
    let text = String::from_utf8_lossy(&fs::read(&own).unwrap()).into_owned();
    assert!(text.starts_with("{\"ok\":true"), "{text}");
    // The same names spelled with empty or `.` components, which mean
    // nothing: written through, never replaced.
    for name in [
        "/dev//stdout",
        "//dev/stdout",
        "/dev/./stdout",
        "/dev/fd//1",
    ] {
        let what = format!("-o {name} > file");
        let out = env
            .cmd()
            .args(["top", path, "--json", "-o", name])
            .stdout(redirected(&file, false))
            .output()
            .unwrap();
        let text = handed(&out, &file, &what);
        assert!(text.starts_with("{\"ok\":true"), "{what}: {text}");
        let meta = fs::symlink_metadata("/dev/stdout").unwrap();
        assert!(meta.is_symlink(), "{what}: /dev/stdout is now {meta:?}");
    }
}

/// The saved scans in `env`'s index directory, by name, with their bytes.
fn saved_scans(env: &TestEnv) -> Vec<(PathBuf, Vec<u8>)> {
    let mut scans: Vec<(PathBuf, Vec<u8>)> = fs::read_dir(env.index_dir().join("scans"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "db"))
        .map(|path| {
            let bytes = fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    scans.sort();
    scans
}

#[test]
fn p5_sec_09_a_descriptor_name_reaches_only_a_descriptor_the_run_was_handed() {
    let env = TestEnv::new();
    let tree = saved_tree(&env);
    let path = tree.to_str().unwrap();
    let before = saved_scans(&env);
    assert!(!before.is_empty());
    // No descriptor 3 to 9 is handed in: the shell closes them all. By the
    // time the output is written, duscope's own open of the saved scan
    // holds one of them (3), which Linux would open again, to be written.
    // Each is refused as a descriptor that is not open is, and the saved
    // scan is left as it was.
    let mut reasons = Vec::new();
    for n in 3..=9 {
        let what = format!("-o /dev/fd/{n}, not handed in");
        let out = env
            .command("/bin/sh")
            .arg("-c")
            .arg(format!(
                "exec \"$0\" \"$@\" -o /dev/fd/{n} 3>&- 4>&- 5>&- 6>&- 7>&- 8>&- 9>&-"
            ))
            .arg(duscope_bin())
            .args(["top", path, "--json"])
            .output()
            .unwrap();
        let error = failure(&out, 1);
        assert_eq!(error["code"], "io_error", "{what}: {error}");
        let message = error["message"].as_str().unwrap();
        let reason = message
            .strip_prefix(&format!("cannot write /dev/fd/{n}: "))
            .unwrap_or_else(|| panic!("{what}: {message}"));
        reasons.push(reason.to_owned());
        assert_eq!(saved_scans(&env), before, "{what}: the saved scan changed");
    }
    reasons.dedup();
    assert_eq!(reasons.len(), 1, "{reasons:?}");
}

#[test]
fn p5_sec_09_a_file_named_by_255_bytes_is_written() {
    let env = TestEnv::new();
    let tree = saved_tree(&env);
    let path = tree.to_str().unwrap();
    let shared = shared(&env);
    // The longest name a folder takes, in one-byte characters, and in
    // two-byte ones that start on odd and on even bytes, so a temporary
    // name cut short ends inside a character, which macOS refuses, for any
    // pid.
    let names = [
        "n".repeat(255),
        format!("{}x", "é".repeat(127)),
        format!("x{}", "é".repeat(127)),
    ];
    for name in names {
        assert_eq!(name.len(), 255);
        let file = shared.join(&name);
        for (args, start) in [
            (&["top", path, "--json"][..], "{\"ok\":true"),
            (&["export", path, "--format", "ncdu"], "[1,"),
        ] {
            // Nothing there, then the file the first run made.
            for run in ["made", "replaced"] {
                let what = format!("{args:?} -o a 255-byte name, {run}");
                succeeded(&to_file(&env, args, &file), &what);
                let text = String::from_utf8_lossy(&fs::read(&file).unwrap()).into_owned();
                assert!(text.starts_with(start), "{what}: {text}");
                assert_eq!(temporary_files(&shared), Vec::<String>::new(), "{what}");
            }
            fs::remove_file(&file).unwrap();
        }
    }
}

#[test]
fn p5_sec_09_the_users_own_fifo_and_file_in_a_shared_sticky_folder_are_written() {
    let env = TestEnv::new();
    let tree = saved_tree(&env);
    let path = tree.to_str().unwrap();
    let shared = shared(&env);
    // Sticky and open to every user, as /tmp is: each name there is its
    // owner's to replace, and these are the user's own.
    fs::set_permissions(&shared, Permissions::from_mode(0o1777)).unwrap();
    let fifo = shared.join("pipe");
    mkfifo(&env, &fifo);
    let reader = read_fifo(&fifo);
    let out = to_file(&env, &["top", path, "--json"], &fifo);
    let read = String::from_utf8_lossy(&fifo_read(reader, &fifo)).into_owned();
    succeeded(&out, "-o a FIFO of the user's");
    assert!(read.starts_with("{\"ok\":true"), "{read}");
    let file = shared.join("private.json");
    fs::write(&file, b"before").unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    succeeded(
        &to_file(&env, &["export", path, "--format", "ncdu"], &file),
        "-o a file of the user's",
    );
    let text = String::from_utf8_lossy(&fs::read(&file).unwrap()).into_owned();
    assert!(text.starts_with("[1,"), "{text}");
    assert_eq!(mode(&file), 0o600);
    assert_eq!(temporary_files(&shared), Vec::<String>::new());
}

#[test]
fn p5_sec_09_a_folder_and_a_file_that_may_not_be_written_are_refused_never_replaced() {
    let env = TestEnv::new();
    let tree = saved_tree(&env);
    let path = tree.to_str().unwrap();
    let shared = shared(&env);
    // A folder at FILE.
    let error = failure(&to_file(&env, &["top", path, "--json"], &shared), 1);
    assert_eq!(error["code"], "io_error", "{error}");
    assert!(shared.is_dir());
    let file = victim(&env);
    fs::set_permissions(&file, Permissions::from_mode(0o444)).unwrap();
    if OpenOptions::new().write(true).open(&file).is_ok() {
        eprintln!("skipped: running as root, a mode-444 file may be written");
        return;
    }
    let linked = shared.join("linked");
    symlink(&file, &linked).unwrap();
    // A file that may not be written, by its name and through a link: the
    // open refused is the answer, and no way round it is taken, so the file
    // is not replaced and the link stays. A list verb refused it before
    // too; export and render replaced it.
    for at in [&file, &linked] {
        let what = format!("-o {}", at.display());
        let said = format!("cannot write {}: ", at.display());
        let error = failure(&to_file(&env, &["top", path, "--json"], at), 1);
        assert_eq!(error["code"], "io_error", "{what}: {error}");
        let message = error["message"].as_str().unwrap();
        assert!(message.starts_with(&said), "{what}: {message}");
        let out = to_file(&env, &["export", path, "--format", "ncdu"], at);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{what}: {stderr}");
        assert!(stderr.contains(&said), "{what}: {stderr}");
        assert_eq!(fs::read(&file).unwrap(), MINE, "{what}");
        assert_eq!(mode(&file), 0o444, "{what}");
        assert!(
            fs::symlink_metadata(&linked).unwrap().is_symlink(),
            "{what}"
        );
        assert_eq!(temporary_files(&env.tmp_dir()), Vec::<String>::new());
        assert_eq!(temporary_files(&shared), Vec::<String>::new());
    }
}

/// Sets its flag when dropped, so the threads of a test that fails stop
/// too.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
#[ignore = "races a link swap through 2,000 runs, about 20 s; not a platform test: \
            cargo test -p duscope --test planted_links -- --ignored"]
fn p5_sec_09_a_link_swapped_between_a_fifo_and_a_file_is_never_written_through() {
    const RUNS: usize = 2_000;
    /// What a run can be refused with for a link renamed during its write.
    /// On Linux the open answers EISDIR, no directory being there. On macOS
    /// 26 the write is refused with EINVAL; the message does not say whether
    /// the open or the rename answered it, and it has not been reproduced on
    /// macOS 27.
    const RACED: &str = if cfg!(target_os = "macos") {
        "Invalid argument (os error 22)"
    } else {
        "Is a directory (os error 21)"
    };
    let env = TestEnv::new();
    let tree = saved_tree(&env);
    let path = tree.to_str().unwrap();
    let shared = shared(&env);
    let victim = victim(&env);
    let before = fs::metadata(&victim).unwrap();
    let fifo = shared.join("pipe");
    mkfifo(&env, &fifo);
    let file = shared.join("out");
    symlink(&fifo, &file).unwrap();
    let stop = StopOnDrop(Arc::new(AtomicBool::new(false)));
    // The FIFO held open for reading and writing always has a reader, so an
    // open of it for writing never waits; what comes is read and dropped.
    let drain = {
        let mut held = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fifo)
            .unwrap();
        let stop = Arc::clone(&stop.0);
        thread::spawn(move || {
            let mut buf = vec![0; 1 << 16];
            let mut read = 0;
            while !stop.load(Ordering::SeqCst) {
                read += held.read(&mut buf).unwrap();
            }
            read
        })
    };
    // The link at FILE, swapped between the victim and the FIFO as fast as a
    // rename goes. A regular file found there is a run's output, renamed
    // over the link.
    let swap = {
        let stop = Arc::clone(&stop.0);
        let (shared, file, fifo, victim) =
            (shared.clone(), file.clone(), fifo.clone(), victim.clone());
        thread::spawn(move || {
            let (mut swaps, mut replaced) = (0_u64, 0_u64);
            while !stop.load(Ordering::SeqCst) {
                let link = shared.join(format!(".link-{swaps}"));
                symlink(if swaps % 2 == 0 { &victim } else { &fifo }, &link).unwrap();
                if fs::symlink_metadata(&file).is_ok_and(|m| m.is_file()) {
                    replaced += 1;
                }
                fs::rename(&link, &file).unwrap();
                swaps += 1;
            }
            (swaps, replaced)
        })
    };
    let verbs: [&[&str]; 2] = [
        &["top", path, "--json"],
        &["export", path, "--format", "ncdu"],
    ];
    let mut refused = 0;
    for run in 0..RUNS {
        let args = verbs[run % 2];
        let out = to_file(&env, args, &file);
        let what = format!("run {run}, {args:?}");
        let after = fs::metadata(&victim).unwrap();
        assert_eq!(fs::read(&victim).unwrap(), MINE, "{what}: written through");
        assert_eq!(
            (after.ino(), after.nlink(), after.modified().unwrap()),
            (before.ino(), 1, before.modified().unwrap()),
            "{what}"
        );
        // A run may be refused with that one error: the victim, checked
        // above, is as it was.
        let said = [&out.stdout, &out.stderr].map(|b| String::from_utf8_lossy(b).into_owned());
        let raced = format!("cannot write {}: {RACED}", file.display());
        if out.status.code() == Some(1) && said.iter().any(|s| s.contains(&raced)) {
            refused += 1;
            continue;
        }
        succeeded(&out, &what);
    }
    eprintln!("{refused} of {RUNS} runs refused with {RACED}");
    assert!(refused < RUNS / 10, "{refused} of {RUNS} runs refused");
    drop(stop);
    let (swaps, replaced) = swap.join().unwrap();
    // The drain waits in its read: a byte through the FIFO wakes it.
    OpenOptions::new()
        .write(true)
        .open(&fifo)
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    let read = drain.join().unwrap();
    // Both ways were taken: into the FIFO, and over a link to the victim.
    eprintln!(
        "{swaps} swaps, {replaced} outputs renamed over a link, {read} bytes through the FIFO"
    );
    assert!(
        read > 1 && replaced > 0,
        "{swaps} swaps, {replaced} outputs renamed over a link, {read} bytes through the FIFO"
    );
}
