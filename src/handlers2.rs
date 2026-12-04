//! Operations for the agent loop: face names, shading, UVs, optimisation, comparison,
//! sections, variants, specs, checkpoints, recipes, reference images and guidance.

use crate::analysis::{self, v3json};
use crate::bvh::Bvh;
use crate::guide;
use crate::handlers::{create, done, err, faces, hex, object_name, parse_section, parse_views, view_along, write_png};
use crate::imgcmp;
use crate::mesh::{Dsu, Mesh, V3};
use crate::remesh;
use crate::render::{self, Mode, RenderObject, RenderOpts, View};
use crate::session::{Args, KilnError, Session, R};
use crate::uv;
use serde_json::{json, Map, Value};

pub const NAME_COLORS: [[f32; 3]; 10] = [
    [0.90, 0.36, 0.30], [0.30, 0.62, 0.90], [0.40, 0.78, 0.42], [0.95, 0.72, 0.22], [0.66, 0.44, 0.86],
    [0.25, 0.78, 0.74], [0.92, 0.50, 0.72], [0.60, 0.66, 0.24], [0.52, 0.52, 0.92], [0.86, 0.56, 0.34],
];

fn r6(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

fn plain_objects<'a>(s: &'a Session, names: &[String]) -> Result<Vec<RenderObject<'a>>, KilnError> {
    let mut objs = Vec::new();
    for n in names {
        let i = s.scene.index(n).ok_or_else(|| s.not_found(n))?;
        let o = &s.scene.objects[i].1;
        objs.push(RenderObject { mesh: &o.mesh, color: s.scene.color_of(i), flagged_edges: &[], flagged_faces: &[], shade: o.shade, face_colors: None, mat: Some(&o.mat), tint: o.mat.tint });
    }
    Ok(objs)
}

fn object_list(s: &Session, a: &Args) -> Result<Vec<String>, KilnError> {
    let names = crate::handlers::expand_names(s, a.op, a.strings("objects")?.or(a.str("object")?.map(|o| vec![o.to_string()])).unwrap_or_else(|| s.scene.names()))?;
    if names.is_empty() {
        return Err(err("E_NOT_FOUND", format!("{}: the scene is empty", a.op)));
    }
    for n in &names {
        s.mesh(n)?;
    }
    Ok(names)
}

// ------------------------------------------------------------------ names, shading, UVs

pub fn op_name_faces(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let sel = faces(s, a, name)?;
    let tag = a.str_req("name")?.trim();
    if tag.is_empty() || tag == "all" || tag.contains('*') || tag.starts_with('@') {
        return Err(err("E_PARAM", "name_faces: the name must not be empty, \"all\", start with @ or contain *"));
    }
    let n = sel.iter().filter(|b| **b).count();
    s.mesh_mut(name)?.tag_faces(&sel, tag);
    done(s, a, name, json!({"named": tag, "faces": n, "use": format!("select them later with \"faces\": \"{tag}\"")}))
}

pub fn op_shade(s: &mut Session, a: &Args) -> R {
    let names = crate::handlers::expand_names(s, a.op, a.strings("objects")?.or(a.str("object")?.map(|o| vec![o.to_string()])).unwrap_or_else(|| s.scene.names()))?;
    let mode = a.str("mode")?.unwrap_or("smooth");
    let angle = a.num_or("angle", 30.0)?.clamp(0.0, 180.0);
    let shade = match mode {
        "smooth" => Some(angle),
        "flat" => None,
        o => return Err(err("E_PARAM", format!("shade: mode must be \"smooth\" or \"flat\", got \"{o}\""))),
    };
    for n in &names {
        let i = s.scene.index(n).ok_or_else(|| s.not_found(n))?;
        s.scene.objects[i].1.shade = shade;
    }
    Ok(json!({
        "op": "shade", "objects": names, "mode": mode, "angle": shade,
        "note": "shading changes how light falls on the surface in renders and in exported normals (GLB, OBJ); the geometry is untouched. Edges sharper than the angle stay crisp",
    }))
}

pub fn op_unwrap(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let axis = a.axis("axis", 2)?;
    let method = match a.str("method")?.unwrap_or("smart") {
        "smart" => uv::Method::Smart { angle: a.num_or("angle", 66.0)? },
        "box" => uv::Method::Box,
        "planar" => uv::Method::Planar { axis },
        "cylinder" => uv::Method::Cylinder { axis },
        "sphere" => uv::Method::Sphere { axis },
        o => return Err(err("E_PARAM", format!("unwrap: unknown method '{o}'. Use smart, box, planar, cylinder or sphere"))),
    };
    let margin = a.num_or("margin", 0.01)?.clamp(0.0, 0.2);
    let m = s.mesh_mut(name)?;
    if m.num_faces() == 0 {
        return Err(err("E_GEOMETRY", "unwrap: the object has no faces"));
    }
    uv::unwrap(m, method, margin);
    let stats = uv::stats(s.mesh(name)?);
    done(s, a, name, json!({"uv": stats, "next": "check it on the model with {\"op\":\"render\",\"mode\":\"uv\"} or in texture space with `uv_layout`"}))
}

pub fn op_uv_layout(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let m = s.mesh(name)?;
    if !m.has_uvs() {
        return Err(err("E_GEOMETRY", format!("uv_layout: '{name}' has no UVs")).hint("run `unwrap` first"));
    }
    let img = uv::layout(m, a.int_or("size", 768)?);
    let stats = uv::stats(m);
    let (path, bytes) = write_png(s, a, &img)?;
    Ok(json!({"op": "uv_layout", "object": name, "path": path, "width": img.width, "height": img.height, "bytes": bytes, "uv": stats,
        "legend": "the framed square is the texture (0..1); filled shapes are UV islands with face edges drawn; tints follow face names"}))
}

// ------------------------------------------------------------------ optimisation

pub fn op_remesh(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let m = s.mesh(name)?;
    let (lo, hi) = m.bbox().ok_or_else(|| err("E_GEOMETRY", "remesh: the object has no vertices"))?;
    let longest = (hi - lo).max_element();
    let res = match (a.num("voxel_size")?, a.get("resolution")) {
        (Some(v), None) if v > 0.0 => (longest / v).ceil() as usize,
        (None, _) => a.int_or("resolution", 48)? as usize,
        _ => return Err(err("E_PARAM", "remesh: give either 'resolution' (cells along the longest side) or 'voxel_size', not both")),
    };
    if !(4..=320).contains(&res) {
        return Err(err("E_PARAM", format!("remesh: resolution works out to {res}; it must be between 4 and 320")));
    }
    let before = m.num_triangles();
    let out = remesh::voxel_remesh(m, res, a.int_or("smooth", 1)?.min(10));
    if out.num_faces() == 0 {
        return Err(err("E_GEOMETRY", "remesh: nothing came out; the object encloses no volume").hint("remesh needs closed shells. Run `repair` or `solidify` first"));
    }
    let after = out.num_triangles();
    s.set_mesh(name, out)?;
    done(s, a, name, json!({"resolution": res, "voxel_size": r6(longest / res as f64), "triangles_before": before, "triangles_after": after,
        "note": "the surface is rebuilt as an even quad shell: overlapping shells are fused and interior faces removed, but features smaller than a voxel are lost and sharp edges are rounded. `compare` against a checkpoint measures the change"}))
}

