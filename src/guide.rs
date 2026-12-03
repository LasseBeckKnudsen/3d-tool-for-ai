//! Guidance for agents: workflow playbooks, hints after each step, acceptance specs,
//! a scene review, and the parameter substitution used by recipes and variants.

use crate::analysis::v3json;
use crate::bvh::{self, Bvh};
use crate::mesh::V3;
use crate::session::Session;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

// ------------------------------------------------------------------ expressions

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    vars: &'a Map<String, Value>,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn eat(&mut self, c: u8) -> bool {
        self.ws();
        if self.i < self.s.len() && self.s[self.i] == c {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn expr(&mut self) -> Result<f64, String> {
        let mut v = self.term()?;
        loop {
            if self.eat(b'+') {
                v += self.term()?;
            } else if self.eat(b'-') {
                v -= self.term()?;
            } else {
                return Ok(v);
            }
        }
    }
    fn term(&mut self) -> Result<f64, String> {
        let mut v = self.power()?;
        loop {
            if self.eat(b'*') {
                v *= self.power()?;
            } else if self.eat(b'/') {
                v /= self.power()?;
            } else if self.eat(b'%') {
                v %= self.power()?;
            } else {
                return Ok(v);
            }
        }
    }
    fn power(&mut self) -> Result<f64, String> {
        let b = self.unary()?;
        if self.eat(b'^') {
            return Ok(b.powf(self.power()?));
        }
        Ok(b)
    }
    fn unary(&mut self) -> Result<f64, String> {
        if self.eat(b'-') {
            return Ok(-self.unary()?);
        }
        self.atom()
    }
    fn atom(&mut self) -> Result<f64, String> {
        self.ws();
        if self.eat(b'(') {
            let v = self.expr()?;
            if !self.eat(b')') {
                return Err("missing ')'".into());
            }
            return Ok(v);
        }
        let start = self.i;
        if self.i < self.s.len() && (self.s[self.i].is_ascii_digit() || self.s[self.i] == b'.') {
            while self.i < self.s.len() && (self.s[self.i].is_ascii_digit() || self.s[self.i] == b'.' || self.s[self.i] == b'e') {
                self.i += 1;
            }
            let t = std::str::from_utf8(&self.s[start..self.i]).unwrap_or("");
            return t.parse().map_err(|_| format!("bad number '{t}'"));
        }
        if self.eat(b'$') {}
        let start = self.i;
        while self.i < self.s.len() && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'_') {
            self.i += 1;
        }
        let name = std::str::from_utf8(&self.s[start..self.i]).unwrap_or("").to_string();
        if name.is_empty() {
            return Err(format!("unexpected '{}'", self.s.get(self.i).map(|c| *c as char).unwrap_or(' ')));
        }
        if self.eat(b'(') {
            let mut args = Vec::new();
            if !self.eat(b')') {
                loop {
                    args.push(self.expr()?);
                    if self.eat(b')') {
                        break;
                    }
                    if !self.eat(b',') {
                        return Err("expected ',' or ')'".into());
                    }
                }
            }
            let a = |i: usize| args.get(i).copied().ok_or(format!("{name}() needs more arguments"));
            return Ok(match name.as_str() {
                "min" => args.iter().copied().fold(f64::INFINITY, f64::min),
                "max" => args.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                "sqrt" => a(0)?.sqrt(),
                "abs" => a(0)?.abs(),
                "floor" => a(0)?.floor(),
                "ceil" => a(0)?.ceil(),
                "round" => a(0)?.round(),
                "sin" => a(0)?.to_radians().sin(),
                "cos" => a(0)?.to_radians().cos(),
                "tan" => a(0)?.to_radians().tan(),
                _ => return Err(format!("unknown function '{name}'. Functions: min, max, sqrt, abs, floor, ceil, round, sin, cos, tan (degrees)")),
            });
        }
        if name == "pi" {
            return Ok(std::f64::consts::PI);
        }
        match self.vars.get(&name) {
            Some(v) => v.as_f64().ok_or(format!("'{name}' is not a number")),
            None => Err(format!("unknown name '{name}'. Known: {}", self.vars.keys().cloned().collect::<Vec<_>>().join(", "))),
        }
    }
}

pub fn eval(expr: &str, vars: &Map<String, Value>) -> Result<f64, String> {
    let mut p = Parser { s: expr.as_bytes(), i: 0, vars };
    let v = p.expr()?;
    p.ws();
    if p.i != p.s.len() {
        return Err(format!("unexpected '{}' in expression '{expr}'", &expr[p.i..]));
    }
    if !v.is_finite() {
        return Err(format!("expression '{expr}' did not give a finite number"));
    }
    Ok(v)
}

/// Fill parameters into a template. A string that is exactly "$name" becomes that value
/// (any type); a string starting with "=" is evaluated as arithmetic; "${name}" inside a
/// longer string is replaced by text.
pub fn substitute(v: &Value, vars: &Map<String, Value>) -> Result<Value, String> {
    Ok(match v {
        Value::String(s) => {
            if let Some(name) = s.strip_prefix('$').filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
                return vars.get(name).cloned().ok_or(format!("no value for '${name}'. Known: {}", vars.keys().cloned().collect::<Vec<_>>().join(", ")));
            }
            if let Some(e) = s.strip_prefix('=') {
                let x = eval(e, vars)?;
                return Ok(if x.fract() == 0.0 && x.abs() < 1e15 { json!(x as i64) } else { json!(x) });
            }
            let mut out = String::new();
            let mut rest = s.as_str();
            while let Some(a) = rest.find("${") {
                out.push_str(&rest[..a]);
                let Some(b) = rest[a..].find('}') else { return Err(format!("unclosed '${{' in \"{s}\"")) };
                let name = &rest[a + 2..a + b];
                match vars.get(name) {
                    Some(Value::String(t)) => out.push_str(t),
                    Some(o) => out.push_str(&o.to_string()),
                    None => return Err(format!("no value for '${{{name}}}'")),
                }
                rest = &rest[a + b + 1..];
            }
            out.push_str(rest);
            Value::String(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| substitute(x, vars)).collect::<Result<_, _>>()?),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| Ok((k.clone(), substitute(x, vars)?))).collect::<Result<_, String>>()?),
        other => other.clone(),
    })
}

