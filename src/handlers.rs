//! The operation table: every operation an agent can call, with its parameters,
//! documentation and implementation. `ops()` is the single source of truth for
//! validation, `kiln ops`, the MCP tool descriptions and the reference page.

use crate::analysis::{self, v3json};
use crate::boolean::{self, BoolOp};
use crate::mesh::{Mesh, V3};
use crate::ops as mo;
use crate::primitives as prim;
use crate::render::{self, RenderObject, RenderOpts, View};
use crate::select::select_faces;
use crate::session::{opt, req, Args, KilnError, OpDef, Session, CREATE_PARAMS, P, R};
use glam::{DMat4, DQuat, EulerRot};
use serde_json::{json, Value};

const MAX_FACES: usize = 4_000_000;

fn err(code: &'static str, msg: impl Into<String>) -> KilnError {
    KilnError::new(code, msg)
}

fn guard(op: &str, faces: usize) -> Result<(), KilnError> {
    if faces > MAX_FACES {
        return Err(err("E_TOO_BIG", format!("{op} would produce about {faces} faces; the limit is {MAX_FACES}")).hint("lower the segment, level or count parameters"));
    }
    Ok(())
}

fn rot_matrix(deg: V3) -> DMat4 {
    DMat4::from_quat(DQuat::from_euler(EulerRot::ZYX, deg.z.to_radians(), deg.y.to_radians(), deg.x.to_radians()))
}

fn done(s: &Session, a: &Args, name: &str, extra: Value) -> R {
    let mut v = json!({"op": a.op, "object": name});
    if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
        for (k, val) in e {
            o.insert(k.clone(), val.clone());
        }
    }
    v["result"] = s.brief(name);
    Ok(v)
}

fn create(s: &mut Session, a: &Args, prefix: &str, mut mesh: Mesh) -> R {
    guard(a.op, mesh.num_faces())?;
    if let Some(r) = a.vec3("rotate")? {
        mesh.transform(&rot_matrix(r));
    }
    match a.str("anchor")? {
        None | Some("origin") => {}
        Some(mode @ ("bottom" | "center")) => {
            if let Some((lo, hi)) = mesh.bbox() {
                let c = (lo + hi) * 0.5;
                let shift = if mode == "bottom" { V3::new(c.x, c.y, lo.z) } else { c };
                for p in &mut mesh.positions {
                    *p -= shift;
                }
            }
        }
        Some(o) => return Err(err("E_PARAM", format!("{}: anchor must be \"origin\", \"bottom\" or \"center\", got \"{o}\"", a.op))),
    }
    if let Some(t) = a.vec3("at")? {
        for p in &mut mesh.positions {
            *p += t;
        }
    }
    let name = s.add(a.str("name")?, prefix, mesh, a.color("color")?, a.bool_or("replace", false)?)?;
    done(s, a, &name, json!({}))
}

/// Resolve the `faces` parameter. Fails loudly when nothing matches.
fn faces(s: &Session, a: &Args, name: &str) -> Result<Vec<bool>, KilnError> {
    let m = s.mesh(name)?;
    let q = a.get("faces").cloned().unwrap_or(json!("all"));
    let sel = select_faces(m, &q).map_err(|e| err("E_SELECTION", format!("{}: {e}", a.op)))?;
    if !sel.iter().any(|b| *b) {
        return Err(err("E_SELECTION_EMPTY", format!("{}: the selection {q} matched 0 of {} faces", a.op, m.num_faces()))
            .hint(format!("faces by direction on '{name}': {}. Call `faces` to list them", direction_histogram(m))));
    }
    Ok(sel)
}

fn direction_histogram(m: &Mesh) -> String {
    let dirs = [("+x", V3::X), ("-x", -V3::X), ("+y", V3::Y), ("-y", -V3::Y), ("+z", V3::Z), ("-z", -V3::Z)];
    let mut counts = [0usize; 7];
    for f in 0..m.num_faces() {
        let n = m.face_normal(f);
        match dirs.iter().position(|(_, d)| n.dot(*d) >= 0.7071) {
            Some(i) => counts[i] += 1,
            None => counts[6] += 1,
        }
    }
    let mut parts: Vec<String> = dirs.iter().enumerate().filter(|(i, _)| counts[*i] > 0).map(|(i, (n, _))| format!("{n}: {}", counts[i])).collect();
    if counts[6] > 0 {
        parts.push(format!("diagonal: {}", counts[6]));
    }
    parts.join(", ")
}

fn object_name<'a>(a: &Args<'a>) -> Result<&'a str, KilnError> {
    a.str_req("object")
}

// ------------------------------------------------------------------ create

fn op_box(s: &mut Session, a: &Args) -> R {
    let size = a.vec3_or_scalar("size")?.unwrap_or(V3::ONE);
    if size.min_element() <= 0.0 {
        return Err(err("E_PARAM", "box: every size component must be greater than 0"));
    }
    let seg = a.vec3_or_scalar("segments")?.unwrap_or(V3::ONE);
    let sg = [seg.x.max(1.0) as u32, seg.y.max(1.0) as u32, seg.z.max(1.0) as u32];
    guard("box", 2 * (sg[0] * sg[1] + sg[1] * sg[2] + sg[0] * sg[2]) as usize)?;
    create(s, a, "box", prim::cuboid(size, sg))
}
fn op_plane(s: &mut Session, a: &Args) -> R {
    let size = a.get("size").map(|v| v.as_f64().map(|f| (f, f)).or_else(|| v.as_array().filter(|x| x.len() == 2).and_then(|x| Some((x[0].as_f64()?, x[1].as_f64()?)))));
    let (sx, sy) = match size {
        None => (1.0, 1.0),
        Some(Some(v)) if v.0 > 0.0 && v.1 > 0.0 => v,
        _ => return Err(err("E_PARAM", "plane: size must be a positive number or [x, y]")),
    };
    let seg = a.int_or("segments", 1)?.max(1);
    guard("plane", (seg * seg) as usize)?;
    create(s, a, "plane", prim::plane(sx, sy, seg, seg))
}
fn op_sphere(s: &mut Session, a: &Args) -> R {
    let (r, seg) = (a.pos("radius", 0.5)?, a.int_or("segments", 32)?.clamp(3, 1024));
    let rings = a.int_or("rings", seg / 2)?.clamp(2, 1024);
    create(s, a, "sphere", prim::uv_sphere(r, seg, rings))
}
fn op_icosphere(s: &mut Session, a: &Args) -> R {
    create(s, a, "icosphere", prim::icosphere(a.pos("radius", 0.5)?, a.int_or("subdivisions", 2)?.min(6)))
}
fn op_cylinder(s: &mut Session, a: &Args) -> R {
    let r = a.pos("radius", 0.5)?;
    let m = prim::frustum(r, r, a.pos("height", 1.0)?, a.int_or("segments", 32)?.clamp(3, 2048), a.bool_or("caps", true)?);
    create(s, a, "cylinder", m)
}
fn op_cone(s: &mut Session, a: &Args) -> R {
    let (r1, r2) = (a.num_or("radius", 0.5)?, a.num_or("top_radius", 0.0)?);
    if r1 < 0.0 || r2 < 0.0 || (r1 <= 0.0 && r2 <= 0.0) {
        return Err(err("E_PARAM", "cone: radius and top_radius must be non-negative and not both zero"));
    }
    let m = prim::frustum(r1, r2, a.pos("height", 1.0)?, a.int_or("segments", 32)?.clamp(3, 2048), a.bool_or("caps", true)?);
    create(s, a, "cone", m)
}
fn op_torus(s: &mut Session, a: &Args) -> R {
    let (maj, min) = (a.pos("radius", 0.5)?, a.pos("tube_radius", 0.15)?);
    if min >= maj {
        return Err(err("E_PARAM", "torus: tube_radius must be smaller than radius, or the ring intersects itself"));
    }
    create(s, a, "torus", prim::torus(maj, min, a.int_or("segments", 48)?.clamp(3, 1024), a.int_or("tube_segments", 16)?.clamp(3, 512)))
}
fn op_capsule(s: &mut Session, a: &Args) -> R {
    let m = prim::capsule(a.pos("radius", 0.25)?, a.pos("height", 1.0)?, a.int_or("segments", 24)?.clamp(3, 512), a.int_or("rings", 8)?.clamp(1, 128));
    create(s, a, "capsule", m)
}

fn points2(a: &Args, key: &str) -> Result<Vec<(f64, f64)>, KilnError> {
    let bad = || err("E_PARAM", format!("{}: '{key}' must be a list of [a, b] number pairs", a.op));
    let list = a.get(key).and_then(|v| v.as_array()).ok_or_else(bad)?;
    list.iter().map(|p| p.as_array().filter(|x| x.len() == 2).and_then(|x| Some((x[0].as_f64()?, x[1].as_f64()?))).ok_or_else(bad)).collect()
}
fn points3(a: &Args, key: &str) -> Result<Vec<V3>, KilnError> {
    let bad = || err("E_PARAM", format!("{}: '{key}' must be a list of [x, y, z] points", a.op));
    let list = a.get(key).and_then(|v| v.as_array()).ok_or_else(bad)?;
    list.iter().map(|p| crate::session::parse_vec3(p).ok_or_else(bad)).collect()
}