pub fn op_quads(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let m = s.mesh(name)?;
    let before = (m.num_faces(), m.faces().filter(|f| f.len() == 3).count());
    let (out, made) = remesh::tris_to_quads(m, a.num_or("angle", 25.0)?.clamp(0.0, 90.0));
    if made == 0 {
        return Err(err("E_NO_OP", "quads: no pair of triangles is flat and square enough to merge").hint("raise `angle`, or the mesh is already quads"));
    }
    let tris_left = out.faces().filter(|f| f.len() == 3).count();
    s.set_mesh(name, out)?;
    done(s, a, name, json!({"quads_made": made, "faces_before": before.0, "triangles_before": before.1, "triangles_left": tris_left}))
}

pub fn op_optimize(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let orig = s.mesh(name)?.clone();
    let tris = orig.num_triangles();
    let target = match (a.num("ratio")?, a.get("target_triangles")) {
        (Some(r), None) if r > 0.0 && r < 1.0 => (tris as f64 * r) as usize,
        (None, Some(_)) => a.int_or("target_triangles", 0)? as usize,
        (None, None) => tris / 2,
        _ => return Err(err("E_PARAM", "optimize: give either 'ratio' (between 0 and 1) or 'target_triangles'")),
    }
    .max(4);
    if target >= tris {
        return Err(err("E_NO_OP", format!("optimize: the object has {tris} triangles, which is not more than the target {target}")));
    }
    let all: Vec<String> = remesh::METHODS.iter().map(|m| m.0.to_string()).collect();
    let methods = a.strings("methods")?.unwrap_or(all);
    for m in &methods {
        if !remesh::METHODS.iter().any(|x| x.0 == m) {
            return Err(err("E_PARAM", format!("optimize: unknown method '{m}'. Methods: {}", remesh::METHODS.iter().map(|m| m.0).collect::<Vec<_>>().join(", "))));
        }
    }
    let copy = a.str("as")?;
    // The agent decides: with no instruction optimize only reports. Asking for a copy implies the best one.
    let apply = a.str("apply")?.unwrap_or(if copy.is_some() { "best" } else { "none" });
    if copy.is_some() && apply == "none" {
        return Err(err("E_PARAM", "optimize: 'as' names a copy to put the optimized version in, so it cannot be combined with apply \"none\""));
    }
    if let Some(c) = copy {
        if s.scene.index(c).is_some() {
            return Err(err("E_EXISTS", format!("optimize: an object named '{c}' already exists")).hint("choose another name for 'as', or delete that object first"));
        }
    }
    if apply != "best" && apply != "none" && !methods.iter().any(|m| m == apply) {
        return Err(err("E_PARAM", format!("optimize: apply must be \"best\", \"none\" or one of the methods being tried ({})", methods.join(", "))));
    }
    let max_dev = a.num("max_deviation_percent")?;
    let obvh = Bvh::build(&orig);
    let orep = s.report(name, false)?;
    let mut rows: Vec<Value> = Vec::new();
    let mut best: Option<(f64, String)> = None;
    for meth in &methods {
        let t0 = std::time::Instant::now();
        let cand = match remesh::run_method(&orig, meth, target) {
            Ok(c) if c.num_faces() > 0 => c,
            Ok(_) => {
                rows.push(json!({"method": meth, "failed": "produced no faces"}));
                continue;
            }
            Err(e) => {
                rows.push(json!({"method": meth, "failed": e}));
                continue;
            }
        };
        let mut row = remesh::evaluate(&orig, &obvh, &cand);
        let ct = cand.num_triangles();
        let dev = row["max_deviation_percent_of_size"].as_f64().unwrap_or(1e9);
        let mean = row["mean_deviation_percent_of_size"].as_f64().unwrap_or(1e9);
        let reached = ct as f64 <= target as f64 * 1.15;
        let closed_ok = !orep.watertight || row["watertight"] == json!(true);
        let clean = row["errors"].as_u64().unwrap_or(0) as usize <= orep.errors();
        let within = max_dev.map_or(true, |d| dev <= d);
        let mut why = Vec::new();
        if !reached {
            why.push("did not reach the target");
        }
        if !closed_ok {
            why.push("opened a closed mesh");
        }
        if !clean {
            why.push("introduced errors");
        }
        if !within {
            why.push("strays further than max_deviation_percent");
        }
        let vol = row["volume_change_percent"].as_f64().unwrap_or(0.0);
        let vol_why = format!("changed the volume by {:.0}% (it hollowed, thinned or dropped part of the shape; apply it by name only after a render)", vol);
        if orep.watertight && vol.abs() > 15.0 {
            why.push(vol_why.as_str());
        }
        let eligible = why.is_empty();
        // Lower is better: worst-case error dominates, average error breaks ties.
        let score = dev + mean * 0.5;
        if eligible && best.as_ref().map_or(true, |b| score < b.0) {
            best = Some((score, meth.clone()));
        }
        if let Some(o) = row.as_object_mut() {
            o.insert("method".into(), json!(meth));
            o.insert("reached_target".into(), json!(reached));
            o.insert("eligible".into(), json!(eligible));
            if !eligible {
                o.insert("not_eligible_because".into(), json!(why));
            }
            o.insert("milliseconds".into(), json!(t0.elapsed().as_millis() as u64));
            o.remove("errors");
        }
        rows.push(row);
    }
    let chosen = match apply {
        "none" => None,
        "best" => best.as_ref().map(|b| b.1.clone()),
        m => Some(m.to_string()),
    };
    let mut v = json!({
        "op": "optimize", "object": name, "triangles_before": tris, "target_triangles": target,
        "candidates": rows,
        "best": best.as_ref().map(|b| b.1.clone()),
        "how_to_read": "deviation is how far the candidate's surface strays from the original, as a percentage of the object's size (max is the worst spot, mean the average). Under about 0.5 max is hard to see. `best` is the eligible candidate with the least deviation",
    });
    match chosen {
        Some(m) => {
            let mark = s.mark();
            let on = match copy {
                Some(c) => {
                    s.exec(&json!({"op": "duplicate", "object": name, "name": c}))?;
                    c
                }
                None => name,
            };
            let r = match s.exec(&json!({"op": "decimate", "object": on, "target_triangles": target, "method": m})) {
                Ok(r) => r,
                Err(e) => {
                    s.rollback(mark);
                    return Err(e);
                }
            };
            v["applied"] = json!(m);
            v["applied_to"] = json!(on);
            v["result"] = r["result"].clone();
            v["note"] = json!(match copy {
                Some(c) => format!("'{name}' is untouched; the optimized version is the new object '{c}'. Look at both with `render`, measure them with {{\"op\":\"compare\",\"object\":\"{c}\",\"to\":\"{name}\"}}, then `delete` the one you do not want"),
                None => "applied as a `decimate` step, so one `undo` takes it back".to_string(),
            });
        }
        None => {
            v["applied"] = Value::Null;
            v["note"] = json!(if apply == "none" {
                "nothing was changed: this is a report for you to decide from. To take one, run optimize again with \"apply\":\"best\" or a method name. Add \"as\":\"<new name>\" to keep the original and get the optimized version as a second object"
            } else {
                "no candidate met the conditions, so nothing was changed. Raise the target, relax max_deviation_percent, or apply one by name"
            });
        }
    }
    Ok(v)
}

