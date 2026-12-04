//! Fit between objects (`contacts`), stale pictures and exports, the per-batch list of
//! changed objects, cut superseded summaries, the call log and the generated llms.txt.
use kiln::session::Session;
use serde_json::{json, Value};

fn session(tag: &str) -> Session {
    let dir = std::env::temp_dir().join(format!("kiln_ct_{}_{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Session::new(dir)
}

fn run(s: &mut Session, op: Value) -> Value {
    match s.exec(&op) {
        Ok(v) => v,
        Err(e) => panic!("{op} failed: {} ({:?})", e.message, e.hint),
    }
}

fn pair<'a>(r: &'a Value, a: &str, b: &str) -> &'a Value {
    r["pairs"].as_array().unwrap().iter().find(|p| (p["a"] == a && p["b"] == b) || (p["a"] == b && p["b"] == a)).unwrap_or_else(|| panic!("no pair {a}-{b} in {r}"))
}

#[test]
fn contacts_classify_and_fix_gaps() {
    let mut s = session("contacts");
    for op in [
        json!({"op":"box","name":"base","size":[2,2,1],"anchor":"bottom"}),
        json!({"op":"box","name":"top","size":[1,1,1],"at":[0,0,1],"anchor":"bottom"}),
        json!({"op":"sphere","name":"knob","radius":0.3,"at":[0,0,2.1]}),
        json!({"op":"sphere","name":"hidden","radius":0.1,"at":[0,0,0.5]}),
        json!({"op":"cylinder","name":"side","radius":0.3,"height":0.6,"at":[1.3,0,0.3]}),
        json!({"op":"sphere","name":"hat","radius":0.2,"at":[0.8,0.8,1.24]}),
    ] {
        run(&mut s, op);
    }
    let r = run(&mut s, json!({"op":"contacts"}));
    assert_eq!(pair(&r, "base", "top")["contact"], "touching");
    assert_eq!(pair(&r, "top", "knob")["contact"], "crossing");
    assert_eq!(pair(&r, "hidden", "base")["contact"], "inside");
    assert_eq!(pair(&r, "base", "side")["contact"], "touching");
    let hat = pair(&r, "base", "hat");
    assert_eq!(hat["contact"], "almost");
    assert!((hat["gap"].as_f64().unwrap() - 0.04).abs() < 0.01, "{hat}");
    // The loose part comes with the move that closes the gap; applying it attaches the part.
    let loose = &r["floating_just_off"][0];
    assert_eq!(loose["object"], "hat");
    run(&mut s, loose["fix"].clone());
    let r = run(&mut s, json!({"op":"contacts","object":["hat"]}));
    assert!(r.get("floating_just_off").is_none(), "{r}");
    assert_ne!(pair(&r, "base", "hat")["contact"], "almost");
    // review reports a part hanging just off another.
    run(&mut s, json!({"op":"transform","object":"hat","translate":[0,0,0.05]}));
    let rv = run(&mut s, json!({"op":"review"}));
    let msgs: Vec<&str> = rv["findings"].as_array().unwrap().iter().filter_map(|f| f["message"].as_str()).collect();
    assert!(msgs.iter().any(|m| m.contains("off 'base'")), "{msgs:?}");
}

#[test]
fn stale_outputs_and_batch_changes() {
    let mut s = session("stale");
    let r = s.run_batch(&[json!({"op":"box","name":"a"}), json!({"op":"box","name":"b","at":[0,0,1]}), json!({"op":"export","path":"a.glb","objects":["a"]})], true);
    assert_eq!(r["changes"]["added"], json!(["a", "b"]));
    assert!(r.get("stale").is_none());
    // Changing an object that is not in the file does not make it stale.
    let r = s.run_batch(&[json!({"op":"transform","object":"b","translate":[0,0,1]})], true);
    assert_eq!(r["changes"], json!({"changed": ["b"], "unchanged": 1}));
    assert!(r.get("stale").is_none(), "{r}");
    let r = s.run_batch(&[json!({"op":"transform","object":"a","translate":[1,0,0]})], true);
    assert!(r["stale"][0].as_str().unwrap().contains("a.glb"), "{r}");
    // Undo brings the exported state back: nothing is stale, even after a save and reload.
    s.undo(1).unwrap();
    let mut t = Session::new(s.base_dir.clone());
    t.load_project(&s.to_project()).unwrap();
    assert!(kiln::track::stale(&t, true).is_empty());
    let r = t.run_batch(&[json!({"op":"transform","object":"a","translate":[0,1,0]})], true);
    assert!(r.get("stale").is_some(), "{r}");
    // A read-only batch reports no changes.
    let r = t.run_batch(&[json!({"op":"measure","object":"a"})], true);
    assert!(r.get("changes").is_none() && r.get("stale").is_none());
    // review also reports a picture drawn before the latest change.
    t.run_batch(&[json!({"op":"render","size":64})], true);
    t.run_batch(&[json!({"op":"transform","object":"b","translate":[0,0,1]})], true);
    let rv = t.exec(&json!({"op":"review"})).unwrap();
    assert!(rv["findings"].as_array().unwrap().iter().any(|f| f["message"].as_str().unwrap().contains("last picture")), "{rv}");
}

#[test]
fn superseded_summaries_are_cut() {
    let mut s = session("super");
    let mut r = s.run_batch(&[json!({"op":"box","name":"a"}), json!({"op":"bevel","object":"a","width":0.05}), json!({"op":"box","name":"b","at":[2,0,0]})], true);
    assert_eq!(kiln::track::drop_superseded(&mut r), 1);
    assert!(r["results"][0]["result"].get("watertight").is_none());
    assert!(r["results"][1]["result"].get("watertight").is_some());
    assert!(r["results"][2]["result"].get("watertight").is_some());
}

#[test]
fn call_log_and_stats() {
    let dir = std::env::temp_dir().join(format!("kiln_ct_log_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let log = dir.join("run.jsonl");
    let _ = std::fs::remove_file(&log);
    kiln::track::log_call(&log, "cli", "run", None, &json!([{"op":"box"},{"op":"render"}]), &json!({"ok": true, "results": []}), 3.0);
    kiln::track::log_call(&log, "mcp", "kiln_run", None, &json!({"ops":[{"op":"bevel"}]}), &json!({"ok": false, "error": {"code": "E_PARAM"}}), 1.5);
    let st = kiln::track::log_stats(&std::fs::read_to_string(&log).unwrap());
    assert_eq!(st["calls"], 2);
    assert_eq!(st["failed"], 1);
    assert_eq!(st["errors"], json!([["E_PARAM", 1]]));
    assert_eq!(st["operations"].as_array().unwrap().len(), 3);
}

#[test]
fn llms_txt_is_current() {
    // llms.txt in the repository root is generated: `cargo run --release -- llms > llms.txt`
    let on_disk = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/llms.txt")).unwrap_or_default();
    assert!(on_disk == kiln::reference::llms_txt(), "llms.txt is stale: run `cargo run --release -- llms > llms.txt`");
    assert!(on_disk.contains(" contacts "));
    let skill = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/skills/kiln/SKILL.md")).unwrap();
    assert!(skill.starts_with("---\nname: kiln\n"));
}
