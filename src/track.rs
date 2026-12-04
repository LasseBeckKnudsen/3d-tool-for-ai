//! What an agent loses track of across many calls: pictures and files made from an older
//! state of the model, which objects a batch actually changed, and (optionally) a log of
//! every call for later study of a run.

use crate::session::{Scene, Session};
use serde_json::{json, Value};
use std::sync::Arc;

/// A file made from the scene: a picture (render, section, variants...) or an export.
#[derive(Clone, Debug)]
pub struct Output {
    pub kind: &'static str,
    pub path: String,
    pub op: String,
    /// The objects it showed or wrote; None means the whole scene.
    pub objects: Option<Vec<String>>,
    /// Fingerprint of those objects when it was made.
    pub hash: u64,
    /// Length of the operation log when it was made.
    pub step: usize,
}

const FNV: u64 = 0xcbf29ce484222325;
fn mix(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= *b as u64;
        *h = h.wrapping_mul(0x100000001b3);
    }
}

/// Stable content fingerprint of some objects (all when `names` is None). Same model, same number.
pub fn fingerprint(sc: &Scene, names: Option<&[String]>) -> u64 {
    let mut h = FNV;
    for (n, o) in &sc.objects {
        if names.is_some_and(|l| !l.contains(n)) {
            continue;
        }
        mix(&mut h, n.as_bytes());
        mix(&mut h, &[0xff]);
        for p in &o.mesh.positions {
            // Rounded: a project file read back can differ in the last bit of a coordinate.
            for c in [p.x, p.y, p.z] {
                mix(&mut h, &((c * 1e7).round() as i64).to_le_bytes());
            }
        }
        for c in &o.mesh.corners {
            mix(&mut h, &c.to_le_bytes());
        }
        mix(&mut h, format!("{:?}{:?}{}", o.color, o.shade, o.mat.to_json()).as_bytes());
    }
    if let Some(l) = names {
        // An object that was written and has since been deleted changes the result too.
        for n in l.iter().filter(|n| sc.index(n).is_none()) {
            mix(&mut h, n.as_bytes());
            mix(&mut h, b"<gone>");
        }
    }
    h
}

/// Remember a picture or export that an operation just produced.
pub fn note(s: &mut Session, op: &Value, result: &Value) {
    let opname = op.get("op").and_then(|v| v.as_str()).unwrap_or("");
    let Some(path) = result.get("path").and_then(|p| p.as_str()) else { return };
    let kind = if opname == "export" {
        "export"
    } else if path.ends_with(".png") {
        "picture"
    } else {
        return;
    };
    let objects: Option<Vec<String>> = if kind == "export" {
        result.get("objects").and_then(|o| o.as_array()).map(|l| l.iter().filter_map(|x| x.as_str().map(String::from)).collect())
    } else {
        None
    };
    let hash = fingerprint(&s.scene, objects.as_deref());
    let out = Output { kind, path: path.to_string(), op: opname.to_string(), objects, hash, step: s.log.len() };
    // One entry per export path; only the most recent picture matters (it is what the agent last looked at).
    s.outputs.retain(|o| !(o.path == out.path || (kind == "picture" && o.kind == "picture")));
    s.outputs.push(out);
}

/// Outputs made from an older state of the model, as short lines. Pictures only when asked.
pub fn stale(s: &Session, pictures: bool) -> Vec<String> {
    let mut out = Vec::new();
    for o in &s.outputs {
        if o.kind == "picture" && !pictures {
            continue;
        }
        if fingerprint(&s.scene, o.objects.as_deref()) == o.hash {
            continue;
        }
        let since = if s.log.len() > o.step { let n = s.log.len() - o.step; format!("{n} change{} ago", if n == 1 { "" } else { "s" }) } else { "before an undo or restore".to_string() };
        out.push(match o.kind {
            "export" => format!("{} was exported {since} and the model has changed since: export again before handing it over", o.path),
            _ => format!("the last picture, {} ({}), was drawn {since}: it no longer shows the model. Render again before judging the look", o.path, o.op),
        });
    }
    out
}

