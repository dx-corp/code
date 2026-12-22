//! Memory-safety regressions fixed in the embedded engine, from QuickJS-ng's
//! own tests (`bug1907.js`, `finalization-registry-unregister.js`,
//! `bug1908.js` and `atom-string-slice.js`), run through the script VM. Each
//! script must finish with the right answer, and the VM limits must still hold
//! afterwards.
use super::*;

const COLLECTION_CLEAR: &str = r#"
{
  const m = new Map([["a", 0], ["b", 0]]);
  let it = m.keys();
  it.next(); it.next();
  m.delete("b");
  m.set("a", it);
  it = null;
  m.clear();
  check(m.size, 0);
}
{
  const s = new Set();
  let h = {};
  s.add(h); s.add("b");
  let it = s.values();
  it.next(); it.next();
  s.delete("b");
  h.it = it;
  h = it = null;
  s.clear();
  check(s.size, 0);
}
{
  const m = new Map([["a", 0], ["b", 1], ["c", 2], ["d", 3]]);
  let it = m.entries();
  it.next(); it.next();
  m.delete("b"); m.delete("c");
  m.set("a", it);
  it = null;
  m.clear();
  check(m.size, 0);
}
{
  const m = new Map([["a", 1], ["b", 2]]);
  const it = m.keys();
  check(it.next().value, "a");
  m.clear();
  check(it.next().done, true);
  m.set("c", 3);
  check(m.size, 1);
}
"#;

const REGISTRY_UNREGISTER: &str = r#"
{
  const registry = new FinalizationRegistry(() => {});
  const token = {}, first = {};
  let second = {};
  registry.register(first, second, token);
  registry.register(second, 42, token);
  second = undefined;
  check(registry.unregister(token), true);
  check(registry.unregister(token), false);
}
{
  const registry = new FinalizationRegistry(() => {});
  const token = {}, first = {};
  let a = {}, b = {}, c = Symbol("c");
  registry.register(first, a, token);
  registry.register(a, b, token);
  registry.register(b, c, token);
  registry.register(c, 42, token);
  a = b = c = undefined;
  check(registry.unregister(token), true);
  check(registry.unregister(token), false);
}
{
  const registry = new FinalizationRegistry(() => {});
  const token = {}, other = {}, first = {};
  let second = {};
  registry.register(first, second, token);
  registry.register(second, 42, other);
  second = undefined;
  check(registry.unregister(token), true);
  check(registry.unregister(other), false);
  const third = {};
  registry.register(third, 42, other);
  check(registry.unregister(other), true);
}
"#;

const EMPTY_ARGUMENT_SCOPE_EVAL: &str = r#"
{
  const f = ({} = eval("1")) => 1;
  check(f(), 1);
  check(f({}), 1);
  const spread = ({} = eval(...["1"])) => 5;
  check(spread(), 5);
  const named = (a, {} = eval("a")) => a;
  check(named(6), 6);
}
"#;

const SLICE_AS_PROPERTY_KEY: &str = r#"
{
  const slice = ("0".repeat(1999) + "1" + "7".repeat(1000)).substring(0, 2000);
  const holder = {[slice]: 1};
  const description = Symbol(slice).description;
  check(description.length, 2000);
  check(description === slice, true);
  check(parseFloat(description), 1);
  check(parseFloat(Object.keys(holder)[0]), 1);
}
"#;

async fn run_with(script: String, deadline: Duration) -> Report {
    let source = format!(
        "const check = (actual, expected) => {{ if (actual !== expected) throw new Error(`expected ${{expected}}, got ${{actual}}`); }};\n{script}"
    );
    let mut session = Session::start(source, Vec::new(), &CancellationToken::new(), deadline);
    match tokio::time::timeout(deadline + Duration::from_secs(10), session.next())
        .await
        .expect("the VM must stop at its own deadline")
        .expect("the VM must report")
    {
        Event::Done(report) => report,
        Event::Calls { .. } => panic!("unexpected tool request"),
    }
}

#[tokio::test]
async fn fixed_engine_paths_finish_with_the_right_answer() {
    for (name, script) in [
        ("collection clear", COLLECTION_CLEAR),
        ("registry unregister", REGISTRY_UNREGISTER),
        ("empty argument scope eval", EMPTY_ARGUMENT_SCOPE_EVAL),
        ("slice as property key", SLICE_AS_PROPERTY_KEY),
    ] {
        // Repeat in one VM so memory released by one round is reused by the next.
        let repeated =
            format!("for (let round = 0; round < 50; round++) {{\n{script}\n}}\ntext('done');");
        let report = run_with(repeated, Duration::from_secs(10)).await;
        assert_eq!(report.error, None, "{name}");
        assert_eq!(report.output, vec!["done"], "{name}");
    }
}

#[tokio::test]
async fn limits_hold_after_the_fixed_engine_paths() {
    for script in [COLLECTION_CLEAR, REGISTRY_UNREGISTER] {
        let started = Instant::now();
        let spinning = run_with(
            format!("{script}\nwhile (true) {{}}"),
            Duration::from_secs(1),
        )
        .await;
        assert!(spinning.error.is_some());
        assert!(started.elapsed() < Duration::from_secs(8));

        let allocating = run_with(
            format!("{script}\nconst kept = []; while (true) kept.push('x'.repeat(65536) + kept.length);"),
            Duration::from_secs(20),
        )
        .await;
        let error = allocating
            .error
            .expect("the heap limit must stop the script");
        assert!(!error.contains("deadline"), "{error}");

        let recursing = run_with(
            format!("{script}\nconst down = () => 1 + down(); down();"),
            Duration::from_secs(10),
        )
        .await;
        let error = recursing
            .error
            .expect("the stack limit must stop the script");
        assert!(!error.contains("deadline"), "{error}");
    }
    // The process and later VMs are unaffected.
    let report = run_with("text(1 + 1);".into(), Duration::from_secs(5)).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output, vec!["2"]);
}

#[tokio::test]
async fn jobs_that_keep_rescheduling_stop_at_the_deadline() {
    let started = Instant::now();
    let report = run_with(
        "for (let i = 0; i < 8; i++) { const again = () => { Promise.resolve().then(again); }; again(); }\nawait new Promise(() => {});".into(),
        Duration::from_millis(300),
    )
    .await;
    let error = report
        .error
        .expect("rescheduled jobs must not outlive the deadline");
    assert!(error.contains("deadline exceeded"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn a_failed_job_does_not_stop_the_jobs_after_it() {
    let report = run_with(
        "queueMicrotask(() => { throw new Error('unrelated'); });\nawait Promise.resolve();\ntext('after');".into(),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(report.error, None);
    assert_eq!(report.output, vec!["after"]);
}

#[tokio::test]
async fn module_imports_have_no_loader() {
    let report = run_with(
        "for (const name of ['std', 'os', 'fs', './file.js']) { let loaded = false; try { await import(name); loaded = true; } catch (_) {} check(loaded, false); }\ntext('none');".into(),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(report.error, None);
    assert_eq!(report.output, vec!["none"]);
}
