//! Spline modelling and voxel-first rebuilding.
//!
//! - `sweep`: a 2D profile (preset or spline outline) carried along a 3D spline path,
//!   with scale, twist and profile morphing along the way (generalised loft).
//! - `patch`: a smooth sheet through a grid of control points (Catmull-Rom surface),
//!   optionally thickened: leaves, wings, capes, fins, car panels.
//! - `profile_loft`: one closed body from a side outline and a top outline (two views),
//!   with rounded-to-boxy cross-sections inscribed in both: car bodies, hulls, fish,
//!   shoes, bread, fuselages.
//! - `rebuild`: voxel-first workflow. Any closed blockout (voxel blocks, a pile of
//!   primitives, a carved visual hull) is sampled on a grid, cut into cross-section
//!   contours (the shape's "lines"), and rebuilt as clean ring topology through those
//!   contours, or as a faceted low-poly shell. Contour stitching from slices follows the
//!   classic reconstruction-from-cross-sections approach (Bajaj, Coyle and Lin 1996),
//!   with branch tracking by overlap between neighbouring slices.

use crate::handlers::{create, err};
use crate::mesh::{Mesh, V3};
use crate::remesh::Grid;
use crate::session::{Args, KilnError, Session, R};
use crate::spline::{self, Dense};
use serde_json::{json, Value};

fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

fn bad(op: &str, msg: impl Into<String>) -> KilnError {
    err("E_PARAM", format!("{op}: {}", msg.into()))
}

fn pts2(v: &Value, op: &str, what: &str) -> Result<Vec<V3>, KilnError> {
    let l = v.as_array().ok_or_else(|| bad(op, format!("'{what}' must be a list of [a, b] points")))?;
    l.iter()
        .map(|p| p.as_array().filter(|x| x.len() == 2).and_then(|x| Some(V3::new(x[0].as_f64()?, x[1].as_f64()?, 0.0))).ok_or_else(|| bad(op, format!("'{what}' must be a list of [a, b] points"))))
        .collect()
}

fn pts3(v: &Value, op: &str, what: &str) -> Result<Vec<V3>, KilnError> {
    let l = v.as_array().ok_or_else(|| bad(op, format!("'{what}' must be a list of [x, y, z] points")))?;
    l.iter().map(|p| crate::session::parse_vec3(p).ok_or_else(|| bad(op, format!("'{what}' must be a list of [x, y, z] points")))).collect()
}

// ---------------------------------------------------------------- profiles

const PRESETS: &[&str] = &["circle", "rounded", "square", "half", "lens", "triangle", "diamond", "star"];

/// A unit profile (about -1..1) as control points plus sharp flags, starting at the top
/// (0, 1) and running toward +u, and its default point count.
fn preset(name: &str) -> Option<(Vec<V3>, Vec<bool>, usize)> {
    use std::f64::consts::TAU;
    let ring = |n: usize, f: &dyn Fn(f64) -> (f64, f64)| -> Vec<V3> {
        (0..n).map(|i| {
            let t = TAU * i as f64 / n as f64;
            let (u, v) = f(t);
            V3::new(u, v, 0.0)
        }).collect()
    };
    Some(match name {
        "circle" => (ring(16, &|t| (t.sin(), t.cos())), vec![false; 16], 12),
        "rounded" => {
            let e = 0.5;
            let p = ring(24, &|t| (t.sin().signum() * t.sin().abs().powf(e), t.cos().signum() * t.cos().abs().powf(e)));
            (p, vec![false; 24], 16)
        }
        "square" => (vec![V3::new(0.0, 1.0, 0.0), V3::new(1.0, 1.0, 0.0), V3::new(1.0, -1.0, 0.0), V3::new(-1.0, -1.0, 0.0), V3::new(-1.0, 1.0, 0.0)], vec![false, true, true, true, true], 8),
        "half" => {
            // Round top, flat bottom: a D lying on its back. Rails, mouldings, fenders, keels upside down.
            let mut p = vec![];
            for i in 0..=8 {
                let t = std::f64::consts::PI * (i as f64 / 8.0 - 0.5);
                p.push(V3::new(t.sin(), -1.0 + 2.0 * t.cos(), 0.0));
            }
            // Rotate so it starts at the top.
            let top = 4;
            let p: Vec<V3> = (0..p.len()).map(|i| p[(top + i) % p.len()]).collect();
            let mut sharp = vec![false; p.len()];
            // The two bottom corners (originally index 0 and 8).
            sharp[(0 + p.len() - top) % p.len()] = true;
            sharp[(8 + p.len() - top) % p.len()] = true;
            (p, sharp, 12)
        }
        "lens" => (vec![V3::new(0.0, 1.0, 0.0), V3::new(1.0, 0.0, 0.0), V3::new(0.0, -1.0, 0.0), V3::new(-1.0, 0.0, 0.0)], vec![false, true, false, true], 8),
        "triangle" => (vec![V3::new(0.0, 1.0, 0.0), V3::new(0.866, -0.5, 0.0), V3::new(-0.866, -0.5, 0.0)], vec![true; 3], 3),
        "diamond" => (vec![V3::new(0.0, 1.0, 0.0), V3::new(1.0, 0.0, 0.0), V3::new(0.0, -1.0, 0.0), V3::new(-1.0, 0.0, 0.0)], vec![true; 4], 4),
        "star" => {
            let p = ring(10, &|t| {
                let r = if ((t / TAU * 10.0).round() as i64) % 2 == 0 { 1.0 } else { 0.45 };
                (t.sin() * r, t.cos() * r)
            });
            (p, vec![true; 10], 10)
        }
        _ => return None,
    })
}

/// A profile ready to sample: dense curve, default count, whether every point is a corner.
struct Profile {
    dense: Dense,
    default_n: usize,
    all_corners: bool,
    n_ctl: usize,
}

fn parse_profile(op: &str, shape: &Value, corners: Option<&Value>) -> Result<Profile, KilnError> {
    let (ctl, sharp, def) = if let Some(name) = shape.as_str() {
        preset(name).ok_or_else(|| bad(op, format!("unknown profile \"{name}\"; presets are {}, or give your own [[u, v], ...] outline", PRESETS.join(", "))))?
    } else {
        let p = pts2(shape, op, "profile")?;
        if p.len() < 3 {
            return Err(bad(op, "a profile outline needs at least 3 points"));
        }
        let sharp = spline::sharp_from(corners, p.len()).map_err(|e| bad(op, e))?;
        let all = sharp.iter().all(|s| *s);
        let n = if all { p.len() } else { (p.len() * 2).max(8) };
        (p, sharp, n)
    };
    let all_corners = sharp.iter().all(|s| *s);
    let dense = spline::dense(&ctl, true, &sharp, if all_corners { 1 } else { 10 });
    if spline::self_crossing(&dense.pts) {
        return Err(bad(op, "the profile outline crosses itself; list its points in order around the shape"));
    }
    Ok(Profile { n_ctl: ctl.len(), dense, default_n: def, all_corners })
}

fn sample_profile(p: &Profile, n: usize) -> Vec<V3> {
    if p.all_corners && n == p.n_ctl {
        return p.dense.pts.clone();
    }
    spline::resample(&p.dense, n)
}

fn pair_or_num(v: &Value) -> Option<(f64, f64)> {
    if let Some(n) = v.as_f64() {
        return Some((n, n));
    }
    let l = v.as_array()?;
    Some((l.first()?.as_f64()?, l.get(1)?.as_f64()?))
}

// ---------------------------------------------------------------- sweep