fn op_prism(s: &mut Session, a: &Args) -> R {
    let mut pts = points2(a, "points")?;
    pts.dedup();
    if pts.len() > 1 && pts[0] == pts[pts.len() - 1] {
        pts.pop();
    }
    if pts.len() < 3 {
        return Err(err("E_PARAM", "prism: points needs at least 3 distinct [x, y] corners"));
    }
    for i in 0..pts.len() {
        for j in i + 2..pts.len() {
            if i == 0 && j == pts.len() - 1 {
                continue;
            }
            let (p1, p2, p3, p4) = (pts[i], pts[(i + 1) % pts.len()], pts[j], pts[(j + 1) % pts.len()]);
            let d = |a: (f64, f64), b: (f64, f64), c: (f64, f64)| (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
            if d(p1, p2, p3) * d(p1, p2, p4) < 0.0 && d(p3, p4, p1) * d(p3, p4, p2) < 0.0 {
                return Err(err("E_GEOMETRY", format!("prism: the outline crosses itself (edge {i} crosses edge {j})")).hint("list the corners in order around the shape"));
            }
        }
    }
    let h = a.num_or("height", 1.0)?;
    if h == 0.0 {
        return Err(err("E_PARAM", "prism: height must not be 0"));
    }
    create(s, a, "prism", prim::prism(&pts, h))
}
fn op_lathe(s: &mut Session, a: &Args) -> R {
    let pts = points2(a, "profile")?;
    if pts.len() < 2 {
        return Err(err("E_PARAM", "lathe: profile needs at least 2 [radius, z] points"));
    }
    if pts.iter().any(|p| p.0 < 0.0) {
        return Err(err("E_PARAM", "lathe: profile radii must not be negative"));
    }
    let seg = a.int_or("segments", 32)?.clamp(3, 2048);
    guard("lathe", pts.len() * seg as usize)?;
    let closed = a.bool_or("closed", false)?;
    if closed && pts.len() < 3 {
        return Err(err("E_PARAM", "lathe: a closed profile needs at least 3 points"));
    }
    create(s, a, "lathe", prim::lathe(&pts, seg, a.num_or("angle", 360.0)?, a.bool_or("caps", true)?, closed))
}
fn op_tube(s: &mut Session, a: &Args) -> R {
    let mut path = points3(a, "path")?;
    path.dedup();
    if path.len() < 2 {
        return Err(err("E_PARAM", "tube: path needs at least 2 distinct points"));
    }
    let smooth = a.int_or("smooth", 0)?.min(5);
    let closed = a.bool_or("closed", false)?;
    for _ in 0..smooth {
        // Chaikin corner cutting rounds the path.
        let n = path.len();
        let mut next = Vec::with_capacity(n * 2);
        if !closed {
            next.push(path[0]);
        }
        let segs = if closed { n } else { n - 1 };
        for i in 0..segs {
            let (p, q) = (path[i], path[(i + 1) % n]);
            next.push(p.lerp(q, 0.25));
            next.push(p.lerp(q, 0.75));
        }
        if !closed {
            next.push(path[n - 1]);
        }
        path = next;
    }
    let seg = a.int_or("segments", 16)?.clamp(3, 512);
    guard("tube", path.len() * seg as usize)?;
    create(s, a, "tube", prim::tube(&path, a.pos("radius", 0.1)?, seg, closed, a.bool_or("caps", true)?))
}
fn op_mesh(s: &mut Session, a: &Args) -> R {
    let verts = points3(a, "vertices")?;
    let bad = || err("E_PARAM", "mesh: 'faces' must be a list of vertex index lists, each with 3 or more entries");
    let mut m = Mesh::with_positions(verts);
    for (i, f) in a.get("faces").and_then(|v| v.as_array()).ok_or_else(bad)?.iter().enumerate() {
        let idx: Vec<u32> = f.as_array().ok_or_else(bad)?.iter().map(|v| v.as_u64().map(|u| u as u32)).collect::<Option<_>>().ok_or_else(bad)?;
        if idx.len() < 3 {
            return Err(bad());
        }
        if let Some(b) = idx.iter().find(|&&v| v as usize >= m.num_verts()) {
            return Err(err("E_PARAM", format!("mesh: face {i} uses vertex {b}, but there are only {} vertices (indices start at 0)", m.num_verts())));
        }
        m.push_face(&idx);
    }
    create(s, a, "mesh", m)
}
fn op_hull(s: &mut Session, a: &Args) -> R {
    let mut pts = if a.has("points") { points3(a, "points")? } else { vec![] };
    for n in a.strings("objects")?.unwrap_or_default() {
        pts.extend_from_slice(&s.mesh(&n)?.positions);
    }
    if pts.len() < 4 {
        return Err(err("E_PARAM", "hull: give at least 4 points via 'points' and/or 'objects'"));
    }
    let m = boolean::convex_hull(&pts).map_err(|e| err("E_GEOMETRY", e))?;
    create(s, a, "hull", mo::merge_coplanar(&m, 0.5))
}

// ------------------------------------------------------------------ object

fn op_transform(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let (lo, hi) = s.mesh(name)?.bbox().ok_or_else(|| err("E_GEOMETRY", "transform: the object has no vertices"))?;
    let pivot = match a.get("pivot") {
        None => (lo + hi) * 0.5,
        Some(Value::String(p)) => match p.as_str() {
            "center" => (lo + hi) * 0.5,
            "origin" => V3::ZERO,
            "bottom" => V3::new((lo.x + hi.x) * 0.5, (lo.y + hi.y) * 0.5, lo.z),
            o => return Err(err("E_PARAM", format!("transform: pivot must be \"center\", \"origin\", \"bottom\" or [x, y, z], got \"{o}\""))),
        },
        Some(_) => a.vec3("pivot")?.unwrap(),
    };
    let scale = a.vec3_or_scalar("scale")?.unwrap_or(V3::ONE);
    if scale.x == 0.0 || scale.y == 0.0 || scale.z == 0.0 {
        return Err(err("E_PARAM", "transform: scale must not be 0 on any axis (it would flatten the object)"));
    }
    let rot = a.vec3("rotate")?.unwrap_or(V3::ZERO);
    let mut translate = a.vec3("translate")?.unwrap_or(V3::ZERO);
    if let Some(to) = a.vec3("move_to")? {
        translate += to - pivot;
    }
    if scale == V3::ONE && rot == V3::ZERO && translate == V3::ZERO {
        return Err(err("E_NO_OP", "transform: nothing to do").hint("give at least one of translate, move_to, rotate, scale"));
    }
    let mat = DMat4::from_translation(pivot + translate) * rot_matrix(rot) * DMat4::from_scale(scale) * DMat4::from_translation(-pivot);
    s.mesh_mut(name)?.transform(&mat);
    done(s, a, name, json!({}))
}

fn op_align(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let (lo, hi) = s.mesh(name)?.bbox().ok_or_else(|| err("E_GEOMETRY", "align: the object has no vertices"))?;
    let (tlo, thi) = match a.str("to")? {
        Some(t) => s.mesh(t)?.bbox().ok_or_else(|| err("E_GEOMETRY", "align: the target has no vertices"))?,
        None => (V3::ZERO, V3::ZERO),
    };
    let gap = a.num_or("gap", 0.0)?;
    let mut d = V3::ZERO;
    let mut any = false;
    for (i, key) in ["x", "y", "z"].iter().enumerate() {
        let Some(mode) = a.str(key)? else { continue };
        any = true;
        d[i] = match mode {
            "center" => (tlo[i] + thi[i]) * 0.5 - (lo[i] + hi[i]) * 0.5,
            "min" => tlo[i] - lo[i],
            "max" => thi[i] - hi[i],
            "outside_max" | "above" => thi[i] + gap - lo[i],
            "outside_min" | "below" => tlo[i] - gap - hi[i],
            o => return Err(err("E_PARAM", format!("align: {key} must be center, min, max, outside_max or outside_min, got \"{o}\""))),
        };
    }
    if !any {
        return Err(err("E_MISSING_PARAM", "align: give at least one of x, y, z").hint("example: {\"op\":\"align\",\"object\":\"lid\",\"to\":\"body\",\"x\":\"center\",\"y\":\"center\",\"z\":\"outside_max\"}"));
    }
    for p in &mut s.mesh_mut(name)?.positions {
        *p += d;
    }
    done(s, a, name, json!({"moved_by": v3json(d)}))
}

fn op_duplicate(s: &mut Session, a: &Args) -> R {
    let src = object_name(a)?;
    let i = s.scene.index(src).ok_or_else(|| s.not_found(src))?;
    let mut mesh = (*s.scene.objects[i].1.mesh).clone();
    let color = s.scene.objects[i].1.color;
    if let Some(t) = a.vec3("translate")? {
        for p in &mut mesh.positions {
            *p += t;
        }
    }
    let name = s.add(a.str("name")?, src, mesh, color, false)?;
    done(s, a, &name, json!({"source": src}))
}

fn op_delete(s: &mut Session, a: &Args) -> R {
    let names = a.strings("objects")?.or(a.str("object")?.map(|o| vec![o.to_string()])).ok_or_else(|| err("E_MISSING_PARAM", "delete: give 'object' or 'objects'"))?;
    for n in &names {
        s.remove(n)?;
    }
    Ok(json!({"op": "delete", "deleted": names, "remaining": s.scene.names()}))
}

fn op_rename(s: &mut Session, a: &Args) -> R {
    let (from, to) = (object_name(a)?, a.str_req("to")?);
    let i = s.scene.index(from).ok_or_else(|| s.not_found(from))?;
    if s.scene.index(to).is_some() {
        return Err(err("E_EXISTS", format!("an object named '{to}' already exists")));
    }
    s.scene.objects[i].0 = to.to_string();
    Ok(json!({"op": "rename", "object": to}))
}

fn op_color(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let c = a.color("color")?;
    let i = s.scene.index(name).ok_or_else(|| s.not_found(name))?;
    s.scene.objects[i].1.color = c;
    Ok(json!({"op": "color", "object": name, "color": c}))
}

fn op_join(s: &mut Session, a: &Args) -> R {
    let names = a.strings("objects")?.unwrap_or_default();
    if names.len() < 2 {
        return Err(err("E_PARAM", "join: 'objects' needs at least 2 object names"));
    }
    let mut out = Mesh::new();
    let mut color = None;
    for (i, n) in names.iter().enumerate() {
        if names[..i].contains(n) {
            return Err(err("E_PARAM", format!("join: '{n}' is listed twice")));
        }
        out.append(s.mesh(n)?);
        if i == 0 {
            color = s.scene.objects[s.scene.index(n).unwrap()].1.color;
        }
    }
    let target = a.str("name")?.unwrap_or(&names[0]).to_string();
    for n in &names {
        s.remove(n)?;
    }
    let name = s.add(Some(&target), "joined", out, color, false)?;
    done(s, a, &name, json!({"note": "shells are combined but not fused; use boolean union to fuse overlapping parts into one solid"}))
}

fn op_separate(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let parts = mo::separate(s.mesh(name)?);
    if parts.len() < 2 {
        return Err(err("E_NO_OP", format!("separate: '{name}' is already a single connected shell")));
    }
    let color = s.remove(name)?.color;
    let mut names = Vec::new();
    for p in parts {
        let n = s.unique_name(name);
        s.add(Some(&n), name, p, color, false)?;
        names.push(n);
    }
    Ok(json!({"op": "separate", "objects": names}))
}

// ------------------------------------------------------------------ edit

fn op_extrude(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let sel = faces(s, a, name)?;
    let dir = match (a.num("distance")?, a.vec3("offset")?) {
        (Some(d), None) if d != 0.0 => mo::ExtrudeDir::Normal(d),
        (None, Some(v)) if v != V3::ZERO => mo::ExtrudeDir::Vector(v),
        (Some(_), Some(_)) => return Err(err("E_PARAM", "extrude: give either 'distance' (along normals) or 'offset' (a vector), not both")),
        _ => return Err(err("E_MISSING_PARAM", "extrude: give a non-zero 'distance' (along normals) or 'offset' ([x, y, z])")),
    };
    let (individual, keep) = (a.bool_or("individual", false)?, a.bool_or("keep_original", false)?);
    let r = mo::extrude(s.mesh_mut(name)?, &sel, dir, individual, keep);
    done(s, a, name, json!({"moved_faces": cap_ids(&r.moved_faces), "side_faces": cap_ids(&r.side_faces)}))
}

fn cap_ids(ids: &[u32]) -> Value {
    if ids.len() <= 64 {
        json!(ids)
    } else {
        json!({"count": ids.len(), "first": ids[0], "last": ids[ids.len() - 1], "note": "too many to list; use a `faces` query"})
    }
}

fn op_inset(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let sel = faces(s, a, name)?;
    let t = a.pos("thickness", 0.0)?;
    let rims = mo::inset(s.mesh_mut(name)?, &sel, t, a.num_or("depth", 0.0)?);
    let inner: Vec<u32> = sel.iter().enumerate().filter(|(_, b)| **b).map(|(i, _)| i as u32).collect();
    done(s, a, name, json!({"inner_faces": cap_ids(&inner), "rim_faces": cap_ids(&rims)}))
}

fn op_bevel(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let width = a.pos("width", 0.0)?;
    let segments = a.int_or("segments", 1)?.clamp(1, 4);
    let angle = a.num_or("angle", 30.0)?;
    let before = s.report(name, false)?;
    if !before.watertight || !before.consistent_winding {
        return Err(err("E_GEOMETRY", "bevel: needs a closed mesh with consistent normals and no non-manifold edges").hint("run `inspect`, then `repair`, `weld`, `fill_holes` or `recalc_normals`"));
    }
    let mut m = s.mesh(name)?.clone();
    let shortest = m.edges().iter().map(|e| (m.positions[e[0].a as usize] - m.positions[e[0].b as usize]).length()).fold(f64::INFINITY, f64::min);
    let too_wide = || {
        err("E_GEOMETRY", format!("bevel: width {width} is too large for this mesh; the result would fold over itself. The shortest edge is {shortest:.6}"))
            .hint("use a width well under the shortest edge, raise `angle` so fewer edges are bevelled, or bevel the parts before a boolean rather than after")
    };
    // Extra segments re-bevel the new edges with a shrinking width, which rounds the corner.
    let (mut w, mut ang) = (width, angle);
    for _ in 0..segments {
        m = mo::bevel(&m, w, ang).ok_or_else(too_wide)?;
        w *= 0.42;
        ang = (ang * 0.5).max(8.0);
    }
    // Never hand back a mesh that is worse than the one we were given.
    let after = analysis::analyze(&m, &analysis::Options { self_intersections: m.num_triangles() <= 60_000, max_samples: 0 });
    if !after.watertight || !after.consistent_winding || after.errors() > before.errors() {
        return Err(too_wide());
    }
    s.set_mesh(name, m)?;
    done(s, a, name, json!({}))
}

fn op_subdivide(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let levels = a.int_or("levels", 1)?.clamp(1, 6);
    let smooth = a.bool_or("smooth", true)?;
    let mut m = s.mesh(name)?.clone();
    guard("subdivide", m.corners.len() * 4usize.pow(levels - 1))?;
    for _ in 0..levels {
        m = mo::subdivide(&m, smooth);
    }
    s.set_mesh(name, m)?;
    done(s, a, name, json!({}))
}

fn op_triangulate(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let m = mo::triangulated(s.mesh(name)?);
    s.set_mesh(name, m)?;
    done(s, a, name, json!({}))
}

fn op_merge_coplanar(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let before = s.mesh(name)?.num_faces();
    let m = mo::merge_coplanar(s.mesh(name)?, a.num_or("angle", 0.5)?.clamp(0.0, 45.0));
    let after = m.num_faces();
    s.set_mesh(name, m)?;
    done(s, a, name, json!({"faces_before": before, "faces_after": after}))
}

fn op_weld(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let d = a.num_or("distance", 1e-4)?.max(0.0);
    let removed = mo::weld(s.mesh_mut(name)?, d);
    done(s, a, name, json!({"vertices_merged": removed}))
}

fn op_cleanup(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let diag = s.mesh(name)?.diag();
    let (f, v) = mo::cleanup(s.mesh_mut(name)?, diag * diag * 1e-12);
    done(s, a, name, json!({"faces_removed": f, "vertices_removed": v}))
}

fn op_recalc_normals(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let n = mo::recalc_normals(s.mesh_mut(name)?);
    done(s, a, name, json!({"faces_flipped": n}))
}

fn op_flip(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let sel = faces(s, a, name)?;
    mo::flip_faces(s.mesh_mut(name)?, &sel);
    done(s, a, name, json!({"faces_flipped": sel.iter().filter(|b| **b).count()}))
}

fn op_delete_faces(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let sel = faces(s, a, name)?;
    let m = s.mesh_mut(name)?;
    m.retain_faces(|f| !sel[f]);
    m.compact();
    done(s, a, name, json!({"faces_deleted": sel.iter().filter(|b| **b).count()}))
}

fn op_fill_holes(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let max = a.int_or("max_edges", 0)? as usize;
    let n = mo::fill_holes(s.mesh_mut(name)?, max);
    if n == 0 {
        return Err(err("E_NO_OP", format!("fill_holes: '{name}' has no open boundary loops to fill")).hint("if `inspect` still reports open_boundary, try `weld` first: duplicated vertices leave seams that are not simple loops"));
    }
    done(s, a, name, json!({"holes_filled": n}))
}

fn op_mirror(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let axis = a.axis("axis", 0)?;
    let diag = s.mesh(name)?.diag();
    let (offset, dist) = (a.num_or("offset", 0.0)?, a.num_or("weld_distance", diag * 1e-6)?);
    guard("mirror", s.mesh(name)?.num_faces() * 2)?;
    mo::mirror(s.mesh_mut(name)?, axis, offset, dist.max(0.0), true);
    done(s, a, name, json!({}))
}

fn op_array(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let count = a.int_or("count", 2)? as usize;
    if count < 2 {
        return Err(err("E_PARAM", "array: count is the total number of copies including the original and must be at least 2"));
    }
    let offset = a.vec3("offset")?.unwrap();
    guard("array", s.mesh(name)?.num_faces() * count)?;
    mo::array(s.mesh_mut(name)?, count, offset);
    done(s, a, name, json!({"note": "copies are separate shells inside one object; if they overlap, fuse with boolean union"}))
}

fn op_radial_array(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let count = a.int_or("count", 2)? as usize;
    if count < 2 {
        return Err(err("E_PARAM", "radial_array: count must be at least 2"));
    }
    let axis = [V3::X, V3::Y, V3::Z][a.axis("axis", 2)?];
    guard("radial_array", s.mesh(name)?.num_faces() * count)?;
    let (center, angle) = (a.vec3("center")?.unwrap_or(V3::ZERO), a.num_or("angle", 360.0)?);
    mo::array_radial(s.mesh_mut(name)?, count, axis, center, angle);
    done(s, a, name, json!({}))
}

fn op_solidify(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let t = a.pos("thickness", 0.0)?;
    let off = a.num_or("offset", -1.0)?.clamp(-1.0, 1.0);
    mo::solidify(s.mesh_mut(name)?, t, off);
    done(s, a, name, json!({}))
}

fn op_smooth(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let (it, f, pin) = (a.int_or("iterations", 1)?.clamp(1, 200), a.num_or("factor", 0.5)?.clamp(0.0, 1.0), a.bool_or("pin_boundary", false)?);
    mo::smooth(s.mesh_mut(name)?, it, f, pin);
    done(s, a, name, json!({}))
}

fn op_decimate(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let tris = s.mesh(name)?.num_triangles();
    let target = match (a.num("ratio")?, a.get("target_triangles")) {
        (Some(r), None) if r > 0.0 && r < 1.0 => (tris as f64 * r) as usize,
        (None, Some(_)) => a.int_or("target_triangles", 0)? as usize,
        _ => return Err(err("E_PARAM", "decimate: give either 'ratio' (between 0 and 1, exclusive) or 'target_triangles'")),
    };
    if target >= tris {
        return Err(err("E_NO_OP", format!("decimate: the object already has {tris} triangles, which is not more than the target {target}")));
    }
    let m = mo::decimate(s.mesh(name)?, target.max(4));
    let after = m.num_faces();
    s.set_mesh(name, m)?;
    done(s, a, name, json!({"triangles_before": tris, "triangles_after": after}))
}

fn op_displace(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let strength = a.num_req("strength")?;
    let (scale, oct, seed) = (a.pos("scale", 1.0)?, a.int_or("octaves", 3)?.clamp(1, 8), a.int_or("seed", 0)? as u64);
    mo::displace(s.mesh_mut(name)?, strength, scale, oct, seed);
    done(s, a, name, json!({}))
}

fn deform(s: &mut Session, a: &Args, mode: mo::Deform) -> R {
    let name = object_name(a)?;
    let axis = a.axis("axis", 2)?;
    mo::deform(s.mesh_mut(name)?, mode, axis);
    done(s, a, name, json!({}))
}
fn op_twist(s: &mut Session, a: &Args) -> R {
    let v = a.num_req("angle")?;
    deform(s, a, mo::Deform::Twist(v))
}
fn op_taper(s: &mut Session, a: &Args) -> R {
    let v = a.num_req("factor")?;
    if v < 0.0 {
        return Err(err("E_PARAM", "taper: factor must not be negative"));
    }
    deform(s, a, mo::Deform::Taper(v))
}
fn op_bend(s: &mut Session, a: &Args) -> R {
    let v = a.num_req("angle")?;
    deform(s, a, mo::Deform::Bend(v))
}

fn op_boolean(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let mode = match a.str_req("mode")? {
        "union" | "add" => BoolOp::Union,
        "difference" | "subtract" | "cut" => BoolOp::Difference,
        "intersection" | "intersect" => BoolOp::Intersection,
        o => return Err(err("E_PARAM", format!("boolean: mode must be union, difference or intersection, got \"{o}\""))),
    };
    let mut tools = a.strings("tools")?.unwrap_or_default();
    if let Some(t) = a.str("tool")? {
        tools.push(t.to_string());
    }
    if tools.is_empty() {
        return Err(err("E_MISSING_PARAM", "boolean: give 'tool' (one object name) or 'tools' (a list)"));
    }
    if tools.iter().any(|t| t == name) {
        return Err(err("E_PARAM", "boolean: an object cannot be its own tool"));
    }
    let mut m = s.mesh(name)?.clone();
    let before = m.signed_volume().abs();
    for t in &tools {
        m = boolean::boolean(&m, s.mesh(t)?, mode).map_err(|e| err("E_GEOMETRY", format!("boolean with '{t}': {e}")))?;
    }
    if m.num_faces() == 0 {
        return Err(err("E_GEOMETRY", "boolean: the result is empty").hint(match mode {
            BoolOp::Intersection => "the objects do not overlap; check their positions with `measure`",
            BoolOp::Difference => "the tool completely contains the target",
            BoolOp::Union => "both inputs were empty",
        }));
    }
    if a.bool_or("ngons", true)? {
        m = mo::merge_coplanar(&m, 0.5);
    }
    let after = m.signed_volume().abs();
    let mut extra = json!({"volume_before": (before * 1e6).round() / 1e6, "volume_after": (after * 1e6).round() / 1e6});
    if (after - before).abs() <= before.abs() * 1e-9 {
        extra["warning"] = json!("the volume did not change: the tool probably does not overlap the target. Check positions with `measure`");
    }
    s.set_mesh(name, m)?;
    if !a.bool_or("keep_tools", false)? {
        for t in &tools {
            s.remove(t)?;
        }
        extra["tools_consumed"] = json!(tools);
    }
    done(s, a, name, extra)
}

fn op_trim(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let normal = a.vec3("normal")?.unwrap();
    let point = a.vec3("point")?.unwrap_or(V3::ZERO);
    let mut m = boolean::trim(s.mesh(name)?, point, normal).map_err(|e| err("E_GEOMETRY", format!("trim: {e}")))?;
    if m.num_faces() == 0 {
        return Err(err("E_GEOMETRY", "trim: nothing is left on that side of the plane").hint("the kept side is the one the normal points to; flip the normal or move the point"));
    }
    m = mo::merge_coplanar(&m, 0.5);
    s.set_mesh(name, m)?;
    done(s, a, name, json!({}))
}

fn op_repair(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let diag = s.mesh(name)?.diag();
    let dist = a.num_or("weld_distance", diag * 1e-5)?;
    let before = s.report(name, true)?;
    let m = s.mesh_mut(name)?;
    let welded = mo::weld(m, dist.max(0.0));
    let (faces_removed, verts_removed) = mo::cleanup(m, diag * diag * 1e-12);
    let holes = mo::fill_holes(m, 0);
    let flipped = mo::recalc_normals(m);
    let after = s.report(name, true)?;
    let codes = |r: &analysis::Report| r.issues.iter().filter(|i| i.severity != "info").map(|i| format!("{}:{}", i.code, i.count)).collect::<Vec<_>>();
    done(s, a, name, json!({
        "stages": {"vertices_welded": welded, "bad_faces_removed": faces_removed, "loose_vertices_removed": verts_removed, "holes_filled": holes, "faces_flipped": flipped},
        "issues_before": codes(&before),
        "issues_after": codes(&after),
    }))
}

// ------------------------------------------------------------------ query

fn op_scene(s: &mut Session, _a: &Args) -> R {
    Ok(s.scene_summary())
}

fn op_inspect(s: &mut Session, a: &Args) -> R {
    if let Some(name) = a.str("object")? {
        let mut v = s.report(name, true)?.to_json();
        v["object"] = json!(name);
        return Ok(v);
    }
    if s.scene.objects.is_empty() {
        return Err(err("E_NOT_FOUND", "inspect: the scene is empty"));
    }
    let mut objects = serde_json::Map::new();
    let (mut errors, mut warnings) = (0, 0);
    for n in s.scene.names() {
        let r = s.report(&n, true)?;
        errors += r.errors();
        warnings += r.warnings();
        objects.insert(n, r.to_json());
    }
    // Objects whose bounding box touches no other object are probably misplaced.
    let boxes: Vec<(String, Option<(V3, V3)>)> = s.scene.objects.iter().map(|(n, o)| (n.clone(), o.mesh.bbox())).collect();
    let mut floating = Vec::new();
    if boxes.len() > 1 {
        for (i, (n, b)) in boxes.iter().enumerate() {
            let Some((lo, hi)) = b else { continue };
            let pad = V3::splat((*hi - *lo).length() * 1e-6 + 1e-9);
            let touches = boxes.iter().enumerate().any(|(j, (_, c))| {
                j != i && c.map_or(false, |(l2, h2)| (*lo - pad).cmple(h2).all() && (*hi + pad).cmpge(l2).all())
            });
            if !touches {
                floating.push(n.clone());
            }
        }
    }
    let mut v = json!({
        "verdict": if errors > 0 { "broken" } else if warnings > 0 { "needs_attention" } else { "clean" },
        "objects": objects,
    });
    if !floating.is_empty() {
        v["floating_objects"] = json!({"names": floating, "message": "these objects do not touch any other object's bounding box; if they should be attached, use `align` or `measure`"});
    }
    Ok(v)
}

fn op_faces(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let sel = faces(s, a, name)?;
    let m = s.mesh(name)?;
    let limit = a.int_or("limit", 40)? as usize;
    let ids: Vec<usize> = sel.iter().enumerate().filter(|(_, b)| **b).map(|(i, _)| i).collect();
    let list: Vec<Value> = ids
        .iter()
        .take(limit)
        .map(|&f| json!({"id": f, "center": v3json(m.face_centroid(f)), "normal": v3json(m.face_normal(f)), "area": (m.face_area(f) * 1e6).round() / 1e6, "sides": m.face(f).len()}))
        .collect();
    let area: f64 = ids.iter().map(|&f| m.face_area(f)).sum();
    Ok(json!({
        "object": name, "matched": ids.len(), "total_faces": m.num_faces(), "matched_area": (area * 1e6).round() / 1e6,
        "by_direction_all_faces": direction_histogram(m),
        "listed": list.len(), "faces": list,
    }))
}

fn op_measure(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let ma = s.mesh(name)?;
    let (lo, hi) = ma.bbox().ok_or_else(|| err("E_GEOMETRY", "measure: the object has no vertices"))?;
    let mut v = json!({"object": name, "size": v3json(hi - lo), "min": v3json(lo), "max": v3json(hi), "center": v3json((lo + hi) * 0.5)});
    if let Some(to) = a.str("to")? {
        let mb = s.mesh(to)?;
        let (lo2, hi2) = mb.bbox().ok_or_else(|| err("E_GEOMETRY", "measure: the target has no vertices"))?;
        let gap = V3::new(
            (lo2.x - hi.x).max(lo.x - hi2.x).max(0.0),
            (lo2.y - hi.y).max(lo.y - hi2.y).max(0.0),
            (lo2.z - hi.z).max(lo.z - hi2.z).max(0.0),
        );
        let overlap = (hi.min(hi2) - lo.max(lo2)).max(V3::ZERO);
        v["to"] = json!(to);
        v["center_offset"] = v3json((lo2 + hi2) * 0.5 - (lo + hi) * 0.5);
        v["bbox_gap"] = v3json(gap);
        v["bbox_overlap"] = v3json(overlap);
        v["bboxes_intersect"] = json!(gap == V3::ZERO);
        if ma.num_verts() * mb.num_verts() <= 4_000_000 {
            let mut best = f64::INFINITY;
            for p in &ma.positions {
                for q in &mb.positions {
                    best = best.min((*p - *q).length_squared());
                }
            }
            v["closest_vertex_distance"] = json!((best.sqrt() * 1e6).round() / 1e6);
        }
    }
    Ok(v)
}

fn parse_views(a: &Args) -> Result<Vec<View>, KilnError> {
    let Some(v) = a.get("views") else { return Ok(RenderOpts::default().views) };
    let one = |x: &Value| -> Result<View, KilnError> {
        if let Some(s) = x.as_str() {
            return View::parse(s).ok_or_else(|| err("E_PARAM", format!("render: unknown view '{s}'. Use front, back, left, right, top, bottom, iso, or {{\"azimuth\": deg, \"elevation\": deg}}")));
        }
        match (x.get("azimuth").and_then(|v| v.as_f64()), x.get("elevation").and_then(|v| v.as_f64())) {
            (Some(az), el) => Ok(View::Custom { azimuth: az, elevation: el.unwrap_or(20.0) }),
            _ => Err(err("E_PARAM", "render: a custom view needs {\"azimuth\": degrees, \"elevation\": degrees}")),
        }
    };
    match v {
        Value::String(s) if s == "turntable" => Ok((0..8).map(|i| View::Custom { azimuth: i as f64 * 45.0, elevation: 20.0 }).collect()),
        Value::String(s) if s == "all" => Ok(vec![View::Front, View::Back, View::Left, View::Right, View::Top, View::Bottom]),
        Value::Array(l) if !l.is_empty() && l.len() <= 16 => l.iter().map(one).collect(),
        Value::Array(_) => Err(err("E_PARAM", "render: views must list between 1 and 16 views")),
        other => Ok(vec![one(other)?]),
    }
}

fn op_render(s: &mut Session, a: &Args) -> R {
    let names = a.strings("objects")?.or(a.str("object")?.map(|o| vec![o.to_string()])).unwrap_or_else(|| s.scene.names());
    if names.is_empty() {
        return Err(err("E_NOT_FOUND", "render: the scene is empty"));
    }
    let mut opts = RenderOpts { views: parse_views(a)?, ..Default::default() };
    opts.size = a.int_or("size", 512)?.clamp(64, 2048);
    opts.wireframe = a.bool_or("wireframe", false)?;
    opts.issues = a.bool_or("issues", true)?;
    opts.axes = a.bool_or("axes", true)?;
    let mut reports = Vec::new();
    for n in &names {
        let m = s.mesh(n)?;
        reports.push(if opts.issues { Some(analysis::analyze(m, &analysis::Options { self_intersections: m.num_triangles() <= 30_000, max_samples: 0 })) } else { None });
    }
    let mut objs = Vec::new();
    for (n, r) in names.iter().zip(&reports) {
        let i = s.scene.index(n).unwrap();
        objs.push(RenderObject {
            mesh: &s.scene.objects[i].1.mesh,
            color: s.scene.color_of(i),
            flagged_edges: r.as_ref().map(|r| r.flagged_edges.as_slice()).unwrap_or(&[]),
            flagged_faces: r.as_ref().map(|r| r.flagged_faces.as_slice()).unwrap_or(&[]),
        });
    }
    let mut bounds: Option<(V3, V3)> = None;
    for o in &objs {
        if let Some((lo, hi)) = o.mesh.bbox() {
            bounds = Some(bounds.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))));
        }
    }
    if let Some((lo, hi)) = bounds {
        let d = hi - lo;
        opts.caption = Some(format!("SIZE X {:.3}  Y {:.3}  Z {:.3}", d.x, d.y, d.z));
    }
    let img = render::render(&objs, &opts);
    let png = img.to_png().map_err(|e| err("E_IO", e))?;
    let labels: Vec<String> = opts.views.iter().map(|v| v.label().to_lowercase()).collect();
    drop(objs);
    let path = match a.str("path")? {
        Some(p) => s.resolve(p),
        None => s.next_render_path(),
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&path, &png).map_err(|e| err("E_IO", format!("render: cannot write {}: {e}", path.display())))?;
    let flagged: usize = reports.iter().flatten().map(|r| r.flagged_edges.len() + r.flagged_faces.len()).sum();
    Ok(json!({
        "op": "render", "path": path.to_string_lossy(), "width": img.width, "height": img.height,
        "views": labels, "objects": names, "bytes": png.len(),
        "legend": "views are orthographic and share one scale, in reading order. Magenta faces are back faces seen from outside (flipped normals or an open mesh). Red edges are open boundaries, orange edges are non-manifold, yellow edges join inconsistent normals, red faces self-intersect or are inside out. Axis lines from the origin: X red, Y green, Z blue.",
        "issue_markers_drawn": flagged,
    }))
}

