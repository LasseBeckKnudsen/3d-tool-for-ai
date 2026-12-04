//! The operation table: every operation an agent can call, with its parameters,
//! documentation and implementation. `ops()` is the single source of truth for
//! validation, `kiln ops`, the MCP tool descriptions and the reference page.

use crate::analysis::{self, v3json};
use crate::boolean::{self, BoolOp};
use crate::mesh::{Mesh, V3};
use crate::ops as mo;
use crate::primitives as prim;
use crate::handlers2 as h2;
use crate::handlers3 as h3;
use crate::handlers4 as h4;
use crate::render::{self, Mode, RenderObject, RenderOpts, View};
use crate::select::select_faces;
use crate::session::{opt, req, Args, KilnError, OpDef, Session, CREATE_PARAMS, P, R};
use glam::{DMat4, DQuat, EulerRot};
use serde_json::{json, Value};

const MAX_FACES: usize = 4_000_000;

pub(crate) fn err(code: &'static str, msg: impl Into<String>) -> KilnError {
    KilnError::new(code, msg)
}

pub(crate) fn guard(op: &str, faces: usize) -> Result<(), KilnError> {
    if faces > MAX_FACES {
        return Err(err("E_TOO_BIG", format!("{op} would produce about {faces} faces; the limit is {MAX_FACES}")).hint("lower the segment, level or count parameters"));
    }
    Ok(())
}

pub(crate) fn rot_matrix(deg: V3) -> DMat4 {
    DMat4::from_quat(DQuat::from_euler(EulerRot::ZYX, deg.z.to_radians(), deg.y.to_radians(), deg.x.to_radians()))
}

pub(crate) fn done(s: &Session, a: &Args, name: &str, extra: Value) -> R {
    let mut v = json!({"op": a.op, "object": name});
    if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
        for (k, val) in e {
            o.insert(k.clone(), val.clone());
        }
    }
    v["result"] = s.brief(name);
    Ok(v)
}