pub fn op_sweep(s: &mut Session, a: &Args) -> R {
    let op = "sweep";
    let ctl = pts3(a.get("path").ok_or_else(|| bad(op, "needs 'path': [[x,y,z], ...], the centre line the profile follows (2 or more points)"))?, op, "path")?;
    let mut ctl2: Vec<V3> = vec![];
    for p in ctl {
        if ctl2.last().map_or(true, |q: &V3| (*q - p).length() > 1e-9) {
            ctl2.push(p);
        }
    }
    let ctl = ctl2;
    if ctl.len() < 2 {
        return Err(bad(op, "'path' needs at least 2 distinct points"));
    }
    let closed = a.bool_or("closed", false)?;
    let path_sharp = spline::sharp_from(a.get("path_corners"), ctl.len()).map_err(|e| bad(op, e))?;
    let size = match a.get("size") {
        None => (0.1, 0.1),
        Some(v) => pair_or_num(v).filter(|p| p.0 > 0.0 && p.1 > 0.0).ok_or_else(|| bad(op, "'size' is a half width, or [half width, half height], above 0"))?,
    };
    // Profiles: one, or several at fractions along the path.
    struct At {
        at: f64,
        prof: Profile,
        size: (f64, f64),
    }
    let mut profs: Vec<At> = vec![];
    if let Some(list) = a.get("profiles") {
        let l = list.as_array().ok_or_else(|| bad(op, "'profiles' is a list of {\"at\": 0 to 1 along the path, \"profile\": preset or [[u,v],...], \"size\": ...}"))?;
        for e in l {
            let o = e.as_object().ok_or_else(|| bad(op, "every entry of 'profiles' is an object"))?;
            for k in o.keys() {
                if !["at", "profile", "size", "corners"].contains(&k.as_str()) {
                    return Err(bad(op, format!("unknown field '{k}' in profiles (use at, profile, size, corners)")));
                }
            }
            let at = o.get("at").and_then(|v| v.as_f64()).ok_or_else(|| bad(op, "every profile needs 'at' from 0 (path start) to 1 (path end)"))?;
            let prof = parse_profile(op, o.get("profile").unwrap_or(&json!("circle")), o.get("corners"))?;
            let sz = match o.get("size") {
                None => size,
                Some(v) => pair_or_num(v).filter(|p| p.0 > 0.0 && p.1 > 0.0).ok_or_else(|| bad(op, "profile 'size' is a number or [half width, half height] above 0"))?,
            };
            profs.push(At { at: at.clamp(0.0, 1.0), prof, size: sz });
        }
        if profs.is_empty() {
            return Err(bad(op, "'profiles' is empty"));
        }
        profs.sort_by(|x, y| x.at.partial_cmp(&y.at).unwrap());
    } else {
        let shape = a.get("profile").cloned().unwrap_or(json!("circle"));
        profs.push(At { at: 0.0, prof: parse_profile(op, &shape, a.get("corners"))?, size });
    }
    let seg = match a.get("segments") {
        Some(_) => a.int_or("segments", 12)?.clamp(3, 256) as usize,
        None => profs.iter().map(|p| p.prof.default_n).max().unwrap_or(12),
    };
    // Dense path, then rings along it.
    let dense = spline::dense(&ctl, closed, &path_sharp, 16);
    let lens: Vec<f64> = {
        let n = dense.pts.len();
        let m = if closed { n } else { n - 1 };
        (0..m).map(|i| (dense.pts[(i + 1) % n] - dense.pts[i]).length()).collect()
    };
    let total: f64 = lens.iter().sum::<f64>().max(1e-12);
    let turning: f64 = {
        let n = dense.pts.len();
        let mut t = 0.0;
        for i in 1..n.saturating_sub(1) {
            t += (dense.pts[i] - dense.pts[i - 1]).angle_between(dense.pts[i + 1] - dense.pts[i]).to_degrees();
        }
        t
    };
    let spans = if closed { ctl.len() } else { ctl.len() - 1 };
    let changes = profs.len() > 1 || a.has("scale") || a.has("twist");
    let auto_rings = (spans as f64 + turning / 20.0 + if changes { spans as f64 } else { 0.0 }).round() as usize + 1;
    let rings = a.int_or("samples", auto_rings.clamp(2, 200) as u32)?.clamp(2, 1000) as usize;
    let path = spline::resample(&dense, if closed { rings.max(3) } else { rings });
    // Arc fraction of each ring.
    let mut fr = vec![0.0];
    for w in path.windows(2) {
        fr.push(fr.last().unwrap() + (w[1] - w[0]).length());
    }
    let plen = if closed { fr.last().unwrap() + (path[0] - *path.last().unwrap()).length() } else { *fr.last().unwrap() };
    let fr: Vec<f64> = fr.iter().map(|x| x / plen.max(1e-12)).collect();
    // Arc fractions of the control points, for values given one per control point.
    let ctl_frac: Vec<f64> = {
        let mut acc = 0.0;
        let mut out = vec![];
        for (i, l) in lens.iter().enumerate() {
            if i % 16 == 0 {
                out.push(acc / total);
            }
            acc += l;
        }
        if !closed {
            out.push(1.0);
        }
        out
    };
    let spread = |vals: &[f64]| -> (Vec<f64>, Vec<f64>) {
        if vals.len() == ctl.len() && !closed {
            (ctl_frac.clone(), vals.to_vec())
        } else {
            ((0..vals.len()).map(|i| i as f64 / (vals.len().max(2) - 1) as f64).collect(), vals.to_vec())
        }
    };
    // Scale along the path: numbers or [u, v] pairs.
    let (sc_at, sc_u, sc_v) = match a.get("scale") {
        None => (vec![0.0], vec![1.0], vec![1.0]),
        Some(v) => {
            let l = v.as_array().ok_or_else(|| bad(op, "'scale' is a list of numbers (or [width, height] pairs) along the path"))?;
            let pairs: Vec<(f64, f64)> = l.iter().map(|x| pair_or_num(x).filter(|p| p.0 >= 0.0 && p.1 >= 0.0)).collect::<Option<_>>().ok_or_else(|| bad(op, "'scale' entries are numbers or [width, height] pairs, 0 or more"))?;
            if pairs.is_empty() {
                return Err(bad(op, "'scale' is empty"));
            }
            let (at, u) = spread(&pairs.iter().map(|p| p.0).collect::<Vec<_>>());
            let (_, v) = spread(&pairs.iter().map(|p| p.1).collect::<Vec<_>>());
            (at, u, v)
        }
    };
    let (tw_at, tw) = match a.get("twist") {
        None => (vec![0.0], vec![0.0]),
        Some(v) if v.is_number() => (vec![0.0, 1.0], vec![0.0, v.as_f64().unwrap()]),
        Some(v) => {
            let l: Vec<f64> = v.as_array().and_then(|l| l.iter().map(|x| x.as_f64()).collect()).ok_or_else(|| bad(op, "'twist' is degrees over the whole path, or a list of angles along it"))?;
            spread(&l)
        }
    };
    let up = a.vec3("up")?.unwrap_or(V3::Z);
    let mut fr_list = spline::frames(&path, closed, up);
    // A closed path must meet itself without a twist seam: spread the leftover roll.
    let mut roll_fix = 0.0;
    if closed && path.len() > 2 {
        let (t0, r0) = fr_list[0];
        let (_, rl) = *fr_list.last().unwrap();
        let rl = (rl - t0 * rl.dot(t0)).normalize_or_zero();
        roll_fix = rl.cross(r0).dot(t0).atan2(rl.dot(r0));
    }
    let samples: Vec<Vec<V3>> = profs.iter().map(|p| sample_profile(&p.prof, seg)).collect();
    let mut m = Mesh::new();
    let n = path.len();
    for i in 0..n {
        let f = fr[i];
        // Profile at f: blend between the two neighbouring profiles (smoothstep).
        let (ring2d, sz) = if profs.len() == 1 {
            (samples[0].clone(), profs[0].size)
        } else {
            let k = profs.iter().rposition(|p| p.at <= f).unwrap_or(0).min(profs.len() - 2);
            let (p0, p1) = (&profs[k], &profs[k + 1]);
            let t = if f <= p0.at { 0.0 } else if f >= p1.at { 1.0 } else { (f - p0.at) / (p1.at - p0.at).max(1e-9) };
            let t = t * t * (3.0 - 2.0 * t);
            let r: Vec<V3> = samples[k].iter().zip(&samples[k + 1]).map(|(x, y)| x.lerp(*y, t)).collect();
            (r, (p0.size.0 + (p1.size.0 - p0.size.0) * t, p0.size.1 + (p1.size.1 - p0.size.1) * t))
        };
        let su = spline::interp(&sc_at, &sc_u, f).max(0.0) * sz.0;
        let sv = spline::interp(&sc_at, &sc_v, f).max(0.0) * sz.1;
        let ang = spline::interp(&tw_at, &tw, f).to_radians() + roll_fix * f;
        let (t, r) = fr_list[i];
        let side = t.cross(r);
        let (ca, sa) = (ang.cos(), ang.sin());
        let (side, upv) = (side * ca + r * sa, r * ca - side * sa);
        for q in &ring2d {
            let u = q.x * su.max(1e-6);
            let v = q.y * sv.max(1e-6);
            m.add_vert(path[i] + side * u + upv * v);
        }
    }
    fr_list.clear();
    let segu = seg as u32;
    let rings_n = if closed { n } else { n - 1 };
    for i in 0..rings_n as u32 {
        let i1 = (i + 1) % n as u32;
        for j in 0..segu {
            let j1 = (j + 1) % segu;
            m.push_face(&[i * segu + j, i * segu + j1, i1 * segu + j1, i1 * segu + j]);
        }
    }
    let caps = a.bool_or("caps", true)? && !closed;
    if caps {
        m.push_face(&(0..segu).rev().collect::<Vec<_>>());
        m.push_face(&(0..segu).map(|j| (n as u32 - 1) * segu + j).collect::<Vec<_>>());
    }
    crate::ops::weld(&mut m, total * 1e-7);
    crate::ops::cleanup(&mut m, 1e-16);
    if m.signed_volume() < 0.0 {
        m.flip();
    }
    let smooth_shade = !profs.iter().all(|p| p.prof.all_corners);
    let mut v = create(s, a, op, m)?;
    if let Some(ix) = v["object"].as_str().and_then(|n| s.scene.index(n)) {
        if smooth_shade {
            s.scene.objects[ix].1.shade = Some(40.0);
        }
    }
    v["rings"] = json!(n);
    v["points_per_ring"] = json!(seg);
    v["path_length"] = json!(r3(plen));
    Ok(v)
}

