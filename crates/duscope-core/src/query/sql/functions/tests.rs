//! P5-CORE-14: the functions against `SQLite`'s own of the same names, and
//! their stop at the deadline.

use std::time::{Duration, Instant};

use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestRunner};
use rusqlite::Connection;
use rusqlite::types::{ToSqlOutput, Value, ValueRef};

use super::register;
use crate::query::sql::{LIMITS, one};

/// A connection under the sandbox's limits, with `SQLite`'s functions, or
/// with these until `deadline`.
fn connection(deadline: Option<Instant>) -> Connection {
    let db = Connection::open_in_memory().unwrap();
    for (limit, value) in LIMITS {
        db.set_limit(limit, value).unwrap();
    }
    if let Some(deadline) = deadline {
        register(&db, deadline).unwrap();
    }
    db
}

/// What `SELECT sql` gives for `arguments`: its type and bytes, or its
/// error's code and message.
fn answer(db: &Connection, sql: &str, arguments: &[Argument]) -> Result<String, String> {
    let run = || -> rusqlite::Result<String> {
        let mut stmt = one(db, &format!("SELECT {sql}"))?.unwrap();
        for (at, argument) in (1..).zip(arguments) {
            // Text that is not UTF-8 is text too.
            let value = match argument {
                Argument::Text(bytes) => ToSqlOutput::Borrowed(ValueRef::Text(bytes)),
                Argument::Other(value) => ToSqlOutput::Borrowed(value.into()),
            };
            stmt.raw_bind_parameter(at, value)?;
        }
        let mut rows = stmt.raw_query();
        let row = rows.next()?.unwrap();
        Ok(format!("{:?}", row.get_ref(0)?))
    };
    run().map_err(|e| format!("{:?}: {e}", e.sqlite_error_code()))
}

#[derive(Debug, Clone)]
enum Argument {
    Text(Vec<u8>),
    Other(Value),
}

/// Short bytes of few kinds, so that arguments hold each other's often:
/// letters of both cases, the wildcards and the characters of a `[…]`,
/// NUL, whole characters of two to four bytes, and their parts.
fn bytes() -> impl Strategy<Value = Vec<u8>> {
    let piece = prop_oneof![
        8 => prop::sample::select(b"aAbBz019 ".to_vec()).prop_map(|b| vec![b]),
        4 => prop::sample::select(b"%_*?[]^-\\".to_vec()).prop_map(|b| vec![b]),
        1 => Just(vec![0]),
        2 => prop::sample::select(vec!['é', 'É', 'ß', '€', '\u{fffd}', '\u{10ffff}'])
            .prop_map(|c| c.to_string().into_bytes()),
        1 => prop::sample::select(vec![0x80, 0xa9, 0xc3, 0xc0, 0xed, 0xe2, 0xf4, 0xf8, 0xfe, 0xff])
            .prop_map(|b| vec![b]),
    ];
    prop::collection::vec(piece, 0..8).prop_map(|pieces| pieces.concat())
}

fn argument() -> impl Strategy<Value = Argument> {
    prop_oneof![
        8 => bytes().prop_map(Argument::Text),
        3 => bytes().prop_map(|b| Argument::Other(Value::Blob(b))),
        1 => Just(Argument::Other(Value::Null)),
        1 => prop_oneof![-20i64..20, any::<i64>()].prop_map(|n| Argument::Other(Value::Integer(n))),
        1 => prop_oneof![(-40i32..40).prop_map(|n| f64::from(n) / 8.0), any::<f64>()]
            .prop_map(|x| Argument::Other(Value::Real(x))),
    ]
}

