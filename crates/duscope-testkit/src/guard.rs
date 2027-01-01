//! The Trash in a build without debug assertions, on macOS.
//!
//! `NSFileManager` moves an item of the startup volume into the account's
//! own Trash, whatever `HOME` says. A debug build of duscope keeps a test's
//! items out of it: the test environment sets `DUSCOPE_TEST_TRASH`, and the
//! binary then moves nothing of the startup volume. A build without debug
//! assertions (`cargo test --release`, `--profile dist`) ignores that
//! variable by design, so there a test's `clean --yes` would put its files
//! in the account's Trash. In such a build on macOS, the binary the tests
//! run ([`duscope_bin`](crate::duscope_bin)) is a guard in front of
//! duscope: a shell script beside the build (`duscope-testkit/duscope` in
//! its profile directory) that runs duscope with the arguments it is given,
//! but refuses a command that could move an item of the startup volume to
//! the Trash, with exit status [`REFUSED`] and a line on stderr, and runs
//! nothing.
//!
//! The guard binds the arguments as clap does, by the grammar duscope prints
//! of itself. Writing the guard, the test process asks the binary it runs
//! for its completions (`duscope completions fish`): the verbs, and each
//! verb's options by their long names, aliases and letters, and whether each
//! takes a value. For the top level and each verb with a way to the Trash it
//! asks for the help too (`duscope VERB --help`): which value is optional or
//! comes several at once, and how many paths the verb takes. The two must
//! agree, option for option. So bound, a command may move an item when it
//! opens the viewer (`view`, or `-i` and `--interactive` where the grammar
//! has them), tells `clean` to move (`--yes`, or a terminal on its stdin,
//! where a typed yes acts; neither with `--permanent`), or lets a server
//! delete (`--allow-delete`). Such a command runs only when every path it
//! may act on lies off the startup volume: each path it names (a viewer that
//! names none shows the working directory), and each root of the server. It
//! is refused outright when it holds an argument the grammar does not name
//! as the guard binds it (a hidden option, an alias the completions leave
//! out, an unknown one, or one whose value is optional or comes several at
//! once, the server's roots aside), when it names its items by a handle
//! (`--from`), and when the viewer shows a saved scan (`--scan`) or follows
//! symbolic links (`--follow-symlinks`): what they reach is no argument.
//! Before the verb, such an argument may take the words after it as its
//! values, and clap then reads the verb further on than the guard does: a
//! command holding one there is refused where any of its words may open a
//! way (`view`, `clean`, or an option that opens one, long or among letters).
//!
//! The guard fails closed. Where duscope's completions or help cannot be
//! read, do not parse or disagree, it refuses every command, as it does where
//! the completions name a verb the help does not list by its name (an alias,
//! or a hidden verb): the guard knows the viewer and `clean` by their names.
//! It refuses every command too once the binary is no longer the one it read
//! them from (by its inode, size and modification time, the same before the
//! reading and after). What no reading of the arguments can see is a hidden
//! alias, of a verb or of an option that opens a way, a name clap accepts and
//! prints nowhere: duscope defines none.
//!
//! The startup volume is that of `/` and `/System/Volumes/Data`, the two
//! mount points the walk's own guard names, by device; a path whose device
//! cannot be read counts as on it. Every other command runs as it is given:
//! the platform tests that move items on a disk image they attached, and
//! every test of another verb, run in such a build as in a debug one.
//!
//! The rule is the script's, so it is tested on every OS: there with the
//! devices a test names in place of the startup volume's.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// The exit status of a command the guard refuses.
pub(crate) const REFUSED: i32 = 86;

/// Whether the tests run duscope through the guard in a build for macOS or
/// another OS, with debug assertions or without: on macOS, without.
const fn guarded(macos: bool, debug_assertions: bool) -> bool {
    macos && !debug_assertions
}

/// Whether the tests run duscope through the guard in this build. Cargo
/// builds the tests and the binary they run with one profile, and no profile
/// of the workspace sets debug assertions per package, so this build's flag
/// is the binary's.
const ACTIVE: bool = guarded(cfg!(target_os = "macos"), cfg!(debug_assertions));

/// The mount points of the startup volume, as the walk's guard names them.
const STARTUP: [&str; 2] = ["/", "/System/Volumes/Data"];

/// The program the tests run for `real`, the duscope binary of the build:
/// the guard in front of it where [`ACTIVE`], written once a process with
/// the grammar `real` prints; otherwise `real` itself.
///
/// # Panics
///
/// When the guard cannot be written.
pub(crate) fn bin(real: PathBuf) -> PathBuf {
    static GUARD: OnceLock<PathBuf> = OnceLock::new();
    if !ACTIVE {
        return real;
    }
    GUARD
        .get_or_init(|| {
            let dir = real
                .parent()
                .unwrap_or(Path::new("."))
                .join("duscope-testkit");
            let guard = install(&dir, &real, &startup_devices()).unwrap_or_else(|e| {
                panic!("duscope-testkit: the Trash guard in {}: {e}", dir.display())
            });
            // To the process's stderr itself: the test harness keeps back
            // what `eprintln!` prints in a test that passes.
            let _ = writeln!(
                std::io::stderr(),
                "duscope-testkit: a build without debug assertions, whose duscope ignores \
                 DUSCOPE_TEST_TRASH: the tests run it through {}, which refuses, with exit \
                 status {REFUSED}, each command that could move an item of the startup volume \
                 to the account's own Trash",
                guard.display()
            );
            guard
        })
        .clone()
}

/// The devices of the startup volume's mount points that exist here.
pub(crate) fn startup_devices() -> Vec<u64> {
    let mut devices: Vec<u64> = STARTUP
        .iter()
        .filter_map(|mount| fs::metadata(mount).ok())
        .map(|meta| meta.dev())
        .collect();
    devices.sort_unstable();
    devices.dedup();
    devices
}

/// Writes the guard of `real` as `dir/duscope`, with the grammar `real`
/// prints and `startup` the devices it refuses, and returns its path.
pub(crate) fn install(dir: &Path, real: &Path, startup: &[u64]) -> std::io::Result<PathBuf> {
    install_reading(dir, real, startup, Grammar::read)
}

/// [`install`], with the grammar `grammar_of` reads from `real`. The guard checks
/// the identity `real` had before the grammar was read, and it must still
/// have it after: a binary rebuilt meanwhile gives no grammar, where it
/// would pair one binary's options with another's identity.
fn install_reading(
    dir: &Path,
    real: &Path,
    startup: &[u64],
    grammar_of: impl FnOnce(&Path) -> Result<Grammar, String>,
) -> std::io::Result<PathBuf> {
    let known = identity(real);
    let grammar = grammar_of(real).and_then(|grammar| {
        if identity(real) == known {
            Ok(grammar)
        } else {
            Err(format!(
                "{} changed while the guard read them",
                real.display()
            ))
        }
    });
    write_guard(dir, real, startup, &grammar, known.as_deref())
}

/// Writes the guard of `real` with `grammar` (or, where it could not be
/// read, why not) as `dir/duscope`, and returns its path: for a test, which
/// reads the grammar of another binary.
#[cfg(test)]
pub(crate) fn install_with(
    dir: &Path,
    real: &Path,
    startup: &[u64],
    grammar: &Result<Grammar, String>,
) -> std::io::Result<PathBuf> {
    write_guard(dir, real, startup, grammar, identity(real).as_deref())
}

/// The inode, size and modification time of `path`, as the guard's `stat`
/// prints them; `None` where they cannot be read.
fn identity(path: &Path) -> Option<String> {
    fs::metadata(path)
        .ok()
        .map(|meta| format!("{} {} {}", meta.ino(), meta.size(), meta.mtime()))
}

/// Writes the guard as `dir/duscope`, with `known` the identity of the
/// binary `grammar` is read from, and returns its path. Written beside and
/// renamed into place, so that a test process starting it never finds it
/// half written; one already there with the same text is kept.
fn write_guard(
    dir: &Path,
    real: &Path,
    startup: &[u64],
    grammar: &Result<Grammar, String>,
    known: Option<&str>,
) -> std::io::Result<PathBuf> {
    let text = script(real, startup, grammar, known);
    let guard = dir.join("duscope");
    if fs::read(&guard).is_ok_and(|there| there == text) {
        return Ok(guard);
    }
    fs::create_dir_all(dir)?;
    let part = dir.join(format!(".duscope-{}", std::process::id()));
    crate::write_program(&part, &text)?;
    fs::rename(&part, &guard)?;
    Ok(guard)
}

/// What an option takes after it, as clap binds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Takes {
    /// Nothing: a flag.
    Nothing,
    /// One value: `--opt=V`, `--opt V`, `-oV`, `-o V`.
    One,
    /// Values until the next option.
    Many,
    /// A value or none.
    Maybe,
}

impl Takes {
    /// Its name in the script.
    const fn word(self) -> &'static str {
        match self {
            Takes::Nothing => "flag",
            Takes::One => "one",
            Takes::Many => "many",
            Takes::Maybe => "maybe",
        }
    }
}

