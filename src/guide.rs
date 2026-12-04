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
        Value::Array(a) => {
            let mut items: Vec<Value> = a.iter().map(|x| substitute(x, vars)).collect::<Result<_, _>>()?;
            // In a list of numbers a quoted number ("-5.25" beside "=i*2") is a number, not a name.
            if items.iter().any(|x| x.is_number()) {
                for x in &mut items {
                    if let Some(n) = x.as_str().and_then(|t| t.trim().parse::<f64>().ok()) {
                        *x = json!(n);
                    }
                }
            }
            Value::Array(items)
        }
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
    let contact_found = crate::contact::review_findings(s);
    let mut add = |sev: &str, object: &str, message: String, fix: &str| findings.push(json!({"severity": sev, "object": object, "message": message, "suggested_fix": fix}));
    let objs = &s.scene.objects;
    let boxes: Vec<Option<(V3, V3)>> = objs.iter().map(|(_, o)| o.mesh.bbox()).collect();
    let mut scene: Option<(V3, V3)> = None;
    for b in boxes.iter().flatten() {
        scene = Some(scene.map_or(*b, |(l, h)| (l.min(b.0), h.max(b.1))));
    }
    let scene_diag = scene.map_or(0.0, |(l, h)| (h - l).length());
    let mut density: Vec<(usize, f64)> = Vec::new();
    let mut sheets: Vec<String> = Vec::new();
    for (i, (name, o)) in objs.iter().enumerate() {
        let _ = &o.mesh;
        let Ok(rep) = s.report(name, false) else { continue };
        for iss in rep.issues.iter().filter(|x| x.severity != "info") {
            // A two-sided material says the object is an open sheet on purpose (leaves, cards, moss, coloured faces).
            // Those are counted and named in one line at the end, not one finding each.
            if iss.code == "open_boundary" && o.mat.double_sided {
                sheets.push(name.clone());
                continue;
            }
            add(iss.severity, name, format!("{} ({}): {}", iss.code, iss.count, iss.message), iss.fix);
        }
        if rep.components > 1 {
            add("info", name, format!("made of {} separate shells that are not fused", rep.components), "fine for a game asset; boolean union the parts only if it must be one solid (3D printing)");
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
            }
            if !touching && !contact_found.iter().any(|c| &c.1 == name || c.2.contains(&format!("'{name}'"))) {
                add("warning", name, "floats apart from every other object".into(), "attach it with `align` (e.g. z \"outside_max\" on the object it sits on) or check positions with `measure`");
            }
        }
        if let Some((_, spec)) = s.scene.specs.iter().find(|(n, _)| n == name) {
            for c in spec_eval(s, name, spec, false).iter().filter(|c| c["pass"] == json!(false)) {
                add("error", name, format!("spec check {} fails: {}", c["check"].as_str().unwrap_or(""), c["detail"].as_str().unwrap_or("")), "see the detail");
            }
        }
    }
    // Between objects: parts hanging just off another part, and boxes that meet while the surfaces do not.
    for (sev, o, msg, fix) in contact_found {
        add(sev, &o, msg, &fix);
    }
    // Pictures and files made from an older state of the model.
    for line in crate::track::stale(s, true) {
        let fix = if line.contains("exported") { "run the export again" } else { "{\"op\":\"render\"} and look before calling the model done" };
        add("warning", "", line, fix);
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
    // Triangle economy: parts that carry far more triangles than their part of the picture.
    let (_, cost) = crate::budget::rows(s);
    for r in cost.iter().filter(|r| r.heavy).take(5) {
        add("warning", &r.name, format!("has {}% of the triangles ({}) but only {}% of the visible surface", (r.tri_share * 100.0).round(), r.tris, (r.area_share * 100.0).round()), "rebuild it lighter (fewer segments, bevel segments 1 or none, 6 to 8 sides on small round parts, fewer copies); keep the triangles only if the render clearly shows them");
    }
    if !sheets.is_empty() {
        let shown = sheets.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
        add("info", "", format!("{} two-sided open sheets (leaves, cards, faces split off by colour): {}{}", sheets.len(), shown, if sheets.len() > 6 { ", ..." } else { "" }), "intended; nothing to do for a game asset");
    }
    // Buried parts: an object that sits wholly inside another closed object can never be seen.
    if objs.len() <= 400 {
        let mut hulls: Vec<Option<crate::bvh::Bvh>> = objs.iter().map(|_| None).collect();
        let dir = V3::new(0.577, 0.371, 0.727);
        for (i, (an, ao)) in objs.iter().enumerate() {
            let Some((al, ah)) = boxes[i] else { continue };
            for (j, (bn, bo)) in objs.iter().enumerate() {
                let Some((bl, bh)) = boxes[j] else { continue };
                if i == j || bo.mat.opacity < 0.99 || !(al.cmpge(bl).all() && ah.cmple(bh).all()) || bo.mesh.num_triangles() > 20_000 {
                    continue;
                }
                let bv = hulls[j].get_or_insert_with(|| crate::bvh::Bvh::build(&bo.mesh));
                let n = ao.mesh.positions.len();
                let stepv = (n / 24).max(1);
                // Corners alone are not enough: a seat whose ends sit in the hull walls shows its whole middle. Test the face middles too.
                let nf = ao.mesh.num_faces();
                let mids: Vec<V3> = (0..nf).step_by((nf / 24).max(1)).map(|f| {
                    let vs = ao.mesh.face(f);
                    vs.iter().map(|&v| ao.mesh.positions[v as usize]).sum::<V3>() / vs.len().max(1) as f64
                }).collect();
                let inside = n > 0 && ao.mesh.positions.iter().step_by(stepv).chain(mids.iter()).all(|p| [dir, V3::Z, V3::new(0.2, -0.97, 0.14)].iter().all(|d| bv.ray_all(*p, *d).iter().filter(|h| h.0 > 1e-9).count() % 2 == 1));
                if inside {
                    add("warning", an, format!("'{an}' sits entirely inside '{bn}', so it cannot be seen from any side"), "move it out until it shows (toward the front is -y), make it larger than the part it sits on, or delete it");
                    break;
                }
            }
        }
    }
    // Built in the picture plane: the whole model shallow, or many thin parts all facing the same way.
    if let Some((lo, hi)) = scene {
        let d = hi - lo;
        let face = d.x.max(d.z);
        if objs.len() >= 4 && face > 0.0 && d.y < face * 0.22 {
            add("info", "", format!("the whole model is only {:.2} deep (y) against {:.2} wide and {:.2} tall", d.y, d.x, d.z), "right for a flat subject (a rifle, a sign, a door). Otherwise it was built in the picture plane: render \"views\":[\"side\",\"top\"] and give the parts depth, spread them front to back, or turn some toward the sides");
        }
        let mut thin = [0usize; 3];
        for b in boxes.iter().flatten() {
            let e = b.1 - b.0;
            let (mx, mn) = (e.max_element(), e.min_element());
            let mid = e.x + e.y + e.z - mx - mn;
            if mx > face * 0.08 && mn < mid * 0.2 {
                thin[if e.x == mn { 0 } else if e.y == mn { 1 } else { 2 }] += 1;
            }
        }
        let all: usize = thin.iter().sum();
        for (ax, n) in thin.iter().enumerate() {
            if *n >= 4 && *n * 10 >= all * 8 && ax != 2 {
                add("warning", "", format!("{n} flat parts all lie in the same plane (thin along {}), like cards facing the camera", ["x", "y"][ax]), "from the side they vanish. If they are leaves, petals, fronds, fins, branches or hair, turn each a different way round the vertical axis (`transform` rotate about z by different angles, or `radial_array`) and tilt them; check with \"views\":[\"top\"]. Ignore this for panels that belong on one wall");
            }
        }
    }
    // Flicker: two objects with faces in the same plane, one lying on the other.
    {
        struct Pl { obj: usize, n: V3, d: f64, c: V3, pts: Vec<V3> }
        let mut planes: Vec<Pl> = Vec::new();
        let min_area = scene_diag * scene_diag * 2e-4;
        for (i, (_, o)) in objs.iter().enumerate() {
            let m = &o.mesh;
            if m.num_faces() > 4000 {
                continue;
            }
            for f in 0..m.num_faces() {
                let pts: Vec<V3> = m.face(f).iter().map(|&v| m.positions[v as usize]).collect();
                let n = m.face_normal(f);
                let c = pts.iter().copied().sum::<V3>() / pts.len() as f64;
                let area: f64 = (1..pts.len().saturating_sub(1)).map(|k| (pts[k] - pts[0]).cross(pts[k + 1] - pts[0]).length() * 0.5).sum();
                if area > min_area && n.length() > 0.5 {
                    planes.push(Pl { obj: i, n, d: n.dot(c), c, pts });
                }
            }
        }
        let inside = |p: V3, q: &Pl| -> bool {
            let k = q.pts.len();
            (0..k).all(|e| (q.pts[(e + 1) % k] - q.pts[e]).cross(p - q.pts[e]).dot(q.n) > 0.0)
        };
        // Parts made together by one generator (wall, wall_trim, wall_glass) are laid out to touch.
        let sibling = |x: &str, y: &str| -> bool { y.strip_prefix(x).map_or(false, |r| r.starts_with('_')) || x.strip_prefix(y).map_or(false, |r| r.starts_with('_')) || x.rsplit_once('_').zip(y.rsplit_once('_')).map_or(false, |(p, q)| p.0 == q.0) };
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        if planes.len() <= 6000 {
            for (ai, a) in planes.iter().enumerate() {
                for b in &planes[ai + 1..] {
                    if a.obj != b.obj && !sibling(&objs[a.obj].0, &objs[b.obj].0) && a.n.dot(b.n) > 0.9995 && (a.d - b.n.dot(a.c)).abs() < scene_diag * 2e-4 && (b.d - a.d).abs() < scene_diag * 2e-4 && (inside(a.c, b) || inside(b.c, a)) {
                        let k = (a.obj.min(b.obj), a.obj.max(b.obj));
                        if !pairs.contains(&k) {
                            pairs.push(k);
                        }
                    }
                }
            }
        }
        for (x, y) in pairs.iter().take(6) {
            add("warning", &objs[*x].0, format!("has a face in exactly the same plane as a face of '{}', one on top of the other", objs[*y].0), "the two flicker (z-fighting) in a game and in renders. Make one part slightly larger or smaller, or move it a little, so one face clearly sits in front of the other");
        }
    }
    let with_uv = objs.iter().filter(|(_, o)| o.mesh.has_uvs()).count();
    if with_uv > 0 && with_uv < objs.len() {
        let missing: Vec<&str> = objs.iter().filter(|(_, o)| !o.mesh.has_uvs()).map(|(n, _)| n.as_str()).collect();
        add("info", "", format!("some objects have UVs and others do not: {}", missing.join(", ")), "`unwrap` the rest if the model will be textured");
    }
    if let Some((lo, hi)) = scene {
        if lo.z.abs() > (hi - lo).length() * 1e-3 {
            add("info", "", format!("the scene's lowest point is at z = {:.4}, not on the ground plane", lo.z), &format!("if it should stand on the ground: {{\"op\":\"transform\",\"objects\":[\"*\"],\"translate\":[0,0,{:.4}]}} moves the whole model", -lo.z));
        }
    }
    let errors = findings.iter().filter(|f| f["severity"] == "error").count();
    let warnings = findings.iter().filter(|f| f["severity"] == "warning").count();
    let detail = crate::handlers3::detail_note(s);
    let mut v = json!({
        "verdict": if objs.is_empty() { "empty" } else if errors > 0 { "broken" } else if warnings > 0 { "needs_attention" } else if detail.is_some() { "clean_but_plain" } else { "ready" },
        "errors": errors, "warnings": warnings,
        "findings": findings,
        "next": if errors + warnings > 0 { "fix errors first, then warnings; re-run `review`" } else if detail.is_some() { "the mesh is clean. Most parts are plain primitives: right for a subject that IS boxes and cylinders (a modern building, a crate, a toy brick figure), a blockout for anything else. Compare a render with the picture: if forms in the picture curve, taper or bulge where yours are straight, follow `detail.do_next`" } else { "render once more to confirm the look, then export" },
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
    ("nature", "SUBJECT RECIPE: rocks, terrain and mixed natural scenes; points to plant for anything that grows."),
    ("plant", "SUBJECT RECIPE: trees, bushes, flowers, grass, vines, cacti, mushrooms. Step by step with the tool for each part."),
    ("building", "SUBJECT RECIPE: houses, towers, huts, shops, ruins, bridges. Step by step with the tool for each part."),
    ("organic", "WHEN PRIMITIVES ARE NOT ENOUGH: which method makes which kind of soft, grown or irregular shape, and how to refine it."),
    ("tools", "WHICH TOOL WHEN: one line per shaping tool saying what it is good for and when it is the wrong choice."),
    ("vehicle", "SUBJECT RECIPE: cars, ships, aircraft, machines."),
    ("environment", "SUBJECT RECIPE: buildings, rooms, architecture, set pieces."),
    ("prop", "SUBJECT RECIPE: everything else: furniture, weapons, tools, containers, items."),
    ("detail", "Turning a blockout of plain shapes into a finished asset: the detail ladder."),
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
            "Put a whole model in one JSON file, start it with `reset`, end it with `render`, and run it with `kiln run file.json --project p.kiln`. To change something, edit the file and run it again.",
            "Read proportions off the picture before building: overall width, depth and height, then each main part's size and position. Proportions and silhouette decide likeness more than detail does. Depth is what a picture hides: crowns, rocks and bodies are about as deep as they are wide.",
            "Match the picture's style: low-poly stays faceted, a toy stays crisp, a cartoon stays chunky. Use soft tools only for soft subjects.",
            "Pick tools by what each part is (`kiln guide tools`), and let generators (`tree`, `rock`, `plant`, `facade`, `roof`) make what they cover. `kiln ops NAME` explains each tool; read it for the tools you use.",
            "Plan one or two correction passes: render, name the biggest differences in shape, fix them, render again. Check the side and top views, not only the front.",
            "Triangles are a cost in games and there is no budget. Every batch reports the total: spend triangles where the render shows them.",
            "Finish with `review`, then `export` (the result says whether the model stands on the ground).",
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
            "Body: `humanoid` gives a starting body fitted from real models (realistic, stylised, chibi, blocky): pick the base closest in build and head size, then match the reference with its knobs and limb edits. Or one `skin` from your own limbs (`blockout` reads them from a straight front picture). Never a stack of capsules.",
            "Clothing: shells over the body (`loft` sections a little wider than the body). Hair: a base mass plus `strands`. Face: `sculpt` on the head.",
            "Gear: horns, straps and tails as `sweep`; shoulder plates as `patch`.",
        ],
        "creature" => &[
            "Body: one `skin`, with the spine, neck, head, tail and legs as limbs. Set `depth` per limb, then pose the limbs in 3D (a front picture puts everything at y = 0).",
            "Horns, claws and spikes are short tapered limbs or `sweep`s; armour and saddles are separate shells.",
        ],
        "nature" => &[
            "Plants: `kiln guide plant`. Rocks and crystal bases: `rock` with an `outline` read from the picture's silhouette. Terrain: a `plane` with segments plus `reshape` noise. Grass: `strands`.",
            "Nothing in nature is straight or symmetric: vary sizes, seeds and angles.",
        ],
        "plant" => &[
            "Trees and bushes: `tree`. Use one `crown` ellipsoid per foliage mass in the picture, \"foliage\":\"clumps\" for cartoon and stylised crowns, and set `trunk_height` to where the trunk forks. A bush is a tree with a low fork.",
            "Leafy crowns: `tree` with \"leaves\": 0 for the wood, then `foliage` on the same `crown` ellipsoids (or on your own crown objects) with a premade `leaf` (oval, maple, oak, round, pointed, sprig...): many small leaves lit by the crown's smooth shape, so it shades as one soft mass with a leafy edge. Also for hedges, bushes and blossom (`leaf`: petal). For a game, \"style\": \"cards\" paints leaf sprays into a texture and uses one cut-out card per spray: a quarter to two thirds of the triangles, then `export` with \"engine\": true so the engine draws it with the `foliage` shader (wind, light through leaves).",
            "Conifers: `tree` with \"foliage\":\"tiers\". Small plants with a few big leaves, and potted plants: `plant`, with every leaf placed where the picture has it.",
            "Palms, flowers, cacti, bamboo and grass: build them yourself. Use `tube` for trunks and stems (`radii`, `ribs`), `tube` with `flat` or `sweep` with the lens profile for leaves and fronds, `radial_array` for petals, and `strands` for grass.",
            "Flowers on a bush: place them on the crown's outer surface (they hide if scattered inside the clumps). Add ground contact: a mound or patch of grass.",
        ],
        "building" => &[
            "Shell: one `facade` per wall (windows and doors cut in) and one `roof`. Round towers are `lathe` or `loft`. Odd wall shapes are a `prism` of the outline.",
            "Then add what makes this building itself: trim, beams, chimney, steps, sails, a balcony. Keep the edges crisp: do not `fuse` buildings.",
        ],
        "tools" => &[
            "Generators first: `tree` (trees and bushes), `foliage` (premade leaves over a crown shape, soft shading), `plant` (a few big leaves, potted plants), `rock`, `facade` and `roof` (buildings), `strands` (hair, grass, fur).",
            "Round about an axis: `lathe`. Flat outline with thickness: `prism`. Along a path: `tube` (`radii`; `flat` for ribbons and leaves) or `sweep` (a section along a curve). Cross-section changing along an axis: `loft`; a body from side and top outlines: `profile_loft`. Curved sheet: `patch`. Body with limbs or branches: `skin`.",
            "Edit: `bevel`, `boolean`, `inset`/`extrude`, `taper`/`bend`/`twist`, `reshape` (vertices by rule), `sculpt` (local). Repeat: `array`, `radial_array`, `repeat`, `scatter`. Bulky volumes: `voxels`, then `rebuild`.",
            "Each tool's own description (`kiln ops NAME`) says how to use it and when it is wrong.",
        ],
        "vehicle" => &[
            "Body: `profile_loft` from the side and top outlines, or a `loft`, or rounded boxes for toys. Wheels: one `lathe` tyre and hub, then `duplicate`. Fenders are arches over the wheels.",
            "Glass on every side of the cabin. Keep trim and small parts cheap.",
            "Boats: a `loft` hull, pointed at the bow, rising at both ends, hollowed. Planes: a `lathe` or `loft` fuselage, wings as a flat `prism` of the outline.",
        ],
        "environment" => &[
            "Buildings: `kiln guide building`. Street furniture and interiors: crisp solids, repetition (`array`, `radial_array`, `repeat`) and boolean cuts.",
        ],
        "prop" => &[
            "Round parts: `lathe`. Flat outlines: `prism`. Rods and frames: `tube`. Boxy parts with openings: box plus `boolean`. Build each functional piece as its own part with real thickness.",
            "Repeated detail (rivets, planks, bands): `array`, `radial_array` or `repeat` of one cheap piece. Bevel only the big edges.",
        ],
        "detail" => &[
            "Work in passes: silhouette first, then the form of each part, then surface. Replace primitives with real forms (a box becomes a `prism` of its outline, a cylinder a `tube` with `radii`) rather than decorating them.",
            "Bevel the big hard edges. Connect what is connected (`skin`, `fuse`). Put repeated small detail on one cheap piece and copy it.",
        ],
        "organic" => &[
            "Limbs or branches: `skin`. Cross-section changing along an axis: `loft`. Round: `lathe`, then break the symmetry. Long and curved: `sweep`. Thin sheet: `patch`. Bulky lump: `voxels`, then `rebuild`, or overlapping `icosphere`s with `fuse`. Many thin things: `strands`.",
            "Refine in this order: proportions, broad form (`reshape`), local form (`sculpt`), surface (`displace`). Subdivide first if a detail does not show.",
        ],
        "from_reference" => &[
            "A straight front view of a character or creature: begin with {\"op\":\"blockout\",\"image\":\"ref.png\",\"height\":1.7}; add \"side\": <picture from the right> when you have one, so the depth is real instead of guessed. Any other subject, and any picture drawn at an angle: do not use blockout; write a proportion sheet from the picture and build the parts directly. Either way, find the picture's camera angle once the main shapes exist: {\"op\":\"reference\",\"image\":\"ref.png\",\"view\":\"auto\"} tries 96 angles, names the closest and shows where the outline differs; render from that angle with \"beside\" from then on.",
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
            "Triangles are a cost and there is no budget: you judge. Spend them on the outline and the largest forms. Do not spend them on hidden faces, flat surfaces, tiny parts or roundness finer than about 12 sides.",
            "Costs: a box is 12 triangles (44 with a 1-segment bevel); a 12-segment sphere is 120; a tube is about 2 x segments x points; a default torus is 560.",
            "`shade` smooth: an angle of 30 to 45 for most parts, and 180 for low-poly blobs. Overlapping parts are fine. Export GLB with \"merge\": true.",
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