pub(crate) fn create(s: &mut Session, a: &Args, prefix: &str, mut mesh: Mesh) -> R {
    guard(a.op, mesh.num_faces())?;
    if let Some(r) = a.vec3("rotate")? {
        mesh.transform(&rot_matrix(r));
    }
    match a.str("anchor")? {
        None | Some("origin") => {}
        Some(mode @ ("bottom" | "center" | "top" | "left" | "right" | "front" | "back")) => {
            if let Some((lo, hi)) = mesh.bbox() {
                let c = (lo + hi) * 0.5;
                let shift = match mode {
                    "bottom" => V3::new(c.x, c.y, lo.z),
                    "top" => V3::new(c.x, c.y, hi.z),
                    "left" => V3::new(lo.x, c.y, c.z),
                    "right" => V3::new(hi.x, c.y, c.z),
                    "front" => V3::new(c.x, lo.y, c.z),
                    "back" => V3::new(c.x, hi.y, c.z),
                    _ => c,
                };
                for p in &mut mesh.positions {
                    *p -= shift;
                }
            }
        }
        Some(o) => return Err(err("E_PARAM", format!("{}: anchor must be \"origin\", \"center\", \"bottom\", \"top\", \"left\", \"right\", \"front\" or \"back\", got \"{o}\"", a.op))),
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
pub(crate) fn faces(s: &Session, a: &Args, name: &str) -> Result<Vec<bool>, KilnError> {
    let m = s.mesh(name)?;
    let q = a.get("faces").cloned().unwrap_or(json!("all"));
    let sel = select_faces(m, &q).map_err(|e| err("E_SELECTION", format!("{}: {e}", a.op)))?;
    if !sel.iter().any(|b| *b) {
        return Err(err("E_SELECTION_EMPTY", format!("{}: the selection {q} matched 0 of {} faces", a.op, m.num_faces()))
            .hint(format!("faces by direction on '{name}': {}. Call `faces` to list them", direction_histogram(m))));
    }
    Ok(sel)
}

pub(crate) fn direction_histogram(m: &Mesh) -> String {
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

pub(crate) fn object_name<'a>(a: &Args<'a>) -> Result<&'a str, KilnError> {
    a.str_req("object")
}

// ------------------------------------------------------------------ create

/// Name the faces of a fresh primitive by where they point, so agents can say "top"
/// instead of working out ids. `sides` names the six directions separately (boxes).
fn name_by_direction(m: &mut Mesh, sides: bool) {
    let nf = m.num_faces();
    let mut tags = vec![0u32; nf];
    for f in 0..nf {
        let n = m.face_normal(f);
        let name = if n.z > 0.99 {
            "top"
        } else if n.z < -0.99 {
            "bottom"
        } else if !sides {
            "side"
        } else if n.x > 0.99 {
            "right"
        } else if n.x < -0.99 {
            "left"
        } else if n.y > 0.99 {
            "back"
        } else if n.y < -0.99 {
            "front"
        } else {
            continue;
        };
        tags[f] = m.tag_id(name);
    }
    m.face_tag = tags;
}

/// Run an edit that keeps the existing faces first and in order, carrying their names over.
fn keeping_names<T>(s: &mut Session, name: &str, f: impl FnOnce(&mut Mesh) -> T) -> Result<T, KilnError> {
    let m = s.mesh_mut(name)?;
    let nf = m.num_faces();
    let (tags, names) = (std::mem::take(&mut m.face_tag), std::mem::take(&mut m.tag_names));
    let r = f(m);
    if tags.len() == nf && m.num_faces() >= nf {
        m.face_tag = tags;
        m.face_tag.resize(m.num_faces(), 0);
        m.tag_names = names;
    }
    Ok(r)
}

/// Between a box and an ellipsoid: every point of a sphere pushed out toward the box by a chosen amount.
fn op_rounded_box(s: &mut Session, a: &Args) -> R {
    let size = a.vec3_or_scalar("size")?.unwrap_or(V3::ONE);
    if size.min_element() <= 0.0 {
        return Err(err("E_PARAM", "rounded_box: every size component must be greater than 0"));
    }
    let round = a.num_or("roundness", 0.5)?.clamp(0.08, 1.0);
    let seg = a.int_or("segments", 4)?.clamp(2, 32) as u32;
    let top = a.vec3_or_scalar("top")?.unwrap_or(V3::ONE);
    guard("rounded_box", (seg * seg * 6) as usize)?;
    // A cube's grid keeps edge loops where the box's edges are, however round it gets.
    let mut m = prim::cuboid(V3::splat(2.0), [seg, seg, seg]);
    let k = 2.0 / round;
    for p in &mut m.positions {
        let norm = (p.x.abs().powf(k) + p.y.abs().powf(k) + p.z.abs().powf(k)).powf(1.0 / k);
        let q = *p / norm.max(1e-12);
        // `top` narrows (or widens) the upper end: a cabin, a tapering torso, a wedge nose.
        let f = (q.z + 1.0) * 0.5;
        *p = V3::new(q.x * (1.0 + (top.x - 1.0) * f), q.y * (1.0 + (top.y - 1.0) * f), q.z) * size * 0.5;
    }
    let mut v = create(s, a, "rounded_box", m)?;
    v["note"] = json!("smooth shading suits it: {\"op\":\"shade\",\"object\":NAME,\"angle\":60}. Overlap several (body, cabin, fenders) and they read as one soft form without a boolean");
    Ok(v)
}

fn op_box(s: &mut Session, a: &Args) -> R {
    let size = a.vec3_or_scalar("size")?.unwrap_or(V3::ONE);
    if size.min_element() <= 0.0 {
        return Err(err("E_PARAM", "box: every size component must be greater than 0"));
    }
    let seg = a.vec3_or_scalar("segments")?.unwrap_or(V3::ONE);
    let sg = [seg.x.max(1.0) as u32, seg.y.max(1.0) as u32, seg.z.max(1.0) as u32];
    guard("box", 2 * (sg[0] * sg[1] + sg[1] * sg[2] + sg[0] * sg[2]) as usize)?;
    let mut m = prim::cuboid(size, sg);
    name_by_direction(&mut m, true);
    create(s, a, "box", m)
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
    let (r, seg) = (a.pos("radius", 0.5)?, a.int_or("segments", 20)?.clamp(3, 1024));
    let rings = a.int_or("rings", seg / 2)?.clamp(2, 1024);
    create(s, a, "sphere", prim::uv_sphere(r, seg, rings))
}
fn op_icosphere(s: &mut Session, a: &Args) -> R {
    create(s, a, "icosphere", prim::icosphere(a.pos("radius", 0.5)?, a.int_or("subdivisions", 2)?.min(6)))
}
fn op_cylinder(s: &mut Session, a: &Args) -> R {
    let r = a.pos("radius", 0.5)?;
    let mut m = prim::frustum(r, r, a.pos("height", 1.0)?, a.int_or("segments", 20)?.clamp(3, 2048), a.bool_or("caps", true)?);
    name_by_direction(&mut m, false);
    create(s, a, "cylinder", m)
}
fn op_cone(s: &mut Session, a: &Args) -> R {
    let (r1, r2) = (a.num_or("radius", 0.5)?, a.num_or("top_radius", 0.0)?);
    if r1 < 0.0 || r2 < 0.0 || (r1 <= 0.0 && r2 <= 0.0) {
        return Err(err("E_PARAM", "cone: radius and top_radius must be non-negative and not both zero"));
    }
    let mut m = prim::frustum(r1, r2, a.pos("height", 1.0)?, a.int_or("segments", 20)?.clamp(3, 2048), a.bool_or("caps", true)?);
    name_by_direction(&mut m, false);
    create(s, a, "cone", m)
}
fn op_torus(s: &mut Session, a: &Args) -> R {
    let (maj, min) = (a.pos("radius", 0.5)?, a.pos("tube_radius", 0.15)?);
    if min >= maj {
        return Err(err("E_PARAM", "torus: tube_radius must be smaller than radius, or the ring intersects itself"));
    }
    create(s, a, "torus", prim::torus(maj, min, a.int_or("segments", 28)?.clamp(3, 1024), a.int_or("tube_segments", 10)?.clamp(3, 512)))
}
fn op_capsule(s: &mut Session, a: &Args) -> R {
    let m = prim::capsule(a.pos("radius", 0.25)?, a.pos("height", 1.0)?, a.int_or("segments", 16)?.clamp(3, 512), a.int_or("rings", 5)?.clamp(1, 128));
    create(s, a, "capsule", m)
}

pub(crate) fn points2(a: &Args, key: &str) -> Result<Vec<(f64, f64)>, KilnError> {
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
    let mut pts = crate::curves::curve_points2(a, pts, true)?;
    pts.dedup();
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
    // Height 0 makes a card: the outline as one flat sheet seen from both sides (petals, leaves, flags, signs).
    let card = h == 0.0;
    let mut m = prim::prism(&pts, if card { 1.0 } else { h });
    if card {
        let keep: Vec<bool> = (0..m.num_faces()).map(|f| m.face_normal(f).z > 0.5).collect();
        m.retain_faces(|f| keep[f]);
        m.compact();
        for p in &mut m.positions {
            p.z = 0.0;
        }
    }
    // Side and front profiles: draw the outline in the plane you see it in and extrude across.
    match a.str("axis")?.unwrap_or("z") {
        "z" => {}
        "y" => {
            for p in &mut m.positions {
                *p = V3::new(p.x, p.z - h * 0.5, p.y);
            }
            m.flip();
        }
        "x" => {
            for p in &mut m.positions {
                *p = V3::new(p.z - h * 0.5, p.x, p.y);
            }
        }
        o => return Err(err("E_PARAM", format!("prism: axis must be x, y or z, got \"{o}\""))),
    }
    name_by_direction(&mut m, false);
    let mut r = create(s, a, "prism", m)?;
    if card {
        if let Some(i) = r["object"].as_str().and_then(|n| s.scene.index(n)) {
            s.scene.objects[i].1.mat.double_sided = true;
        }
        r["note"] = json!("height 0 made a flat card: one sheet, drawn from both sides, the cheapest way to make a petal, leaf or flag. `bend` or `reshape` gives it a curve; booleans and bevels need a solid, so give it a height for those");
    }
    Ok(r)
}
fn op_lathe(s: &mut Session, a: &Args) -> R {
    let pts = points2(a, "profile")?;
    if pts.len() < 2 {
        return Err(err("E_PARAM", "lathe: profile needs at least 2 [radius, z] points"));
    }
    let lathe_closed = a.bool_or("closed", false)?;
    let mut pts = crate::curves::curve_points2(a, pts, lathe_closed)?;
    pts.dedup();
    if a.bool_or("curve", false)? {
        // A curve can swing a hair past the axis between two points on it.
        for p in &mut pts {
            p.0 = p.0.max(0.0);
        }
    }
    if pts.iter().any(|p| p.0 < 0.0) {
        return Err(err("E_PARAM", "lathe: profile radii must not be negative"));
    }
    let seg = a.int_or("segments", 20)?.clamp(3, 2048);
    guard("lathe", pts.len() * seg as usize)?;
    let closed = a.bool_or("closed", false)?;
    if closed && pts.len() < 3 {
        return Err(err("E_PARAM", "lathe: a closed profile needs at least 3 points"));
    }
    let mut m = prim::lathe(&pts, seg, a.num_or("angle", 360.0)?, a.bool_or("caps", true)?, closed);
    // Lying down: the profile's z runs along x or y instead (barrels, axles, wheels on their axle, scopes).
    match a.str("axis")?.unwrap_or("z") {
        "z" => {}
        "x" => m.positions.iter_mut().for_each(|p| *p = V3::new(p.z, p.y, -p.x)),
        "y" => m.positions.iter_mut().for_each(|p| *p = V3::new(p.x, p.z, -p.y)),
        o => return Err(err("E_PARAM", format!("lathe: 'axis' is x, y or z, got \"{o}\""))),
    }
    create(s, a, "lathe", m)
}
fn op_tube(s: &mut Session, a: &Args) -> R {
    let mut path = points3(a, "path")?;
    path.dedup();
    if path.len() < 2 {
        return Err(err("E_PARAM", "tube: path needs at least 2 distinct points"));
    }
    let smooth = a.int_or("smooth", 0)?.min(5);
    let closed = a.bool_or("closed", false)?;
    let orig = path.clone();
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
    // Ribs: lengthwise ridges round the tube that follow it through every bend (cactus, column flutes, pumpkin).
    let ribs = a.int_or("ribs", 0)?.clamp(0, 64) as u32;
    let rib_depth = a.num_or("rib_depth", 0.12)?.clamp(-0.6, 0.6);
    let seg = a.int_or("segments", if ribs > 0 { ribs * 2 } else { 10 })?.clamp(3, 512);
    if ribs > 0 && seg % ribs != 0 {
        return Err(err("E_PARAM", format!("tube: with {ribs} ribs, 'segments' must be a multiple of {ribs} ({} gives sharp ridges, {} rounder ones)", ribs * 2, ribs * 4)));
    }
    guard("tube", path.len() * seg as usize)?;
    let radius = a.pos("radius", 0.1)?;
    let radii: Vec<f64> = match a.get("radii") {
        None => vec![radius; path.len()],
        Some(v) => {
            let ctl: Vec<f64> = v.as_array().and_then(|l| l.iter().map(|x| x.as_f64().filter(|r| *r >= 0.0)).collect()).filter(|l: &Vec<f64>| l.len() >= 2 && l.iter().any(|r| *r > 0.0))
                .ok_or_else(|| err("E_PARAM", "tube: 'radii' must be a list of 2 or more numbers, 0 or larger, spread evenly from the start of the path to its end"))?;
            // 0 means a point: keep a hair of width so the tip stays a closed, valid surface.
            let hair = ctl.iter().cloned().fold(0.0, f64::max) * 0.01;
            let ctl: Vec<f64> = ctl.into_iter().map(|r| r.max(hair)).collect();
            // Spread the control radii along the path by distance.
            let mut dist = vec![0.0];
            for w in path.windows(2) {
                dist.push(dist.last().unwrap() + (w[1] - w[0]).length());
            }
            let total = dist.last().copied().unwrap_or(1.0).max(1e-12);
            // One radius per path point sits AT that point; any other count is spread evenly by distance.
            let knots: Vec<f64> = if ctl.len() == orig.len() && !closed {
                let mut k = vec![0.0];
                for w in orig.windows(2) {
                    k.push(k.last().unwrap() + (w[1] - w[0]).length());
                }
                let t = k.last().copied().unwrap_or(1.0).max(1e-12);
                k.iter().map(|x| x / t).collect()
            } else {
                (0..ctl.len()).map(|i| i as f64 / (ctl.len() - 1) as f64).collect()
            };
            dist.iter().map(|d| {
                let f = (d / total).clamp(0.0, 1.0);
                let i = knots.iter().rposition(|k| *k <= f).unwrap_or(0).min(ctl.len() - 2);
                let span = (knots[i + 1] - knots[i]).max(1e-12);
                ctl[i] + (ctl[i + 1] - ctl[i]) * ((f - knots[i]) / span).clamp(0.0, 1.0)
            }).collect()
        }
    };
    let flat = a.num_or("flat", 1.0)?;
    if !(0.02..=1.0).contains(&flat) {
        return Err(err("E_PARAM", "tube: 'flat' is thickness divided by width, from 0.02 to 1 (1 is round)").hint("for a tube wider than it is thick give a `flat` below 1 and set which way the width lies with `wide`: [x, y, z]"));
    }
    let wide = a.vec3("wide")?;
    // A bend tighter than the tube is thick folds the inside of the bend through itself.
    let mut tight = 0;
    for i in 1..path.len().saturating_sub(1) {
        let (u, w) = (path[i] - path[i - 1], path[i + 1] - path[i]);
        let ang = u.angle_between(w);
        if ang > 0.35 && u.length().min(w.length()) / (2.0 * (ang * 0.5).tan()) < radii[i] * 0.9 {
            tight += 1;
        }
    }
    let mut mesh = prim::tube_flat(&path, &radii, seg, closed, a.bool_or("caps", true)?, flat, wide);
    if ribs > 0 {
        let rmax = radii.iter().cloned().fold(0.0, f64::max).max(1e-12);
        for (i, c) in path.iter().enumerate() {
            // Fade the ribs out where the tube closes to a tip, so a dome does not fold.
            let fade = (radii[i.min(radii.len() - 1)] / rmax * 1.6).min(1.0);
            for k in 0..seg {
                let p = &mut mesh.positions[(i as u32 * seg + k) as usize];
                let f = 1.0 + rib_depth * fade * ((std::f64::consts::TAU * k as f64 / seg as f64 * ribs as f64).cos() - 1.0) * 0.5 * 2.0;
                *p = *c + (*p - *c) * f.max(0.05);
            }
        }
    }
    let mut v = create(s, a, "tube", mesh)?;
    if flat < 0.95 {
        let t0 = (path[1] - path[0]).normalize_or_zero();
        let w0 = wide.map(|w| w - t0 * w.dot(t0)).filter(|w| w.length() > 1e-6).unwrap_or(if t0.z.abs() < 0.9995 { t0.cross(V3::Z) } else { V3::X }).normalize_or_zero();
        let r = |x: f64| (x * 100.0).round() / 100.0;
        v["width_runs"] = json!({"direction_at_start": [r(w0.x), r(w0.y), r(w0.z)], "note": "the flat side faces square to this and to the path. Pass \"wide\": [x, y, z] to turn it: for a leaf, the level direction across the leaf"});
    }
    if tight > 0 {
        v["warning"] = json!(format!("the path bends tighter than the tube is thick at {tight} point(s), so the inside of the bend folds through itself. Spread the bend over more path points (a quarter turn needs 3 or 4), move the points further apart, or add \"smooth\": 2"));
    }
    Ok(v)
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
    for n in expand_names(s, a.op, a.strings("objects")?.unwrap_or_default())? {
        pts.extend_from_slice(&s.mesh(&n)?.positions);
    }
    if pts.len() < 4 {
        return Err(err("E_PARAM", "hull: give at least 4 points via 'points' and/or 'objects'"));
    }
    let m = boolean::convex_hull(&pts).map_err(|e| err("E_GEOMETRY", e))?;
    create(s, a, "hull", mo::merge_coplanar(&m, 0.5))
}

// ------------------------------------------------------------------ object

/// 'object' or 'objects'; a name ending in * matches every object that starts with the part before it.
pub(crate) fn group_names(s: &Session, a: &Args) -> Result<Vec<String>, KilnError> {
    let given = match (a.str("object")?, a.strings("objects")?) {
        (Some(o), None) => vec![o.to_string()],
        (None, Some(l)) if !l.is_empty() => l,
        _ => return Err(err("E_MISSING_PARAM", format!("{}: give 'object' or 'objects'", a.op))),
    };
    expand_names(s, a.op, given)
}

/// Resolve names with * wildcards (anywhere in the name) against the scene; plain names must exist.
pub(crate) fn expand_names(s: &Session, op: &str, given: Vec<String>) -> Result<Vec<String>, KilnError> {
    // `*` matches any run of characters: "leaf*", "*_trim", "fl*_c".
    fn glob(pat: &str, name: &str) -> bool {
        let parts: Vec<&str> = pat.split('*').collect();
        let (first, last) = (parts[0], parts[parts.len() - 1]);
        if !name.starts_with(first) || name.len() < first.len() + last.len() || !name[first.len()..].ends_with(last) {
            return false;
        }
        let mut rest = &name[first.len()..name.len() - last.len()];
        for mid in &parts[1..parts.len() - 1] {
            match rest.find(mid) {
                Some(i) => rest = &rest[i + mid.len()..],
                None => return false,
            }
        }
        true
    }
    let mut names: Vec<String> = Vec::new();
    for g in given {
        if g.contains('*') {
            let hits: Vec<String> = s.scene.names().into_iter().filter(|n| glob(&g, n)).collect();
            if hits.is_empty() {
                return Err(err("E_NOT_FOUND", format!("{op}: no object name matches '{g}'")).hint(format!("objects: {}", s.scene.names().join(", "))));
            }
            names.extend(hits);
        } else {
            s.mesh(&g)?;
            names.push(g);
        }
    }
    let mut seen = std::collections::HashSet::new();
    names.retain(|n| seen.insert(n.clone()));
    Ok(names)
}

fn op_transform(s: &mut Session, a: &Args) -> R {
    let names = group_names(s, a)?;
    let mut bounds: Option<(V3, V3)> = None;
    for n in &names {
        if let Some((l, h)) = s.mesh(n)?.bbox() {
            bounds = Some(bounds.map_or((l, h), |(a, b)| (a.min(l), b.max(h))));
        }
    }
    let (lo, hi) = bounds.ok_or_else(|| err("E_GEOMETRY", "transform: the object has no vertices"))?;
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
    // A turn about any direction, after `rotate`: rolls a tilted part about its own length.
    let mut spin = DMat4::IDENTITY;
    if let Some(ax) = a.vec3("axis")? {
        if ax.length() < 1e-9 {
            return Err(err("E_PARAM", "transform: 'axis' must not be [0,0,0]"));
        }
        if !a.has("angle") {
            return Err(err("E_PARAM", "transform: 'axis' needs 'angle' (degrees)"));
        }
        spin = DMat4::from_axis_angle(ax.normalize(), a.num_or("angle", 0.0)?.to_radians());
    } else if a.has("angle") {
        return Err(err("E_PARAM", "transform: 'angle' needs 'axis', the direction to turn about, e.g. [0,1,0]").hint("for turns about the world axes use \"rotate\": [x, y, z]"));
    }
    // Point one of the object's axes along a direction: a leaf built along +z laid out toward [1,0,0.5].
    if let Some(to) = a.vec3("aim")? {
        let from = match a.str("aim_axis")?.unwrap_or("z") { "x" => V3::X, "y" => V3::Y, "z" => V3::Z, "-x" => -V3::X, "-y" => -V3::Y, "-z" => -V3::Z, o => return Err(err("E_PARAM", format!("transform: 'aim_axis' is x, y, z, -x, -y or -z, got \"{o}\""))) };
        if to.length() < 1e-9 {
            return Err(err("E_PARAM", "transform: 'aim' must not be [0,0,0]"));
        }
        let to = to.normalize();
        let mut q = glam::DQuat::from_rotation_arc(from, to);
        // Then roll about the aim direction so a second axis (the flat side of a leaf, the top of a wing) looks where asked.
        if let Some(face) = a.vec3("face")? {
            let fa = match a.str("face_axis")?.unwrap_or("-y") { "x" => V3::X, "y" => V3::Y, "z" => V3::Z, "-x" => -V3::X, "-y" => -V3::Y, "-z" => -V3::Z, o => return Err(err("E_PARAM", format!("transform: 'face_axis' is x, y, z, -x, -y or -z, got \"{o}\""))) };
            let cur = q * fa;
            let (c, t) = (cur - to * cur.dot(to), face - to * face.dot(to));
            if c.length() < 1e-6 {
                return Err(err("E_PARAM", "transform: 'face_axis' must differ from 'aim_axis' (one runs along the part, the other across it)"));
            }
            if t.length() > 1e-9 {
                let (c, t) = (c.normalize(), t.normalize());
                let ang = c.cross(t).dot(to).atan2(c.dot(t));
                q = glam::DQuat::from_axis_angle(to, ang) * q;
            }
        }
        spin = spin * DMat4::from_quat(q);
    } else if a.has("face") {
        return Err(err("E_PARAM", "transform: 'face' goes with 'aim': aim sets where the part's length points, face then rolls it about that direction"));
    }
    if scale == V3::ONE && rot == V3::ZERO && translate == V3::ZERO && spin == DMat4::IDENTITY {
        return Err(err("E_NO_OP", "transform: nothing to do").hint("give at least one of translate, move_to, rotate, scale"));
    }
    let mat = DMat4::from_translation(pivot + translate) * spin * rot_matrix(rot) * DMat4::from_scale(scale) * DMat4::from_translation(-pivot);
    for n in &names {
        s.mesh_mut(n)?.transform(&mat);
    }
    if names.len() == 1 {
        // Say where the turn or scale happened: the default (the object's own centre) surprises when the origin was meant.
        let extra = if (rot != V3::ZERO || scale != V3::ONE || spin != DMat4::IDENTITY) && a.get("pivot").is_none() {
            json!({"pivot_used": [(pivot.x * 1e4).round() / 1e4, (pivot.y * 1e4).round() / 1e4, (pivot.z * 1e4).round() / 1e4], "pivot_note": "rotated and scaled about the object's own centre; pass \"pivot\": \"origin\" (or a point) to swing it about another place, e.g. to mirror a part to the other side of a model"})
        } else {
            json!({})
        };
        return done(s, a, &names[0], extra);
    }
    let (mut l2, mut h2) = (V3::splat(f64::MAX), V3::splat(f64::MIN));
    for n in &names {
        if let Some((l, h)) = s.mesh(n)?.bbox() {
            l2 = l2.min(l);
            h2 = h2.max(h);
        }
    }
    Ok(json!({"op": a.op, "objects": names, "moved_as_one": true, "bbox": {"min": v3json(l2), "max": v3json(h2)}}))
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
    // The other side of a symmetric model: flip the copy across a plane through the origin (or `mirror_at`).
    if let Some(ax) = a.str("mirror")? {
        let k = match ax { "x" => 0, "y" => 1, "z" => 2, o => return Err(err("E_PARAM", format!("duplicate: 'mirror' is \"x\", \"y\" or \"z\", the axis the copy is flipped along, got \"{o}\""))) };
        let at = a.num_or("mirror_at", 0.0)?;
        for p in &mut mesh.positions {
            p[k] = 2.0 * at - p[k];
        }
        mesh.flip();
    }
    let (shade, mat) = (s.scene.objects[i].1.shade, s.scene.objects[i].1.mat.clone());
    let name = s.add(a.str("name")?, src, mesh, color, a.bool_or("replace", false)?)?;
    let j = s.scene.index(&name).unwrap();
    s.scene.objects[j].1.shade = shade;
    s.scene.objects[j].1.mat = mat;
    done(s, a, &name, json!({"source": src}))
}

fn op_delete(s: &mut Session, a: &Args) -> R {
    // A wildcard that matches nothing is not an error here: scripts clear "old_*" before rebuilding.
    let given = match (a.str("object")?, a.strings("objects")?) {
        (Some(o), None) => vec![o.to_string()],
        (None, Some(l)) if !l.is_empty() => l,
        _ => return Err(err("E_MISSING_PARAM", "delete: give 'object' or 'objects'")),
    };
    let all = s.scene.names();
    let (live, empty): (Vec<String>, Vec<String>) = given.into_iter().partition(|g| g.strip_suffix('*').map_or(true, |p| all.iter().any(|n| n.starts_with(p))));
    let names = if live.is_empty() { Vec::new() } else { expand_names(s, a.op, live)? };
    for n in &names {
        s.remove(n)?;
    }
    if !empty.is_empty() {
        return Ok(json!({"op": "delete", "deleted": names, "matched_nothing": empty, "remaining": s.scene.names()}));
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
    let c = a.color("color")?;
    // Several objects at once: `objects`, or a * pattern in `object`. Whole objects only.
    if a.has("objects") || a.str("object")?.map_or(false, |o| o.contains('*')) {
        if a.has("faces") {
            return Err(err("E_PARAM", "color: `faces` works on one object at a time").hint("name a single object with `object`"));
        }
        let names = expand_names(s, a.op, a.strings("objects")?.or(a.str("object")?.map(|o| vec![o.to_string()])).unwrap_or_default())?;
        for n in &names {
            let i = s.scene.index(n).ok_or_else(|| s.not_found(n))?;
            s.scene.objects[i].1.color = c;
        }
        return Ok(json!({"op": "color", "objects": names, "color": c}));
    }
    let name = object_name(a)?;
    if a.has("faces") {
        // Colour is per object, so coloured faces move into an object of their own.
        let sel = faces(s, a, name)?;
        let n = sel.iter().filter(|b| **b).count();
        if n == 0 || n == sel.len() {
            return Err(err("E_PARAM", format!("color: the selection matches {n} of {} faces; it must take some but not all (leave 'faces' out to colour the whole object)", sel.len())));
        }
        let mut part = s.mesh(name)?.clone();
        part.retain_faces(|f| sel[f]);
        part.compact();
        let m = s.mesh_mut(name)?;
        m.retain_faces(|f| !sel[f]);
        m.compact();
        let i = s.scene.index(name).ok_or_else(|| s.not_found(name))?;
        let (shade, mat) = (s.scene.objects[i].1.shade, s.scene.objects[i].1.mat.clone());
        // The default name counts up, so colouring a second set of faces does not clash with the first.
        let mut auto = format!("{name}_colored");
        let mut k = 2;
        while s.scene.index(&auto).is_some() {
            auto = format!("{name}_colored_{k}");
            k += 1;
        }
        let new = s.add(Some(a.str("as")?.unwrap_or(&auto)), "part", part, c, a.bool_or("replace", false)?)?;
        let j = s.scene.index(&new).unwrap();
        s.scene.objects[j].1.shade = shade;
        s.scene.objects[j].1.mat = mat;
        // Both pieces are open sheets now: draw them from both sides, and `review` treats that as intended.
        s.scene.objects[j].1.mat.double_sided = true;
        s.scene.objects[i].1.mat.double_sided = true;
        return Ok(json!({"op": "color", "object": name, "color": c, "faces_moved": n, "new_object": new, "note": format!("colour is per object, so those faces are now the object '{new}' in the same place; '{name}' keeps the rest. Both are open where they were cut apart, which is fine for a game asset: do it after booleans, bevels and other edits that need a closed solid")}));
    }
    let i = s.scene.index(name).ok_or_else(|| s.not_found(name))?;
    s.scene.objects[i].1.color = c;
    Ok(json!({"op": "color", "object": name, "color": c}))
}

fn op_join(s: &mut Session, a: &Args) -> R {
    let names = expand_names(s, a.op, a.strings("objects")?.unwrap_or_default())?;
    if names.len() == 1 {
        // Nothing to join: a pattern that matched one object is not worth failing a whole batch over.
        return done(s, a, &names[0].clone(), json!({"note": "only one object matched, so nothing was joined"}));
    }
    if names.is_empty() {
        return Err(err("E_PARAM", "join: 'objects' needs object names"));
    }
    let mut out = Mesh::new();
    let mut color = None;
    let mut colors: Vec<[f32; 3]> = Vec::new();
    for (i, n) in names.iter().enumerate() {
        if names[..i].contains(n) {
            return Err(err("E_PARAM", format!("join: '{n}' is listed twice")));
        }
        out.append(s.mesh(n)?);
        if let Some(j) = s.scene.index(n) {
            let c = s.scene.color_of(j);
            if !colors.contains(&c) {
                colors.push(c);
            }
        }
        if i == 0 {
            color = s.scene.objects[s.scene.index(n).unwrap()].1.color;
        }
    }
    let target = a.str("name")?.unwrap_or(&names[0]).to_string();
    let shade = s.scene.objects[s.scene.index(&names[0]).unwrap()].1.shade;
    let mat = s.scene.objects[s.scene.index(&names[0]).unwrap()].1.mat.clone();
    for n in &names {
        s.remove(n)?;
    }
    let name = s.add(Some(&target), "joined", out, color, false)?;
    // The joined object keeps the first object's shading, as it keeps its colour.
    let i = s.scene.index(&name).unwrap();
    s.scene.objects[i].1.shade = shade;
    s.scene.objects[i].1.mat = mat;
    let mut extra = json!({"note": "shells are combined but not fused; use boolean union to fuse overlapping parts into one solid"});
    if colors.len() > 1 {
        extra["warning"] = json!(format!("the joined parts had {} different colours and an object has one colour: everything now has the colour of '{}'. `undo` and keep differently coloured parts as separate objects; `export` with \"merge\": true combines same-coloured objects in the file", colors.len(), names[0]));
    }
    done(s, a, &name, extra)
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
    let r = keeping_names(s, name, |m| mo::extrude(m, &sel, dir, individual, keep))?;
    done(s, a, name, json!({"moved_faces": cap_ids(&r.moved_faces), "side_faces": cap_ids(&r.side_faces)}))
}

pub(crate) fn cap_ids(ids: &[u32]) -> Value {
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
    let depth = a.num_or("depth", 0.0)?;
    let rims = keeping_names(s, name, |m| mo::inset(m, &sel, t, depth))?;
    let inner: Vec<u32> = sel.iter().enumerate().filter(|(_, b)| **b).map(|(i, _)| i as u32).collect();
    done(s, a, name, json!({"inner_faces": cap_ids(&inner), "rim_faces": cap_ids(&rims)}))
}

fn op_bevel(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let width = a.pos("width", 0.0)?;
    let segments = a.int_or("segments", 1)?.clamp(1, 3);
    let angle = a.num_or("angle", 30.0)?;
    let before = s.report(name, false)?;
    if !before.watertight || !before.consistent_winding {
        return Err(err("E_GEOMETRY", "bevel: needs a closed mesh with consistent normals and no non-manifold edges").hint("run `inspect`, then `repair`, `weld`, `fill_holes` or `recalc_normals`"));
    }
    let src = s.mesh(name)?.clone();
    let mut m = src.clone();
    let shortest = m.edges().iter().map(|e| (m.positions[e[0].a as usize] - m.positions[e[0].b as usize]).length()).fold(f64::INFINITY, f64::min);
    // One attempt at a given width; None when the result folds or is worse than the input.
    let attempt = |width: f64| -> Option<Mesh> {
        let mut m = src.clone();
        // Extra segments re-bevel the new edges with a shrinking width, which rounds the corner.
        let (mut w, mut ang) = (width, angle);
        for _ in 0..segments {
            m = mo::bevel(&m, w, ang)?;
            // Kept under the inradius of the small corner faces the previous pass made, or they fold.
            w *= 0.3;
            ang = (ang * 0.5).max(8.0);
        }
        // Never hand back a mesh that is worse than the one we were given.
        let after = analysis::analyze(&m, &analysis::Options { self_intersections: m.num_triangles() <= 60_000, max_samples: 0 });
        (after.watertight && after.consistent_winding && after.errors() <= before.errors()).then_some(m)
    };
    m = match attempt(width) {
        Some(m) => m,
        None => {
            // Find the widest bevel that does work, so the caller is not left guessing.
            let mut best: Option<f64> = None;
            if src.num_triangles() <= 20_000 {
                let (mut lo_w, mut hi_w) = (0.0, width);
                for _ in 0..6 {
                    let mid = (lo_w + hi_w) * 0.5;
                    if attempt(mid).is_some() {
                        best = Some(mid);
                        lo_w = mid;
                    } else {
                        hi_w = mid;
                    }
                }
            }
            let e = err("E_GEOMETRY", format!("bevel: width {width} is too large for this mesh; the result would fold over itself. The shortest edge is {shortest:.6}"));
            return Err(match best {
                Some(b) => {
                    let safe = (b * 0.95 * 1000.0).floor() / 1000.0;
                    e.hint(format!("a width of {safe} works here with these settings; fewer `segments` or a higher `angle` allow more"))
                }
                None => e.hint("no smaller width worked either: raise `angle` so fewer edges are bevelled, use fewer `segments`, or bevel the parts before a boolean rather than after"),
            });
        }
    };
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
    keeping_names(s, name, |m| mo::solidify(m, t, off))?;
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
    let method = a.str("method")?.unwrap_or("collapse");
    let m = crate::remesh::run_method(s.mesh(name)?, method, target.max(4)).map_err(|e| err("E_PARAM", format!("decimate: {e}")))?;
    if m.num_faces() == 0 {
        return Err(err("E_GEOMETRY", format!("decimate: method '{method}' left nothing at this target")).hint("use a higher target, or the collapse method"));
    }
    let after = m.num_triangles();
    s.set_mesh(name, m)?;
    let mut extra = json!({"method": method, "triangles_before": tris, "triangles_after": after});
    if after as f64 > target as f64 * 1.15 {
        extra["note"] = json!(format!("{method} stopped at {after} triangles, above the target {target}; it removes only what its rule allows. `optimize` compares all methods"));
    }
    done(s, a, name, extra)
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
    let pivot = a.vec3("pivot")?;
    mo::deform(s.mesh_mut(name)?, mode, axis, pivot);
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
    let mut tools = match a.strings("tools")? {
        Some(l) => expand_names(s, a.op, l)?,
        None => vec![],
    };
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
    let orig = m.clone();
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
    // Face names: faces that lie on a tool's surface take that tool's name ("hole", or "hole.side" when the
    // tool's own faces were named); the rest keep the name they had on the target.
    {
        let scale = orig.bbox().map_or(1.0, |(l, h)| (h - l).length()).max(1e-9);
        let eps = scale * 1e-5;
        let ob = crate::bvh::Bvh::build(&orig);
        let tb: Vec<(String, Mesh, crate::bvh::Bvh)> = tools.iter().filter_map(|t| s.mesh(t).ok().map(|tm| (t.clone(), tm.clone(), crate::bvh::Bvh::build(tm)))).collect();
        let tag_of = |mesh: &Mesh, f: usize| -> Option<String> {
            mesh.face_tag.get(f).filter(|t| **t != 0 && mesh.face_tag.len() == mesh.num_faces()).and_then(|t| mesh.tag_names.get(*t as usize - 1).cloned())
        };
        let mut names: Vec<Option<String>> = Vec::with_capacity(m.num_faces());
        for f in 0..m.num_faces() {
            let vs = m.face(f);
            let c = vs.iter().map(|&v| m.positions[v as usize]).sum::<V3>() / vs.len() as f64;
            let oh = ob.closest(c);
            let od = oh.as_ref().map_or(f64::MAX, |h| h.dist);
            let mut pick: Option<String> = None;
            if od > eps {
                for (tn, tm, bv) in &tb {
                    if let Some(h) = bv.closest(c).filter(|h| h.dist <= eps) {
                        pick = Some(match tag_of(tm, bv.face[h.tri as usize] as usize) {
                            Some(sub) => format!("{tn}.{sub}"),
                            None => tn.clone(),
                        });
                        break;
                    }
                }
            }
            names.push(pick.or_else(|| oh.and_then(|h| tag_of(&orig, ob.face[h.tri as usize] as usize))));
        }
        m.face_tag.clear();
        m.tag_names.clear();
        for (f, n) in names.iter().enumerate() {
            if let Some(n) = n {
                let mut sel = vec![false; m.num_faces()];
                sel[f] = true;
                m.tag_faces(&sel, n);
            }
        }
    }
    let after = m.signed_volume().abs();
    let mut extra = json!({"volume_before": (before * 1e6).round() / 1e6, "volume_after": (after * 1e6).round() / 1e6});
    if (after - before).abs() <= before.abs() * 1e-9 {
        extra["warning"] = json!("the volume did not change: the tool probably does not overlap the target. Check positions with `measure`");
    }
    if matches!(a.str("mode")?, Some("difference" | "subtract" | "cut")) && before > 0.0 && after < before * 0.55 {
        extra["removed"] = json!(format!("{:.0}% of the volume is gone. If that was not meant, the cutter is much larger than the hole it should make: a cutter that nearly slices the part in two leaves thin bridges, and those show up as self_intersections. Size the cutter to the hole (for a wheel arch: a cylinder as wide as the tyre, not the full car width on both sides at once)", (1.0 - after / before) * 100.0));
    }
    let (tb, ta) = (s.mesh(name)?.num_triangles(), m.num_triangles());
    if ta > 300 && ta as f64 > tb as f64 * 1.5 {
        extra["triangles"] = json!(format!("{tb} before, {ta} after: the cut edges of curved tools add many small triangles. {{\"op\":\"optimize\",\"object\":\"{name}\",\"ratio\":0.5}} compares ways to take them back (planar is lossless); cutters with fewer segments cost less"));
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

/// Give every face of `new` the texture coordinate of the nearest face of `old`: keeps per-part colours
/// (which live in a small palette texture) through an operation that rebuilds the mesh.
pub(crate) fn carry_face_uvs(old: &Mesh, new: &mut Mesh) {
    if !old.has_uvs() || new.num_faces() == 0 {
        return;
    }
    let b = crate::bvh::Bvh::build(old);
    let mut uvs = Vec::with_capacity(new.corners.len());
    for f in 0..new.num_faces() {
        let vs = new.face(f);
        let c = vs.iter().map(|&v| new.positions[v as usize]).sum::<V3>() / vs.len() as f64;
        let uv = b.closest(c).map_or([0.0, 0.0], |h| old.uvs[old.face_start[b.face[h.tri as usize] as usize] as usize]);
        uvs.extend(std::iter::repeat(uv).take(vs.len()));
    }
    new.uvs = uvs;
}

fn op_trim(s: &mut Session, a: &Args) -> R {
    let name = object_name(a)?;
    let normal = a.vec3("normal")?.unwrap();
    let point = a.vec3("point")?.unwrap_or(V3::ZERO);
    let mut m = boolean::trim(s.mesh(name)?, point, normal).map_err(|e| err("E_GEOMETRY", format!("trim: {e}")))?;
    if m.num_faces() == 0 {
        return Err(err("E_GEOMETRY", "trim: nothing is left on that side of the plane").hint("the kept side is the one the normal points to; flip the normal or move the point"));
    }
    if s.mesh(name)?.has_uvs() {
        carry_face_uvs(s.mesh(name)?, &mut m);
    } else {
        m = mo::merge_coplanar(&m, 0.5);
    }
    let before = s.mesh(name)?.bbox();
    let m_box = m.bbox();
    s.set_mesh(name, m)?;
    let mut extra = json!({"kept": "the side the normal points to"});
    if let (Some((l0, h0)), Some((l1, h1))) = (before, m_box) {
        let r = |x: f64| (x * 1e3).round() / 1e3;
        extra["removed"] = json!(format!("was x {}..{}, y {}..{}, z {}..{}; now x {}..{}, y {}..{}, z {}..{}", r(l0.x), r(h0.x), r(l0.y), r(h0.y), r(l0.z), r(h0.z), r(l1.x), r(h1.x), r(l1.y), r(h1.y), r(l1.z), r(h1.z)));
    }
    if let (Some((l0, h0)), Some((l1, h1))) = (before, s.mesh(name)?.bbox()) {
        let (v0, v1) = ((h0 - l0).max(V3::splat(1e-9)), h1 - l1);
        let share = (v1.x * v1.y * v1.z) / (v0.x * v0.y * v0.z);
        if share < 0.5 {
            extra["warning"] = json!(format!("only about {:.0}% of the object's bounding box is left. If the wrong side was kept, undo and flip the normal", share * 100.0));
        }
    }
    done(s, a, name, extra)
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
        let rep = s.report(name, true)?;
        let mut v = rep.to_json();
        v["object"] = json!(name);
        let m = s.mesh(name)?;
        if rep.watertight && m.num_faces() <= 400_000 {
            let b = crate::bvh::Bvh::build(m);
            if let Some((t, f, at)) = crate::bvh::min_thickness(m, &b, 20_000) {
                v["min_wall_thickness"] = json!({"value": (t * 1e6).round() / 1e6, "face": f, "location": v3json(at), "note": "shortest distance straight through the solid from any face to the opposite surface"});
            }
        }
        v["uv"] = crate::uv::stats(m);
        let i = s.scene.index(name).unwrap();
        v["shading"] = s.scene.objects[i].1.shade.map_or(json!("flat"), |a| json!({"smooth_angle": a}));
        if !s.scene.objects[i].1.mat.is_default() {
            v["material"] = s.scene.objects[i].1.mat.to_json();
        }
        let tags = m.tag_counts();
        if !tags.is_empty() {
            v["face_names"] = json!(tags.iter().map(|(n, c)| json!({"name": n, "faces": c})).collect::<Vec<_>>());
        }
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
        .map(|&f| {
            let mut v = json!({"id": f, "center": v3json(m.face_centroid(f)), "normal": v3json(m.face_normal(f)), "area": (m.face_area(f) * 1e6).round() / 1e6, "sides": m.face(f).len()});
            if let Some(t) = m.face_tag.get(f).filter(|t| **t != 0) {
                v["name"] = json!(m.tag_names[*t as usize - 1]);
            }
            v
        })
        .collect();
    let area: f64 = ids.iter().map(|&f| m.face_area(f)).sum();
    Ok(json!({
        "object": name, "matched": ids.len(), "total_faces": m.num_faces(), "matched_area": (area * 1e6).round() / 1e6,
        "by_direction_all_faces": direction_histogram(m),
        "face_names": m.tag_counts().iter().map(|(n, c)| json!({"name": n, "faces": c})).collect::<Vec<_>>(),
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
        // Closest approach of the two surfaces, sampled from each side's vertices and surface.
        let (ba, bb) = (crate::bvh::Bvh::build(ma), crate::bvh::Bvh::build(mb));
        let mut best: Option<(f64, V3, V3)> = None;
        let mut probe = |pts: Vec<V3>, b: &crate::bvh::Bvh, swap: bool| {
            for p in pts {
                if let Some(h) = b.closest(p) {
                    if best.map_or(true, |x| h.dist < x.0) {
                        best = Some(if swap { (h.dist, h.point, p) } else { (h.dist, p, h.point) });
                    }
                }
            }
        };
        let sample = |m: &Mesh| -> Vec<V3> {
            let mut pts = crate::bvh::surface_samples(m, 4000);
            pts.extend(m.positions.iter().step_by((m.num_verts() / 20_000).max(1)).copied());
            pts
        };
        probe(sample(ma), &bb, false);
        probe(sample(mb), &ba, true);
        if let Some((d, pa, pb)) = best {
            v["surface_distance"] = json!({"value": (d * 1e6).round() / 1e6, "on_object": v3json(pa), "on_target": v3json(pb), "note": "closest approach of the two surfaces (sampled); 0 means they touch or cross"});
        }
    }
    Ok(v)
}

pub(crate) fn parse_views(a: &Args) -> Result<Option<Vec<View>>, KilnError> {
    let Some(v) = a.get("views") else { return Ok(None) };
    let one = |x: &Value| -> Result<View, KilnError> {
        if let Some(s) = x.as_str() {
            return View::parse(s).ok_or_else(|| err("E_PARAM", format!("{}: unknown view '{s}'. Use front, back, left, right, top, bottom, iso, or {{\"azimuth\": deg, \"elevation\": deg}}", a.op)));
        }
        match (x.get("azimuth").and_then(|v| v.as_f64()), x.get("elevation").and_then(|v| v.as_f64())) {
            (Some(az), el) => Ok(View::Custom { azimuth: az, elevation: el.unwrap_or(20.0) }),
            _ => Err(err("E_PARAM", format!("{}: a custom view needs {{\"azimuth\": degrees, \"elevation\": degrees}}", a.op))),
        }
    };
    Ok(Some(match v {
        Value::String(s) if s == "turntable" => (0..8).map(|i| View::Custom { azimuth: i as f64 * 45.0, elevation: 20.0 }).collect(),
        Value::String(s) if s == "all" => vec![View::Front, View::Back, View::Left, View::Right, View::Top, View::Bottom],
        Value::Array(l) if !l.is_empty() && l.len() <= 16 => l.iter().map(one).collect::<Result<_, _>>()?,
        Value::Array(_) => return Err(err("E_PARAM", format!("{}: views must list between 1 and 16 views", a.op))),
        other => vec![one(other)?],
    }))
}

/// A cut plane from {"axis": "x", "at": 0, "flip": false} or {"normal": [..], "point": [..]}.
/// Returns (point, normal); the side the normal points to is removed.
pub(crate) fn parse_section(a: &Args, key: &str) -> Result<Option<(V3, V3)>, KilnError> {
    let Some(v) = a.get(key) else { return Ok(None) };
    let bad = || err("E_PARAM", format!("{}: {key} must be {{\"axis\": \"x\"|\"y\"|\"z\", \"at\": number, \"flip\": bool}} or {{\"normal\": [x,y,z], \"point\": [x,y,z]}}", a.op));
    let o = v.as_object().ok_or_else(bad)?;
    if o.keys().any(|k| !["axis", "at", "flip", "normal", "point"].contains(&k.as_str())) {
        return Err(bad());
    }
    let flip = o.get("flip").and_then(|f| f.as_bool()).unwrap_or(false);
    let (point, normal) = if let Some(ax) = o.get("axis").and_then(|x| x.as_str()) {
        let n = match ax {
            "x" | "X" => V3::X,
            "y" | "Y" => V3::Y,
            "z" | "Z" => V3::Z,
            _ => return Err(bad()),
        };
        (n * o.get("at").and_then(|x| x.as_f64()).unwrap_or(0.0), n)
    } else {
        let n = o.get("normal").and_then(crate::session::parse_vec3).map(|n| n.normalize_or_zero()).filter(|n| *n != V3::ZERO).ok_or_else(bad)?;
        (o.get("point").and_then(crate::session::parse_vec3).unwrap_or(V3::ZERO), n)
    };
    Ok(Some((point, if flip { -normal } else { normal })))
}

/// The view that looks straight at a cut face.
pub(crate) fn view_along(n: V3) -> View {
    let pick = [(V3::X, View::Right), (-V3::X, View::Left), (V3::Y, View::Back), (-V3::Y, View::Front), (V3::Z, View::Top), (-V3::Z, View::Bottom)];
    for (d, v) in pick {
        if n.dot(d) > 0.9999 {
            return v;
        }
    }
    View::Custom { azimuth: n.x.atan2(-n.y).to_degrees(), elevation: n.z.clamp(-1.0, 1.0).asin().to_degrees() }
}

pub(crate) fn hex(c: [f32; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", (c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8)
}

pub(crate) fn write_png(s: &mut Session, a: &Args, img: &render::Image) -> Result<(String, usize), KilnError> {
    let png = img.to_png().map_err(|e| err("E_IO", e))?;
    let path = match a.str("path")? {
        Some(p) => s.resolve(p),
        None => s.next_render_path(),
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&path, &png).map_err(|e| err("E_IO", format!("{}: cannot write {}: {e}", a.op, path.display())))?;
    Ok((path.to_string_lossy().to_string(), png.len()))
}

fn op_render(s: &mut Session, a: &Args) -> R {
    let names = a.strings("objects")?.or(a.str("object")?.map(|o| vec![o.to_string()])).unwrap_or_else(|| s.scene.names());
    let names = expand_names(s, a.op, names)?;
    if names.is_empty() {
        return Err(err("E_NOT_FOUND", "render: the scene is empty"));
    }
    let mut opts = RenderOpts::default();
    opts.section = parse_section(a, "section")?;
    opts.views = match (parse_views(a)?, opts.section) {
        (Some(v), _) => v,
        (None, Some((_, n))) => vec![view_along(n), View::Iso],
        // Two views by default (front and three-quarter), the size of a Blender `look`: cheap to look at.
        // Ask for more views when the side, top or back matters.
        (None, None) => vec![View::Front, View::Iso],
    };
    opts.size = a.int_or("size", 300)?.clamp(64, 2048);
    if let Some(focus) = a.strings("focus")? {
        let focus = expand_names(s, a.op, focus)?;
        let mut b: Option<(V3, V3)> = None;
        for n in &focus {
            if let Some((l, h)) = s.mesh(n)?.bbox() {
                b = Some(b.map_or((l, h), |(a, c)| (a.min(l), c.max(h))));
            }
        }
        opts.frame = b;
    }
    opts.wireframe = a.bool_or("wireframe", false)?;
    opts.issues = a.bool_or("issues", true)?;
    let mode_name = a.str("mode")?.unwrap_or("shaded");
    // A silhouette is meant to be read back as a reference image, so it is clean unless asked otherwise.
    let clean = mode_name == "silhouette";
    opts.axes = a.bool_or("axes", !clean)?;
    opts.dimensions = a.bool_or("dimensions", false)?;
    opts.labels = a.bool_or("labels", !clean)?;
    opts.mode = Mode::parse(mode_name).ok_or_else(|| err("E_PARAM", format!("render: unknown mode '{mode_name}'. Use shaded, normals, depth, uv or silhouette")))?;
    let color_by = a.str("color_by")?.unwrap_or("object");
    if !["object", "names"].contains(&color_by) {
        return Err(err("E_PARAM", "render: color_by must be \"object\" or \"names\""));
    }
    // Selection preview: paint the matched faces, grey out the rest.
    let mut highlight: Option<(Vec<bool>, usize)> = None;
    if a.has("highlight") {
        if names.len() != 1 {
            return Err(err("E_PARAM", "render: highlight needs exactly one object; pass \"object\""));
        }
        let m = s.mesh(&names[0])?;
        let q = a.get("highlight").unwrap();
        let sel = select_faces(m, q).map_err(|e| err("E_SELECTION", format!("render: {e}")))?;
        let n = sel.iter().filter(|b| **b).count();
        highlight = Some((sel, n));
    }
    let mut reports = Vec::new();
    for n in &names {
        let m = s.mesh(n)?;
        // Two-sided sheets (leaves, boards, cards, coloured faces) are open on purpose: no markers on them.
        let sheet = s.scene.index(n).map_or(false, |i| s.scene.objects[i].1.mat.double_sided);
        reports.push(if opts.issues && !sheet { Some(analysis::analyze(m, &analysis::Options { self_intersections: m.num_triangles() <= 30_000, max_samples: 0 })) } else { None });
    }
    let mut objs = Vec::new();
    let mut legend_names: Vec<Value> = Vec::new();
    let mut no_uv: Vec<&String> = Vec::new();
    for (n, r) in names.iter().zip(&reports) {
        let i = s.scene.index(n).unwrap();
        let o = &s.scene.objects[i].1;
        let m = &o.mesh;
        let mut face_colors = None;
        if let Some((sel, _)) = &highlight {
            face_colors = Some(sel.iter().map(|b| if *b { [1.0, 0.60, 0.08] } else { [0.74, 0.76, 0.80] }).collect());
        } else if color_by == "names" {
            let tagged = m.face_tag.len() == m.num_faces();
            face_colors = Some((0..m.num_faces()).map(|f| match if tagged { m.face_tag[f] } else { 0 } {
                0 => [0.78, 0.78, 0.80],
                t => h2::NAME_COLORS[(t as usize - 1) % h2::NAME_COLORS.len()],
            }).collect());
            for (ti, (tn, c)) in m.tag_names.iter().zip(m.tag_counts().iter().map(|x| x.1).chain(std::iter::repeat(0))).enumerate() {
                let _ = c;
                if m.face_tag.contains(&(ti as u32 + 1)) {
                    legend_names.push(json!({"object": n, "name": tn, "color": hex(h2::NAME_COLORS[ti % h2::NAME_COLORS.len()])}));
                }
            }
        }
        if opts.mode == Mode::Uv && !m.has_uvs() {
            no_uv.push(n);
        }
        objs.push(RenderObject {
            mesh: m,
            color: s.scene.color_of(i),
            // Two-sided surfaces (leaf cards, cloth) are open on purpose: no open-edge markers.
            flagged_edges: if o.mat.double_sided { &[] } else { r.as_ref().map(|r| r.flagged_edges.as_slice()).unwrap_or(&[]) },
            flagged_faces: r.as_ref().map(|r| r.flagged_faces.as_slice()).unwrap_or(&[]),
            shade: o.shade,
            face_colors,
            mat: Some(&o.mat),
            tint: o.mat.tint,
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
        if opts.labels {
            opts.caption = Some(format!("SIZE X {:.3}  Y {:.3}  Z {:.3}", d.x, d.y, d.z));
        }
    }
    let mut img = render::render(&objs, &opts);
    let labels: Vec<String> = opts.views.iter().map(|v| v.label().to_lowercase()).collect();
    drop(objs);
    if let Some(bp) = a.str("beside")? {
        // The reference picture goes to the left of the views, so one look compares both.
        let p = s.resolve(bp);
        let data = std::fs::read(&p).map_err(|e| err("E_IO", format!("render: cannot read {}: {e}", p.display())))?;
        let pic = crate::imgcmp::load(&data).map_err(|e| err("E_IO", format!("render: {e}")))?;
        let side = (img.height as usize).min(opts.size as usize * 2).max(64);
        let k = side as f64 / pic.w.max(pic.h) as f64;
        let (pw, ph) = (((pic.w as f64 * k) as u32).max(1), ((pic.h as f64 * k) as u32).max(1));
        let mut out = render::Image::new(pw + 2 + img.width, img.height.max(ph), [40, 40, 40]);
        for y in 0..ph {
            for x in 0..pw {
                let c = pic.px[((y as f64 / k) as usize).min(pic.h - 1) * pic.w + ((x as f64 / k) as usize).min(pic.w - 1)];
                let al = c[3] as f32 / 255.0;
                out.put(x as i32, y as i32, [0, 1, 2].map(|q| (c[q] as f32 * al + 255.0 * (1.0 - al)) as u8));
            }
        }
        out.blit(&img, pw + 2, 0);
        img = out;
    }
    let (path, bytes) = write_png(s, a, &img)?;
    let flagged: usize = reports.iter().flatten().map(|r| r.flagged_edges.len() + r.flagged_faces.len()).sum();
    let mut legend = String::from("views are orthographic and share one scale, in reading order. ");
    legend.push_str(match opts.mode {
        Mode::Shaded => "Magenta faces are back faces seen from outside (flipped normals or an open mesh). Red edges are open boundaries, orange edges are non-manifold, yellow edges join inconsistent normals, red faces self-intersect or are inside out. Axis lines from the origin: X red, Y green, Z blue.",
        Mode::Normals => "Colour is the surface direction: reddish faces point +X, greenish +Y, bluish +Z. Smooth colour changes mean smooth shading; hard colour steps are creases.",
        Mode::Depth => "Brightness is closeness to the camera: white is nearest, dark grey is farthest.",
        Mode::Uv => "A checkerboard is drawn through the UVs. Squares that stay square and equal in size mean even UVs; stretched or tiny squares mean distortion. Hue drifts across the texture so islands can be told apart.",
        Mode::Silhouette => "Black shape on white: outline only.",
    });
    let mut v = json!({
        "op": "render", "path": path, "width": img.width, "height": img.height,
        "views": labels, "objects": names, "bytes": bytes, "mode": mode_name,
        "legend": legend,
        "issue_markers_drawn": flagged,
    });
    if let Some(bp) = a.str("beside")? {
        v["measure_it"] = json!(format!("eyes miss proportion errors. {{\"op\":\"reference\",\"image\":\"{bp}\",\"view\":\"auto\"}} finds the picture's camera angle and says in numbers where the outline is too wide, narrow, tall or short; run it once the main forms exist and again before export"));
    }
    if let Some((_, n)) = highlight {
        v["highlighted_faces"] = json!(n);
        v["highlight_note"] = json!(if n == 0 { "the selection matched no faces" } else { "orange faces are the ones the selection matches; grey faces are not selected" });
    }
    if !legend_names.is_empty() {
        v["face_name_colors"] = json!(legend_names);
    }
    if opts.section.is_some() {
        v["section_note"] = json!("the part on one side of the cut plane is hidden; the hatched orange area is the inside of the solid where the plane cuts it. Hollow regions show the far inner surface instead");
    }
    if !no_uv.is_empty() {
        v["warning"] = json!(format!("no UVs on: {}. Run `unwrap` first; these are drawn in their plain colour", no_uv.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
    }
    Ok(v)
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
        s.add(Some(&name), "import", o.mesh, o.look.as_ref().map(|l| l.color), false)?;
        if let (Some(deg), Some(i)) = (o.shade, s.scene.index(&name)) {
            s.scene.objects[i].1.shade = Some(deg);
        }
        if let Some(look) = o.look {
            let mut mat = look.mat;
            if let Some((bytes, png)) = look.image {
                let dir = s.base_dir.join("kiln_textures");
                let file = dir.join(format!("{stem}_{}.{}", i + 1, if png { "png" } else { "jpg" }));
                if std::fs::create_dir_all(&dir).is_ok() && std::fs::write(&file, &bytes).is_ok() {
                    mat.texture = crate::material::Texture::from_bytes(&file, bytes).ok().map(std::sync::Arc::new);
                }
            }
            if mat.texture.is_none() {
                mat.cutout = None;
                mat.tint = false;
            }
            if let Some(ix) = s.scene.index(&name) {
                s.scene.objects[ix].1.mat = mat;
            }
        }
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
    let names = expand_names(s, a.op, a.strings("objects")?.unwrap_or_else(|| s.scene.names()))?;
    if names.is_empty() {
        return Err(err("E_NOT_FOUND", "export: the scene is empty"));
    }
    let y_up = up_axis(a, &fmt)?;
    let mut warnings = Vec::new();
    let mut tris = 0;
    let merge = a.bool_or("merge", false)?;
    // Owned copies, so objects that look the same can be combined for the file.
    let mut groups: Vec<(String, Mesh, usize, String)> = Vec::new();
    let (mut lo, mut hi) = (V3::splat(f64::INFINITY), V3::splat(f64::NEG_INFINITY));
    for n in &names {
        let i = s.scene.index(n).ok_or_else(|| s.not_found(n))?;
        let r = s.report(n, false)?;
        for iss in r.issues.iter().filter(|i| i.severity == "error" || (fmt == "stl" && i.code == "open_boundary")) {
            warnings.push(format!("{n}: {} ({})", iss.code, iss.count));
        }
        let o = &s.scene.objects[i].1;
        tris += o.mesh.num_triangles();
        if let Some((a, b)) = o.mesh.bbox() {
            lo = lo.min(a);
            hi = hi.max(b);
        }
        let key = format!("{:?}|{:?}|{}|{}", s.scene.color_of(i), o.shade, o.mat.to_json(), o.mesh.has_uvs());
        match groups.iter_mut().find(|g| merge && g.3 == key) {
            Some(g) => g.1.append(&o.mesh),
            None => groups.push((n.clone(), (*o.mesh).clone(), i, key)),
        }
    }
    let named: Vec<crate::io::Named> = groups.iter().map(|(n, m, i, _)| crate::io::Named { name: n, mesh: m, color: s.scene.color_of(*i), shade: s.scene.objects[*i].1.shade, tint: s.scene.objects[*i].1.mat.tint, mat: Some(&s.scene.objects[*i].1.mat) }).collect();
    let data = crate::io::export(&named, &fmt, y_up).map_err(|e| err("E_IO", e))?;
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&path, &data).map_err(|e| err("E_IO", format!("export: cannot write {}: {e}", path.display())))?;
    let engine = if a.bool_or("engine", false)? {
        if fmt != "glb" {
            return Err(err("E_PARAM", "export: \"engine\" needs a .glb path"));
        }
        let uses: Vec<crate::shaders::Use> = groups
            .iter()
            .filter_map(|(n, _, i, _)| {
                let m = &s.scene.objects[*i].1.mat;
                Some(crate::shaders::Use { material: n, shader: m.shader.as_deref()?, params: &m.shader_params })
            })
            .collect();
        Some(crate::shaders::write_engine(&path, &uses).map_err(|e| err("E_IO", format!("export: {e}")))?)
    } else {
        None
    };
    let mut v = json!({"op": "export", "path": path.to_string_lossy(), "format": fmt, "bytes": data.len(), "objects": names, "triangles": tris, "up_axis": if y_up { "y" } else { "z" },
        "meshes_in_file": named.len(), "size": v3json(hi - lo), "lowest_point_z": (lo.z * 1e5).round() / 1e5, "stands_on_ground": lo.z.abs() <= 0.002 * (hi.z - lo.z).max(1e-9)});
    if !warnings.is_empty() {
        v["warnings"] = json!(warnings);
        v["note"] = json!("the file was written, but these objects have problems; run `inspect` for details and fixes");
    }
    if let Some(e) = engine {
        v["engine"] = e;
    }
    if let Some(d) = h3::detail_note(s) {
        v["detail"] = d;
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
    // Plain text, short unless "full": cheaper to read than the JSON catalogue.
    if let Some(l) = a.strings("name")? {
        let text = describe_text(&l, a.bool_or("full", false)?).map_err(|m| err("E_UNKNOWN_OP", m))?;
        return Ok(json!({"op": "ops", "text": text}));
    }
    // Several at once saves a call per operation looked up.
    match a.strings("name")? {
        Some(l) if l.len() > 1 => {
            let docs: Result<Vec<Value>, String> = l.iter().map(|n| describe(Some(n))).collect();
            Ok(json!({"ops": docs.map_err(|m| err("E_UNKNOWN_OP", m))?}))
        }
        Some(l) => describe(l.first().map(|s| s.as_str())).map_err(|m| err("E_UNKNOWN_OP", m)),
        None => describe(None).map_err(|m| err("E_UNKNOWN_OP", m)),
    }
}

// ------------------------------------------------------------------ table

const OBJ: P = req("object", "string", "Name of the object to edit.");
const FACES: P = opt("faces", "selection", "\"all\"", "Which faces: \"all\", a list of face ids, or a query such as {\"side\":\"+z\"}. See `ops` name \"selection\".");
const FACES_REQ: P = req("faces", "selection", "Which faces: \"all\", a list of face ids, or a query such as {\"side\":\"+z\",\"extreme\":true}.");
const AXIS_Z: P = opt("axis", "string", "z", "\"x\", \"y\" or \"z\".");

macro_rules! op {
    ($name:literal, $group:literal, $run:path, creates, $summary:literal, [$($p:expr),* $(,)?], $ex:literal) => {
        OpDef { name: $name, group: $group, summary: $summary, params: &[$($p),*], creates: true, mutates: true, run: $run, example: $ex }
    };
    ($name:literal, $group:literal, $run:path, mutates, $summary:literal, [$($p:expr),* $(,)?], $ex:literal) => {
        OpDef { name: $name, group: $group, summary: $summary, params: &[$($p),*], creates: false, mutates: true, run: $run, example: $ex }
    };
    ($name:literal, $group:literal, $run:path, reads, $summary:literal, [$($p:expr),* $(,)?], $ex:literal) => {
        OpDef { name: $name, group: $group, summary: $summary, params: &[$($p),*], creates: false, mutates: false, run: $run, example: $ex }
    };
}

pub static OPS: &[OpDef] = &[
    // ---- create
    op!("box", "create", op_box, creates, "Box centred on the origin.", [
        opt("size", "number|vec3", "1", "Edge length, or [x, y, z] sizes."),
        opt("segments", "integer|vec3", "1", "Subdivisions per axis."),
    ], r#"{"op":"box","name":"body","size":[2,1,0.5],"anchor":"bottom"}"#),
    op!("rounded_box", "create", op_rounded_box, creates, "A soft box: one closed shape anywhere between a sharp box and an ellipsoid, optionally narrower at the top. The basic form of cartoon, toy and clay styles and of anything moulded or inflated: car bodies, cabins and fenders, cushions, torsos, heads, loaves, soap, pebbles, chunky furniture. Use it where a `box` would look too hard and a `sphere` too round. About 190 triangles at the defaults.", [
        opt("size", "number|vec3", "1", "Overall size, or [x, y, z]."),
        opt("roundness", "number", "0.5", "1 is an ellipsoid, 0.5 a pillow with clearly flat sides and fat round edges, 0.25 a box with soft edges."),
        opt("top", "number|vec3", "1", "Scale of the top end against the bottom in x and y, e.g. [0.8, 0.6, 1] for a car cabin that leans in, 0.7 for a tapering torso."),
        opt("segments", "integer", "4", "Divisions along each edge: 3 is low-poly (108 triangles), 4 smooth enough for most parts (192), 6 for a large hero form (432)."),
    ], r#"{"op":"rounded_box","name":"body","size":[1.6,3.2,0.9],"roundness":0.45,"anchor":"bottom"}"#),
    op!("plane", "create", op_plane, creates, "Flat grid in the XY plane facing +Z. An open surface: use solidify to give it thickness.", [
        opt("size", "number|[x,y]", "1", "Side length, or [x, y]."),
        opt("segments", "integer", "1", "Subdivisions per side."),
    ], r#"{"op":"plane","size":[4,4],"segments":8}"#),
    op!("sphere", "create", op_sphere, creates, "UV sphere centred on the origin (quads with triangle fans at the poles).", [
        opt("radius", "number", "0.5", "Radius."),
        opt("segments", "integer", "20", "Divisions around the Z axis."),
        opt("rings", "integer", "segments/2", "Divisions from pole to pole."),
    ], r#"{"op":"sphere","radius":0.5,"segments":32}"#),
    op!("icosphere", "create", op_icosphere, creates, "Sphere made of evenly sized triangles. Better than sphere for displace and decimate.", [
        opt("radius", "number", "0.5", "Radius."),
        opt("subdivisions", "integer", "2", "0 = 20 faces, each level multiplies by 4. Maximum 6."),
    ], r#"{"op":"icosphere","radius":1,"subdivisions":3}"#),
    op!("cylinder", "create", op_cylinder, creates, "Cylinder along Z, centred on the origin.", [
        opt("radius", "number", "0.5", "Radius."),
        opt("height", "number", "1", "Length along Z."),
        opt("segments", "integer", "20", "Divisions around the axis."),
        opt("caps", "boolean", "true", "Close both ends. Without caps it is an open tube."),
    ], r#"{"op":"cylinder","radius":0.2,"height":2,"anchor":"bottom"}"#),
    op!("cone", "create", op_cone, creates, "Cone or truncated cone along Z, centred on the origin.", [
        opt("radius", "number", "0.5", "Bottom radius."),
        opt("top_radius", "number", "0", "Top radius. 0 makes a point."),
        opt("height", "number", "1", "Length along Z."),
        opt("segments", "integer", "20", "Divisions around the axis."),
        opt("caps", "boolean", "true", "Close the open ends."),
    ], r#"{"op":"cone","radius":0.5,"top_radius":0.2,"height":1}"#),
    op!("torus", "create", op_torus, creates, "Ring lying in the XY plane, centred on the origin.", [
        opt("radius", "number", "0.5", "Distance from the centre to the middle of the tube."),
        opt("tube_radius", "number", "0.15", "Radius of the tube. Must be smaller than radius."),
        opt("segments", "integer", "28", "Divisions around the ring."),
        opt("tube_segments", "integer", "10", "Divisions around the tube."),
    ], r#"{"op":"torus","radius":1,"tube_radius":0.1}"#),
    op!("capsule", "create", op_capsule, creates, "Cylinder with hemispherical ends along Z, centred on the origin.", [
        opt("radius", "number", "0.25", "Radius."),
        opt("height", "number", "1", "Length of the straight section; total length is height + 2 * radius."),
        opt("segments", "integer", "16", "Divisions around the axis."),
        opt("rings", "integer", "8", "Divisions of each rounded end."),
    ], r#"{"op":"capsule","radius":0.2,"height":1}"#),
    op!("prism", "create", op_prism, creates, "Extrude a 2D outline into a solid. By default the outline lies in the XY plane and rises along Z. With \"axis\": \"y\" the points are [x, z] (a FRONT view: gable walls, arches, facades) and the solid is centred on y=0, half of `height` to each side; with \"axis\": \"x\" the points are [y, z] (a SIDE view: a car body's profile, a boot) and it is centred on x=0 the same way. The easiest way to make profile shapes.", [
        req("points", "[[x,y],...]", "Corners of the outline in order. Either winding works. Concave outlines are fine; self-crossing ones are rejected."),
        opt("curve", "boolean", "false", "Treat the points as control points of a smooth closed spline that passes through every one of them (centripetal Catmull-Rom), instead of straight edges: a leaf, a guitar body, a cartoon cloud, a rifle stock, a logo. Few points give a smooth outline."),
        opt("corners", "true | integer[]", "none", "With curve: indices of points that stay sharp corners (counted from 0), e.g. [0, 5] for the two tips of a leaf, or true for all."),
        opt("samples", "integer", "4", "With curve: outline points per span between two control points (1 to 16). The side wall gets that many faces per span."),
        opt("height", "number", "1", "Extrusion length along the axis. 0 makes a flat two-sided card of the outline: a petal or leaf for 1 to 4 triangles instead of 12 to 20."),
        opt("axis", "x | y | z", "z", "Direction of the extrusion; the outline is drawn in the plane across it (z: [x,y], y: [x,z], x: [y,z]). Along z the solid stands on the plane, from 0 up to `height`. Along x or y it is centred on the plane, half of `height` to each side, so a side profile of a car body or a gun comes out symmetric about its middle."),
    ], r#"{"op":"prism","name":"bracket","points":[[0,0],[2,0],[2,0.3],[0.3,0.3],[0.3,1.5],[0,1.5]],"height":0.5}"#),
    op!("lathe", "create", op_lathe, creates, "Revolve a profile around an axis (Z unless `axis` says otherwise): vases, bottles, wheels, knobs, bowls, barrels.", [
        req("profile", "[[radius,z],...]", "Profile points from bottom to top as [radius, z]. A radius of 0 puts the point on the axis and closes that end. To make a hollow vessel, trace the outside up and the inside back down and end on the axis, e.g. a pot: [[0,0],[0.3,0],[0.45,0.6],[0.5,0.7],[0.4,0.7],[0.27,0.08],[0,0.08]]. Never let the profile cross itself."),
        opt("segments", "integer", "20", "Divisions around the axis."),
        opt("axis", "x | y | z", "z", "The axis the profile turns about. With x or y the shape lies down and the profile's second number runs along that axis: a rifle barrel along x is \"axis\":\"x\" with the profile as [radius, x]; a wheel on its axle is \"axis\":\"y\"."),
        opt("angle", "number", "360", "Sweep in degrees. Less than 360 makes a wedge with closed cut faces: the sweep starts at +X and turns counter-clockwise seen from above (toward +Y), so 270 leaves the gap in the +X / -Y quarter."),
        opt("caps", "boolean", "true", "Close open ends with flat discs. A profile that ends off the axis is capped there, giving a solid."),
        opt("closed", "boolean", "false", "Join the last profile point back to the first. Use it for rings, washers and pipes: a closed outline that does not touch the axis."),
        opt("curve", "boolean", "false", "Treat the profile points as control points of a smooth spline through every one of them (centripetal Catmull-Rom): a vase, bottle, mushroom cap or chess piece from 5 to 8 points instead of 20. The ends stay where they are."),
        opt("corners", "true | integer[]", "none", "With curve: indices of profile points that stay sharp (a rim, a foot, a lip), counted from 0."),
        opt("samples", "integer", "4", "With curve: profile points per span between two control points (1 to 16)."),
    ], r#"{"op":"lathe","name":"vase","profile":[[0,0],[0.5,0],[0.7,0.8],[0.3,1.6],[0.4,1.8]],"segments":48}"#),
    op!("tube", "create", op_tube, creates, "Tube that follows a path of 3D points, round or flattened: pipes, handles, cables, limbs, hair locks, straps.", [
        req("path", "[[x,y,z],...]", "Centre line points."),
        opt("radius", "number", "0.1", "Tube radius."),
        opt("radii", "number[]", "none", "Radius along the path, for tapering limbs, branches, horns and tails. Give one radius per path point and each sits exactly at its point; any other count (2 or more) is spread evenly along the path's length. End on 0 for a pointed tip, or repeat the last radius and add a short final point for a domed one."),
        opt("segments", "integer", "10", "Divisions around the tube."),
        opt("smooth", "integer", "0", "Rounds the path corners; each level doubles the path points (0 to 5)."),
        opt("closed", "boolean", "false", "Join the last point back to the first."),
        opt("caps", "boolean", "true", "Close the two ends (ignored when closed)."),
        opt("ribs", "integer", "0", "Lengthwise ridges round the tube that follow it through every bend: a cactus trunk or arm (8 to 12), a fluted column, a pumpkin segment. `segments` defaults to twice this (sharp ridges); four times gives rounder ones."),
        opt("rib_depth", "number", "0.12", "How deep the grooves between ribs are cut, as a fraction of the radius."),
        opt("flat", "number", "1", "Thickness divided by width. 1 is round; 0.3 gives a ribbon. With tapering radii this makes hair locks, leaves, blades, straps, fins."),
        opt("wide", "[x,y,z]", "level, across the path", "Direction the width runs in when flat. Default: level (no z) and square to the path's first segment, so a ribbon leaning outward from a stem faces up and out like a leaf; [1,0,0] for a path that starts straight up. The result reports the direction used."),
    ], r#"{"op":"tube","name":"handle","path":[[0,0,0],[0.5,0,0.3],[0.5,0,1],[0,0,1.3]],"radius":0.08,"smooth":2}"#),
    op!("mesh", "create", op_mesh, creates, "Build an object from raw vertices and faces. Wind each face counter-clockwise seen from outside.", [
        req("vertices", "[[x,y,z],...]", "Vertex positions."),
        req("faces", "[[i,j,k,...],...]", "Faces as lists of vertex indices starting at 0. Triangles, quads and n-gons are all allowed."),
    ], r#"{"op":"mesh","vertices":[[0,0,0],[1,0,0],[0,1,0],[0,0,1]],"faces":[[0,2,1],[0,1,3],[1,2,3],[2,0,3]]}"#),
    op!("hull", "create", op_hull, creates, "Convex hull of points and/or of other objects' vertices. Source objects are kept.", [
        opt("points", "[[x,y,z],...]", "none", "Points to wrap."),
        opt("objects", "string[]", "none", "Objects whose vertices are added to the point set."),
    ], r#"{"op":"hull","objects":["ball_a","ball_b"],"name":"blend"}"#),
    op!("trace", "create", h2::op_trace, creates, "Turn a reference image into a starting shape: extrude its outline (prism), revolve it (lathe), or puff it into a rounded solid (inflate), whole or split into coloured parts.", [
        req("image", "string", "PNG or JPEG showing the subject straight on, against a plain or transparent background."),
        opt("mode", "string", "prism", "prism: extrude the outline, standing upright facing the front view. lathe: revolve half the width at each height around Z (round, symmetric objects). inflate: puff the outline up into a rounded solid, thick where it is wide and thin where it is narrow (characters, animals, plants, anything organic)."),
        opt("parts", "boolean", "false", "Inflate only: build every colour area of the picture (see `segment`) as its own coloured object, in place. Objects are named <name>_<region>."),
        opt("region", "integer|integer[]", "none", "Inflate only: build just these colour areas from `segment`, as one object."),
        opt("colors", "integer", "6", "Colour areas to look for; use the same value as in `segment`."),
        opt("min_area", "number", "0.012", "As in `segment`."),
        opt("puff", "number", "1", "Inflate only: thickness multiplier."),
        opt("flatten", "number", "0.5", "Inflate only: how much flatter wide areas are than narrow ones, 0 to 0.95. 0 is a pure balloon; higher keeps limbs round but makes a chest or a canopy less deep."),
        opt("side", "string", "none", "Inflate only: a second picture of the same subject from its right side (subject facing left in the picture). The depth at every height then comes from it instead of being guessed."),
        opt("shared_body", "boolean", "true with parts", "Inflate only: thickness comes from the whole subject's outline, so parts join into one smooth body. False puffs each area on its own."),
        opt("resolution", "integer", "90", "Inflate only: grid cells along the longest side (24 to 260). Higher follows the outline more closely and makes more triangles."),
        opt("smooth", "integer", "2", "Inflate only: smoothing passes."),
        opt("height", "number", "1", "Height of the result; the width follows the image's proportions."),
        opt("depth", "number", "height * 0.2", "Thickness along Y for prism; for inflate, an upper limit on the thickness (default none)."),
        opt("segments", "integer", "24", "Divisions around the axis (lathe only)."),
        opt("detail", "number", "0.008", "How closely to follow the outline, as a fraction of its size. Smaller keeps more points."),
        opt("max_points", "integer", "160", "Upper limit on outline points (prism only)."),
        opt("threshold", "number", "40", "How different from the background a pixel must be to count as the subject (0 to 441). Ignored when the image has transparency."),
    ], r#"{"op":"trace","image":"vase.png","mode":"lathe","height":0.3,"name":"vase"}"#),
    op!("scatter", "create", h3::op_scatter, mutates, "Spread copies of one object over the surface of another: leaves on a canopy, tiles on a roof, stones, rivets, grass. The copies become one object.", [
        req("object", "string", "Object to copy. Model it at the origin with its base at z = 0 and its outward side along +Z. It is removed unless keep_source is set."),
        req("on", "string", "Object whose surface receives the copies. It is not changed."),
        opt("count", "integer", "100", "Number of copies."),
        opt("faces", "selection", "all", "Limit the copies to part of the target, e.g. \"top\" or {\"normal\": [0,0,1], \"angle\": 60}."),
        opt("scale", "number|[min,max]", "1", "Size of each copy, or a range to pick from."),
        opt("align", "string", "normal", "normal: each copy's +Z follows the surface. up: copies stay upright. random: any direction."),
        opt("spin", "number", "360", "Random turn about the copy's own Z, in degrees of total range. 0 keeps every copy facing the same way."),
        opt("tilt", "number", "0", "Random lean in degrees."),
        opt("droop", "number", "0", "0 to 1: bend each copy's direction toward hanging down, for leaves and cloth strips."),
        opt("offset", "number", "0", "Lift each copy off the surface by this distance."),
        opt("seed", "integer", "1", "Same seed, same layout."),
        opt("keep_source", "boolean", "false", "Keep the source object."),
        opt("name", "string", "auto", "Name of the result."),
        opt("replace", "boolean", "false", "Overwrite an existing object of that name."),
    ], r#"{"op":"scatter","object":"leaf","on":"canopy","count":300,"scale":[0.8,1.3],"droop":0.4,"name":"leaves"}"#),
    op!("foliage", "create", crate::foliage::op_foliage, mutates, "Smart foliage: cover a crown shape with many small premade leaves, each lit by the shape's smooth normals instead of its own, so the mass shades softly like one big form while the outline stays leafy (the normal-transfer trick game trees and bushes use). Give the shape as existing objects (`on`, e.g. the blockout's crown balls) or as `crown` ellipsoids. Makes NAME and NAME_2 (a second tone), plus a dark core under the leaves.", [
        opt("on", "string|string[]", "none", "Objects to cover; names may end in *. Each also gives one smooth shading ellipsoid (its bounding box), and with `core` it turns dark and is lit the same way."),
        opt("crown", "object[]", "none", "Instead of `on`: ellipsoids [{\"center\":[x,y,z],\"size\":[rx,ry,rz]}], one per foliage mass in the picture."),
        opt("style", "mesh | cards", "mesh", "mesh: every leaf is real geometry (looks right in any viewer). cards: leaf sprays painted into a 512 px atlas from the chosen `leaf`, one card per spray cut to the spray's outline, cut out by the texture's alpha (a quarter to two thirds of the triangles of mesh leaves for the same cover; needs an engine or viewer with alpha cut-out, e.g. the game engine with the `foliage` shader). Both get the engine `foliage` shader (wind, light through leaves) on `export` with \"engine\": true."),
        opt("card_shape", "outline | square", "outline", "With style cards: outline cuts each card to an octagon around its leaves (6 triangles; about half the see-through pixels of a square, which phones pay for in fill rate); square is 2 triangles a card but draws about twice the pixels."),
        opt("leaf", "string", "oval", "Premade leaf shape: diamond (2 triangles), oval (4), pointed (4, willow and bamboo), round (6, birch), heart (8), maple (10), oak (12), petal (6, blossom), needle (2), blade (3, grass), fan (6, ginkgo and palm), sprig (12, three leaves on a twig)."),
        opt("size", "number|[min,max]", "0.42 to 0.58 x the nearest crown volume's radius", "Leaf length. Bigger leaves: fewer of them and fewer triangles."),
        opt("density", "number", "1", "How closely leaves pack: 1 overlaps them like scales; below 1 leaves gaps."),
        opt("count", "integer", "from density", "Exact number of leaves."),
        opt("width", "number", "1", "Leaf width factor."),
        opt("depth", "number", "0.5", "How deep into the shape leaves sit, in leaf lengths: deeper fills a layer, 0 is a skin."),
        opt("tilt", "number", "35", "Random turn away from facing straight out, degrees."),
        opt("droop", "number", "0.25", "0 to 1: tips pulled down."),
        opt("color", "color", "green", "Leaf colour."),
        opt("color2", "color", "warmer, paler", "Second tone, on a share `mix` of the leaves (object NAME_2)."),
        opt("mix", "number", "0.3", "Share of leaves in the second tone; 0 for one tone."),
        opt("core", "boolean | auto", "auto", "Dark mass under the leaves that hides gaps: with `on` those objects are recoloured and kept, with `crown` NAME_core is made (80 triangles a volume). auto: only for lacy leaves (maple, oak, needle, blade, fan, sprig, diamond) or a cover under 1.3 layers; otherwise the leaves close the shape and the base is left out: with `on` those objects are deleted, as the leaves hide them."),
        opt("arrange", "shingle | random", "shingle", "shingle: evenly spaced leaves laid down the shape like scales, tips out and down, the paler tone on top (tidy game-art look). random: scattered at random depth and angle."),
        opt("lift", "number", "22", "With shingle: how far each tip lifts off the surface, degrees (flatter on top)."),
        opt("core_color", "color", "leaf colour, darker", "Colour of the core."),
        opt("seed", "integer", "1", "Same seed, same leaves."),
        opt("name", "string", "auto", "Name of the leaves object."),
        opt("replace", "boolean", "false", "Overwrite existing objects of those names."),
    ], r#"{"op":"foliage","crown":[{"center":[0,0,2.6],"size":[1.4,1.4,1.1]},{"center":[0.8,0,2.1],"size":[0.8,0.8,0.7]}],"leaf":"oval","color":[0.3,0.55,0.2]}"#),
    op!("blockout", "create", h3::op_blockout, reads, "For a straight front view of a plain character or creature (not for buildings, vehicles, props, plants, pictures drawn at an angle or three-quarter view, or figures with horns, wings, big weapons or wide armour, which it reads as extra limbs: build those directly from a proportion sheet with `skin`). One call builds a plain base body from the picture's skeleton (round limbs at the picture's positions and widths, fused into one skin and returned as editable `limbs`; pass a side picture too for real depth), a numbered map of the picture's parts with their colours and sizes in model units, and a first render next to the reference. Everything after it is fitted to this guide instead of being guessed.", [
        req("image", "string", "Reference picture (PNG or JPEG) on a plain background."),
        opt("height", "number", "1", "Height of the subject in model units."),
        opt("name", "string", "guide", "Name of the guide object. Its files are <name>_start.png and <name>_parts.png."),
        opt("replace", "boolean", "true", "Accepted for symmetry with other operations: blockout always rebuilds the guide of that name."),
        opt("colors", "integer", "6", "How many colour groups the part map looks for."),
        opt("min_area", "number", "0.012", "Smallest part, as a share of the subject. Smaller specks merge into a neighbour."),
        opt("side", "string", "none", "A second picture from the subject's right side (subject facing left in the picture). With it the guide's depth is real; without it the depth is a guess."),
        opt("puff", "number", "1", "With a side picture only: thickness multiplier."),
        opt("flatten", "number", "0.5", "With a side picture only: unused unless the side picture has gaps."),
        opt("depth", "number", "none", "Cap on the guide's thickness in model units."),
        opt("resolution", "integer", "90", "Grid cells along the longer side: higher follows the outline more closely and costs triangles."),
        opt("threshold", "number", "40", "How different from the background a pixel must be to count as the subject."),
        opt("subject", "string", "none", "humanoid, creature, plant, building, nature, vehicle, environment or prop: the result then includes the recipe for that kind of subject, so no separate guide call is needed."),
    ], r#"{"op":"blockout","image":"refs/character.jpg","height":1.7,"subject":"humanoid"}"#),
    op!("tree", "create", crate::procgen::op_tree, creates, "A whole tree from a few numbers: trunk, branching that fills the crown volumes you give, roots, and leaves on the twigs. Branches grow by space colonisation (they compete for the space in the crown, like real trees), their thickness follows the pipe model (a branch is as thick as its children together), leaves are turned by the golden angle. Makes NAME (wood) and NAME_leaves. Bushes, shrubs and bare winter trees too.", [
        opt("style", "string", "realistic", "\"stylised\" for game and concept art: a fat crooked trunk, few thick branches, strong roots, everything fused into one smooth skin, and a small number of big leaves. \"realistic\": slender branching with many small leaves. The style sets the defaults of the parameters below; any of them can still be given."),
        opt("tiers", "integer", "4", "With foliage \"tiers\": number of stacked cones."),
        opt("points", "integer", "6", "With foliage \"tiers\": star points round each tier's rim."),
        opt("width", "number", "0.27 x height", "With foliage \"tiers\": radius of the lowest tier; the top tier is about half of it."),
        opt("two_tone", "boolean", "true", "With foliage \"tiers\": scattered facets in a second, yellower green (object NAME_leaves_2), the low-poly look."),
        opt("droop", "number", "0.14", "With foliage \"tiers\": how far the rim points hang below the tier, as a share of its radius."),
        opt("notch", "number", "0.2", "With foliage \"tiers\": how deep the rim is cut in between the points, 0 (round) to 0.8 (spiky)."),
        opt("bulge", "number", "0", "With foliage \"tiers\": 0 gives straight spiky cones; 0.5 to 1 swells each tier into a fat rounded skirt (three times the side triangles)."),
        opt("tier_widths", "array", "tapering from width", "With foliage \"tiers\": the radius of each tier, bottom to top, read off the picture; tiers without a value taper as usual."),
        opt("foliage", "leaves | clumps | tiers", "leaves", "\"tiers\" for a low-poly pine, fir or spruce: stacked star-shaped cones with drooping rim points on a short trunk, about 130 triangles, flat shaded. \"clumps\" for cartoon, low-poly and stylised trees and bushes: the crown is a handful of big rounded clumps of different sizes with smaller ones scalloping the rim, in two greens, over a short fat forking trunk. About 1500 to 2000 triangles in all. \"leaves\" grows single leaves on the twigs. For a leafy crown with soft shading use \"leaves\": 0 and then the `foliage` op on the same crown."),
        opt("clumps", "integer", "12", "With foliage clumps: every `crown` ellipsoid becomes one filled mass (80 triangles) and this many small clumps (42 triangles each, at least 2 per mass; with `lumpy` above 0, half as many again, smaller and faceted) ride on the masses and scallop the outline. Each clump is pale on top and dark underneath (see `tones`). `max_triangles` limits only the wood."),
        opt("tones", "boolean", "true", "With foliage clumps: the crown is ONE object NAME_crown with a small tone map texture: each clump pale on top and dark underneath, clumps high in the crown paler than low ones, about a third in a sunlit second green (`sun_color`). No extra triangles. false gives two flat-coloured objects, NAME_crown and NAME_crown_dark."),
        opt("lumpy", "number", "0.6", "With foliage clumps, 0 to 1: how much each clump reads as a cluster of leaves instead of a smooth ball. Vertices are pushed in and out at random and some poke out as tufts, the small clumps become twice as many smaller clusters for about the same triangles, and the crown is smooth shaded so the clusters read as soft lumps. 0 gives smooth round balls (a soft, toy-like crown)."),
        opt("sun_color", "color", "leaf colour, warmer and paler", "With `tones`: the second green that some clumps take."),
        opt("core", "boolean", "true", "With foliage clumps and 3 or more crown volumes: one dark mass inside the whole crown (80 triangles), so gaps between the volumes show dark leaves and the crown has depth."),
        opt("fuse", "boolean", "on when stylised", "Rebuild trunk, branches and roots as ONE smooth skin with rounded joints."),
        opt("max_triangles", "integer", "3000", "Triangle cap of the fused wood."),
        opt("skin_resolution", "integer", "130", "Voxel resolution of the fused wood."),        opt("height", "number", "4", "Overall height (ignored when crown volumes are given)."),
        opt("spread", "number", "0.75 x height", "Crown width for the default single crown."),
        opt("crown", "object[]", "one ellipsoid", "Crown volumes the branches grow into: [{\"center\":[x,y,z],\"size\":[rx,ry,rz]}]. Several give a lobed, leaning or layered crown. Take them from the reference's crown masses."),
        opt("crown_from", "string | string[]", "none", "Use existing objects as crown volumes (e.g. the blockout's crown masses, \"crown_*\")."),
        opt("trunk_height", "number", "to the crown's underside", "Height where branching starts. Low for bushes and old oaks, high for pines and palms. With foliage clumps and two or more crown volumes the trunk forks here into one limb per crown mass that sits to a side: set it well below the crown's underside (a third to half of the way up) when the picture shows a forked trunk under the leaves."),
        opt("trunk_radius", "number", "0.045 x height", "Radius of the trunk at the ground."),
        opt("twigs", "integer", "260", "Density of branching: how many points in the crown the branches must reach."),
        opt("resolution", "integer", "34", "Growth steps per tree height. Higher gives smoother, denser branches."),
        opt("gnarl", "number", "0.25", "How crooked the trunk and branches are, 0 to 1.5."),
        opt("lift", "number", "0.1", "Branches curve up (positive) or weep down (negative), -1 to 1."),
        opt("taper", "number", "2.4", "Pipe-model exponent: 2 keeps branches thick, 3 thins them fast."),
        opt("reach", "number", "height", "How far a branch senses free crown space."),
        opt("roots", "integer", "5", "Root flares at the base (0 for none)."),
        opt("leaves", "integer", "320", "Number of leaves (0 for a bare tree)."),
        opt("leaf_size", "number", "0.07 x height", "Leaf length. Stylised trees want few, large leaves."),
        opt("leaf_droop", "number", "0.3", "How much leaves hang."),
        opt("leaf_color", "color", "green", "Leaf colour ('color' is the wood)."),
        opt("segments", "integer", "10", "Points around the trunk; thinner branches get fewer."),
        opt("seed", "integer", "1", "Same seed, same tree."),
    ], r#"{"op":"tree","name":"oak","height":5,"crown":[{"center":[0,0,3.6],"size":[2.2,2.0,1.4]},{"center":[1.2,0,2.8],"size":[1.0,1.0,0.8]}],"gnarl":0.5,"leaf_size":0.4,"leaves":250,"style":"stylised"}"#),
    op!("roof", "create", crate::procgen::op_roof, creates, "A roof with thickness and overhang over a rectangular building, in the standard forms, with optional courses of tiles. z = 0 of the roof is the top of the walls. Makes NAME and, with tiles, NAME_tiles.", [
        opt("width", "number", "4", "Building size along x (wall to wall, without overhang)."),
        opt("depth", "number", "3", "Building size along y."),
        opt("type", "string", "gable", "gable (two slopes), hip (four slopes), pyramid (four slopes to a point: towers, pavilions), shed (one slope: the low edge is at the front, -y, and it rises toward +y; turn it with `rotate` [0,0,degrees]. A porch or lean-to roof is a shed roof with `pitch` 10 to 20 whose high edge meets the house wall), gambrel (barn: steep then shallow), mansard (steep on all four sides, shallow top)."),
        opt("pitch", "number", "40", "Slope in degrees. 20 to 30 is low and modern, 40 to 50 a cottage, 55 to 65 steep fairy-tale or alpine."),
        opt("overhang", "number", "6% of the smaller side", "How far the roof sticks out past the walls."),
        opt("thickness", "number", "3% of the smaller side", "Thickness of the roof slab."),
        opt("ridge", "x | y", "the longer side", "Direction the ridge runs."),
        opt("lower_pitch", "number", "68", "Gambrel and mansard: slope of the steep lower part."),
        opt("break", "number", "0.3", "Gambrel and mansard: where the slope changes, as a share of the run."),
        opt("tiles", "integer", "0", "Courses of tiles up each slope (0 for a plain roof). 6 to 9 for chunky stylised shingles, 10 to 16 for a realistic roof."),
        opt("tile_style", "string", "shingles", "\"shingles\": every course is cut into separate tiles with rounded lower corners, shifted half a tile from row to row, slightly uneven, in three tones (NAME_tiles, NAME_tiles_2, NAME_tiles_3). \"courses\": plain overlapping strips."),
        opt("tile_width", "number", "0.85 x course height", "Width of one shingle."),
        opt("sag", "number", "0", "The ridge dips by this much in the middle: old, hand-made and fairy-tale roofs. About 3 to 8% of the width. Costs triangles: each slope is cut into 6 strips. The ridge keeps its height at the two ends and is lowest in the middle, so a gable wall or chimney base that stands away from the ends pokes through: lower it by the sag."),
        opt("sweep", "number", "0", "The eaves kick up by this much so the slope curves like a witch's hat or a pagoda. About 5 to 15% of the roof height. Costs triangles: each slope is cut into 4 bands."),
        opt("seed", "integer", "1", "Same seed, same shingle layout."),
        opt("tile_thickness", "number", "half the roof thickness", "How far each course stands up at its lower edge."),
        opt("tile_color", "color", "a darker roof colour", "Colour of the tile courses."),
    ], r#"{"op":"roof","name":"roof","width":4,"depth":3,"type":"gable","pitch":45,"overhang":0.3,"tiles":8,"sag":0.15,"sweep":0.12,"at":[0,0,2.6]}"#),
    op!("facade", "create", crate::procgen::op_facade, creates, "A wall with real openings, by splitting it into floors and bays (a split grammar): every bay of every floor gets a window cut right through the wall, with frame, sill, lintel, glazing bars and glass set back in the reveal; one ground-floor bay can be a door with planks, handle and step. Makes NAME (wall), NAME_trim, NAME_glass, NAME_door, NAME_shutters. The wall's outside face is at y = 0 looking to the front (-Y), base at z = 0, centred on x.", [
        opt("width", "number", "4", "Wall width."),
        opt("height", "number", "2.6", "Wall height to the eaves (all floors together)."),
        opt("floors", "integer", "1", "Number of storeys."),
        opt("bays", "integer", "3", "Number of window positions across."),
        opt("thickness", "number", "9% of a floor", "Wall thickness; the reveal depth that makes the wall read as solid."),
        opt("door", "integer", "none", "Bay (from 0 at the left) that has the door on the ground floor."),
        opt("skip", "[floor,bay][]", "none", "Positions left as plain wall, e.g. [[0,0],[1,2]]."),
        opt("siding", "integer", "0", "Horizontal lap boards (clapboard, plank siding) on the outside: this many boards over the wall height, continued up the gable. Each board is one tilted strip between the openings, so it shades as a real board for about 2 triangles; 10 to 16 boards reads well. Alternate boards go into NAME_siding and NAME_siding_2 in two close tones."),
        opt("siding_depth", "number", "about 0.02", "How far the lower edge of each board stands out."),
        opt("siding_color", "color", "a little darker than the wall", "Colour of the boards."),
        opt("openings", "object[]", "none", "Extra openings placed freely, for walls that are not a regular grid: [{\"x\": centre from the middle of the wall, \"z\": lower edge, \"width\", \"height\", \"arch\": 0..1, \"door\": true}]. They may span floors (a tall door, a shop window). With `gable` set, an opening whose z is at or above the wall height is cut into the gable triangle (an attic window). Use `bays` 1 with `skip` [[0,0]] for a wall with only free openings."),
        opt("window_width", "number", "45% of a bay", "Window opening width."),
        opt("window_height", "number", "45% of a floor", "Window opening height."),
        opt("sill_height", "number", "33% of a floor", "Height of the window's lower edge above its floor."),
        opt("door_width", "number", "fits the bay", "Door opening width."),
        opt("door_height", "number", "80% of a floor", "Door opening height."),
        opt("panes", "[columns,rows]", "[2,2]", "Glass panes per window, divided by glazing bars."),
        opt("arch", "number", "0", "Arched window heads: 0 square, 1 a full half circle, 0.3 to 0.5 a shallow arch. The arch is cut through the wall and gets a curved frame and glass. Cottages, churches, stylised houses."),
        opt("door_arch", "number", "same as arch", "Arched door head, 0 to 1."),
        opt("frame", "number", "scaled to the floor", "Frame bar width."),
        opt("shutters", "boolean", "false", "A shutter on each side of every window."),
        opt("between", "number", "0", "For a side wall that runs between two others: their thickness. The wall is shortened by that much at each end so the corners do not overlap."),
        opt("gable", "number", "0", "Roof pitch in degrees: adds the triangular gable top to this wall (use the roof's pitch)."),
        opt("lit", "boolean", "false", "Glass glows warm, as at night."),
        opt("trim_color", "color", "dark wood", "Frames, sills, lintels."),
        opt("glass_color", "color", "pale blue", "Glass."),
        opt("door_color", "color", "wood", "Door leaf."),
        opt("shutter_color", "color", "green", "Shutters."),
        opt("closed_trim", "boolean", "false", "Frames, sills, bars and glass normally leave out the faces hidden against the wall or each other (about half the triangles; the parts are open shells marked double sided). true makes every bar a closed box, for printing or booleans."),
    ], r#"{"op":"facade","name":"front","width":4,"height":2.6,"bays":3,"door":1,"arch":1,"shutters":true}"#),
    op!("plant", "create", crate::procgen::op_plant, creates, "A leafy plant in one call: stems that arch out from one spot in all directions, one shaped leaf blade on each, and a pot with soil. Houseplants, potted plants, hostas, young banana or rubber plants, lily pads on stalks, tufts of broad leaves, with `leaf_shape` blade also agaves and grass-like clumps. About 20 triangles a leaf (40 with thickness) and 150 for the pot.", [
        opt("leaves", "integer", "8", "Number of leaves, each on its own stem, arranged in a spiral. Ignored when `leaf_at` places them."),
        opt("face_toward", "vec3", "none", "Roll every blade about its length so its upper face leans toward this direction: [0,-1,0.3] shows the broad faces to the front camera, as a drawn plant does. Blades that would point straight at that side hang down instead of showing end-on. With `leaf_at` this is on by default toward the front and up ([0,-1,0.9]), so the leaves read from the front and still have depth from the side; [0,0,0] turns it off, and then the faces look up and outward."),
        opt("face_outward", "number", "0.7", "With face_toward: how much each leaf also turns its face outward from the plant's axis, so leaves at the sides and back show a face from there too. 0 points every leaf the same way."),
        opt("veins", "boolean", "true with leaf_at, else false", "A raised midrib and three pairs of side veins on every leaf, as the object NAME_veins in a darker green: about 18 triangles a leaf."),
        opt("pot_rim", "string", "band", "band: a flat collar round the top of the pot. rolled: a thick rounded lip, as on a clay pot."),
        opt("leaf_at", "[[x,y,z],...]", "none", "Place every leaf yourself: the middle of each blade, read from the picture (x right, z up from the ground, y depth with negative toward the front camera). Each blade points away from the plant's axis and its stem arches up from the pot to it. Spread the y values: leaves at the front, sides and back, or the plant is a flat fan."),
        opt("height", "number", "1", "Overall height including the pot."),
        opt("leaf_shape", "string", "oval", "oval, round (a disc), round_tip (a disc ending in a small point: the usual houseplant leaf), pointed (broad base, sharp tip), heart, or blade (long and narrow)."),
        opt("leaf_length", "number", "0.42 x height", "Length of a blade."),
        opt("leaf_width", "number", "0.7 x length", "Widest width of a blade."),
        opt("leaf_thickness", "number", "0.1 x leaf_length", "Thick, closed leaves that hold up from every side, as in clay, toy and cartoon styles. 0 gives thin two-sided blades at half the triangles."),
        opt("fold", "number", "0.15", "How much the blade folds up along its midrib, -1 to 1. 0 is flat."),
        opt("droop", "number", "0.25", "How much the blade hangs toward its tip."),
        opt("leaf_pitch", "number", "-35", "Degrees the blades of the outer leaves point above level. Negative hangs them tip-down so their upper faces show from the side, as most houseplants hold them; positive lifts the tips. Inner leaves stand 25 degrees higher. Ignored for leaves placed with `leaf_at`: those lie as drawn."),
        opt("spread", "number", "60", "Degrees the outermost leaves lean away from upright. 20 is a tight upright plant, 90 lies flat. Ignored with `leaf_at`: move the points instead."),
        opt("stem_radius", "number", "0.02 x height", "Thickness of the stems."),
        opt("stem_segments", "integer", "4", "Sides round each stem, 3 to 12. A stem costs 8 x this in triangles."),
        opt("leaf_segments", "integer", "6", "Divisions along a blade; 3 for low-poly."),
        opt("pot", "boolean", "true", "Add a pot with a rim and soil (objects NAME_pot, NAME_soil)."),
        opt("pot_height", "number", "0.32 x height", "Height of the pot."),
        opt("pot_radius", "number", "0.24 x height", "Radius of the pot at its rim."),
        opt("pot_segments", "integer", "14", "Sides of the pot."),
        opt("stem_color", "color", "darker leaf colour", "Colour of the stems (NAME_stems)."),
        opt("pot_color", "color", "terracotta", "Colour of the pot."),
        opt("seed", "integer", "1", "Same seed, same plant."),
    ], r#"{"op":"plant","name":"plant","leaves":8,"height":1.2,"leaf_shape":"round","leaf_thickness":0.03,"spread":65}"#),
    op!("rock", "create", crate::procgen::op_rock, creates, "A boulder or stone with large flat planes and hard ridges, about 60 to 200 triangles: the hull of scattered points, chiselled with flat cuts and set into the ground. Use it for rocks, boulders, rubble, cliffs pieces, stepping stones and crystals instead of a displaced sphere, which comes out as a smooth potato at many times the triangles.", [
        opt("size", "number|vec3", "[1.2,1,0.8]", "Overall size before cutting."),
        opt("seed", "integer", "1", "Another seed gives another stone."),
        opt("cuts", "integer", "7, or 14 with outline", "Flat chisel cuts: more gives more, smaller planes. 0 keeps the raw hull. With `outline` the cuts only shape the front and back, so the drawn silhouette stays: 9 gives a few big planes, 14 a chiselled boulder, 20 to 30 a knobbly one with many chipped corners."),
        opt("outline", "[x,z][]", "none", "The stone's silhouette seen from the front, 6 to 12 corner points read from the picture (x across, z up, lowest point at z 0). The stone gets exactly this outline, with angled faces toward front and back. Replaces `size`; no chisel cuts or sinking unless asked for."),
        opt("depth", "number", "0.9 of the smaller outline side", "With `outline`: front-to-back size."),
        opt("blocks", "integer", "1", "With `outline`: build the stone as this many lumps grown out of one core (2 to 6), each with its own planes, so deep creases run where they meet and the outline turns knobbly. Still one closed solid; 100 to 140 triangles a lump, so 3 lumps is about 350. Only for boulders that are clearly several separate masses; it has lost to the plain stone in blind comparisons, so render it beside the plain one and keep it only if it is clearly closer to the picture."),
        opt("cracks", "integer", "0", "Cracks across the large visible faces: each a narrow, sharp V groove with a kink, cut into the stone, its inside dark so it reads as a dark line (about 55 triangles each). 2 to 4 when the picture shows a cracked or fractured boulder."),
        opt("points", "integer", "26", "Points the raw hull is made from: fewer is blockier."),
        opt("roughness", "number", "0.35", "0 is a near-ellipsoid, higher is lumpier, up to 0.9."),
        opt("sink", "number", "0.18", "Share of the height cut off underneath so it sits flat on the ground."),
        opt("moss", "number", "0", "0 to 1: moss in a green (`moss_color`) over the parts that look up, creeping over the edges in patches: 0.3 only the top, 0.7 well down the shoulders. No extra triangles."),
        opt("moss_color", "color", "green", "Colour of the moss."),
        opt("tones", "boolean", "true", "Colour variation at no triangle cost: the stone stays ONE closed object and gets a small tone map texture, so every plane has its own grey, the stone darkens toward the ground, crack insides are dark and moss creeps over the upward corners in patches. false gives plain flat colours, with moss and cracks as the separate objects NAME_moss and NAME_cracks."),
    ], r#"{"op":"rock","name":"boulder","size":[1.4,1.1,0.9],"seed":3,"moss":0.5}"#),
    op!("voxels", "create", crate::procgen::op_voxels, creates, "Lay a shape out as coarse blocks written as text, then get it back as one rounded, connected surface (or as plain cubes). A way to block out a whole form by position before refining it: islands, rocks, terrain steps, chunky characters, creatures, furniture, stylised props, car bodies. Each character in a row is one block; different characters can have different colours. VOXEL-FIRST: block the volume and silhouette with \"smooth\": 0 (plain cubes), look at it, fix it, then `rebuild` it into clean game geometry that follows the blocks' lines.", [
        opt("layers", "string[][]", "none", "Layers of rows of characters. '.' or space is empty, anything else a filled block. View \"top\": layers from the ground up, each a plan from above with the back row first. View \"front\": layers from front to back, each a picture from the front with the top row first."),
        opt("shapes", "object[]", "none", "Instead of (or on top of) layers: fill blocks with solids in scene units, in order: {\"box\": [[x0,y0,z0],[x1,y1,z1]]}, {\"ball\": [x,y,z], \"radius\": r or [rx,ry,rz]}, {\"line\": [[x,y,z], ...], \"radius\": r or \"radii\": [...]} (a capsule chain: limbs, necks, tails, branches). Add \"carve\": true to empty the blocks instead (wheel arches, windows, a mouth), \"block\": \"c\" to fill with palette character c. Faster than typing layers for anything over about 12 blocks a side."),
        opt("mirror", "boolean", "false", "Make the blocks symmetric about x = 0 (the +x half is copied to -x): build one side of a character, car or creature."),
        opt("view", "top | front", "top", "How the layers are drawn. \"front\" is usually easier for things with a face or silhouette: draw the front elevation, repeat or vary it going back."),
        opt("cell", "number", "0.1", "Size of one block."),
        opt("palette", "object", "none", "Colour per character, e.g. {\"s\":\"#e9b48e\",\"h\":\"#7b4626\"}."),
        opt("smooth", "integer", "3", "0 keeps the cubes; higher rounds more (about half a block at 3)."),
        opt("detail", "integer", "3", "Surface samples per block when smoothing, 1 to 6."),
        opt("max_triangles", "integer", "2500", "Triangle cap of the smooth result."),
    ], r#"{"op":"voxels","name":"mushroom","view":"front","cell":0.1,"layers":[["......",".cccc.","..ss..","..ss.."],[".cccc.","cccccc","..ss..","..ss.."],[".cccc.","cccccc","..ss..","..ss.."],["......",".cccc.","..ss..","..ss.."]]}"#),
    op!("loft", "create", h4::op_loft, creates, "One smooth surface through a stack of cross-sections: torsos, tunics, boots, car bodies, hulls, bottles that are not round. Each section sits at a position along the axis and has its own width, depth, centre and squareness, so the shape can swell, pinch, lean and go from round to boxy. Use it instead of stacking boxes and cylinders.", [
        opt("sections", "object[]", "none", "Cross-sections in order along the axis: {\"at\": position along the axis, \"size\": [half width, half depth], \"offset\": [u, v] centre shift (optional), \"square\": 0 round to 1 boxy (optional)}. For axis z the size is [x, y]; for axis y it is [x, z]; for axis x it is [y, z]."),
        opt("rings", "[[x,y,z],...][]", "none", "Instead of sections: free-form loops of 3D points, every loop with the same number of points, joined in order."),
        opt("axis", "x | y | z", "z", "Direction the sections are stacked along."),
        opt("segments", "integer", "16", "Points around each section."),
        opt("smooth", "integer", "2 (0 with rings)", "Extra sections interpolated between each pair on a smooth curve (0 gives straight sides). Works with `rings` too."),
        opt("caps", "boolean", "true", "Close the two ends."),
    ], r#"{"op":"loft","name":"torso","sections":[{"at":0.8,"size":[0.16,0.1]},{"at":1.0,"size":[0.14,0.09]},{"at":1.25,"size":[0.2,0.11],"square":0.3},{"at":1.35,"size":[0.08,0.07]}]}"#),
    op!("sweep", "create", crate::curves::op_sweep, creates, "Carry a cross-section along a smooth 3D spline: horns, tails, tentacles, vines, handles, rails, picture frames, car trim, sword guards, roots, cables, pipes with a square or star profile. The path passes through its points (centripetal Catmull-Rom); the section can be a preset or your own spline outline, can grow, shrink, flatten and twist along the way, and can morph from one profile into another (a round stem into a flat leaf, a square neck into a round head). Rings follow the curve without twisting (rotation-minimising frames), and crowd where the path bends.", [
        req("path", "[[x,y,z],...]", "Points the centre line passes through, in order (2 or more)."),
        opt("profile", "string | [[u,v],...]", "circle", "The cross-section: circle, rounded, square, half (round top, flat bottom), lens (two sharp sides: blades, leaves, fins), triangle, diamond, star; or your own outline as control points of a smooth closed spline in profile units, u to the right and v up when looking along the path. Start it at the top and go round to the right."),
        opt("corners", "true | integer[]", "none", "For your own profile: indices of points that stay sharp, or true for a straight-edged polygon."),
        opt("size", "number | [w,h]", "0.1", "Half width, or [half width, half height], of the profile (presets span -1 to 1; your own points are multiplied by it)."),
        opt("profiles", "object[]", "none", "Instead of profile: several sections along the path, each {\"at\": 0 to 1 along the path, \"profile\": preset or points, \"size\": ..., \"corners\": ...}; the shape morphs smoothly from one to the next."),
        opt("scale", "number[] | [w,h][]", "none", "Size multiplier along the path, spread evenly (or one per path point when the counts match): [1, 0.6, 0] tapers to a point; [[1,1],[1,0.3]] flattens. A 0 closes the end to a tip."),
        opt("twist", "number | number[]", "0", "Degrees of roll over the whole path, or a list of angles along it."),
        opt("up", "vec3", "[0,0,1]", "Which way the profile's v points at the start of the path (kept without twisting after that)."),
        opt("segments", "integer", "by profile", "Points around the section."),
        opt("samples", "integer", "auto", "Rings along the whole path; by default one per path point plus one per 20 degrees of bend (more where it scales or twists). A sweep costs about 2 x rings x segments triangles: thin trim wants 4 to 8 segments and few rings."),
        opt("path_corners", "true | integer[]", "none", "Path point indices where the path turns sharply instead of curving (a frame corner, a bent pipe joint)."),
        opt("closed", "boolean", "false", "Join the path's end to its start: rings, frames, hoops, wreaths."),
        opt("caps", "boolean", "true", "Close the two ends."),
    ], r#"{"op":"sweep","name":"horn","path":[[0,0,0],[0.1,0,0.25],[0.3,0,0.4],[0.45,0,0.35]],"profile":"circle","size":0.08,"scale":[1,0.7,0.35,0]}"#),
    op!("patch", "create", crate::curves::op_patch, creates, "A smooth curved sheet through a grid of control points, rows by columns (a Catmull-Rom surface that passes through every point): leaves, petals, wings, ears, capes, sails, flags, fins, shells, car panels and hoods, roof sheets that sag. Give the sheet a thickness to make it a closed solid.", [
        req("grid", "[[x,y,z],...][]", "Rows of control points, every row the same length (2 or more rows of 2 or more). Rows run across the sheet; the surface passes through every point."),
        opt("samples", "integer", "3", "Faces per span between control points, in both directions (1 to 16)."),
        opt("thickness", "number", "0", "0 leaves a thin sheet seen from both sides; above 0 gives a closed solid that thick."),
        opt("closed", "boolean", "false", "Join each row's end to its start: a sleeve, a skirt, a lampshade, a cone of petals."),
    ], r#"{"op":"patch","name":"leaf","grid":[[[0,0,0],[0,0,0],[0,0,0]],[[-0.06,0.1,0.02],[0,0.1,0],[0.06,0.1,0.02]],[[-0.05,0.2,0.01],[0,0.2,-0.01],[0.05,0.2,0.01]],[[0,0.28,-0.03],[0,0.28,-0.03],[0,0.28,-0.03]]],"thickness":0.006}"#),
    op!("profile_loft", "create", crate::curves::op_profile_loft, creates, "One closed smooth body from two drawings: its outline seen from the SIDE and its outline seen from ABOVE, each a smooth spline through a few points. Every cross-section is a rounded box fitted inside both outlines, so the body matches the side and top silhouettes exactly: car and truck bodies, boat hulls, fish, birds' bodies, shoes, bread, fuselages, guitar bodies, bathtubs, sofas. Far closer to a vehicle's real form than stacked boxes.", [
        req("side", "[[along,z],...]", "Outline seen from the side, as points going round the shape: along the length (x for axis x) and height z. A car: front bumper, bonnet, windscreen, roof, rear window, boot, rear bumper, and back along the underside."),
        opt("top", "[[along,across],...]", "none", "Outline seen from above, as points going round: along the length and across it. Give this or `width`."),
        opt("width", "number", "none", "Constant full width, when the shape is as wide everywhere."),
        opt("square", "number | [top,bottom]", "[0.3,0.6]", "Cross-section shape from 0 (round) to 1 (boxy); a pair sets the upper and lower half separately (a car: [0.45, 0.85])."),
        opt("side_corners", "true | integer[]", "none", "Indices of side outline points that stay sharp (the bumper's corner, the windscreen's foot)."),
        opt("top_corners", "true | integer[]", "none", "Indices of top outline points that stay sharp."),
        opt("axis", "x | y | z", "x", "The direction of the length. \"z\" stands the body up (a torso, a beard, a bottle, a tower): then `side` is the FRONT outline as [x, z] points and `top` the SIDE outline as [y, z] points, and `square` [top, bottom] means [right half, left half]."),
        opt("rings", "integer", "18", "The most cross-sections along the length; they crowd where the outlines change, and rings that a straight blend of their neighbours would reproduce are left out (the result reports how many stayed). Straight stretches cost nothing."),
        opt("segments", "integer", "16", "Points round each cross-section."),
        opt("caps", "boolean", "true", "Close the two ends."),
    ], r#"{"op":"profile_loft","name":"car_body","side":[[-2,0.25],[-2.05,0.6],[-0.9,0.8],[-0.3,1.35],[0.9,1.35],[1.6,0.95],[2.05,0.85],[2.05,0.3],[1.6,0.2],[-1.6,0.2]],"top":[[-2.05,0],[-1.9,0.85],[1.9,0.88],[2.05,0],[1.9,-0.88],[-1.9,-0.85]],"square":[0.45,0.85],"side_corners":[7,8,9,0]}"#),
    op!("strands", "create", h3::op_strands, creates, "Tapering, flattened locks that grow out of a surface and bend under gravity: hair, fur, beards, manes, grass, reeds, palm fronds, feathers, tentacles. Each strand starts inside the surface, is widest a third of the way along and ends in a point. Far better than spheres or cones for anything that reads as locks or blades.", [
        req("on", "string", "Object whose surface the strands grow from (scalp, body, ground)."),
        opt("where", "expression", "whole surface", "Rule for where roots may sit, on x y z, nx ny nz (surface normal), u v w (0..1 across the object's box). E.g. \"w > 0.45 and ny > -0.2\" for a scalp that leaves the face free, \"nz > 0.7\" for the top of the ground."),
        opt("count", "integer", "40", "Number of strands."),
        opt("length", "number | [min,max]", "25-40% of the object", "Strand length."),
        opt("width", "number | [min,max]", "22% of length", "Width at the widest point."),
        opt("flat", "number", "0.4", "Thickness divided by width: 1 round (tentacles, spikes), 0.1 blade (grass, feathers)."),
        opt("droop", "number", "0.5", "Pull of gravity along the strand: 0 sticks straight out, 1 hangs, negative lifts."),
        opt("curl", "number", "0.15", "Random sideways bend, 0 to 1."),
        opt("direction", "[x,y,z]", "surface normal", "Direction to comb the strands toward."),
        opt("lean", "number", "0.5 with direction", "How strongly they follow 'direction' instead of the surface normal, 0 to 1."),
        opt("segments", "integer", "4", "Points around each strand."),
        opt("steps", "integer", "4", "Points along each strand."),
        opt("seed", "integer", "1", "Same seed, same layout."),
    ], r#"{"op":"strands","name":"hair","on":"head","where":"w > 0.45 and ny > -0.2","count":60,"length":[0.08,0.14],"droop":0.8}"#),
    op!("reshape", "modify", h4::op_reshape, mutates, "Move or delete vertices by a rule written as a small expression. This is the per-vertex scripting step: cut an opening by position, add grooves or waves, flare a hem, flatten a base, taper or bulge by height. Variables: x y z (position), nx ny nz (normal), u v w (0..1 across the object's box in x, y, z), i (vertex number). Functions: sin cos abs sqrt min max pow clamp mix smoothstep atan2(y,x) floor mod noise(x,y,z) if(cond,a,b) and more; angles are in radians. Ribs round an upright stem: \"push\":\"0.03*cos(8*atan2(y,x))\" gives 8 of them.", [
        req("object", "string", "Object to change."),
        opt("where", "expression", "all vertices", "Rule that picks vertices, e.g. \"z > 1.2 and y < 0\" or \"w < 0.1\"."),
        opt("x", "expression", "unchanged", "New x of each picked vertex, e.g. \"x * (1 + 0.3*w)\"."),
        opt("y", "expression", "unchanged", "New y."),
        opt("z", "expression", "unchanged", "New z, e.g. \"max(z, 0)\" for a flat base."),
        opt("push", "expression", "0", "Distance to move each picked vertex along its normal, e.g. \"0.02*noise(x*4,y*4,z*0.8)\" for bark grooves."),
        opt("weight", "expression", "1", "How much of the move to apply, 0 to 1, e.g. \"smoothstep(0.2, 0.6, w)\" to fade it in with height."),
        opt("delete", "boolean", "false", "Delete the picked vertices and the faces that use them, leaving an opening."),
    ], r#"{"op":"reshape","object":"tunic","where":"w < 0.25","x":"x*(1+0.4*(0.25-w))","y":"y*(1+0.4*(0.25-w))"}"#),
    op!("skin", "create", h4::op_skin, creates, "One connected body from a skeleton of limbs: every limb is a path of points with a radius at each point, and all of them are fused into a single smooth skin with rounded joints. Round from every angle, unlike an inflated outline. With `image` the limbs are read from the picture (its medial-axis skeleton: torso, head, arms, legs at their real positions and widths); the result lists the limbs so you can correct depth and positions, add limbs and run it again.", [
        opt("image", "string", "none", "Reference picture seen from the front, on a plain background. Limbs are read from it when `limbs` is not given, and the front outline is trimmed to it."),
        opt("limbs", "object[]", "from the image", "Each limb: {\"name\":\"arm_left\",\"path\":[[x,y,z],...],\"radii\":[r,...] or one number,\"depth\":1,\"color\":\"#rrggbb\"}. A limb with \"carve\": true is CUT OUT of the body with a soft edge instead of added: eye sockets, mouths, nostrils, bowls, hollows, the opening of a shell or sleeve. `depth` is front-to-back thickness as a share of the width, one number or one per point: 1 is round, 0.6 is a flattish chest."),
        opt("height", "number", "1", "With `image`: height of the subject in model units."),
        opt("outline", "boolean", "false", "With `image`: also trim the front of the skin to the picture's exact outline. Follows clothes and hair tufts exactly from the front but leaves a cut rim; off gives a clean rounded body."),
        opt("blend", "number", "2 voxels", "How far joints between limbs are rounded, in model units."),
        opt("resolution", "integer", "110", "Grid cells along the longest side, 24 to 260."),
        opt("smooth", "integer", "2", "Relaxation passes on the result."),
        opt("colors", "boolean", "on when limbs have colours", "Flat colours on the skin, from each limb's `color`, or with `image` (off by default there) from the picture's colour areas."),
        opt("max_triangles", "integer", "220 per limb point, between 1200 and 6000", "Triangle cap, any number from 20 up; the skin is reduced to it. 0 keeps the full voxel density."),
        opt("threshold", "number", "80", "With `image`: how different from the background a pixel must be to count as the subject. High enough by default to drop a soft ground shadow; lower it for pale subjects."),
    ], r#"{"op":"skin","name":"body","limbs":[{"name":"torso","path":[[0,0,0.8],[0,0,1.3]],"radii":[0.16,0.19],"depth":0.65},{"name":"head","path":[[0,0,1.42],[0,-0.01,1.6]],"radii":[0.07,0.13]},{"name":"arm_left","path":[[-0.18,0,1.3],[-0.45,0,1.1],[-0.68,-0.03,0.95]],"radii":[0.07,0.055,0.045]}]}"#),
    op!("humanoid", "create", crate::humanoid::op_humanoid, creates, "A human body to start a character from: a named starting body (fitted from free CC0 character models, realistic to chibi) built as one `skin`, scaled to `height`, with knobs for proportions and per-limb edits. Limbs carry the game engine's joint names (Hips, Chest, Neck, Head, UpperArm.L, LowerArm.L, Hand.L, UpperLeg.L, LowerLeg.L, Foot.L, and .R). Pick the body whose build and head size are closest to the reference, then change it to match; clothes, hair and gear go on afterwards as their own shapes. The result returns the `limbs` for a `skin` call when you want full control.", [
        req("base", "string", "Starting body. Realistic (CC0 MakeHuman): adult_male, adult_female, heavy_male, heavy_female, muscular_male, athletic_female, slim_male, child, elder. Stylised (CC0 Quaternius): stylised_hero, stylised_heroine, chibi, big_head_cartoon, brute, hunched_zombie, creature_biped. Blocky toy (CC0 Kenney, soft proportion guides only: build a hard-edged toy's parts with boxes and prisms): blocky_male, blocky_female. A wrong name lists each with its look."),
        opt("height", "number", "1.8", "Height of the starting body in model units (metres for the game engine). `head` and `legs` then change the total; coordinates of every limb are returned."),
        opt("arms", "number", "the body's own pose, at most 72", "Upper arms' angle below horizontal in degrees: 0 is a T-pose (best for rigging), 45 an A-pose, 75 to 85 arms down at the sides."),
        opt("head", "number", "1", "Head size factor: above 1 for cuter or more stylised, below 1 for heroic."),
        opt("build", "number", "1", "Width of everything but the head: 1.2 bulkier, 0.85 thinner."),
        opt("legs", "number", "1", "Leg length factor before scaling to `height`: above 1 for long legs, below 1 for stubby ones."),
        opt("shoulders", "number", "1", "Shoulder width factor."),
        opt("limbs", "object", "none", "Edits by limb name (a name without .L/.R edits both sides): {\"Head\":{\"scale\":1.2},\"Chest\":{\"scale\":1.15,\"depth\":0.8},\"Foot\":{\"length\":1.3},\"Hand\":{\"color\":\"#d9a77c\"},\"Neck\":{\"remove\":true}}. Keys: scale (radii), length (from the limb's first point), move [x,y,z], path (new points; give the .L side, .R is mirrored), radii, depth, color, remove. Model units; nothing is re-grounded after edits."),
        opt("add", "object[]", "none", "Extra limbs in `skin` format and model units: hair mass, nose, ears, belly, tail, horns; \"mirror\":true adds the other side; \"carve\":true cuts (eye sockets, mouth)."),
        opt("blend", "number", "2 voxels", "How far joints between limbs are rounded, in model units."),
        opt("resolution", "integer", "110", "Grid cells along the longest side, 24 to 260."),
        opt("max_triangles", "integer", "3000", "Triangle cap; the skin is reduced to it. A game character body reads well at 1500 to 3000."),
        opt("colors", "boolean", "true", "Flat colours from each limb's `color` (the source model's clothing and skin colours)."),
    ], r##"{"op":"humanoid","base":"stylised_hero","height":1.8,"arms":70,"head":1.1,"limbs":{"Chest":{"color":"#3a5f8a"},"Foot":{"length":1.2}},"add":[{"name":"hair","path":[[0,0.02,1.66],[0,0.05,1.72]],"radii":[0.11,0.09],"color":"#4a2c17"}]}"##),
    op!("carve", "create", h2::op_carve, creates, "Build a solid from two or three reference images of the same object (front, right, top) by intersecting their silhouettes. Captures the overall volume to refine from.", [
        opt("front", "string", "none", "Image seen from the front (looking along +Y)."),
        opt("right", "string", "none", "Image seen from the right side (looking along -X)."),
        opt("top", "string", "none", "Image seen from above, with the front of the object at the bottom of the picture."),
        opt("height", "number", "1", "Height of the result along Z; the other sizes follow the images."),
        opt("resolution", "integer", "64", "Grid cells along the longest side, 8 to 200. Higher keeps finer detail and makes more faces."),
        opt("smooth", "integer", "1", "Smoothing passes that soften the grid's stair steps."),
        opt("threshold", "number", "40", "Background separation, as in trace."),
    ], r#"{"op":"carve","front":"car_front.png","right":"car_side.png","height":1.4,"name":"car"}"#),
    // ---- object
    op!("transform", "object", op_transform, mutates, "Move, rotate and scale an object, or several as one rigid group. Applied to the vertices immediately: there is no separate object transform to forget to apply. Order: scale, rotate, then translate.", [
        opt("object", "string", "none", "One object."),
        opt("objects", "string[]", "none", "Several objects moved together around one shared pivot. A * in a name matches any run of characters, anywhere in the name: [\"arm_l*\"] moves arm_l, arm_l_hand, arm_l_cuff, and [\"*\"] is every object that exists when this operation runs, so put it last (to centre or scale a whole model)."),
        opt("translate", "vec3", "[0,0,0]", "Relative move."),
        opt("move_to", "vec3", "none", "Absolute position: moves the pivot to this point."),
        opt("rotate", "vec3", "[0,0,0]", "Degrees about X, then Y, then Z, around the pivot. Right-handed: a positive angle turns counter-clockwise when you look down the axis toward the origin, so [0,0,90] takes +X to +Y, [90,0,0] takes +Y to +Z (tips an upright part's top toward -Y) and [0,90,0] takes +Z to +X."),
        opt("aim", "vec3", "none", "Turn the object so that its `aim_axis` points along this direction, by the shortest turn: a leaf, arm, branch or barrel built upright along +z is laid out toward [1, 0, 0.5]. Applied after `rotate`; add `axis` and `angle` to roll it about its new length."),
        opt("aim_axis", "string", "z", "Which of the object's axes `aim` points: x, y, z, -x, -y or -z."),
        opt("face", "vec3", "none", "With `aim`: roll the part about its aimed length until its `face_axis` looks as near to this direction as it can. A leaf built along +z with its flat side toward -y, aimed up and out, with \"face\": [0,0,1] shows its upper side to the sky; \"face\": [0,-1,0] shows it to the front camera."),
        opt("face_axis", "string", "-y", "Which of the object's axes `face` turns: x, y, z, -x, -y or -z. Must differ from aim_axis."),
        opt("axis", "vec3", "none", "With `angle`: one turn about any direction through the pivot, applied after `rotate`. Rolls a tilted part about its own length, or tilts a leaf about the line it grows along."),
        opt("angle", "number", "none", "Degrees to turn about `axis`."),
        opt("scale", "number|vec3", "1", "Scale factor(s) about the pivot. Negative mirrors (normals stay correct)."),
        opt("pivot", "string|vec3", "center", "\"center\" (bounding-box centre, of the whole group when there are several), \"bottom\" (centre of the underside), \"origin\" (world origin) or [x, y, z]."),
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
        opt("mirror", "x | y | z", "none", "Flip the copy to the other side of the model along this axis: \"x\" turns a left arm at x = -0.4 into the right arm at x = 0.4. The usual way to make the second of a left/right pair."),
        opt("mirror_at", "number", "0", "Position of the mirror plane on that axis."),
        opt("replace", "boolean", "false", "Overwrite an existing object of that name instead of failing."),
    ], r#"{"op":"duplicate","object":"arm_l","name":"arm_r","mirror":"x"}"#),
    op!("delete", "object", op_delete, mutates, "Delete objects.", [
        opt("object", "string", "none", "One object."),
        opt("objects", "string[]", "none", "Several objects."),
    ], r#"{"op":"delete","object":"scratch"}"#),
    op!("rename", "object", op_rename, mutates, "Rename an object.", [OBJ, req("to", "string", "New unique name.")], r#"{"op":"rename","object":"box_1","to":"base"}"#),
    op!("color", "object", op_color, mutates, "Set an object's colour for renders and export. With `faces`, colour only part of it: those faces become an object of their own (two-tone facets, moss on the upward faces, a painted stripe, a dark underside).", [opt("object", "string", "none", "The object to colour. A * pattern colours every match (wheel_*)."), opt("objects", "string[]", "none", "Several whole objects at once; * patterns work."), req("color", "color", "[r,g,b] in 0..1 or \"#rrggbb\"."), opt("faces", "selection", "none", "Only these faces: a list of face ids or a query such as {\"side\":\"+z\"} (faces looking up). They move into a new object."), opt("as", "string", "OBJECT_colored", "Name of the new object that takes the selected faces (a second use gets OBJECT_colored_2).")], r##"{"op":"color","object":"base","color":"#c0392b"}"##),
    op!("material", "object", h3::op_material, mutates, "Set how surfaces look beyond a flat colour: glow, see-through, two-sided, metal, roughness, or an image texture. Shown in renders and written to GLB.", [
        opt("object", "string", "none", "Object to change."),
        opt("objects", "string[]", "none", "Several objects at once."),
        opt("color", "color", "unchanged", "Base colour."),
        opt("emission", "color", "none", "Glow colour, for windows, lamps, screens, lava."),
        opt("emission_strength", "number", "1", "Glow brightness. Above 1 blooms in engines that support it. With no emission colour it glows in the object's colour."),
        opt("opacity", "number", "1", "0 to 1. Below 1 the surface is see-through (glass, water)."),
        opt("double_sided", "boolean", "false", "Show both sides of each face. Use it for single-layer leaves, cloth, paper and hair cards instead of modelling a second side."),
        opt("metallic", "number", "0", "0 to 1."),
        opt("roughness", "number", "0.7", "0 (mirror-like) to 1 (matt)."),
        opt("texture", "string", "unchanged", "PNG or JPEG file to wrap through the object's UVs, or \"none\" to remove. Needs UVs: `unwrap` first, or use `project_texture`."),
        opt("cutout", "boolean|number", "auto", "Cut away the transparent parts of the texture (leaf and fence cards). On automatically when the texture has transparency; a number sets the alpha threshold."),
        opt("tint", "boolean", "false", "Multiply the texture by the object's colour."),
    ], r##"{"op":"material","object":"window","emission":"#ffd27a","emission_strength":2}"##),
    op!("join", "object", op_join, mutates, "Combine objects into one object without fusing their surfaces. An object has ONE colour: the result takes the first object's, so only join parts of the same colour (to hand over a single file, `export` merges by colour on its own). For one watertight solid use boolean union instead.", [
        req("objects", "string[]", "Objects to combine. They are removed."),
        opt("name", "string", "first object's name", "Name of the result."),
    ], r#"{"op":"join","objects":["seat","back"],"name":"chair"}"#),
    op!("separate", "object", op_separate, mutates, "Split an object into one object per disconnected shell.", [OBJ], r#"{"op":"separate","object":"parts"}"#),
    op!("shade", "object", h2::op_shade, mutates, "Choose smooth or flat shading. Smooth makes curved surfaces look round in renders and exported normals without adding geometry; edges sharper than the angle stay crisp.", [
        opt("object", "string", "all objects", "One object."),
        opt("objects", "string[]", "all objects", "Several objects."),
        opt("mode", "string", "smooth", "smooth or flat."),
        opt("angle", "number", "30", "Faces meeting at less than this many degrees are blended. 180 smooths everything."),
    ], r#"{"op":"shade","object":"vase","mode":"smooth","angle":40}"#),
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
        opt("segments", "integer", "1", "1 is a flat chamfer; 2 or 3 round the edge."),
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
    op!("decimate", "edit", op_decimate, mutates, "Reduce the triangle count while keeping the shape, with one chosen method. Use `optimize` to compare methods and pick automatically.", [
        OBJ,
        opt("ratio", "number", "none", "Fraction of triangles to keep, between 0 and 1. Give this or target_triangles."),
        opt("target_triangles", "integer", "none", "Triangle count to aim for."),
        opt("method", "string", "collapse", "collapse (quadric edge collapse), planar (merge flat regions, lossless), cluster (grid merge, fastest) or voxel (rebuild as an even quad shell). `optimize` tries them all and compares."),
    ], r#"{"op":"decimate","object":"rock","ratio":0.25}"#),
    op!("displace", "edit", op_displace, mutates, "Push vertices along their normals by 3D noise: rocks, terrain, organic roughness. Needs enough vertices to show.", [
        OBJ,
        req("strength", "number", "Maximum displacement distance."),
        opt("scale", "number", "1", "Size of the noise features. Smaller is busier."),
        opt("octaves", "integer", "3", "Layers of detail, 1 to 8."),
        opt("seed", "integer", "0", "Different seeds give different patterns; the same seed always gives the same result."),
    ], r#"{"op":"displace","object":"rock","strength":0.15,"scale":0.6,"seed":7}"#),
    op!("fuse", "edit", h3::op_fuse, mutates, "Melt several overlapping parts into ONE continuous skin with rounded joints, the way a sculpted or cast model looks: an arm flows into the shoulder, a branch into the trunk, a fender into the body. Use it instead of leaving parts poking through each other, for subjects that are one continuous thing in real life. It is not always right (it softens crisp edges and thin parts), so it previews first: by default it changes nothing and returns a before-and-after picture; run it again with \"apply\": true to keep the result. Each part's colour is kept on its area of the skin.", [
        opt("objects", "string[]", "none", "Closed, overlapping parts to fuse. A * in a name matches any run of characters (fender_*, *_l)."),
        opt("object", "string", "none", "A single object: rebuilds it as one skin (fuses its own overlapping shells)."),
        opt("name", "string", "first object", "Name of the fused object."),
        opt("blend", "number", "3 voxels", "How far the joints are rounded, in model units. 0 gives a crisp union; larger gives soft, clay-like transitions."),
        opt("resolution", "integer", "96", "Grid cells along the longest side, 16 to 260. Higher keeps finer detail and costs triangles."),
        opt("smooth", "integer", "2", "Relaxation passes on the result."),
        opt("keep_colors", "boolean", "true", "Keep each part's colour on the fused skin (stored in a small palette texture)."),
        opt("max_triangles", "integer", "1.5 x the parts, 1200 to 6000", "Triangle cap for the fused skin; it is reduced to this after fusing. 0 keeps the full voxel density."),
        opt("keep_sources", "boolean", "false", "Keep the original parts as well."),
        opt("apply", "boolean", "false", "Without it nothing changes: you get a before-and-after picture and numbers to judge whether fusing helps this model. Pass true to keep the result."),
        opt("path", "string", "<name>_fuse_preview.png", "Where the before-and-after picture goes."),
    ], r#"{"op":"fuse","objects":["torso","arm_*","leg_*","neck","head"],"name":"body","blend":0.04}"#),
    op!("sculpt", "edit", h3::op_sculpt, mutates, "Soft brush for detail on any surface: a bulge, dent, fold, groove, ridge, cheek, knuckle, bark furrow or dented panel. Moves the vertices near a spot or along a stroke, fading out smoothly at the radius. Needs enough vertices under the brush: subdivide first.", [
        OBJ,
        opt("at", "vec3", "none", "One spot on or near the surface."),
        opt("path", "vec3[]", "none", "A stroke through several points, for grooves, folds, ridges and seams."),
        req("radius", "number", "Brush size in model units."),
        opt("mode", "string", "inflate", "inflate (out along the surface normal; negative strength dents and grooves), push (along `direction`), pinch (pull toward the stroke: sharpens a ridge or crease), smooth (soften) or flatten."),
        opt("strength", "number", "0.3 x radius", "Distance moved at the centre of the brush, in model units. For smooth, flatten and pinch it is an amount from 0 to 1."),
        opt("direction", "vec3", "none", "Direction for mode push."),
        opt("mirror", "string", "none", "\"x\", \"y\" or \"z\": repeat the stroke mirrored across that axis, for symmetric subjects."),
        opt("snap", "boolean", "true", "Move each stroke point onto the nearest point of the surface first, so rough coordinates are enough."),
    ], r#"{"op":"sculpt","object":"trunk","path":[[0.3,-0.4,0.2],[0.25,-0.42,1.2]],"radius":0.08,"strength":-0.05}"#),
    op!("twist", "edit", op_twist, mutates, "Twist the mesh around an axis, progressively along its length.", [OBJ, req("angle", "number", "Total twist in degrees from one end to the other."), AXIS_Z, opt("pivot", "vec3", "bounding-box centre", "Point the axis passes through.")], r#"{"op":"twist","object":"column","angle":90}"#),
    op!("taper", "edit", op_taper, mutates, "Scale the cross-section progressively along an axis.", [OBJ, req("factor", "number", "Scale at the far end of the axis; the near end stays at 1. 0 comes to a point."), AXIS_Z, opt("pivot", "vec3", "bounding-box centre", "Point the axis passes through.")], r#"{"op":"taper","object":"leg","factor":0.5}"#),
    op!("bend", "edit", op_bend, mutates, "Bend the mesh into an arc along an axis. Needs subdivisions along that axis to look smooth.", [OBJ, req("angle", "number", "Total bend in degrees."), AXIS_Z], r#"{"op":"bend","object":"pipe","angle":90}"#),
    op!("boolean", "edit", op_boolean, mutates, "Combine solids: union fuses, difference cuts the tool out of the object, intersection keeps only the overlap. Both must be closed. The tool objects are consumed unless keep_tools is set.", [
        OBJ,
        req("mode", "string", "union, difference or intersection."),
        opt("tool", "string", "none", "The other object."),
        opt("tools", "string[]", "none", "Several other objects, applied in order. Patterns with * anywhere in the name work (vent_*, *_trim)."),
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
    op!("project_texture", "edit", h3::op_project_texture, mutates, "Paint a picture onto objects by projecting it straight through them from one side. The picture's subject is fitted to the objects' outline in that view. The quickest way to carry a reference image's colours and details onto a model.", [
        opt("object", "string", "none", "Object to paint."),
        opt("objects", "string[]", "none", "Several objects painted as one picture, so parts keep their place in it."),
        req("image", "string", "PNG or JPEG."),
        opt("view", "string", "front", "Side the picture is seen from: front, back, left, right or top."),
        opt("fit", "string", "subject", "subject: the picture's subject (background removed) fills the objects' outline. image: the whole picture does."),
        opt("threshold", "number", "40", "Background separation, as in `trace`."),
    ], r#"{"op":"project_texture","objects":["body","head"],"image":"refs/character.jpg"}"#),
    op!("name_faces", "edit", h2::op_name_faces, mutates, "Give a set of faces a name. Named faces can be selected by that name later, and the names follow the faces through later edits (extrude, bevel, boolean, subdivide and the rest).", [
        OBJ, FACES_REQ,
        req("name", "string", "The name, e.g. \"lid_seat\". Faces have one name each; naming them again replaces it."),
    ], r#"{"op":"name_faces","object":"body","faces":{"side":"+z","extreme":true},"name":"deck"}"#),
    op!("unwrap", "edit", h2::op_unwrap, mutates, "Create UV texture coordinates and report their quality. Do this last: operations that change topology drop UVs.", [
        OBJ,
        opt("method", "string", "smart", "smart (islands of similarly facing faces, packed), box (six-sided projection, packed), cylinder or sphere (wrapped around `axis`), planar (flat projection along `axis`)."),
        opt("angle", "number", "66", "smart only: how far a face may turn from its island's direction. Smaller makes more, flatter islands."),
        opt("axis", "string", "z", "Axis for cylinder, sphere and planar."),
        opt("margin", "number", "0.01", "Gap around each island as a fraction of the texture (smart and box)."),
    ], r#"{"op":"unwrap","object":"crate","method":"smart"}"#),
    op!("remesh", "edit", h2::op_remesh, mutates, "Rebuild a closed object as one even all-quad skin (voxel remesh). Fuses overlapping shells, removes hidden interior faces and self-intersections. Rounds sharp edges and loses detail smaller than a voxel.", [
        OBJ,
        opt("resolution", "integer", "48", "Voxels along the longest side, 4 to 320. Give this or voxel_size."),
        opt("voxel_size", "number", "none", "Voxel edge length in scene units."),
        opt("smooth", "integer", "1", "Relaxation passes along the surface."),
    ], r#"{"op":"remesh","object":"creature","resolution":64}"#),
    op!("rebuild", "edit", crate::curves::op_rebuild, mutates, "The second half of the voxel-first workflow: take a closed blockout (cubes from `voxels` with smooth 0, a pile of boxes and spheres, a `carve` result) and rebuild it as clean game geometry that follows the blockout's volume and lines. \"sections\" cuts it into cross-section outlines along an axis, smooths their block steps away and joins them with rings of quads (clean, even topology that you set with `rings` and `segments`; rings crowd where the shape changes). \"planes\" gives a faceted low-poly shell of a chosen triangle count (rocks, stylised props, terrain), \"smooth\" an even rounded skin. Block out freely, then rebuild: the result reports how far it strays from the blockout.", [
        opt("object", "string", "none", "The blockout. Give this or `objects`."),
        opt("objects", "string[]", "none", "Several blockout parts rebuilt as one volume (patterns with * work)."),
        opt("method", "sections | planes | smooth", "sections", "How to rebuild (see above)."),
        opt("pieces", "object[]", "none", "Rebuild a blockout part by part in one call, each part with its own box, axis and settings, into one object: [{\"name\":\"trunk\",\"box\":[[-0.3,-0.3,0.7],[0.3,0.3,1.6]],\"axis\":\"z\"}, {\"name\":\"arm_r\",\"box\":[[0.25,-0.2,0.8],[0.6,0.2,1.4]],\"axis\":[0.4,0,-1]}, ...]. Each piece takes the blockout inside its box (boxes may overlap so parts reach into each other) and any of method, axis, rings, segments, soften, triangles, resolution. The way to rebuild a whole figure: arms rebuilt with the trunk melt into the shoulders and come out as flat ring stacks."),
        opt("axis", "x | y | z | [x,y,z]", "auto", "Sections only: the direction the outlines are stacked along, a named axis or any direction such as [0.3, 0, -1] for a slanted forearm. Default: z when the shape is about as tall as it is long, otherwise its longest side. A car or a fish: x (its length); a standing figure, a vase, a tree trunk: z."),
        opt("rings", "integer", "14", "Sections only: the most cross-sections; rings that a straight blend of their neighbours would reproduce are left out, so flat stretches cost nothing (the result reports `stations`)."),
        opt("segments", "integer", "12", "Sections only: points round each cross-section."),
        opt("soften", "number", "the block size", "How much to round off: block steps, small notches and corners smaller than this go (scene units). Defaults to about the size of one block for a voxel blockout."),
        opt("triangles", "integer", "240 (planes), 1500 (smooth)", "Planes and smooth: triangle count."),
        opt("resolution", "integer", "64", "Sampling cells along the longest side (12 to 220)."),
        opt("as", "string", "none", "Keep the blockout and put the rebuilt shape in a new object of this name (otherwise it replaces the blockout)."),
        opt("replace", "boolean", "false", "With `as`: overwrite an existing object of that name."),
    ], r#"{"op":"rebuild","object":"car_blocks","method":"sections","axis":"x","rings":16,"segments":14,"as":"car_body"}"#),
    op!("quads", "edit", h2::op_quads, mutates, "Pair neighbouring triangles into quads where the pair is flat and well shaped. Leftover triangles stay.", [
        OBJ, opt("angle", "number", "25", "Largest angle in degrees between two triangles that may be paired."),
    ], r#"{"op":"quads","object":"scan"}"#),
    op!("optimize", "edit", h2::op_optimize, reads, "Try several ways of reducing triangles and measure each against the original (deviation, volume change, watertightness, issues). By default it changes nothing and returns the comparison table, so you decide whether an optimized version is worth it. Use `apply` to take one, and `as` to get it as a second object next to the untouched original.", [
        OBJ,
        opt("ratio", "number", "0.5", "Fraction of triangles to keep. Give this or target_triangles."),
        opt("target_triangles", "integer", "none", "Triangle count to aim for."),
        opt("methods", "string[]", "all", "Methods to try: collapse, planar, cluster, voxel."),
        opt("apply", "string", "none", "A word, not true or false. \"none\": change nothing, just report. \"best\": apply the eligible candidate with the least deviation. Or a method name to apply that one. Defaults to best when `as` is given."),
        opt("as", "string", "none", "Name for a new object that receives the optimized version. The original stays as it is, so both can be rendered, compared and exported."),
        opt("max_deviation_percent", "number", "none", "Reject candidates whose worst deviation exceeds this percentage of the object's size."),
    ], r#"{"op":"optimize","object":"rock","ratio":0.25,"as":"rock_low"}"#),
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
    op!("contacts", "verify", crate::contact::op_contacts, reads, "How separate objects meet: for every pair that is close, whether the surfaces cross, touch, almost touch (with the gap) or one hides inside the other. Catches a wheel, hat, handle or door that floats just off the part it belongs on, which the per-object checks cannot see. Loose parts come with the exact `transform` that closes the gap, and objects that form separate groups are listed.", [
        opt("objects", "string[]", "all", "Objects to check against each other. A * matches any run of characters."),
        opt("object", "string[]", "none", "Only pairs that include these objects (e.g. [\"wheel_*\"]), checked against every other object."),
        opt("near", "number", "auto", "Gap below which two parts count as almost touching. Default per pair: 12% of the smaller part's size, at most 3% of the whole model."),
        opt("all", "boolean", "false", "Also list pairs that are apart (within `near` of each other's boxes)."),
        opt("samples", "integer", "2000", "Surface points per object. More finds smaller gaps on large parts."),
    ], r#"{"op":"contacts","object":["wheel_*"]}"#),
    op!("render", "verify", op_render, reads, "Render a labelled multi-view preview PNG. Problems are drawn on the image: back faces in magenta, open edges in red, non-manifold edges in orange.", [
        opt("objects", "string[]", "all", "Objects to draw."),
        opt("object", "string", "none", "Draw a single object."),
        opt("focus", "string[]", "none", "Zoom in: fit the camera to these objects while still drawing everything else, e.g. [\"head\"] for a close-up of the face."),
        opt("views", "view[]|string", "[\"front\",\"iso\"]", "Views in the sheet (two by default, to keep each look cheap; add \"right\" and \"top\" when depth or the plan matters): front, back, left, right, top, bottom, iso, or {\"azimuth\":deg,\"elevation\":deg}. Shortcuts: \"turntable\" (8 views around) and \"all\" (6 sides). A positive azimuth moves the camera toward +X: a three-quarter picture in which the front is seen together with the side at picture RIGHT is azimuth +30 to +45, front with the side at picture left is -30 to -45."),
        opt("size", "integer", "300", "Pixels per view, 64 to 2048. The default is enough to judge shape; go larger only to read small detail, as a bigger picture costs more to look at."),
        opt("wireframe", "boolean", "false", "Draw face edges to show topology."),
        opt("issues", "boolean", "true", "Draw the issue overlay."),
        opt("axes", "boolean", "true", "Draw the world axes at the origin. Off by default in silhouette mode."),
        opt("mode", "string", "shaded", "shaded, normals (surface direction as colour), depth (near is bright), uv (checkerboard through the UVs) or silhouette (black outline on white)."),
        opt("highlight", "selection", "none", "Preview a face selection on one object: matched faces are painted orange, the rest grey. Use it before an edit to confirm the query selects what you mean."),
        opt("color_by", "string", "object", "\"names\" colours faces by their face name and returns the colour of each name."),
        opt("section", "object", "none", "Cut the view open: {\"axis\":\"x\"|\"y\"|\"z\",\"at\":number} hides everything beyond that coordinate (\"flip\":true hides the other side), or {\"normal\":[x,y,z],\"point\":[x,y,z]}. The cut through solid material is hatched orange. Without `views` you get the view facing the cut plus iso."),
        opt("beside", "string", "none", "Reference image to place to the left of the views, so one picture shows the target and the model together."),
        opt("dimensions", "boolean", "false", "Draw the overall width and height with their values on the axis-aligned views."),
        opt("labels", "boolean", "true", "Draw view names and the size caption. Off by default in silhouette mode, so the picture can be used as a reference image."),
        opt("path", "string", "auto", "Output PNG path, relative to --dir (or the current folder). When omitted the picture is numbered into a `<project>_renders` folder beside the project file (`kiln_renders` without one); the result gives its path."),
    ], r#"{"op":"render","views":["iso","front"],"wireframe":true}"#),
    op!("review", "verify", h2::op_review, reads, "Critique the whole scene before export: mesh issues, parts that float or overlap without being fused, thin walls, tiny or oddly dense objects, missing UVs, failed spec checks. Each finding has a suggested fix.", [], r#"{"op":"review"}"#),
    op!("spec", "verify", h2::op_spec, mutates, "Record what the finished object must satisfy. Later results for that object report which checks pass, so progress is measured instead of judged by eye.", [
        OBJ,
        opt("size", "object|vec3", "none", "Target size per axis: {\"x\": 2, \"z\": [0.9, 1.1]} or [x, y, z]. A single number allows `tolerance` either way; a [min, max] pair is a range."),
        opt("tolerance", "number", "0.02", "Fractional tolerance for single-number targets (0.02 is 2%)."),
        opt("watertight", "boolean", "none", "Must be a closed mesh."),
        opt("no_issues", "boolean", "none", "Must have no errors or warnings."),
        opt("single_shell", "boolean", "none", "Must be one connected piece."),
        opt("max_triangles", "integer", "none", "Triangle cap."),
        opt("min_triangles", "integer", "none", "Minimum triangle count."),
        opt("volume", "number|[min,max]", "none", "Target volume."),
        opt("on_ground", "boolean", "none", "Lowest point must be at z = 0."),
        opt("min_thickness", "number", "none", "Thinnest allowed wall (checked by `check` and `review`, not after every step)."),
        opt("has_uvs", "boolean", "none", "Must be unwrapped."),
        opt("touching", "string[]", "none", "Objects whose bounding boxes this one must touch."),
        opt("matches_reference", "object", "none", "{\"image\": path, \"view\": \"front\", \"min\": 0.85}: the outline must match a reference image at least this well (checked by `check` and `review`)."),
        opt("clear", "boolean", "false", "Remove this object's spec."),
    ], r#"{"op":"spec","object":"mug","size":{"z":[0.09,0.11]},"watertight":true,"single_shell":true,"max_triangles":4000}"#),
    op!("check", "verify", h2::op_check, reads, "Evaluate every recorded spec in full and report pass or fail per check.", [
        opt("object", "string", "all with a spec", "Only this object."),
    ], r#"{"op":"check"}"#),
    op!("compare", "verify", h2::op_compare, reads, "Measure how far an object's surface is from another object's, or from its own earlier state at a checkpoint: deviation, volume, area and size change.", [
        OBJ,
        opt("to", "string", "none", "Object to compare against."),
        opt("checkpoint", "string", "none", "Compare against this object as it was at a checkpoint (or against `to` in that checkpoint)."),
        opt("samples", "integer", "6000", "Surface sample points per side."),
    ], r#"{"op":"compare","object":"rock","checkpoint":"before_decimate"}"#),
    op!("section", "verify", h2::op_section, reads, "Cut objects with a plane and measure the cross-section: area of solid material, perimeter, number of outlines, width and height. Also renders the cut.", [
        opt("object", "string", "all", "One object."),
        opt("objects", "string[]", "all", "Several objects."),
        opt("axis", "string", "none", "\"x\", \"y\" or \"z\": the plane is perpendicular to this axis."),
        opt("at", "number", "0", "Position of the plane on that axis."),
        opt("normal", "vec3", "none", "Plane normal, instead of axis."),
        opt("point", "vec3", "[0,0,0]", "A point on the plane, with normal."),
        opt("plane", "object", "none", "The same as one object: {\"axis\":\"z\",\"at\":0.5}."),
        opt("render", "boolean", "true", "Write a picture of the cut."),
        opt("size", "integer", "512", "Pixels per view."),
        opt("path", "string", "auto", "Output PNG path."),
    ], r#"{"op":"section","object":"mug","axis":"y","at":0}"#),
    op!("variants", "verify", h2::op_variants, reads, "Try several values of a parameter and see the results side by side in one picture, with statistics for each. Put a `reference` among the ops and each variant reports its `reference_match`: the way to pick a seed. `objects` takes names and NAME* patterns of objects the ops create. The scene is left unchanged unless `keep` names a variant.", [
        req("ops", "op[]", "Operations to run for each variant. Use \"$name\" where a varied value goes, \"=expr\" for arithmetic on it (e.g. \"=r*2\"), or \"${name}\" inside a longer string."),
        req("vary", "object", "Values to try: {\"r\": [0.2, 0.3, 0.4]}. Several lists of equal length vary together."),
        opt("combine", "boolean", "false", "With several lists, try every combination instead of pairing them up."),
        opt("object", "string", "last object touched", "Draw and report only this object."),
        opt("objects", "string[]", "all", "Draw only these objects."),
        opt("views", "view[]|string", "[\"iso\"]", "Views per variant (up to 4)."),
        opt("size", "integer", "320", "Pixels per view."),
        opt("keep", "integer", "none", "Apply this variant (numbered from 1) after comparing."),
        opt("path", "string", "auto", "Output PNG path."),
    ], r#"{"op":"variants","ops":[{"op":"cylinder","name":"leg","radius":"$r","height":1},{"op":"taper","object":"leg","factor":"$t"}],"vary":{"r":[0.1,0.15,0.2],"t":[0.5,0.6,0.7]}}"#),
    op!("uv_layout", "verify", h2::op_uv_layout, reads, "Draw an object's UV islands in texture space and report UV quality.", [
        OBJ,
        opt("size", "integer", "768", "Image size in pixels."),
        opt("path", "string", "auto", "Output PNG path."),
    ], r#"{"op":"uv_layout","object":"crate"}"#),
    op!("zoom", "verify", h3::op_zoom, reads, "Enlarge a reference picture, or one part of it, with a ruler grid in model units drawn over it, so positions and sizes can be read off instead of guessed: the corners of a rifle's stock, where a window sits, how wide a tier is. The first call shows the whole subject; later calls zoom in on one part with `box`. Look at the written picture.", [
        req("image", "string", "PNG or JPEG with the subject on a plain or transparent background."),
        opt("height", "number", "1", "Height of the whole subject in model units; the ruler is at this scale. For a long object seen from the side, give the height that makes its length what you want (the result reports the subject's x range)."),
        opt("box", "[x0,z0,x1,z1]", "the whole subject", "The part to enlarge, in model units: x is 0 at the middle of the subject, z is 0 at its lowest point."),
        opt("grid", "number", "auto", "Spacing of the ruler lines in model units; by default about ten lines across."),
        opt("size", "integer", "1100", "Longer side of the written picture in pixels."),
        opt("threshold", "number", "40", "Background separation, as in `trace`."),
        opt("path", "string", "auto", "Where to write the picture."),
    ], r#"{"op":"zoom","image":"refs/rifle.jpg","height":0.3,"box":[-0.1,0,0.15,0.2]}"#),
    op!("segment", "verify", h3::op_segment, reads, "Split a reference image into its areas of similar colour (hair, shirt, belt, wheels) and report each area's colour, position and size in model units, with a numbered map image. Tells you what parts the subject has and where, before modelling them.", [
        req("image", "string", "PNG or JPEG with the subject on a plain or transparent background."),
        opt("colors", "integer", "6", "How many distinct colours to look for (2 to 24). More splits finer."),
        opt("min_area", "number", "0.012", "Areas smaller than this fraction of the subject are folded into a neighbour."),
        opt("height", "number", "1", "Height of the whole subject in model units; positions are reported at this scale."),
        opt("threshold", "number", "40", "Background separation, as in `trace`."),
        opt("path", "string", "auto", "Where to write the numbered map image."),
    ], r#"{"op":"segment","image":"refs/character.jpg","height":1.7}"#),
    op!("reference_info", "verify", h2::op_reference_info, reads, "Measure a reference image: the subject's width-to-height ratio, its width and position at each height, symmetry, enclosed openings and main colours. Numbers to model from instead of estimating by eye.", [
        req("image", "string", "PNG or JPEG, subject on a plain or transparent background."),
        opt("bands", "integer", "10", "How many height bands to measure."),
        opt("threshold", "number", "40", "Background separation (0 to 441); ignored when the image has transparency."),
    ], r#"{"op":"reference_info","image":"vase.png"}"#),
    op!("reference", "verify", h2::op_reference, reads, "Compare the model's outline with a reference image from one view. Returns a match score, where the model is too wide, narrow or offset at each height, and an overlay picture.", [
        req("image", "string", "PNG or JPEG, subject on a plain or transparent background."),
        opt("object", "string", "all", "One object."),
        opt("objects", "string[]", "all", "Several objects, compared together."),
        opt("view", "string|object", "front", "Which side of the model the image shows: front, back, left, right, top, bottom, a camera angle {\"azimuth\": deg, \"elevation\": deg}, or \"auto\": try 96 camera angles and use the one whose outline is closest to the picture. Use \"auto\" for pictures drawn at a three-quarter angle; the result names the angle so `render` can use it."),
        opt("threshold", "number", "40", "Background separation (0 to 441); ignored when the image has transparency."),
        opt("path", "string", "auto", "Output PNG path for the overlay."),
    ], r#"{"op":"reference","image":"vase.png","object":"vase","view":"front"}"#),
    // ---- io
    op!("import", "io", op_import, mutates, "Load a mesh file as one or more objects. STL and glTF triangles are welded back into a connected mesh. GLB materials and textures are kept; vertex colours become a small texture, one block per triangle.", [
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
        opt("merge", "boolean", "false", "Combine objects that share the same colour, shading and material into one mesh in the file, so the file holds one mesh per colour, not one in all (fewer draw calls). The scene is not changed."),
        opt("engine", "boolean", "false", "GLB for the game engine: also writes PATH.gmeta, which draws every object that has a `shader` with that engine shader, and the shader's .material.ts (in the game project's assets/materials/kiln/, found by its project.gameengine.json, else in kiln_shaders/ beside the GLB)."),
    ], r#"{"op":"export","path":"game/assets/models/tree.glb","merge":true,"engine":true}"#),
    op!("shader", "material", crate::shaders::op_shader, mutates, "Engine shaders for a model: with no `name`, lists kiln's shader library; with `name` only, returns that shader's .material.ts source and parameters; with `objects`, puts the shader on them (`name`: \"none\" takes it off). `export` with \"engine\": true then writes the shader and the import settings that use it. `foliage` puts the foliage shader on its leaves by itself.", [
        opt("name", "string", "none", "Shader: foliage (cut-out leaves and leaf cards: crown-normal shading on both faces, light through leaves, wind sway and leaf flutter), or none."),
        opt("objects", "string|string[]", "none", "Objects to draw with it; names may end in *."),
        opt("params", "object", "shader defaults", "Parameter values, e.g. {\"windStrength\":0.1}."),
        opt("source", "boolean", "true", "With `name` only: include the .material.ts source."),
    ], r#"{"op":"shader","name":"foliage","objects":["bush_leaves*"],"params":{"windStrength":0.04}}"#),
    // ---- session
    op!("undo", "session", op_undo, reads, "Undo the most recent changes.", [opt("steps", "integer", "1", "How many operations to undo.")], r#"{"op":"undo"}"#),
    op!("reset", "session", op_reset, mutates, "Delete every object. Can be undone.", [], r#"{"op":"reset"}"#),
    op!("checkpoint", "session", h2::op_checkpoint, mutates, "Save the whole scene under a name. Cheap; take one before anything risky.", [req("name", "string", "Checkpoint name. Reusing a name replaces it.")], r#"{"op":"checkpoint","name":"before_bevel"}"#),
    op!("restore", "session", h2::op_restore, mutates, "Return the scene to a checkpoint. Can be undone.", [req("name", "string", "Checkpoint to return to.")], r#"{"op":"restore","name":"before_bevel"}"#),
    op!("recipe_save", "session", h2::op_recipe_save, reads, "Save a parametric sequence of operations as a reusable recipe file. It is tested with its default parameters first.", [
        req("name", "string", "Recipe name (letters, digits, _ and -)."),
        req("ops", "op[]", "Operations, with \"$param\" where a parameter goes, \"=expr\" for arithmetic (e.g. \"=width/2 - 0.1\"; functions min, max, sqrt, abs, floor, ceil, round, sin, cos, tan in degrees) and \"${param}\" inside longer strings such as object names."),
        opt("params", "object", "{}", "Parameter names and default values, e.g. {\"width\": 1.2, \"legs\": 4, \"name\": \"table\"}."),
        opt("description", "string", "", "What the recipe makes."),
    ], r#"{"op":"recipe_save","name":"post","params":{"name":"post","h":2,"r":0.1},"ops":[{"op":"cylinder","name":"$name","radius":"$r","height":"$h","anchor":"bottom"},{"op":"sphere","name":"${name}_cap","radius":"=r*1.5","at":[0,0,"$h"]},{"op":"boolean","object":"$name","tool":"${name}_cap","mode":"union"}]}"#),
    op!("recipe", "session", h2::op_recipe, reads, "Run a saved recipe with arguments. Its steps are recorded individually, and it either all applies or none of it does.", [
        req("name", "string", "Recipe name."),
        opt("args", "object", "defaults", "Parameter values that override the recipe's defaults."),
    ], r#"{"op":"recipe","name":"post","args":{"name":"gatepost","h":3}}"#),
    op!("recipes", "session", h2::op_recipes, reads, "List saved recipes with their parameters, or show one in full.", [opt("name", "string", "none", "Recipe to show.")], r#"{"op":"recipes"}"#),
    op!("draw_texture", "session", h3::op_draw_texture, reads, "Paint flat shapes into a PNG to use as a texture: a leaf with a transparent background, a decal, a sign, stripes. Coordinates run 0 to 1 with the origin at the bottom-left, matching UVs.", [
        req("path", "string", "PNG file to write."),
        req("shapes", "object[]", "Drawn in order. Each has \"color\", optional \"opacity\", and one of \"polygon\": [[x,y],...], \"circle\": [cx, cy, radius], \"rect\": [x0, y0, x1, y1]."),
        opt("size", "integer|[w,h]", "256", "Image size in pixels."),
        opt("background", "string|color", "transparent", "\"transparent\" or a colour."),
    ], r##"{"op":"draw_texture","path":"leaf.png","shapes":[{"polygon":[[0.5,0.02],[0.9,0.45],[0.5,0.98],[0.1,0.45]],"color":"#4f8a2b"},{"rect":[0.48,0.02,0.52,0.9],"color":"#3a6a1e"}]}"##),
    op!("repeat", "session", h3::op_repeat, reads, "Run a list of operations several times with a counter, for rows, rings and stacks of parts. Inside the operations \"$i\" is the pass number from 0, \"$t\" runs from 0 to 1, \"=expr\" does arithmetic (sin and cos in degrees) and \"${i}\" inserts into names.", [
        req("count", "integer", "Number of passes."),
        req("ops", "object[]", "Operations to run on each pass."),
        opt("var", "string", "i", "Name of the counter."),
        opt("vars", "object", "none", "Extra named values usable as \"$name\" and inside expressions."),
    ], r#"{"op":"repeat","count":6,"ops":[{"op":"box","name":"step_${i}","size":[1,0.3,0.1],"at":[0,"=i*0.3","=i*0.1"]}]}"#),
    op!("guide", "session", h2::op_guide, reads, "Recipes by subject (humanoid, creature, plant, building, nature, vehicle, environment, prop), which tool to use when (tools), what to do when primitives are not enough (organic), and playbooks by technique: which tools and methods fit, step by step with example operations. Read the recipe for your subject before starting.", [
        opt("topic", "string|string[]", "list topics", "A list reads several in one call, e.g. [\"vehicle\",\"game_asset\"]. A subject recipe: humanoid, creature, plant, building, nature, vehicle, environment or prop. Or tools, organic. Or a technique: start, detail, hard_surface, organic, from_reference, printable, game_asset, repair, uv, optimize, verify."),
    ], r#"{"op":"guide","topic":"humanoid"}"#),
    op!("ops", "session", op_ops, reads, "List operations, or describe some.", [opt("name", "string|string[]", "none", "Operation name, or \"selection\" for the face selection syntax. A list describes several in one call."), opt("full", "boolean", "false", "Add each tool's detailed advice.")], r#"{"op":"ops","name":"extrude"}"#),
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
  "top"  or  {"tag": "top"}              faces carrying a name. Boxes name their faces top, bottom, left, right, front, back;
                                         cylinders, cones and prisms name top, bottom, side. Names survive later edits.
                                         After a boolean, the faces the tool made carry the tool OBJECT's name: a tool
                                         object called "hole" leaves faces named "hole" (or "hole.side" and so on when
                                         the tool had named faces); a tool called "cutter" leaves "cutter". A trailing
                                         * matches a prefix ("hole.*"); a name no face has is an error that lists the
                                         names that exist. Add your own with `name_faces`.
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

/// The first `n` sentences of a description: the short form `kiln ops NAME` prints unless asked for --full.
/// One short index line from a summary: its first sentence, cut at the first ": " or " (" when long.
pub fn index_line(summary: &str) -> String {
    let first = summary.split(". ").next().unwrap_or(summary).trim_end_matches('.');
    if first.len() <= 90 {
        return first.to_string();
    }
    let cut = [": ", " ("].iter().filter_map(|m| first[15..].find(m).map(|i| i + 15)).min();
    match cut {
        Some(i) => first[..i].to_string(),
        None => first.to_string(),
    }
}

pub fn sentences(t: &str, n: usize) -> String {
    let b = t.as_bytes();
    let mut count = 0;
    let mut i = 0;
    while i + 2 < b.len() {
        if b[i] == b'.' && b[i + 1] == b' ' && (b[i + 2].is_ascii_uppercase() || b[i + 2] == b'`' || b[i + 2] == b'"' || b[i + 2] == b'{') {
            // Not an abbreviation such as "e.g." or a decimal.
            let prev = if i > 0 { b[i - 1] } else { b' ' };
            if prev.is_ascii_alphanumeric() || prev == b')' || prev == b'"' || prev == b'`' {
                count += 1;
                if count == n {
                    return t[..=i].to_string();
                }
            }
        }
        i += 1;
    }
    t.to_string()
}

/// Plain-text documentation, far shorter than the JSON: the catalogue as one line per
/// operation, or full parameter lists for the named operations.
pub fn describe_text(names: &[String], full: bool) -> Result<String, String> {
    use std::fmt::Write;
    let mut out = String::new();
    if names.is_empty() {
        let _ = writeln!(out, "{CONVENTIONS}\n");
        let mut group = "";
        for d in OPS {
            if d.group != group {
                group = d.group;
                let _ = writeln!(out, "{}:", group.to_uppercase());
            }
            // Required parameters only; `kiln ops NAME` gives the rest, so the index stays short to read.
            let mut sig: Vec<String> = d.params.iter().filter(|p| p.req).map(|p| p.name.to_string()).collect();
            if d.params.iter().any(|p| !p.req) {
                sig.push("...".into());
            }
            let _ = writeln!(out, "  {}({}) - {}", d.name, sig.join(", "), index_line(d.summary));
        }
        let create: Vec<String> = CREATE_PARAMS.iter().map(|p| format!("{}?", p.name)).collect();
        let _ = writeln!(out, "\nEvery CREATE operation also takes: {}", create.join(", "));
        let _ = writeln!(out, "Parameters and an example: kiln ops NAME [NAME...]   Face selections: kiln ops selection   Recipes: kiln guide TOPIC");
        return Ok(out);
    }
    for n in names {
        if n == "selection" {
            let _ = writeln!(out, "selection:\n{SELECTION_DOC}\n");
            continue;
        }
        let d = OPS.iter().find(|d| d.name == n).ok_or_else(|| format!("unknown operation '{n}'{}", crate::session::closest(n, OPS.iter().map(|d| d.name)).map(|c| format!(". Did you mean '{c}'?")).unwrap_or_default()))?;
        // Short by default: what the tool is, and one line per parameter. --full adds the advice.
        let doc = |t: &str, n: usize| if full { t.to_string() } else { sentences(t, n) };
        let _ = writeln!(out, "{} ({}): {}", d.name, d.group, doc(d.summary, 3));
        for p in d.params.iter() {
            if p.req {
                let _ = writeln!(out, "  {} ({}, required): {}", p.name, p.ty, doc(p.doc, 1));
            } else {
                let _ = writeln!(out, "  {} ({}, default {}): {}", p.name, p.ty, p.default, doc(p.doc, 1));
            }
        }
        if d.creates && !full {
            let _ = writeln!(out, "  plus name, color, replace, rotate [x,y,z] degrees, at, anchor (origin, center, bottom, top, left, right, front, back).");
        } else if d.creates {
            let _ = writeln!(out, "  plus the shared create parameters: name, color, replace (overwrite a same-named object), rotate (degrees about X, then Y, then Z, applied first; right-handed, so [0,0,90] turns +X to +Y, [90,0,0] tips +Y up to +Z and [0,90,0] lays +Z over to +X), at (where the shape's own origin goes) and anchor, which says what `at` refers to: \"origin\" (default) keeps the shape's native origin, so box, sphere and cylinder are centred on `at` but a lathe keeps its profile's z values, a torus its ring centre, and a prism stands from 0 to `height` along z, or is centred on its plane along x or y; \"center\" puts the bounding-box centre on `at`; \"bottom\" rests the lowest point on `at`, centred in X and Y; \"top\", \"left\" (-X), \"right\" (+X), \"front\" (-Y) and \"back\" (+Y) put the middle of that side on `at`");
        }
        let _ = writeln!(out, "  example: {}\n", d.example);
    }
    if !full {
        let _ = writeln!(out, "(Short form. `kiln ops NAME --full` adds each tool's detailed advice.)");
    }
    Ok(out)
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

pub const START: &str = "HOW TO START\n  Read the proportions off the picture, then pick tools: {\"op\":\"guide\",\"topic\":\"tools\"} and the short recipe for your subject (plant, humanoid, creature, building, nature, vehicle, prop). Each tool explains itself in `kiln ops NAME`. Write the whole model as one batch (reset ... render), look, edit, run again. Triangles are a cost and there is no budget: you judge from the render.";
pub const CONVENTIONS: &str = "Z is up, right-handed. The front of a model faces -Y: the front view has the camera at -Y looking toward +Y, with +X on the right of the picture. Camera angles: azimuth 0 is that front view, and a positive azimuth moves the camera toward +X (azimuth 90 looks at the right side from +X, 180 is the back, -90 the left side); elevation raises the camera. Rotations are degrees about X, then Y, then Z; [0,0,90] takes +X to +Y (a quarter turn counter-clockwise seen from above); [90,0,0] takes +Y to +Z (the back edge lifts, the top tips toward the front); [0,90,0] takes +Z to +X (the top tips toward the right). Units are unitless (treat as metres). Angles are degrees. `export` writes GLB Y-up, as that format requires, with no action needed: keep modelling Z-up. Wherever an operation takes `objects`, a name ending in * matches every object starting that way and [\"*\"] is all objects. Every operation is a JSON object {\"op\": name, ...params}. Objects are addressed by unique name. There is no selection, mode or active object: each operation names its target and its faces. Every change returns a health summary (size, watertight, issues), and unknown or misspelt parameters are errors.";
