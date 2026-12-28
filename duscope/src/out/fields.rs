//! `--fields` and `--detail`: which fields of each row a list writes, and
//! in what order, under JSON, `ndjson` and `--plain`. Tables keep their
//! columns.

use std::borrow::Cow;
use std::collections::HashSet;

use duscope_core::envelope::{Envelope, Listing, json};
use serde::Serialize;
use serde::ser::SerializeMap;
use serde_json::{Map, Value};

use super::Row;
use crate::verbs::{Exit, Failure};

/// The fields a scan with `--attrs basic` holds no value for.
const ATTR_FIELDS: [&str; 5] = ["atime", "btime", "mode", "uid", "gid"];

/// What `--fields` and `--detail` ask for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fields {
    /// `--fields help`: list the verb's fields, and nothing else.
    Help,
    /// `--detail`: every field.
    Detail,
    /// `--fields a,b,c`: these, in this order.
    Named(Vec<String>),
}

impl Fields {
    /// The flags' choice; `None` keeps each format's own fields.
    pub fn from_flags(fields: Option<&str>, detail: bool) -> Option<Fields> {
        match fields.map(str::trim) {
            Some("help") => Some(Fields::Help),
            // Each name once, in the order first given: an MCP client's
            // `fields` is any number of names, and searching those kept for
            // each took tens of seconds over a 1 MiB message (P5-SEC-08).
            Some(list) => {
                let mut seen = HashSet::new();
                Some(Fields::Named(
                    list.split(',')
                        .map(str::trim)
                        .filter(|f| !f.is_empty() && seen.insert(*f))
                        .map(str::to_owned)
                        .collect(),
                ))
            }
            None => detail.then_some(Fields::Detail),
        }
    }
}

/// The fields `fields` names for rows of type `T`: every one with
/// `--detail`, those named otherwise; `unknown_field` for a name `T` does
/// not have.
pub fn chosen<T: Row>(fields: &Fields, verb: &str) -> Result<Option<Vec<&'static str>>, Failure> {
    match fields {
        Fields::Help => Ok(None),
        Fields::Detail => Ok(Some(T::NAMES.to_vec())),
        Fields::Named(names) if names.is_empty() => {
            Err(
                Failure::new(Exit::Usage, "usage", "--fields names no field").hint(format!(
                    "Run duscope {verb} --fields help to list the fields"
                )),
            )
        }
        Fields::Named(names) => names
            .iter()
            .map(|name| {
                T::NAMES
                    .iter()
                    .copied()
                    .find(|known| known == name)
                    .ok_or_else(|| unknown::<T>(name, verb))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
    }
}

/// `unknown_field`: `name` is not one of `T`'s fields.
fn unknown<T: Row>(name: &str, verb: &str) -> Failure {
    Failure::new(
        Exit::Usage,
        "unknown_field",
        format!(
            "{verb} rows have no field {name:?}; they have {}",
            T::NAMES.join(", ")
        ),
    )
    .hint(format!(
        "Run duscope {verb} --fields help to list the fields"
    ))
}

/// `attrs_not_collected` when `chosen` names a field a basic scan holds no
/// value for, and the scan is one (`attrs` its `scan.attrs`).
pub fn check_attrs(chosen: &[&str], attrs: &str, named: bool) -> Result<(), Failure> {
    match chosen.iter().find(|f| ATTR_FIELDS.contains(f)) {
        Some(field) if named && attrs == "basic" => Err(Failure::new(
            Exit::Runtime,
            "attrs_not_collected",
            format!("--fields {field} needs --attrs full, which this scan did not collect"),
        )
        .hint("Rerun the command with --attrs full")),
        _ => Ok(()),
    }
}

/// A row as an object of its fields.
pub fn object(row: &impl Serialize) -> Map<String, Value> {
    match serde_json::to_value(row) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// A row written with the chosen fields only, in their order; a field it
/// leaves out (`name_raw` for a UTF-8 name) stays out.
#[derive(Debug)]
pub struct Selected<'a> {
    row: Map<String, Value>,
    fields: &'a [&'static str],
}