// ------------------------------------------------------------------ specs

pub const SPEC_KEYS: &[&str] = &["size", "tolerance", "watertight", "no_issues", "single_shell", "max_triangles", "min_triangles", "volume", "on_ground", "min_thickness", "has_uvs", "touching", "matches_reference"];

fn range(v: &Value, tol: f64) -> Option<(f64, f64)> {
    if let Some(x) = v.as_f64() {
        let t = x.abs() * tol;
        return Some((x - t, x + t));
    }
    let a = v.as_array().filter(|a| a.len() == 2)?;
    Some((a[0].as_f64().unwrap_or(f64::NEG_INFINITY), a[1].as_f64().unwrap_or(f64::INFINITY)))
}

/// Evaluate a spec against an object ("" = the whole scene's bounds, for size only).
/// `quick` skips the slow checks so it can run after every step.
pub fn spec_eval(s: &Session, object: &str, spec: &Value, quick: bool) -> Vec<Value> {
    let mut out = Vec::new();
    let mut add = |check: &str, pass: bool, detail: String| out.push(json!({"check": check, "pass": pass, "detail": detail}));
    let Ok(m) = s.mesh(object) else {
        add("exists", false, format!("no object named '{object}'"));
        return out;
    };
    let Ok(rep) = s.report(object, false) else { return out };
    let tol = spec.get("tolerance").and_then(|t| t.as_f64()).unwrap_or(0.02);
    let r = |x: f64| (x * 1e4).round() / 1e4;
    if let (Some(sz), Some((lo, hi))) = (spec.get("size"), m.bbox()) {
        let d = hi - lo;
        for (i, k) in ["x", "y", "z"].iter().enumerate() {
            let want = sz.get(k).or_else(|| sz.as_array().and_then(|a| a.get(i)));
            if let Some((a, b)) = want.and_then(|w| range(w, tol)) {
                let pass = d[i] >= a - 1e-9 && d[i] <= b + 1e-9;
                add(&format!("size.{k}"), pass, format!("{} is {}{}", k, r(d[i]), if pass { String::new() } else { format!(", wanted {} to {}", r(a), r(b)) }));
            }
        }
    }
    if spec.get("watertight").and_then(|v| v.as_bool()) == Some(true) {
        add("watertight", rep.watertight, if rep.watertight { "closed".into() } else { "the mesh has open edges or non-manifold edges; `repair` or `fill_holes`".into() });
    }
    if spec.get("no_issues").and_then(|v| v.as_bool()) == Some(true) {
        let bad: Vec<String> = rep.issues.iter().filter(|i| i.severity != "info").map(|i| format!("{}:{}", i.code, i.count)).collect();
        add("no_issues", bad.is_empty(), if bad.is_empty() { "none".into() } else { bad.join(", ") });
    }
    if spec.get("single_shell").and_then(|v| v.as_bool()) == Some(true) {
        add("single_shell", rep.components == 1, format!("{} separate shell(s){}", rep.components, if rep.components > 1 { "; fuse them with boolean union" } else { "" }));
    }
    if let Some(n) = spec.get("max_triangles").and_then(|v| v.as_u64()) {
        add("max_triangles", rep.triangles as u64 <= n, format!("{} triangles, limit {n}{}", rep.triangles, if rep.triangles as u64 > n { "; `optimize` can reduce them" } else { "" }));
    }
    if let Some(n) = spec.get("min_triangles").and_then(|v| v.as_u64()) {
        add("min_triangles", rep.triangles as u64 >= n, format!("{} triangles, minimum {n}", rep.triangles));
    }
    if let Some((a, b)) = spec.get("volume").and_then(|v| range(v, tol)) {
        match rep.volume {
            Some(v) => add("volume", v >= a && v <= b, format!("volume is {}, wanted {} to {}", r(v), r(a), r(b))),
            None => add("volume", false, "the mesh is not closed, so it has no volume".into()),
        }
    }
    if spec.get("on_ground").and_then(|v| v.as_bool()) == Some(true) {
        if let Some((lo, hi)) = m.bbox() {
            let pass = lo.z.abs() <= (hi - lo).length() * 1e-4 + 1e-9;
            add("on_ground", pass, format!("lowest point is at z = {}{}", r(lo.z), if pass { "" } else { "; `align` with z \"min\" and no target puts it on z = 0" }));
        }
    }
    if spec.get("has_uvs").and_then(|v| v.as_bool()) == Some(true) {
        add("has_uvs", m.has_uvs(), if m.has_uvs() { "unwrapped".into() } else { "no UVs; run `unwrap`".into() });
    }
    if let Some(names) = spec.get("touching").and_then(|v| v.as_array()) {
        for n in names.iter().filter_map(|n| n.as_str()) {
            match (m.bbox(), s.mesh(n).ok().and_then(|o| o.bbox())) {
                (Some((lo, hi)), Some((l2, h2))) => {
                    let pad = V3::splat((hi - lo).length() * 1e-5 + 1e-9);
                    let pass = (lo - pad).cmple(h2).all() && (hi + pad).cmpge(l2).all();
                    add(&format!("touching.{n}"), pass, if pass { "bounding boxes touch".into() } else { format!("does not reach '{n}'; use `align` or `measure`") });
                }
                _ => add(&format!("touching.{n}"), false, format!("no object named '{n}'")),
            }
        }
    }
    if !quick {
        if let Some(t) = spec.get("min_thickness").and_then(|v| v.as_f64()) {
            if rep.watertight {
                let b = Bvh::build(m);
                match bvh::min_thickness(m, &b, 20_000) {
                    Some((d, f, at)) => add("min_thickness", d >= t, format!("thinnest wall is {} at face {f} near {}", r(d), v3json(at))),
                    None => add("min_thickness", false, "could not measure wall thickness".into()),
                }
            } else {
                add("min_thickness", false, "wall thickness needs a closed mesh".into());
            }
        }
        if let Some(mr) = spec.get("matches_reference") {
            let image = mr.get("image").and_then(|v| v.as_str()).unwrap_or("");
            let view = mr.get("view").and_then(|v| v.as_str()).unwrap_or("front");
            let min = mr.get("min").and_then(|v| v.as_f64()).unwrap_or(0.85);
            match crate::handlers2::reference_match(s, image, &[object.to_string()], view, 40.0) {
                Ok((v, _)) => {
                    let score = v["match"].as_f64().unwrap_or(0.0);
                    add("matches_reference", score >= min, format!("outline match {score} from the {view}, wanted at least {min}{}", if score >= min { "" } else { "; run `reference` for where it differs" }));
                }
                Err(e) => add("matches_reference", false, e),
            }
        }
    }
    out
}