pub fn op_compare(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let m = s.mesh(name)?;
    let (other, label): (std::sync::Arc<Mesh>, String) = match (a.str("to")?, a.str("checkpoint")?) {
        (Some(t), None) => {
            let i = s.scene.index(t).ok_or_else(|| s.not_found(t))?;
            (s.scene.objects[i].1.mesh.clone(), format!("object '{t}'"))
        }
        (to, Some(c)) => {
            let sc = &s.checkpoints.iter().find(|x| x.0 == c).ok_or_else(|| err("E_NOT_FOUND", format!("compare: no checkpoint named '{c}'")).hint(format!("checkpoints: {}", s.checkpoints.iter().map(|c| c.0.clone()).collect::<Vec<_>>().join(", "))))?.1;
            let on = to.unwrap_or(name);
            let i = sc.index(on).ok_or_else(|| err("E_NOT_FOUND", format!("compare: checkpoint '{c}' has no object named '{on}'")))?;
            (sc.objects[i].1.mesh.clone(), format!("'{on}' at checkpoint '{c}'"))
        }
        (None, None) => return Err(err("E_MISSING_PARAM", "compare: give 'to' (another object) or 'checkpoint' (an earlier state of this object)")),
    };
    if m.num_faces() == 0 || other.num_faces() == 0 {
        return Err(err("E_GEOMETRY", "compare: both objects need faces"));
    }
    let samples = a.int_or("samples", 6000)?.clamp(500, 200_000) as usize;
    let mut v = remesh::compare(&other, &Bvh::build(&other), m, samples);
    v["op"] = json!("compare");
    v["object"] = json!(name);
    v["against"] = json!(label);
    v["triangles"] = json!({"object": m.num_triangles(), "against": other.num_triangles()});
    let d = v["max_deviation_percent_of_size"].as_f64().unwrap_or(0.0);
    let outward = v["max_deviation_by_direction"]["result_to_original"].as_f64().unwrap_or(0.0) / m.diag().max(1e-300) * 100.0;
    let d = if v.get("note").is_some() { outward } else { d };
    v["verdict"] = json!(if d < 0.01 { "same surface" } else if d < 0.5 { "visually the same" } else if d < 2.0 { "small visible differences" } else { "clearly different" });
    Ok(v)
}

// ------------------------------------------------------------------ section

