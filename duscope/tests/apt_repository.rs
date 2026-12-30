//! P5-PKG-01: the signed apt repository's own files. reprepro's configuration
//! (`apt/conf/`) has the `stable` and `testing` suites, the deb822 sources file
//! names the repository and its `Signed-By` keyring, docs/apt.md's install
//! commands fetch both and records no fingerprint until the key exists, and
//! `scripts/apt-repo.sh select` gives each suite its release.
//!
//! These tests read files and run the script's `select` and `check-key` under
//! bash, which need jq alone (and `check-key` nothing more while there is no
//! key). Building, signing and installing from the repository need reprepro,
//! gpg and Docker on Linux: apt.yml's `repo-test` job does that with a
//! throwaway key, and its `self-test` step runs the key checks. P5-REL-02: the
//! install commands check the key's fingerprint before apt trusts it, and on
//! Linux with gpg the script's `self-test` runs that check offline against
//! throwaway keys. P5-PKG-03: `test-key` makes the key again, once, in a new
//! home with a new passphrase, when gpg fails while making it.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use duscope_testkit::TestEnv;

const SCRIPT: &str = "scripts/apt-repo.sh";
const SOURCES: &str = "apt/duscope.sources";
const DISTRIBUTIONS: &str = "apt/conf/distributions";
const DOC: &str = "docs/apt.md";
const KEY: &str = "apt/duscope.gpg";

/// Where the repository is served (plan/SPEC.md, P5-PKG-01).
const APT_URL: &str = "https://kawadeomkar.github.io/duscope/apt";

/// The keyring the sources file trusts for the repository alone.
const KEYRING: &str = "/etc/apt/keyrings/duscope.gpg";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn read(relative: &str) -> String {
    let path = root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The stanzas of a deb822 or reprepro file: `Field: value` pairs, separated
/// by blank lines, comments dropped.
fn stanzas(text: &str) -> Vec<Vec<(String, String)>> {
    let mut stanzas = vec![Vec::new()];
    for line in text.lines().filter(|line| !line.starts_with('#')) {
        if line.trim().is_empty() {
            if !stanzas.last().unwrap().is_empty() {
                stanzas.push(Vec::new());
            }
            continue;
        }
        let (field, value) = line
            .split_once(':')
            .unwrap_or_else(|| panic!("not a field: {line}"));
        stanzas
            .last_mut()
            .unwrap()
            .push((field.to_owned(), value.trim().to_owned()));
    }
    stanzas.retain(|stanza| !stanza.is_empty());
    stanzas
}

fn field<'a>(stanza: &'a [(String, String)], name: &str) -> Option<&'a str> {
    stanza
        .iter()
        .find(|(field, _)| field.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// docs/apt.md's install commands, between their markers and outside the fence.
fn install_commands() -> Vec<String> {
    let doc = read(DOC);
    let block = doc
        .split("<!-- apt-install:begin -->")
        .nth(1)
        .and_then(|rest| rest.split("<!-- apt-install:end -->").next())
        .expect("docs/apt.md marks its install commands");
    block
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with("```"))
        .map(str::to_owned)
        .collect()
}

/// The value of docs/apt.md's `name: value` line.
fn doc_value(name: &str) -> String {
    read(DOC)
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{name}: ")))
        .unwrap_or_else(|| panic!("docs/apt.md has no `{name}:` line"))
        .to_owned()
}

