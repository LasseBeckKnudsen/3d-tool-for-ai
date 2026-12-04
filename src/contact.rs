//! How separate objects meet: crossing, touching, almost touching or apart, with the gap.
//! The mesh checks look inside one object; this looks between objects, which is where a
//! wheel that hangs a centimetre off its axle or a hat that floats above the head hides.

use crate::analysis::v3json;
use crate::bvh::{surface_samples, Bvh};
use crate::handlers::{err, expand_names};
use crate::mesh::{Mesh, V3};
use crate::session::{Args, Session, R};
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    /// Every sample of `a` is inside `b`: it cannot be seen.
    Inside,
    /// The surfaces pass through each other (how most game parts are joined).
    Crossing,
    /// The surfaces meet without a gap.
    Touching,
    /// A small gap: usually a part meant to sit on the other that floats just off it.
    Almost,
    Apart,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Inside => "inside",
            Kind::Crossing => "crossing",
            Kind::Touching => "touching",
            Kind::Almost => "almost",
            Kind::Apart => "apart",
        }
    }
    pub fn attached(self) -> bool {
        matches!(self, Kind::Inside | Kind::Crossing | Kind::Touching)
    }
}

pub struct Contact {
    pub a: usize,
    pub b: usize,
    pub kind: Kind,
    /// Closest surface distance (0 when touching or crossing).
    pub gap: f64,
    /// How deep the deeper of the two sinks into the other (crossing / inside).
    pub depth: f64,
    /// Closest points on a and on b.
    pub pa: V3,
    pub pb: V3,
    /// The gap threshold used for this pair.
    pub near: f64,
}

struct Part {
    bvh: Bvh,
    pts: Vec<V3>,
    closed: bool,
}

fn closed(m: &Mesh) -> bool {
    let e = m.edges();
    !e.is_empty() && e.iter().all(|u| u.len() == 2)
}

/// Winding number along three rays; inside when most of them agree. Works with overlapping shells.
fn inside(b: &Bvh, p: V3) -> bool {
    const DIRS: [V3; 3] = [V3::new(0.577, 0.371, 0.727), V3::new(-0.31, 0.83, -0.46), V3::new(0.2, -0.97, 0.14)];
    let mut votes = 0;
    for d in DIRS {
        let w: i32 = b.ray_all(p, d).iter().filter(|h| h.0 > 1e-9).map(|h| if h.1 { -1 } else { 1 }).sum();
        votes += (w > 0) as i32;
    }
    votes >= 2
}

/// Pairwise contacts between the given objects. `near`: the gap below which two parts count as
/// almost touching; None picks it per pair from their sizes. `samples`: surface points per object.
pub fn analyze(s: &Session, idx: &[usize], focus: Option<&[usize]>, near: Option<f64>, samples: usize, max_pairs: usize) -> (Vec<Contact>, usize, bool) {
    let objs = &s.scene.objects;
    let boxes: Vec<Option<(V3, V3)>> = idx.iter().map(|&i| objs[i].1.mesh.bbox()).collect();
    let mut lo_hi: Option<(V3, V3)> = None;
    for b in boxes.iter().flatten() {
        lo_hi = Some(lo_hi.map_or(*b, |(l, h)| (l.min(b.0), h.max(b.1))));
    }
    let scene_diag = lo_hi.map_or(1.0, |(l, h)| (h - l).length()).max(1e-9);
    let tol = scene_diag * 1e-3; // smaller gaps do not show in a game view
    let pair_near = |i: usize, j: usize| -> f64 {
        near.unwrap_or_else(|| {
            let d = |k: usize| boxes[k].map_or(0.0, |(l, h)| (h - l).length());
            (0.12 * d(i).min(d(j))).min(0.03 * scene_diag).max(tol * 4.0)
        })
    };
    let mut parts: Vec<Option<Part>> = idx.iter().map(|_| None).collect();
    let mut out = Vec::new();
    let mut considered = 0usize;
    let mut capped = false;
    for i in 0..idx.len() {
        for j in i + 1..idx.len() {
            if let Some(f) = focus {
                if !f.contains(&idx[i]) && !f.contains(&idx[j]) {
                    continue;
                }
            }
            let (Some((la, ha)), Some((lb, hb))) = (boxes[i], boxes[j]) else { continue };
            let nr = pair_near(i, j);
            let pad = V3::splat(nr + tol);
            if !((la - pad).cmple(hb).all() && (ha + pad).cmpge(lb).all()) {
                continue;
            }
            if considered >= max_pairs {
                capped = true;
                continue;
            }
            considered += 1;
            for k in [i, j] {
                if parts[k].is_none() {
                    let m = &objs[idx[k]].1.mesh;
                    let mut pts = surface_samples(m, samples);
                    pts.extend(m.positions.iter().step_by((m.num_verts() / (samples * 2).max(1)).max(1)).copied());
                    parts[k] = Some(Part { bvh: Bvh::build(m), pts, closed: closed(m) });
                }
            }
            let (pa, pb) = (parts[i].as_ref().unwrap(), parts[j].as_ref().unwrap());
            out.push(pair(idx[i], idx[j], pa, pb, (la, ha), (lb, hb), nr, tol));
        }
    }
    (out, considered, capped)
}