// ---------------------------------------------------------------- patch

pub fn op_patch(s: &mut Session, a: &Args) -> R {
    let op = "patch";
    let rows_v = a.get("grid").and_then(|v| v.as_array()).ok_or_else(|| bad(op, "needs 'grid': rows of [x,y,z] control points, every row the same length (at least 2 rows of 2)"))?;
    let mut rows: Vec<Vec<V3>> = vec![];
    for r in rows_v {
        rows.push(pts3(r, op, "grid")?);
    }
    if rows.len() < 2 || rows[0].len() < 2 || rows.iter().any(|r| r.len() != rows[0].len()) {
        return Err(bad(op, "'grid' needs 2 or more rows, each with the same number (2 or more) of [x,y,z] points"));
    }
    let wrap = a.bool_or("closed", false)?;
    let per = a.int_or("samples", 3)?.clamp(1, 16) as usize;
    // Along each row (u), then across the rows (v).
    let u_dense: Vec<Vec<V3>> = rows.iter().map(|r| spline::dense(r, wrap, &[], per).pts).collect();
    let nu = u_dense[0].len();
    let mut grid: Vec<Vec<V3>> = vec![vec![]; nu];
    for (j, col) in grid.iter_mut().enumerate() {
        let c: Vec<V3> = u_dense.iter().map(|r| r[j]).collect();
        *col = spline::dense(&c, false, &[], per).pts;
    }
    let nv = grid[0].len();
    crate::handlers::guard(op, nu * nv)?;
    let mut m = Mesh::new();
    for vi in 0..nv {
        for ui in 0..nu {
            m.add_vert(grid[ui][vi]);
        }
    }
    let ucells = if wrap { nu } else { nu - 1 };
    for vi in 0..nv as u32 - 1 {
        for ui in 0..ucells as u32 {
            let u1 = (ui + 1) % nu as u32;
            m.push_face(&[vi * nu as u32 + ui, vi * nu as u32 + u1, (vi + 1) * nu as u32 + u1, (vi + 1) * nu as u32 + ui]);
        }
    }
    // Rows or columns drawn to a single point (a leaf tip) collapse to one vertex.
    let wd = m.diag() * 1e-6;
    crate::ops::weld(&mut m, wd);
    crate::ops::cleanup(&mut m, 1e-16);
    let thick = a.num_or("thickness", 0.0)?;
    if thick < 0.0 {
        return Err(bad(op, "'thickness' is 0 (a thin sheet) or more"));
    }
    if thick > 0.0 {
        crate::ops::solidify(&mut m, thick, 0.0);
    }
    let mut v = create(s, a, op, m)?;
    if let Some(ix) = v["object"].as_str().and_then(|n| s.scene.index(n)) {
        s.scene.objects[ix].1.shade = Some(50.0);
        if thick == 0.0 {
            s.scene.objects[ix].1.mat.double_sided = true;
        }
    }
    v["grid_points"] = json!([nu, nv]);
    if thick == 0.0 {
        v["note"] = json!("an open sheet shown from both sides; give \"thickness\" for a closed solid (a leaf 0.005 to 0.02, a car panel 0.02)");
    }
    Ok(v)
}

// ---------------------------------------------------------------- profile_loft

/// Lowest and highest crossing of a closed 2D outline with the line a = x.
fn span_at(poly: &[V3], x: f64) -> Option<(f64, f64)> {
    let n = poly.len();
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for i in 0..n {
        let (p, q) = (poly[i], poly[(i + 1) % n]);
        if (p.x <= x && q.x > x) || (q.x <= x && p.x > x) {
            let t = (x - p.x) / (q.x - p.x);
            let y = p.y + (q.y - p.y) * t;
            lo = lo.min(y);
            hi = hi.max(y);
        }
    }
    (lo <= hi).then_some((lo, hi))
}

/// Pick `count` stations from many candidate positions so that they crowd where the
/// signature (any list of numbers per position) changes fastest, always keeping the
/// first and last and any position flagged as a must.
fn adaptive(sig: &[Vec<f64>], scale: f64, count: usize, must: &[bool]) -> Vec<usize> {
    let n = sig.len();
    if n <= count || n < 3 {
        return (0..n).collect();
    }
    let mut w = vec![0.0; n];
    for i in 1..n {
        let d: f64 = sig[i].iter().zip(&sig[i - 1]).map(|(a, b)| (a - b).abs()).sum::<f64>() / scale.max(1e-12);
        w[i] = d + 1.0 / n as f64 * 1.2;
    }
    // Curvature too: change of change.
    for i in 1..n - 1 {
        let dd: f64 = (0..sig[i].len()).map(|k| (sig[i + 1][k] - 2.0 * sig[i][k] + sig[i - 1][k]).abs()).sum::<f64>() / scale.max(1e-12);
        w[i] += dd * 2.0;
    }
    let mut cum = vec![0.0; n];
    for i in 1..n {
        cum[i] = cum[i - 1] + w[i];
    }
    let tot = cum[n - 1].max(1e-12);
    let mut out: Vec<usize> = vec![0];
    for k in 1..count - 1 {
        let target = tot * k as f64 / (count - 1) as f64;
        let i = cum.iter().position(|c| *c >= target).unwrap_or(n - 1);
        out.push(i);
    }
    out.push(n - 1);
    for (i, m) in must.iter().enumerate() {
        if *m {
            out.push(i);
        }
    }
    out.sort();
    out.dedup();
    // Not closer together than a third of an even spacing, unless a station must stay.
    let gap = (n / (count * 3)).max(1);
    let mut kept: Vec<usize> = vec![];
    for (k, &i) in out.iter().enumerate() {
        let last = k == out.len() - 1;
        match kept.last() {
            Some(&p) if i - p < gap && !must[i] && !last => continue,
            Some(&p) if i - p < gap && last && kept.len() > 1 && !must[p] => {
                kept.pop();
            }
            _ => {}
        }
        kept.push(i);
    }
    kept
}