/// A text and a pattern of the same few pieces, so that many match.
fn matched() -> impl Strategy<Value = [Argument; 2]> {
    // Either case, what patterns are made of, characters of more than a
    // byte; then a surrogate in three bytes and in four, what SQLite reads it as, a lead byte alone,
    // and continuation bytes alone.
    let text = prop::sample::select(vec![
        "a".as_bytes(),
        b"a",
        b"A",
        b"b",
        b"B",
        b"%",
        b"_",
        b"]",
        b"-",
        b"^",
        b"\\",
        "é".as_bytes(),
        "€".as_bytes(),
        b"\xed\xa0\x80",
        b"\xf0\x8d\xa0\x80",
        "\u{fffd}".as_bytes(),
        b"\xc3",
        b"\x84",
    ]);
    let wild = prop::sample::select(vec![
        "%", "%", "_", "*", "*", "?", "\\", "\\_", "\\%", "\\a", "[a-b]", "[^a]", "[]a]", "[^]a]",
        "[a-]", "[-b]", "[a-b-c]", "[_--]", "[é-€]", "[a", "[",
    ]);
    let piece = prop_oneof![text.clone(), wild.prop_map(str::as_bytes)];
    let text = prop::collection::vec(text, 0..4);
    let pattern = prop::collection::vec(piece, 0..5);
    (text, pattern).prop_map(|(text, pattern)| [text, pattern].map(|p| Argument::Text(p.concat())))
}

/// JSON objects of few names, some within others.
fn json() -> impl Strategy<Value = Argument> {
    let leaf = prop::sample::select(vec!["null", "1", "\"x\"", "[1,{\"a\":null}]", "{}"]);
    let object = leaf
        .prop_map(str::to_owned)
        .prop_recursive(3, 12, 4, |inner| {
            prop::collection::vec((prop::sample::select(vec!["a", "b", "c"]), inner), 0..4)
                .prop_map(|pairs| {
                    let pairs: Vec<String> = pairs
                        .iter()
                        .map(|(name, value)| format!("\"{name}\":{value}"))
                        .collect();
                    format!("{{{}}}", pairs.join(","))
                })
        });
    prop_oneof![
        8 => object.prop_map(|json| Argument::Text(json.into_bytes())),
        1 => argument(),
    ]
}

/// The seed of every run: the same cases each time, so that a case that
/// fails once fails every time.
const SEED: u64 = 14;

/// Holds each of `functions`, which take as many of the `arguments` as they
/// name, to what `SQLite`'s own answer.
fn as_sqlites_own<const N: usize>(
    arguments: impl Strategy<Value = [Argument; N]>,
    functions: &[&str],
) {
    let late = Instant::now() + Duration::from_secs(3600);
    let [sqlite, own] = [None, Some(late)].map(connection);
    let config = ProptestConfig {
        failure_persistence: None,
        rng_seed: RngSeed::Fixed(SEED),
        ..ProptestConfig::with_cases(10_000)
    };
    TestRunner::new(config)
        .run(&arguments, |arguments| {
            for sql in functions {
                let taken = &arguments[..sql.matches('?').count()];
                let expected = answer(&sqlite, sql, taken);
                prop_assert_eq!(answer(&own, sql, taken), expected, "{}", sql);
            }
            Ok(())
        })
        .unwrap();
}

#[test]
fn p5_core_14_the_text_functions_answer_as_sqlites_own() {
    as_sqlites_own(
        [argument(), argument(), argument()],
        &[
            "instr(?1, ?2)",
            "replace(?1, ?2, ?3)",
            "trim(?1, ?2)",
            "ltrim(?1, ?2)",
            "rtrim(?1, ?2)",
            "?1 LIKE ?2",
            "?1 LIKE ?2 ESCAPE ?3",
            "?1 GLOB ?2",
        ],
    );
}

#[test]
fn p5_core_14_like_and_glob_match_what_sqlites_own_do() {
    as_sqlites_own(
        matched(),
        &[
            "?1 LIKE ?2",
            "?1 LIKE ?2 ESCAPE '\\'",
            "?1 LIKE ?2 ESCAPE '%'",
            "?1 LIKE ?2 ESCAPE '_'",
            "?1 LIKE ?2 ESCAPE 'é'",
            "?1 GLOB ?2",
        ],
    );
}