fn spec_line(checks: &[Value]) -> Value {
    let fails: Vec<String> = checks.iter().filter(|c| c["pass"] == json!(false)).map(|c| format!("{}: {}", c["check"].as_str().unwrap_or(""), c["detail"].as_str().unwrap_or(""))).collect();
    json!({"passing": checks.len() - fails.len(), "of": checks.len(), "failing": fails})
}

// ------------------------------------------------------------------ hints after a step

/// Tell the agent what its last step broke and where the spec stands.
pub fn step_hints(s: &Session, before: &HashMap<String, (bool, Vec<String>)>, v: &mut Value, hints: &mut Vec<String>) {
    let Some(obj) = v.get("object").and_then(|o| o.as_str()).map(String::from) else { return };
    let Some(res) = v.get("result").filter(|r| r.is_object()).cloned() else { return };
    let after: Vec<String> = res.get("issues").and_then(|i| i.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).map(|x| x.split(':').next().unwrap_or(x).to_string()).collect()).unwrap_or_default();
    if let Some((was_tight, codes)) = before.get(&obj) {
        let new: Vec<&String> = after.iter().filter(|c| !codes.contains(c)).collect();
        if !new.is_empty() {
            hints.push(format!("this step introduced {} on '{obj}'. `inspect` shows where and how to fix it; `undo` takes the step back", new.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
        } else if *was_tight && res.get("watertight") == Some(&json!(false)) {
            hints.push(format!("'{obj}' was closed before this step and is open now"));
        }
    } else if !after.is_empty() {
        hints.push(format!("'{obj}' starts with issues ({}). `inspect` explains each one", after.join(", ")));
    }
    if let Some((_, spec)) = s.scene.specs.iter().find(|(n, _)| *n == obj) {
        v["spec"] = spec_line(&spec_eval(s, &obj, spec, true));
    }
}

// ------------------------------------------------------------------ review

/// Whole-scene critique: what a careful reviewer would point out before export.
pub fn review(s: &Session) -> Value {
    let mut findings: Vec<Value> = Vec::new();
    let mut add = |sev: &str, object: &str, message: String, fix: &str| findings.push(json!({"severity": sev, "object": object, "message": message, "suggested_fix": fix}));
    let objs = &s.scene.objects;
    let boxes: Vec<Option<(V3, V3)>> = objs.iter().map(|(_, o)| o.mesh.bbox()).collect();
    let mut scene: Option<(V3, V3)> = None;
    for b in boxes.iter().flatten() {
        scene = Some(scene.map_or(*b, |(l, h)| (l.min(b.0), h.max(b.1))));
    }
    let scene_diag = scene.map_or(0.0, |(l, h)| (h - l).length());
    let mut density: Vec<(usize, f64)> = Vec::new();
    for (i, (name, o)) in objs.iter().enumerate() {
        let m = &o.mesh;
        let Ok(rep) = s.report(name, false) else { continue };
        for iss in rep.issues.iter().filter(|x| x.severity != "info") {
            add(iss.severity, name, format!("{} ({}): {}", iss.code, iss.count, iss.message), iss.fix);
        }
        if rep.components > 1 {
            add("warning", name, format!("made of {} separate shells that are not fused", rep.components), "boolean union the parts if it should be one solid (needed for 3D printing), or leave it for a game asset");
        }
        let Some((lo, hi)) = boxes[i] else {
            add("warning", name, "has no geometry".into(), "delete it");
            continue;
        };
        let d = hi - lo;
        if scene_diag > 0.0 && d.length() < scene_diag * 0.005 && objs.len() > 1 {
            add("warning", name, format!("is tiny next to the rest of the scene (size {})", v3json(d)), "check its scale with `measure`; it may be a leftover or in the wrong units");
        }
        let (mx, mn) = (d.max_element(), d.min_element());
        if mn > 0.0 && mx / mn > 200.0 {
            add("info", name, format!("is extremely thin or long (longest side {:.0}x the shortest)", mx / mn), "confirm this is intended");
        }
        if rep.area > 0.0 {
            density.push((i, rep.triangles as f64 / rep.area));
        }
        if objs.len() > 1 {
            let pad = V3::splat(d.length() * 1e-6 + 1e-9);
            let mut touching = false;
            for (j, b) in boxes.iter().enumerate() {
                let Some((l2, h2)) = b else { continue };
                if j == i || !((lo - pad).cmple(*h2).all() && (hi + pad).cmpge(*l2).all()) {
                    continue;
                }
                touching = true;
                let ov = (hi.min(*h2) - lo.max(*l2)).max(V3::ZERO);
                let vol = ov.x * ov.y * ov.z;
                let small = (d.x * d.y * d.z).min({
                    let e = *h2 - *l2;
                    e.x * e.y * e.z
                });
                if j > i && small > 0.0 && vol / small > 0.02 {
                    add("info", name, format!("overlaps '{}' but they are separate objects", objs[j].0), "boolean union fuses them into one solid; if they are separate parts, leave them or add clearance");
                }
            }
            if !touching {
                add("warning", name, "floats apart from every other object".into(), "attach it with `align` (e.g. z \"outside_max\" on the object it sits on) or check positions with `measure`");
            }
        }
        if rep.watertight && m.num_faces() <= 150_000 {
            let b = Bvh::build(m);
            if let Some((t, f, at)) = bvh::min_thickness(m, &b, 6000) {
                if t < d.length() * 0.004 {
                    add("warning", name, format!("has a very thin wall: {:.5} at face {f} near {}", t, v3json(at)), "thicken it (solidify with more thickness, or move the faces apart); thin walls break in printing and z-fight in renders");
                }
            }
        }
        if let Some((_, spec)) = s.scene.specs.iter().find(|(n, _)| n == name) {
            for c in spec_eval(s, name, spec, false).iter().filter(|c| c["pass"] == json!(false)) {
                add("error", name, format!("spec check {} fails: {}", c["check"].as_str().unwrap_or(""), c["detail"].as_str().unwrap_or("")), "see the detail");
            }
        }
    }
    if density.len() > 2 {
        let mut ds: Vec<f64> = density.iter().map(|d| d.1).collect();
        ds.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let med = ds[ds.len() / 2];
        for (i, d) in &density {
            if med > 0.0 && d / med > 25.0 && objs[*i].1.mesh.num_triangles() > 2000 {
                add("info", &objs[*i].0, format!("is {:.0}x denser in triangles than the typical object here", d / med), "`optimize` it, or lower its segment counts");
            }
        }
    }
    let with_uv = objs.iter().filter(|(_, o)| o.mesh.has_uvs()).count();
    if with_uv > 0 && with_uv < objs.len() {
        let missing: Vec<&str> = objs.iter().filter(|(_, o)| !o.mesh.has_uvs()).map(|(n, _)| n.as_str()).collect();
        add("info", "", format!("some objects have UVs and others do not: {}", missing.join(", ")), "`unwrap` the rest if the model will be textured");
    }
    if let Some((lo, hi)) = scene {
        if lo.z.abs() > (hi - lo).length() * 1e-3 {
            add("info", "", format!("the scene's lowest point is at z = {:.4}, not on the ground plane", lo.z), "if it should stand on the ground, `align` the base object with z \"min\"");
        }
    }
    let errors = findings.iter().filter(|f| f["severity"] == "error").count();
    let warnings = findings.iter().filter(|f| f["severity"] == "warning").count();
    let detail = crate::handlers3::detail_note(s);
    let mut v = json!({
        "verdict": if objs.is_empty() { "empty" } else if errors > 0 { "broken" } else if warnings > 0 { "needs_attention" } else if detail.is_some() { "blockout_only" } else { "ready" },
        "errors": errors, "warnings": warnings,
        "findings": findings,
        "next": if errors + warnings > 0 { "fix errors first, then warnings; re-run `review`" } else if detail.is_some() { "the mesh is clean, but the model is still a blockout: follow `detail.do_next`, then review again" } else { "render once more to confirm the look, then export" },
    });
    if let Some(d) = detail {
        v["detail"] = d;
    }
    v
}

// ------------------------------------------------------------------ playbooks

pub const TOPICS: &[(&str, &str)] = &[
    ("start", "The core loop and the habits that keep a model correct."),
    ("hard_surface", "Mechanical parts, furniture, buildings, props with flat faces and crisp edges."),
    ("humanoid", "SUBJECT RECIPE: people and human-like characters."),
    ("creature", "SUBJECT RECIPE: animals, monsters, anything with a body and limbs that is not human."),
    ("nature", "SUBJECT RECIPE: trees, plants, rocks, terrain."),
    ("vehicle", "SUBJECT RECIPE: cars, ships, aircraft, machines."),
    ("environment", "SUBJECT RECIPE: buildings, rooms, architecture, set pieces."),
    ("prop", "SUBJECT RECIPE: everything else: furniture, weapons, tools, containers, items."),
    ("detail", "Turning a blockout of plain shapes into a finished asset: the detail ladder."),
    ("organic", "Rocks, terrain, creatures, soft rounded forms."),
    ("from_reference", "Modelling from one or more reference images."),
    ("printable", "Solids for 3D printing: closed, one shell, thick enough."),
    ("game_asset", "Low triangle counts, UVs, smooth shading, GLB export."),
    ("repair", "Fixing an imported or broken mesh."),
    ("uv", "Unwrapping and checking UVs."),
    ("optimize", "Reducing triangle count without losing the shape."),
    ("verify", "Checking a model before calling it done."),
];

pub fn playbook(topic: &str) -> Option<Value> {
    let steps: &[&str] = match topic {
        "start" => &[
            "Cheapest way to work: put a whole build in one JSON file and run it with `kiln run file.json --project p.kiln`, ending the file with one `render` (add \"beside\": <reference image> to see target and model in one picture). Long batches print a short result. Edit the file and run again from a `reset` rather than patching the scene step by step.",
            "No outside script is needed for repeated parts: `repeat` loops operations with a counter and arithmetic, `radial_array` and `array` copy in rings and rows, `scatter` spreads copies over a surface, and `tube` with `radii` makes any tapered limb or branch between points.",
            "Work in small batches while exploring: 3 to 8 operations, then read the results. Every change returns size, watertight and issues for the object: read them instead of assuming.",
            "Pick the recipe for what you are making and follow it: {\"op\":\"guide\",\"topic\":\"humanoid\"} (people and characters), \"creature\", \"nature\" (trees, plants, rocks), \"vehicle\", \"environment\" (buildings, architecture) or \"prop\" (everything else). Each says which tools fit that kind of subject and which do not.",
            "With a reference picture the first operation is `blockout`: {\"op\":\"blockout\",\"image\":\"ref.jpg\",\"height\":1.7}. It builds a guide with the picture's exact outline, lists the picture's parts with colours and sizes in model units, and renders the guide beside the reference. Take every proportion from it instead of estimating by eye.",
            "Boxes, spheres and cylinders are for blocking out only. Give every part the eye lands on real form before export: an outline (`prism`, `lathe`, `tube` with `radii`, `trace`), `bevel`, `taper`/`bend`/`twist`, `subdivide` + `sculpt`, `displace`, `inset` + `extrude`. The steps are in {\"op\":\"guide\",\"topic\":\"detail\"}; `review` and `export` tell you when a model is still mostly plain shapes.",
            "Place parts with `align` rather than computing coordinates: {\"op\":\"align\",\"object\":\"lid\",\"to\":\"body\",\"x\":\"center\",\"y\":\"center\",\"z\":\"outside_max\"}. Use a small negative `gap` when the parts will be fused.",
            "Select faces by meaning, not by id: face names such as \"top\" or \"side\" on primitives, {\"side\":\"+z\",\"extreme\":true}, or a box query. Preview a selection before using it: {\"op\":\"render\",\"object\":\"body\",\"highlight\":\"top\"}.",
            "State what done means early with `spec` (sizes, watertight, triangle budget, reference match). Each later result then reports which checks pass.",
            "Take a `checkpoint` before anything risky (bevel, boolean chains, decimate). `restore` returns to it; `compare` measures what changed since.",
            "Unsure about a number? Try several at once: {\"op\":\"variants\",\"ops\":[...],\"vary\":{\"r\":[0.2,0.3,0.4]}} renders them side by side without changing the scene.",
            "Look beyond flat colour with `material`: glow for lamps and windows, opacity for glass, double_sided for single-layer leaves and cloth, a texture for painted detail.",
            "Finish with `review`, then one `render`, then `export` (\"merge\": true combines same-looking objects; the result reports triangles, size and whether it stands on the ground, so no re-import is needed).",
        ],
        "hard_surface" => &[
            "Build the main body from a box, prism (any 2D outline extruded) or lathe. Prefer one prism with the right outline over many boxes fused together.",
            "Cut holes, slots and pockets with boolean difference. Make the cutting tool longer than the wall it goes through so it pokes out both sides; coincident faces are the main cause of bad booleans.",
            "Add bosses and ribs with extrude on a named or queried face, or with boolean union of an overlapping part (overlap by a little, never just touch).",
            "Panels and recesses: `inset` a face, then `extrude` the inner face with a negative distance.",
            "Bevel last, and bevel parts before a boolean rather than after when you can. Width must stay well under the shortest edge; the error message tells you that length.",
            "Check thickness and internal shape with a cross-section: {\"op\":\"render\",\"section\":{\"axis\":\"y\",\"at\":0}} or `section` for the cut's area and outline.",
            "After booleans the faces are n-gons, which is fine. Run `triangulate` only if the target needs triangles.",
        ],
        "humanoid" => &[
            "Method: one connected body from a skeleton, clothing as shells over it, hair from the picture's outline, face and hands sculpted. Never a stack of capsules and balls.",
            "1. Body: {\"op\":\"blockout\",\"image\":...,\"height\":1.7} builds it with `skin` from the picture's skeleton and returns the `limbs`. Look at the right view, then edit the limbs and rebuild with `skin`: head depth 1 and a little forward, chest depth 0.6 to 0.75, hips slightly deeper than the waist, feet as points running forward to negative y, a nose as a short limb. The body under loose clothes is narrower than the picture's outline.",
            "2. Hands and feet: extra `skin` limbs. A palm (depth 0.45) with four tapered fingers and a thumb; a foot or boot as a limb from heel to toe with a larger radius at the ball. Keep them in the same `skin` call as the body so they join smoothly.",
            "3. Clothing: shells fitted over the body, one per garment, in the colour the part list gives. A tunic, skirt or coat is a `lathe` with an elliptical profile (scale y after) or a `tube` along the torso with `radii` a little larger than the body's; sleeves and trouser legs are `tube`s along the limb paths with slightly larger radii. Ragged or shaped edges: `trace` inflate of that region, or `trim` and `sculpt`. Belts, straps and cuffs are thin `tube` rings or `torus` shapes scaled to fit, slightly proud of the cloth.",
            "4. Hair: from the picture, see the hair step in {\"op\":\"guide\",\"topic\":\"detail\"}: `trace` inflate of the hair region with puff about 1.6, shifted back, lock lines cut with `sculpt`.",
            "5. Face: `sculpt` on the head (it needs density: the skin has it). Eye sockets pushed in (negative strength, mirror x), brow ridge, cheeks, nose bridge, mouth line as a short path with negative strength, chin. Eyes are small spheres set into the sockets; ears small flattened limbs or spheres.",
            "6. Folds and wear: a few `sculpt` paths with negative strength where cloth gathers (elbows, waist above the belt, knees), then `shade` smooth. `fuse` parts of one garment that should be continuous; keep garments separate from each other and from the body.",
            "7. Check against the reference from the front with {\"op\":\"render\",\"beside\":...} and `reference`, and always look at the side and back views before export.",
        ],
        "creature" => &[
            "Method: `skin` for the whole body. A creature is a skeleton with radii: spine, neck, head, tail, legs, wings or fins as limbs. Round and connected from every angle by construction.",
            "1. With a side or front picture: `blockout` and edit the returned limbs. Without a usable picture: write the limbs by hand, starting with the spine as one limb from hips to head with radii that swell at the chest and belly.",
            "2. Depth per limb: a body is usually deeper than it is wide when seen from the front (a horse, a dog) and the reverse when seen from the side. Set `depth` to say so. Legs 1, tails 1, wings and fins 0.15 to 0.3, a snout 0.8.",
            "3. Pose the limbs in 3D: legs go down and slightly out, the tail back (positive y), the head forward (negative y). A front picture puts everything at y = 0; move it.",
            "4. Features: horns, claws, teeth, spikes and ears as short tapered limbs in the same `skin` call, or as `cone`s `scatter`ed along the back for a row of spikes.",
            "5. Surface: `sculpt` for muscle bulges, eye sockets, nostrils, jaw line; `displace` at a small strength for hide or scales; `shade` smooth.",
            "6. Shells such as armour plates, saddles or shells are separate parts fitted over the body, as clothing is on a humanoid.",
        ],
        "nature" => &[
            "Trees: trunk, roots and main branches are ONE `skin` (trunk limb with radii that flare at the base, branch limbs that leave it and taper, root limbs along the ground), or `tube`s with `radii` joined by `fuse`. Bark: `displace` at a small strength plus a few long `sculpt` grooves with negative strength. `blockout` on a tree picture gives the trunk and crown masses and their sizes.",
            "Foliage: crown masses are `icosphere`s (or the blockout's masses) with `displace`, in a dark leaf colour so gaps read as shadow. Leaves on top: one leaf card (`draw_texture` with a transparent background on a `plane`, \"double_sided\": true) spread with `scatter` over the crown masses, a few hundred, with `droop` and `tilt`. Make two or three leaf tones. Large stylised leaves want fewer, bigger cards in layers.",
            "Plants and flowers: stems are `tube`s with `radii`; leaves and petals are cards or thin `prism` outlines bent with `bend`, repeated with `radial_array`.",
            "Rocks: an `icosphere` (subdivisions 3) or a `hull` of scattered points, `displace` with a large `scale` for the big shape and again with a small one for grain, then `sculpt` flatten on a few faces for planes. Cliffs and boulders are several of these `fuse`d.",
            "Terrain: a `plane` with many `segments`, `displace` for relief, `sculpt` for paths and river beds.",
            "Nothing in nature is symmetric or straight: vary radii, add `bend` and `twist`, use different seeds.",
        ],
        "vehicle" => &[
            "Method: outlines and cuts, not skins. The body is a `prism` of its side outline (trace the outline from a side picture with `trace` mode prism when there is one), narrowed toward the roof with `taper`, with edges softened by `bevel` (segments 2). For soft, toy-like bodywork `fuse` the body with its fenders at a small `blend` and check the preview.",
            "Reference pictures are usually three-quarter views: `blockout` gives sizes and colours only there. Do not build on its body; take proportions from the part list and `reference_info`.",
            "Cabin and windows: cut the cabin out with boolean difference, then cut window openings right through and put thin glass panes in them with `material` opacity. Seats, dashboard and steering wheel inside make the model read as real.",
            "Wheels: one wheel made well, then `duplicate` and `mirror`: a `lathe` tyre profile with a rounded shoulder, tread blocks by `radial_array`, a hub with inset spokes or bolt holes. Wheel arches are boolean cuts in the body with a `torus`-section flare.",
            "Panels and trim: `inset` then `extrude` for door lines, bonnet seams and grilles; bumpers, mirrors, lamps, handles, racks and exhausts are separate small parts built with `tube`, `lathe` and bevelled boxes. Lamps get `material` emission.",
            "Check from the same angle as the reference: {\"op\":\"render\",\"views\":[{\"azimuth\":..,\"elevation\":..}],\"beside\":...}.",
        ],
        "environment" => &[
            "Method: crisp solids, repetition and booleans. Walls are `prism`s of their outline (a gable wall is one prism, not a box plus a wedge); roofs are `prism`s or thin slabs rotated into place; curved or sagging forms come from `bend` after giving the part segments.",
            "Openings: cut doors and windows with boolean difference and `keep_tools` to reuse the cutter, then build frames with `tube` along the opening's outline, sills and lintels as bevelled boxes, glass as a pane with `material` (emission for lit windows, opacity for glass).",
            "Repetition: one roof tile, plank, brick or stone made well (bevelled, slightly irregular), then `array`, `repeat` with `$i` arithmetic, or `scatter`. Offset alternate rows and vary colour between two or three tones.",
            "Structure reads as real when it is expressed: beams, posts, corner stones, a plinth, bargeboards, a chimney with a cap, steps. Give them real thickness and let them stand proud of the wall.",
            "Age and hand-made character: nothing perfectly straight. A small `taper`, `bend` or `twist` on walls and chimneys, `sculpt` dents, uneven stone sizes.",
            "Do not `fuse` buildings: it rounds the edges that make them read. Use boolean union where parts must be one solid, and leave the rest as overlapping solids.",
            "A three-quarter reference gives sizes and colours through `blockout`, not a usable body; build from the part list.",
        ],
        "prop" => &[
            "Pick the method by the object's nature. Turned or round (bottles, vases, lamps, barrels, wheels, knobs): `lathe` of the profile, or `trace` mode lathe from a picture. Flat outline with thickness (keys, blades, brackets, signs, gears): `prism` of the outline, or `trace` mode prism. Bent rod or pipe (handles, rails, cables, frames): `tube` along a path. Boxy with openings (crates, cabinets, machines): boxes with boolean cuts, `inset` and `extrude`. Soft or organic (bags, cushions, food): `skin` or fused blobs with `sculpt`.",
            "Build each functional piece as its own part with real thickness: a blade and a guard and a grip and a pommel, not one shape. Join pieces that are one solid with boolean union; `fuse` only soft things.",
            "Edges: `bevel` everything a hand would touch (segments 2). Sharp-edged boxes are the most common reason a prop looks unfinished.",
            "Detail by repetition: rivets, planks, bands, straps, stitches and teeth from `radial_array`, `array`, `repeat` and `scatter`.",
            "Materials tell half the story: metal parts `metallic` 1 with lower `roughness`, glass with `opacity`, lights with `emission`, labels and decals from `draw_texture`.",
        ],
        "detail" => &[
            "Work in three passes and look at a render after each. Pass 1, big shapes: the silhouette from front and side matches the reference (`blockout` guide, `reference`, `render` with \"beside\"). Pass 2, forms: each part gets its own shape. Pass 3, surface: edges, grooves, texture. Do not start pass 3 while pass 1 is off.",
            "Replace, do not decorate. A box that should be a car body becomes a `prism` of its side outline; a cylinder that should be a leg becomes a `tube` with `radii` that swell at the calf and narrow at the ankle; a ball that should be a head becomes a `lathe` of the head's profile or an inflated `trace` region. One well-shaped part beats five primitives stuck together.",
            "Nothing made by people or nature has a razor edge or a perfectly straight side. `bevel` hard edges (segments 2 for a rounded look), `taper` limbs and posts, `bend` or `twist` anything that sags, leans or grows.",
            "Bodies, creatures and anything with limbs: build them with `skin`, not from capsules and balls. A skin is a list of limbs, each a path of points with a radius per point and a `depth`; all limbs come out as one smooth connected body. `blockout` returns the limbs it read from the picture: edit those (depth, y positions, extra limbs for nose, hair, feet, fingers) and run `skin` again rather than starting over. Clothing and gear are then separate parts fitted over the body.",
            "Connect what is connected in real life. Parts that merely poke through each other look like a toy kit. {\"op\":\"fuse\",\"objects\":[\"torso\",\"arm_*\",\"leg_*\",\"head\"],\"name\":\"body\",\"blend\":0.04} melts them into one skin with rounded joints and keeps each part's colour. It previews first: open the before-and-after picture it returns, keep it with \"apply\": true only if the bottom row looks better. Good for bodies, creatures, trunks with branches and roots, soft bodywork; wrong for crisp buildings, crates and anything with thin parts. For hard parts use boolean union instead.",
            "Soft forms: `subdivide` (levels 1 or 2, smooth) so there are vertices to move, then `sculpt`. Bulge: {\"op\":\"sculpt\",\"object\":\"head\",\"at\":[0.07,-0.1,1.5],\"radius\":0.06,\"strength\":0.02,\"mirror\":\"x\"} for cheeks. Groove or fold: a `path` with negative strength, for cloth folds, bark furrows, panel seams, the line between lips. Ridge: a `path` with positive strength then mode \"pinch\", for brows, a nose bridge, knuckles, roots.",
            "Faces and hands decide whether a character reads as a toy. A face needs at least: brow ridge, eye sockets pushed in, a nose that sticks out, a mouth line, cheeks, ears. A hand needs a palm and fingers that taper. Hair: take it from the picture, not from a cap and tubes. Find the hair's area in the part list (`segment` or `blockout`), then {\"op\":\"trace\",\"image\":...,\"mode\":\"inflate\",\"region\":[id],\"height\":H,\"puff\":1.6,\"name\":\"hair\"} gives a hair mass with the picture's exact outline, tufts included, that wraps the head. Shift it back a little so the face shows, cut the lock lines in with `sculpt` paths of negative strength that follow the flow from the crown, and add only a few tapered `skin` limbs for tufts that stick out toward the viewer.",
            "Hard surfaces: `inset` then `extrude` for panels, door lines, window frames and trim; boolean cuts for vents, arches and wheel wells; a `sculpt` flatten or dent for wear. Repeated detail (tiles, planks, tread, rivets) comes from `array`, `radial_array`, `repeat` and `scatter` of one well-made piece.",
            "Rough natural surfaces: `displace` at a small strength after subdividing (bark, stone, soil), then a few `sculpt` grooves where the reference shows the big ones.",
            "Colour detail the geometry cannot carry: `project_texture` paints the reference onto the parts seen from that side; `draw_texture` makes decals, stripes and leaf cards.",
            "Check close up: {\"op\":\"render\",\"focus\":[\"head\"],\"views\":[\"front\",\"right\"]} zooms on a part. Stop adding when a close-up beside the reference no longer shows an obvious difference in shape.",
        ],
        "organic" => &[
            "Start from an icosphere (even triangles) or a subdivided box (all quads), not a UV sphere, when you will displace or sculpt-like deform.",
            "Rough the form by combining overlapping spheres, capsules and tubes, then fuse them: boolean union, or `remesh` to rebuild everything as one even skin (it also removes hidden interior faces).",
            "Round it with `subdivide` (smooth) or `smooth`; add surface variation with `displace` (same seed gives the same result).",
            "Use `shade` smooth so renders and exports show a continuous surface instead of facets.",
            "If the density matters, `optimize` at the end tries several methods and reports how far each strays from the original; you choose whether to apply one or keep it as a separate copy.",
        ],
        "from_reference" => &[
            "Always begin with {\"op\":\"blockout\",\"image\":\"ref.png\",\"height\":1.7}: one call gives a plain outline guide shape, the part map with sizes and colours, and a render beside the reference. Add \"side\": <picture from the right> when you have one, so the depth is real instead of guessed. The steps below are what it is made of and how to go further.",
            "Organic subject (character, creature, plant) from one front picture: {\"op\":\"trace\",\"image\":\"ref.png\",\"mode\":\"inflate\",\"height\":1.7,\"name\":\"body\"} puffs the outline into a rounded solid whose front outline matches the picture exactly. Then {\"op\":\"project_texture\",\"object\":\"body\",\"image\":\"ref.png\"} paints the picture onto it. That gives a recognisable base in two operations; spend the rest of the effort on depth: scale thickness along Y, add or replace parts that stick out (nose, hair, feet, hands, a snout), and check from the side.",
            "See what parts the picture has: {\"op\":\"segment\",\"image\":\"ref.png\",\"height\":1.7} lists its colour areas with colour, position and size in model units and writes a numbered map. Build chosen areas as their own inflated part with `trace` \"region\": [ids], or all of them with \"parts\": true, then layer them (move a belt or boots slightly forward, scale them thicker).",
            "A projected picture is right from the front only: the back shows it mirrored and the rim shows streaks. For parts seen from all sides (hair, a hat, a backpack) model them separately with plain colours, or project a second picture from that side.",
            "Measure first: {\"op\":\"reference_info\",\"image\":\"ref.png\"} returns the subject's width-to-height ratio, its width at each height band, symmetry, enclosed openings and main colours. Use those numbers for sizes instead of estimating by eye.",
            "Get a starting shape straight from the picture with `trace`: mode \"lathe\" for round symmetric things (vases, bottles, lamps, chess pieces), mode \"prism\" for flat outlines (logos, brackets, keys, letters, side profiles). It returns the traced points so you can edit and rebuild.",
            "With two or three views (front, right, top) use `carve`: it intersects the silhouettes into one solid, which captures the overall volume. Refine from there.",
            "Look at target and model together: {\"op\":\"render\",\"beside\":\"ref.png\",\"views\":[\"front\",\"right\",\"iso\"]}.",
            "Compare as you go: {\"op\":\"reference\",\"image\":\"ref.png\",\"object\":\"vase\",\"view\":\"front\"} gives a match score, says at which heights the model is too wide or narrow, and writes an overlay picture. Fix the biggest difference, compare again.",
            "Make the target explicit: {\"op\":\"spec\",\"object\":\"vase\",\"matches_reference\":{\"image\":\"ref.png\",\"view\":\"front\",\"min\":0.9}}. `check` then tells you when you are there.",
            "The image should show the subject on a plain or transparent background, seen straight on (not in perspective). Photos at an angle only give rough proportions.",
            "An outline cannot show depth or surface detail. After the silhouette matches, add those from the picture by eye and check with normal renders.",
        ],
        "printable" => &[
            "Set the bar first: {\"op\":\"spec\",\"object\":\"part\",\"watertight\":true,\"single_shell\":true,\"no_issues\":true,\"min_thickness\":0.8,\"on_ground\":true} (thickness in your units).",
            "Fuse every part with boolean union. `join` only groups shells; slicers need one closed solid.",
            "Hollow objects need real wall thickness: `solidify` an open surface, or subtract a smaller copy.",
            "Check walls with `inspect` (min_wall_thickness) and look inside with a section render.",
            "Put the part on the bed: {\"op\":\"align\",\"object\":\"part\",\"z\":\"min\"}. Export STL; it stays Z-up.",
        ],
        "game_asset" => &[
            "Decide the triangle budget and record it: {\"op\":\"spec\",\"object\":\"prop\",\"max_triangles\":2000,\"has_uvs\":true}.",
            "Model normally, then run `optimize` toward the budget. It only reports: compare the candidates and apply the one with the lowest deviation that is still closed, or save it with `as` to keep the full version too.",
            "Run `shade` smooth with an angle near 30 to 45 so curved parts look round and hard edges stay crisp. This costs no triangles.",
            "Unwrap last, after all topology changes: `unwrap` method \"smart\" for general shapes, \"box\" for blocky ones. Check with {\"op\":\"render\",\"mode\":\"uv\"}: squares should stay square and similar in size.",
            "Foliage, grass, hair and fences: draw one card with `draw_texture` (transparent background), put it on a `plane` with `unwrap` planar and {\"op\":\"material\",\"texture\":...,\"double_sided\":true}, then `scatter` it over a rough canopy shape. One card is 2 triangles.",
            "Glowing windows and lamps: {\"op\":\"material\",\"object\":\"window\",\"emission\":\"#ffd27a\",\"emission_strength\":2}. Glass: \"opacity\": 0.4.",
            "Rounded edges read as higher quality than sharp boxes: `bevel` with \"segments\": 2 on the main body before adding parts.",
            "Parts of one colour may simply overlap; they do not need to be fused for a game asset.",
            "Export GLB with \"merge\": true. It is written Y-up with normals, UVs, colours as linear values, textures embedded, and glow, opacity and double-sided flags.",
        ],
        "repair" => &[
            "`import`, then `inspect`: every issue comes with ids, locations and the operation that fixes it.",
            "`repair` runs the usual sequence (weld, remove bad faces, fill holes, recalculate normals) and reports issues before and after.",
            "Still open? Render: red edges are the open boundaries. `weld` with a larger distance closes seams; `fill_holes` caps simple loops.",
            "Self-intersections or tangled interiors: `remesh` rebuilds a clean outer skin, at the cost of rounding sharp edges. `compare` against a checkpoint shows how much the shape moved.",
        ],
        "uv" => &[
            "Unwrap after the shape is final: any operation that changes topology drops UVs (the result says so).",
            "Methods: \"smart\" cuts the surface into islands of similarly facing faces and packs them (best default); \"box\" projects from six sides; \"cylinder\" and \"sphere\" wrap around an axis; \"planar\" projects flat along an axis.",
            "Read the returned stats: area_distortion_max near 1 is even, coverage is how much of the texture is used, islands is the number of pieces.",
            "Look at it two ways: {\"op\":\"render\",\"mode\":\"uv\"} shows a checker on the model; `uv_layout` draws the islands in texture space.",
            "Too many small islands: raise the smart `angle`. Stretched checker: lower it, or use another method for that shape.",
        ],
        "optimize" => &[
            "Optimizing is your call, not a required step: `optimize` changes nothing unless you tell it to.",
            "{\"op\":\"optimize\",\"object\":\"rock\",\"ratio\":0.25} tries every method, measures each against the original and returns the table. Decide from the numbers whether the saving is worth the deviation.",
            "To keep both versions, add \"as\":\"rock_low\": the best candidate becomes a second object and the original is untouched. Render both, `compare` them, export whichever you need and `delete` the other.",
            "To replace the object in place, add \"apply\":\"best\" or a method name such as \"apply\":\"voxel\". One `undo` takes it back.",
            "Reading the table: max_deviation_percent_of_size under about 0.5 is visually identical at normal viewing distance; watertight should stay true if the original was.",
            "Flat-faced mechanical parts: planar is lossless, so try it first; if it does not reach the target, collapse. Scans and sculpted forms: collapse. Tangled or overlapping geometry: voxel. Distant background objects: cluster.",
            "`quads` pairs triangles back into quads afterwards if the target tool prefers them.",
        ],
        "verify" => &[
            "`review` lists everything a careful reviewer would raise: issues, floating or overlapping parts, thin walls, density outliers, failed spec checks.",
            "`render` the default four views. Magenta means back faces (flipped normals or a hole), red edges are open boundaries, orange are non-manifold.",
            "Measure, do not eyeball: {\"op\":\"render\",\"dimensions\":true} draws sizes on the views; `measure` gives gaps between objects.",
            "Look inside with a section, and at shape only with mode \"silhouette\", \"depth\" or \"normals\" when shading hides a problem.",
            "`check` evaluates the spec in full, including the slow checks (wall thickness, reference match).",
        ],
        _ => return None,
    };
    Some(json!({"topic": topic, "steps": steps, "other_topics": TOPICS.iter().filter(|t| t.0 != topic).map(|t| t.0).collect::<Vec<_>>()}))
}
