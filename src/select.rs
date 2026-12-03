//! Declarative face selection. There is no stored selection state: every operator
//! takes a query and resolves it against the mesh at that moment.
//!
//! Forms:
//!   "all"                                   every face
//!   [3, 4, 9]                               face ids (valid until the next topology change)
//!   {"side": "+z"}                          faces whose normal is within 45 degrees of an axis
//!   {"side": "+z", "extreme": true}         ...and that sit at the far end of the mesh on that axis
//!   {"normal": [0,0,1], "angle": 10}        faces within `angle` degrees of a direction
//!   {"box": [[x0,y0,z0],[x1,y1,z1]]}        faces whose centre is inside the box
//!   {"area": {"min": 0.1, "max": 2}}        faces by area
//!   {"sides": 4}                            faces by vertex count
//!   "top" or {"tag": "top"}                 faces carrying a name (see `name_faces`); "hole.*" matches a prefix
//!   {"and": [q, q]}, {"or": [q, q]}, {"not": q}

use crate::mesh::{Mesh, V3};
use serde_json::Value;

pub fn parse_axis(s: &str) -> Option<V3> {
    Some(match s.to_ascii_lowercase().as_str() {
        "+x" | "x" => V3::X,
        "-x" => -V3::X,
        "+y" | "y" => V3::Y,
        "-y" => -V3::Y,
        "+z" | "z" | "top" | "up" => V3::Z,
        "-z" | "bottom" | "down" => -V3::Z,
        _ => return None,
    })
}

fn vec3(v: &Value) -> Result<V3, String> {
    let a = v.as_array().filter(|a| a.len() == 3).ok_or("expected [x, y, z]")?;
    let f = |i: usize| a[i].as_f64().ok_or("expected [x, y, z] with numbers");
    Ok(V3::new(f(0)?, f(1)?, f(2)?))
}

/// Faces carrying a name. A trailing `*` matches every name with that prefix.
/// None when no face matches.
fn by_tag(m: &Mesh, name: &str) -> Option<Vec<bool>> {
    if m.face_tag.len() != m.num_faces() {
        return None;
    }
    let name = name.strip_prefix('@').unwrap_or(name);
    let ids: Vec<u32> = match name.strip_suffix('*') {
        Some(prefix) => m.tag_names.iter().enumerate().filter(|(_, n)| n.starts_with(prefix)).map(|(i, _)| i as u32 + 1).collect(),
        None => m.find_tag(name).into_iter().collect(),
    };
    let sel: Vec<bool> = m.face_tag.iter().map(|t| ids.contains(t)).collect();
    sel.iter().any(|b| *b).then_some(sel)
}

