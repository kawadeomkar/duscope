//! P5-CLI-07B: the viewer opens a scan it could not save. A scan run for
//! `view` is saved before the terminal is taken; where the index directory
//! has no leave to write (mode 0500, which root writes all the same, so the
//! check skips as root), the viewer opens the scan all the same, its frame
//! saying it was not saved, and on `q` the warning is on stderr and the
//! exit status 0.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use duscope_testkit::{TestEnv, duscope_bin};
use termlens::{Key, Terminal};

use crate::printed;

#[test]
fn p5_cli_07b_the_viewer_opens_a_scan_it_could_not_save() {
    let env = TestEnv::new();
    if duscope_walk::effective_uid() == 0 {
        return duscope_testkit::skip("root writes a directory of mode 0500");
    }
    let root = fs::canonicalize(env.work_dir()).unwrap().join("tree");
    fs::create_dir_all(root.join("dir")).unwrap();
    fs::write(root.join("a.bin"), vec![7u8; 30_000]).unwrap();
    fs::write(root.join("dir/b.bin"), vec![9u8; 50_000]).unwrap();
    let dir = fs::canonicalize(env.tmp_dir()).unwrap().join("no-leave");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    let script = format!(
        "'{}' view '{}'; echo \"exit=$?\"",
        duscope_bin().display(),
        root.display()
    );
    let index_dir = dir.to_str().unwrap();
    let mut terminal = Terminal::builder()
        .size(160, 40)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .envs([("DUSCOPE_INDEX_DIR", index_dir)])
        .current_dir(env.work_dir())
        .args(["-c", &script])
        .spawn("/bin/sh")
        .unwrap();
    // The scan is shown, and the frame says it was not saved.
    terminal
        .wait_until(|screen| {
            screen.alternate_screen()
                && screen.logical_text().contains("b.bin")
                && screen
                    .logical_text()
                    .contains("warning: the scan was not saved")
        })
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
    terminal.send(Key::Char('q')).unwrap();
    terminal.wait_exit().unwrap();
    let text = printed(&terminal.screen());
    assert!(text.contains("exit=0"), "{text}");
    // The terminal wraps the long line: read with its rows joined.
    let joined: String = text.lines().collect();
    let said = format!("warning: the scan was not saved in the index directory {index_dir}: ");
    assert!(joined.contains(&said), "{text}");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
}
