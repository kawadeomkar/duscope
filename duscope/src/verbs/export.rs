//! `export`: a saved scan written for other tools, in the format
//! `--format` names: `ncdu` (JSON, for `ncdu -f`), `gpscan`
//! (GrandPerspective's gzip XML), `qdirstat` (QDirStat's cache file), or
//! `ndjson` and `csv` (a row an entry). The scan is the newest saved one
//! that holds the path, or one run for the verb and saved first, as for the
//! list verbs; the export is of the path's entry and what is under it. The
//! format goes to stdout or the `-o` file, a line for people to stderr.

// GrandPerspective and QDirStat are names, not code.
#![allow(clippy::doc_markdown)]

use std::fs::File;
use std::io::{self, IsTerminal};
use std::path::Path;

use clap::ValueEnum;

use duscope_core::CoreError;
use duscope_core::index::IndexVolume;
use duscope_core::interchange::{flat, gpscan, ncdu, qdirstat};
use duscope_core::query::TreeView;

use super::source::{self, attrs_of_named, core_failure};
use super::{Exit, Failure};
use crate::cli::ExportArgs;
use crate::out::{self, FormatArg, Output, stderr_line, thousands};

/// `export`.
pub fn run(
    args: &ExportArgs,
    format: Option<FormatArg>,
    index_dir: Option<&Path>,
    output: &Output,
) -> Result<(), Failure> {
    let Some(
        format @ (FormatArg::Ncdu
        | FormatArg::Gpscan
        | FormatArg::Qdirstat
        | FormatArg::Ndjson
        | FormatArg::Csv),
    ) = format
    else {
        return Err(Failure::new(
            Exit::Usage,
            "usage",
            "export writes --format ncdu, gpscan, qdirstat, ndjson or csv",
        )
        .hint("Rerun duscope export with --format ncdu, or another of the five"));
    };
    let name = format
        .to_possible_value()
        .map_or_else(String::new, |v| v.get_name().to_owned());
    // Before any scan, and before anything is written. Held to the end, past
    // the export's own write.
    let _held = not_to_a_terminal(format, &name, output)?;
    let source = source::source(&args.walk, &args.index, index_dir)?;
    let warnings = source.warnings(&args.walk);
    let indexed = source.indexed("export", &args.walk, &[])?;
    let (index, base) = (&*indexed.index, indexed.base);
    // Before any output, and before the entry is read as a directory: the
    // rows the export reads, held to the layout.
    duscope_core::interchange::held(index, base).map_err(core_failure)?;
    // ncdu, GrandPerspective and QDirStat open a directory's tree.
    let tree = matches!(
        format,
        FormatArg::Ncdu | FormatArg::Gpscan | FormatArg::Qdirstat
    );
    if tree && !index.node(base).is_dir() {
        return Err(Failure::new(
            Exit::Usage,
            "usage",
            format!(
                "export --format {name} writes a directory's tree, and {} is a file",
                String::from_utf8_lossy(&duscope_core::query::abs_path(index, base))
            ),
        )
        .hint("Rerun duscope export with the directory that holds it, or --format ndjson"));
    }
    // Before any output, so an -o file is left as it was. An import holds
    // the owners and modes its file gave (ncdu's -e), and no rerun adds
    // them.
    if format == FormatArg::Qdirstat && !index.holds_modes() {
        if index.imported() {
            return Err(no_owners(index));
        }
        let lacks = core_failure(CoreError::AttrsNotCollected("export --format qdirstat"));
        return Err(attrs_of_named(lacks, &args.walk, &args.index, false));
    }
    let version = env!("CARGO_PKG_VERSION");
    // An index error is the export's failure; a write error is the
    // output's, which ends quietly on a closed pipe. An -o file is written
    // whole or not at all.
    let mut failed = None;
    let mut rows = 0;
    let written = output.sink(|out| {
        let written = match format {
            FormatArg::Ncdu => {
                let opts = ncdu::NcduOpts {
                    progver: version,
                    timestamp: index.meta().started_at.div_euclid(1_000_000_000),
                };
                ncdu::write_counted(index, base, &opts, out)
            }
            FormatArg::Gpscan => {
                let opts = gpscan_opts(index, base, &args.walk, version);
                gpscan::write_counted(index, base, &opts, out)
            }
            FormatArg::Qdirstat => qdirstat::write_counted(index, base, version, out),
            FormatArg::Csv => flat::write_counted(index, base, flat::Flat::Csv, out),
            _ => flat::write_counted(index, base, flat::Flat::Ndjson, out),
        };
        match written {
            Ok(written) => {
                rows = written;
                Ok(())
            }
            Err(CoreError::ExportWrite(e)) => Err(e),
            Err(e) => {
                failed = Some(core_failure(e));
                Err(io::Error::other("the index could not be read"))
            }
        }
    });
    if let Some(failure) = failed {
        return Err(failure);
    }
    written?;
    if !output.quiet {
        out::warn(&warnings);
        // The rows the format wrote: every entry from the exported one
        // down, but those a .gpscan leaves out.
        stderr_line(&format!(
            "exported {} entries as {name} · {}",
            thousands(rows),
            indexed.label
        ));
    }
    Ok(())
}