/// Drop interior rings that sit within `tol` of the straight blend of their neighbours:
/// flat stretches need no rings, so triangles go where the shape bends.
fn prune_rings(rs: &mut Vec<(f64, Vec<V3>)>, tol: f64) {
    loop {
        let mut best: Option<(usize, f64)> = None;
        for i in 1..rs.len().saturating_sub(1) {
            let (p0, r0) = &rs[i - 1];
            let (p1, r1) = &rs[i];
            let (p2, r2) = &rs[i + 1];
            let t = ((p1 - p0) / (p2 - p0)).clamp(0.0, 1.0);
            let dev = r1.iter().zip(r0.iter().zip(r2)).map(|(q, (a, b))| (a.lerp(*b, t) - *q).length()).fold(0.0, f64::max);
            if dev < tol && best.map_or(true, |b| dev < b.1) {
                best = Some((i, dev));
            }
        }
        match best {
            Some((i, _)) => {
                rs.remove(i);
            }
            None => break,
        }
    }
}

pub fn op_profile_loft(s: &mut Session, a: &Args) -> R {
    let op = "profile_loft";
    let axis = a.str("axis")?.unwrap_or("x");
    if !["x", "y", "z"].contains(&axis) {
        return Err(bad(op, "axis is \"x\" (length along x, the default), \"y\" or \"z\" (standing up)"));
    }
    // Standing up (axis z): `side` is the FRONT view as [x, z] and `top` the SIDE view as [y, z];
    // both are turned to (along = z, value) here.
    let upright = axis == "z";
    let swap = |p: Vec<V3>| -> Vec<V3> { if upright { p.into_iter().map(|q| V3::new(q.y, q.x, 0.0)).collect() } else { p } };
    let side_v = a.get("side").ok_or_else(|| bad(op, "needs 'side': the outline seen from the side as [[along, z], ...] going round the shape"))?;
    let side_c = swap(pts2(side_v, op, "side")?);
    if side_c.len() < 3 {
        return Err(bad(op, "'side' needs at least 3 points"));
    }
    let side_sharp = spline::sharp_from(a.get("side_corners"), side_c.len()).map_err(|e| bad(op, e))?;
    let side = spline::dense(&side_c, true, &side_sharp, 12).pts;
    if spline::self_crossing(&side) {
        return Err(bad(op, "the side outline crosses itself (its curve can bulge past a neighbour when points are close and the turn is sharp: add the corner to 'side_corners' or move points)"));
    }
    let top = match a.get("top") {
        Some(v) => {
            let c = swap(pts2(v, op, "top")?);
            if c.len() < 3 {
                return Err(bad(op, "'top' needs at least 3 points"));
            }
            let sh = spline::sharp_from(a.get("top_corners"), c.len()).map_err(|e| bad(op, e))?;
            Some(spline::dense(&c, true, &sh, 12).pts)
        }
        None => None,
    };
    let half_w = a.num("width")?.map(|w| w * 0.5);
    if top.is_none() && half_w.is_none() {
        return Err(bad(op, "give 'top' (the outline seen from above, [[along, across], ...]) or a constant 'width'"));
    }
    let (sq_top, sq_bot) = match a.get("square") {
        None => (0.3, 0.6),
        Some(v) => pair_or_num(v).ok_or_else(|| bad(op, "'square' is 0 (round) to 1 (boxy), or [top, bottom]"))?,
    };
    let (sq_top, sq_bot) = (sq_top.clamp(0.0, 1.0), sq_bot.clamp(0.0, 1.0));
    let seg = a.int_or("segments", 16)?.clamp(4, 128) as usize;
    let seg = seg + seg % 2;
    let rings = a.int_or("rings", 18)?.clamp(3, 200) as usize;
    let lo_x = side.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
    let hi_x = side.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
    let (lo_x, hi_x) = match &top {
        Some(t) => (lo_x.max(t.iter().map(|p| p.x).fold(f64::INFINITY, f64::min)), hi_x.min(t.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max))),
        None => (lo_x, hi_x),
    };
    if hi_x - lo_x < 1e-6 {
        return Err(bad(op, "the side and top outlines do not overlap along the length"));
    }
    // Candidate stations: many, then the adaptive pick.
    let cand = 240;
    let eps = (hi_x - lo_x) * 1e-4;
    let xs: Vec<f64> = (0..cand).map(|i| lo_x + eps + (hi_x - lo_x - 2.0 * eps) * i as f64 / (cand - 1) as f64).collect();
    let mut sig = vec![];
    let mut keep = vec![];
    for &x in &xs {
        let z = span_at(&side, x);
        let y = match &top {
            Some(t) => span_at(t, x),
            None => Some((-half_w.unwrap(), half_w.unwrap())),
        };
        if let (Some(z), Some(y)) = (z, y) {
            sig.push(vec![z.0, z.1, y.0, y.1]);
            keep.push((x, z, y));
        }
    }
    if keep.len() < 2 {
        return Err(bad(op, "the outlines give no cross-sections; check that 'side' and 'top' run along the same length"));
    }
    let size = (hi_x - lo_x).max(1e-9);
    let idx = adaptive(&sig, size, rings, &vec![false; keep.len()]);
    let e_of = |sq: f64| 2.0 / (2.0 + sq * 8.0);
    let mut m = Mesh::new();
    let mut rs: Vec<(f64, Vec<V3>)> = vec![];
    for &i in &idx {
        let (x, (zl, zh), (yl, yh)) = keep[i];
        let (cz, hz) = ((zl + zh) * 0.5, ((zh - zl) * 0.5).max(1e-5));
        let (cy, hy) = ((yl + yh) * 0.5, ((yh - yl) * 0.5).max(1e-5));
        let mut ring = vec![];
        for j in 0..seg {
            // Start at the top, go round toward -across.
            let t = std::f64::consts::TAU * j as f64 / seg as f64;
            let (c, sn) = (t.cos(), t.sin());
            let e = if c >= 0.0 { e_of(sq_top) } else { e_of(sq_bot) };
            let up = cz + hz * c.signum() * c.abs().powf(e);
            let across = cy + hy * sn.signum() * sn.abs().powf(e);
            ring.push(match axis {
                "x" => V3::new(x, across, up),
                "y" => V3::new(across, x, up),
                _ => V3::new(up, across, x),
            });
        }
        rs.push((x, ring));
    }
    prune_rings(&mut rs, size * 0.003);
    let stations: Vec<f64> = rs.iter().map(|r| r3(r.0)).collect();
    for (_, r) in &rs {
        for p in r {
            m.add_vert(*p);
        }
    }
    let n = rs.len() as u32;
    let su = seg as u32;
    for i in 0..n - 1 {
        for j in 0..su {
            let j1 = (j + 1) % su;
            m.push_face(&[i * su + j, i * su + j1, (i + 1) * su + j1, (i + 1) * su + j]);
        }
    }
    if a.bool_or("caps", true)? {
        m.push_face(&(0..su).rev().collect::<Vec<_>>());
        m.push_face(&(0..su).map(|j| (n - 1) * su + j).collect::<Vec<_>>());
    }
    crate::ops::weld(&mut m, size * 1e-7);
    crate::ops::cleanup(&mut m, 1e-16);
    if m.signed_volume() < 0.0 {
        m.flip();
    }
    let mut v = create(s, a, op, m)?;
    if let Some(ix) = v["object"].as_str().and_then(|n| s.scene.index(n)) {
        s.scene.objects[ix].1.shade = Some(40.0);
    }
    v["rings"] = json!(rs.len());
    v["stations"] = json!(stations);
    v["note"] = json!("rings crowd where the outlines change fastest. Cut wheel arches, windows or doors afterwards with boolean, or add them as parts");
    Ok(v)
}