#[allow(clippy::too_many_arguments)]
fn pair(ai: usize, bi: usize, pa: &Part, pb: &Part, ba: (V3, V3), bb: (V3, V3), near: f64, tol: f64) -> Contact {
    let pad = V3::splat(near + tol);
    let within = |p: &V3, (l, h): (V3, V3)| (l - pad).cmple(*p).all() && (h + pad).cmpge(*p).all();
    // Closest approach, from both sides, then refined by stepping between the two surfaces.
    let mut best: Vec<(f64, V3, V3)> = Vec::new();
    let mut probe = |from: &Part, to: &Part, tb: (V3, V3), swap: bool| {
        for p in from.pts.iter().filter(|p| within(p, tb)) {
            if let Some(h) = to.bvh.closest(*p) {
                best.push(if swap { (h.dist, h.point, *p) } else { (h.dist, *p, h.point) });
            }
        }
    };
    probe(pa, pb, bb, false);
    probe(pb, pa, ba, true);
    best.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    best.truncate(8);
    let mut gap = (f64::INFINITY, V3::ZERO, V3::ZERO);
    for (mut d, mut x, mut y) in best {
        for _ in 0..6 {
            let Some(hx) = pa.bvh.closest(y) else { break };
            let Some(hy) = pb.bvh.closest(hx.point) else { break };
            if hy.dist >= d - 1e-12 {
                break;
            }
            (d, x, y) = (hy.dist, hx.point, hy.point);
        }
        if d < gap.0 {
            gap = (d, x, y);
        }
    }
    // Sinking: samples of one that lie inside the other (only a closed surface has an inside).
    let sink = |from: &Part, to: &Part, tb: (V3, V3)| -> (usize, usize, f64) {
        if !to.closed {
            return (0, from.pts.len(), 0.0);
        }
        let (mut n_in, mut depth) = (0, 0.0f64);
        for p in &from.pts {
            if within(p, tb) && inside(&to.bvh, *p) {
                n_in += 1;
                depth = depth.max(to.bvh.closest(*p).map_or(0.0, |h| h.dist));
            }
        }
        (n_in, from.pts.len(), depth)
    };
    let (ia, na, da) = sink(pa, pb, bb);
    let (ib, nb, db) = sink(pb, pa, ba);
    let depth = da.max(db);
    let kind = if (ia == na && na > 0) || (ib == nb && nb > 0) {
        Kind::Inside
    } else if (ia + ib) > 0 && depth > tol {
        Kind::Crossing
    } else if gap.0 <= tol {
        Kind::Touching
    } else if gap.0 <= near {
        Kind::Almost
    } else {
        Kind::Apart
    };
    let (a, b) = if kind == Kind::Inside && ib == nb && nb > 0 && !(ia == na && na > 0) { (bi, ai) } else { (ai, bi) };
    let (pa_, pb_) = if (a, b) == (ai, bi) { (gap.1, gap.2) } else { (gap.2, gap.1) };
    Contact { a, b, kind, gap: if kind.attached() { 0.0 } else { gap.0 }, depth, pa: pa_, pb: pb_, near }
}