/// `export --format qdirstat`'s refusal of an import whose file gave no
/// owners and modes: an export with `ncdu -e` gives them, which no rerun of
/// the import adds.
fn no_owners(index: &duscope_core::index::Index) -> Failure {
    Failure::new(
        Exit::Runtime,
        "attrs_not_collected",
        format!(
            "export --format qdirstat needs each entry's owner and mode, and saved scan {} holds \
             none: it is an import ({}) of a file that gave none",
            index.meta().scan_id,
            index.meta().source
        ),
    )
    .hint(
        "Export the tree again with ncdu -e -o FILE and import that file, or scan it with \
         duscope scan --save --attrs full",
    )
}

/// The open of the `-o` file, held until the export is written, or the
/// refusal of a terminal: stdout where there is no `-o` file, or the `-o`
/// file as its open reaches it (`/dev/tty`, or `/dev/stdout` where stdout is
/// one). Every format is data for another tool, its names byte for byte,
/// which a terminal would act on rather than show, so none is written to
/// one, and nothing in it is escaped. The `-o` file is opened as
/// [`Output::sink`] first opens it ([`duscope_walk::open_to_write_no_wait`]:
/// neither made nor emptied, without waiting, never taken as the
/// controlling terminal), and its descriptor asked. A FIFO nobody reads
/// fails that open, and the export waits for its reader as before; one that
/// has a reader is held open here, so that reader sees no writer leave
/// before the export's own has written.
fn not_to_a_terminal(
    format: FormatArg,
    name: &str,
    output: &Output,
) -> Result<Option<File>, Failure> {
    let (terminal, held) = match &output.file {
        Some(path) => match duscope_walk::open_to_write_no_wait(path) {
            Ok(file) => (file.is_terminal(), Some(file)),
            Err(_) => (false, None),
        },
        None => (io::stdout().is_terminal(), None),
    };
    if !terminal {
        return Ok(held);
    }
    let (what, extension) = match format {
        FormatArg::Gpscan => (
            "a .gpscan file is gzip, which a terminal cannot show".to_owned(),
            "gpscan",
        ),
        _ => (
            format!(
                "export --format {name} is data for another tool, which a terminal cannot show \
                 byte for byte"
            ),
            match format {
                FormatArg::Ncdu => "json",
                FormatArg::Qdirstat => "cache",
                FormatArg::Csv => "csv",
                _ => "ndjson",
            },
        ),
    };
    Err(Failure::new(Exit::Usage, "usage", what).hint(format!(
        "Rerun duscope export --format {name} with -o FILE.{extension}, or into a pipe"
    )))
}

/// What `ScanInfo` says: the volume the exported entry lies on at the
/// scan's start, and the measure. The volume is the one on the device of
/// the entry's directory (`dirs.dev`), as `scan.volumes` finds it
/// ([`source::device_of`]): of those on that device (a device mounted
/// twice has two), the one mounted deepest at or above the path, at its
/// mount point; else, where the path reaches the volume by other means, as
/// macOS's firmlinks do (on a scan of `/`, the Data volume holds `/Users`,
/// outside its mount point `/System/Volumes/Data`), the first, at `/`.
/// Where no volume is on that device (an import's), the one with the
/// longest mount point above the path, else the root's, at `/`.
fn gpscan_opts(
    index: &duscope_core::index::Index,
    base: u32,
    walk: &crate::cli::WalkArgs,
    version: &'static str,
) -> gpscan::GpscanOpts {
    let path = duscope_core::query::abs_path(index, base);
    let volumes = index.volumes();
    let dev = source::device_of(index, base);
    let on: Vec<&IndexVolume> = volumes.iter().filter(|v| Some(v.dev) == dev).collect();
    let every: Vec<&IndexVolume> = volumes.iter().collect();
    let (volume_path, volume) = match (deepest_above(&on, &path), on.first()) {
        (Some(v), _) => (v.mount_point.clone(), Some(v)),
        (None, Some(&v)) => (b"/".to_vec(), Some(v)),
        (None, None) => match deepest_above(&every, &path) {
            Some(v) => (v.mount_point.clone(), Some(v)),
            None => (b"/".to_vec(), volumes.first()),
        },
    };
    let apparent = super::scan::size_kind(walk) == duscope_core::query::SizeKind::Apparent;
    gpscan::GpscanOpts {
        apparent,
        volume_path,
        volume_size: volume.and_then(|v| v.total_bytes).unwrap_or(0),
        free_space: volume.and_then(|v| v.free_bytes).unwrap_or(0),
        scan_time_ns: index.meta().started_at,
        app_version: version,
    }
}

/// Of the volumes `of`, the one mounted deepest at or above `path`.
fn deepest_above<'v>(of: &[&'v IndexVolume], path: &[u8]) -> Option<&'v IndexVolume> {
    of.iter()
        .copied()
        .filter(|v| {
            path.starts_with(&v.mount_point)
                && (path.len() == v.mount_point.len()
                    || v.mount_point.ends_with(b"/")
                    || path.get(v.mount_point.len()) == Some(&b'/'))
        })
        .max_by_key(|v| v.mount_point.len())
}
