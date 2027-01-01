//! The configuration file, `config.toml`.
//!
//! It is `$XDG_CONFIG_HOME/duscope/config.toml`, or
//! `~/.config/duscope/config.toml` when that is unset (on macOS too), or the
//! file `--config` or `DUSCOPE_CONFIG` names; `none` in either reads no
//! file. `[defaults]` holds flag defaults under the flags' long names,
//! `[excludes]` patterns every scan leaves out, and `[classes]` and
//! `[caches]` extra rule tables. The binary applies them below the flags and
//! the environment: flag > environment > file > built-in.
//!
//! There is no per-tree configuration file: one found inside a scanned tree
//! would be configuration read from untrusted data.
//!
//! In an MCP tool call ([`crate::live::checked`]) the file may lie within the
//! server's roots, where a client may have written it, or made it a link or a
//! FIFO. It is then found and read as the user's git configuration is: walked
//! to through [`crate::live::leads`], so that one within the roots leads only
//! within them, and read through descriptors, a regular file of at most
//! [`CHECKED_CAP`] bytes. Where it lies within the roots, the files it names
//! lead only within them too.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use toml::Spanned;

use crate::CoreError;
use crate::rules::{LineStarts, line_of};

/// The value of `--config` or `DUSCOPE_CONFIG` that reads no file.
pub const NONE: &str = "none";

/// Where the configuration comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSource {
    /// `none`: the built-in defaults alone.
    None,
    /// The default path, which need not exist.
    Default(PathBuf),
    /// A file `--config` or `DUSCOPE_CONFIG` names, which must exist.
    Named(PathBuf),
}

impl ConfigSource {
    /// `--config` first, then `DUSCOPE_CONFIG`, then the default path under
    /// `XDG_CONFIG_HOME` or `HOME`, each a [`base_dir`]. `env` reads a
    /// variable; the binary passes `std::env::var_os`.
    pub fn locate(flag: Option<&OsStr>, env: impl Fn(&str) -> Option<OsString>) -> ConfigSource {
        let named = flag
            .map(OsStr::to_owned)
            .or_else(|| env("DUSCOPE_CONFIG").filter(|v| !v.is_empty()));
        if let Some(named) = named {
            return if named == NONE {
                ConfigSource::None
            } else {
                ConfigSource::Named(PathBuf::from(named))
            };
        }
        let base = base_dir(&env, "XDG_CONFIG_HOME")
            .or_else(|| base_dir(&env, "HOME").map(|home| home.join(".config")));
        match base {
            Some(base) => ConfigSource::Default(base.join("duscope").join("config.toml")),
            None => ConfigSource::None,
        }
    }
}

/// A base directory from the environment: the variable `name`, which `env`
/// reads, when it holds an absolute path. An empty or relative one is none,
/// as the XDG Base Directory specification has it for its variables, and as
/// duscope takes `HOME` too: a relative one would put the configuration file
/// and the index directory under whatever the working directory is.
pub fn base_dir(env: impl Fn(&str) -> Option<OsString>, name: &str) -> Option<PathBuf> {
    env(name).map(PathBuf::from).filter(|dir| dir.is_absolute())
}

/// A value from the file, with the line it is on, so that a value the
/// binary refuses can be reported where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting<T> {
    /// The value.
    pub value: T,
    /// The 1-based line of its key.
    pub line: usize,
}

/// `[defaults]`: the defaults of the flags of the same names. The binary
/// checks the values of the enumerated ones.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Defaults {
    /// `--threads`.
    pub threads: Option<Setting<u64>>,
    /// `--theme`: a pack's name, or a theme file's path (relative to the
    /// configuration file's directory).
    pub theme: Option<Setting<String>>,
    /// `--color-by`.
    pub color_by: Option<Setting<String>>,
    /// `--format`.
    pub format: Option<Setting<String>>,
    /// `--limit`.
    pub limit: Option<Setting<u64>>,
    /// `--size`.
    pub size: Option<Setting<String>>,
    /// `--attrs`.
    pub attrs: Option<Setting<String>>,
    /// `--clones`, or `--no-clones` when false.
    pub clones: Option<Setting<bool>>,
    /// `--max-age`, which arrives with the index reader.
    pub max_age: Option<Setting<String>>,
    /// `--index-dir` (relative to the configuration file's directory), which
    /// arrives with the index writer.
    pub index_dir: Option<Setting<PathBuf>>,
}

/// The configuration: what the file says, or nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    /// The file it was read from, when one was.
    pub file: Option<PathBuf>,
    /// `[defaults]`.
    pub defaults: Defaults,
    /// `[excludes] patterns`: `--exclude` patterns every scan applies.
    pub excludes: Vec<String>,
    /// `[classes] extra`: a classes table merged over the vendored one
    /// (relative to the configuration file's directory).
    pub classes_extra: Option<PathBuf>,
    /// `[caches] extra`: a caches table merged over the vendored one.
    pub caches_extra: Option<PathBuf>,
    /// The lines the three values above are on, for a message about one.
    pub lines: Lines,
}