/// The script under bash, with `stdin`, from the top of the repository.
fn script(args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new("bash")
        .arg(root().join(SCRIPT))
        .args(args)
        .current_dir(root())
        .env_remove("GITHUB_ACTIONS")
        .env_remove("APT_KEYRING")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

/// P5-PKG-01: two suites, `stable` and `testing`, each for amd64 and arm64 in
/// one component; the script signs each Release file, and passes reprepro its
/// directories, so the configuration names neither a key nor a directory.
#[test]
fn p5_pkg_01_the_suites_are_stable_and_testing_for_amd64_and_arm64() {
    let suites = stanzas(&read(DISTRIBUTIONS));
    let codenames: Vec<&str> = suites
        .iter()
        .map(|stanza| field(stanza, "Codename").unwrap())
        .collect();
    assert_eq!(codenames, ["stable", "testing"]);
    for stanza in &suites {
        let codename = field(stanza, "Codename").unwrap();
        assert_eq!(field(stanza, "Suite"), Some(codename), "{stanza:?}");
        assert_eq!(field(stanza, "Architectures"), Some("amd64 arm64"));
        assert_eq!(field(stanza, "Components"), Some("main"));
        assert_eq!(field(stanza, "Origin"), Some("duscope"));
        assert_eq!(field(stanza, "Label"), Some("duscope"));
        assert!(
            field(stanza, "SignWith").is_none(),
            "{codename}: scripts/apt-repo.sh signs the Release files"
        );
    }
    let options = read("apt/conf/options");
    for line in options.lines().filter(|l| !l.starts_with('#')) {
        assert!(
            !["basedir", "outdir", "dbdir", "confdir"]
                .iter()
                .any(|dir| line.trim_start().starts_with(dir)),
            "apt/conf/options sets `{line}`; the script passes the directories"
        );
    }
    let script = read(SCRIPT);
    for passed in [
        "--basedir",
        "--confdir \"$root/apt/conf\"",
        "--dbdir",
        "--outdir",
    ] {
        assert!(script.contains(passed), "the script does not pass {passed}");
    }
}

/// P5-PKG-01: the deb822 sources file names the repository, the `stable`
/// suite, and a keyring trusted for this repository alone; docs/apt.md shows
/// it as it is.
#[test]
fn p5_pkg_01_the_sources_file_names_the_repository_and_its_keyring() {
    let text = read(SOURCES);
    let sources = stanzas(&text);
    assert_eq!(sources.len(), 1, "{SOURCES} holds one source");
    let fields: Vec<(&str, &str)> = sources[0]
        .iter()
        .map(|(f, v)| (f.as_str(), v.as_str()))
        .collect();
    assert_eq!(
        fields,
        [
            ("Types", "deb"),
            ("URIs", APT_URL),
            ("Suites", "stable"),
            ("Components", "main"),
            ("Architectures", "amd64 arm64"),
            ("Signed-By", KEYRING),
        ]
    );
    assert!(
        !text.to_lowercase().contains("trusted"),
        "the repository is verified, never trusted unsigned"
    );
    let bare: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
    let doc = read(DOC);
    let shown = doc
        .split("The sources file is [apt/duscope.sources](../apt/duscope.sources):")
        .nth(1)
        .and_then(|rest| rest.split("```text\n").nth(1))
        .and_then(|rest| rest.split("```").next())
        .expect("docs/apt.md shows the sources file");
    assert_eq!(shown.lines().collect::<Vec<_>>(), bare);
    assert!(
        read(SCRIPT).contains(&format!("\nAPT_URL={APT_URL}\n")),
        "the script serves the repository at {APT_URL}"
    );
}

/// P5-PKG-01: docs/apt.md's install commands, which apt.yml runs as they
/// stand: the key into its own keyring, then the sources file, which they
/// write as apt/duscope.sources has it (a downloaded one could name a key of
/// its own), then duscope; no `apt-key`, and each command as root through sudo.
#[test]
fn p5_pkg_01_the_install_commands_fetch_the_key_and_the_sources_then_install() {
    let commands = install_commands();
    let position = |wanted: &str| -> usize {
        commands
            .iter()
            .position(|line| line == wanted)
            .unwrap_or_else(|| panic!("the install commands lack `{wanted}`: {commands:#?}"))
    };
    let key = position(&format!("sudo curl -fsSLo {KEYRING} {APT_URL}/duscope.gpg"));
    let sources = position("sudo tee /etc/apt/sources.list.d/duscope.sources > /dev/null <<'EOF'");
    let text = read(SOURCES);
    let bare: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
    let body = &commands[sources + 1..sources + 1 + bare.len()];
    assert_eq!(body, bare, "the sources file the commands write");
    let end = sources + 1 + bare.len();
    assert_eq!(commands[end], "EOF", "{commands:#?}");
    let install = position("sudo apt-get install -y duscope");
    let updates: Vec<usize> = commands
        .iter()
        .enumerate()
        .filter(|(_, line)| *line == "sudo apt-get update")
        .map(|(i, _)| i)
        .collect();
    assert!(
        key < sources
            && updates.iter().any(|&u| sources < u && u < install)
            && updates.first().is_some_and(|&u| u < key),
        "{commands:#?}"
    );
    for (n, line) in commands.iter().enumerate() {
        if !(sources < n && n <= end) {
            assert!(line.starts_with("sudo "), "`{line}` does not run as root");
        }
        assert!(
            !line.contains("duscope.sources") || n == sources,
            "`{line}` fetches the sources file"
        );
        assert!(!line.contains("apt-key"), "`{line}`: apt-key is deprecated");
        assert!(
            !line.contains("trusted=yes"),
            "`{line}` skips the signature"
        );
    }
}

/// P5-PKG-01 and P5-SEC-02: until the key ceremony there is no public key, and
/// docs/apt.md records a marked placeholder, never a fingerprint, which
/// `check-key` (apt.yml's first step) refuses, naming the ceremony. Once the
/// key exists, docs/apt.md records a fingerprint and an expiry.
#[test]
fn p5_pkg_01_no_fingerprint_until_the_key_exists() {
    let fingerprint = doc_value("fingerprint");
    let expiry = doc_value("signing subkey expires");
    if root().join(KEY).exists() {
        let hex: String = fingerprint.split_whitespace().collect();
        assert!(
            hex.len() == 40 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
            "docs/apt.md's fingerprint is not 40 hexadecimal digits: {fingerprint}"
        );
        let parts: Vec<&str> = expiry.split('-').collect();
        assert!(
            parts.len() == 3 && parts.iter().all(|p| p.parse::<u32>().is_ok()),
            "docs/apt.md's subkey expiry is not a date: {expiry}"
        );
        return;
    }
    assert!(
        fingerprint.starts_with("PLACEHOLDER") && expiry.starts_with("PLACEHOLDER"),
        "no {KEY}, but docs/apt.md records `{fingerprint}`, `{expiry}`"
    );
    // No fingerprint-like run of hexadecimal digits, grouped or not.
    for file in [DOC, SOURCES, DISTRIBUTIONS, "apt/conf/options"] {
        for (n, line) in read(file).lines().enumerate() {
            let joined: String = line.split_whitespace().collect();
            let longest = joined
                .split(|c: char| !c.is_ascii_hexdigit())
                .map(str::len)
                .max()
                .unwrap_or(0);
            assert!(
                longest < 32,
                "{file}:{}: a fingerprint before the key exists: {line}",
                n + 1
            );
        }
    }
    let out = script(&["check-key"], "");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "check-key passed without a key");
    assert!(
        stderr.contains("apt/duscope.gpg is missing") && stderr.contains("(P5-SEC-02)"),
        "{stderr}"
    );
}

