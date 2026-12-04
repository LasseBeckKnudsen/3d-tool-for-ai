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
    let (total_tris, cost) = crate::budget::rows(s);
    for r in cost.iter().filter(|r| r.heavy).take(5) {
        add("warning", &r.name, format!("has {}% of the triangles ({}) but only {}% of the visible surface", (r.tri_share * 100.0).round(), r.tris, (r.area_share * 100.0).round()), "rebuild it lighter (fewer segments, bevel segments 1 or none, 6 to 8 sides on small round parts, fewer copies) or run {\"op\":\"budget\",\"fit\":true}; keep the triangles only if the render clearly shows them");
    }
    match s.scene.budget {
        Some(b) if total_tris as u64 > b => add("warning", "", format!("the model has {total_tris} triangles, over the budget of {b} you set"), "{\"op\":\"budget\"} lists where they go; rebuild the heavy parts lighter or use \"fit\": true. Raise the budget only if a render shows the extra triangles clearly improve the look, and give the reason"),
        None if total_tris > 3000 => add("info", "", format!("the model has {total_tris} triangles and no budget"), "decide what is fair for this asset and set it with {\"op\":\"budget\",\"triangles\":N,\"why\":...}: for a game, triangles that do not change the picture are a loss"),
        _ => {}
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
            "Cheapest way to work: put a whole build in one JSON file and run it with `kiln run file.json --project p.kiln`, ending the file with one `render` (add \"beside\": <reference image> to see target and model in one picture). Long batches print a short result. Edit the file and run again from a `reset` rather than patching the scene step by step.",
            "These models go into games, so triangles are a cost: more triangles are only right when the render clearly looks better for them. Before building, decide a budget that is fair for this asset and record it with your reason: {\"op\":\"budget\",\"triangles\":4000,\"why\":\"background house, seen small, many per scene\"}. Weigh what it is, how large it is on screen, how many copies a scene holds, how complex its outline is and what the brief says; {\"op\":\"budget\"} lists typical ranges as a reference. Every batch then reports the total against your number, which you may revise with a reason, and {\"op\":\"budget\"} shows each part's share of the triangles next to its share of the visible surface. The two should be close: spend on the outline and the largest forms. Small and repeated parts (tiles, stones, planks, bolts, treads, straps, brows) get 6 to 8 sides, no bevel or one segment, or become colour on the part under them.",
            "No outside script is needed for repeated parts: `repeat` loops operations with a counter and arithmetic, `radial_array` and `array` copy in rings and rows, `scatter` spreads copies over a surface, and `tube` with `radii` makes any tapered limb or branch between points.",
            "Every call is a turn, and turns cost more than operations. Put the checks in the same batch as the changes: build, then `render`, `contacts` and `review` at the end of ONE batch, not as separate calls afterwards. Look things up several at a time ({\"op\":\"ops\",\"name\":[\"loft\",\"tube\"]}, {\"op\":\"guide\",\"topic\":[\"vehicle\",\"game_asset\"]}; on a shell `kiln ops loft tube`, `kiln guide vehicle game_asset`). Do not ask for the scene or inspect after a change: the result already has size, triangles, issues and the `changes` list. Render once per pass, not after every part.",
            "Batch size: while exploring an unfamiliar tool, 3 to 8 operations, then read the results. Once the plan is clear, whole passes (10 to 40 operations) in one batch. Every change returns size, watertight and issues for the object: read them instead of assuming.",
            "Pick the recipe for what you are making and follow it: {\"op\":\"guide\",\"topic\":\"humanoid\"} (people and characters), \"creature\", \"plant\" (trees, bushes, flowers, grass), \"building\" (houses, towers, shops), \"nature\" (rocks, terrain), \"vehicle\", \"environment\" (street furniture, interiors) or \"prop\" (everything else). When plain primitives cannot make a shape: \"organic\". Which tool for which job: \"tools\". Each says which tools fit that kind of subject and which do not.",
            "A straight front view of a plain character or creature (no horns, wings, big weapons or wide armour, not turned three-quarter) can start with `blockout`: {\"op\":\"blockout\",\"image\":\"ref.jpg\",\"height\":1.7}. It builds a guide with the picture's outline, lists the parts with colours and sizes in model units, and renders the guide beside the reference. For every other subject, and for pictures at a three-quarter angle, skip it: it reads shadows as parts and angled views as flat. Instead write down the main parts with width, depth and height as shares of the whole, read from the picture, and build them directly; use {\"op\":\"render\",\"beside\":\"ref.jpg\"} after each pass to compare.",
            "Plan two correction passes; that is where likeness comes from. A first complete build is usually a 6 out of 10. When every part exists, render beside the picture from the picture's angle (`render` with `beside`), write down the five largest differences in SHAPE, largest first (overall proportions, then the outline of each main part, then missing parts; not colour, not surface detail), fix the top three and render again. Do that twice before export. Typical finds: a part too long, tall or thin; a curve built straight (a boat's sheer, a magazine, a roof edge); a rounded form left boxy or a boxy form left round; a signature part too small (an engine, a helmet, a beard).",
            "Read positions off the picture, do not guess them: {\"op\":\"zoom\",\"image\":\"ref.jpg\",\"height\":1.8} writes the picture with a ruler grid in model units over it (x across from the middle, z up from the lowest point); look at it, then zoom in on single parts with `box`. The numbers go straight into `prism` outlines, `tube` paths, `lathe` profiles and `at`.",
            "Proportions decide likeness more than detail does. Before building, write a proportion sheet from the picture: overall width : depth : height, then each main part with its width and height as a share of the whole and where it sits (a dwarf's head with helmet is a third of his height and as wide as his chest; a hot rod's wheels are half the body height; an office block is as wide as it is tall). Exaggerated subjects stay exaggerated. After the first pass, render front, side and top and check every line of the sheet against the model with `measure` or the sizes in the results; fix proportions before adding any detail.",
            "Every model is seen from all sides. Depth is the dimension a picture hides: a tree crown, a rock, a body are about as deep as they are wide, a car is about 40% as wide as it is long. Check the side and top views for parts that came out flat, paper-thin, or floating free of what they belong to, and give thin things (leaves, plates, beards, cloth) real thickness or a bend.",
            "Match the picture's style before choosing tools. Faceted low-poly: few sides, flat shading, raw `mesh`, `hull`, `rock`, cones with 5 to 7 sides; no smoothing. Toy or hard surface: crisp `prism`, `lathe`, `box` with a 1-segment bevel, booleans. Cartoon: chunky, exaggerated, few large forms. Soft and organic (`skin`, `fuse`, `strands`, `sculpt`) only where the subject is soft. A small subject with a handful of parts (a potted plant with 8 leaves) is built part by part, not scattered.",
            "Boxes, spheres and cylinders are for blocking out only. Give every part the eye lands on real form before export: an outline (`prism`, `lathe`, `tube` with `radii`, `trace`), `bevel`, `taper`/`bend`/`twist`, `subdivide` + `sculpt`, `displace`, `inset` + `extrude`. Two more families are there when they fit better, never required: splines (`sweep` a section along a curve for horns, tails, straps and trim; `patch` for curved plates and shells; `profile_loft` for a body from side and top outlines; `\"curve\": true` on `prism` and `lathe` outlines) and voxel-first (block a bulky form out in `voxels` cubes, then `rebuild` it into clean geometry). {\"op\":\"guide\",\"topic\":\"tools\"} says when each one is the better pick. The steps are in {\"op\":\"guide\",\"topic\":\"detail\"}; `review` and `export` tell you when a model is still mostly plain shapes.",
            "Place parts with `align` rather than computing coordinates: {\"op\":\"align\",\"object\":\"lid\",\"to\":\"body\",\"x\":\"center\",\"y\":\"center\",\"z\":\"outside_max\"}. Use a small negative `gap` when the parts will be fused. Then {\"op\":\"contacts\"} lists any part that hangs just off another (a wheel off its axle, a hat above the head) with the exact move that closes the gap.",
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
            "1. Body: for a plain figure seen straight from the front, {\"op\":\"blockout\",\"image\":...,\"height\":1.7} builds it with `skin` from the picture's skeleton and returns the `limbs`. With horns, a wide helmet, armour, a big beard or a three-quarter pose, skip `blockout` (the outline misleads it): read the joints off a `zoom` grid and write the `skin` limbs by hand. Look at the right view, then edit the limbs and rebuild with `skin`: head depth 1 and a little forward, chest depth 0.6 to 0.75, hips slightly deeper than the waist, feet as points running forward to negative y, a nose as a short limb. The body under loose clothes is narrower than the picture's outline.",
            "2. Hands and feet: extra `skin` limbs. A palm (depth 0.45) with four tapered fingers and a thumb; a foot or boot as a limb from heel to toe with a larger radius at the ball. Keep them in the same `skin` call as the body so they join smoothly.",
            "3. Clothing: shells fitted over the body, one per garment, in the colour the part list gives. A tunic, skirt, coat or boot is a `loft`: sections up the body, each a little wider and deeper than the body there, flaring at the hem, with `square` about 0.3 at the shoulders; a ragged hem is `reshape` on the lowest vertices (\"where\":\"w < 0.1\",\"z\":\"z + 0.03*sin(atan2(y,x)*9)\"); sleeves and trouser legs are `tube`s along the limb paths with slightly larger radii. Ragged or shaped edges: `trace` inflate of that region, or `trim` and `sculpt`. Belts, straps and cuffs are thin `tube` rings or `torus` shapes scaled to fit, slightly proud of the cloth.",
            "4. Hair: a base mass plus locks. The base is the hair's outline from the picture (`trace` inflate of the hair region with puff about 1.6, shifted back so the face shows) or a slightly larger copy of the skull with the face opening cut by {\"op\":\"reshape\",...,\"where\":\"y < 0 and z < BROW\",\"delete\":true}, in the darker hair colour. Then {\"op\":\"strands\",\"on\":\"hair_base\",\"where\":\"w > 0.3\",\"count\":60 to 120,\"droop\":0.8} lays tapering locks over it, and a few hand-placed `tube`s with `flat` 0.4 make the tufts that define the silhouette (fringe, sideburns, flyaways). Look from the side and back.",
            "5. Face: `sculpt` on the head (it needs density: the skin has it). Eye sockets pushed in (negative strength, mirror x), brow ridge, cheeks, nose bridge, mouth line as a short path with negative strength, chin. Eyes are small spheres set into the sockets; ears small flattened limbs or spheres.",
            "6. Folds and wear: a few `sculpt` paths with negative strength where cloth gathers (elbows, waist above the belt, knees), then `shade` smooth. `fuse` parts of one garment that should be continuous; keep garments separate from each other and from the body.",
            "7. Check against the reference from the front with {\"op\":\"render\",\"beside\":...} and `reference`, and always look at the side and back views before export.",
            "Optional, when they fit: splines for gear. Horns, tails, straps and capes are `sweep`s along a path (a horn is the \"circle\" preset with `scale` falling to 0.05 and a curved path; a strap is \"rounded\" with `up` facing out from the body); pauldrons and shoulder plates are a `patch` with `thickness` about 0.02, curved over the shoulder. Keep `segments` at 8 to 10 and set `samples` on thin and closed sweeps (a belt ring at the defaults costs 300+ triangles).",
            "Optional, instead of `skin`: a voxel blockout. Build the figure in `voxels` shapes, one `voxels` object per body part and colour (torso, head, arms, legs, boots), then `rebuild` each with its own `axis` (torso and head along z, a sloping arm along its direction, e.g. [0.6,0,-0.8]); `pieces` does the same from one blockout when the part boxes do not overlap. Never rebuild the whole body in one piece: arms melt into the torso. Leave out `as` so the rebuild replaces the blockout; a blockout kept beside it counts toward the triangle budget. Voxels alone read blocky; use them for the body mass and add splines for horns, straps and plates.",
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
            "Anything that grows (trees, bushes, flowers, grass, vines, cacti, mushrooms): follow {\"op\":\"guide\",\"topic\":\"plant\"}.",
            "Rocks, boulders, rubble, crystals: to match a picture, read 6 to 12 corner points of the stone's silhouette and give them to {\"op\":\"rock\",\"outline\":[[-0.7,0.1],[-0.3,0],[0.5,0.05],[0.8,0.35],[0.7,0.8],[0.25,1.05],[-0.35,1],[-0.7,0.6]],\"depth\":0.9,\"seed\":2,\"moss\":0.4}: the stone gets that outline with a dozen angled planes and chipped corners across its front and back, at 150 to 200 triangles, as ONE closed solid; render three or four seeds beside the picture and keep the best. `cuts` sets how broken up it is: 9 gives a few big planes (a smooth pebble), 14 (the default) a chiselled boulder, 20 to 30 many small ledges and chips for a knobbly, fractured stone (250 to 350 triangles is a fair budget for one). Set `depth` from how fat the stone is and look at the side view too. When the picture shows cracks or a fractured surface, add \"cracks\": 2 to 4: narrow kinked V grooves cut across the big faces, about 55 triangles each, so a cracked knobbly boulder is 300 to 400 triangles. `blocks` (lumps grown from one core) is only for a stone that is clearly several separate masses: render it beside the plain stone and keep it only if it is clearly closer. A boulder in a picture is one stone with creases, not a pile: do not build it from separate blocks with gaps, the gaps read as a broken model. Without a picture, {\"op\":\"rock\",\"size\":[1.4,1.1,0.9],\"seed\":3} gives a random chiselled stone. A stone that is clearly several blocks split by deep cracks: three to six `rock`s or `hull`s pushed well into each other, then `fuse` with a small `blend` and `optimize` planar; merely touching blocks leave slivers. The stone comes with its colour variation built in at no triangle cost (a small tone map texture: each plane its own grey, darker toward the ground, dark crack insides, moss creeping over the upward corners when `moss` is set), so do not spend triangles or separate objects on surface colour. Outcrops and cliffs are several rocks overlapped. Keep rocks flat shaded. Do not displace or sculpt a subdivided sphere: it gives a smooth potato at thousands of triangles. Layered rock: `reshape` with \"z\":\"floor(z*12)/12 + 0.3*(z - floor(z*12)/12)\" steps the sides into strata.",
            "Terrain: a `plane` with many `segments`, then `reshape` with \"z\":\"0.4*noise(x*0.8,y*0.8,0) + 0.05*noise(x*5,y*5,1)\" for hills (or `displace`), `sculpt` for paths and river beds. Grass and reeds: `strands` on the ground with \"where\":\"nz > 0.7\", flat 0.15, droop 0.25.",
            "Water, snow, sand: a flat or gently `reshape`d plane with its own `material` (opacity for water), set slightly into the terrain.",
            "Nothing in nature is symmetric or straight: vary radii, add `bend` and `twist`, use different seeds.",
        ],
        "plant" => &[
            "Method: wood is one connected skin, foliage is many small flat pieces over dark masses, and everything is a little irregular. Never a cylinder with balls on top.",
            "1. Read the picture yourself: trunk height against crown height, crown width against total height, where the trunk forks, how many crown masses and where. Decide the style, because it picks the method: REALISTIC (steps 2 to 5), CARTOON CLUMPS, LOW-POLY, or a SMALL PLANT with a handful of leaves (all in step 6). A crown is about as deep as it is wide: check the side view.",
            "2. Fast path for trees and bushes: {\"op\":\"tree\",\"name\":\"oak\",\"height\":H,\"crown\":[{\"center\":[x,y,z],\"size\":[rx,ry,rz]},...]} grows the trunk, branches, roots and leaves in one call. FIRST decide the art style: concept art, cartoon and most game references want \"style\":\"stylised\" (a fat crooked trunk and strong roots fused into one smooth skin, few thick branches, a small number of big leaves); only photo-like references want the default realistic style. Put one crown ellipsoid on each foliage mass you see in the reference (the blockout lists them; \"crown_from\" takes objects directly). Tune `trunk_height` (where branching starts), `gnarl`, `lift` (negative weeps), `twigs` (density), `leaf_size` and `leaves` (stylised trees: 150 to 300 big leaves; realistic: 600 or more small ones), then go to step 3 for bark and step 4 for the dark masses inside the leaves. A bush is a tree with trunk_height near 0 and a low wide crown. Build by hand (below) only for shapes the generator cannot make: palms, cacti, bonsai with a designed trunk.",
            "2b. By hand: trunk, roots and main branches as ONE `skin`. The trunk is a limb whose radii flare at the base and narrow upward, with points that wander a little off the straight line; each main branch is a limb that starts inside the trunk and tapers to about a fifth of its start radius; roots are short limbs running out along the ground. Three to six main branches, each splitting once, is enough. Keep the total under control with `decimate` after.",
            "3. Bark: {\"op\":\"reshape\",\"object\":\"trunk\",\"push\":\"0.02*noise(x*14,y*14,z*1.5)\"} gives vertical furrows (the noise is stretched along z); add a few long `sculpt` grooves with negative strength and one or two knots (inflate). `shade` smooth.",
            "4. Crown masses: three to seven `icosphere`s of different sizes placed at the ends of the branches, overlapping, in the DARKEST leaf colour (for a realistic tree, each `displace`d a little). They are the shadow inside the foliage, not the foliage. For a cartoon crown do not displace or decimate the clumps (it crumples them): the scalloped edge comes from four to six smaller `icosphere`s set round the rim of each big clump, sticking out by a third. `fuse` them only when the reference shows one smooth cloud-like crown.",
            "5. Leaves: one leaf made well, then many. Broad leaves: a flattened `tube` (flat 0.12, radii swelling in the middle to a point, a slight curve in the path) or a leaf card from `draw_texture` on a double-sided `plane`. Then {\"op\":\"scatter\",\"object\":\"leaf\",\"on\":\"crown_*\"...} a few hundred with `tilt` and `droop`, in two or three tones (scatter twice with different colours and seeds). Needles, palm fronds, willow, grass tufts and ferns: `strands` on the crown mass or branch with flat 0.15 and the right `droop` (0.2 upright, 1.2 weeping).",
            "6. By style and kind. CARTOON TREE with a clumpy crown: fastest start is one call, {\"op\":\"tree\",\"foliage\":\"clumps\",\"crown\":[{\"center\":[0,0,2.9],\"size\":[1.6,1.3,0.9]},{\"center\":[-1.5,0,2.4],\"size\":[0.9,0.8,0.6]},{\"center\":[1.6,0,2.5],\"size\":[0.9,0.8,0.6]}],\"clumps\":11} with one crown ellipsoid per foliage mass in the picture (5 to 8 for a broad tree; `size` is the half width, depth and height of the mass): a straight fat trunk forking into thick branches, roots, and a two-tone crown in which every ellipsoid is one filled mass (80 triangles) with small clumps riding on it (`clumps` is their total, 42 triangles each, 2 to 3 per mass scallops the outline), so 6 masses and 16 clumps is about 1500 triangles with the wood. Then compare with the picture: move or resize single ellipsoids, raise `clumps` for a more scalloped edge, set `trunk_radius` and `trunk_height`. The trunk forks at `trunk_height` into one limb per crown mass that sits to a side, so when the picture shows a Y fork and limbs under the leaves, set `trunk_height` to where the trunk splits in the picture (often a third of the tree) and keep the crown masses above it; left alone the fork starts at the crown's underside and stays hidden. By hand: a short fat trunk that forks visibly (`skin` or two or three `tube`s with `radii`, flared at the base), then 8 to 14 crown clumps as `icosphere` subdivisions 1 (80 triangles each) of clearly different sizes (the largest three times the smallest), each squashed and turned differently, overlapping in a wide dome that is wider than it is tall and leaves the fork and the main branches visible under it, that is as deep as it is wide, lighter greens on top and darker below; scalloped outline comes from the clumps poking out, so let them stick out by a third. No leaf cards. About 1500 triangles. LOW-POLY CONIFER (pine, fir, spruce): one call, {\"op\":\"tree\",\"foliage\":\"tiers\",\"height\":4,\"tiers\":4,\"points\":7,\"width\":1.2}: stacked star-shaped cones with drooping rim points, each turned differently, on a 5-sided trunk, about 130 triangles, flat shaded. Count the tiers in the picture, measure the lowest tier's width against the height, then tune `droop` and `notch` for the rim and try two or three seeds. Read each tier's half width off the picture into `tier_widths` (bottom to top) when the default taper is off, and give `bulge` 0.5 to 1 when the tiers are fat rounded skirts, not straight spikes. `trunk_height` is where the lowest tier starts: read it off the picture too, it moves the whole outline. Realistic conifer: tapering trunk and layers of `strands` (droop 0.6, flat 0.3) on stacked cones. SMALL PLANT with a few big leaves: one call, with every leaf where the picture has it: {\"op\":\"plant\",\"leaf_shape\":\"round\",\"leaf_length\":0.42,\"leaf_width\":0.38,\"leaf_at\":[[-0.45,-0.1,0.95],[-0.1,-0.25,1.15],[0.25,0.1,1.2],[0.5,-0.1,0.9],[-0.3,-0.3,0.7],[0.2,-0.35,0.75],[0,0.3,1.0],[-0.5,0.2,0.75]],\"pot_height\":0.38,\"pot_radius\":0.27} gives thick blades lying as the picture draws them, each pointing away from the middle of the plant with its face to the front, a midrib and side veins on every leaf, one smooth stem from the soil into each blade, pot and soil: about 155 triangles a leaf (thick blade with a rim 95, veins 18, stem 40) plus 110 for the pot, so 8 leaves is near 1350. `leaf_shape` \"round_tip\" is the usual houseplant leaf: a disc ending in a small point. Cheaper: \"leaf_thickness\": 0 halves the blade, \"veins\": false, \"stem_segments\": 3. \"pot_rim\": \"rolled\" gives a clay pot's thick lip. `leaf_at` is the middle of each blade (x and z from the picture, y spread front to back; add one or two leaves at the back with y 0.2 to 0.3 for depth); `face_toward` changes where the faces look; without it `leaves` lays them out in a spiral. Set shape, length, width and `leaf_pitch` from the picture and compare; spend the triangles left on `leaf_segments`, `pot_segments` and a rolled pot rim, and build by hand only what the call cannot do (raised veins are thin `tube`s laid on a blade). By hand: build each leaf, do not scatter. Copy the leaf's real outline (a pointed oval is not a disc) and keep it thin and flat unless the picture shows it puffy; build one leaf upright along +z at the origin, `duplicate` it and lay each copy out with {\"op\":\"transform\",\"aim\":[dx,dy,dz]} toward where its tip should go, then move its base to the stem end; stems are as long as the picture shows and arch OUTWARD so the leaves splay wider than the pot, in all directions round the pot, not only toward the camera. A leaf is a `prism` of its outline (round leaves are round: 10 to 12 points) 0.01 to 0.02 thick, or a flat `tube` (flat 0.15) with radii [small, wide, wide, small]; cup it with `bend`, give it a raised midrib only if the picture shows one; one curved `tube` stem per leaf (path of 3 or 4 points, `smooth` 1) from the soil to the leaf base, stems fanning out from one spot. Pot: `lathe` with a rim. CACTUS: trunk and arms as `tube`s with domed tips (let the radii fall to 0 over the last two or three path points, close together), arms leaving sideways then curving up through 4 or 5 path points with `smooth` 2 so the elbow is round; ribs with \"ribs\": 8 to 12 on each `tube` (trunk and arms alike): the ridges follow the tube through its bends and fade out at the domed tip, at twice that many `segments` (give 4 times for rounder ribs); flowers as small cups of rounded petals: one petal as a `prism` with \"height\": 0 (a flat two-sided card of 5 or 6 outline points, round at the tip, 3 or 4 triangles instead of 12 to 20), tilted up 40 to 60 degrees, then `radial_array` of 5 to 8 round a small centre. Palm: a slightly bent `tube` trunk with ring ridges, a crown of 10 to 14 long strands (droop 1.0, flat 0.12). Bush: crown masses at ground level with leaves. Grass: `strands` on the ground. Flower: thin stem, `radial_array` of petals.",
            "7. Ground contact: roots or a flared base, a small mound or patch of ground, grass `strands` round the foot. A plant that ends in a flat cut at z = 0 looks like a model kit.",
            "8. Check: compare with the reference at the same angle (`render` with \"beside\"), then from the side and above: the crown must not be flat like a card, and foliage should cover the crown masses without a regular pattern. Set the budget from the style: a low-poly tree is a few hundred triangles, a cartoon tree one to two thousand, a realistic tree with leaf cards three to six thousand.",
        ],
        "building" => &[
            "Method: crisp solids, real wall thickness, openings that are cut rather than painted, structure that is expressed, and repeated pieces that are each slightly different. Never one box with a wedge on top and flat rectangles for windows.",
            "1. Read the picture yourself and write the numbers down before building: footprint width and depth, wall height, roof pitch and overhang, each wing or annex with its own size and where it attaches, and how wide the main block is against how tall (an office block that is drawn as a cube must not come out as a tower). Buildings are boxes by nature: a rectilinear modern building made of boxes with a few insets is finished form, not a blockout. Plank or clapboard walls: `facade` with \"siding\": 12 lays real lap boards between the openings for about 2 triangles a board. Brick courses and roof seams are colour or a handful of thin strips, never one box per piece. A window in a gable is a facade `openings` entry with z at or above the wall height. Every face the picture shows gets its windows: glazing that turns a corner in the picture is glass on BOTH faces, and the faces the picture hides repeat the visible ones rather than staying blank. A glass block inside a thick frame is two parts: the glass box, and a frame that stands proud of it by a real thickness. Canopies, ledges and awnings project as far as the picture shows, not as thin lines.",
            "2. Fast path for the shell: one {\"op\":\"facade\"} per wall and one {\"op\":\"roof\"}. facade splits a wall into floors and bays and gives every bay a window cut through the wall with frame, sill, lintel, glazing bars and recessed glass, plus a door where you say; `gable` adds the triangular top, `arch` and `door_arch` give arched heads (1 is a half circle), `skip` leaves positions blank, `shutters` and `lit` do what they say. Front wall at \"at\":[0,-D/2,0]; back wall \"rotate\":[0,0,180],\"at\":[0,D/2,0]; side walls \"rotate\":[0,0,270],\"at\":[-W/2,0,0] and \"rotate\":[0,0,90],\"at\":[W/2,0,0] with \"between\": the wall thickness. Then {\"op\":\"roof\",\"width\":W,\"depth\":D,\"type\":...,\"pitch\":P,\"overhang\":..,\"tiles\":8,\"at\":[0,0,wall_height]} lays separate shingles in three tones; for a stylised, old or fairy-tale building add \"sag\" (the ridge dips) and \"sweep\" (the eaves kick up so the slope curves) and use fewer, bigger tiles (6 to 8 courses). That is a complete, hollow, correctly proportioned house in five calls: spend the remaining effort on steps 5 to 9, which are what make it this particular building.",
            "2b. By hand, for wall shapes facade cannot make: each wall shape as a `prism` of its outline (a gable end is ONE five-point prism), or the whole shell as a prism of the footprint `solidify`d to wall thickness. Give walls thickness (0.15 to 0.3 for a house). Stone or timber bases, plinths and upper storeys that jut out are their own slightly larger solids.",
            "3. Openings: make a cutter the shape of the opening (a box, or a `prism` with an arched top) and cut right through the wall with boolean difference and \"keep_tools\": true so the same cutter can be moved to the next opening. Then fill each opening: a frame (a `tube` with flat 1 and few segments along the opening's outline, or four bevelled boxes), a sill that sticks out, mullions as thin boxes, glass set BACK from the wall face as a pane with `material` (emission for lit windows, opacity for glass), shutters or a plank door with its own frame, hinges and handle. The depth of the reveal is what makes a wall read as thick.",
            "4. Roof types and when: gable for cottages and most houses, hip for villas and bungalows, pyramid for towers and pavilions, shed for lean-tos and modern blocks, gambrel for barns, mansard for town houses. A porch or lean-to roof is its own {\"op\":\"roof\",\"type\":\"shed\",\"pitch\":12,\"thickness\":0.05,...}: thin and visibly sloped, low edge at -y (turn it with `rotate` [0,0,deg]), high edge against the house wall, overhanging its posts; a level box there reads as a thick flat slab. Glass that turns a corner (a curtain wall on two faces of a modern block) is glazed on BOTH faces with no solid column at the corner. Pitch 20 to 30 reads modern or Mediterranean, 40 to 50 a cottage, 55 to 65 alpine or fairy-tale. An L- or T-shaped building is two roofs that run into each other. By hand: slabs with thickness that overhang the walls at eaves and gables (two `prism`s or boxes rotated to the pitch), plus a ridge piece and bargeboards. A sagging or curved old roof: give the slabs segments and use `bend`, or {\"op\":\"reshape\",...,\"z\":\"z - 0.06*sin(u*pi)\"}. Thatch: a thicker, rounded `loft` or bevelled slab with `displace` and a ragged lower edge from `reshape`.",
            "5. Roof covering and wall texture by repetition: ONE tile, shingle, plank, brick or stone made well (bevelled, a little irregular), then `array` along the row and again up the slope, or `repeat` with `$i` arithmetic to offset alternate rows, or `scatter` for uneven stone. Two or three colour tones. Tiles must overlap the row below and overhang the eave.",
            "6. Structure and trim: corner posts or quoins, exposed beams (bevelled boxes standing proud of the wall), lintels over every opening, a chimney with its own cap and pot, steps up to the door, gutters and downpipes as `tube`s, brackets under overhangs. These are what the eye reads as architecture.",
            "7. Round and special forms: towers and turrets are `lathe` or `loft` (square 0 to 1 moves a section from round to boxy, so a tower can go from a square base to a round top); conical and onion roofs are `lathe`; arches and vaults are `prism`s of the arch outline; domes are half spheres; spiral stairs are one step with `radial_array` and a rising offset; bridges are a `prism` of the side outline with arches cut out.",
            "8. Age and hand-made character: nothing perfectly straight or identical. A small `taper` or `twist` on walls and chimneys, `reshape` with a little noise on long edges, `sculpt` dents, missing or tilted tiles, uneven stone sizes. Keep it subtle: 1 to 3 percent of the size.",
            "9. Setting: a ground slab or mound, a path, a few stones, a fence or a barrel, grass `strands` round the base. Lit windows and a lantern with `material` emission.",
            "10. Do not `fuse` buildings: it rounds the edges that make them read. Use boolean union where parts must be one solid, leave the rest as overlapping solids, and `bevel` (segments 1 or 2, small width) the edges a viewer sees: beams, sills, steps, chimney, stones.",
            "11. Check from the reference's own angle with {\"op\":\"render\",\"views\":[{\"azimuth\":..,\"elevation\":..}],\"beside\":...}, and look at a cross-section to confirm the walls are hollow with real thickness.",
        ],
        "tools" => &[
            "Match the art style before anything else. A stylised reference (concept art, cartoon, toy-like) wants fat, curved, slightly crooked forms and few big details: `tree` with style stylised, `roof` with sag and sweep and 6 to 8 tile courses, `facade` with arch, generous `bevel` widths, thick trim. A realistic reference wants slender forms and many small details.",
            "`tree`: any tree, bush or shrub in one call, shaped by crown ellipsoids. Start every woody plant with it. Wrong for palms, cacti and flowers (build those from `tube`, `loft`, `strands`).",
            "`facade` and `roof`: the shell of any building with straight walls: windows and doors cut through, frames, sills, glass, a roof in six forms with tile courses. Start every house, shop, barn or tower block with them, then add what makes the building special by hand. Wrong for round towers (`lathe`, `loft`), ruins and caves.",
            "`skin`: anything with a body and limbs, or that branches (people, animals, trees, roots, coral, antlers). One connected smooth surface by construction. Limbs with \"carve\": true are cut out with a soft edge (eye sockets, mouths, bowls, hollows). Wrong for hard edges and for thin sheets.",
            "`loft`: a shaped solid that changes cross-section along one axis (torso, tunic, skirt, boot, car body, hull, tower, bottle that is not round, thatch). You control width, depth, centre and squareness at each station. Wrong when the shape branches (use `skin`) or is the same all round (use `lathe`).",
            "`lathe`: anything turned or round about an axis (vases, wheels, columns, domes, conical roofs, mushroom caps). List the profile from the bottom up; scale one axis afterwards for an oval.",
            "Splines: `sweep` carries a section (circle, rounded, square, half, lens, star or your own outline) along a smooth 3D curve, growing, flattening, twisting and morphing on the way: horns, tails, tentacles, vines, handles, frames, trim, roots, a stem that turns into a leaf. `patch` is a smooth curved sheet through a grid of points (leaves, wings, capes, sails, panels; `thickness` makes it solid). `profile_loft` builds a closed body from its SIDE outline and its TOP outline (car and boat bodies, fish, shoes, fuselages): the surest way to match a vehicle's silhouette. `prism` and `lathe` take \"curve\": true to turn their points into a smooth spline, with `corners` kept sharp. Wrong for branching shapes (`skin`).",
            "Voxel-first: block the whole volume out in cubes with `voxels` (\"smooth\": 0, `shapes` of boxes, balls and lines, `mirror` for symmetric subjects), render it, fix the proportions while it is cheap, then `rebuild` it: \"sections\" gives clean rings that follow the blocks' outlines along one axis, \"planes\" a faceted low-poly shell (rocks, stylised props). Good for bulky subjects whose volume is easier to place than to describe as curves. Wrong for thin parts (blades, leaves, wires: smaller than two blocks they vanish) and for crisp details: add those as their own parts after the rebuild.",
            "`prism` and `trace` mode prism: a flat outline with thickness (gable walls, arches, brackets, blades, gears, a car's side outline). Draw it in the view you see it in: \"axis\":\"y\" takes [x,z] points for a front view, \"axis\":\"x\" takes [y,z] points for a side view. The start of most hard-surface parts.",
            "`tube`: something long that follows a path. Round with `radii` for limbs, branches, pipes, rails, ropes, frames. With `flat` under 1 it is a ribbon: single hair locks, leaves, petals, straps, blades of grass, fins.",
            "`strands`: MANY tapering locks growing from a surface in one call (hair, fur, manes, beards, grass, reeds, needles, fronds, feathers, spines). Use over a darker base mass so gaps read as shadow. Wrong for a few carefully placed pieces: use `tube` with `flat` for those.",
            "`reshape`: change vertices by a rule. Cut an opening by position (`delete`), add waves, ribs, furrows or strata (`push` or a coordinate with sin or noise), flare or pinch by height, flatten a base (\"z\":\"max(z,0)\"), sag a roof. Needs enough vertices: `subdivide` first. Wrong for one local dent: use `sculpt`.",
            "`sculpt`: local, hand-placed changes at a point or along a path (cheeks, eye sockets, folds, grooves, knots, dents). Needs density.",
            "`fuse`: melt separate soft parts into one skin with rounded joints. It previews first; keep it only if the after picture is better. Right for bodies, creatures, rocks, cloud-like crowns, soft toys. Wrong for buildings, machines, crisp props and thin parts.",
            "`boolean`: exact cuts and unions with sharp results (windows, doors, wheel arches, vents, mortises). Right for hard surfaces. Cut right through, with the cutter a little longer than the wall. The faces a cut leaves take the object's own colour, so a shallow slot, vent or recess does not show until its inside is darker: the cut faces carry the cutter's name, so {\"op\":\"color\",\"object\":\"wall\",\"faces\":{\"tag\":\"slot.*\"},\"color\":\"#1a1a1a\",\"as\":\"wall_slots\"} darkens them (do it last, after bevels and other cuts). `bevel` goes BEFORE the cuts: after a boolean the short edges make it fail.",
            "`bevel`: soften hard edges. Almost every hard-surface part wants it; run it before booleans where possible.",
            "`inset` + `extrude`: panels, recesses, frames, door lines, trim on a flat face.",
            "`array`, `radial_array`, `repeat`, `scatter`: repetition. `array` for rows (tiles, planks, fence posts), `radial_array` round an axis (spokes, petals, columns), `repeat` when each copy needs arithmetic, `scatter` for irregular cover on a surface (leaves, stones, moss, rivets).",
            "`displace`: overall roughness (bark, stone, soil, thatch). `solidify`: thickness for sheets and shells (cloth, walls from a footprint, leaves). `subdivide`: more vertices before reshape, sculpt or displace. `decimate` and `optimize`: fewer triangles at the end.",
            "`blockout`, `trace`, `segment`, `reference`, `project_texture`: reading a picture. `blockout` is for straight front views of characters and creatures only; `reference` with \"view\":\"auto\" finds the picture's camera angle for any subject and shows where the outline differs.",
        ],
        "vehicle" => &[
            "1. Proportions in numbers before any geometry, read from the picture: overall length, width and height; wheel diameter; where the front and rear wheels sit along the length; where the cabin starts and ends and how tall it is over the body; ground clearance. A real car is about 0.40 wide and 0.32 tall per unit of length with wheels 0.15 of the length. A cartoon, toy or chunky car is SHORTER and TALLER than that: often 0.5 wide and 0.45 to 0.55 tall per length, wheels 0.22 to 0.28 of the length, cabin half of the height. Models that come out too long, low and thin are the most common fault: after the body exists, compare with {\"op\":\"reference\",\"image\":...,\"view\":\"auto\"} and fix the ratios before adding parts.",
            "2. Body: never a flat-sided slab. The most direct body is `profile_loft` with axis y: draw the side outline (bumper, bonnet, windscreen, roof, rear window, boot, back along the sill) as [y, z] points and the plan from above as [y, x] points; every cross-section is a rounded box fitted inside both, \"square\": [0.45, 0.85] for a car (rounder top, flatter bottom), `side_corners` for the bumper and sill corners. Rings crowd where the outline turns, so 14 to 20 rings and 16 segments stay near 500 triangles. Then cut wheel arches on each side. Alternatively a `loft` along the length (axis y): six to ten sections from nose to tail, each with its width, height, centre height (`offset`) and `square` 0.5 to 0.8, so bonnet, cabin and boot are one flowing surface; `segments` 12 to 16 is enough. Seen from the front the sides bulge: widest at the waist line, narrower at the sill and clearly narrower at the roof (the cabin is 0.75 to 0.85 of the body width). A boxy body may be a `prism` of the side outline, but then narrow it toward the roof with `taper` and soften its long edges with `bevel` (segments 1). The quickest soft body for a cartoon or toy car is three kinds of `rounded_box`: one for the body (roundness 0.45), one for the cabin with \"top\": [0.8, 0.65, 1] set on the body's back half, smooth shaded so they read as one moulded form. Fenders are bulges over the wheels, not flat cut-outs: an arch that follows the top half of the tyre, a `tube` with \"flat\" along a half circle a little larger than the wheel (5 to 7 points from the front of the tyre over its top to the back, width a little more than the tyre) pushed into the body side, so the wheel and hub stay visible below it; a ball or box over the wheel hides the hub. Or a short `loft` over each wheel that overlaps the body, or `fuse` body and fenders at a small `blend` for a soft toy look (check the preview).",
            "3. Cabin and windows: glass on ALL sides the cabin has, not only the side facing the picture: windscreen, rear window, both sides. Simple style: dark or tinted panes laid a little into the cabin surface. Detailed style: cut the openings with boolean difference and put thin panes with `material` opacity in them; then seats and a steering wheel pay off.",
            "4. Wheels: one wheel, then `duplicate` and `mirror`. A `lathe` tyre profile with a rounded shoulder at 12 to 16 segments and a hub disc; 100 to 200 triangles per wheel. Tread blocks, spokes and bolt holes only when the picture shows them large: they are the first place a car wastes triangles. Wheels sit partly inside the body under the fender bulge; arches are boolean cuts only when the style is crisp. An arch cutter is a short cylinder on each SIDE, reaching into the body only as far as the tyre is wide; one cutter right across the car removes the floor and half the body.",
            "5. Trim: bumpers, lamps, grille, mirrors, handles as few, bold parts sized as in the picture (cartoon styles have big lamps and thick bumpers). Lamps get `material` emission. Door lines are colour or one `inset`, not modelled gaps.",
            "6. Budget: a stylised car reads fully at 1500 to 2500 triangles: body 400 to 700, wheels 500 to 800 together, the rest trim. Check from the picture's angle AND from the front, side and top: {\"op\":\"render\",\"views\":[\"front\",\"side\",\"top\"]}.",
            "Boats: the hull is a `loft` from bow to stern, hollowed with boolean difference of a smaller copy (or `solidify` an open loft). Three things make it a boat and not a trough: the plan is a leaf shape (widest a little aft of the middle, pinched to a sharp stem at the bow, a small transom at the stern), the top edge (sheer) rises toward both ends (raise the end sections with `offset`: bow by 15 to 25% of the hull height, stern by 10%), and the sections are round-bottomed (`square` 0.2 to 0.4), not boxes. A lighter inside: after the hull is finished, {\"op\":\"color\",\"object\":\"hull\",\"faces\":{\"side\":\"+z\"},\"color\":\"#c9a36b\",\"as\":\"hull_inside\"} takes the faces that look up, which on an open hull are the inside. Then thwarts (seats), a gunwale rim as a `tube` along the top edge, keel; oar blades are broad paddles a fifth of the oar's length. Width about a third of the length for a rowing boat. The sides must flare: the gunwale is 15 to 25% wider than the hull at the waterline, and upright slab sides read as a box. Another way to hollow it: a `loft` with `rings` of closed U-shaped sections (outside down one side, inside back up) with `smooth` 2; its end caps close only the wall thickness, so add a transom board at the stern. Check that seat ends do not poke through the hull: render the hull and seats from below.",
        ],
        "environment" => &[
            "Buildings: follow {\"op\":\"guide\",\"topic\":\"building\"}, the full step by step. The points below are the short version and also cover street furniture, interiors and dungeons.",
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
            "Edges: `bevel` (segments 1) the few edges that catch the light on the main forms. Small and repeated parts stay sharp: a bevel there costs triangles nobody sees.",
            "Detail by repetition: rivets, planks, bands, straps, stitches and teeth from `radial_array`, `array`, `repeat` and `scatter`.",
            "Materials tell half the story: metal parts `metallic` 1 with lower `roughness`, glass with `opacity`, lights with `emission`, labels and decals from `draw_texture`.",
        ],
        "detail" => &[
            "Work in three passes and look at a render after each. Pass 1, big shapes: the silhouette from front and side matches the reference (`blockout` guide, `reference`, `render` with \"beside\"). Pass 2, forms: each part gets its own shape. Pass 3, surface: edges, grooves, texture. Do not start pass 3 while pass 1 is off.",
            "Replace, do not decorate. A box that should be a car body becomes a `prism` of its side outline; a cylinder that should be a leg becomes a `tube` with `radii` that swell at the calf and narrow at the ankle; a ball that should be a head becomes a `lathe` of the head's profile or an inflated `trace` region. One well-shaped part beats five primitives stuck together.",
            "Nothing made by people or nature has a razor edge or a perfectly straight side. `bevel` hard edges (segments 1 everywhere; segments 2 costs four times as much and is only for the one or two largest bodies), `taper` limbs and posts, `bend` or `twist` anything that sags, leans or grows.",
            "Bodies, creatures and anything with limbs: build them with `skin`, not from capsules and balls. A skin is a list of limbs, each a path of points with a radius per point and a `depth`; all limbs come out as one smooth connected body. `blockout` returns the limbs it read from the picture: edit those (depth, y positions, extra limbs for nose, hair, feet, fingers) and run `skin` again rather than starting over. Clothing and gear are then separate parts fitted over the body.",
            "Connect what is connected in real life. Parts that merely poke through each other look like a toy kit. {\"op\":\"fuse\",\"objects\":[\"torso\",\"arm_*\",\"leg_*\",\"head\"],\"name\":\"body\",\"blend\":0.04} melts them into one skin with rounded joints and keeps each part's colour. It previews first: open the before-and-after picture it returns, keep it with \"apply\": true only if the bottom row looks better. Good for bodies, creatures, trunks with branches and roots, soft bodywork; wrong for crisp buildings, crates and anything with thin parts. For hard parts use boolean union instead.",
            "Soft forms: `subdivide` (levels 1 or 2, smooth) so there are vertices to move, then `sculpt`. Bulge: {\"op\":\"sculpt\",\"object\":\"head\",\"at\":[0.07,-0.1,1.5],\"radius\":0.06,\"strength\":0.02,\"mirror\":\"x\"} for cheeks. Groove or fold: a `path` with negative strength, for cloth folds, bark furrows, panel seams, the line between lips. Ridge: a `path` with positive strength then mode \"pinch\", for brows, a nose bridge, knuckles, roots.",
            "Faces and hands decide whether a character reads as a toy. A face needs at least: brow ridge, eye sockets pushed in, a nose that sticks out, a mouth line, cheeks, ears. A hand needs a palm and fingers that taper. Hair: take it from the picture, not from a cap and tubes. Find the hair's area in the part list (`segment` or `blockout`), then {\"op\":\"trace\",\"image\":...,\"mode\":\"inflate\",\"region\":[id],\"height\":H,\"puff\":1.6,\"name\":\"hair\"} gives a hair mass with the picture's exact outline, tufts included, that wraps the head. Shift it back a little so the face shows, cut the lock lines in with `sculpt` paths of negative strength that follow the flow from the crown, and add only a few tapered `skin` limbs for tufts that stick out toward the viewer.",
            "Hard surfaces: `inset` then `extrude` for panels, door lines, window frames and trim; boolean cuts for vents, arches and wheel wells; a `sculpt` flatten or dent for wear. Repeated detail (tiles, planks, tread, rivets) comes from `array`, `radial_array`, `repeat` and `scatter` of one piece that is as cheap as it can be: every triangle on it is multiplied by the count, so no bevel, and 12 triangles a piece is normal. If the pieces are smaller than a twentieth of the model, use colour bands or a texture instead of geometry.",
            "Rough natural surfaces: `displace` at a small strength after subdividing (bark, stone, soil), then a few `sculpt` grooves where the reference shows the big ones.",
            "Colour detail the geometry cannot carry: give parts their own flat colours (split an object where the colour changes), and use `draw_texture` for decals and stripes. `project_texture` paints the reference picture onto the model: it only holds from the picture's side, so use it only when the brief asks for it.",
            "Check close up: {\"op\":\"render\",\"focus\":[\"head\"],\"views\":[\"front\",\"right\"]} zooms on a part. Stop adding when a close-up beside the reference no longer shows an obvious difference in shape.",
        ],
        "organic" => &[
            "When boxes, spheres and cylinders cannot make the shape, do not stack more of them. Pick the method by what the shape IS, then refine. All of these give one continuous surface.",
            "It has a body, limbs or branches (people, animals, trees, coral, hands, handles that grow out of a body): `skin`. Describe it as a skeleton: paths with a radius at each point. A single point is a ball, two points a tapered capsule, `depth` flattens it front to back. Everything blends into one surface (implicit surface with smooth blending). Add limbs with \"carve\": true to hollow, dent or open it: eye sockets, mouths, nostrils, a bowl, the inside of a shell.",
            "It is one mass whose cross-section changes along an axis (torso, fish, boot, bottle, car body, hull, loaf, leaf-shaped things): `loft`. Six to ten sections, each with width, depth, centre and squareness.",
            "It is turned or round about an axis (gourd, mushroom, vase, bell, acorn): `lathe` of the profile, then break the symmetry with `reshape`, `bend` or `sculpt`.",
            "It is long and curved with a changing section (horn, tail, tentacle, vine, claw, root, handle): `sweep` along a spline path with `scale` tapering to 0 at a tip, `twist` for spirals, `profiles` to morph. It is a thin curved sheet (leaf, petal, wing, ear, cape, sail): `patch` through a grid of points, with a small `thickness`.",
            "Its volume is easier to place than to describe (a chunky creature, a stylised rock, a toy, a lumpy mass): block it in cubes with `voxels` (\"smooth\": 0, `shapes`), look, fix, then `rebuild` to clean rings (\"sections\") or low-poly facets (\"planes\").",
            "You have a straight-on picture of it: `trace` mode inflate turns any outline or colour region into a pillow-like solid with the exact silhouette (hair masses, leaves, clouds, cartoon bodies).",
            "It is a lump with no clear structure (rocks, clouds, dough, bushes, piles): several overlapping `icosphere`s of different sizes, then `fuse` (look at the preview) or `remesh`, then `displace`.",
            "It is many similar thin things on a surface (hair, fur, grass, feathers, spines): `strands`. A single lock, leaf or petal: `tube` with `flat`.",
            "It is a hard shape that should feel soft or worn (cushion, soap, pebble, toy car): build it crisp, then `subdivide` with smooth (Catmull-Clark rounding) or `bevel` with segments 3, or `remesh` and `smooth`.",
            "Refine in this order. 1: proportions, by editing the limbs or sections and rebuilding (cheap, exact). 2: broad form by rule with `reshape`: taper, bulge, bend, flatten a base, ribs, waves, asymmetry (\"x\":\"x*(1+0.2*w)\"). 3: local form with `sculpt`: inflate for cheeks and muscles, a negative path for creases and furrows, pinch for ridges, flatten for planes. 4: surface with `displace` or `reshape` push noise. 5: `shade` smooth.",
            "Density: reshape, sculpt and displace only move vertices that exist. If a detail does not show up, the mesh is too coarse there: `subdivide` (levels 1 to 2) first, or rebuild the `skin` with a higher `max_triangles`.",
            "Connect what is connected: parts that poke through each other read as a toy kit. Put them in the same `skin`, or `fuse` them. Keep separate only what is separate in life (clothing over a body, a rider on a horse).",
            "Break symmetry and straightness at the end: nothing organic is perfectly mirrored or straight. A small `bend`, `twist`, or `reshape` with low-frequency noise (\"push\":\"0.01*noise(x*2,y*2,z*2)\") is enough.",
            "Start from an icosphere (even triangles) or a subdivided box (all quads), not a UV sphere, when you will displace or sculpt.",
            "If the density matters, `optimize` at the end tries several methods and reports how far each strays from the original; you choose whether to apply one or keep it as a separate copy.",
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
            "Set your own budget first, from the task: {\"op\":\"budget\",\"triangles\":N,\"why\":\"...\"}. Small, repeated or distant assets sit low, a centrepiece seen close sits high. Typical ranges for a finished stylised game model (the same ones {\"op\":\"budget\"} lists): prop 100 to 1500, plant 150 to 2000, tree 150 to 4000, character 1200 to 6000, building 500 to 5000, rowing boat or cart 500 to 2000, car 1500 to 6000, weapon 500 to 2500. Low-poly and blocky subjects sit at the low end. Staying low with the same look is a win; going over your own number needs a visible reason.",
            "Where triangles pay: the outline seen from the game camera, the largest forms, the face of a character. Where they do not: the far side and underside, parts hidden under other parts (delete them), flat surfaces (a flat wall needs 2 triangles however large), tiny parts, and roundness finer than about 12 sides, which smooth shading already hides.",
            "Costs to know: a box is 12 triangles, with a 1-segment bevel 44, with 2 segments 188. A sphere with 12 segments is 120, with 20 it is 360, with 32 it is 960. A tube costs about 2 x segments x points. A torus is 2 x segments x tube_segments: 560 at the defaults, so give a thin rim or ring \"segments\":16,\"tube_segments\":5 (160). `skin`, `fuse`, `tree` and `voxels` take `max_triangles`: start low (1500 to 3000 for a whole body or trunk) and raise only if the render shows facets on the outline.",
            "After each batch read `triangles` in the result. Over budget: {\"op\":\"budget\"} names the heavy parts. Rebuild those lighter rather than reducing them afterwards; {\"op\":\"budget\",\"fit\":true} is the fallback, and `optimize` compares methods for one object. Render before and after: keep the lighter one when the picture reads the same.",
            "Run `shade` smooth with an angle near 30 to 45 so curved parts look round and hard edges stay crisp. This costs no triangles. Low-poly balls and blobs (crown clumps, bumps, 6 to 8 segment spheres) need angle 180: their faces meet at more than 45 degrees, so a lower angle leaves them faceted like cut gems.",
            "Unwrap last, after all topology changes: `unwrap` method \"smart\" for general shapes, \"box\" for blocky ones. Check with {\"op\":\"render\",\"mode\":\"uv\"}: squares should stay square and similar in size.",
            "Foliage, grass, hair and fences: draw one card with `draw_texture` (transparent background), put it on a `plane` with `unwrap` planar and {\"op\":\"material\",\"texture\":...,\"double_sided\":true}, then `scatter` it over a rough canopy shape. One card is 2 triangles.",
            "Glowing windows and lamps: {\"op\":\"material\",\"object\":\"window\",\"emission\":\"#ffd27a\",\"emission_strength\":2}. Glass: \"opacity\": 0.4.",
            "Rounded edges read as higher quality than sharp boxes, but only where they are large enough to see: `bevel` with \"segments\": 1 on the main bodies, none on small or repeated parts.",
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
