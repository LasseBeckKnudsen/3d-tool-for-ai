//! Model Context Protocol server over stdio (newline-delimited JSON-RPC 2.0).
//! A deliberately small tool surface: one batch tool that runs any operation, plus
//! a few shortcuts for the things agents do constantly (look, check, list, undo).

use crate::handlers;
use crate::session::Session;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::PathBuf;

const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

fn catalogue() -> String {
    let mut s = String::new();
    let mut group = "";
    for d in handlers::ops() {
        if d.group != group {
            group = d.group;
            s.push_str(&format!("\n[{group}]\n"));
        }
        let sig: Vec<String> = d.params.iter().map(|p| if p.req { p.name.to_string() } else { format!("{}?", p.name) }).collect();
        let first = d.summary.split(". ").next().unwrap_or(d.summary).trim_end_matches('.');
        s.push_str(&format!("{}({}) - {}\n", d.name, sig.join(", "), first));
    }
    s
}

pub fn tools() -> Value {
    let run_desc = format!(
        "Run a batch of 3D modeling operations in order and get a JSON result per operation. This is the main tool: it creates, edits, verifies, renders and exports.\n\n{}\n\nEach operation is {{\"op\": name, ...params}}. Every operation that changes the scene returns a health summary of the object (size, centre, watertight, issues), so check it instead of assuming success. By default the batch is atomic: if one operation fails, none are applied and the error says which one and why. Operations that draw a picture (render, section, variants, uv_layout, reference) return the image. When a result has `hints` or `spec`, read them: they say what the step broke and which acceptance checks still fail. New to a kind of task? Run {{\"op\":\"guide\"}} first. Save turns: every call costs a turn, so end a batch of changes with the checks you want ({{\"op\":\"render\"}}, {{\"op\":\"contacts\"}}, {{\"op\":\"review\"}}, {{\"op\":\"export\"}}) instead of calling the other tools afterwards, and look up several operations or guides in one call (name or topic as a list).\n\nCreate operations also accept: name?, at?, rotate?, anchor? (origin|bottom|center), color?, replace?.\nFace selection (`faces`): \"all\", [ids], {{\"side\":\"+z\"}}, {{\"side\":\"+z\",\"extreme\":true}}, {{\"normal\":[x,y,z],\"angle\":deg}}, {{\"box\":[[min],[max]]}}, a face name such as \"top\" or \"hole.*\" (primitives and boolean tools name their faces; `name_faces` adds your own), {{\"and\":[..]}}, {{\"or\":[..]}}, {{\"not\":q}}.\n\nOperations (a trailing ? marks optional parameters; call kiln_ops for full docs):\n{}",
        handlers::CONVENTIONS,
        catalogue()
    );
    let mut t = json!([
        {
            "name": "kiln_run",
            "title": "Run modeling operations",
            "description": run_desc,
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ops": {"type": "array", "description": "Operations to run in order.", "items": {"type": "object", "properties": {"op": {"type": "string"}}, "required": ["op"], "additionalProperties": true}},
                    "atomic": {"type": "boolean", "description": "Roll back the whole batch if any operation fails. Default true."},
                    "full": {"type": "boolean", "description": "Keep every health summary. By default one that a later operation in the batch repeats for the same object is cut to its size."}
                },
                "required": ["ops"]
            }
        },
        {
            "name": "kiln_ops",
            "title": "Describe operations",
            "description": "Documentation for the operations kiln_run accepts. Without a name: the catalogue grouped by purpose. With a name: every parameter with type, default and meaning, plus a working example. Use name \"selection\" for the face selection syntax. Pass a list of names to read several in one call.",
            "inputSchema": {"type": "object", "properties": {"name": {"description": "Operation name, \"selection\", or a list of names.", "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]}}},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "kiln_render",
            "title": "Render a preview",
            "description": "Render a labelled multi-view preview image of the scene and return it. Default sheet: front, right, top and iso, orthographic, one shared scale. Problems are drawn on the image: magenta = back faces visible from outside (flipped normals or a hole), red edges = open boundary, orange edges = non-manifold. Use it to check looks; use kiln_inspect to check numbers.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "objects": {"type": "array", "items": {"type": "string"}, "description": "Objects to draw. Default: all."},
                    "views": {"description": "Default front and iso (two views, cheap to look at). List of front, back, left, right, top, bottom, iso or {\"azimuth\":deg,\"elevation\":deg}; or \"turntable\" (8 views around) or \"all\" (6 sides)."},
                    "size": {"type": "integer", "description": "Pixels per view, 64 to 2048. Default 300."},
                    "object": {"type": "string", "description": "Draw one object."},
                    "wireframe": {"type": "boolean", "description": "Draw face edges to show topology. Default false."},
                    "mode": {"type": "string", "enum": ["shaded", "normals", "depth", "uv", "silhouette"], "description": "shaded (default), normals (surface direction as colour), depth (near is bright), uv (checkerboard through the UVs), silhouette (outline only)."},
                    "highlight": {"description": "Face selection to preview on one object: matched faces are drawn orange. Check a selection before editing with it."},
                    "color_by": {"type": "string", "enum": ["object", "names"], "description": "\"names\" colours faces by face name."},
                    "section": {"type": "object", "description": "Cut the view open: {\"axis\":\"x|y|z\",\"at\":number,\"flip\":bool} or {\"normal\":[x,y,z],\"point\":[x,y,z]}. Solid material in the cut is hatched orange."},
                    "dimensions": {"type": "boolean", "description": "Draw overall width and height with values on axis-aligned views."},
                    "labels": {"type": "boolean", "description": "Draw view names and size caption. Default true."},
                    "axes": {"type": "boolean", "description": "Draw the world axes. Default true."},
                    "issues": {"type": "boolean", "description": "Draw the issue overlay. Default true."},
                    "path": {"type": "string", "description": "Where to save the PNG. Auto-numbered when omitted."}
                }
            },
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "kiln_inspect",
            "title": "Inspect geometry",
            "description": "Statistics and issue report. Counts, bounding box, surface area, volume, centre of mass, watertight/manifold/winding flags, and each issue (open boundaries, non-manifold edges, flipped or inverted normals, self-intersections, degenerate or duplicate faces, duplicate vertices, non-planar faces, disconnected shells) with element ids, locations and a suggested fix operation. Without an object it reports every object and flags ones that float apart from the rest.",
            "inputSchema": {"type": "object", "properties": {"object": {"type": "string", "description": "Object to inspect. Default: all."}}},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "kiln_review",
            "title": "Review the scene",
            "description": "Critique the whole scene the way a careful reviewer would before export: mesh issues, parts that float or overlap without being fused, thin walls, tiny or oddly dense objects, missing UVs and failed spec checks. Every finding comes with a suggested fix. Run it before calling a model done.",
            "inputSchema": {"type": "object", "properties": {}},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "kiln_guide",
            "title": "Workflow playbooks",
            "description": "Step-by-step playbooks for a kind of task with example operations: start, hard_surface, organic, from_reference (modelling from images), printable, game_asset, repair, uv, optimize, verify. Without a topic it lists them and returns the core loop. Read the relevant one before starting; pass a list to read several in one call.",
            "inputSchema": {"type": "object", "properties": {"topic": {"description": "Playbook to read, or a list of them.", "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]}}},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "kiln_scene",
            "title": "List the scene",
            "description": "List every object with its bounding box, size, centre and vertex/face counts, plus the scene's overall bounds and conventions.",
            "inputSchema": {"type": "object", "properties": {}},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "kiln_undo",
            "title": "Undo",
            "description": "Undo the most recent scene-changing operations.",
            "inputSchema": {"type": "object", "properties": {"steps": {"type": "integer", "description": "How many operations to undo. Default 1."}}}
        }
    ]);
    // Each extra call is a turn: point the shortcuts back at one batch.
    for tool in t.as_array_mut().into_iter().flatten() {
        let name = tool["name"].as_str().unwrap_or("").to_string();
        if let Some(op) = name.strip_prefix("kiln_").filter(|o| ["render", "inspect", "review", "scene"].contains(o)) {
            let d = tool["description"].as_str().unwrap_or("").to_string();
            tool["description"] = json!(format!("{d} Right after changes, put {{\"op\":\"{op}\"}} at the end of the kiln_run batch instead: one call, not two."));
        }
    }
    t
}

pub struct Server {
    pub session: Session,
    pub project: Option<PathBuf>,
    /// Append every tool call to this JSONL file (--log or KILN_LOG).
    pub log: Option<PathBuf>,
}

impl Server {
    fn save(&self) {
        if let Some(p) = &self.project {
            if let Ok(s) = serde_json::to_string(&self.session.to_project()) {
                let _ = crate::session::write_atomic(p, s.as_bytes());
            }
        }
    }

    /// Returns (content blocks, is_error).
    fn call(&mut self, name: &str, args: &Value) -> (Vec<Value>, bool) {
        let t0 = std::time::Instant::now();
        let empty = serde_json::Map::new();
        let amap = args.as_object().unwrap_or(&empty);
        let with_op = |op: &str| -> Value {
            let mut m = amap.clone();
            m.insert("op".into(), json!(op));
            Value::Object(m)
        };
        let (result, renders): (Value, Vec<String>) = match name {
            "kiln_run" => {
                let Some(ops) = args.get("ops").and_then(|o| o.as_array()) else {
                    return (vec![json!({"type": "text", "text": "{\"ok\":false,\"error\":{\"code\":\"E_PARAM\",\"message\":\"kiln_run needs an 'ops' array of operation objects\"}}"})], true);
                };
                let atomic = args.get("atomic").and_then(|a| a.as_bool()).unwrap_or(true);
                let mut r = self.session.run_batch(ops, atomic);
                if !args.get("full").and_then(|f| f.as_bool()).unwrap_or(false) {
                    crate::track::drop_superseded(&mut r);
                }
                let paths = r["results"].as_array().map(|l| l.iter().filter_map(|x| x["path"].as_str().filter(|p| p.ends_with(".png")).map(String::from)).collect()).unwrap_or_default();
                (r, paths)
            }
            "kiln_ops" | "kiln_inspect" | "kiln_scene" | "kiln_undo" | "kiln_render" | "kiln_review" | "kiln_guide" => {
                let op = &name[5..];
                match self.session.exec(&with_op(op)) {
                    Ok(mut v) => {
                        let paths = if op == "render" { v["path"].as_str().map(|p| vec![p.to_string()]).unwrap_or_default() } else { vec![] };
                        if let Some(o) = v.as_object_mut() {
                            o.insert("ok".into(), json!(true));
                        }
                        (v, paths)
                    }
                    Err(e) => (json!({"ok": false, "error": e.to_json()}), vec![]),
                }
            }
            other => (json!({"ok": false, "error": {"code": "E_UNKNOWN_TOOL", "message": format!("unknown tool '{other}'")}}), vec![]),
        };
        self.save();
        if let Some(l) = &self.log {
            crate::track::log_call(l, "mcp", name, self.project.as_deref(), args, &result, t0.elapsed().as_secs_f64() * 1000.0);
        }
        let is_error = result["ok"] == json!(false);
        let mut content = vec![json!({"type": "text", "text": serde_json::to_string(&result).unwrap_or_default()})];
        for p in renders.iter().take(4) {
            if let Ok(bytes) = std::fs::read(p) {
                content.push(json!({"type": "image", "data": base64(&bytes), "mimeType": "image/png"}));
            }
        }
        (content, is_error)
    }

    pub fn handle(&mut self, msg: &Value) -> Option<Value> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(json!({}));
        let result = match method {
            "initialize" => {
                let wanted = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or("");
                let version = if PROTOCOL_VERSIONS.contains(&wanted) { wanted } else { PROTOCOL_VERSIONS[0] };
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "kiln", "title": "Kiln 3D modeling", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": format!("Kiln is a headless 3D modeling tool built for agents. {} Work in a loop: build with kiln_run, read the health summary, hints and spec status each change returns, look with kiln_render, check numbers with kiln_inspect, fix, run kiln_review, then export with kiln_run [{{\"op\":\"export\",\"path\":\"model.glb\"}}].", handlers::CONVENTIONS),
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tools()})),
            "tools/call" => {
                let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let (content, is_error) = self.call(name, &args);
                Ok(json!({"content": content, "isError": is_error}))
            }
            "resources/list" => Ok(json!({"resources": []})),
            "prompts/list" => Ok(json!({"prompts": []})),
            m if m.starts_with("notifications/") => return None,
            _ => Err(json!({"code": -32601, "message": format!("method not found: {method}")})),
        };
        let id = id?;
        Some(match result {
            Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
            Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
        })
    }

    pub fn serve(&mut self) {
        let stdin = std::io::stdin();
        let mut out = std::io::stdout();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            let reply = match serde_json::from_str::<Value>(&line) {
                Ok(msg) => self.handle(&msg),
                Err(e) => Some(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("parse error: {e}")}})),
            };
            if let Some(r) = reply {
                let _ = writeln!(out, "{}", serde_json::to_string(&r).unwrap_or_default());
                let _ = out.flush();
            }
        }
    }
}