/// What an option is to the guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    /// Nothing to the Trash.
    Plain,
    /// Opens the viewer (`--interactive`).
    Viewer,
    /// Tells `clean` to move (`--yes`).
    Yes,
    /// Lets the server delete (`--allow-delete`).
    Delete,
    /// Removes in place of the Trash (`--permanent`).
    Keep,
    /// Names the items by a handle (`--from`).
    Handle,
    /// Names a saved scan (`--scan`).
    Saved,
    /// Follows symbolic links (`--follow-symlinks`).
    Reach,
    /// A root of the server (`--roots`).
    Roots,
}

impl Role {
    /// The role of an option with the long name `long`.
    fn of(long: &str) -> Role {
        match long {
            "interactive" => Role::Viewer,
            "yes" => Role::Yes,
            "allow-delete" => Role::Delete,
            "permanent" => Role::Keep,
            "from" => Role::Handle,
            "scan" => Role::Saved,
            "follow-symlinks" => Role::Reach,
            "roots" => Role::Roots,
            _ => Role::Plain,
        }
    }

    /// Its name in the script.
    const fn word(self) -> &'static str {
        match self {
            Role::Plain => "",
            Role::Viewer => "viewer",
            Role::Yes => "yes",
            Role::Delete => "delete",
            Role::Keep => "keep",
            Role::Handle => "handle",
            Role::Saved => "saved",
            Role::Reach => "reach",
            Role::Roots => "roots",
        }
    }

    /// Whether an option in this role takes a value; `None` for any option.
    const fn takes_value(self) -> Option<bool> {
        match self {
            Role::Plain => None,
            Role::Viewer | Role::Yes | Role::Delete | Role::Keep | Role::Reach => Some(false),
            Role::Handle | Role::Saved | Role::Roots => Some(true),
        }
    }

    /// Whether the option opens a way to the Trash.
    const fn opens(self) -> bool {
        matches!(self, Role::Viewer | Role::Yes | Role::Delete)
    }
}

/// An option of a verb, or of the top level.
#[derive(Debug)]
struct Opt {
    /// Its long name, then its aliases, without `--`.
    longs: Vec<String>,
    /// Its letter, then its aliases.
    shorts: Vec<char>,
    takes: Takes,
    role: Role,
}

/// The options of a verb, or of the top level, and its paths: one character
/// for each, `1` for a single value and `*` for several.
#[derive(Debug, Default)]
struct Context {
    opts: Vec<Opt>,
    slots: String,
}

/// duscope's grammar as the guard reads it: the verbs, and the options of
/// the top level (`""`) and of each verb with a way to the Trash.
#[derive(Debug)]
pub(crate) struct Grammar {
    verbs: Vec<String>,
    contexts: BTreeMap<String, Context>,
}

impl Grammar {
    /// The grammar `bin` prints of itself, in an empty environment and with
    /// no configuration file; why not where it cannot be read.
    pub(crate) fn read(bin: &Path) -> Result<Grammar, String> {
        let ask = |args: &[&str]| -> Result<String, String> {
            let shown = format!("duscope {}", args.join(" "));
            let out = crate::output(
                Command::new(bin)
                    .args(["--config", "none"])
                    .args(args)
                    .env_clear(),
            )
            .map_err(|e| format!("{} did not start: {e}", bin.display()))?;
            if !out.status.success() {
                return Err(format!("`{shown}` ended with {}", out.status));
            }
            String::from_utf8(out.stdout).map_err(|_| format!("`{shown}` printed no UTF-8"))
        };
        let fish = ask(&["completions", "fish"])?;
        Grammar::parse(&fish, |verb| {
            if verb.is_empty() {
                ask(&["--help"])
            } else {
                ask(&[verb, "--help"])
            }
        })
    }

    /// The grammar of the fish completions `fish`, refined by the help that
    /// `help` gives for a verb (`""` for the top level).
    fn parse(fish: &str, help: impl Fn(&str) -> Result<String, String>) -> Result<Grammar, String> {
        let mut verbs: Vec<String> = Vec::new();
        let mut contexts: BTreeMap<String, Context> = BTreeMap::new();
        for record in fish_records(fish)? {
            if record.first().map(String::as_str) != Some("complete") {
                continue;
            }
            let Some(entry) = Entry::of(&record)? else {
                continue;
            };
            let line = record.join(" ");
            if entry.longs.is_empty() && entry.shorts.is_empty() {
                let Some(verb) = entry.arg else {
                    return Err(format!("no option and no verb in `{line}`"));
                };
                if !entry.context.is_empty() {
                    return Err(format!(
                        "`{}` has verbs of its own, which the guard does not read: `{line}`",
                        entry.context
                    ));
                }
                verbs.push(name(&verb, &line)?.to_owned());
                continue;
            }
            let roles: Vec<Role> = entry
                .longs
                .iter()
                .map(|long| Role::of(long))
                .filter(|role| *role != Role::Plain)
                .collect();
            let role = match roles.as_slice() {
                [] => Role::Plain,
                [role] => *role,
                _ => return Err(format!("an option with two roles: `{line}`")),
            };
            if role.takes_value().is_some_and(|value| value != entry.takes) {
                return Err(format!("`{line}` takes what the guard does not expect"));
            }
            let context = contexts.entry(entry.context).or_default();
            for long in &entry.longs {
                if context.opts.iter().any(|opt| opt.longs.contains(long)) {
                    return Err(format!("--{long} twice: `{line}`"));
                }
            }
            for short in &entry.shorts {
                if context.opts.iter().any(|opt| opt.shorts.contains(short)) {
                    return Err(format!("-{short} twice: `{line}`"));
                }
            }
            context.opts.push(Opt {
                longs: entry.longs,
                shorts: entry.shorts,
                takes: if entry.takes {
                    Takes::One
                } else {
                    Takes::Nothing
                },
                role,
            });
        }
        if verbs.is_empty() || !contexts.contains_key("") {
            return Err("the completions name no verb, or no option of the top level".into());
        }
        if let Some(stray) = contexts
            .keys()
            .find(|ctx| !ctx.is_empty() && !verbs.contains(ctx))
        {
            return Err(format!("options of `{stray}`, which is no verb"));
        }
        // Read whole: the top level, and each verb with a way to the Trash.
        contexts.retain(|ctx, context| {
            ctx.is_empty()
                || ctx == "view"
                || ctx == "clean"
                || context.opts.iter().any(|opt| opt.role.opens())
        });
        for (ctx, context) in &mut contexts {
            let text = help(ctx)?;
            if ctx.is_empty() {
                listed(&text, &verbs)?;
            }
            refine(ctx, context, &text)?;
        }
        Ok(Grammar { verbs, contexts })
    }
}

/// One `complete` line of the fish completions.
struct Entry {
    /// The verb it is of, `""` for the top level.
    context: String,
    longs: Vec<String>,
    shorts: Vec<char>,
    /// Whether the option takes a value (`-r`).
    takes: bool,
    /// What it completes to (`-a`): a verb, or an option's values.
    arg: Option<String>,
}

impl Entry {
    /// The entry of the words of a `complete` line; `None` for one of the
    /// `help` verb, which prints help and runs nothing.
    fn of(record: &[String]) -> Result<Option<Entry>, String> {
        let line = record.join(" ");
        let (mut command, mut condition, mut arg) = (None, None, None);
        let (mut longs, mut shorts, mut takes) = (Vec::new(), Vec::new(), false);
        let mut at = 1;
        while let Some(word) = record.get(at) {
            match word.as_str() {
                "-r" => takes = true,
                "-f" | "-F" => {}
                flag @ ("-c" | "-n" | "-s" | "-l" | "-d" | "-a") => {
                    at += 1;
                    let Some(value) = record.get(at) else {
                        return Err(format!("{flag} ends `{line}`"));
                    };
                    match flag {
                        "-c" => command = Some(value.as_str()),
                        "-n" => condition = Some(value.as_str()),
                        "-s" => shorts.push(letter(value, &line)?),
                        "-l" => longs.push(name(value, &line)?.to_owned()),
                        "-a" => arg = Some(value.clone()),
                        _ => {}
                    }
                }
                other => return Err(format!("`{other}` in `{line}`")),
            }
            at += 1;
        }
        if command != Some("duscope") {
            return Err(format!("`{line}` completes no duscope"));
        }
        let context = match condition {
            Some("__fish_duscope_needs_command") => String::new(),
            Some(condition) => {
                let Some(rest) = condition.strip_prefix("__fish_duscope_using_subcommand ") else {
                    return Err(format!("the condition of `{line}`"));
                };
                let (verb, more) = rest.split_once("; ").unwrap_or((rest, ""));
                if verb == "help" {
                    return Ok(None);
                }
                if !more.is_empty() {
                    return Err(format!(
                        "`{verb}` has verbs of its own, which the guard does not read: `{line}`"
                    ));
                }
                name(verb, &line)?.to_owned()
            }
            None => return Err(format!("no condition in `{line}`")),
        };
        Ok(Some(Entry {
            context,
            longs,
            shorts,
            takes,
            arg,
        }))
    }
}