// ---------------------------------------------------------------- rebuild

/// Inside test on a grid of nodes, by winding number along X (as in voxel remesh).
pub fn voxelize(m: &Mesh, cell: f64) -> Option<Grid> {
    let (lo, hi) = m.bbox()?;
    let ext = hi - lo;
    let pad = 2.0;
    // Off-grid by an odd fraction so no row of nodes lies exactly on a blockout face.
    let origin = lo - V3::splat(cell * pad) + V3::new(0.4137, 0.3571, 0.4423) * cell;
    let n = [(ext.x / cell).ceil() as usize + 5, (ext.y / cell).ceil() as usize + 5, (ext.z / cell).ceil() as usize + 5];
    let mut g = Grid::new(n, origin, cell);
    let bvh = crate::bvh::Bvh::build(m);
    let jit = V3::new(0.0, cell * 3.7e-5, cell * 6.1e-5);
    for k in 0..n[2] {
        for j in 0..n[1] {
            let o = g.node(0, j, k) + jit - V3::X * cell;
            let hits = bvh.ray_all(o, V3::X);
            if hits.is_empty() {
                continue;
            }
            let (mut h, mut wind) = (0usize, 0i32);
            for i in 0..n[0] {
                let t = (i as f64 + 1.0) * cell;
                while h < hits.len() && hits[h].0 < t {
                    wind += if hits[h].1 { 1 } else { -1 };
                    h += 1;
                }
                if wind != 0 {
                    let id = g.idx(i, j, k);
                    g.inside[id] = true;
                }
            }
        }
    }
    Some(g)
}

/// Outer contours of a 2D binary image (marching squares, inside on the left, so outer
/// loops run counter-clockwise). Returns loops in grid units and the number of holes.
fn contours(img: &[bool], w: usize, h: usize) -> (Vec<Vec<(f64, f64)>>, usize) {
    use std::collections::HashMap;
    let at = |i: usize, j: usize| img[j * w + i];
    // Edge keys: horizontal (0, i, j) between (i,j)-(i+1,j); vertical (1, i, j) between (i,j)-(i,j+1).
    let key = |t: usize, i: usize, j: usize| (t * h + j) * w + i;
    let mid = |k: usize| -> (f64, f64) {
        let t = k / (w * h);
        let r = k % (w * h);
        let (j, i) = (r / w, r % w);
        if t == 0 { (i as f64 + 0.5, j as f64) } else { (i as f64, j as f64 + 0.5) }
    };
    let mut next: HashMap<usize, usize> = HashMap::new();
    for j in 0..h - 1 {
        for i in 0..w - 1 {
            let c = [at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1)];
            let b = c[0] as u8 | (c[1] as u8) << 1 | (c[2] as u8) << 2 | (c[3] as u8) << 3;
            let e = [key(0, i, j), key(1, i + 1, j), key(0, i, j + 1), key(1, i, j)];
            let corner = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
            let em = [(0.5, 0.0), (1.0, 0.5), (0.5, 1.0), (0.0, 0.5)];
            let pairs: &[(usize, usize)] = match b {
                0 | 15 => &[],
                1 | 14 => &[(0, 3)],
                2 | 13 => &[(0, 1)],
                3 | 12 => &[(1, 3)],
                4 | 11 => &[(1, 2)],
                5 => &[(0, 3), (1, 2)],
                6 | 9 => &[(0, 2)],
                7 | 8 => &[(2, 3)],
                10 => &[(0, 1), (2, 3)],
                _ => &[],
            };
            for &(ea, eb) in pairs {
                // The corner this segment cuts off: shared by two neighbouring edges; for
                // opposite edges any corner (corner 0) tells the sides apart.
                let test = match (ea.min(eb), ea.max(eb)) {
                    (0, 3) => 0,
                    (0, 1) => 1,
                    (1, 2) => 2,
                    (2, 3) => 3,
                    _ => 0,
                };
                let (p, q) = (em[ea], em[eb]);
                let cpt = corner[test];
                let side = (q.0 - p.0) * (cpt.1 - p.1) - (q.1 - p.1) * (cpt.0 - p.0);
                let (s0, s1) = if (side > 0.0) == c[test] { (e[ea], e[eb]) } else { (e[eb], e[ea]) };
                next.insert(s0, s1);
            }
        }
    }
    let mut loops = vec![];
    let mut holes = 0;
    let mut seen = std::collections::HashSet::new();
    let mut starts: Vec<usize> = next.keys().cloned().collect();
    starts.sort();
    for st in starts {
        if seen.contains(&st) {
            continue;
        }
        let mut l = vec![];
        let mut k = st;
        loop {
            if !seen.insert(k) {
                break;
            }
            l.push(mid(k));
            match next.get(&k) {
                Some(n) => k = *n,
                None => break,
            }
            if k == st {
                break;
            }
        }
        if l.len() < 3 {
            continue;
        }
        let area: f64 = (0..l.len()).map(|i| l[i].0 * l[(i + 1) % l.len()].1 - l[(i + 1) % l.len()].0 * l[i].1).sum::<f64>() * 0.5;
        if area > 0.0 {
            loops.push(l);
        } else {
            holes += 1;
        }
    }
    (loops, holes)
}

/// Taubin smoothing of a closed polyline (shrinks far less than plain averaging).
fn taubin(p: &mut Vec<V3>, iters: usize) {
    let n = p.len();
    if n < 4 {
        return;
    }
    for _ in 0..iters {
        for f in [0.5, -0.53] {
            let q = p.clone();
            for i in 0..n {
                let avg = (q[(i + n - 1) % n] + q[(i + 1) % n]) * 0.5;
                p[i] = q[i] + (avg - q[i]) * f;
            }
        }
    }
}

struct Slice {
    pos: f64,
    loops: Vec<Vec<V3>>, // 2D (z = 0), world units in the slice plane
}

fn point_in(poly: &[V3], p: V3) -> bool {
    let n = poly.len();
    let mut inside = false;
    for i in 0..n {
        let (a, b) = (poly[i], poly[(i + 1) % n]);
        if (a.y > p.y) != (b.y > p.y) && p.x < a.x + (b.x - a.x) * (p.y - a.y) / (b.y - a.y) {
            inside = !inside;
        }
    }
    inside
}

fn centroid(p: &[V3]) -> V3 {
    p.iter().fold(V3::ZERO, |a, b| a + *b) / p.len().max(1) as f64
}