/// A release line for `select`: the tag, GitHub's pre-release flag, and
/// whether it has its two .debs.
fn release(tag: &str, prerelease: bool, debs: bool, draft: bool) -> String {
    let version = tag.trim_start_matches('v');
    let assets = if debs {
        format!(
            "[\"duscope-x86_64-unknown-linux-musl.tar.xz\", \"duscope_{version}_amd64.deb\", \
             \"duscope_{version}_arm64.deb\"]"
        )
    } else {
        "[\"duscope-x86_64-unknown-linux-musl.tar.xz\"]".to_owned()
    };
    format!(
        "{{\"tag\": \"{tag}\", \"prerelease\": {prerelease}, \"draft\": {draft}, \"assets\": {assets}}}\n"
    )
}

/// `select TAG` over these releases: its stdout, or its error.
fn select(tag: &str, releases: &[String]) -> Result<String, String> {
    let out = script(&["select", tag], &releases.concat());
    if out.status.success() {
        Ok(String::from_utf8(out.stdout).unwrap())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

/// P5-PKG-01: `stable` takes the newest release, `testing` the newest release
/// or pre-release, by semver order, each among the releases that have both
/// .debs and are not drafts; the run's own release must be one of those.
#[test]
fn p5_pkg_01_the_suites_take_the_newest_releases_with_both_debs() {
    let suites = |stable: &str, testing: &str| format!("stable={stable}\ntesting={testing}\n");
    let base = vec![
        release("v0.1.0", false, true, false),
        release("v0.2.0", false, true, false),
        release("v0.0.1", false, false, false),
    ];
    assert_eq!(select("v0.2.0", &base), Ok(suites("v0.2.0", "v0.2.0")));

    // A pre-release goes to testing alone; rc.10 follows rc.2, and 0.10
    // follows 0.9.
    let mut pre = base.clone();
    pre.push(release("v0.10.0-rc.2", true, true, false));
    pre.push(release("v0.10.0-rc.10", true, true, false));
    pre.push(release("v0.9.0", false, true, false));
    assert_eq!(
        select("v0.10.0-rc.10", &pre),
        Ok(suites("v0.9.0", "v0.10.0-rc.10"))
    );
    // The release itself then takes both.
    pre.push(release("v0.10.0", false, true, false));
    assert_eq!(select("v0.10.0", &pre), Ok(suites("v0.10.0", "v0.10.0")));

    // A patch of an older minor leaves both suites at the newer release.
    let mut patch = base.clone();
    patch.push(release("v0.3.0", false, true, false));
    patch.push(release("v0.2.1", false, true, false));
    assert_eq!(select("v0.2.1", &patch), Ok(suites("v0.3.0", "v0.3.0")));

    // A pulled release: marked a pre-release, its assets deleted. A dispatch
    // for the previous release republishes it in both suites.
    let mut pulled = base.clone();
    pulled.push(release("v0.3.0", true, false, false));
    assert_eq!(select("v0.2.0", &pulled), Ok(suites("v0.2.0", "v0.2.0")));
    // One marked a pre-release whose assets are still there stays out of stable.
    let mut marked = base.clone();
    marked.push(release("v0.3.0", true, true, false));
    assert_eq!(select("v0.2.0", &marked), Ok(suites("v0.2.0", "v0.3.0")));

    // A draft is not published.
    let mut draft = base.clone();
    draft.push(release("v0.3.0", false, true, true));
    assert_eq!(select("v0.2.0", &draft), Ok(suites("v0.2.0", "v0.2.0")));

    for (tag, releases, error) in [
        ("v0.3.0", &draft, "v0.3.0 is not a published release"),
        ("v0.0.1", &base, "v0.0.1 has no .deb for amd64 and arm64"),
        ("v0.3.0", &pulled, "v0.3.0 has no .deb for amd64 and arm64"),
        ("v9", &base, "v9 is not a release tag"),
    ] {
        let got = select(tag, releases).expect_err(tag);
        assert!(got.contains(error), "{tag}: {got}");
    }
    let only_pre = vec![release("v0.1.0-rc.1", true, true, false)];
    let got = select("v0.1.0-rc.1", &only_pre).unwrap_err();
    assert!(got.contains("stable would be empty"), "{got}");
}

/// The key check of docs/apt.md's commands: as root, the one primary key of
/// the keyring, public or secret, must have the fingerprint FPR; the keyring
/// is then replaced by that key as gpg exports it from a keyring of its own.
/// Otherwise, or should any step fail, the keyring is removed and the command
/// fails.
fn key_check(fingerprint: &str) -> String {
    format!(
        "sudo sh -c 'fpr={fingerprint} k={KEYRING}; g=$(mktemp -d) && \
         test \"$(gpg --homedir \"$g\" --batch --quiet --show-keys --with-colons \"$k\" | grep -A1 -E \"^(pub|sec):\" | grep \"^fpr:\")\" = \"fpr:::::::::$fpr:\" && \
         gpg --homedir \"$g\" --batch --quiet --import \"$k\" && \
         gpg --homedir \"$g\" --batch --export \"$fpr\" > \"$g/key\" && test -s \"$g/key\" && \
         install -m 0644 \"$g/key\" \"$k\"; r=$?; \
         test -z \"$g\" || {{ gpgconf --homedir \"$g\" --kill all; rm -rf \"$g\"; }}; \
         test \"$r\" = 0 || {{ rm -f \"$k\"; echo \"$k is not the duscope apt key: removed it\" >&2; exit 1; }}'"
    )
}

/// P5-REL-02: docs/apt.md's install commands check the key they fetched
/// before the sources file makes apt trust it: one key, with the fingerprint
/// the page records (its placeholder until the key ceremony), installed as gpg
/// exports it, or the key is removed and the commands stop. The sources file
/// comes next, written by the commands, never fetched. The commands for a
/// changed key check it the same way, and `gpg` is installed first.
#[test]
fn p5_rel_02_the_install_commands_check_the_key_before_the_sources_file() {
    let recorded = doc_value("fingerprint");
    let fingerprint = if recorded.starts_with("PLACEHOLDER") {
        "PLACEHOLDER".to_owned()
    } else {
        recorded.split_whitespace().collect::<String>()
    };
    let check = key_check(&fingerprint);
    let commands = install_commands();
    let position = |wanted: &str| {
        commands
            .iter()
            .position(|line| line == wanted)
            .unwrap_or_else(|| panic!("the install commands lack `{wanted}`: {commands:#?}"))
    };
    let key = position(&format!("sudo curl -fsSLo {KEYRING} {APT_URL}/duscope.gpg"));
    let sources = position("sudo tee /etc/apt/sources.list.d/duscope.sources > /dev/null <<'EOF'");
    assert_eq!(position(&check), key + 1, "{commands:#?}");
    assert_eq!(sources, key + 2, "{commands:#?}");
    assert!(position("sudo apt-get install -y ca-certificates curl gpg") < key);
    assert_eq!(
        commands.iter().filter(|line| line.contains("fpr=")).count(),
        1
    );
    assert!(
        commands
            .iter()
            .all(|line| !line.contains(&format!("{APT_URL}/duscope.sources"))),
        "{commands:#?}"
    );
    // After a rotation: fetch, check, update.
    let doc = read(DOC);
    let changed = doc
        .split("\n## When the key changes\n")
        .nth(1)
        .and_then(|rest| rest.split("\n```sh\n").nth(1))
        .and_then(|block| block.split("\n```").next())
        .unwrap();
    assert_eq!(
        changed.lines().collect::<Vec<_>>(),
        [
            format!("sudo curl -fsSLo {KEYRING} {APT_URL}/duscope.gpg").as_str(),
            check.as_str(),
            "sudo apt-get update"
        ]
    );
    assert_eq!(doc.matches("fpr=").count(), 2, "two key checks on the page");
}

/// P5-REL-02: `scripts/apt-repo.sh self-test`, offline and without root:
/// docs/apt.md's install commands, from the key's download to the sources
/// file's writing, against files on this machine, pass the key they expect,
/// armored too, installing it as gpg exports it and writing apt/duscope.sources
/// where the site serves a sources file that trusts the repository with no
/// key. They stop at another key, at a file of two keys and at the key beside
/// another key's secret, leaving neither the key nor the sources file. And
/// `check-key` refuses the page when its key checks expect another fingerprint
/// than the one it records. Linux's alone (apt is Linux's), with gpg, which
/// every Linux CI runner has.
#[test]
fn p5_rel_02_the_install_commands_stop_on_a_key_of_another_fingerprint() {
    if std::env::consts::OS != "linux" {
        eprintln!("skipped: the apt repository's self-test runs on Linux");
        return;
    }
    if Command::new("gpg").arg("--version").output().is_err() {
        duscope_testkit::skip("gpg is not installed");
        return;
    }
    let out = script(&["self-test"], "");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for line in [
        "self-test: the install commands, the key docs/apt.md records: passes",
        "self-test: the install commands, another key: refused: /etc/apt/keyrings/duscope.gpg is not the duscope apt key: removed it",
        "self-test: the install commands, two keys: refused: /etc/apt/keyrings/duscope.gpg is not the duscope apt key: removed it",
        "self-test: the install commands, another key's secret beside it: refused: /etc/apt/keyrings/duscope.gpg is not the duscope apt key: removed it",
        "self-test: the install commands, the key armored: passes",
    ] {
        assert!(
            stdout.lines().any(|l| l == line),
            "no `{line}` in:\n{stdout}"
        );
    }
    assert!(
        stdout.contains(
            "self-test: check-key, install commands that check for another key: refused: the install commands of "
        ),
        "{stdout}"
    );
}

/// gpg's two calls that make a key in `test-key`.
const GEN: &str = "--quick-gen-key";
const ADD: &str = "--quick-add-key";

/// What `test-key` says when gpg failed once and it starts again.
const AGAIN: &str = "apt-repo: gpg failed making the throwaway key: making it again, in a new home with a new passphrase\n";

/// gpg's message for the failure `test-key` met: once in about 800 calls,
/// gpg 2.4.4's `--quick-add-key` under a loopback passphrase.
const GPG_FAILED: &str = "gpg: signing failed: Corrupted protection\n";

/// One call that makes a key, of the `gpg` [`test_key`] puts on PATH: `GEN`
/// or `ADD`, the home and passphrase it was given, and its key argument (the
/// user id, or the primary key's fingerprint).
#[derive(Debug)]
struct KeyCall {
    op: String,
    home: String,
    passphrase: String,
    key: String,
}

/// A run of [`test_key`]: the script's output, the calls that make a key,
/// and the key's directory, in the environment that holds them.
struct TestKeyRun {
    out: Output,
    calls: Vec<KeyCall>,
    dir: PathBuf,
    env: TestEnv,
}

impl TestKeyRun {
    fn ops(&self) -> Vec<&str> {
        self.calls.iter().map(|call| call.op.as_str()).collect()
    }
}

/// `scripts/apt-repo.sh test-key DIR 365` with a `gpg` before the real one on
/// PATH. It logs each call that makes a key, and answers the first `fails`
/// calls of `op` as gpg failed once, with [`GPG_FAILED`], making nothing;
/// every other call goes to the real gpg. `None` off Linux (the apt
/// repository's key is made there) and without gpg.
fn test_key(op: &str, fails: u32) -> Option<TestKeyRun> {
    if std::env::consts::OS != "linux" {
        eprintln!("skipped: the apt repository's test key is made on Linux");
        return None;
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let Some(gpg) = std::env::split_paths(&path)
        .map(|dir| dir.join("gpg"))
        .find(|gpg| gpg.is_file())
    else {
        duscope_testkit::skip("gpg is not installed");
        return None;
    };
    let env = TestEnv::new();
    let bin = env.root().join("bin");
    let log = env.root().join("gpg-calls");
    fs::create_dir(&bin).unwrap();
    let wrapper = format!(
        r#"#!/bin/sh
op= home= pass= key= prev=
for a in "$@"; do
  case $prev in
    --homedir) home=$a ;;
    --passphrase) pass=$a ;;
    {GEN}|{ADD}) op=$prev key=$a ;;
  esac
  prev=$a
done
if [ -n "$op" ]; then
  printf '%s\t%s\t%s\t%s\n' "$op" "$home" "$pass" "$key" >> '{log}'
  if [ "$op" = '{op}' ] && [ "$(grep -c -e "^$op" '{log}')" -le {fails} ]; then
    printf '%s' '{GPG_FAILED}' >&2
    echo 'gpg: Key generation failed: Corrupted protection' >&2
    exit 2
  fi
fi
exec '{gpg}' "$@"
"#,
        log = log.display(),
        gpg = gpg.display(),
    );
    fs::write(bin.join("gpg"), wrapper).unwrap();
    fs::set_permissions(bin.join("gpg"), fs::Permissions::from_mode(0o755)).unwrap();
    let dir = env.root().join("key");
    let out = env
        .command("bash")
        .arg(root().join(SCRIPT))
        .arg("test-key")
        .arg(&dir)
        .arg("365")
        .env(
            "PATH",
            std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap(),
        )
        .output()
        .unwrap();
    let calls = fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            assert_eq!(fields.len(), 4, "{line}");
            KeyCall {
                op: fields[0].to_owned(),
                home: fields[1].to_owned(),
                passphrase: fields[2].to_owned(),
                key: fields[3].to_owned(),
            }
        })
        .collect();
    Some(TestKeyRun {
        out,
        calls,
        dir,
        env,
    })
}