// ------------------------------------------------------------------ io

fn up_axis(a: &Args, format: &str) -> Result<bool, KilnError> {
    match a.str("up_axis")? {
        None => Ok(matches!(format, "obj" | "glb")),
        Some("y") | Some("Y") => Ok(true),
        Some("z") | Some("Z") => Ok(false),
        Some(o) => Err(err("E_PARAM", format!("up_axis must be \"y\" or \"z\", got \"{o}\""))),
    }
}

fn op_import(s: &mut Session, a: &Args) -> R {
    let path = s.resolve(a.str_req("path")?);
    let fmt = match a.str("format")? {
        Some(f) => f.to_string(),
        None => crate::io::format_of(&path.to_string_lossy()).ok_or_else(|| err("E_IO", "import: cannot tell the format from the file extension").hint("supported: .glb, .obj, .stl, .ply; or pass \"format\""))?.to_string(),
    };
    let data = std::fs::read(&path).map_err(|e| err("E_IO", format!("import: cannot read {}: {e}", path.display())))?;
    let y_up = up_axis(a, &fmt)?;
    let objs = crate::io::import(&data, &fmt, y_up).map_err(|e| err("E_IO", format!("import: {e}")))?;
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "import".into());
    let multi = objs.len() > 1;
    let mut out = Vec::new();
    for (i, o) in objs.into_iter().enumerate() {
        let wanted = match (a.str("name")?, &o.name, multi) {
            (Some(n), _, false) => n.to_string(),
            (Some(n), _, true) => format!("{n}_{}", i + 1),
            (None, Some(n), _) => n.clone(),
            (None, None, _) => stem.clone(),
        };
        let name = if s.scene.index(&wanted).is_some() { s.unique_name(&wanted) } else { wanted };
        s.add(Some(&name), "import", o.mesh, None, false)?;
        out.push(json!({"object": name, "result": s.brief(&name)}));
    }
    Ok(json!({"op": "import", "format": fmt, "converted_from_y_up": y_up, "objects": out}))
}