/// Sample a closed CCW loop at even angles in its own box frame, starting at direction
/// `r` and turning counter-clockwise: point j of every ring then sits at the same place
/// round the shape whatever its proportions, so rings join without shearing. None when
/// the loop is not star-shaped about its box centre (a ray meets it more than once).
fn radial_ring(l: &[V3], r: V3, seg: usize) -> Option<Vec<V3>> {
    let (mut lo, mut hi) = (V3::splat(f64::INFINITY), V3::splat(f64::NEG_INFINITY));
    for p in l {
        lo = lo.min(*p);
        hi = hi.max(*p);
    }
    let c = (lo + hi) * 0.5;
    let h = ((hi - lo) * 0.5).max(V3::splat(1e-9));
    let q: Vec<(f64, f64)> = l.iter().map(|p| ((p.x - c.x) / h.x, (p.y - c.y) / h.y)).collect();
    let base = r.y.atan2(r.x);
    let n = q.len();
    let mut out = Vec::with_capacity(seg);
    for j in 0..seg {
        let th = base + std::f64::consts::TAU * j as f64 / seg as f64;
        let (dx, dy) = (th.cos(), th.sin());
        let mut hits: Vec<f64> = vec![];
        for i in 0..n {
            let (a, b) = (q[i], q[(i + 1) % n]);
            let (ex, ey) = (b.0 - a.0, b.1 - a.1);
            let den = dx * ey - dy * ex;
            if den.abs() < 1e-12 {
                continue;
            }
            // Ray t*(dx,dy) meets a + u*(e): solve.
            let t = (a.0 * ey - a.1 * ex) / den;
            let u = (a.0 * dy - a.1 * dx) / den;
            if t > 1e-9 && (0.0..1.0).contains(&u) {
                hits.push(t);
            }
        }
        if hits.len() != 1 {
            return None;
        }
        let t = hits[0];
        out.push(V3::new(c.x + dx * t * h.x, c.y + dy * t * h.y, 0.0));
    }
    Some(out)
}

/// Estimate a block size when every face of the mesh is axis-aligned (a voxel blockout).
fn block_size(m: &Mesh) -> Option<f64> {
    if m.num_faces() == 0 {
        return None;
    }
    for f in 0..m.num_faces() {
        let n = m.face_normal(f);
        if n.x.abs().max(n.y.abs()).max(n.z.abs()) < 0.999 {
            return None;
        }
    }
    let mut best = f64::INFINITY;
    for f in m.faces() {
        for i in 0..f.len() {
            let l = (m.positions[f[(i + 1) % f.len()] as usize] - m.positions[f[i] as usize]).length();
            if l > 1e-9 {
                best = best.min(l);
            }
        }
    }
    best.is_finite().then_some(best)
}