pub fn select_faces(m: &Mesh, q: &Value) -> Result<Vec<bool>, String> {
    let nf = m.num_faces();
    match q {
        Value::String(s) if s == "all" => Ok(vec![true; nf]),
        Value::String(s) => {
            if let Some(sel) = by_tag(m, s) {
                return Ok(sel);
            }
            if parse_axis(s).is_some() {
                return select_faces(m, &serde_json::json!({"side": s}));
            }
            let names: Vec<String> = m.tag_counts().into_iter().map(|t| t.0).collect();
            if !names.is_empty() {
                return Err(format!("no faces are named '{s}'. Face names on this object: {}", names.join(", ")));
            }
            Err(format!("unknown selection '{s}'. Use \"all\", a list of face ids, or a query object such as {{\"side\": \"+z\"}}"))
        }
        Value::Array(ids) => {
            let mut sel = vec![false; nf];
            for id in ids {
                let i = id.as_u64().ok_or("face ids must be non-negative integers")? as usize;
                if i >= nf {
                    return Err(format!("face id {i} is out of range: the mesh has {nf} faces (ids change after topology edits; re-query with `faces`)"));
                }
                sel[i] = true;
            }
            Ok(sel)
        }
        Value::Object(o) => {
            let mut sel = vec![true; nf];
            let mut matched_key = false;
            let known = ["tag", "side", "extreme", "normal", "angle", "box", "area", "sides", "and", "or", "not"];
            for k in o.keys() {
                if !known.contains(&k.as_str()) {
                    return Err(format!("unknown selection key '{k}'. Valid keys: {}", known.join(", ")));
                }
            }
            let angle = o.get("angle").and_then(|a| a.as_f64());
            if let Some(t) = o.get("tag") {
                matched_key = true;
                let name = t.as_str().ok_or("tag must be a face name string")?;
                let names: Vec<String> = m.tag_counts().into_iter().map(|t| t.0).collect();
                let by = by_tag(m, name).ok_or_else(|| {
                    if names.is_empty() { format!("no faces are named '{name}': this object has no named faces. Name some with `name_faces`") } else { format!("no faces are named '{name}'. Face names on this object: {}", names.join(", ")) }
                })?;
                for f in 0..nf {
                    sel[f] &= by[f];
                }
            }
            if let Some(s) = o.get("side") {
                matched_key = true;
                let name = s.as_str().ok_or("side must be a string such as \"+z\"")?;
                let dir = parse_axis(name).ok_or_else(|| format!("unknown side '{name}'. Use +x, -x, +y, -y, +z or -z"))?;
                let cos = angle.unwrap_or(45.0).to_radians().cos();
                let extreme = o.get("extreme").and_then(|e| e.as_bool()).unwrap_or(false);
                let limit = if extreme {
                    let far = m.positions.iter().map(|p| p.dot(dir)).fold(f64::NEG_INFINITY, f64::max);
                    Some(far - m.diag() * 1e-4 - 1e-9)
                } else {
                    None
                };
                for f in 0..nf {
                    let ok = m.face_normal(f).dot(dir) >= cos - 1e-9
                        && limit.map_or(true, |l| m.face(f).iter().all(|&v| m.positions[v as usize].dot(dir) >= l));
                    sel[f] &= ok;
                }
            }
            if let Some(n) = o.get("normal") {
                matched_key = true;
                let dir = vec3(n)?.normalize_or_zero();
                if dir == V3::ZERO {
                    return Err("normal must not be the zero vector".into());
                }
                let cos = angle.unwrap_or(10.0).to_radians().cos();
                for f in 0..nf {
                    sel[f] &= m.face_normal(f).dot(dir) >= cos - 1e-9;
                }
            }
            if let Some(b) = o.get("box") {
                matched_key = true;
                let a = b.as_array().filter(|a| a.len() == 2).ok_or("box must be [[minx,miny,minz],[maxx,maxy,maxz]]")?;
                let (p, q2) = (vec3(&a[0])?, vec3(&a[1])?);
                let (lo, hi) = (p.min(q2) - V3::splat(1e-9), p.max(q2) + V3::splat(1e-9));
                for f in 0..nf {
                    let c = m.face_centroid(f);
                    sel[f] &= c.cmpge(lo).all() && c.cmple(hi).all();
                }
            }
            if let Some(a) = o.get("area") {
                matched_key = true;
                let lo = a.get("min").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let hi = a.get("max").and_then(|v| v.as_f64()).unwrap_or(f64::INFINITY);
                for f in 0..nf {
                    let ar = m.face_area(f);
                    sel[f] &= ar >= lo && ar <= hi;
                }
            }
            if let Some(s) = o.get("sides") {
                matched_key = true;
                let k = s.as_u64().ok_or("sides must be an integer")? as usize;
                for f in 0..nf {
                    sel[f] &= m.face(f).len() == k;
                }
            }
            if let Some(list) = o.get("and") {
                matched_key = true;
                for q in list.as_array().ok_or("and must be a list of queries")? {
                    let s = select_faces(m, q)?;
                    for f in 0..nf {
                        sel[f] &= s[f];
                    }
                }
            }
            if let Some(list) = o.get("or") {
                matched_key = true;
                let mut any = vec![false; nf];
                for q in list.as_array().ok_or("or must be a list of queries")? {
                    let s = select_faces(m, q)?;
                    for f in 0..nf {
                        any[f] |= s[f];
                    }
                }
                for f in 0..nf {
                    sel[f] &= any[f];
                }
            }
            if let Some(q) = o.get("not") {
                matched_key = true;
                let s = select_faces(m, q)?;
                for f in 0..nf {
                    sel[f] &= !s[f];
                }
            }
            if !matched_key {
                return Err("empty selection query. Use \"all\" to select every face".into());
            }
            Ok(sel)
        }
        _ => Err("selection must be \"all\", a list of face ids, or a query object".into()),
    }
}