/// The line of each of the configuration's lists and files, for a message
/// about one of them, which names `file:line` as one about a `[defaults]`
/// key does ([`Config::at`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lines {
    /// The line of each `[excludes] patterns` pattern, in their order.
    pub excludes: Vec<usize>,
    /// The line of `[classes] extra`.
    pub classes_extra: Option<usize>,
    /// The line of `[caches] extra`.
    pub caches_extra: Option<usize>,
}

/// The file as written.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    #[serde(default)]
    defaults: DefaultsFile,
    #[serde(default)]
    excludes: ExcludesFile,
    #[serde(default)]
    classes: ExtraFile,
    #[serde(default)]
    caches: ExtraFile,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DefaultsFile {
    threads: Option<Spanned<u64>>,
    theme: Option<Spanned<String>>,
    color_by: Option<Spanned<String>>,
    format: Option<Spanned<String>>,
    limit: Option<Spanned<u64>>,
    size: Option<Spanned<String>>,
    attrs: Option<Spanned<String>>,
    clones: Option<Spanned<bool>>,
    max_age: Option<Spanned<String>>,
    index_dir: Option<Spanned<PathBuf>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExcludesFile {
    #[serde(default)]
    patterns: Vec<Spanned<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExtraFile {
    extra: Option<Spanned<PathBuf>>,
}

/// The most read of the configuration, and of a file it names, in an MCP
/// tool call: what a scan's option files are read to, a hundred times the
/// largest real one.
pub const CHECKED_CAP: u64 = 1 << 20;

/// The most path components the directory rules of a classes table may
/// hold in an MCP tool call, and the most names a caches table's rules may
/// ([`crate::rules::Classes::parse`], [`crate::rules::Caches::parse`]). Each
/// is compiled to its own matcher, which holds up to about 160 KiB once
/// matched (P5-SEC-08): at 4,096, over 600 MiB through one call. The
/// vendored tables hold 12 and 19, a real one tens. Also the most globs a
/// call's `exclude` and `glob` arguments hold together, and the
/// configuration's `[excludes]` in a call: each glob of a set holds about
/// 5 KiB while the set is parsed, however short, so 65,536 one-byte globs
/// held over 300 MiB. From a shell a table is compiled whole, and nothing is
/// counted.
pub const CHECKED_GLOBS: usize = 1024;

/// The most glob text an MCP tool call compiles from one source, in bytes:
/// its own `exclude` and `glob` arguments together, a classes table's
/// directory rules, a caches table's names, and the configuration's
/// `[excludes]`. Counted before anything is compiled, so that it bounds
/// what parsing the globs holds, about 0.9 KiB for each byte, as well as
/// the time a call's matching takes. A real source holds a few KiB at most.
/// From a shell nothing is counted.
pub const CHECKED_GLOB_TEXT: usize = 64 << 10;

/// The most workers a scan runs in an MCP tool call, whatever the
/// configuration's `threads` asks: the most a platform's default picks.
/// Each keeps a lazy DFA of the configuration's `[excludes]`, so the
/// workers multiply what they hold.
pub const CHECKED_THREADS: usize = 32;

impl Config {
    /// Reads the configuration `source` names. A missing default file is
    /// the built-in defaults; a missing named file is an error. In an MCP
    /// tool call, as `load_checked` reads it.
    pub fn load(source: &ConfigSource) -> Result<Config, CoreError> {
        let (path, required) = match source {
            ConfigSource::None => return Ok(Config::default()),
            ConfigSource::Default(path) => (path, false),
            ConfigSource::Named(path) => (path, true),
        };
        if crate::live::is_checked() {
            return Config::load_checked(path, required);
        }
        match std::fs::read_to_string(path) {
            Ok(text) => Config::parse(&text, path),
            Err(e) if !required && e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(CoreError::ConfigRead {
                file: path.display().to_string(),
                source: e,
            }),
        }
    }

    /// [`Config::load`] in an MCP tool call. `path` is walked to as the
    /// user's git configuration is ([`crate::live::leads`]): wherever it
    /// lies, until a name on the way lies within the roots, from where it
    /// leads only within them. It is then read through descriptors, a
    /// regular file of at most [`CHECKED_CAP`] bytes.
    ///
    /// A default file that leads out of the roots, or is not a regular file,
    /// is the built-in defaults, as a missing one is; a named file that does
    /// is the one [`CoreError::ConfigRead`]. Where the file lies within the
    /// roots a client may have written it, so each file it names
    /// (`[classes] extra`, `[caches] extra`) must lead only within them too,
    /// and one that does not is the configuration's one error, whatever its
    /// path. The user's own names one as it is, to be read as its verb reads
    /// it.
    ///
    /// A call stopped before the file is read reads nothing more: it goes on
    /// with the built-in defaults to its verb's own point of no return, its
    /// answer already sent or not owed.
    fn load_checked(path: &Path, required: bool) -> Result<Config, CoreError> {
        let stopped = |e: &io::Error| e.kind() == io::ErrorKind::Interrupted;
        let failed = |source| CoreError::ConfigRead {
            file: path.display().to_string(),
            source,
        };
        let read = crate::live::leads(path, false).and_then(|found| {
            let bytes = crate::live::read_regular(&found, CHECKED_CAP, true)?;
            let text = String::from_utf8(bytes).map_err(|_| {
                // What read_to_string says.
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "stream did not contain valid UTF-8",
                )
            })?;
            Ok((found, text))
        });
        let (found, text) = match read {
            Ok(read) => read,
            Err(e) if stopped(&e) => return Ok(Config::default()),
            Err(e) if !required && absent(&e) => return Ok(Config::default()),
            Err(e) => return Err(failed(e)),
        };
        let mut config = Config::parse(&text, path)?;
        let theirs = crate::live::within(&found);
        for extra in [&mut config.classes_extra, &mut config.caches_extra]
            .into_iter()
            .flatten()
        {
            match crate::live::leads(extra, theirs) {
                Ok(found) => *extra = found,
                Err(e) if stopped(&e) => return Ok(Config::default()),
                Err(_) if !theirs => {}
                Err(_) => return Err(failed(io::ErrorKind::NotFound.into())),
            }
        }
        Ok(config)
    }

    /// Parses the text of the file at `path`; relative paths in it are
    /// taken from the file's directory.
    pub fn parse(text: &str, path: &Path) -> Result<Config, CoreError> {
        let file = path.display().to_string();
        let parsed: ConfigFile = toml::from_str(text).map_err(|e| CoreError::Config {
            file: file.clone(),
            line: e.span().map_or(1, |span| line_of(text, &span)),
            message: e.message().to_owned(),
        })?;
        // Each value's line, from one pass over the text: a lookup from its
        // start for each of many patterns would be quadratic in the file.
        let starts = LineStarts::new(text);
        let dir = path.parent().unwrap_or(Path::new(""));
        let relative = |p: PathBuf| if p.is_absolute() { p } else { dir.join(p) };
        let d = parsed.defaults;
        // An empty `index_dir` names no directory: refused, at its line,
        // rather than read as the file's own directory.
        let index_dir = match d.index_dir.map(|s| setting(&starts, s)) {
            Some(dir) if dir.value.as_os_str().is_empty() => {
                return Err(CoreError::Config {
                    file,
                    line: dir.line,
                    message: EMPTY_INDEX_DIR.to_owned(),
                });
            }
            index_dir => index_dir.map(|mut dir| {
                dir.value = relative(dir.value);
                dir
            }),
        };
        let defaults = Defaults {
            threads: d.threads.map(|s| setting(&starts, s)),
            // A name stays a name; a path (it has a separator) is relative to
            // the file.
            theme: d.theme.map(|s| {
                let mut theme = setting(&starts, s);
                if theme.value.contains('/') {
                    theme.value = relative(PathBuf::from(&theme.value)).display().to_string();
                }
                theme
            }),
            color_by: d.color_by.map(|s| setting(&starts, s)),
            format: d.format.map(|s| setting(&starts, s)),
            limit: d.limit.map(|s| setting(&starts, s)),
            size: d.size.map(|s| setting(&starts, s)),
            attrs: d.attrs.map(|s| setting(&starts, s)),
            clones: d.clones.map(|s| setting(&starts, s)),
            max_age: d.max_age.map(|s| setting(&starts, s)),
            index_dir,
        };
        let line = |span: std::ops::Range<usize>| starts.line(&span);
        let lines = Lines {
            excludes: parsed
                .excludes
                .patterns
                .iter()
                .map(|p| line(p.span()))
                .collect(),
            classes_extra: parsed.classes.extra.as_ref().map(|e| line(e.span())),
            caches_extra: parsed.caches.extra.as_ref().map(|e| line(e.span())),
        };
        Ok(Config {
            file: Some(path.to_owned()),
            defaults,
            excludes: parsed
                .excludes
                .patterns
                .into_iter()
                .map(Spanned::into_inner)
                .collect(),
            classes_extra: parsed.classes.extra.map(|e| relative(e.into_inner())),
            caches_extra: parsed.caches.extra.map(|e| relative(e.into_inner())),
            lines,
        })
    }

    /// Where a value on `line` is, for a message: `file:line`.
    pub fn at(&self, line: usize) -> String {
        let file = self
            .file
            .as_deref()
            .map_or_else(|| "config.toml".to_owned(), |f| f.display().to_string());
        format!("{file}:{line}")
    }
}

/// Whether a read of the default file in an MCP tool call found no regular
/// file to read: nothing there, a way out of the roots, a directory, or
/// another kind of file (a FIFO, a device), as
/// [`crate::live::read_regular`] refuses them.
fn absent(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::IsADirectory | io::ErrorKind::InvalidInput
    )
}

/// The message of a configuration whose `index_dir` is empty, which names
/// no directory: refused, at the key's line, rather than read as the
/// configuration file's own directory.
pub const EMPTY_INDEX_DIR: &str = "[defaults] index_dir is empty, which names no directory";

/// A value of the file with the line its key is on.
fn setting<T>(starts: &LineStarts, spanned: Spanned<T>) -> Setting<T> {
    let line = starts.line(&spanned.span());
    Setting {
        value: spanned.into_inner(),
        line,
    }
}

#[cfg(test)]
mod tests;