/// One rebuild of a blockout (optionally clipped to a box, optionally along a slanted
/// axis): the mesh, details for the result, grid cell, softening and block size.
fn rebuild_core(src_in: &Mesh, a: &Args, clip: Option<(V3, V3)>) -> Result<(Mesh, Value, f64, f64, Option<f64>), KilnError> {
    let op = "rebuild";
    // A slanted axis: turn the blockout so that direction points up, rebuild along z, turn back.
    let dir = match a.get("axis") {
        Some(Value::Array(_)) => Some(a.vec3("axis")?.unwrap().normalize_or_zero()).filter(|d| d.length() > 0.5),
        _ => None,
    };
    if a.get("axis").map_or(false, |v| v.is_array()) && dir.is_none() {
        return Err(bad(op, "a direction 'axis' must be a non-zero [x, y, z]"));
    }
    let q = dir.map(|d| glam::DQuat::from_rotation_arc(d, V3::Z)).unwrap_or(glam::DQuat::IDENTITY);
    let mut src = src_in.clone();
    if dir.is_some() {
        for p in &mut src.positions {
            *p = q * *p;
        }
    }
    let (lo, hi) = src.bbox().ok_or_else(|| bad(op, "the object is empty"))?;
    let ext = hi - lo;
    let method = a.str("method")?.unwrap_or("sections");
    if !["sections", "planes", "smooth"].contains(&method) {
        return Err(bad(op, "method is \"sections\" (clean rings through cross-section outlines), \"planes\" (faceted low-poly shell) or \"smooth\" (even rounded skin)"));
    }
    let res = a.int_or("resolution", 64)?.clamp(12, 220) as usize;
    let cell = ext.max_element() / res as f64;
    let blocks = block_size(&src);
    let soften = match a.num("soften")? {
        Some(x) if x >= 0.0 => x,
        Some(_) => return Err(bad(op, "'soften' is 0 or more (scene units)")),
        None => blocks.map(|b| b * 0.9).unwrap_or(cell * 1.5),
    };
    let mut g = voxelize(&src, cell).ok_or_else(|| bad(op, "the object is empty"))?;
    if let Some((blo, bhi)) = clip {
        let (blo, bhi) = (blo.min(bhi), blo.max(bhi));
        let qi = q.inverse();
        for k in 0..g.n[2] {
            for j in 0..g.n[1] {
                for i in 0..g.n[0] {
                    let w = qi * g.node(i, j, k);
                    if w.x < blo.x || w.y < blo.y || w.z < blo.z || w.x > bhi.x || w.y > bhi.y || w.z > bhi.z {
                        let id = g.idx(i, j, k);
                        g.inside[id] = false;
                    }
                }
            }
        }
    }
    if !g.inside.iter().any(|x| *x) {
        return Err(err("E_GEOMETRY", "rebuild: the blockout encloses no volume (it must be closed: boxes, voxels, primitives, a carve result)").hint("run `repair` first, or `inspect` to see the holes"));
    }
    let target = a.int_or("triangles", 0)? as usize;
    let mut extra = json!({});
    let mut out = match method {
        "planes" | "smooth" => {
            let mut m = crate::remesh::surface_nets(&g);
            let passes = ((soften / cell).powi(2) * 2.0).round().clamp(1.0, 60.0) as u32;
            // Taubin passes (shrink, then inflate) so thin parts keep their thickness.
            for _ in 0..passes {
                crate::ops::smooth(&mut m, 1, 0.5, false);
                crate::ops::smooth(&mut m, 1, -0.53, false);
            }
            let t = if target > 0 { target } else if method == "planes" { 240 } else { 1500 };
            if m.num_triangles() > t {
                m = crate::ops::decimate(&m, t);
                crate::ops::cleanup(&mut m, 1e-16);
            }
            if method == "smooth" {
                crate::ops::smooth(&mut m, 2, 0.3, false);
            }
            m
        }
        _ => {
            let ax = match if dir.is_some() { Some("z") } else { a.str("axis")? } {
                Some("x") => 0,
                Some("y") => 1,
                Some("z") => 2,
                None => {
                    // Longest side, z when close: most subjects stand up.
                    if ext.z >= ext.x.max(ext.y) * 0.8 { 2 } else if ext.x >= ext.y { 0 } else { 1 }
                }
                Some(o) => return Err(bad(op, format!("axis is x, y or z, got \"{o}\""))),
            };
            let (ua, ub) = match ax {
                0 => (1, 2),
                1 => (2, 0),
                _ => (0, 1),
            };
            let reff = match ax {
                0 => V3::new(0.0, 1.0, 0.0),
                1 => V3::new(1.0, 0.0, 0.0),
                _ => V3::new(0.0, -1.0, 0.0),
            };
            let n = g.n;
            let (w, h) = (n[ua], n[ub]);
            let at3 = |i: usize, j: usize, k: usize| {
                let mut c = [0usize; 3];
                c[ua] = i;
                c[ub] = j;
                c[ax] = k;
                g.inside[g.idx(c[0], c[1], c[2])]
            };
            let iters = ((soften / cell).powi(2) * 1.5).round().clamp(0.0, 400.0) as usize;
            let mut slices: Vec<Slice> = vec![];
            let mut holes_total = 0;
            for k in 0..n[ax] {
                let img: Vec<bool> = (0..h).flat_map(|j| (0..w).map(move |i| (i, j))).map(|(i, j)| at3(i, j, k)).collect();
                if !img.iter().any(|x| *x) {
                    continue;
                }
                let (ls, holes) = contours(&img, w, h);
                holes_total += holes;
                let o = g.origin;
                let ox = [o.x, o.y, o.z];
                let mut loops = vec![];
                for l in ls {
                    let mut p: Vec<V3> = l.iter().map(|(x, y)| V3::new(ox[ua] + x * cell, ox[ub] + y * cell, 0.0)).collect();
                    taubin(&mut p, iters);
                    if spline::area2(&p).abs() < (cell * cell) * 1.5 {
                        continue;
                    }
                    loops.push(p);
                }
                if !loops.is_empty() {
                    slices.push(Slice { pos: ox[ax] + k as f64 * cell, loops });
                }
            }
            if slices.is_empty() {
                return Err(err("E_GEOMETRY", "rebuild: no cross-sections found"));
            }
            // Stations: adaptive along the axis, plus both sides of any change in the number of outlines.
            let sig: Vec<Vec<f64>> = slices.iter().map(|sl| {
                let area: f64 = sl.loops.iter().map(|l| spline::area2(l)).sum();
                let (mut lo2, mut hi2) = (V3::splat(f64::INFINITY), V3::splat(f64::NEG_INFINITY));
                for l in &sl.loops {
                    for p in l {
                        lo2 = lo2.min(*p);
                        hi2 = hi2.max(*p);
                    }
                }
                vec![area.sqrt(), lo2.x, lo2.y, hi2.x, hi2.y]
            }).collect();
            let mut must = vec![false; slices.len()];
            for i in 1..slices.len() {
                if slices[i].loops.len() != slices[i - 1].loops.len() {
                    must[i] = true;
                    must[i - 1] = true;
                }
            }
            let rings = a.int_or("rings", 14)?.clamp(2, 200) as usize;
            let picked = adaptive(&sig, ext.max_element(), rings, &must);
            let seg = a.int_or("segments", 12)?.clamp(3, 96) as usize;
            // Chains: follow each outline from station to station by overlap. Where outlines
            // merge (legs into a body) or split (a trunk into branches), the thin ones end and
            // a new piece starts, and the ends reach one station into their neighbour so the
            // pieces overlap instead of leaving a gap.
            struct Chain {
                rings: Vec<(f64, Vec<V3>)>,
            }
            let mut chains: Vec<Chain> = vec![];
            let mut prev: Vec<(usize, Vec<V3>)> = vec![]; // (chain id, ring) at the last station
            let mut prev_pos = 0.0;
            let r2 = V3::new([reff.x, reff.y, reff.z][ua], [reff.x, reff.y, reff.z][ub], 0.0);
            for (si, &pi) in picked.iter().enumerate() {
                let sl = &slices[pi];
                let mut pos = sl.pos;
                if si == 0 {
                    pos -= cell * 0.5;
                }
                if si == picked.len() - 1 {
                    pos += cell * 0.5;
                }
                let rings_here: Vec<Vec<V3>> = sl.loops.iter().map(|l| {
                    let c = centroid(l);
                    let st = (0..l.len()).max_by(|x, y| {
                        let fx = (l[*x] - c).normalize_or_zero().dot(r2);
                        let fy = (l[*y] - c).normalize_or_zero().dot(r2);
                        fx.partial_cmp(&fy).unwrap()
                    }).unwrap_or(0);
                    let rot: Vec<V3> = (0..l.len()).map(|i| l[(st + i) % l.len()]).collect();
                    radial_ring(l, r2, seg).unwrap_or_else(|| spline::resample_closed(&rot, seg))
                }).collect();
                let overlap = |a: &[V3], b: &[V3]| point_in(a, centroid(b)) || point_in(b, centroid(a));
                let over: Vec<Vec<usize>> = sl.loops.iter().map(|l| (0..prev.len()).filter(|k| overlap(l, &prev[*k].1)).collect()).collect();
                let kids: Vec<Vec<usize>> = (0..prev.len()).map(|k| (0..sl.loops.len()).filter(|li| over[*li].contains(&k)).collect()).collect();
                let area = |r: &[V3]| spline::area2(r).abs();
                // Which new outline continues which chain.
                let mut cont: Vec<Option<usize>> = vec![None; sl.loops.len()];
                for k in 0..prev.len() {
                    let ks = &kids[k];
                    if ks.is_empty() {
                        continue;
                    }
                    let big = *ks.iter().max_by(|x, y| area(&sl.loops[**x]).partial_cmp(&area(&sl.loops[**y])).unwrap()).unwrap();
                    if over[big].len() == 1 && (ks.len() == 1 || area(&sl.loops[big]) >= 0.5 * area(&prev[k].1)) {
                        cont[big] = Some(k);
                    }
                }
                let mut next_prev = vec![];
                let mut continued = vec![false; prev.len()];
                for (li, ring) in rings_here.iter().enumerate() {
                    let cid = match cont[li] {
                        Some(k) => {
                            continued[k] = true;
                            prev[k].0
                        }
                        None => {
                            chains.push(Chain { rings: vec![] });
                            let id = chains.len() - 1;
                            // Born from a split: reach back into the parent.
                            if over[li].len() == 1 && si > 0 {
                                chains[id].rings.push((prev_pos, ring.clone()));
                            }
                            id
                        }
                    };
                    chains[cid].rings.push((pos, ring.clone()));
                    next_prev.push((cid, ring.clone()));
                }
                for (k, c) in continued.iter().enumerate() {
                    if !c && !kids[k].is_empty() {
                        // Ended in a merge or split: reach forward into what it joins.
                        let (cid, ring) = &prev[k];
                        chains[*cid].rings.push((pos, ring.clone()));
                    }
                }
                prev = next_prev;
                prev_pos = pos;
            }
            let mut m = Mesh::new();
            let step = ext[ax] / picked.len().max(1) as f64;
            for ch in &chains {
                let mut rs = ch.rings.clone();
                // Smooth along the chain too, so block steps across the axis (a slanted limb) do
                // not show as a zig-zag: Taubin over corresponding points of neighbouring rings.
                if rs.len() > 2 {
                    for _ in 0..3 {
                        for f in [0.5, -0.53] {
                            let prev_rs = rs.clone();
                            for i in 1..rs.len() - 1 {
                                for j in 0..rs[i].1.len() {
                                    let avg = (prev_rs[i - 1].1[j] + prev_rs[i + 1].1[j]) * 0.5;
                                    rs[i].1[j] = prev_rs[i].1[j] + (avg - prev_rs[i].1[j]) * f;
                                }
                            }
                        }
                    }
                }
                prune_rings(&mut rs, (soften * 0.35).max(cell * 0.4));
                if rs.len() == 1 {
                    // A single station: give it some thickness.
                    let (p, r) = rs[0].clone();
                    rs = vec![(p - step * 0.25, r.clone()), (p + step * 0.25, r)];
                }
                let base = m.positions.len() as u32;
                for (p, r) in &rs {
                    for q in r {
                        let mut c = [0.0; 3];
                        c[ua] = q.x;
                        c[ub] = q.y;
                        c[ax] = *p;
                        m.add_vert(V3::new(c[0], c[1], c[2]));
                    }
                }
                let su = seg as u32;
                let nr = rs.len() as u32;
                for i in 0..nr - 1 {
                    for j in 0..su {
                        let j1 = (j + 1) % su;
                        m.push_face(&[base + i * su + j, base + (i + 1) * su + j, base + (i + 1) * su + j1, base + i * su + j1]);
                    }
                }
                m.push_face(&(0..su).map(|j| base + j).collect::<Vec<_>>());
                m.push_face(&(0..su).rev().map(|j| base + (nr - 1) * su + j).collect::<Vec<_>>());
            }
            if m.signed_volume() < 0.0 {
                m.flip();
            }
            let axis_name = ["x", "y", "z"][ax];
            extra = json!({
                "axis": axis_name,
                "stations": picked.len(),
                "pieces": chains.len(),
                "points_per_ring": seg,
                "holes_ignored": holes_total > 0,
            });
            if chains.len() > 1 {
                extra["pieces_note"] = json!(format!("the outlines split into {} pieces along {} (legs, arms, branches, wheels). Each is its own closed tube; overlapping pieces are fine for a game asset, or melt them with `fuse`. Parts that run across the axis (arms on a standing figure) come out as stacks of flat rings: rebuild those parts separately with their own axis", chains.len(), ["x", "y", "z"][ax]));
            }
            m
        }
    };
    if dir.is_some() {
        let qi = q.inverse();
        for p in &mut out.positions {
            *p = qi * *p;
        }
    }
    if let Some(o) = extra.as_object_mut() {
        if let Some(d) = dir {
            o.insert("axis".into(), json!([r3(d.x), r3(d.y), r3(d.z)]));
        }
    }
    Ok((out, extra, cell, soften, blocks))
}