fn r(x: f64) -> f64 {
    (x * 1e5).round() / 1e5
}

/// Groups of objects joined by contact (crossing, touching or inside).
pub fn groups(n: usize, idx: &[usize], cs: &[Contact]) -> Vec<Vec<usize>> {
    let mut uf = crate::mesh::Dsu::new(n);
    for c in cs.iter().filter(|c| c.kind.attached()) {
        uf.union(c.a as u32, c.b as u32);
    }
    let mut map: Vec<(u32, Vec<usize>)> = Vec::new();
    for &i in idx {
        let r = uf.find(i as u32);
        match map.iter_mut().find(|g| g.0 == r) {
            Some(g) => g.1.push(i),
            None => map.push((r, vec![i])),
        }
    }
    let mut g: Vec<Vec<usize>> = map.into_iter().map(|g| g.1).collect();
    g.sort_by_key(|x| std::cmp::Reverse(x.len()));
    g
}

/// Parts that touch nothing but hang just off another part, with the move that closes the gap.
pub fn loose(s: &Session, cs: &[Contact]) -> Vec<Value> {
    let objs = &s.scene.objects;
    let mut out = Vec::new();
    let mut seen: Vec<usize> = Vec::new();
    let mut almost: Vec<&Contact> = cs.iter().filter(|c| c.kind == Kind::Almost).collect();
    almost.sort_by(|x, y| x.gap.partial_cmp(&y.gap).unwrap_or(std::cmp::Ordering::Equal));
    let attached = |i: usize| cs.iter().any(|x| x.kind.attached() && (x.a == i || x.b == i));
    for c in almost {
        let (fa, fb) = (!attached(c.a) && !seen.contains(&c.a), !attached(c.b) && !seen.contains(&c.b));
        // Move the part that touches nothing; when both are loose, the smaller one.
        let a_moves = match (fa, fb) {
            (true, false) => true,
            (false, true) => false,
            (true, true) => objs[c.a].1.mesh.diag() <= objs[c.b].1.mesh.diag(),
            _ => continue,
        };
        let (me, other, from, to) = if a_moves { (c.a, c.b, c.pa, c.pb) } else { (c.b, c.a, c.pb, c.pa) };
        seen.push(me);
        let mv = to - from;
        out.push(json!({
            "object": objs[me].0, "floats_off": objs[other].0, "gap": r(c.gap), "at": v3json(from),
            "fix": {"op": "transform", "object": objs[me].0, "translate": [r(mv.x), r(mv.y), r(mv.z)]},
        }));
    }
    out
}