/// `text`, a verb or a long option's name: letters, digits and dashes,
/// which the script writes as they are in its patterns.
fn name<'t>(text: &'t str, line: &str) -> Result<&'t str, String> {
    let mut chars = text.chars();
    let first = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    if first && chars.all(|c| c.is_ascii_alphanumeric() || c == '-') {
        Ok(text)
    } else {
        Err(format!("`{text}` in `{line}`"))
    }
}

/// `text`, an option's letter: one letter or digit.
fn letter(text: &str, line: &str) -> Result<char, String> {
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Ok(c),
        _ => Err(format!("the letter `{text}` in `{line}`")),
    }
}

/// The lines of the fish script `text` as their words, its quotes and
/// escapes read as fish reads them, comments dropped.
fn fish_records(text: &str) -> Result<Vec<Vec<String>>, String> {
    let (mut records, mut words, mut word) = (Vec::new(), Vec::new(), String::new());
    let mut in_word = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' | ' ' | '\t' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
                if c == '\n' && !words.is_empty() {
                    records.push(std::mem::take(&mut words));
                }
            }
            '#' if !in_word => while chars.next_if(|c| *c != '\n').is_some() {},
            '\'' | '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        None => return Err("a quote that does not end".into()),
                        Some(q) if q == c => break,
                        Some('\\') => {
                            let escaped = |n: &char| {
                                *n == '\\' || *n == c || (c == '"' && matches!(*n, '$' | '\n'))
                            };
                            match chars.next_if(escaped) {
                                Some('\n') => {}
                                Some(n) => word.push(n),
                                None => word.push('\\'),
                            }
                        }
                        Some(other) => word.push(other),
                    }
                }
            }
            '\\' => {
                in_word = true;
                match chars.next() {
                    Some('\n') | None => {}
                    Some(n) => word.push(n),
                }
            }
            other => {
                in_word = true;
                word.push(other);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    if !words.is_empty() {
        records.push(words);
    }
    Ok(records)
}

/// Checks that the verbs `help`, the top level's help, lists by name are
/// `verbs`, those of the completions, which name each verb's visible aliases
/// as verbs of their own and leave out no hidden verb. The guard reads the
/// viewer and `clean` by their names, so a verb by another name (an alias,
/// or one the help hides) gives no grammar.
fn listed(help: &str, verbs: &[String]) -> Result<(), String> {
    let mut in_help = Vec::new();
    for line in help.lines() {
        let Some(spec) = line.strip_prefix("  ") else {
            continue;
        };
        let spec = spec.split("  ").next().unwrap_or_default();
        if !spec.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            continue;
        }
        if spec.contains([',', ' ']) {
            return Err(format!(
                "`duscope --help` lists the verb `{spec}`, by more than its name"
            ));
        }
        in_help.push(spec);
    }
    let mut in_completions: Vec<&str> = verbs.iter().map(String::as_str).collect();
    in_help.sort_unstable();
    in_completions.sort_unstable();
    if in_help == in_completions {
        Ok(())
    } else {
        Err(format!(
            "the completions name the verbs {}, and `duscope --help` lists {}: a verb by another \
             name (an alias, or one the help hides) the guard cannot read",
            in_completions.join(" "),
            in_help.join(" ")
        ))
    }
}

/// Refines `context`, the options of `ctx` as the completions name them, by
/// its help: what each takes, and its paths. The help must name the same
/// options, by their own long names and letters, with a value where the
/// completions say so.
fn refine(ctx: &str, context: &mut Context, help: &str) -> Result<(), String> {
    let shown = if ctx.is_empty() {
        "duscope --help".to_owned()
    } else {
        format!("duscope {ctx} --help")
    };
    let mut seen: BTreeMap<String, Takes> = BTreeMap::new();
    let mut slots = String::new();
    for line in help.lines() {
        let spec = line.trim_start_matches(' ');
        if !(2..=6).contains(&(line.len() - spec.len())) {
            continue;
        }
        let spec = spec.split("  ").next().unwrap_or_default();
        match spec.chars().next() {
            Some('-') => {
                let (names, values): (Vec<&str>, Vec<&str>) =
                    spec.split(' ').partition(|word| word.starts_with('-'));
                let takes = match values.as_slice() {
                    [] => Takes::Nothing,
                    _ if values.iter().any(|value| value.starts_with('[')) => Takes::Maybe,
                    [value] if value.starts_with('<') && value.ends_with('>') => Takes::One,
                    _ if values.iter().all(|value| value.starts_with('<')) => Takes::Many,
                    _ => return Err(format!("`{spec}` in `{shown}`")),
                };
                for name in names {
                    let name = name.trim_end_matches(',').trim_end_matches("...");
                    if seen.insert(name.to_owned(), takes).is_some() {
                        return Err(format!("{name} twice in `{shown}`"));
                    }
                }
            }
            Some('[' | '<') => slots.push(if spec.ends_with("...") { '*' } else { '1' }),
            _ => {}
        }
    }
    let mut named = 0;
    for opt in &mut context.opts {
        let keys = opt
            .longs
            .first()
            .map(|long| format!("--{long}"))
            .into_iter()
            .chain(opt.shorts.first().map(|short| format!("-{short}")));
        let mut takes = None;
        for key in keys {
            let Some(&found) = seen.get(&key) else {
                return Err(format!("{key} is in the completions, not in `{shown}`"));
            };
            if takes.is_some_and(|t| t != found)
                || (found == Takes::Nothing) != (opt.takes == Takes::Nothing)
            {
                return Err(format!(
                    "the completions and `{shown}` disagree on what {key} takes"
                ));
            }
            takes = Some(found);
            named += 1;
        }
        opt.takes = takes.unwrap_or(opt.takes);
    }
    if named != seen.len() {
        return Err(format!("`{shown}` names an option the completions do not"));
    }
    context.slots = slots;
    Ok(())
}

/// `text` quoted for the shell, between single quotes.
fn quoted(text: &[u8]) -> Vec<u8> {
    let mut out = vec![b'\''];
    for &byte in text {
        if byte == b'\'' {
            out.extend_from_slice(b"'\\''");
        } else {
            out.push(byte);
        }
    }
    out.push(b'\'');
    out
}

/// The script's function `func`: in the context `$ctx`, the kind (`k`) and
/// role (`r`) of the option `$1` whose names `names` gives; `k` empty where
/// the grammar names no such option.
fn kinds(grammar: &Grammar, func: &str, names: impl Fn(&Opt) -> Vec<String>) -> String {
    let mut out = format!("{func}() {{\n  r=\n  case $ctx in\n");
    for (ctx, context) in &grammar.contexts {
        let label = if ctx.is_empty() { "''" } else { ctx.as_str() };
        let _ = writeln!(out, "    {label})\n      case $1 in");
        let mut arms: BTreeMap<(&str, &str), Vec<String>> = BTreeMap::new();
        for opt in &context.opts {
            let arm = arms.entry((opt.takes.word(), opt.role.word())).or_default();
            arm.extend(names(opt));
        }
        for ((takes, role), names) in arms.into_iter().filter(|(_, n)| !n.is_empty()) {
            let role = if role.is_empty() {
                String::new()
            } else {
                format!(" r={role}")
            };
            let _ = writeln!(out, "        {}) k={takes}{role} ;;", names.join(" | "));
        }
        out.push_str("        *) k= ;;\n      esac ;;\n");
    }
    out.push_str("    *) k= ;;\n  esac\n}\n");
    out
}

/// The script's function `opens`: whether `$1` is spelled as a way to the
/// Trash anywhere in `grammar`, as the verb `view` or `clean`, or an option
/// that opens one, long or among letters.
fn opens(grammar: &Grammar) -> String {
    let mut words: Vec<String> = ["view", "clean"]
        .into_iter()
        .filter(|verb| grammar.verbs.iter().any(|v| v == verb))
        .map(str::to_owned)
        .collect();
    let mut letters = String::new();
    for context in grammar.contexts.values() {
        for opt in context.opts.iter().filter(|opt| opt.role.opens()) {
            for long in &opt.longs {
                words.extend([format!("--{long}"), format!("--{long}=*")]);
            }
            for &short in &opt.shorts {
                if !letters.contains(short) {
                    letters.push(short);
                }
            }
        }
    }
    words.sort_unstable();
    words.dedup();
    let mut out = String::from(
        "# Whether $1 is spelled as a way to the Trash anywhere in duscope's grammar.\nopens() {\n  case $1 in\n",
    );
    if !words.is_empty() {
        let _ = writeln!(out, "    {}) return 0 ;;", words.join(" | "));
    }
    out.push_str("    --*) return 1 ;;\n");
    if !letters.is_empty() {
        let _ = writeln!(out, "    -*[{letters}]*) return 0 ;;");
    }
    out.push_str("  esac\n  return 1\n}\n");
    out
}