pub fn op_section(s: &mut Session, a: &Args) -> R {
    let names = object_list(s, a)?;
    let mut amap = a.map.clone();
    if !a.has("plane") {
        // Allow axis/at directly on the operation.
        let mut p = Map::new();
        for k in ["axis", "at", "normal", "point"] {
            if let Some(v) = a.get(k) {
                p.insert(k.into(), v.clone());
            }
        }
        amap.insert("plane".into(), Value::Object(p));
    }
    let a2 = Args { op: a.op, map: &amap };
    let (point, normal) = parse_section(&a2, "plane")?.ok_or_else(|| err("E_MISSING_PARAM", "section: give 'axis' and 'at', or 'normal' and 'point'"))?;
    let (bu, bv) = {
        let up = if normal.z.abs() > 0.9 { V3::Y } else { V3::Z };
        let u = up.cross(normal).normalize();
        (u, normal.cross(u))
    };
    let mut per = Vec::new();
    for n in &names {
        let m = s.mesh(n)?;
        let (tris, _) = m.triangulate();
        let mut segs: Vec<(V3, V3)> = Vec::new();
        for t in &tris {
            let p = [m.positions[t[0] as usize], m.positions[t[1] as usize], m.positions[t[2] as usize]];
            let d = [(p[0] - point).dot(normal), (p[1] - point).dot(normal), (p[2] - point).dot(normal)];
            let mut pts = Vec::new();
            for i in 0..3 {
                let j = (i + 1) % 3;
                if (d[i] < 0.0) != (d[j] < 0.0) {
                    pts.push(p[i] + (p[j] - p[i]) * (d[i] / (d[i] - d[j])));
                }
            }
            if pts.len() == 2 {
                // Orient the segment so solid material is on its left seen along -normal.
                let tn = (p[1] - p[0]).cross(p[2] - p[0]);
                let dir = normal.cross(tn);
                segs.push(if (pts[1] - pts[0]).dot(dir) >= 0.0 { (pts[0], pts[1]) } else { (pts[1], pts[0]) });
            }
        }
        if segs.is_empty() {
            per.push(json!({"object": n, "cut": false}));
            continue;
        }
        let (mut area2, mut perim) = (0.0, 0.0);
        let (mut lo, mut hi) = (V3::splat(f64::INFINITY), V3::splat(f64::NEG_INFINITY));
        let (mut ulo, mut uhi, mut vlo, mut vhi) = (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
        for (p, q) in &segs {
            let (pu, pv, qu, qv) = ((*p - point).dot(bu), (*p - point).dot(bv), (*q - point).dot(bu), (*q - point).dot(bv));
            area2 += pu * qv - qu * pv;
            perim += (*q - *p).length();
            lo = lo.min(*p).min(*q);
            hi = hi.max(*p).max(*q);
            ulo = ulo.min(pu).min(qu);
            uhi = uhi.max(pu).max(qu);
            vlo = vlo.min(pv).min(qv);
            vhi = vhi.max(pv).max(qv);
        }
        // Count outlines by joining segment ends.
        let eps = m.diag() * 1e-7 + 1e-12;
        let mut ids: std::collections::HashMap<[i64; 3], u32> = Default::default();
        let mut key = |p: V3| {
            let k = [(p.x / eps / 4.0).round() as i64, (p.y / eps / 4.0).round() as i64, (p.z / eps / 4.0).round() as i64];
            let n = ids.len() as u32;
            *ids.entry(k).or_insert(n)
        };
        let ends: Vec<(u32, u32)> = segs.iter().map(|(p, q)| (key(*p), key(*q))).collect();
        let mut dsu = Dsu::new(ids.len());
        for (x, y) in &ends {
            dsu.union(*x, *y);
        }
        let loops: std::collections::HashSet<u32> = ends.iter().map(|e| dsu.find(e.0)).collect();
        per.push(json!({
            "object": n, "cut": true,
            "area": r6(area2.abs() * 0.5),
            "perimeter": r6(perim),
            "outlines": loops.len(),
            "width": r6(uhi - ulo), "height": r6(vhi - vlo),
            "min": v3json(lo), "max": v3json(hi),
        }));
    }
    let mut v = json!({
        "op": "section", "plane": {"point": v3json(point), "normal": v3json(normal)}, "objects": per,
        "note": "area is solid material in the plane (holes subtract; exact for closed meshes). outlines counts separate loops: 2 for a hollow tube, 1 for a solid bar. width and height are measured in the plane",
    });
    if a.bool_or("render", true)? {
        let objs = plain_objects(s, &names)?;
        let opts = RenderOpts { views: vec![view_along(normal), View::Iso], size: a.int_or("size", 512)?.clamp(64, 2048), section: Some((point, normal)), dimensions: true, issues: false, ..Default::default() };
        let img = render::render(&objs, &opts);
        drop(objs);
        let (path, bytes) = write_png(s, a, &img)?;
        v["path"] = json!(path);
        v["bytes"] = json!(bytes);
        v["legend"] = json!("left: looking straight at the cut, with the cut's width and height; right: iso. Hatched orange is solid material in the plane");
    }
    Ok(v)
}

// ------------------------------------------------------------------ variants

pub fn op_variants(s: &mut Session, a: &Args) -> R {
    let bad_ops = || err("E_PARAM", "variants: 'ops' must be a non-empty list of operations");
    let ops = a.get("ops").and_then(|v| v.as_array()).filter(|l| !l.is_empty()).ok_or_else(bad_ops)?;
    let vary = a.get("vary").and_then(|v| v.as_object()).filter(|o| !o.is_empty()).ok_or_else(|| err("E_PARAM", "variants: 'vary' must be an object such as {\"r\": [0.2, 0.3, 0.4]}"))?;
    // Either one list (one variant per value) or several lists of equal length (zipped),
    // unless `combine` asks for every combination.
    let mut keys = Vec::new();
    let mut lists: Vec<&Vec<Value>> = Vec::new();
    for (k, v) in vary {
        let l = v.as_array().filter(|l| !l.is_empty()).ok_or_else(|| err("E_PARAM", format!("variants: vary.{k} must be a non-empty list of values")))?;
        keys.push(k.trim_start_matches('$').to_string());
        lists.push(l);
    }
    let combine = a.bool_or("combine", false)?;
    let mut sets: Vec<Map<String, Value>> = Vec::new();
    if combine {
        let total: usize = lists.iter().map(|l| l.len()).product();
        for i in 0..total {
            let (mut n, mut m) = (i, Map::new());
            for (k, l) in keys.iter().zip(&lists) {
                m.insert(k.clone(), l[n % l.len()].clone());
                n /= l.len();
            }
            sets.push(m);
        }
    } else {
        let len = lists[0].len();
        if lists.iter().any(|l| l.len() != len) {
            return Err(err("E_PARAM", "variants: the lists in 'vary' have different lengths").hint("give lists of equal length (variant i takes the i-th value of each), or pass \"combine\": true to try every combination"));
        }
        for i in 0..len {
            sets.push(keys.iter().zip(&lists).map(|(k, l)| (k.clone(), l[i].clone())).collect());
        }
    }
    if sets.len() > 16 {
        return Err(err("E_PARAM", format!("variants: {} variants is too many to compare at a glance; the limit is 16", sets.len())));
    }
    let views = parse_views(a)?.unwrap_or(vec![View::Iso]);
    if views.len() > 4 {
        return Err(err("E_PARAM", "variants: at most 4 views per variant"));
    }
    let size = a.int_or("size", 320)?.clamp(96, 1024);
    // Names and NAME* patterns, matched against each variant's own scene: the objects usually do not exist yet.
    let only: Option<Vec<String>> = a.strings("objects")?.or(a.str("object")?.map(|o| vec![o.to_string()]));
    let wanted = |n: &str| only.as_ref().map_or(true, |l| l.iter().any(|g| g == n || g.strip_suffix('*').map_or(false, |p| n.starts_with(p))));
    let keep = match a.get("keep") {
        None => None,
        Some(k) => Some(k.as_u64().ok_or_else(|| err("E_PARAM", "variants: keep must be a variant number"))?),
    };
    // First pass: run each variant, keep its scene, roll back.
    let mut scenes = Vec::new();
    let mut rows = Vec::new();
    for (i, vars) in sets.iter().enumerate() {
        let mark = s.mark();
        let mut failed: Option<Value> = None;
        let mut last_obj: Option<String> = None;
        let mut ref_match: Option<Value> = None;
        for (oi, op) in ops.iter().enumerate() {
            let op = guide::substitute(op, vars).map_err(|e| err("E_PARAM", format!("variants: {e}")))?;
            match s.exec(&op) {
                Ok(r) => {
                    if let Some(o) = r.get("object").and_then(|o| o.as_str()) {
                        last_obj = Some(o.to_string());
                    }
                    // A `reference` among the ops gives each variant its match score: the way to pick a seed.
                    if let Some(m) = r.get("match").filter(|_| op.get("op").and_then(|o| o.as_str()) == Some("reference")) {
                        ref_match = Some(m.clone());
                    }
                }
                Err(e) => {
                    failed = Some(json!({"failed_index": oi, "error": e.to_json()}));
                    break;
                }
            }
        }
        let mut row = json!({"variant": i + 1, "values": vars});
        match failed {
            Some(f) => {
                row["ok"] = json!(false);
                row["failure"] = f;
                scenes.push(None);
            }
            None => {
                row["ok"] = json!(true);
                if let Some(m) = &ref_match {
                    row["reference_match"] = m.clone();
                }
                // The whole variant's cost: every object the ops made or `objects` names, not only the first.
                row["triangles_total"] = json!(s.scene.objects.iter().filter(|(n, _)| wanted(n)).map(|(_, o)| o.mesh.num_triangles()).sum::<usize>());
                let first = if only.is_some() { s.scene.objects.iter().map(|(n, _)| n.clone()).find(|n| wanted(n)) } else { None };
                if let Some(o) = first.as_ref().or(last_obj.as_ref()) {
                    row["object"] = json!(o);
                    row["result"] = s.brief(o);
                    if let Some((_, spec)) = s.scene.specs.iter().find(|(n, _)| n == o) {
                        let checks = guide::spec_eval(s, o, spec, true);
                        row["spec_failing"] = json!(checks.iter().filter(|c| c["pass"] == json!(false)).map(|c| c["check"].clone()).collect::<Vec<_>>());
                    }
                }
                scenes.push(Some(s.scene.clone()));
            }
        }
        rows.push(row);
        s.rollback(mark);
    }
    if let Some(k) = keep {
        if k == 0 || k as usize > sets.len() {
            return Err(err("E_PARAM", format!("variants: keep must be a variant number from 1 to {}", sets.len())));
        }
        if scenes[k as usize - 1].is_none() {
            return Err(err("E_PARAM", format!("variants: variant {k} failed, so it cannot be kept")));
        }
        for op in ops {
            let op = guide::substitute(op, &sets[k as usize - 1]).map_err(|e| err("E_PARAM", format!("variants: {e}")))?;
            s.exec(&op)?;
        }
    }
    // Shared framing so sizes compare across the sheet.
    let mut frame: Option<(V3, V3)> = None;
    for sc in scenes.iter().flatten() {
        for (n, o) in &sc.objects {
            if wanted(n) {
                if let Some((lo, hi)) = o.mesh.bbox() {
                    frame = Some(frame.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))));
                }
            }
        }
    }
    let mut cells = Vec::new();
    for (i, sc) in scenes.iter().enumerate() {
        let label = sets[i].iter().map(|(k, v)| format!("{k}={}", v.to_string().trim_matches('"'))).collect::<Vec<_>>().join(" ");
        let label = format!("{} {}", i + 1, label);
        match sc {
            Some(sc) => {
                let objs: Vec<RenderObject> = sc
                    .objects
                    .iter()
                    .enumerate()
                    .filter(|(_, (n, _))| wanted(n))
                    .map(|(j, (_, o))| RenderObject { mesh: &o.mesh, color: sc.color_of(j), flagged_edges: &[], flagged_faces: &[], shade: o.shade, face_colors: None, mat: Some(&o.mat), tint: o.mat.tint })
                    .collect();
                let opts = RenderOpts { views: views.clone(), size, frame, labels: views.len() > 1, axes: false, issues: false, ..Default::default() };
                cells.push((render::render(&objs, &opts), label));
            }
            None => {
                let mut img = render::Image::new(size, size, [70, 40, 40]);
                img.text(10, 10, "FAILED", 2, [255, 200, 200]);
                cells.push((img, label));
            }
        }
    }
    let cols = (cells.len() as f64).sqrt().ceil() as usize;
    let sheet = render::compose(&cells, cols);
    let (path, bytes) = write_png(s, a, &sheet)?;
    Ok(json!({
        "op": "variants", "path": path, "width": sheet.width, "height": sheet.height, "bytes": bytes,
        "variants": rows,
        "kept": keep,
        "legend": "one cell per variant in reading order, numbered, all drawn at the same scale",
        "note": if keep.is_some() { "the kept variant's operations are applied and can be undone" } else { "the scene is unchanged. Re-run with \"keep\": N to apply variant N, or run its operations yourself" },
    }))
}