/// The run made the key `made`, the second try's subkey call: it passed, said
/// gpg's message and that it starts again, and left the key of `made`'s home
/// and passphrase, whole, with the page `check-key` takes it with.
fn assert_made_again(run: &TestKeyRun, made: &KeyCall) {
    let stdout = String::from_utf8_lossy(&run.out.stdout);
    let stderr = String::from_utf8_lossy(&run.out.stderr);
    assert!(run.out.status.success(), "{stdout}{stderr}");
    assert_eq!(stderr.matches(GPG_FAILED).count(), 1, "{stderr}");
    assert_eq!(stderr.matches(AGAIN).count(), 1, "{stderr}");
    assert!(
        stdout.starts_with(&format!(
            "a throwaway key {}, its signing subkey ",
            made.key
        )),
        "{stdout}"
    );
    let file = |name: &str| fs::read_to_string(run.dir.join(name)).unwrap();
    assert_eq!(file("passphrase"), format!("{}\n", made.passphrase));
    assert!(
        file("doc.md").contains(&format!("\nfingerprint: {}\n", made.key)),
        "{}",
        file("doc.md")
    );
    for secret in ["subkey.asc", "primary.asc"] {
        assert!(file(secret).starts_with("-----BEGIN PGP PRIVATE KEY BLOCK-----\n"));
    }
    let check = run
        .env
        .command("bash")
        .arg(root().join(SCRIPT))
        .arg("check-key")
        .arg(run.dir.join("duscope.gpg"))
        .arg(run.dir.join("doc.md"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&check.stdout);
    assert!(
        check.status.success() && said.contains(&format!(": the key {}, as ", made.key)),
        "{said}{}",
        String::from_utf8_lossy(&check.stderr)
    );
}

/// P5-PKG-03: when gpg fails while `test-key` makes the signing subkey, as
/// gpg 2.4.4 did once in about 800 calls ("signing failed: Corrupted
/// protection"), or the primary key, the script shows gpg's message, says it
/// starts again, and makes the key again, once, from the primary key, in a
/// new home with a new passphrase. The key it leaves is the second try's,
/// whole: `check-key` takes it with the page `test-key` wrote.
#[test]
fn p5_pkg_03_test_key_is_made_again_once_when_gpg_fails() {
    let Some(run) = test_key(ADD, 1) else {
        return;
    };
    assert_eq!(run.ops(), [GEN, ADD, GEN, ADD], "{:?}", run.calls);
    let (first, second) = (&run.calls[..2], &run.calls[2..]);
    for tried in [first, second] {
        assert_eq!(tried[0].home, tried[1].home);
        assert_eq!(tried[0].passphrase, tried[1].passphrase);
    }
    assert_ne!(first[0].home, second[0].home);
    assert_ne!(first[0].passphrase, second[0].passphrase);
    assert_ne!(first[1].key, second[1].key, "the second try's primary key");
    assert_made_again(&run, &second[1]);

    let Some(run) = test_key(GEN, 1) else {
        return;
    };
    assert_eq!(run.ops(), [GEN, GEN, ADD], "{:?}", run.calls);
    let calls = &run.calls;
    assert_ne!(calls[0].home, calls[1].home);
    assert_ne!(calls[0].passphrase, calls[1].passphrase);
    assert_eq!(calls[1].home, calls[2].home);
    assert_eq!(calls[1].passphrase, calls[2].passphrase);
    assert_made_again(&run, &calls[2]);
}

/// P5-PKG-03: gpg failing on the second try too stops `test-key`, after
/// gpg's message for each try, and leaves no key: two tries, never a third.
#[test]
fn p5_pkg_03_test_key_fails_when_gpg_fails_twice() {
    for (op, ops) in [(ADD, &[GEN, ADD, GEN, ADD][..]), (GEN, &[GEN, GEN][..])] {
        // Nine: every call of `op`, of the two at most.
        let Some(run) = test_key(op, 9) else {
            return;
        };
        let stderr = String::from_utf8_lossy(&run.out.stderr);
        assert!(!run.out.status.success(), "{op}: {stderr}");
        assert_eq!(run.ops(), ops, "{:?}", run.calls);
        assert_eq!(stderr.matches(GPG_FAILED).count(), 2, "{op}: {stderr}");
        assert_eq!(stderr.matches(AGAIN).count(), 1, "{op}: {stderr}");
        assert_eq!(
            stderr.lines().last(),
            Some("apt-repo: gpg failed twice making the throwaway key"),
            "{op}: {stderr}"
        );
        for file in [
            "duscope.gpg",
            "subkey.asc",
            "primary.asc",
            "passphrase",
            "doc.md",
        ] {
            assert!(!run.dir.join(file).exists(), "{op}: {file}");
        }
    }
}