/// The guard's text: a POSIX shell script that runs `real` with its
/// arguments, but refuses what the module's documentation lists, by
/// `grammar` and with `startup` the startup volume's devices.
fn script(
    real: &Path,
    startup: &[u64],
    grammar: &Result<Grammar, String>,
    known: Option<&str>,
) -> Vec<u8> {
    // BSD's stat on macOS; GNU's, which this module's tests use, elsewhere.
    let (device, identity) = if cfg!(target_os = "macos") {
        ("stat -L -f %d", "stat -L -f '%i %z %m'")
    } else {
        ("stat -L -c %d", "stat -L -c '%i %s %Y'")
    };
    let devices = startup.iter().fold(String::new(), |mut all, dev| {
        let _ = write!(all, " {dev}");
        all
    });
    // An identity that could not be read matches no binary.
    let known = known.unwrap_or("unknown");
    let mut text = b"#!/bin/sh\nbin=".to_vec();
    text.extend(quoted(real.as_os_str().as_bytes()));
    let head = HEAD
        .replace("@DEVICES@", &devices)
        .replace("@KNOWN@", known)
        .replace("@IDENTITY@", identity)
        .replace("@REFUSED@", &REFUSED.to_string());
    text.extend_from_slice(head.as_bytes());
    match grammar {
        Err(why) => {
            let why = format!(
                "the guard could not read duscope's options from it ({why}), so it cannot tell \
                 a command that may move an item to the Trash from one that cannot"
            );
            text.extend_from_slice(b"refuse ");
            text.extend(quoted(why.as_bytes()));
            text.push(b'\n');
        }
        Ok(grammar) => {
            let mut tables = format!(
                "# Whether $1 is one of duscope's verbs.\nis_verb() {{\n  case $1 in\n    {}) return 0 ;;\n  esac\n  return 1\n}}\n",
                grammar.verbs.join(" | ")
            );
            tables.push_str("# duscope's options, read from its completions and help.\n");
            tables.push_str(&kinds(grammar, "long", |opt| opt.longs.clone()));
            tables.push_str(&kinds(grammar, "short", |opt| {
                opt.shorts.iter().map(char::to_string).collect()
            }));
            tables.push_str(&opens(grammar));
            let top = grammar
                .contexts
                .get("")
                .map_or("", |context| context.slots.as_str());
            let _ = writeln!(tables, "topslots='{top}'");
            text.extend_from_slice(tables.as_bytes());
            text.extend_from_slice(BODY.replace("@DEVICE@", device).as_bytes());
        }
    }
    text
}

/// The script after `bin=`: what it refuses with, and the check that `bin`
/// is the binary its grammar was read from.
const HEAD: &str = r#"
startup='@DEVICES@ '
# Written by duscope-testkit (crates/duscope-testkit/src/guard.rs) for a build
# without debug assertions, whose duscope ignores DUSCOPE_TEST_TRASH: it runs
# duscope, but refuses a command that could move an item of the startup volume
# to the account's own Trash, and runs nothing.
refuse() {
  printf 'duscope-testkit: refused: %s. A build without debug assertions ignores DUSCOPE_TEST_TRASH, and the move would go to the account'\''s own Trash: run the tests in a debug build, or on a disk image (DUSCOPE_TEST_PLATFORM=1)\n' "$1" >&2
  exit @REFUSED@
}
# The grammar below is the binary's that had this inode, size and time.
[ "$(@IDENTITY@ -- "$bin" 2>/dev/null)" = '@KNOWN@' ] ||
  refuse "$bin is not the binary the guard read duscope's options from; the next test process writes the guard anew"
"#;

/// The script after the grammar: the arguments bound as clap binds them,
/// and what is refused.
const BODY: &str = r#"# Whether $1 lies on the startup volume, or its device cannot be read.
on_startup() {
  dev=$(@DEVICE@ -- "$1" 2>/dev/null) || return 0
  case $startup in *" $dev "*) return 0 ;; esac
  return 1
}
# What an option of role $1 opens or names.
role() {
  case $1 in
    viewer) if [ -z "$ctx" ]; then vtop=1; else vverb=1; fi ;;
    yes) yes=1 ;;
    delete) del=1 ;;
    keep) keep=1 ;;
    handle) handle=1 ;;
    saved) saved=1 ;;
    reach) reach=1 ;;
  esac
}
# The first argument the grammar does not name as the guard binds it, and the
# first such before the verb.
odd() {
  [ -n "$odd" ] || odd=$1
  [ -n "$ctx" ] || [ -n "$blind" ] || blind=$1
}
# $2, a value of an option of role $1: a root of the server is checked.
value() {
  [ "$1" = roots ] || return 0
  roots=$((roots + 1))
  [ "$mode" = check ] || return 0
  [ -e "$2" ] || refuse "mcp --allow-delete names the root $2, which is not there"
  if on_startup "$2"; then
    refuse "mcp --allow-delete could move what lies under $2, on the startup volume, to the Trash"
  fi
}
# $1 as duscope reads a path, by its components, in $item: a doubled / is one,
# and a trailing / or /. names what is before it, so a.bin/, a.bin/. and
# a.bin// are a.bin, which [ -e ] reads as no file (ENOTDIR) where a.bin is
# one. / stays itself.
lexical() {
  item=$1
  while :; do
    case $item in
      *//*) item=${item%%//*}/${item#*//} ;;
      ?*/) item=${item%/} ;;
      ?*/.) item=${item%/.} ;;
      *) return 0 ;;
    esac
  done
}
# $1, a path of the verb, or of the top level (where clap reads no verb while
# a path that takes more values is open).
positional() {
  if [ -z "$ctx" ]; then
    topn=$((topn + 1))
    slot=$topslots i=1
    while [ "$i" -lt "$topn" ] && [ "${#slot}" -gt 1 ]; do
      slot=${slot#?} i=$((i + 1))
    done
    case $slot in '*'*) ps=pos ;; *) ps=done ;; esac
  else
    verbn=$((verbn + 1))
  fi
  [ "$mode" = check ] || return 0
  lexical "$1"
  if [ -n "$acts" ] && { [ -e "$item" ] || [ -L "$item" ]; }; then
    if on_startup "$(dirname -- "$item")" || { [ ! -L "$item" ] && on_startup "$item"; }; then
      refuse "clean could move $1, which lies on the startup volume, to the Trash"
    fi
  fi
  if [ -n "$viewer$del" ]; then
    [ -e "$1" ] || refuse "$what names $1, which is no path here: what it shows may be a saved scan of a tree on the startup volume"
    if on_startup "$1"; then
      refuse "$what could move what lies under $1, on the startup volume, to the Trash"
    fi
  fi
  return 0
}
# A long option, $1 what follows its --.
long_arg() {
  long "${1%%=*}"
  ps=done
  case $k in
    '') odd "--$1"; return 0 ;;
    flag) case $1 in *=*) odd "--$1" ;; esac ;;
    maybe) odd "--$1" ;;
    many) [ "$r" = roots ] || odd "--$1" ;;
  esac
  role "$r"
  [ "$k" != flag ] || return 0
  case $1 in
    *=*) value "$r" "${1#*=}" ;;
    *) pend=1 pendk=$k pendr=$r ps=opt ;;
  esac
}
# Short options, $1 the letters after their -: flags up to one that takes a
# value, which takes the rest of the letters, or else the next argument. clap
# stops at a letter it does not know; the guard reads on, for a way to the
# Trash among the letters after it.
short_arg() {
  rest=$1
  ps=done
  while [ -n "$rest" ]; do
    c=${rest%"${rest#?}"}
    rest=${rest#?}
    short "$c"
    case $k in
      '') odd "-$c"; continue ;;
      flag) role "$r"; continue ;;
      maybe) odd "-$c" ;;
      many) [ "$r" = roots ] || odd "-$c" ;;
    esac
    role "$r"
    if [ -n "$rest" ]; then
      value "$r" "${rest#=}"
    else
      pend=1 pendk=$k pendr=$r ps=opt
    fi
    return 0
  done
}
# The arguments bound as clap binds them: options and their values, the verb
# (read where no value or open path is due, and not after --), and the paths.
bind() {
  ctx= trailing= pend= pendk= pendr= ps=done topn=0 verbn=0 roots=0
  for arg do
    if [ -n "$trailing" ]; then
      positional "$arg"
      continue
    fi
    if [ -n "$pend" ]; then
      case $arg in
        -?*) pend= ;;
        *)
          value "$pendr" "$arg"
          [ "$pendk" = many ] || pend= ps=done
          continue
          ;;
      esac
    fi
    case $arg in
      --) trailing=1 ps=done ;;
      --*) long_arg "${arg#--}" ;;
      -?*) short_arg "${arg#-}" ;;
      *)
        if [ -z "$ctx" ] && [ "$ps" = done ] && is_verb "$arg"; then
          if [ "$arg" = help ]; then
            helped=1
            return 0
          fi
          ctx=$arg
        else
          positional "$arg"
        fi
        ;;
    esac
  done
}
mode=count vtop= vverb= yes= keep= del= handle= saved= reach= odd= blind=
helped= acts= viewer= what=
bind "$@"
# Before the verb, clap may bind the words after an argument the grammar does
# not name as its values, and read the verb, and a way to the Trash, further on
# than the guard does: a word anywhere that may open one refuses the command.
if [ -n "$blind" ]; then
  for arg do
    if opens "$arg"; then
      refuse "$blind comes before the verb, and the guard cannot bind it as duscope does, so it cannot tell what clap reads $arg as: it may open a way to the Trash"
    fi
  done