// ------------------------------------------------------------------ spec, check, review, guide

pub fn op_spec(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    s.mesh(name)?;
    if a.bool_or("clear", false)? {
        s.scene.specs.retain(|(n, _)| n != name);
        return Ok(json!({"op": "spec", "object": name, "cleared": true}));
    }
    let mut spec = Map::new();
    for k in guide::SPEC_KEYS {
        if let Some(v) = a.get(k) {
            spec.insert(k.to_string(), v.clone());
        }
    }
    if spec.keys().all(|k| k == "tolerance") {
        return Err(err("E_MISSING_PARAM", "spec: give at least one check").hint(format!("checks: {}", guide::SPEC_KEYS.join(", "))));
    }
    if let Some(mr) = spec.get("matches_reference") {
        if mr.get("image").and_then(|v| v.as_str()).is_none() {
            return Err(err("E_PARAM", "spec: matches_reference needs {\"image\": path, \"view\": \"front\", \"min\": 0.85}"));
        }
    }
    let spec = Value::Object(spec);
    s.scene.specs.retain(|(n, _)| n != name);
    s.scene.specs.push((name.to_string(), spec.clone()));
    let checks = guide::spec_eval(s, name, &spec, false);
    let failing = checks.iter().filter(|c| c["pass"] == json!(false)).count();
    Ok(json!({"op": "spec", "object": name, "checks": checks, "passing": checks.len() - failing, "failing": failing,
        "note": "saved. Every later change to this object reports its spec status; `check` runs the full set"}))
}

pub fn op_check(s: &mut Session, a: &Args) -> R {
    let only = a.str("object")?;
    if s.scene.specs.is_empty() {
        return Err(err("E_NOT_FOUND", "check: no spec has been set").hint("set one with {\"op\":\"spec\",\"object\":...,\"watertight\":true,\"max_triangles\":5000,...}"));
    }
    let mut out = Vec::new();
    let (mut pass, mut fail) = (0, 0);
    for (n, spec) in s.scene.specs.iter().filter(|(n, _)| only.map_or(true, |o| o == n)) {
        let checks = guide::spec_eval(s, n, spec, false);
        let f = checks.iter().filter(|c| c["pass"] == json!(false)).count();
        fail += f;
        pass += checks.len() - f;
        out.push(json!({"object": n, "passing": checks.len() - f, "failing": f, "checks": checks}));
    }
    if out.is_empty() {
        return Err(err("E_NOT_FOUND", format!("check: '{}' has no spec", only.unwrap_or(""))));
    }
    Ok(json!({"op": "check", "verdict": if fail == 0 { "pass" } else { "fail" }, "passing": pass, "failing": fail, "objects": out}))
}

pub fn op_review(s: &mut Session, _a: &Args) -> R {
    Ok(guide::review(s))
}

pub fn op_guide(s: &mut Session, a: &Args) -> R {
    if let Some(l) = a.strings("topic")?.filter(|l| l.len() > 1) {
        let mut out = Vec::new();
        for t in l {
            let mut m = serde_json::Map::new();
            m.insert("topic".into(), json!(t));
            out.push(op_guide(s, &Args { op: a.op, map: &m })?);
        }
        return Ok(json!({"topics": out}));
    }
    let one = a.strings("topic")?.and_then(|l| l.into_iter().next());
    match one.as_deref() {
        None => Ok(json!({
            "topics": guide::TOPICS.iter().map(|t| json!({"topic": t.0, "about": t.1})).collect::<Vec<_>>(),
            "start_here": guide::playbook("start"),
        })),
        Some(t) => guide::playbook(t).ok_or_else(|| {
            let names: Vec<&str> = guide::TOPICS.iter().map(|t| t.0).collect();
            let mut e = err("E_PARAM", format!("guide: unknown topic '{t}'"));
            e.hint = Some(match crate::session::closest(t, names.iter().copied()) {
                Some(c) => format!("did you mean '{c}'? Topics: {}", names.join(", ")),
                None => format!("topics: {}", names.join(", ")),
            });
            e
        }),
    }
}

// ------------------------------------------------------------------ checkpoints

pub fn op_checkpoint(s: &mut Session, a: &Args) -> R {
    let name = a.str_req("name")?.to_string();
    let scene = s.scene.clone();
    let replaced = match s.checkpoints.iter_mut().find(|c| c.0 == name) {
        Some(c) => {
            c.1 = scene;
            true
        }
        None => {
            s.checkpoints.push((name.clone(), scene));
            false
        }
    };
    Ok(json!({"op": "checkpoint", "name": name, "replaced": replaced, "objects": s.scene.names(), "checkpoints": s.checkpoints.iter().map(|c| c.0.clone()).collect::<Vec<_>>()}))
}

pub fn op_restore(s: &mut Session, a: &Args) -> R {
    let name = a.str_req("name")?;
    let sc = s.checkpoints.iter().find(|c| c.0 == name).map(|c| c.1.clone()).ok_or_else(|| {
        let names: Vec<String> = s.checkpoints.iter().map(|c| c.0.clone()).collect();
        err("E_NOT_FOUND", format!("restore: no checkpoint named '{name}'")).hint(if names.is_empty() { "no checkpoints exist; make one with `checkpoint`".to_string() } else { format!("checkpoints: {}", names.join(", ")) })
    })?;
    s.scene = sc;
    Ok(json!({"op": "restore", "name": name, "objects": s.scene.names(), "note": "the scene is back at the checkpoint; this restore can itself be undone"}))
}

