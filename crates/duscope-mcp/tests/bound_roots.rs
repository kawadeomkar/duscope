//! P5-SEC-07: the server runs a tool's verb bound to the roots its
//! arguments were checked against, so that the verb reads the path as bound
//! and only the saved scans the roots show; a call refused before its verb
//! runs reaches no verb.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::path::PathBuf;
use std::sync::Mutex;

use duscope_mcp::roots::{Refusal, Roots};
use duscope_mcp::tools::{
    Annotations, Context, Invocation, Outcome, Registry, Runner, Tool, path_argument,
};
use duscope_mcp::worker::CallSignals;
use duscope_testkit::TestEnv;
use serde_json::{Map, Value, json};

/// `duscope_echo`: `top PATH`, its path bound to the roots.
struct Echo;

impl Tool for Echo {
    fn name(&self) -> &'static str {
        "duscope_echo"
    }

    fn description(&self) -> &'static str {
        "Echoes."
    }

    fn input_schema(&self) -> &'static str {
        r#"{"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}"#
    }

    fn annotations(&self) -> Annotations {
        Annotations {
            read_only: true,
            destructive: false,
            idempotent: true,
        }
    }

    fn invocation(
        &self,
        arguments: &Map<String, Value>,
        context: &Context<'_>,
    ) -> Result<Invocation, Refusal> {
        let path = path_argument(arguments, "path", None, context.roots)?;
        Ok(Invocation {
            verb: "top",
            args: vec![path.into()],
        })
    }

    fn summary(&self, _: &Value) -> String {
        "echoed".to_owned()
    }
}

/// A verb that records the roots each call it runs was bound to.
#[derive(Default)]
struct Recorder(Mutex<Vec<Option<Vec<PathBuf>>>>);

impl Runner for Recorder {
    fn run(&self, invocation: &Invocation) -> Outcome {
        self.run_call(invocation, &CallSignals::default())
    }

    fn run_call(&self, _: &Invocation, call: &CallSignals) -> Outcome {
        let roots = call.roots.as_ref().map(|roots| roots.paths().to_vec());
        self.0.lock().unwrap().push(roots);
        Outcome {
            json: r#"{"ok":true}"#.to_owned(),
            ok: true,
        }
    }

    fn refuse(&self, refusal: &Refusal) -> Outcome {
        Outcome {
            json: json!({"ok": false, "error": {"code": refusal.code}}).to_string(),
            ok: false,
        }
    }
}

#[test]
fn p5_sec_07_a_tools_verb_runs_bound_to_the_roots_it_was_checked_against() {
    let env = TestEnv::new();
    let root = env.work_dir().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("in")).unwrap();
    let roots = Roots::new([&root]).unwrap();
    let index_dir = env.index_dir();
    let context = Context {
        roots: &roots,
        index_dir: &index_dir,
    };
    let mut registry = Registry::new(10_000, false);
    registry.register(Box::new(Echo)).unwrap();
    let verb = Recorder::default();
    let inside = json!({"name": "duscope_echo", "arguments": {"path": root.join("in")}});
    let outside = json!({"name": "duscope_echo", "arguments": {"path": "/"}});
    // Prepared, then run with the call's signals, as the worker runs it.
    let params = inside.as_object().unwrap();
    let prepared = registry.prepare(Some(params), &context).unwrap();
    let call = CallSignals::default();
    assert!(call.roots.is_none());
    assert!(prepared.run(&verb, &call).ok);
    // Called whole, as `Registry::call` answers it.
    registry.call(Some(params), &context, &verb).unwrap();
    // A path the roots refuse runs no verb.
    let result = registry
        .call(Some(outside.as_object().unwrap()), &context, &verb)
        .unwrap();
    assert!(result.is_error());
    let recorded = verb.0.lock().unwrap().clone();
    assert_eq!(recorded, vec![Some(vec![root.clone()]), Some(vec![root])]);
}

#[test]
fn p5_sec_07_bound_signals_are_the_calls_own() {
    let env = TestEnv::new();
    let roots = Roots::new([env.work_dir().canonicalize().unwrap()]).unwrap();
    let call = CallSignals::default();
    let bound = call.bound(&roots);
    // The flag that stops the call and its count are shared, not copied.
    call.cancel
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(bound.cancel.load(std::sync::atomic::Ordering::Relaxed));
    bound
        .entries
        .fetch_add(3, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(call.entries.load(std::sync::atomic::Ordering::Relaxed), 3);
    assert!(bound.commit());
    assert!(call.committed());
    assert_eq!(bound.roots.unwrap().paths(), roots.paths());
}