fi
# clap's help verb prints help and runs nothing.
[ -z "$helped" ] || exec "$bin" "$@"
if [ "$ctx" = view ] || [ -n "$vtop$vverb" ]; then viewer=1; fi
# A move without a person: told yes; or with one: a typed yes.
if [ -z "$keep" ] && { [ -n "$yes" ] || { [ "$ctx" = clean ] && [ -t 0 ]; }; }; then
  acts=1
fi
[ -n "$viewer$acts$del" ] || exec "$bin" "$@"
if [ -n "$viewer" ]; then
  what="the viewer"
elif [ -n "$acts" ]; then
  what=clean
else
  what="mcp --allow-delete"
fi
if [ -n "$odd" ]; then
  refuse "$what could move items to the Trash, and the guard cannot bind $odd as duscope does: its completions name no such option here (hidden, an alias they leave out, or unknown), or it takes a value at times, or several at once"
fi
if [ -n "$acts" ] && [ -n "$handle" ]; then
  refuse "clean names its items by a handle (--from), whose paths the guard cannot read"
fi
if [ -n "$viewer" ] && [ -n "$saved" ]; then
  refuse "the viewer shows a saved scan (--scan), whose tree the guard cannot read"
fi
if [ -n "$viewer" ] && [ -n "$reach" ]; then
  refuse "the viewer follows symbolic links (--follow-symlinks), to trees the guard cannot read"
fi
if [ -n "$del" ] && [ "$roots" -eq 0 ]; then
  refuse "mcp --allow-delete names no root, so its client may name what it moves"
fi
mode=check
bind "$@"
# A viewer that names no tree shows the working directory.
if [ -n "$viewer" ]; then
  if { [ -n "$vtop" ] && [ "$topn" -eq 0 ]; } ||
    { { [ "$ctx" = view ] || [ -n "$vverb" ]; } && [ "$verbn" -eq 0 ]; }; then
    if on_startup .; then
      refuse "the viewer names no tree, so it shows the working directory, on the startup volume, and could move what lies under it to the Trash"
    fi
  fi
fi
exec "$bin" "$@"
"#;

#[cfg(test)]
mod tests {
    use super::{Grammar, REFUSED, Role, Takes, guarded, install, install_reading, install_with};
    use crate::TestEnv;
    use std::fmt::Write as _;
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::process::Output;
    use std::sync::OnceLock;