fn op_export(s: &mut Session, a: &Args) -> R {
    let path = s.resolve(a.str_req("path")?);
    let fmt = match a.str("format")? {
        Some(f) => f.to_string(),
        None => crate::io::format_of(&path.to_string_lossy()).ok_or_else(|| err("E_IO", "export: cannot tell the format from the file extension").hint("supported: .glb, .obj, .stl, .ply; or pass \"format\""))?.to_string(),
    };
    let names = a.strings("objects")?.unwrap_or_else(|| s.scene.names());
    if names.is_empty() {
        return Err(err("E_NOT_FOUND", "export: the scene is empty"));
    }
    let y_up = up_axis(a, &fmt)?;
    let mut named = Vec::new();
    let mut warnings = Vec::new();
    let mut tris = 0;
    for n in &names {
        let i = s.scene.index(n).ok_or_else(|| s.not_found(n))?;
        let r = s.report(n, false)?;
        for iss in r.issues.iter().filter(|i| i.severity == "error" || (fmt == "stl" && i.code == "open_boundary")) {
            warnings.push(format!("{n}: {} ({})", iss.code, iss.count));
        }
        tris += s.scene.objects[i].1.mesh.num_triangles();
        named.push(crate::io::Named { name: n, mesh: &s.scene.objects[i].1.mesh, color: s.scene.color_of(i) });
    }
    let data = crate::io::export(&named, &fmt, y_up).map_err(|e| err("E_IO", e))?;
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&path, &data).map_err(|e| err("E_IO", format!("export: cannot write {}: {e}", path.display())))?;
    let mut v = json!({"op": "export", "path": path.to_string_lossy(), "format": fmt, "bytes": data.len(), "objects": names, "triangles": tris, "up_axis": if y_up { "y" } else { "z" }});
    if !warnings.is_empty() {
        v["warnings"] = json!(warnings);
        v["note"] = json!("the file was written, but these objects have problems; run `inspect` for details and fixes");
    }
    Ok(v)
}