pub fn to_json(outs: &[Output]) -> Value {
    json!(outs.iter().map(|o| json!({"kind": o.kind, "path": o.path, "op": o.op, "objects": o.objects, "hash": format!("{:016x}", o.hash), "step": o.step})).collect::<Vec<_>>())
}

pub fn from_json(v: Option<&Value>) -> Vec<Output> {
    let mut out = Vec::new();
    for o in v.and_then(|v| v.as_array()).into_iter().flatten() {
        let kind = match o["kind"].as_str() {
            Some("export") => "export",
            Some("picture") => "picture",
            _ => continue,
        };
        let (Some(path), Some(hash)) = (o["path"].as_str(), o["hash"].as_str().and_then(|h| u64::from_str_radix(h, 16).ok())) else { continue };
        let objects = o["objects"].as_array().map(|l| l.iter().filter_map(|x| x.as_str().map(String::from)).collect());
        out.push(Output { kind, path: path.into(), op: o["op"].as_str().unwrap_or("").into(), objects, hash, step: o["step"].as_u64().unwrap_or(0) as usize });
    }
    out
}

/// Which objects a batch added, changed and removed; unchanged objects are only counted.
pub fn changes(before: &Scene, after: &Scene) -> Option<Value> {
    let (mut added, mut changed, mut removed, mut same) = (Vec::new(), Vec::new(), Vec::new(), 0);
    for (n, o) in &after.objects {
        match before.index(n).map(|i| &before.objects[i].1) {
            None => added.push(n.clone()),
            Some(b) if Arc::ptr_eq(&b.mesh, &o.mesh) && b.color == o.color && b.shade == o.shade && b.mat.to_json() == o.mat.to_json() => same += 1,
            // Rebuilt (an undo replays the log) but identical.
            Some(_) if fingerprint(before, Some(std::slice::from_ref(n))) == fingerprint(after, Some(std::slice::from_ref(n))) => same += 1,
            Some(_) => changed.push(n.clone()),
        }
    }
    for (n, _) in &before.objects {
        if after.index(n).is_none() {
            removed.push(n.clone());
        }
    }
    if added.is_empty() && changed.is_empty() && removed.is_empty() {
        return None;
    }
    let mut v = json!({"unchanged": same});
    for (k, l) in [("added", added), ("changed", changed), ("removed", removed)] {
        if !l.is_empty() {
            v[k] = json!(l);
        }
    }
    Some(v)
}

/// Token saving: when a later operation in the same batch reports on the same object again,
/// the earlier health summary is out of date anyway. Cut it to op, object and size, keeping
/// hints, warnings and issues. The last report on each object stays complete.
pub fn drop_superseded(result: &mut Value) -> usize {
    let Some(list) = result.get_mut("results").and_then(|r| r.as_array_mut()) else { return 0 };
    if list.len() < 3 {
        return 0;
    }
    let mut cut = 0;
    for i in 0..list.len() {
        let Some(obj) = list[i].get("object").and_then(|o| o.as_str()).map(String::from) else { continue };
        let later = list[i + 1..].iter().any(|r| r.get("object").and_then(|o| o.as_str()) == Some(&obj) && r.get("result").is_some_and(|b| b.is_object()));
        let r = &mut list[i];
        let quiet = r.get("hints").and_then(|h| h.as_array()).is_none_or(|h| h.is_empty());
        let Some(b) = r.get("result").filter(|b| b.is_object()).cloned() else { continue };
        if !later || !quiet || b.get("warning").is_some() || b.get("issues").and_then(|i| i.as_array()).is_some_and(|i| !i.is_empty()) {
            continue;
        }
        r["result"] = json!({"triangles": b["triangles"], "size": b["size"]});
        cut += 1;
    }
    if cut > 0 {
        result["superseded"] = json!(format!("{cut} earlier summaries cut; the last one per object is complete"));
    }
    cut
}