// ------------------------------------------------------------------ recipes

fn recipe_dir(s: &Session) -> std::path::PathBuf {
    s.base_dir.join("kiln_recipes")
}

fn recipe_name(a: &Args) -> Result<String, KilnError> {
    let n = a.str_req("name")?;
    if n.is_empty() || !n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(err("E_PARAM", "recipe names may only use letters, digits, _ and -"));
    }
    Ok(n.to_string())
}

pub fn op_recipe_save(s: &mut Session, a: &Args) -> R {
    let name = recipe_name(a)?;
    let ops = a.get("ops").and_then(|v| v.as_array()).filter(|l| !l.is_empty()).ok_or_else(|| err("E_PARAM", "recipe_save: 'ops' must be a non-empty list of operations"))?;
    let params = a.get("params").cloned().unwrap_or(json!({}));
    let pmap = params.as_object().ok_or_else(|| err("E_PARAM", "recipe_save: 'params' must be an object of names and default values, e.g. {\"width\": 1, \"legs\": 4}"))?;
    // Dry run with the defaults, so a recipe that cannot work is never saved.
    let mark = s.mark();
    let mut problem = None;
    for (i, op) in ops.iter().enumerate() {
        let r = guide::substitute(op, pmap).map_err(|e| err("E_PARAM", format!("recipe_save: operation {i}: {e}"))).and_then(|o| s.exec(&o));
        if let Err(e) = r {
            problem = Some((i, e));
            break;
        }
    }
    s.rollback(mark);
    if let Some((i, e)) = problem {
        return Err(err("E_RECIPE", format!("recipe_save: with the default parameters, operation {i} fails: {}", e.message)).hint("fix the operations or the defaults; nothing was saved"));
    }
    let doc = json!({"kiln_recipe": 1, "name": name, "description": a.str("description")?.unwrap_or(""), "params": params, "ops": ops});
    let dir = recipe_dir(s);
    std::fs::create_dir_all(&dir).map_err(|e| err("E_IO", format!("recipe_save: cannot create {}: {e}", dir.display())))?;
    let path = dir.join(format!("{name}.json"));
    std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap_or_default()).map_err(|e| err("E_IO", format!("recipe_save: cannot write {}: {e}", path.display())))?;
    Ok(json!({"op": "recipe_save", "name": name, "path": path.to_string_lossy(), "params": params, "operations": ops.len(),
        "note": "tested with the default parameters and saved; the scene is unchanged. Run it with {\"op\":\"recipe\",\"name\":...,\"args\":{...}}"}))
}

fn load_recipe(s: &Session, name: &str) -> Result<Value, KilnError> {
    let path = recipe_dir(s).join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).map_err(|_| {
        let known = list_recipes(s).iter().filter_map(|r| r["name"].as_str().map(String::from)).collect::<Vec<_>>();
        err("E_NOT_FOUND", format!("no recipe named '{name}'")).hint(if known.is_empty() { format!("no recipes in {}; save one with `recipe_save`", recipe_dir(s).display()) } else { format!("recipes: {}", known.join(", ")) })
    })?;
    serde_json::from_str(&text).map_err(|e| err("E_IO", format!("recipe '{name}' is not valid JSON: {e}")))
}

fn list_recipes(s: &Session) -> Vec<Value> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(recipe_dir(s)) {
        let mut files: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().map_or(false, |x| x == "json")).collect();
        files.sort();
        for p in files {
            if let Ok(v) = std::fs::read_to_string(&p).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string())) {
                out.push(json!({"name": v["name"], "description": v["description"], "params": v["params"], "operations": v["ops"].as_array().map_or(0, |a| a.len())}));
            }
        }
    }
    out
}

pub fn op_recipes(s: &mut Session, a: &Args) -> R {
    if let Some(n) = a.str("name")? {
        return load_recipe(s, n);
    }
    Ok(json!({"op": "recipes", "directory": recipe_dir(s).to_string_lossy(), "recipes": list_recipes(s)}))
}

pub fn op_recipe(s: &mut Session, a: &Args) -> R {
    let name = recipe_name(a)?;
    let doc = load_recipe(s, &name)?;
    let mut vars = doc["params"].as_object().cloned().unwrap_or_default();
    if let Some(args) = a.get("args") {
        let args = args.as_object().ok_or_else(|| err("E_PARAM", "recipe: 'args' must be an object of parameter values"))?;
        for (k, v) in args {
            if !vars.contains_key(k) {
                let known: Vec<&str> = vars.keys().map(|s| s.as_str()).collect();
                return Err(err("E_UNKNOWN_PARAM", format!("recipe '{name}' has no parameter '{k}'")).hint(format!("parameters: {}", known.join(", "))));
            }
            vars.insert(k.clone(), v.clone());
        }
    }
    let ops = doc["ops"].as_array().cloned().unwrap_or_default();
    let mark = s.mark();
    let mut results = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let r = guide::substitute(op, &vars).map_err(|e| err("E_PARAM", format!("recipe '{name}', operation {i}: {e}"))).and_then(|o| s.exec(&o));
        match r {
            Ok(v) => results.push(v),
            Err(e) => {
                s.rollback(mark);
                let mut out = err("E_RECIPE", format!("recipe '{name}' failed at operation {i}: {}", e.message));
                out.hint = Some(format!("{}nothing was applied", e.hint.map(|h| format!("{h}. ")).unwrap_or_default()));
                return Err(out);
            }
        }
    }
    Ok(json!({"op": "recipe", "name": name, "args": vars, "steps": results.len(), "results": results,
        "note": "each step is recorded as its own operation, so the project replays without the recipe file and `undo` steps back through them"}))
}

// ------------------------------------------------------------------ reference images

fn read_picture(s: &Session, op: &str, path: &str) -> Result<imgcmp::Picture, KilnError> {
    let p = s.resolve(path);
    let data = std::fs::read(&p).map_err(|e| err("E_IO", format!("{op}: cannot read {}: {e}", p.display())))?;
    let pic = imgcmp::load(&data).map_err(|e| err("E_IO", format!("{op}: {e}")))?;
    if pic.w < 8 || pic.h < 8 || pic.w * pic.h > 40_000_000 {
        return Err(err("E_IO", format!("{op}: the image is {}x{}; it must be at least 8x8 and at most 40 megapixels", pic.w, pic.h)));
    }
    Ok(pic)
}

pub fn op_reference_info(s: &mut Session, a: &Args) -> R {
    let pic = read_picture(s, a.op, a.str_req("image")?)?;
    let mask = imgcmp::mask(&pic, a.num_or("threshold", 40.0)?.clamp(1.0, 400.0));
    let mut v = imgcmp::describe(&pic, &mask, a.int_or("bands", 10)?.clamp(2, 40) as usize).map_err(|e| err("E_GEOMETRY", format!("reference_info: {e}")))?;
    v["op"] = json!("reference_info");
    let cut = mask.cut_edges();
    if !cut.is_empty() {
        v["cut_off"] = json!(format!("the subject runs into the {} edge of the picture, so it is probably cut off there: the true outline is longer on that side, and proportions and match scores from this picture are skewed by the missing part", cut.join(" and ")));
    }
    v["next"] = json!("`trace` turns this outline into a starting shape; `reference` compares a model against it");
    Ok(v)
}