// ------------------------------------------------------------------ session

fn op_undo(s: &mut Session, a: &Args) -> R {
    let n = s.undo(a.int_or("steps", 1)?.max(1) as usize)?;
    Ok(json!({"op": "undo", "steps_undone": n, "objects": s.scene.names(), "undo_steps_available": s.log.len()}))
}

fn op_reset(s: &mut Session, _a: &Args) -> R {
    s.scene = Default::default();
    Ok(json!({"op": "reset", "objects": []}))
}

fn op_ops(_s: &mut Session, a: &Args) -> R {
    describe(a.str("name")?).map_err(|m| err("E_UNKNOWN_OP", m))
}

// ------------------------------------------------------------------ table

const OBJ: P = req("object", "string", "Name of the object to edit.");
const FACES: P = opt("faces", "selection", "\"all\"", "Which faces: \"all\", a list of face ids, or a query such as {\"side\":\"+z\"}. See `ops` name \"selection\".");
const FACES_REQ: P = req("faces", "selection", "Which faces: \"all\", a list of face ids, or a query such as {\"side\":\"+z\",\"extreme\":true}.");
const AXIS_Z: P = opt("axis", "string", "z", "\"x\", \"y\" or \"z\".");

macro_rules! op {
    ($name:literal, $group:literal, $run:ident, creates, $summary:literal, [$($p:expr),* $(,)?], $ex:literal) => {
        OpDef { name: $name, group: $group, summary: $summary, params: &[$($p),*], creates: true, mutates: true, run: $run, example: $ex }
    };
    ($name:literal, $group:literal, $run:ident, mutates, $summary:literal, [$($p:expr),* $(,)?], $ex:literal) => {
        OpDef { name: $name, group: $group, summary: $summary, params: &[$($p),*], creates: false, mutates: true, run: $run, example: $ex }
    };
    ($name:literal, $group:literal, $run:ident, reads, $summary:literal, [$($p:expr),* $(,)?], $ex:literal) => {
        OpDef { name: $name, group: $group, summary: $summary, params: &[$($p),*], creates: false, mutates: false, run: $run, example: $ex }
    };
}