// ---------------------------------------------------------------- call log

/// Where the call log goes: the --log option, else the KILN_LOG environment variable.
pub fn log_path(cli: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    cli.map(|p| p.to_path_buf()).or_else(|| std::env::var_os("KILN_LOG").filter(|v| !v.is_empty()).map(std::path::PathBuf::from))
}

/// Append one call to the JSONL log. Never fails the call itself.
pub fn log_call(path: &std::path::Path, via: &str, tool: &str, project: Option<&std::path::Path>, input: &Value, output: &Value, ms: f64) {
    use std::io::Write;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    let text = serde_json::to_string(output).unwrap_or_default();
    let ops: Vec<String> = match input.get("ops").or(Some(input)) {
        Some(Value::Array(a)) => a.iter().map(|o| o["op"].as_str().unwrap_or("?").to_string()).collect(),
        Some(o) if o.get("op").is_some() => vec![o["op"].as_str().unwrap_or("?").to_string()],
        _ => vec![],
    };
    let mut line = json!({
        "t": (now * 1000.0).round() / 1000.0, "via": via, "tool": tool, "ms": (ms * 10.0).round() / 10.0,
        "ok": output["ok"] != json!(false), "ops": ops, "input": input, "output_bytes": text.len(), "output": output,
    });
    if let Some(p) = project {
        line["project"] = json!(p.to_string_lossy());
    }
    if output["ok"] == json!(false) {
        line["error"] = output["error"].clone();
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{}", serde_json::to_string(&line).unwrap_or_default());
    }
}

/// Totals over a call log: calls, failures, time, output size, and how often each operation ran.
pub fn log_stats(text: &str) -> Value {
    let (mut calls, mut failed, mut ms, mut bytes, mut bad_lines) = (0u64, 0u64, 0.0f64, 0u64, 0u64);
    let mut ops: Vec<(String, u64)> = Vec::new();
    let mut errors: Vec<(String, u64)> = Vec::new();
    let mut tools: Vec<(String, u64)> = Vec::new();
    let bump = |l: &mut Vec<(String, u64)>, k: &str| match l.iter_mut().find(|x| x.0 == k) {
        Some(x) => x.1 += 1,
        None => l.push((k.to_string(), 1)),
    };
    let (mut first, mut last) = (f64::INFINITY, 0.0f64);
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            bad_lines += 1;
            continue;
        };
        calls += 1;
        failed += (v["ok"] == json!(false)) as u64;
        ms += v["ms"].as_f64().unwrap_or(0.0);
        bytes += v["output_bytes"].as_u64().unwrap_or(0);
        if let Some(t) = v["t"].as_f64() {
            first = first.min(t);
            last = last.max(t);
        }
        bump(&mut tools, v["tool"].as_str().unwrap_or("?"));
        for o in v["ops"].as_array().into_iter().flatten() {
            bump(&mut ops, o.as_str().unwrap_or("?"));
        }
        if let Some(c) = v["error"]["code"].as_str() {
            bump(&mut errors, c);
        }
    }
    let sorted = |mut l: Vec<(String, u64)>| {
        l.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        json!(l.into_iter().map(|(k, n)| json!([k, n])).collect::<Vec<_>>())
    };
    let mut v = json!({"calls": calls, "failed": failed, "kiln_ms": ms.round(), "output_bytes": bytes, "approx_output_tokens": bytes / 4,
        "tools": sorted(tools), "operations": sorted(ops), "errors": sorted(errors)});
    if last >= first {
        v["wall_seconds"] = json!(((last - first) * 10.0).round() / 10.0);
    }
    if bad_lines > 0 {
        v["unreadable_lines"] = json!(bad_lines);
    }
    v
}