    /// The grammar of the duscope binary of this build, read once.
    fn grammar() -> &'static Result<Grammar, String> {
        static GRAMMAR: OnceLock<Result<Grammar, String>> = OnceLock::new();
        GRAMMAR.get_or_init(|| {
            let bin = crate::built_bin();
            assert!(
                bin.is_file(),
                "duscope-testkit: no duscope binary at {}: cargo builds it only when the run \
                 includes the duscope package's tests, so run this test with --workspace",
                bin.display()
            );
            Grammar::read(&bin)
        })
    }

    /// A guard in `env`'s directory in front of a program that writes the
    /// arguments it was given, one a line, to `ran` and exits 3; `startup`
    /// stands for the startup volume's devices.
    struct Guarded<'e> {
        env: &'e TestEnv,
        guard: PathBuf,
        real: PathBuf,
        ran: PathBuf,
    }

    impl<'e> Guarded<'e> {
        /// With the grammar of this build's duscope.
        fn new(env: &'e TestEnv, startup: &[u64]) -> Guarded<'e> {
            if let Err(why) = grammar() {
                panic!("the grammar of this build's duscope: {why}");
            }
            Guarded::with(env, startup, grammar())
        }

        fn with(
            env: &'e TestEnv,
            startup: &[u64],
            grammar: &Result<Grammar, String>,
        ) -> Guarded<'e> {
            let dir = env.tmp_dir().join("bin");
            fs::create_dir_all(&dir).unwrap();
            let ran = env.tmp_dir().join("ran");
            let real = dir.join("real duscope");
            crate::write_program(
                &real,
                format!(
                    "#!/bin/sh\nfor arg do printf '%s\\n' \"$arg\"; done > '{}'\nexit 3\n",
                    ran.display()
                )
                .as_bytes(),
            )
            .unwrap();
            let guard = install_with(&env.root().join("guard"), &real, startup, grammar).unwrap();
            Guarded {
                env,
                guard,
                real,
                ran,
            }
        }

        /// The guard run with `args` in `cwd`, stdin closed.
        fn run_in(&self, cwd: &Path, args: &[&str]) -> Output {
            let _ = fs::remove_file(&self.ran);
            crate::output(self.env.command(&self.guard).current_dir(cwd).args(args)).unwrap()
        }

        /// Whether `args`, run in `cwd`, were refused: the status, a line
        /// naming the refusal, and the program not run.
        fn refuses_in(&self, cwd: &Path, args: &[&str]) -> String {
            let out = self.run_in(cwd, args);
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            assert_eq!(out.status.code(), Some(REFUSED), "{args:?}: {stderr}");
            assert!(stderr.starts_with("duscope-testkit: refused: "), "{stderr}");
            assert!(!self.ran.exists(), "{args:?} ran");
            stderr
        }

        /// Whether `args`, run in `cwd`, ran, every one as given, with the
        /// program's own exit status.
        fn runs_in(&self, cwd: &Path, args: &[&str]) {
            let out = self.run_in(cwd, args);
            assert_eq!(
                out.status.code(),
                Some(3),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let ran = fs::read_to_string(&self.ran).unwrap();
            let expected: String = args.iter().flat_map(|arg| [arg, "\n"]).collect();
            assert_eq!(ran, expected);
        }

        /// [`Self::refuses_in`] the environment's working directory.
        fn refuses(&self, args: &[&str]) -> String {
            self.refuses_in(&self.env.work_dir(), args)
        }

        /// [`Self::runs_in`] the environment's working directory.
        fn runs(&self, args: &[&str]) {
            self.runs_in(&self.env.work_dir(), args);
        }
    }

    /// The device the environment's directories lie on, standing for the
    /// startup volume's.
    fn device(env: &TestEnv) -> u64 {
        fs::metadata(env.root()).unwrap().dev()
    }

    /// A directory elsewhere, on a device of its own on every OS, standing
    /// for a disk image's.
    const ELSEWHERE: &str = "/dev";

    fn text(path: &Path) -> &str {
        path.to_str().unwrap()
    }

    #[test]
    fn p5_test_07_a_clean_that_may_move_an_item_of_the_startup_volume_is_refused() {
        let env = TestEnv::new();
        let guarded = Guarded::new(&env, &[device(&env)]);
        let file = env.work_dir().join("a.bin");
        fs::write(&file, b"kept").unwrap();
        let said = guarded.refuses(&["clean", text(&file), "--yes", "--json"]);
        assert!(
            said.contains(&format!("clean could move {}, which", file.display())),
            "{said}"
        );
        // Named relative to the working directory, after a global flag.
        guarded.refuses(&["-q", "clean", "--yes", "a.bin"]);
        // By a handle, whose item the guard cannot see.
        guarded.refuses(&["clean", "--from", "0123abcd", "--yes"]);
        guarded.refuses(&["clean", "--from=0123abcd", "--yes"]);
        // With an option its completions do not name (`--dry-run` is hidden).
        let said = guarded.refuses(&["clean", "gone.bin", "--yes", "--dry-run"]);
        assert!(
            said.contains("cannot bind --dry-run as duscope does"),
            "{said}"
        );
        assert_eq!(fs::read(&file).unwrap(), b"kept");
        // A plan only, a permanent removal, a dry run, and a path that is
        // not there: none moves anything to the Trash.
        guarded.runs(&["clean", text(&file), "--json"]);
        guarded.runs(&["clean", text(&file), "--yes", "--permanent"]);
        guarded.runs(&["clean", text(&file), "--dry-run"]);
        guarded.runs(&["clean", "gone.bin", "--yes"]);
        // The path of the saved scan or the index is no item.
        guarded.runs(&["clean", "--scan", text(&file), "gone.bin", "--yes"]);
        // An item named like an option, after `--`, or like the verb.
        fs::write(env.work_dir().join("-n"), b"kept").unwrap();
        guarded.refuses(&["clean", "--yes", "--", "-n"]);
        fs::write(env.work_dir().join("clean"), b"kept").unwrap();
        guarded.refuses(&["clean", "clean", "--yes"]);
        // After `--` an argument is a path, whatever it is spelled.
        fs::write(env.work_dir().join("--dry-run"), b"kept").unwrap();
        guarded.refuses(&["clean", "--yes", "--", "--dry-run"]);
        // An item elsewhere, as on a disk image.
        guarded.runs(&["clean", "/dev/null", "--yes", "--json"]);
    }

    /// The viewer moves what is marked in it, however it is opened: `view`,
    /// or `scan`'s `-i`, spelled long, in a cluster of short flags, or
    /// before any verb, as `duscope -i` scans.
    #[test]
    fn p5_test_07_every_way_into_the_viewer_is_refused_on_the_startup_volume() {
        let env = TestEnv::new();
        let guarded = Guarded::new(&env, &[device(&env)]);
        let tree = env.work_dir();
        let tree = text(&tree);
        for args in [
            &["view", tree][..],
            &["scan", "-i", tree],
            &["scan", "--interactive", tree],
            &["scan", "-i", "--save", tree],
            &["scan", "--interactive", "--save", tree],
            &["scan", tree, "-qi"],
            &["-i", tree],
            &["-i", "--save", tree],
            &[tree, "-i"],
            &["-x", "-qi", tree],
            &["--interactive", tree],
            &["-i"],
            &["scan", "-i", "--save"],
        ] {
            let said = guarded.refuses(args);
            assert!(said.contains(": the viewer "), "{args:?}: {said}");
        }
        // After a letter the grammar does not name, before the verb.
        let said = guarded.refuses(&["-x", "-ri", tree]);
        assert!(said.contains("-r comes before the verb"), "{said}");
        // No viewer: a scan without `-i`, long flags that hold an i, and an
        // `-i` after `--`, which is a path.
        guarded.runs(&["scan", tree, "-x", "--save"]);
        guarded.runs(&["scan", tree, "--index-dir", tree, "--json"]);
        guarded.runs(&["scan", "--", "-i"]);
    }

    #[test]
    fn p5_test_07_the_viewer_and_a_server_that_moves_are_refused_on_the_startup_volume() {
        let env = TestEnv::new();
        let guarded = Guarded::new(&env, &[device(&env)]);
        let tree = env.work_dir();
        let said = guarded.refuses(&["view", text(&tree)]);
        assert!(
            said.contains(&format!(
                "the viewer could move what lies under {},",
                tree.display()
            )),
            "{said}"
        );
        guarded.refuses(&["view"]);
        guarded.refuses(&["view", "--scan", "latest"]);
        guarded.refuses(&["view", ELSEWHERE, "--scan", "latest"]);
        guarded.refuses(&["view", ELSEWHERE, "--follow-symlinks"]);
        guarded.refuses(&["view", "0123abcd"]);
        guarded.refuses(&["mcp", "--roots", text(&tree), "--allow-delete"]);
        guarded.refuses(&["mcp", "--allow-delete", "--roots", "/nowhere"]);
        // A server that offers no deletion, and the other verbs.
        guarded.runs(&["mcp", "--roots", text(&tree)]);
        guarded.runs(&["scan", text(&tree), "--save"]);
        guarded.runs(&["explain", text(&tree), "--json"]);
        guarded.runs(&["schema", "clean", "--yes"]);
    }

    /// The routes round two left open: a viewer that names no tree shows the
    /// working directory, whatever the values of its options name; and every
    /// root of a server counts, in either spelling.
    #[test]
    fn p5_test_07_a_viewer_with_no_tree_and_every_root_are_checked() {
        let env = TestEnv::new();
        let guarded = Guarded::new(&env, &[device(&env)]);
        let tree = env.work_dir();
        let tree = text(&tree);
        for args in [
            &["scan", "-i", "--save", "--exclude", ELSEWHERE][..],
            &["view", "--exclude-from", "/dev/null"],
            &["view", "--ignore-from", "/dev/null"],
            &["-i", "--exclude", ELSEWHERE],
        ] {
            let said = guarded.refuses(args);
            assert!(
                said.contains("shows the working directory"),
                "{args:?}: {said}"
            );
        }
        let roots = format!("--roots={tree}");
        for args in [
            &["mcp", "--allow-delete", &roots, "--roots", ELSEWHERE][..],
            &["mcp", "--allow-delete", "--roots", ELSEWHERE, &roots],
            &["mcp", "--allow-delete", "--roots", ELSEWHERE, tree],
            &[
                "mcp",
                "--roots",
                ELSEWHERE,
                "--allow-delete",
                "--roots",
                tree,
            ],
        ] {
            let said = guarded.refuses(args);
            assert!(
                said.contains(&format!("under {tree}, on")),
                "{args:?}: {said}"
            );
        }
        // Off the startup volume, as on a disk image: the tree named, or the
        // working directory where none is.
        guarded.runs(&["view", ELSEWHERE]);
        guarded.runs(&["scan", "-i", ELSEWHERE, "--exclude-from", "/dev/null"]);
        guarded.runs_in(Path::new(ELSEWHERE), &["scan", "-i", "--exclude", tree]);
        guarded.runs_in(Path::new(ELSEWHERE), &["view", "--ignore-from", tree]);
        guarded.runs(&["mcp", "--allow-delete", "--roots", ELSEWHERE, "/dev/fd"]);
        guarded.runs(&["mcp", "--allow-delete", "--roots=/dev"]);
    }

    /// A value is bound as clap binds it, attached or not, at the end of a
    /// cluster of letters, and the letters of a value open nothing: `-o`
    /// takes a value, `-b` and `-0` none.
    #[test]
    fn p5_test_07_values_are_bound_as_clap_binds_them() {
        let env = TestEnv::new();
        let guarded = Guarded::new(&env, &[device(&env)]);
        let tree = env.work_dir();
        let tree = text(&tree);
        let file = env.tmp_dir().join("in").join("list.json");
        let attached = format!("-o{}", file.display());
        let clustered = format!("-b0o{}", file.display());
        let equals = format!("-o={}", file.display());
        for args in [
            &["top", tree, &attached][..],
            &["scan", tree, &attached],
            &[tree, &attached],
            &["scan", tree, &clustered],
            &["scan", tree, "-qo", text(&file)],
            &["scan", tree, &equals],
            &["scan", tree, "-b", "-0", "-o", text(&file)],
            &["clean", tree, &clustered],
            &["--config", "view", tree],
        ] {
            guarded.runs(args);
        }
        // The viewer elsewhere, its output on the startup volume.
        guarded.runs(&["view", ELSEWHERE, &clustered]);
        guarded.runs(&["view", ELSEWHERE, "-o", tree]);
        // An -i among the letters before the one that takes the value, after
        // a value, or where a value is due, which clap reads as an option; a
        // viewer whose path is a value shows the working directory.
        for args in [
            &["scan", tree, "-bio", text(&file)][..],
            &["scan", tree, "--output", "-i"],
            &["scan", tree, "-o", text(&file), "-i"],
            &["-qio", tree],
            &["scan", "-io", tree],
        ] {
            guarded.refuses(args);
        }
    }

    /// An argument duscope's completions do not name, where the command
    /// may move an item: a hidden option, or an unknown one, long or a
    /// letter. Where it may not, the same arguments run.
    #[test]
    fn p5_test_07_an_option_the_grammar_does_not_name_is_refused_where_the_command_moves() {
        let env = TestEnv::new();
        let guarded = Guarded::new(&env, &[device(&env)]);
        let tree = env.work_dir();
        let tree = text(&tree);
        for args in [
            &["view", ELSEWHERE, "--test-now", "2030-01-01T00:00:00Z"][..],
            &["view", ELSEWHERE, "--provider", "posix"],
            &[
                "mcp",
                "--allow-delete",
                "--roots",
                ELSEWHERE,
                "--log-level",
                "warn",
            ],
            &["view", ELSEWHERE, "--no-such-option"],
            &["view", ELSEWHERE, "--json=yes"],
            &["scan", ELSEWHERE, "-iZ"],
            &["scan", ELSEWHERE, "-Zi"],
            &["-i", ELSEWHERE, "--clone"],
        ] {
            let said = guarded.refuses(args);
            assert!(said.contains("cannot bind"), "{args:?}: {said}");
        }
        guarded.runs(&["scan", tree, "--save", "--test-now", "2030-01-01T00:00:00Z"]);
        guarded.runs(&["mcp", "--roots", tree, "--log-level", "warn"]);
        guarded.runs(&["scan", tree, "-Z"]);
    }

    /// Before the verb, an argument the completions do not name may take
    /// the next word as its value, as the hidden `--test-now` does: clap then
    /// reads `top` as that value and `-i` as the top level's viewer. A word
    /// anywhere after it that may open a way to the Trash refuses the
    /// command, whatever the guard reads as the verb.
    #[test]
    fn p5_test_07_an_argument_the_grammar_does_not_name_before_the_verb_refuses_every_way() {
        let env = TestEnv::new();
        let guarded = Guarded::new(&env, &[device(&env)]);
        let tree = env.work_dir();
        let tree = text(&tree);
        for args in [
            &["--test-now", "top", "-i", "--save", tree][..],
            &["--test-now", "clean", "-i", tree],
            &["--test-now", "help", "-i"],
            &["-Z", "top", "-qi", tree],
            &["--no-such-option", "top", "view", tree],
            &["--provider", "fallback", "top", tree, "--interactive"],
            &["--test-now", "top", "clean", tree, "--yes"],
            &["--test-now", "x", "mcp", "--roots", tree, "--allow-delete"],
        ] {
            let said = guarded.refuses(args);
            assert!(said.contains("comes before the verb"), "{args:?}: {said}");
        }
        // No way to the Trash among its words; the value attached; or after
        // the verb, where clap reads no verb.
        guarded.runs(&["--test-now", "2030-01-01T00:00:00Z", "top", tree, "--json"]);
        guarded.runs(&["--test-now=2030-01-01T00:00:00Z", "top", tree]);
        guarded.runs(&["top", tree, "--test-now", "2030-01-01T00:00:00Z", "view"]);
    }

    /// The guard knows the viewer and `clean` by their names, so a verb the
    /// completions name and the help does not list by its name alone gives
    /// no grammar: an alias, which the completions name as a verb of its
    /// own, a verb reached by a flag too, and a hidden verb.
    #[test]
    fn p5_test_07_a_verb_by_another_name_gives_no_grammar() {
        let fish = |verbs: &[&str]| {
            let mut fish = String::from(
                "complete -c duscope -n \"__fish_duscope_needs_command\" -s h -l help -d 'Help'\n",
            );
            for verb in verbs {
                let _ = write!(
                    fish,
                    "complete -c duscope -n \"__fish_duscope_needs_command\" -f -a \"{verb}\" \
                     -d 'The viewer'\ncomplete -c duscope -n \"__fish_duscope_using_subcommand \
                     {verb}\" -s h -l help -d 'Help'\n"
                );
            }
            fish
        };
        let help = |listed: &'static str| {
            move |verb: &str| -> Result<String, String> {
                Ok(if verb.is_empty() {
                    format!(
                        "Usage: duscope [COMMAND]\n\nCommands:\n{listed}\n\nOptions:\n  -h, --help\n"
                    )
                } else {
                    "Usage: duscope view\n\nOptions:\n  -h, --help\n".to_owned()
                })
            }
        };
        assert!(Grammar::parse(&fish(&["view"]), help("  view  The viewer")).is_ok());
        for (verbs, listed, why) in [
            (
                &["view", "v"][..],
                "  view  The viewer [aliases: v]",
                "lists view",
            ),
            (&["view"], "  view, -V  The viewer", "by more than its name"),
            (&["view", "debug"], "  view  The viewer", "lists view"),
        ] {
            let parsed = Grammar::parse(&fish(verbs), help(listed));
            let said = parsed.expect_err(listed);
            assert!(said.contains(why), "{listed}: {said}");
        }
    }

    /// Where the help says an option of a verb with a way to the Trash takes
    /// a value at times, or several at once, the guard cannot bind what
    /// follows it as clap does, and refuses the command.
    #[test]
    fn p5_test_07_an_option_whose_values_vary_is_refused_where_the_command_moves() {
        let fish = "\
complete -c duscope -n \"__fish_duscope_needs_command\" -s h -l help -d 'Print help'
complete -c duscope -n \"__fish_duscope_needs_command\" -f -a \"view\" -d 'The viewer'
complete -c duscope -n \"__fish_duscope_using_subcommand view\" -l envelope -d 'A VERB, or none' -r
complete -c duscope -n \"__fish_duscope_using_subcommand view\" -l pair -d 'Two values' -r
complete -c duscope -n \"__fish_duscope_using_subcommand view\" -s h -l help -d 'Print help'
";
        let help = |verb: &str| -> Result<String, String> {
            Ok(if verb.is_empty() {
                "Usage: duscope [COMMAND]\n\nCommands:\n  view  The viewer\n\nOptions:\n  -h, \
                 --help\n          Print help\n"
            } else {
                "Usage: duscope view [OPTIONS] [PATH]\n\nArguments:\n  [PATH]\n\nOptions:\n      \
                 --envelope [<VERB>]\n          A VERB, or none\n      --pair <A> <B>\n  -h, --help\n"
            }
            .to_owned())
        };
        let parsed = Grammar::parse(fish, help);
        let grammar = parsed.as_ref().unwrap();
        let view = &grammar.contexts["view"];
        let takes: Vec<_> = view.opts.iter().map(|opt| opt.takes).collect();
        assert_eq!(takes, [Takes::Maybe, Takes::Many, Takes::Nothing]);
        assert_eq!(view.slots, "1");
        let env = TestEnv::new();
        let guarded = Guarded::with(&env, &[device(&env)], &parsed);
        guarded.runs(&["view", ELSEWHERE]);
        guarded.refuses(&["view", ELSEWHERE, "--envelope"]);
        guarded.refuses(&["view", "--envelope", ELSEWHERE]);
        guarded.refuses(&["view", ELSEWHERE, "--pair", "a", "b"]);
        // Completions and help that disagree, a line the guard cannot read,
        // and verbs of a verb: no grammar.
        let wrong = |verb: &str| -> Result<String, String> {
            help(verb).map(|text| text.replace("--pair <A> <B>", "--pair"))
        };
        assert!(Grammar::parse(fish, wrong).is_err());
        let odd = fish.replace("-d 'Two values' -r", "-d 'Two values' -x");
        assert!(Grammar::parse(&odd, help).is_err());
        let nested = format!(
            "{fish}complete -c duscope -n \"__fish_duscope_using_subcommand view; and not \
             __fish_seen_subcommand_from map\" -f -a \"map\"\n"
        );
        assert!(Grammar::parse(&nested, help).is_err());
    }

    /// A guard that could not read the grammar refuses every command, and
    /// one in front of a binary other than the one it read it from refuses
    /// every command until it is written anew.
    #[test]
    fn p5_test_07_the_guard_fails_closed() {
        let env = TestEnv::new();
        let missing = Guarded::with(&env, &[], &Err("no binary".into()));
        let said = missing.refuses(&["top", "--json"]);
        assert!(said.contains("could not read duscope's options from it (no binary)"));
        missing.refuses(&["--version"]);
        let guarded = Guarded::new(&env, &[]);
        guarded.runs(&["top", "--json"]);
        let mut real = fs::read(&guarded.real).unwrap();
        real.extend_from_slice(b"# rebuilt\n");
        crate::write_program(&guarded.real, &real).unwrap();
        let said = guarded.refuses(&["top", "--json"]);
        assert!(said.contains("is not the binary the guard read"), "{said}");
        // A binary rebuilt while the guard reads its options gives none.
        let changed = install_reading(&env.root().join("changed"), &guarded.real, &[], |real| {
            let mut text = fs::read(real).unwrap();
            text.extend_from_slice(b"# rebuilt again\n");
            crate::write_program(real, &text).unwrap();
            Grammar::read(&crate::built_bin())
        })
        .unwrap();
        let script = fs::read_to_string(&changed).unwrap();
        assert!(
            script.contains("changed while the guard read them"),
            "{script}"
        );
        Guarded {
            guard: changed,
            ..guarded
        }
        .refuses(&["top", "--json"]);
        // Read from the binary itself: one that is not there gives none.
        let none = install(&env.root().join("none"), Path::new("/nowhere/duscope"), &[]);
        let script = fs::read_to_string(none.unwrap()).unwrap();
        assert!(
            script.contains(r"could not read duscope'\''s options from it (/nowhere/duscope "),
            "{script}"
        );
    }

    /// The grammar read from this build's duscope: its verbs, and the
    /// options of the top level and of each verb with a way to the Trash, by
    /// long name or letter, what each takes and is; the options the
    /// completions leave out are none of them.
    #[test]
    fn p5_test_07_the_grammar_is_the_one_the_binary_prints() {
        let grammar = grammar().as_ref().unwrap();
        for verb in ["scan", "view", "clean", "mcp", "top", "schema", "help"] {
            assert!(grammar.verbs.iter().any(|v| v == verb), "{verb}");
        }
        let read: Vec<&str> = grammar.contexts.keys().map(String::as_str).collect();
        assert_eq!(read, ["", "clean", "mcp", "scan", "view"]);
        let find = |ctx: &str, key: &str| {
            grammar.contexts[ctx]
                .opts
                .iter()
                .find(|opt| match key.strip_prefix("--") {
                    Some(long) => opt.longs.iter().any(|l| l == long),
                    None => key.chars().nth(1).is_some_and(|c| opt.shorts.contains(&c)),
                })
                .map(|opt| (opt.takes, opt.role))
        };
        let (flag, one) = (
            Some((Takes::Nothing, Role::Plain)),
            Some((Takes::One, Role::Plain)),
        );
        for (ctx, key, found) in [
            ("clean", "--yes", Some((Takes::Nothing, Role::Yes))),
            ("clean", "--permanent", Some((Takes::Nothing, Role::Keep))),
            ("clean", "--from", Some((Takes::One, Role::Handle))),
            ("clean", "--scan", Some((Takes::One, Role::Saved))),
            ("clean", "--output", one),
            ("clean", "-o", one),
            ("clean", "-b", flag),
            ("clean", "-0", flag),
            ("clean", "-v", flag),
            ("clean", "-q", flag),
            ("clean", "--dry-run", None),
            ("mcp", "--roots", Some((Takes::Many, Role::Roots))),
            (
                "mcp",
                "--allow-delete",
                Some((Takes::Nothing, Role::Delete)),
            ),
            ("mcp", "--log-level", None),
            ("scan", "-i", Some((Takes::Nothing, Role::Viewer))),
            (
                "scan",
                "--interactive",
                Some((Takes::Nothing, Role::Viewer)),
            ),
            ("scan", "--save", flag),
            ("scan", "--exclude", one),
            (
                "scan",
                "--follow-symlinks",
                Some((Takes::Nothing, Role::Reach)),
            ),
            ("scan", "--test-now", None),
            ("", "-i", Some((Takes::Nothing, Role::Viewer))),
            ("", "-o", one),
            ("", "-r", None),
            ("view", "--exclude-from", one),
            ("view", "--ignore-from", one),
            ("view", "--scan", Some((Takes::One, Role::Saved))),
            ("view", "--provider", None),
        ] {
            assert_eq!(find(ctx, key), found, "{ctx} {key}");
        }
        let slots: Vec<&str> = grammar
            .contexts
            .values()
            .map(|c| c.slots.as_str())
            .collect();
        assert_eq!(slots, ["1", "*", "", "1", "1"]);
    }

    #[test]
    fn p5_test_07_off_the_startup_volume_every_command_runs_with_its_arguments() {
        let env = TestEnv::new();
        // A device no directory here lies on.
        let guarded = Guarded::new(&env, &[device(&env).wrapping_add(1)]);
        let tree = env.work_dir();
        let file = tree.join("a.bin");
        fs::write(&file, b"kept").unwrap();
        guarded.runs(&["clean", text(&file), "--yes", "--json"]);
        guarded.runs(&["view", text(&tree)]);
        guarded.runs(&["view"]);
        guarded.runs(&["mcp", "--roots", text(&tree), "--allow-delete"]);
        // Each argument as it was given, quotes, spaces and patterns kept.
        guarded.runs(&["top", "a b", "'q'", "\"$HOME\"", "*", "x\ny", ""]);
        guarded.runs(&["help", "view", "-i"]);
        guarded.runs(&[]);
    }

    /// The tests run duscope through the guard in a build without debug
    /// assertions on macOS, and in no other.
    #[test]
    fn p5_test_07_the_guard_is_on_in_a_build_without_debug_assertions_on_macos_alone() {
        for (macos, debug_assertions, on) in [
            (true, false, true),
            (true, true, false),
            (false, false, false),
            (false, true, false),
        ] {
            assert_eq!(
                guarded(macos, debug_assertions),
                on,
                "macOS {macos}, debug assertions {debug_assertions}"
            );
        }
        let on = cfg!(target_os = "macos") && !cfg!(debug_assertions);
        assert_eq!(super::ACTIVE, on);
        let (real, bin) = (crate::built_bin(), crate::duscope_bin());
        if on {
            assert_eq!(bin, real.with_file_name("duscope-testkit").join("duscope"));
            let script = String::from_utf8(fs::read(&bin).unwrap()).unwrap();
            assert!(
                script.contains(&format!("\nbin='{}'\n", real.display())),
                "{script}"
            );
            assert!(script.contains("\nis_verb() {\n"), "{script}");
        } else {
            assert_eq!(bin, real);
        }
    }

    #[test]
    fn p5_test_07_a_guard_already_written_is_kept_and_another_replaced() {
        let env = TestEnv::new();
        let dir = env.root().join("guard");
        let real = Path::new("/nowhere/duscope");
        let first = install(&dir, real, &[1, 2]).unwrap();
        let written = fs::metadata(&first).unwrap();
        assert_eq!(written.mode() & 0o777, 0o755);
        assert_eq!(install(&dir, real, &[1, 2]).unwrap(), first);
        assert_eq!(fs::metadata(&first).unwrap().ino(), written.ino());
        install(&dir, real, &[3]).unwrap();
        assert_ne!(fs::metadata(&first).unwrap().ino(), written.ino());
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["duscope"]);
    }

    /// The startup volume's devices are those of `/` and of the data volume
    /// beside it, and a guard written with them refuses a clean of a test's
    /// own file where, and only where, the file lies on one of them: on a Mac
    /// whose TMPDIR lies on the startup volume, as it does by default, every
    /// test's.
    #[cfg(target_os = "macos")]
    #[test]
    fn p5_test_07_macos_the_guard_refuses_what_lies_on_the_startup_volume() {
        let env = TestEnv::new();
        let startup = super::startup_devices();
        for mount in super::STARTUP {
            let dev = fs::metadata(mount).unwrap().dev();
            assert!(startup.contains(&dev), "{mount}: {startup:?}");
        }
        let guarded = Guarded::new(&env, &startup);
        let file = env.work_dir().join("a.bin");
        fs::write(&file, b"kept").unwrap();
        let args = ["clean", text(&file), "--yes"];
        if startup.contains(&device(&env)) {
            guarded.refuses(&args);
        } else {
            guarded.runs(&args);
        }
    }

    /// `clean <spelling> --yes`, in the working directory where `a.bin` is a
    /// file on the startup volume, is refused: duscope reads a path by its
    /// components, so a trailing `/` or `/.` or a doubled `/` names `a.bin`
    /// itself, which `[ -e ]` reads as no file (ENOTDIR).
    fn refuses_spelling(spelling: &str) {
        let env = TestEnv::new();
        let guarded = Guarded::new(&env, &[device(&env)]);
        let file = env.work_dir().join("a.bin");
        fs::write(&file, b"kept").unwrap();
        let said = guarded.refuses(&["clean", spelling, "--yes", "--json"]);
        assert!(
            said.contains(&format!("clean could move {spelling}, which")),
            "{said}"
        );
        assert_eq!(fs::read(&file).unwrap(), b"kept");
    }

    #[test]
    fn p5_test_08a_a_file_named_with_a_trailing_slash_is_refused() {
        refuses_spelling("a.bin/");
    }

    #[test]
    fn p5_test_08a_a_file_named_with_a_trailing_slash_and_dot_is_refused() {
        refuses_spelling("a.bin/.");
    }

    #[test]
    fn p5_test_08a_a_file_named_with_a_doubled_slash_is_refused() {
        refuses_spelling("a.bin//");
    }

    #[test]
    fn p5_test_08a_a_file_named_from_dot_with_a_trailing_slash_is_refused() {
        refuses_spelling("./a.bin/");
    }

    /// The guard reads each spelling of an item as the duscope it guards
    /// does: in front of this build's binary, a plan (`--json --no-input`,
    /// never `--yes`) names `a.bin` for every spelling of it and no item for
    /// one of a path that is not there; in front of a program that records
    /// what it is given, the same spelling with `--yes` is refused exactly
    /// where the plan names an item. The startup volume stands for the
    /// environment's device, so a refusal means the guard read the item.
    #[test]
    fn p5_test_08a_the_guard_reads_each_spelling_as_the_binary_it_guards_does() {
        let env = TestEnv::new();
        let work = env.work_dir();
        let file = work.join("a.bin");
        fs::write(&file, b"kept").unwrap();
        let saved = crate::output(env.cmd().arg("scan").arg(&work).arg("--save")).unwrap();
        assert!(
            saved.status.success(),
            "{}",
            String::from_utf8_lossy(&saved.stderr)
        );
        if let Err(why) = grammar() {
            panic!("the grammar of this build's duscope: {why}");
        }
        let real = install_with(
            &env.root().join("real-guard"),
            &crate::built_bin(),
            &[device(&env)],
            grammar(),
        )
        .unwrap();
        let recorded = Guarded::new(&env, &[device(&env)]);
        let named = format!(
            "\"path\":\"{}\"",
            fs::canonicalize(&file).unwrap().display()
        );
        let rows: [(&str, bool); 8] = [
            ("a.bin", true),
            ("a.bin/", true),
            ("a.bin/.", true),
            ("a.bin//", true),
            ("./a.bin/", true),
            ("./a.bin", true),
            ("gone.bin", false),
            ("gone.bin/", false),
        ];
        for (spelling, moves) in rows {
            let out = crate::output(env.command(&real).current_dir(&work).args([
                "clean",
                spelling,
                "--json",
                "--no-input",
            ]))
            .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_ne!(out.status.code(), Some(REFUSED), "{spelling}: {stderr}");
            assert_eq!(
                stdout.contains(&named) && stdout.contains("\"action\":\"trash\""),
                moves,
                "{spelling}: {stdout}{stderr}"
            );
            assert_eq!(stdout.matches("\"action\":").count(), usize::from(moves));
            assert_eq!(fs::read(&file).unwrap(), b"kept", "{spelling}");
            let args = ["clean", spelling, "--yes", "--json"];
            if moves {
                recorded.refuses_in(&work, &args);
            } else {
                recorded.runs_in(&work, &args);
            }
        }
    }
}