/// Outline match between objects and a reference image from one view.
pub fn reference_match(s: &Session, image: &str, names: &[String], view: &str, threshold: f64) -> Result<(Value, render::Image), String> {
    let v = View::parse(view).ok_or(format!("unknown view '{view}'. Use front, back, left, right, top or bottom"))?;
    reference_match_view(s, image, names, v, threshold)
}

fn reference_match_view(s: &Session, image: &str, names: &[String], v: View, threshold: f64) -> Result<(Value, render::Image), String> {
    let pic = read_picture(s, "reference", image).map_err(|e| e.message)?;
    let rmask = imgcmp::mask(&pic, threshold);
    let objs = plain_objects(s, names).map_err(|e| e.message)?;
    let (bits, n) = render::silhouette(&objs, v, 640);
    let model = imgcmp::Mask { w: n, h: n, on: bits, method: "render" };
    imgcmp::compare(&pic, &rmask, &model, 10)
}

/// Find the camera angle from which the model's outline is closest to the picture's.
fn best_view(s: &Session, image: &str, names: &[String], threshold: f64) -> Result<(View, Vec<Value>), String> {
    let pic = read_picture(s, "reference", image).map_err(|e| e.message)?;
    let r = imgcmp::mask(&pic, threshold).crop().ok_or("no subject found in the reference image")?;
    let objs = plain_objects(s, names).map_err(|e| e.message)?;
    let r_ar = r.w as f64 / r.h.max(1) as f64;
    let score = |az: f64, el: f64| -> Option<f64> {
        let (bits, n) = render::silhouette(&objs, View::Custom { azimuth: az, elevation: el }, 128);
        let m = imgcmp::Mask { w: n, h: n, on: bits, method: "render" }.crop()?;
        let m_ar = m.w as f64 / m.h.max(1) as f64;
        let (mut both, mut any) = (0u32, 0u32);
        for j in 0..48 {
            for i in 0..48 {
                let (u, v) = ((i as f64 + 0.5) / 48.0, (j as f64 + 0.5) / 48.0);
                let (p, q) = (r.at(u, v), m.at(u, v));
                both += (p && q) as u32;
                any += (p || q) as u32;
            }
        }
        // Shape agreement after stretching both to a square, times how close the width-to-height ratios are.
        Some(both as f64 / any.max(1) as f64 * (m_ar / r_ar).min(r_ar / m_ar))
    };
    let mut all: Vec<(f64, f64, f64)> = Vec::new();
    for el in [0.0, 12.0, 24.0, 36.0] {
        for k in 0..24 {
            let az = k as f64 * 15.0 - 180.0;
            if let Some(sc) = score(az, el) {
                all.push((sc, az, el));
            }
        }
    }
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    let best = *all.first().ok_or("the model is not visible")?;
    let top: Vec<Value> = all.iter().take(4).map(|c| json!({"azimuth": c.1, "elevation": c.2, "score": (c.0 * 1000.0).round() / 1000.0})).collect();
    Ok((View::Custom { azimuth: best.1, elevation: best.2 }, top))
}

pub fn op_reference(s: &mut Session, a: &Args) -> R {
    let names = object_list(s, a)?;
    let threshold = a.num_or("threshold", 40.0)?.clamp(1.0, 400.0);
    let image = a.str_req("image")?;
    let e = |m: String| err("E_GEOMETRY", format!("reference: {m}"));
    let mut tried = None;
    let (view, label) = match a.get("view") {
        None => (View::Front, json!("front")),
        Some(v) if v.as_str() == Some("auto") => {
            let (bv, top) = best_view(s, image, &names, threshold).map_err(e)?;
            tried = Some(top);
            let l = match bv {
                View::Custom { azimuth, elevation } => json!({"azimuth": azimuth, "elevation": elevation}),
                _ => json!("front"),
            };
            (bv, l)
        }
        Some(v) if v.is_object() => match v.get("azimuth").and_then(|x| x.as_f64()) {
            Some(az) => (View::Custom { azimuth: az, elevation: v.get("elevation").and_then(|x| x.as_f64()).unwrap_or(20.0) }, v.clone()),
            None => return Err(err("E_PARAM", "reference: a custom view needs {\"azimuth\": degrees, \"elevation\": degrees}")),
        },
        Some(v) => {
            let name = v.as_str().unwrap_or("");
            (View::parse(name).ok_or_else(|| err("E_PARAM", format!("reference: unknown view '{name}'. Use front, back, left, right, top, bottom, \"auto\" or {{\"azimuth\": deg, \"elevation\": deg}}")))?, v.clone())
        }
    };
    let (mut v, img) = reference_match_view(s, image, &names, view, threshold).map_err(e)?;
    let (path, bytes) = write_png(s, a, &img)?;
    v["op"] = json!("reference");
    if let Ok(pic) = read_picture(s, a.op, a.str_req("image")?) {
        let mask = imgcmp::mask(&pic, a.num_or("threshold", 40.0)?.clamp(1.0, 400.0));
        let cut = mask.cut_edges();
        if !cut.is_empty() {
            v["cut_off"] = json!(format!("the subject runs into the {} edge of the picture, so it is probably cut off there: the true outline is longer on that side, and proportions and match scores from this picture are skewed by the missing part", cut.join(" and ")));
        }
    }
    v["objects"] = json!(names);
    v["view"] = label.clone();
    if let Some(t) = tried {
        v["closest_views"] = json!(t);
        v["use"] = json!(format!("this is the camera angle the picture was most likely drawn from. Render and compare from it: {{\"op\":\"render\",\"views\":[{label}],\"beside\":\"{image}\"}}. A low score at every angle means the proportions are off, not the angle. An outline cannot tell a view from its mirror image or from the opposite side: if the suggested angle shows the back of the model, use the listed angle that shows the side the picture shows."));
    }
    v["path"] = json!(path);
    v["bytes"] = json!(bytes);
    v["legend"] = json!("left: the reference with the model's outline in magenta. Right: green where both agree, red where the reference has material the model lacks, blue where the model has extra");
    v["note"] = json!("only outlines are compared, after fitting both to the same height. Position, scale, depth and surface detail are not judged");
    Ok(v)
}