static OPS: &[OpDef] = &[
    // ---- create
    op!("box", "create", op_box, creates, "Box centred on the origin.", [
        opt("size", "number|vec3", "1", "Edge length, or [x, y, z] sizes."),
        opt("segments", "integer|vec3", "1", "Subdivisions per axis."),
    ], r#"{"op":"box","name":"body","size":[2,1,0.5],"anchor":"bottom"}"#),
    op!("plane", "create", op_plane, creates, "Flat grid in the XY plane facing +Z. An open surface: use solidify to give it thickness.", [
        opt("size", "number|[x,y]", "1", "Side length, or [x, y]."),
        opt("segments", "integer", "1", "Subdivisions per side."),
    ], r#"{"op":"plane","size":[4,4],"segments":8}"#),
    op!("sphere", "create", op_sphere, creates, "UV sphere centred on the origin (quads with triangle fans at the poles).", [
        opt("radius", "number", "0.5", "Radius."),
        opt("segments", "integer", "32", "Divisions around the Z axis."),
        opt("rings", "integer", "segments/2", "Divisions from pole to pole."),
    ], r#"{"op":"sphere","radius":0.5,"segments":32}"#),
    op!("icosphere", "create", op_icosphere, creates, "Sphere made of evenly sized triangles. Better than sphere for displace and decimate.", [
        opt("radius", "number", "0.5", "Radius."),
        opt("subdivisions", "integer", "2", "0 = 20 faces, each level multiplies by 4. Maximum 6."),
    ], r#"{"op":"icosphere","radius":1,"subdivisions":3}"#),
    op!("cylinder", "create", op_cylinder, creates, "Cylinder along Z, centred on the origin.", [
        opt("radius", "number", "0.5", "Radius."),
        opt("height", "number", "1", "Length along Z."),
        opt("segments", "integer", "32", "Divisions around the axis."),
        opt("caps", "boolean", "true", "Close both ends. Without caps it is an open tube."),
    ], r#"{"op":"cylinder","radius":0.2,"height":2,"anchor":"bottom"}"#),
    op!("cone", "create", op_cone, creates, "Cone or truncated cone along Z, centred on the origin.", [
        opt("radius", "number", "0.5", "Bottom radius."),
        opt("top_radius", "number", "0", "Top radius. 0 makes a point."),
        opt("height", "number", "1", "Length along Z."),
        opt("segments", "integer", "32", "Divisions around the axis."),
        opt("caps", "boolean", "true", "Close the open ends."),
    ], r#"{"op":"cone","radius":0.5,"top_radius":0.2,"height":1}"#),
    op!("torus", "create", op_torus, creates, "Ring lying in the XY plane, centred on the origin.", [
        opt("radius", "number", "0.5", "Distance from the centre to the middle of the tube."),
        opt("tube_radius", "number", "0.15", "Radius of the tube. Must be smaller than radius."),
        opt("segments", "integer", "48", "Divisions around the ring."),
        opt("tube_segments", "integer", "16", "Divisions around the tube."),
    ], r#"{"op":"torus","radius":1,"tube_radius":0.1}"#),
    op!("capsule", "create", op_capsule, creates, "Cylinder with hemispherical ends along Z, centred on the origin.", [
        opt("radius", "number", "0.25", "Radius."),
        opt("height", "number", "1", "Length of the straight section; total length is height + 2 * radius."),
        opt("segments", "integer", "24", "Divisions around the axis."),
        opt("rings", "integer", "8", "Divisions of each rounded end."),
    ], r#"{"op":"capsule","radius":0.2,"height":1}"#),
    op!("prism", "create", op_prism, creates, "Extrude a 2D outline drawn in the XY plane up along Z, from z=0 to z=height. The easiest way to make brackets, plates, letters and other profile shapes.", [
        req("points", "[[x,y],...]", "Corners of the outline in order. Either winding works. Concave outlines are fine; self-crossing ones are rejected."),
        opt("height", "number", "1", "Extrusion length along Z."),
    ], r#"{"op":"prism","name":"bracket","points":[[0,0],[2,0],[2,0.3],[0.3,0.3],[0.3,1.5],[0,1.5]],"height":0.5}"#),
    op!("lathe", "create", op_lathe, creates, "Revolve a profile around the Z axis: vases, bottles, wheels, knobs, bowls.", [
        req("profile", "[[radius,z],...]", "Profile points from bottom to top as [radius, z]. A radius of 0 puts the point on the axis and closes that end. To make a hollow vessel, trace the outside up and the inside back down."),
        opt("segments", "integer", "32", "Divisions around the axis."),
        opt("angle", "number", "360", "Sweep in degrees. Less than 360 makes a wedge with closed cut faces."),
        opt("caps", "boolean", "true", "Close open ends with flat discs. A profile that ends off the axis is capped there, giving a solid."),
        opt("closed", "boolean", "false", "Join the last profile point back to the first. Use it for rings, washers and pipes: a closed outline that does not touch the axis."),
    ], r#"{"op":"lathe","name":"vase","profile":[[0,0],[0.5,0],[0.7,0.8],[0.3,1.6],[0.4,1.8]],"segments":48}"#),
    op!("tube", "create", op_tube, creates, "Round tube that follows a path of 3D points: pipes, handles, cables, limbs.", [
        req("path", "[[x,y,z],...]", "Centre line points."),
        opt("radius", "number", "0.1", "Tube radius."),
        opt("segments", "integer", "16", "Divisions around the tube."),
        opt("smooth", "integer", "0", "Rounds the path corners; each level doubles the path points (0 to 5)."),
        opt("closed", "boolean", "false", "Join the last point back to the first."),
        opt("caps", "boolean", "true", "Close the two ends (ignored when closed)."),
    ], r#"{"op":"tube","name":"handle","path":[[0,0,0],[0.5,0,0.3],[0.5,0,1],[0,0,1.3]],"radius":0.08,"smooth":2}"#),
    op!("mesh", "create", op_mesh, creates, "Build an object from raw vertices and faces. Wind each face counter-clockwise seen from outside.", [
        req("vertices", "[[x,y,z],...]", "Vertex positions."),
        req("faces", "[[i,j,k,...],...]", "Faces as lists of vertex indices starting at 0. Triangles, quads and n-gons are all allowed."),
    ], r#"{"op":"mesh","vertices":[[0,0,0],[1,0,0],[0,1,0],[0,0,1]],"faces":[[0,2,1],[0,1,3],[1,2,3],[2,0,3]]}"#),
    op!("hull", "create", op_hull, creates, "Convex hull of points and/or of other objects' vertices. Source objects are kept.", [
        opt("points", "[[x,y,z],...]", "none", "Points to wrap."),
        opt("objects", "string[]", "none", "Objects whose vertices are added to the point set."),
    ], r#"{"op":"hull","objects":["ball_a","ball_b"],"name":"blend"}"#),
    // ---- object
    op!("transform", "object", op_transform, mutates, "Move, rotate and scale an object. Applied to the vertices immediately: there is no separate object transform to forget to apply. Order: scale, rotate, then translate.", [
        OBJ,
        opt("translate", "vec3", "[0,0,0]", "Relative move."),
        opt("move_to", "vec3", "none", "Absolute position: moves the pivot to this point."),
        opt("rotate", "vec3", "[0,0,0]", "Degrees about X, then Y, then Z, around the pivot."),
        opt("scale", "number|vec3", "1", "Scale factor(s) about the pivot. Negative mirrors (normals stay correct)."),
        opt("pivot", "string|vec3", "center", "\"center\" (bounding-box centre), \"bottom\" (centre of the underside), \"origin\" (world origin) or [x, y, z]."),
    ], r#"{"op":"transform","object":"arm","rotate":[0,45,0],"move_to":[1,0,2]}"#),
    op!("align", "object", op_align, mutates, "Position an object relative to another using bounding boxes. The reliable way to stack and attach parts without computing coordinates.", [
        OBJ,
        opt("to", "string", "world origin", "Reference object. Without it the reference is the point [0,0,0]."),
        opt("x", "string", "unchanged", "center, min, max (line up that side), outside_max (sit just beyond the reference's +X side) or outside_min."),
        opt("y", "string", "unchanged", "Same choices on Y."),
        opt("z", "string", "unchanged", "Same choices on Z. outside_max puts the object on top of the reference."),
        opt("gap", "number", "0", "Clearance for outside_max and outside_min. Negative overlaps, which is what boolean union wants."),
    ], r#"{"op":"align","object":"lid","to":"body","x":"center","y":"center","z":"outside_max"}"#),
    op!("duplicate", "object", op_duplicate, mutates, "Copy an object.", [
        OBJ,
        opt("name", "string", "auto", "Name of the copy."),
        opt("translate", "vec3", "[0,0,0]", "Offset of the copy."),
    ], r#"{"op":"duplicate","object":"leg","name":"leg_2","translate":[1,0,0]}"#),
    op!("delete", "object", op_delete, mutates, "Delete objects.", [
        opt("object", "string", "none", "One object."),
        opt("objects", "string[]", "none", "Several objects."),
    ], r#"{"op":"delete","object":"scratch"}"#),
    op!("rename", "object", op_rename, mutates, "Rename an object.", [OBJ, req("to", "string", "New unique name.")], r#"{"op":"rename","object":"box_1","to":"base"}"#),
    op!("color", "object", op_color, mutates, "Set an object's colour for renders and export.", [OBJ, req("color", "color", "[r,g,b] in 0..1 or \"#rrggbb\".")], r##"{"op":"color","object":"base","color":"#c0392b"}"##),
    op!("join", "object", op_join, mutates, "Combine objects into one object without fusing their surfaces. For one watertight solid use boolean union instead.", [
        req("objects", "string[]", "Objects to combine. They are removed."),
        opt("name", "string", "first object's name", "Name of the result."),
    ], r#"{"op":"join","objects":["seat","back"],"name":"chair"}"#),
    op!("separate", "object", op_separate, mutates, "Split an object into one object per disconnected shell.", [OBJ], r#"{"op":"separate","object":"parts"}"#),
    // ---- edit
    op!("extrude", "edit", op_extrude, mutates, "Push faces out (or in) and build walls around them. Returns the ids of the moved faces and the new side faces.", [
        OBJ, FACES_REQ,
        opt("distance", "number", "none", "Distance along the faces' normals. Negative pushes inward. Give this or offset."),
        opt("offset", "vec3", "none", "Exact move vector instead of a distance."),
        opt("individual", "boolean", "false", "Extrude every face separately instead of as one connected region."),
        opt("keep_original", "boolean", "false", "Leave a copy of the original faces behind, facing the other way. Use it to turn an open sheet into a closed solid."),
    ], r#"{"op":"extrude","object":"body","faces":{"side":"+z","extreme":true},"distance":0.5}"#),
    op!("inset", "edit", op_inset, mutates, "Shrink each selected face inside its own outline, leaving a rim of new faces. Combine with depth or a following extrude to make panels, windows and recesses.", [
        OBJ, FACES_REQ,
        req("thickness", "number", "Width of the rim. Must be greater than 0."),
        opt("depth", "number", "0", "Also move the inner face along its normal. Negative recesses it."),
    ], r#"{"op":"inset","object":"body","faces":{"side":"+z"},"thickness":0.1,"depth":-0.05}"#),
    op!("bevel", "edit", op_bevel, mutates, "Chamfer or round sharp edges. Needs a closed mesh with consistent normals.", [
        OBJ,
        req("width", "number", "Distance from the original edge to the new edges."),
        opt("angle", "number", "30", "Only bevel edges whose faces meet at more than this many degrees."),
        opt("segments", "integer", "1", "1 is a flat chamfer; 2 to 4 round the edge."),
    ], r#"{"op":"bevel","object":"body","width":0.05,"segments":2}"#),
    op!("subdivide", "edit", op_subdivide, mutates, "Subdivide every face into quads. With smooth (Catmull-Clark) the shape rounds off: a box becomes a blob. Each level multiplies the face count by about 4.", [
        OBJ,
        opt("levels", "integer", "1", "1 to 6."),
        opt("smooth", "boolean", "true", "false keeps the shape and only adds density."),
    ], r#"{"op":"subdivide","object":"blob","levels":2}"#),
    op!("triangulate", "edit", op_triangulate, mutates, "Split every face into triangles.", [OBJ], r#"{"op":"triangulate","object":"body"}"#),
    op!("merge_coplanar", "edit", op_merge_coplanar, mutates, "Merge neighbouring faces that lie in the same plane into single polygons. Cleans up triangle soup from booleans, imports and decimation.", [
        OBJ, opt("angle", "number", "0.5", "Maximum angle in degrees between faces that still count as coplanar."),
    ], r#"{"op":"merge_coplanar","object":"body"}"#),
    op!("weld", "edit", op_weld, mutates, "Merge vertices that are closer than a distance. Fixes seams where surfaces touch but are not connected.", [
        OBJ, opt("distance", "number", "0.0001", "Merge distance."),
    ], r#"{"op":"weld","object":"scan","distance":0.001}"#),
    op!("cleanup", "edit", op_cleanup, mutates, "Remove zero-area faces, duplicate faces and unused vertices.", [OBJ], r#"{"op":"cleanup","object":"scan"}"#),
    op!("recalc_normals", "edit", op_recalc_normals, mutates, "Make all faces wind consistently and point outward.", [OBJ], r#"{"op":"recalc_normals","object":"scan"}"#),
    op!("flip", "edit", op_flip, mutates, "Reverse the direction of faces.", [OBJ, FACES], r#"{"op":"flip","object":"room"}"#),
    op!("delete_faces", "edit", op_delete_faces, mutates, "Delete faces, leaving a hole.", [OBJ, FACES_REQ], r#"{"op":"delete_faces","object":"cup","faces":{"side":"+z","extreme":true}}"#),
    op!("fill_holes", "edit", op_fill_holes, mutates, "Cap open boundary loops with new faces.", [
        OBJ, opt("max_edges", "integer", "0", "Only fill loops with at most this many edges. 0 fills all."),
    ], r#"{"op":"fill_holes","object":"scan"}"#),
    op!("mirror", "edit", op_mirror, mutates, "Mirror the mesh across a plane and weld the seam. Model one half, mirror, and get a symmetric whole. Faces lying on the mirror plane are removed so the result stays a clean solid.", [
        OBJ,
        req("axis", "string", "\"x\", \"y\" or \"z\": the axis perpendicular to the mirror plane."),
        opt("offset", "number", "0", "Position of the mirror plane on that axis."),
        opt("weld_distance", "number", "auto", "Seam merge distance."),
    ], r#"{"op":"mirror","object":"half","axis":"x"}"#),
    op!("array", "edit", op_array, mutates, "Repeat the mesh in a line.", [
        OBJ,
        req("count", "integer", "Total number of copies including the original."),
        req("offset", "vec3", "Step from one copy to the next."),
    ], r#"{"op":"array","object":"plank","count":5,"offset":[0.25,0,0]}"#),
    op!("radial_array", "edit", op_radial_array, mutates, "Repeat the mesh around an axis: spokes, petals, bolt circles.", [
        OBJ,
        req("count", "integer", "Total number of copies including the original."),
        AXIS_Z,
        opt("center", "vec3", "[0,0,0]", "A point on the rotation axis."),
        opt("angle", "number", "360", "Total sweep in degrees."),
    ], r#"{"op":"radial_array","object":"spoke","count":8}"#),
    op!("solidify", "edit", op_solidify, mutates, "Give a surface thickness, turning an open sheet into a closed shell.", [
        OBJ,
        req("thickness", "number", "Wall thickness."),
        opt("offset", "number", "-1", "-1 grows inward (outer surface stays put), 0 is centred, 1 grows outward."),
    ], r#"{"op":"solidify","object":"cup","thickness":0.05}"#),
    op!("smooth", "edit", op_smooth, mutates, "Relax vertices toward their neighbours. Softens noise and hard corners; shrinks the mesh slightly.", [
        OBJ,
        opt("iterations", "integer", "1", "Repetitions."),
        opt("factor", "number", "0.5", "Strength per iteration, 0 to 1."),
        opt("pin_boundary", "boolean", "false", "Keep open edges fixed."),
    ], r#"{"op":"smooth","object":"rock","iterations":3}"#),
    op!("decimate", "edit", op_decimate, mutates, "Reduce the triangle count while keeping the shape (quadric edge collapse). The result is all triangles.", [
        OBJ,
        opt("ratio", "number", "none", "Fraction of triangles to keep, between 0 and 1. Give this or target_triangles."),
        opt("target_triangles", "integer", "none", "Triangle count to aim for."),
    ], r#"{"op":"decimate","object":"rock","ratio":0.25}"#),
    op!("displace", "edit", op_displace, mutates, "Push vertices along their normals by 3D noise: rocks, terrain, organic roughness. Needs enough vertices to show.", [
        OBJ,
        req("strength", "number", "Maximum displacement distance."),
        opt("scale", "number", "1", "Size of the noise features. Smaller is busier."),
        opt("octaves", "integer", "3", "Layers of detail, 1 to 8."),
        opt("seed", "integer", "0", "Different seeds give different patterns; the same seed always gives the same result."),
    ], r#"{"op":"displace","object":"rock","strength":0.15,"scale":0.6,"seed":7}"#),
    op!("twist", "edit", op_twist, mutates, "Twist the mesh around an axis, progressively along its length.", [OBJ, req("angle", "number", "Total twist in degrees from one end to the other."), AXIS_Z], r#"{"op":"twist","object":"column","angle":90}"#),
    op!("taper", "edit", op_taper, mutates, "Scale the cross-section progressively along an axis.", [OBJ, req("factor", "number", "Scale at the far end of the axis; the near end stays at 1. 0 comes to a point."), AXIS_Z], r#"{"op":"taper","object":"leg","factor":0.5}"#),
    op!("bend", "edit", op_bend, mutates, "Bend the mesh into an arc along an axis. Needs subdivisions along that axis to look smooth.", [OBJ, req("angle", "number", "Total bend in degrees."), AXIS_Z], r#"{"op":"bend","object":"pipe","angle":90}"#),
    op!("boolean", "edit", op_boolean, mutates, "Combine solids: union fuses, difference cuts the tool out of the object, intersection keeps only the overlap. Both must be closed. The tool objects are consumed unless keep_tools is set.", [
        OBJ,
        req("mode", "string", "union, difference or intersection."),
        opt("tool", "string", "none", "The other object."),
        opt("tools", "string[]", "none", "Several other objects, applied in order."),
        opt("keep_tools", "boolean", "false", "Leave the tool objects in the scene."),
        opt("ngons", "boolean", "true", "Merge the coplanar triangles of the result back into polygons."),
    ], r#"{"op":"boolean","object":"body","tool":"hole","mode":"difference"}"#),
    op!("trim", "edit", op_trim, mutates, "Cut a solid with a plane, keep one side and cap the cut.", [
        OBJ,
        req("normal", "vec3", "Plane normal. The side it points to is kept."),
        opt("point", "vec3", "[0,0,0]", "A point on the plane."),
    ], r#"{"op":"trim","object":"sphere_1","normal":[0,0,1],"point":[0,0,0]}"#),
    op!("repair", "edit", op_repair, mutates, "One-step fix-up: weld, remove bad faces, fill holes, recalculate normals. Reports what each stage changed and the issues before and after.", [
        OBJ, opt("weld_distance", "number", "auto", "Merge distance for the weld stage."),
    ], r#"{"op":"repair","object":"scan"}"#),
    // ---- verify
    op!("scene", "verify", op_scene, reads, "List every object with its size, position and counts.", [], r#"{"op":"scene"}"#),
    op!("inspect", "verify", op_inspect, reads, "Full report: counts, bounding box, area, volume, centre of mass, topology flags, and every detected issue with element ids, locations and a suggested fix. Without an object it reports the whole scene and flags floating objects.", [
        opt("object", "string", "all objects", "Object to inspect."),
    ], r#"{"op":"inspect","object":"body"}"#),
    op!("faces", "verify", op_faces, reads, "List faces matching a selection with their id, centre, normal, area and side count. Use it to find what to select.", [
        OBJ, FACES, opt("limit", "integer", "40", "Maximum faces to list."),
    ], r#"{"op":"faces","object":"body","faces":{"side":"+z"}}"#),
    op!("measure", "verify", op_measure, reads, "Size and position of an object and, with `to`, the gap, overlap and offset between two objects.", [
        OBJ, opt("to", "string", "none", "Second object."),
    ], r#"{"op":"measure","object":"lid","to":"body"}"#),
    op!("render", "verify", op_render, reads, "Render a labelled multi-view preview PNG. Problems are drawn on the image: back faces in magenta, open edges in red, non-manifold edges in orange.", [
        opt("objects", "string[]", "all", "Objects to draw."),
        opt("object", "string", "none", "Draw a single object."),
        opt("views", "view[]|string", "[\"front\",\"right\",\"top\",\"iso\"]", "Views in the sheet: front, back, left, right, top, bottom, iso, or {\"azimuth\":deg,\"elevation\":deg}. Shortcuts: \"turntable\" (8 views around) and \"all\" (6 sides)."),
        opt("size", "integer", "512", "Pixels per view, 64 to 2048."),
        opt("wireframe", "boolean", "false", "Draw face edges to show topology."),
        opt("issues", "boolean", "true", "Draw the issue overlay."),
        opt("axes", "boolean", "true", "Draw the world axes at the origin."),
        opt("path", "string", "auto", "Output PNG path. Auto-numbered in the working directory when omitted."),
    ], r#"{"op":"render","views":["iso","front"],"wireframe":true}"#),
    // ---- io
    op!("import", "io", op_import, mutates, "Load a mesh file as one or more objects. STL and glTF triangles are welded back into a connected mesh.", [
        req("path", "string", "File to read: .glb, .obj, .stl or .ply."),
        opt("name", "string", "from file", "Object name (a number is appended when the file has several objects)."),
        opt("format", "string", "from extension", "glb, obj, stl or ply."),
        opt("up_axis", "string", "y for glb and obj, z for stl and ply", "Up axis of the file. Y-up files are converted to Z-up."),
    ], r#"{"op":"import","path":"part.stl"}"#),
    op!("export", "io", op_export, reads, "Write objects to a file. GLB for viewers and game engines, STL for 3D printing, OBJ and PLY for interchange.", [
        req("path", "string", "Output file: .glb, .obj, .stl or .ply."),
        opt("objects", "string[]", "all", "Objects to write."),
        opt("format", "string", "from extension", "glb, obj, stl or ply."),
        opt("up_axis", "string", "y for glb and obj, z for stl and ply", "Up axis to write."),
    ], r#"{"op":"export","path":"out/model.glb"}"#),
    // ---- session
    op!("undo", "session", op_undo, reads, "Undo the most recent changes.", [opt("steps", "integer", "1", "How many operations to undo.")], r#"{"op":"undo"}"#),
    op!("reset", "session", op_reset, mutates, "Delete every object. Can be undone.", [], r#"{"op":"reset"}"#),
    op!("ops", "session", op_ops, reads, "List operations, or describe one in full.", [opt("name", "string", "none", "Operation name, or \"selection\" for the face selection syntax.")], r#"{"op":"ops","name":"extrude"}"#),
];

pub fn ops() -> &'static [OpDef] {
    OPS
}

pub const SELECTION_DOC: &str = r#"Face selection has no stored state: each operation takes a `faces` query and resolves it against the mesh as it is at that moment.
  "all"                                  every face
  [3, 4, 9]                              face ids (they change after any topology edit; re-query with `faces`)
  {"side": "+z"}                         faces whose normal is within 45 degrees of +z (also -z, +x, -x, +y, -y)
  {"side": "+z", "extreme": true}        ...and that sit at the far +z end of the mesh (the true top)
  {"normal": [0,0,1], "angle": 10}       faces within `angle` degrees of a direction
  {"box": [[x0,y0,z0],[x1,y1,z1]]}       faces whose centre is inside the box
  {"area": {"min": 0.1, "max": 2}}       faces by area
  {"sides": 4}                           faces by vertex count
  {"and": [q, q]}  {"or": [q, q]}  {"not": q}
Keys inside one query object combine with AND, e.g. {"side": "+z", "box": [[-1,-1,0.9],[1,1,1.1]]}."#;

fn param_json(p: &P) -> Value {
    let mut v = json!({"name": p.name, "type": p.ty, "required": p.req, "doc": p.doc});
    if !p.req {
        v["default"] = json!(p.default);
    }
    v
}

pub fn op_json(d: &OpDef) -> Value {
    let params: Vec<Value> = d.params.iter().chain(if d.creates { CREATE_PARAMS.iter() } else { [].iter() }).map(param_json).collect();
    json!({
        "op": d.name, "group": d.group, "summary": d.summary, "changes_scene": d.mutates, "params": params,
        "example": serde_json::from_str::<Value>(d.example).unwrap_or(json!(d.example)),
    })
}

/// Machine-readable documentation: the whole catalogue, or one operation in full.
pub fn describe(name: Option<&str>) -> Result<Value, String> {
    match name {
        Some("selection") => Ok(json!({"topic": "selection", "doc": SELECTION_DOC})),
        Some(n) => OPS.iter().find(|d| d.name == n).map(op_json).ok_or_else(|| {
            format!("unknown operation '{n}'{}", crate::session::closest(n, OPS.iter().map(|d| d.name)).map(|c| format!(". Did you mean '{c}'?")).unwrap_or_default())
        }),
        None => {
            let mut groups: Vec<(&str, Vec<Value>)> = Vec::new();
            for d in OPS {
                let sig: Vec<String> = d.params.iter().map(|p| if p.req { p.name.to_string() } else { format!("{}?", p.name) }).collect();
                let entry = json!({"op": d.name, "params": sig.join(", "), "summary": d.summary});
                match groups.iter_mut().find(|g| g.0 == d.group) {
                    Some(g) => g.1.push(entry),
                    None => groups.push((d.group, vec![entry])),
                }
            }
            let g: serde_json::Map<String, Value> = groups.into_iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
            Ok(json!({
                "conventions": CONVENTIONS,
                "groups": g,
                "create_ops_also_accept": CREATE_PARAMS.iter().map(param_json).collect::<Vec<_>>(),
                "more": "call ops with a name for full parameter docs and an example; name \"selection\" explains face queries",
            }))
        }
    }
}

pub const CONVENTIONS: &str = "Z is up, right-handed; the front view looks along +Y. Units are unitless (treat as metres). Angles are degrees. Every operation is a JSON object {\"op\": name, ...params}. Objects are addressed by unique name. There is no selection, mode or active object: each operation names its target and its faces. Every change returns a health summary (size, watertight, issues), and unknown or misspelt parameters are errors.";