pub fn op_rebuild(s: &mut Session, a: &Args) -> R {
    let op = "rebuild";
    let names: Vec<String> = crate::handlers::group_names(s, a)?;
    if names.is_empty() {
        return Err(bad(op, "no objects matched"));
    }
    let mut src = Mesh::new();
    for n in &names {
        src.append(s.mesh(n)?);
    }
    let src_tris = src.num_triangles();
    let method = a.str("method")?.unwrap_or("sections");
    let (mut out, extra, cell, soften, blocks) = match a.get("pieces") {
        None => rebuild_core(&src, a, None)?,
        Some(pv) => {
            let list = pv.as_array().filter(|l| !l.is_empty()).ok_or_else(|| bad(op, "'pieces' is a list of {\"box\": [[x0,y0,z0],[x1,y1,z1]], \"axis\": ..., ...}"))?;
            let mut all = Mesh::new();
            let mut infos = vec![];
            let mut last = (0.0, 0.0, None);
            for (i, pc) in list.iter().enumerate() {
                let o = pc.as_object().ok_or_else(|| bad(op, "every piece is an object"))?;
                for k in o.keys() {
                    if !["box", "axis", "method", "rings", "segments", "soften", "triangles", "resolution", "name"].contains(&k.as_str()) {
                        return Err(bad(op, format!("unknown piece field '{k}' (use box, axis, method, rings, segments, soften, triangles, resolution, name)")));
                    }
                }
                let bx = o.get("box").and_then(|b| b.as_array()).filter(|b| b.len() == 2).and_then(|b| Some((crate::session::parse_vec3(&b[0])?, crate::session::parse_vec3(&b[1])?)))
                    .ok_or_else(|| bad(op, format!("piece {i} needs 'box': [[x0,y0,z0],[x1,y1,z1]], the part of the blockout it rebuilds")))?;
                let mut merged = a.map.clone();
                merged.remove("pieces");
                for (k, v) in o {
                    if k != "box" && k != "name" {
                        merged.insert(k.clone(), v.clone());
                    }
                }
                let pa = Args { op: a.op, map: &merged };
                let (m, ex, c, sf, bl) = rebuild_core(&src, &pa, Some(bx)).map_err(|e| bad(op, format!("piece {} ({}): {}", i, o.get("name").and_then(|n| n.as_str()).unwrap_or("unnamed"), e.message)))?;
                let mut info = json!({"piece": o.get("name").cloned().unwrap_or(json!(i)), "triangles": m.num_triangles()});
                for k in ["axis", "pieces", "stations"] {
                    if let Some(x) = ex.get(k) {
                        info[k] = x.clone();
                    }
                }
                infos.push(info);
                all.append(&m);
                last = (c, sf, bl);
            }
            (all, json!({"pieces_built": infos}), last.0, last.1, last.2)
        }
    };
    if out.num_faces() == 0 {
        return Err(err("E_GEOMETRY", "rebuild: nothing came out"));
    }
    // Colour: one source object keeps its colour and texture; several get a palette by nearest part.
    let first_ix = s.scene.index(&names[0]).unwrap();
    let first_obj = s.scene.objects[first_ix].1.clone();
    let textured = first_obj.mat.texture.is_some() && names.len() == 1 && src.has_uvs();
    if textured {
        let bvh = crate::bvh::Bvh::build(&src);
        let mut uvs = Vec::with_capacity(out.corners.len());
        for f in 0..out.num_faces() {
            let c = out.face_centroid(f);
            let uv = bvh.closest(c).map(|h| {
                let sf = bvh.face[h.tri as usize] as usize;
                let st = src.face_start[sf] as usize;
                src.uvs[st]
            }).unwrap_or([0.5, 0.5]);
            for _ in 0..out.face(f).len() {
                uvs.push(uv);
            }
        }
        out.uvs = uvs;
    }
    // Deviation from the blockout.
    let dev = {
        let bvh = crate::bvh::Bvh::build(&src);
        crate::remesh::compare(&src, &bvh, &out, 2000)
    };
    let keep = a.str("as")?;
    let name = keep.unwrap_or(&names[0]).to_string();
    let replace = keep.is_none() || a.bool_or("replace", false)?;
    if keep.is_none() {
        for n in names.iter().skip(1) {
            let _ = s.remove(n);
        }
    }
    let new_name = s.add(Some(&name), op, out, first_obj.color, replace)?;
    if let Some(ix) = s.scene.index(&new_name) {
        let o = &mut s.scene.objects[ix].1;
        o.shade = if method == "planes" { None } else { Some(45.0) };
        if textured {
            o.mat = first_obj.mat.clone();
        }
    }
    let tris = s.mesh(&new_name)?.num_triangles();
    let mut v = crate::handlers::done(s, a, &new_name, json!({}))?;
    v["method"] = json!(method);
    v["from_triangles"] = json!(src_tris);
    v["triangles"] = json!(tris);
    v["grid_cell"] = json!(r3(cell));
    v["soften"] = json!(r3(soften));
    if let Some(b) = blocks {
        v["blockout_block_size"] = json!(r3(b));
    }
    v["distance_from_blockout"] = dev;
    if let Some(o) = extra.as_object() {
        for (k, x) in o {
            v[k] = x.clone();
        }
    }
    v["next"] = json!(match method {
        "sections" => "render it next to the blockout. More `rings` follow the shape more closely along the axis, more `segments` round each outline; `soften` rounds off the block steps (larger is rounder). Crisp hard parts look better with method \"planes\"",
        "planes" => "faceted low-poly from the blockout's volume: `triangles` sets how many; flat shaded",
        _ => "even rounded skin: `triangles` sets how many",
    });
    Ok(v)
}

/// `curve: true` on a 2D outline (prism, lathe): a spline through the points, with
/// `corners` kept sharp and `samples` points per span.
pub fn curve_points2(a: &Args, pts: Vec<(f64, f64)>, closed: bool) -> Result<Vec<(f64, f64)>, KilnError> {
    if !a.bool_or("curve", false)? {
        if a.has("corners") || a.has("samples") {
            return Err(bad(a.op, "'corners' and 'samples' only apply with \"curve\": true"));
        }
        return Ok(pts);
    }
    let ctl: Vec<V3> = pts.iter().map(|p| V3::new(p.0, p.1, 0.0)).collect();
    let sharp = spline::sharp_from(a.get("corners"), ctl.len()).map_err(|e| bad(a.op, e))?;
    let per = a.int_or("samples", 4)?.clamp(1, 16) as usize;
    let d = spline::dense(&ctl, closed, &sharp, per);
    Ok(d.pts.iter().map(|p| (p.x, p.y)).collect())
}