pub fn op_contacts(s: &mut Session, a: &Args) -> R {
    let names = match a.strings("objects")? {
        Some(n) => expand_names(s, a.op, n)?,
        None => s.scene.names(),
    };
    let mut idx: Vec<usize> = names.iter().filter_map(|n| s.scene.index(n)).collect();
    let focus: Option<Vec<usize>> = match a.strings("object")? {
        Some(f) => {
            let f: Vec<usize> = expand_names(s, a.op, f)?.iter().filter_map(|n| s.scene.index(n)).collect();
            for i in &f {
                if !idx.contains(i) {
                    idx.push(*i);
                }
            }
            Some(f)
        }
        None => None,
    };
    if idx.len() < 2 {
        return Err(err("E_PARAM", "contacts: needs at least two objects").hint("contacts looks between objects; for one object's own problems use `inspect`"));
    }
    let near = a.num("near")?;
    if near.is_some_and(|n| n < 0.0) {
        return Err(err("E_PARAM", "contacts: 'near' must be 0 or more"));
    }
    let (cs, considered, capped) = analyze(s, &idx, focus.as_deref(), near, a.int_or("samples", 2000)?.clamp(100, 50_000) as usize, 5000);
    let objs = &s.scene.objects;
    let all = a.bool_or("all", false)?;
    let mut counts = serde_json::Map::new();
    for k in [Kind::Crossing, Kind::Touching, Kind::Almost, Kind::Inside] {
        let n = cs.iter().filter(|c| c.kind == k).count();
        if n > 0 {
            counts.insert(k.name().into(), json!(n));
        }
    }
    let pairs: Vec<Value> = cs
        .iter()
        .filter(|c| all || c.kind != Kind::Apart)
        .map(|c| {
            let mut v = json!({"a": objs[c.a].0, "b": objs[c.b].0, "contact": c.kind.name()});
            match c.kind {
                Kind::Almost | Kind::Apart => {
                    v["gap"] = json!(r(c.gap));
                    v["at"] = v3json(c.pa);
                }
                Kind::Crossing | Kind::Inside => v["depth"] = json!(r(c.depth)),
                Kind::Touching => v["at"] = v3json(c.pa),
            }
            v
        })
        .collect();
    let mut v = json!({"op": "contacts", "objects": idx.len(), "pairs_checked": considered, "counts": counts, "pairs": pairs,
        "legend": "crossing: surfaces pass through each other (normal for joined game parts). touching: they meet with no gap. almost: a gap smaller than `near`, usually a part that should sit on the other. inside: a hidden part. Pairs whose boxes are further apart than `near` are not listed."});
    if near.is_none() {
        v["near"] = json!("per pair: 12% of the smaller part's size, at most 3% of the model's size");
    } else {
        v["near"] = json!(near);
    }
    let lo = loose(s, &cs);
    if !lo.is_empty() {
        v["floating_just_off"] = json!(lo);
        v["warning"] = json!(format!("{} part(s) touch nothing and hang just off another part; each `fix` is the move that closes the gap", lo.len()));
    }
    if focus.is_none() {
        let g = groups(objs.len(), &idx, &cs);
        if g.len() > 1 {
            v["groups"] = json!(g.iter().take(12).map(|g| g.iter().take(12).map(|&i| objs[i].0.clone()).collect::<Vec<_>>()).collect::<Vec<_>>());
            v["groups_note"] = json!(format!("the objects form {} groups that do not touch each other; one connected model is one group. Fine for a scene of separate things; for one asset, attach the small groups", g.len()));
        }
    }
    if capped {
        v["note"] = json!("stopped after 5000 pairs; pass `objects` or `object` to look at fewer");
    }
    Ok(v)
}

/// Findings for `review`: parts hanging just off another part, and parts whose box meets
/// another's but whose surface touches nothing. (sev, object, message, fix)
pub fn review_findings(s: &Session) -> Vec<(&'static str, String, String, String)> {
    let objs = &s.scene.objects;
    if objs.len() < 2 || objs.len() > 300 {
        return Vec::new();
    }
    let idx: Vec<usize> = (0..objs.len()).collect();
    let (cs, _, _) = analyze(s, &idx, None, None, 700, 3000);
    let mut out = Vec::new();
    let lo = loose(s, &cs);
    for l in &lo {
        let (o, b) = (l["object"].as_str().unwrap_or(""), l["floats_off"].as_str().unwrap_or(""));
        out.push(("warning", o.to_string(), format!("floats {} off '{b}' without touching anything (almost touching)", l["gap"]), format!("close the gap: {}; or check with {{\"op\":\"contacts\",\"object\":[\"{o}\"]}}", l["fix"])));
    }
    for (i, (n, _)) in objs.iter().enumerate() {
        let mine: Vec<&Contact> = cs.iter().filter(|c| c.a == i || c.b == i).collect();
        if mine.is_empty() || mine.iter().any(|c| c.kind != Kind::Apart) || lo.iter().any(|l| l["object"] == json!(n)) {
            continue;
        }
        let c = mine.iter().min_by(|x, y| x.gap.partial_cmp(&y.gap).unwrap_or(std::cmp::Ordering::Equal)).unwrap();
        let other = &objs[if c.a == i { c.b } else { c.a }].0;
        out.push(("warning", n.clone(), format!("its box meets '{other}' but its surface touches no other part (closest gap {})", r(c.gap)), format!("move it onto the part it belongs to (`align`, or `contacts` with \"object\":[\"{n}\"] for the gap and direction)")));
    }
    out
}