impl Serialize for Selected<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        for field in self.fields {
            if let Some(value) = self.row.get(*field) {
                map.serialize_entry(field, value)?;
            }
        }
        map.end()
    }
}

/// `row` cut to `fields`.
pub fn selected<'f>(row: &impl Serialize, fields: &'f [&'static str]) -> Selected<'f> {
    Selected {
        row: object(row),
        fields,
    }
}

/// `envelope` with each row cut to `fields`.
pub fn select<'f, T: Row>(
    envelope: &Envelope<T>,
    fields: &'f [&'static str],
) -> Envelope<Selected<'f>> {
    let entries = envelope
        .entries
        .iter()
        .map(|row| selected(row, fields))
        .collect();
    Envelope {
        ok: envelope.ok,
        schema_version: envelope.schema_version,
        tool: envelope.tool,
        scan: envelope.scan.clone(),
        query: envelope.query.clone(),
        entries,
        returned_count: envelope.returned_count,
        total_count: envelope.total_count,
        truncated: envelope.truncated,
        next_cursor: envelope.next_cursor.clone(),
        warnings: envelope.warnings.clone(),
        next: envelope.next.clone(),
    }
}

/// `listing` with each row cut to `fields`.
pub fn select_listing<'f, T: Row>(
    listing: &Listing<T>,
    fields: &'f [&'static str],
) -> Listing<Selected<'f>> {
    let entries = listing
        .entries
        .iter()
        .map(|row| Selected {
            row: object(row),
            fields,
        })
        .collect();
    Listing {
        ok: listing.ok,
        schema_version: listing.schema_version,
        tool: listing.tool,
        query: listing.query.clone(),
        entries,
        returned_count: listing.returned_count,
        total_count: listing.total_count,
        truncated: listing.truncated,
        next_cursor: listing.next_cursor.clone(),
        warnings: listing.warnings.clone(),
        next: listing.next.clone(),
    }
}

/// A row's `--plain` record of `fields`: a field `--plain` writes anyway
/// as it writes it (bytes as integers, paths by their bytes), another from
/// its JSON value (a string as it is, a list or an object as its compact
/// JSON, null empty). Each is then written as every field is
/// ([`super::format::record`]).
pub fn plain<'r, T: Row>(row: &'r T, fields: &[&'static str]) -> Vec<Cow<'r, [u8]>> {
    let own = row.plain();
    let mut own: Vec<Option<Cow<'r, [u8]>>> = own.into_iter().map(Some).collect();
    let mut json: Option<Map<String, Value>> = None;
    fields
        .iter()
        .map(|field| {
            if let Some(i) = T::FIELDS.iter().position(|f| f == field)
                && let Some(Some(value)) = own.get_mut(i).map(Option::take)
            {
                return value;
            }
            let json = json.get_or_insert_with(|| object(row));
            Cow::Owned(text(json.get(*field).unwrap_or(&Value::Null)).into_bytes())
        })
        .collect()
}

/// A JSON value as `--plain` writes it: a list or an object as its compact
/// JSON, so that a path in a list that holds a comma stays one item.
fn text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => json::to_string(value).unwrap_or_default(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::Fields;

    /// P5-SEC-08: each name once, in the order first given, in time linear
    /// in the names: an MCP client's `fields` of 150,000 distinct names (a
    /// 1 MiB message) took 23 s when each was searched for among those kept,
    /// and 50,000 given twice took 26 s in a debug build.
    #[test]
    fn p5_sec_08_fields_are_deduplicated_in_linear_time() {
        assert_eq!(
            Fields::from_flags(Some(" size, path,,size ,name,path"), false),
            Some(Fields::Named(vec![
                "size".into(),
                "path".into(),
                "name".into()
            ]))
        );
        let names: Vec<String> = (0..50_000).map(|n| format!("f{n}")).collect();
        let list = names.join(",") + "," + &names.join(",");
        let began = Instant::now();
        let fields = Fields::from_flags(Some(&list), false);
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "{:?}",
            began.elapsed()
        );
        assert_eq!(fields, Some(Fields::Named(names)));
    }
}
