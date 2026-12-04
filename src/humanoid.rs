//! Humanoid starting bodies: limb sets fitted from CC0 humanoid models (`data/humanoids.json`),
//! scaled and posed on request and handed to `skin`. Limb names are the game engine's humanoid
//! joint names (Hips, Chest, Neck, Head, UpperArm.L, LowerArm.L, Hand.L, UpperLeg.L, LowerLeg.L,
//! Foot.L and the .R side), so a body keeps the engine's rig vocabulary.

use std::sync::OnceLock;

use serde_json::{json, Map, Value};

use crate::handlers::err;
use crate::session::{Args, Session, R};

const DATA: &str = include_str!("../data/humanoids.json");

fn templates() -> &'static Vec<Value> {
    static T: OnceLock<Vec<Value>> = OnceLock::new();
    T.get_or_init(|| {
        let v: Value = serde_json::from_str(DATA).expect("data/humanoids.json is valid JSON");
        v["templates"].as_array().cloned().unwrap_or_default()
    })
}

/// One line per template for help text and errors: name, style, heads tall and what it looks like.
pub fn catalogue() -> String {
    templates()
        .iter()
        .map(|t| format!("{} ({}, {} heads): {}", t["name"].as_str().unwrap_or(""), t["style"].as_str().unwrap_or(""), t["heads"], t["about"].as_str().unwrap_or("")))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Template names, for tests and the reference page.
pub fn names() -> Vec<String> {
    templates().iter().filter_map(|t| t["name"].as_str().map(String::from)).collect()
}

#[derive(Clone)]
struct Limb {
    name: String,
    path: Vec<[f64; 3]>,
    radii: Vec<f64>,
    depth: Vec<f64>,
    color: Option<String>,
    carve: bool,
}

fn nums(v: &Value) -> Vec<f64> {
    match v {
        Value::Array(a) => a.iter().filter_map(|x| x.as_f64()).collect(),
        Value::Number(n) => vec![n.as_f64().unwrap_or(1.0)],
        _ => vec![],
    }
}

fn per_point(v: Option<&Value>, n: usize, d: f64) -> Vec<f64> {
    let l = v.map(nums).unwrap_or_default();
    match l.len() {
        0 => vec![d; n],
        1 => vec![l[0]; n],
        _ => (0..n).map(|i| l[i.min(l.len() - 1)]).collect(),
    }
}

fn limb_from(v: &Value, what: &str) -> Result<Limb, crate::session::KilnError> {
    let bad = |m: &str| err("E_PARAM", format!("humanoid: {what}: {m}")).hint("a limb is {\"name\":\"tail\",\"path\":[[x,y,z],...],\"radii\":[r,...] or r,\"depth\":1,\"color\":\"#rrggbb\"}, in model units like `height`");
    let path: Vec<[f64; 3]> = v["path"]
        .as_array()
        .ok_or_else(|| bad("'path' must be a list of [x, y, z] points"))?
        .iter()
        .map(|p| {
            let q = nums(p);
            if q.len() == 3 { Ok([q[0], q[1], q[2]]) } else { Err(bad("every point needs three numbers")) }
        })
        .collect::<Result<_, _>>()?;
    if path.is_empty() {
        return Err(bad("'path' needs at least one point"));
    }
    let n = path.len();
    Ok(Limb {
        name: v["name"].as_str().unwrap_or("extra").to_string(),
        radii: per_point(v.get("radii"), n, 0.03),
        depth: per_point(v.get("depth"), n, 1.0),
        color: v["color"].as_str().map(String::from),
        carve: v["carve"].as_bool().unwrap_or(false),
        path,
    })
}

fn side_of(name: &str) -> &str {
    name.rsplit_once('.').map(|(b, _)| b).unwrap_or(name)
}

fn is_arm(n: &str) -> bool {
    matches!(side_of(n), "UpperArm" | "LowerArm" | "Hand")
}

fn is_leg(n: &str) -> bool {
    matches!(side_of(n), "UpperLeg" | "LowerLeg" | "Foot")
}

/// Turn the arms about their shoulders so each upper arm points `angle` degrees below horizontal.
fn pose_arms(limbs: &mut [Limb], from: f64, to: f64) {
    for side in [".L", ".R"] {
        let Some(sh) = limbs.iter().find(|l| l.name == format!("UpperArm{side}")).map(|l| l.path[0]) else { continue };
        let sign = if side == ".L" { 1.0 } else { -1.0 };
        let d = (to - from).to_radians() * sign;
        let (s, c) = d.sin_cos();
        for l in limbs.iter_mut().filter(|l| l.name.ends_with(side) && is_arm(&l.name)) {
            for p in &mut l.path {
                let (x, z) = (p[0] - sh[0], p[2] - sh[2]);
                p[0] = sh[0] + x * c + z * s;
                p[2] = sh[2] - x * s + z * c;
            }
        }
    }
}

/// Stretch the legs by `k` along z, moving everything above them up by the same amount.
fn stretch_legs(limbs: &mut [Limb], k: f64) {
    let hip = limbs.iter().filter(|l| side_of(&l.name) == "UpperLeg").map(|l| l.path[0][2]).fold(f64::NAN, f64::max);
    if !hip.is_finite() {
        return;
    }
    for l in limbs.iter_mut() {
        let leg = is_leg(&l.name);
        for p in &mut l.path {
            if leg || p[2] < hip {
                p[2] *= k;
            } else {
                p[2] += hip * (k - 1.0);
            }
        }
    }
}

/// Scale a limb's radii about its own points and the head about its centre.
fn scale_about(l: &mut Limb, k: f64, centre: [f64; 3]) {
    for p in &mut l.path {
        for i in 0..3 {
            p[i] = centre[i] + (p[i] - centre[i]) * k;
        }
    }
    for r in &mut l.radii {
        *r *= k;
    }
}

fn apply_edit(limbs: &mut Vec<Limb>, key: &str, e: &Value) -> Result<(), crate::session::KilnError> {
    let both = !key.ends_with(".L") && !key.ends_with(".R");
    let targets: Vec<usize> = limbs.iter().enumerate().filter(|(_, l)| l.name == key || (both && side_of(&l.name) == key)).map(|(i, _)| i).collect();
    if targets.is_empty() {
        let have: Vec<&str> = limbs.iter().map(|l| l.name.as_str()).collect();
        return Err(err("E_PARAM", format!("humanoid: no limb '{key}' to edit")).hint(format!("limbs are {}; a name without .L/.R edits both sides", have.join(", "))));
    }
    if e["remove"].as_bool() == Some(true) {
        let names: Vec<String> = targets.iter().map(|&i| limbs[i].name.clone()).collect();
        limbs.retain(|l| !names.contains(&l.name));
        return Ok(());
    }
    for i in targets {
        let l = &mut limbs[i];
        let mirror = if l.name.ends_with(".R") { -1.0 } else { 1.0 };
        if let Some(k) = e["scale"].as_f64() {
            for r in &mut l.radii {
                *r *= k;
            }
        }
        if let Some(k) = e["length"].as_f64() {
            let a = l.path[0];
            for p in &mut l.path {
                for j in 0..3 {
                    p[j] = a[j] + (p[j] - a[j]) * k;
                }
            }
        }
        let mv = nums(&e["move"]);
        if mv.len() == 3 {
            for p in &mut l.path {
                p[0] += mv[0] * mirror;
                p[1] += mv[1];
                p[2] += mv[2];
            }
        }
        if let Some(pts) = e["path"].as_array() {
            let mut path = Vec::new();
            for q in pts.iter().map(nums) {
                if q.len() != 3 {
                    return Err(err("E_PARAM", format!("humanoid: limbs.{key}.path needs [x, y, z] points")));
                }
                path.push([q[0] * mirror, q[1], q[2]]);
            }
            if path.is_empty() {
                return Err(err("E_PARAM", format!("humanoid: limbs.{key}.path needs at least one point")));
            }
            let n = path.len();
            let resample = |v: &[f64]| (0..n).map(|i| v[(i * v.len().saturating_sub(1)) / n.saturating_sub(1).max(1)]).collect::<Vec<_>>();
            l.radii = resample(&l.radii);
            l.depth = resample(&l.depth);
            l.path = path;
        }
        if e.get("depth").is_some() {
            l.depth = per_point(e.get("depth"), l.path.len(), 1.0);
        }
        if e.get("radii").is_some() {
            l.radii = per_point(e.get("radii"), l.path.len(), 0.03);
        }
        if let Some(c) = e["color"].as_str() {
            l.color = Some(c.to_string());
        }
    }
    Ok(())
}

fn extent(limbs: &[Limb]) -> (f64, f64) {
    let ends = || limbs.iter().filter(|l| !l.carve).flat_map(|l| l.path.iter().zip(&l.radii));
    (ends().map(|(p, r)| p[2] - r).fold(f64::INFINITY, f64::min), ends().map(|(p, r)| p[2] + r).fold(f64::NEG_INFINITY, f64::max))
}

fn limb_json(l: &Limb) -> Value {
    let r = |x: f64| (x * 1000.0).round() / 1000.0;
    let mut v = json!({
        "name": l.name,
        "path": l.path.iter().map(|p| json!([r(p[0]), r(p[1]), r(p[2])])).collect::<Vec<_>>(),
        "radii": l.radii.iter().map(|x| r(*x)).collect::<Vec<_>>(),
        "depth": l.depth.iter().map(|d| (d * 100.0).round() / 100.0).collect::<Vec<_>>(),
    });
    if let Some(c) = &l.color {
        v["color"] = json!(c);
    }
    if l.carve {
        v["carve"] = json!(true);
    }
    v
}

pub fn op_humanoid(s: &mut Session, a: &Args) -> R {
    let base = a.str_req("base")?;
    let t = templates()
        .iter()
        .find(|t| t["name"].as_str() == Some(base))
        .ok_or_else(|| err("E_PARAM", format!("humanoid: no starting body '{base}'")).hint(format!("pick one of: {}", catalogue())))?;
    let height = a.pos("height", 1.8)?;
    let mut limbs: Vec<Limb> = t["limbs"].as_array().into_iter().flatten().map(|l| limb_from(l, "template")).collect::<Result<_, _>>()?;
    // `height` sizes the starting body; head and legs knobs change the total from there
    let (low, top) = extent(&limbs);
    let k = height / (top - low).max(1e-6);
    for l in limbs.iter_mut() {
        for p in &mut l.path {
            p[2] -= low;
            for c in p.iter_mut() {
                *c *= k;
            }
        }
        for r in &mut l.radii {
            *r *= k;
        }
    }
    if let Some(k) = a.num("legs")? {
        if !(0.4..=2.5).contains(&k) {
            return Err(err("E_PARAM", "humanoid: 'legs' must be between 0.4 and 2.5 (1 keeps the template's legs)"));
        }
        stretch_legs(&mut limbs, k);
    }
    if let Some(k) = a.num("head")? {
        if !(0.3..=3.0).contains(&k) {
            return Err(err("E_PARAM", "humanoid: 'head' must be between 0.3 and 3"));
        }
        if let Some(h) = limbs.iter_mut().find(|l| l.name == "Head") {
            let base_pt = [h.path[0][0], h.path[0][1], h.path[0][2] - h.radii[0]];
            scale_about(h, k, base_pt);
        }
    }
    if let Some(k) = a.num("build")? {
        if !(0.3..=3.0).contains(&k) {
            return Err(err("E_PARAM", "humanoid: 'build' must be between 0.3 and 3 (1 keeps the template's widths)"));
        }
        for l in limbs.iter_mut().filter(|l| l.name != "Head") {
            for r in &mut l.radii {
                *r *= k;
            }
        }
    }
    if let Some(k) = a.num("shoulders")? {
        if !(0.5..=2.0).contains(&k) {
            return Err(err("E_PARAM", "humanoid: 'shoulders' must be between 0.5 and 2 (1 keeps the template's shoulder width)"));
        }
        for side in [".L", ".R"] {
            let Some(sx) = limbs.iter().find(|l| l.name == format!("UpperArm{side}")).map(|l| l.path[0][0]) else { continue };
            let dx = sx * (k - 1.0);
            for l in limbs.iter_mut().filter(|l| l.name.ends_with(side) && is_arm(&l.name)) {
                for p in &mut l.path {
                    p[0] += dx;
                }
            }
        }
    }
    let from = t["arms"].as_f64().unwrap_or(45.0);
    // hands pressed to the thighs fuse into the hips, so the default keeps a little air under the arms
    let to = a.num("arms")?.unwrap_or(from.min(72.0));
    if !(-30.0..=90.0).contains(&to) {
        return Err(err("E_PARAM", "humanoid: 'arms' is the angle of the upper arms below horizontal in degrees, from -30 to 90 (0 is a T-pose)"));
    }
    pose_arms(&mut limbs, from, to);
    if let Some(edits) = a.get("limbs") {
        let m = edits.as_object().ok_or_else(|| err("E_PARAM", "humanoid: 'limbs' must be an object of limb name to edit, e.g. {\"Head\":{\"scale\":1.2},\"Hand\":{\"color\":\"#c08060\"}}"))?;
        for (k, e) in m {
            apply_edit(&mut limbs, k, e)?;
        }
    }
    if let Some(add) = a.get("add") {
        let list = add.as_array().ok_or_else(|| err("E_PARAM", "humanoid: 'add' must be a list of limbs"))?;
        for (i, v) in list.iter().enumerate() {
            let l = limb_from(v, &format!("add[{i}]"))?;
            if v["mirror"].as_bool() == Some(true) {
                let mut l = l;
                let stem = l.name.trim_end_matches(".L").to_string();
                l.name = format!("{stem}.L");
                let mut m = l.clone();
                m.name = format!("{stem}.R");
                for p in &mut m.path {
                    p[0] = -p[0];
                }
                limbs.push(l);
                limbs.push(m);
            } else {
                limbs.push(l);
            }
        }
    }
    let scaled: Vec<Value> = limbs.iter().map(limb_json).collect();
    let mut map: Map<String, Value> = Map::new();
    if !a.has("max_triangles") {
        map.insert("max_triangles".into(), json!(3000));
    }
    for (key, v) in a.map {
        if !matches!(key.as_str(), "op" | "base" | "height" | "legs" | "head" | "build" | "shoulders" | "arms" | "limbs" | "add") {
            map.insert(key.clone(), v.clone());
        }
    }
    map.insert("limbs".into(), Value::Array(scaled));
    if !map.contains_key("name") {
        map.insert("name".into(), json!("body"));
    }
    let skin_args = Args { op: "skin", map: &map };
    let mut v = crate::handlers4::op_skin(s, &skin_args)?;
    // a neck or upper leg buried in its neighbours is how these bodies are built, not a mistake to fix
    if let Some(o) = v.as_object_mut() {
        o.remove("swallowed");
    }
    v["op"] = json!("humanoid");
    v["humanoid"] = json!({
        "base": base,
        "style": t["style"],
        "heads_tall": t["heads"],
        "source": t["source"],
        "how_to_edit": "this is a starting body, not the character: match it to the reference by changing `limbs` here ({\"Head\":{\"scale\":1.1},\"Chest\":{\"scale\":1.2,\"depth\":0.8},\"Hand\":{\"color\":\"#d0a080\"},\"Foot\":{\"length\":1.3}}; a name without .L/.R edits both sides), `add` (hair mass, nose, ears, a tail, in model units, \"mirror\":true for pairs), `build`, `head`, `legs`, `shoulders`, `arms`; or copy the returned `limbs` into a `skin` call for full control. Clothes, hair and gear go on as their own shapes after."
    });
    Ok(v)
}