pub fn op_trace(s: &mut Session, a: &Args) -> R {
    if a.str("mode")? == Some("inflate") || a.has("region") || a.bool_or("parts", false)? {
        if let Some(m) = a.str("mode")?.filter(|m| *m != "inflate") {
            return Err(err("E_PARAM", format!("trace: regions and parts are built in \"inflate\" mode, not \"{m}\"")));
        }
        return crate::handlers3::trace_inflate(s, a);
    }
    let pic = read_picture(s, a.op, a.str_req("image")?)?;
    let mask = imgcmp::mask(&pic, a.num_or("threshold", 40.0)?.clamp(1.0, 400.0));
    let height = a.pos("height", 1.0)?;
    let detail = a.num_or("detail", 0.008)?;
    let mode = a.str("mode")?.unwrap_or("prism");
    let e = |m: String| err("E_GEOMETRY", format!("trace: {m}")).hint("use an image with the subject on a plain or transparent background; adjust `threshold` if the background is uneven");
    match mode {
        "prism" => {
            let pts = imgcmp::outline(&mask, height, detail, a.int_or("max_points", 160)?.clamp(8, 2000) as usize).map_err(e)?;
            let depth = a.pos("depth", height * 0.2)?;
            let mut m = crate::primitives::prism(&pts, depth);
            // Stand the outline up: image up becomes +Z, thickness runs along Y.
            for p in &mut m.positions {
                *p = V3::new(p.x, depth * 0.5 - p.z, p.y);
            }
            let nf = m.num_faces();
            let mut sel = vec![false; nf];
            for f in 0..nf {
                sel[f] = m.face_normal(f).y < -0.99;
            }
            m.tag_faces(&sel, "front");
            for f in 0..nf {
                sel[f] = m.face_normal(f).y > 0.99;
            }
            m.tag_faces(&sel, "back");
            for f in 0..nf {
                sel[f] = m.face_normal(f).y.abs() <= 0.99;
            }
            m.tag_faces(&sel, "side");
            let mut v = create(s, a, "trace", m)?;
            v["mode"] = json!("prism");
            v["outline_points"] = json!(pts.len());
            v["outline"] = json!(pts.iter().map(|p| json!([p.0, p.1])).collect::<Vec<_>>());
            v["note"] = json!("the outline stands in the XZ plane (as seen in the front view) and is `depth` thick along Y. `outline` lists the traced [x, z] points: edit them and rebuild with `prism` if needed. Enclosed openings are not traced");
            Ok(v)
        }
        "lathe" => {
            let prof = imgcmp::lathe_profile(&mask, height, detail).map_err(e)?;
            let seg = a.int_or("segments", 24)?.clamp(3, 512);
            let m = crate::primitives::lathe(&prof, seg, 360.0, true, false);
            let mut v = create(s, a, "trace", m)?;
            v["mode"] = json!("lathe");
            v["profile_points"] = json!(prof.len());
            v["profile"] = json!(prof.iter().map(|p| json!([p.0, p.1])).collect::<Vec<_>>());
            v["note"] = json!("the profile is half the subject's width at each height, revolved around Z into a solid. `profile` lists the [radius, z] points: edit them and rebuild with `lathe`, for example to hollow it out");
            Ok(v)
        }
        o => Err(err("E_PARAM", format!("trace: mode must be \"prism\" (extrude the outline), \"lathe\" (revolve the profile) or \"inflate\" (puff the outline into a rounded solid), got \"{o}\""))),
    }
}

pub fn op_carve(s: &mut Session, a: &Args) -> R {
    let thr = a.num_or("threshold", 40.0)?.clamp(1.0, 400.0);
    let load = |key: &str| -> Result<Option<imgcmp::Mask>, KilnError> {
        match a.str(key)? {
            None => Ok(None),
            Some(p) => {
                let pic = read_picture(s, "carve", p)?;
                imgcmp::mask(&pic, thr).crop().map(Some).ok_or_else(|| err("E_GEOMETRY", format!("carve: no subject found in the {key} image")))
            }
        }
    };
    let (front, right, top) = (load("front")?, load("right")?, load("top")?);
    let given = [&front, &right, &top].iter().filter(|m| m.is_some()).count();
    if given < 2 {
        return Err(err("E_MISSING_PARAM", "carve: give at least two of 'front', 'right' and 'top' (image paths)").hint("with a single image use `trace`"));
    }
    let height = a.pos("height", 1.0)?;
    let aspect = |m: &imgcmp::Mask| m.w as f64 / m.h as f64;
    // Size along X, Y, Z from the views that show each pair of axes.
    let (sx, sy, sz);
    match (&front, &right, &top) {
        (Some(f), Some(r), _) => {
            sz = height;
            sx = aspect(f) * height;
            sy = aspect(r) * height;
        }
        (Some(f), None, Some(t)) => {
            sz = height;
            sx = aspect(f) * height;
            sy = sx / aspect(t);
        }
        (None, Some(r), Some(t)) => {
            sz = height;
            sy = aspect(r) * height;
            sx = sy * aspect(t);
        }
        _ => unreachable!(),
    }
    let res = a.int_or("resolution", 64)?.clamp(8, 200) as usize;
    let cell = sx.max(sy).max(sz) / res as f64;
    let n = [(sx / cell).ceil() as usize + 5, (sy / cell).ceil() as usize + 5, (sz / cell).ceil() as usize + 5];
    let origin = V3::new(-sx * 0.5, -sy * 0.5, 0.0) - V3::splat(cell * 2.0);
    let mut g = remesh::Grid::new(n, origin, cell);
    // Front looks along +Y (right is +X); right looks along -X (right is +Y); top looks down (right is +X, up is +Y).
    let inside = |p: V3| -> bool {
        let (u, v, w) = (p.x / sx + 0.5, p.y / sy + 0.5, p.z / sz);
        front.as_ref().map_or(true, |m| m.at(u, w)) && right.as_ref().map_or(true, |m| m.at(v, w)) && top.as_ref().map_or(true, |m| m.at(u, v))
    };
    for k in 0..n[2] {
        for j in 0..n[1] {
            for i in 0..n[0] {
                if inside(g.node(i, j, k)) {
                    let id = g.idx(i, j, k);
                    g.inside[id] = true;
                }
            }
        }
    }
    let mut m = remesh::surface_nets_with(&g, Some(&inside));
    if m.num_faces() == 0 {
        return Err(err("E_GEOMETRY", "carve: the silhouettes do not overlap, so nothing is left").hint("check that each image shows the same object from the stated side, upright"));
    }
    crate::ops::smooth(&mut m, a.int_or("smooth", 1)?.min(20), 0.5, false);
    let mut v = create(s, a, "carve", m)?;
    v["views_used"] = json!([("front", front.is_some()), ("right", right.is_some()), ("top", top.is_some())].iter().filter(|x| x.1).map(|x| x.0).collect::<Vec<_>>());
    v["estimated_size"] = v3json(V3::new(sx, sy, sz));
    v["note"] = json!("this is the largest solid that fits every silhouette. Hollows that no outline shows (a cup's inside, undercuts) stay filled: cut them with boolean difference. Check each view with `reference`, then refine or `optimize`");
    Ok(v)
}

/// Compact analysis used by callers that only need pass/fail numbers.
pub fn quick_report(m: &Mesh) -> analysis::Report {
    analysis::analyze(m, &analysis::Options { self_intersections: m.num_triangles() <= 30_000, max_samples: 0 })
}

#[allow(dead_code)]
fn _unused(_: Mode) -> String {
    hex([0.0; 3])
}