/// Each end of a range belongs to it, in bytes and in characters.
#[test]
fn p5_core_14_a_glob_range_holds_both_its_ends() {
    let late = Instant::now() + Duration::from_secs(3600);
    let [sqlite, own] = [None, Some(late)].map(connection);
    for (text, pattern) in [
        ("a", "[a-b]"),
        ("b", "[a-b]"),
        ("c", "[a-b]"),
        ("b", "[^a-b]"),
        ("_", "[_--]"),
        ("-", "[_--]"),
        ("é", "[é-€]"),
        ("€", "[é-€]"),
        ("€", "[^é-€]"),
        ("b", "[b-b]"),
    ] {
        let sql = format!("'{text}' GLOB '{pattern}'");
        let expected = answer(&sqlite, &sql, &[]);
        assert_eq!(answer(&own, &sql, &[]), expected, "{sql}");
    }
}

#[test]
fn p5_core_14_the_json_functions_answer_as_sqlites_own() {
    as_sqlites_own(
        [json(), json()],
        &[
            "json_patch(?1, ?2)",
            // JSON, not text: no quotes around it.
            "json_array(json_patch(?1, ?2))",
            "jsonb_patch(?1, ?2)",
        ],
    );
}

/// The refusals of `SQLite`'s own at the limits, and its answers just under
/// them.
#[test]
fn p5_core_14_the_functions_have_sqlites_own_limits() {
    let late = Instant::now() + Duration::from_secs(3600);
    let [sqlite, own] = [None, Some(late)].map(connection);
    let of = |bytes: usize| format!("printf('%.*c', {bytes}, 'a')");
    // The longest value: `printf` alone makes it on macOS only.
    let longest = format!("{} || 'a'", of(999_999));
    let mut refused = 0;
    for sql in [
        format!("length(replace({}, 'b', 'c'))", of(999_999)),
        format!("length(replace({longest}, 'b', 'c'))"),
        format!("length(replace({longest}, '', 'c'))"),
        format!("length(replace({}, 'a', 'bb'))", of(500_000)),
        format!("length(replace({}, 'a', 'bb'))", of(500_001)),
        format!("length(trim('a', {}))", of(83_333)),
        format!("length(trim('a', {}))", of(83_334)),
        format!("'a' LIKE {}", of(1_000)),
        format!("'a' GLOB {}", of(1_001)),
        format!("NULL LIKE {}", of(1_001)),
    ] {
        let expected = answer(&sqlite, &sql, &[]);
        refused += usize::from(expected.is_err());
        assert_eq!(answer(&own, &sql, &[]), expected, "{sql}");
    }
    assert_eq!(refused, 5);
}

/// Thirty calls of each at its worst, which would take minutes, but for
/// `LIKE` and `GLOB`: half a minute.
#[test]
fn p5_core_14_the_functions_stop_at_the_deadline() {
    let of = |bytes: usize| format!("printf('%.*c', {bytes}, 'a')");
    let half = format!("{} || 'b'", of(499_000));
    let set = format!("replace({}, 'a', 'b') || 'a'", of(83_332));
    let pattern = format!("'%' || {} || 'b'", of(990));
    for (call, b) in [
        ("instr(a, b)", &half),
        ("replace(a, b, '')", &half),
        ("trim(a, b)", &set),
        ("ltrim(a, b)", &set),
        ("rtrim(a, b)", &set),
        ("a LIKE b", &pattern),
        ("a LIKE b ESCAPE '!'", &pattern),
        ("a GLOB '*' || b", &pattern.replace("'%' || ", "")),
    ] {
        let sql = format!(
            "(WITH a AS MATERIALIZED (SELECT {} AS a), b AS MATERIALIZED (SELECT {b} AS b) \
             SELECT max({}) FROM a, b)",
            of(999_000),
            vec![call; 30].join(", ")
        );
        let deadline = Instant::now() + Duration::from_millis(100);
        let error = answer(&connection(Some(deadline)), &sql, &[]).unwrap_err();
        let late = deadline.elapsed();
        assert!(error.contains("OperationInterrupted"), "{call}: {error}");
        assert!(late < Duration::from_secs(5), "{call}: {late:?}");
    }
    // Past the deadline, none of SQLite's JSON functions starts.
    for call in ["json_patch('{}', '{}')", "jsonb_patch('{}', '{}')"] {
        let error = answer(&connection(Some(Instant::now())), call, &[]).unwrap_err();
        assert!(error.contains("OperationInterrupted"), "{call}: {error}");
    }
}
