//! Verification: statistics and issue detection. Everything an agent needs to judge a
//! mesh without looking at it, with element ids, locations and a suggested fix per issue.

use crate::mesh::{face_components, Dsu, Mesh, V3};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug)]
pub struct Issue {
    pub code: &'static str,
    /// "error" breaks export, booleans or printing. "warning" is probably unintended. "info" is worth knowing.
    pub severity: &'static str,
    pub count: usize,
    pub message: String,
    pub element: &'static str,
    pub samples: Vec<u32>,
    pub locations: Vec<V3>,
    pub fix: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EdgeFlag {
    Boundary,
    NonManifold,
    Inconsistent,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub verts: usize,
    pub edges: usize,
    pub faces: usize,
    pub triangles: usize,
    pub tris: usize,
    pub quads: usize,
    pub ngons: usize,
    pub components: usize,
    pub bbox: Option<(V3, V3)>,
    pub area: f64,
    pub volume: Option<f64>,
    pub center_of_mass: Option<V3>,
    pub watertight: bool,
    pub manifold: bool,
    pub consistent_winding: bool,
    pub euler: i64,
    pub genus: Option<i64>,
    pub holes: usize,
    pub sharp_edges: usize,
    pub issues: Vec<Issue>,
    /// Problem edges for the issue overlay in renders.
    pub flagged_edges: Vec<(V3, V3, EdgeFlag)>,
    pub flagged_faces: Vec<u32>,
    pub self_intersection_checked: bool,
}

pub struct Options {
    pub self_intersections: bool,
    pub max_samples: usize,
}
impl Default for Options {
    fn default() -> Self {
        Options { self_intersections: true, max_samples: 8 }
    }
}

fn r(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    let s = 1e6;
    let v = (x * s).round() / s;
    if v == 0.0 { 0.0 } else { v }
}
pub fn v3json(v: V3) -> Value {
    json!([r(v.x), r(v.y), r(v.z)])
}

impl Issue {
    pub fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "severity": self.severity,
            "count": self.count,
            "message": self.message,
            "element": self.element,
            "sample_ids": self.samples,
            "sample_locations": self.locations.iter().map(|l| v3json(*l)).collect::<Vec<_>>(),
            "fix": self.fix,
        })
    }
}

impl Report {
    pub fn errors(&self) -> usize {
        self.issues.iter().filter(|i| i.severity == "error").count()
    }
    pub fn warnings(&self) -> usize {
        self.issues.iter().filter(|i| i.severity == "warning").count()
    }

    /// One-line health summary attached to every mutating operation's result.
    pub fn brief(&self) -> Value {
        let (size, center) = match self.bbox {
            Some((lo, hi)) => (v3json(hi - lo), v3json((lo + hi) * 0.5)),
            None => (Value::Null, Value::Null),
        };
        let mut v = json!({
            "verts": self.verts,
            "faces": self.faces,
            "size": size,
            "center": center,
            "watertight": self.watertight,
        });
        if let Some((lo, hi)) = self.bbox {
            v["bbox"] = json!([v3json(lo), v3json(hi)]);
        }
        let flagged: Vec<String> = self
            .issues
            .iter()
            .filter(|i| i.severity != "info")
            .map(|i| format!("{}:{}", i.code, i.count))
            .collect();
        if !flagged.is_empty() {
            v["issues"] = json!(flagged);
        }
        v
    }

    pub fn to_json(&self) -> Value {
        let bbox = match self.bbox {
            Some((lo, hi)) => json!({"min": v3json(lo), "max": v3json(hi), "size": v3json(hi - lo), "center": v3json((lo + hi) * 0.5)}),
            None => Value::Null,
        };
        let verdict = if self.faces == 0 {
            "empty"
        } else if self.errors() > 0 {
            "broken"
        } else if self.warnings() > 0 {
            "needs_attention"
        } else {
            "clean"
        };
        json!({
            "verdict": verdict,
            "counts": {
                "vertices": self.verts, "edges": self.edges, "faces": self.faces,
                "triangles_when_triangulated": self.triangles,
                "tri_faces": self.tris, "quad_faces": self.quads, "ngon_faces": self.ngons,
                "components": self.components, "holes": self.holes, "sharp_edges": self.sharp_edges,
            },
            "bbox": bbox,
            "surface_area": r(self.area),
            "volume": self.volume.map(r),
            "center_of_mass": self.center_of_mass.map(v3json),
            "topology": {
                "watertight": self.watertight,
                "manifold": self.manifold,
                "consistent_winding": self.consistent_winding,
                "euler_characteristic": self.euler,
                "genus": self.genus,
            },
            "self_intersections_checked": self.self_intersection_checked,
            "issues": self.issues.iter().map(|i| i.to_json()).collect::<Vec<_>>(),
        })
    }
}

pub fn analyze(m: &Mesh, opt: &Options) -> Report {
    let mut rep = Report::default();
    let nf = m.num_faces();
    let nv = m.num_verts();
    rep.verts = nv;
    rep.faces = nf;
    rep.triangles = m.num_triangles();
    rep.bbox = m.bbox();
    let diag = m.diag().max(1e-12);
    let cap = opt.max_samples;
    let mut issues: Vec<Issue> = Vec::new();
    let sample = |ids: &[u32]| ids.iter().take(cap).copied().collect::<Vec<u32>>();

    // Non-finite coordinates.
    let bad: Vec<u32> = (0..nv as u32).filter(|&v| !m.positions[v as usize].is_finite()).collect();
    if !bad.is_empty() {
        issues.push(Issue {
            code: "non_finite_vertices", severity: "error", count: bad.len(),
            message: format!("{} vertices have NaN or infinite coordinates", bad.len()),
            element: "vertex", samples: sample(&bad), locations: vec![], fix: "delete the object and rebuild it; an earlier operation produced invalid numbers",
        });
    }

    for f in m.faces() {
        match f.len() {
            3 => rep.tris += 1,
            4 => rep.quads += 1,
            _ => rep.ngons += 1,
        }
    }
    rep.area = m.surface_area();

    // Degenerate faces.
    let area_eps = diag * diag * 1e-12;
    let mut degenerate = Vec::new();
    for f in 0..nf {
        let vs = m.face(f);
        let distinct: HashSet<u32> = vs.iter().copied().collect();
        if distinct.len() < vs.len() || m.face_area(f) <= area_eps {
            degenerate.push(f as u32);
        }
    }
    if !degenerate.is_empty() {
        issues.push(Issue {
            code: "degenerate_faces", severity: "warning", count: degenerate.len(),
            message: format!("{} faces have zero area or repeat a vertex", degenerate.len()),
            element: "face", samples: sample(&degenerate),
            locations: degenerate.iter().take(3).map(|&f| m.face_centroid(f as usize)).collect(),
            fix: "cleanup",
        });
    }

    // Duplicate faces.
    let mut seen: HashMap<Vec<u32>, u32> = HashMap::new();
    let mut dup_faces = Vec::new();
    for f in 0..nf {
        let mut key = m.face(f).to_vec();
        key.sort_unstable();
        if seen.insert(key, f as u32).is_some() {
            dup_faces.push(f as u32);
        }
    }
    if !dup_faces.is_empty() {
        issues.push(Issue {
            code: "duplicate_faces", severity: "error", count: dup_faces.len(),
            message: format!("{} faces use the same vertices as another face (doubled surface)", dup_faces.len()),
            element: "face", samples: sample(&dup_faces),
            locations: dup_faces.iter().take(3).map(|&f| m.face_centroid(f as usize)).collect(),
            fix: "cleanup",
        });
    }

    // Loose and duplicate vertices.
    let mut used = vec![false; nv];
    for &c in &m.corners {
        used[c as usize] = true;
    }
    let loose: Vec<u32> = (0..nv as u32).filter(|&v| !used[v as usize]).collect();
    if !loose.is_empty() {
        issues.push(Issue {
            code: "loose_vertices", severity: "info", count: loose.len(),
            message: format!("{} vertices are not used by any face", loose.len()),
            element: "vertex", samples: sample(&loose),
            locations: loose.iter().take(3).map(|&v| m.positions[v as usize]).collect(),
            fix: "cleanup",
        });
    }
    let weld_eps = diag * 1e-7;
    let canon = canonical_vertices(m, weld_eps);
    let dups: Vec<u32> = (0..nv as u32).filter(|&v| used[v as usize] && canon[v as usize] != v).collect();
    if !dups.is_empty() {
        issues.push(Issue {
            code: "duplicate_vertices", severity: "warning", count: dups.len(),
            message: format!("{} vertices sit on top of another vertex; the surface is probably not connected there", dups.len()),
            element: "vertex", samples: sample(&dups),
            locations: dups.iter().take(3).map(|&v| m.positions[v as usize]).collect(),
            fix: "weld",
        });
    }

    // Edge-based topology.
    let edges = m.edges();
    rep.edges = edges.len();
    let (mut boundary, mut nonmanifold, mut inconsistent) = (Vec::new(), Vec::new(), Vec::new());
    let mut sharp = 0usize;
    for (i, e) in edges.iter().enumerate() {
        let (pa, pb) = (m.positions[e[0].a as usize], m.positions[e[0].b as usize]);
        match e.len() {
            1 => {
                boundary.push(i as u32);
                rep.flagged_edges.push((pa, pb, EdgeFlag::Boundary));
            }
            2 => {
                if e[0].fwd == e[1].fwd {
                    inconsistent.push(i as u32);
                    rep.flagged_edges.push((pa, pb, EdgeFlag::Inconsistent));
                } else if m.face_normal(e[0].face as usize).dot(m.face_normal(e[1].face as usize)) < 0.8660254 {
                    sharp += 1;
                }
            }
            _ => {
                nonmanifold.push(i as u32);
                rep.flagged_edges.push((pa, pb, EdgeFlag::NonManifold));
            }
        }
    }
    rep.sharp_edges = sharp;
    let edge_loc = |ids: &[u32]| -> Vec<V3> {
        ids.iter()
            .take(3)
            .map(|&i| {
                let e = edges.edge(i as usize);
                (m.positions[e[0].a as usize] + m.positions[e[0].b as usize]) * 0.5
            })
            .collect()
    };
    if !boundary.is_empty() {
        let loops = crate::ops::boundary_loops(m);
        rep.holes = loops.len();
        issues.push(Issue {
            code: "open_boundary", severity: "warning", count: boundary.len(),
            message: format!(
                "{} boundary edges forming {} open loop(s): the mesh is not a closed solid, so volume is undefined and booleans or 3D printing will fail",
                boundary.len(), loops.len()
            ),
            element: "edge", samples: sample(&boundary), locations: edge_loc(&boundary),
            fix: "fill_holes (cap openings), weld (close seams between duplicated vertices) or solidify (give a sheet thickness)",
        });
    }
    if !nonmanifold.is_empty() {
        issues.push(Issue {
            code: "non_manifold_edges", severity: "error", count: nonmanifold.len(),
            message: format!("{} edges are shared by three or more faces (internal faces or fins)", nonmanifold.len()),
            element: "edge", samples: sample(&nonmanifold), locations: edge_loc(&nonmanifold),
            fix: "delete_faces on the internal faces, or rebuild the join with boolean union instead of overlapping geometry",
        });
    }
    if !inconsistent.is_empty() {
        issues.push(Issue {
            code: "inconsistent_winding", severity: "error", count: inconsistent.len(),
            message: format!("{} edges join faces that point opposite ways (flipped normals)", inconsistent.len()),
            element: "edge", samples: sample(&inconsistent), locations: edge_loc(&inconsistent),
            fix: "recalc_normals",
        });
    }

    // Non-manifold vertices: more than one face fan meeting at a point.
    {
        let mut d = Dsu::new(m.corners.len());
        let mut corner_of: HashMap<(u32, u32), u32> = HashMap::with_capacity(m.corners.len());
        for f in 0..nf {
            let base = m.face_start[f];
            for (i, &v) in m.face(f).iter().enumerate() {
                corner_of.insert((f as u32, v), base + i as u32);
            }
        }
        for e in edges.iter() {
            for v in [e[0].a, e[0].b] {
                let first = corner_of[&(e[0].face, v)];
                for u in &e[1..] {
                    d.union(first, corner_of[&(u.face, v)]);
                }
            }
        }
        let mut fans: Vec<HashSet<u32>> = vec![HashSet::new(); nv];
        for (c, &v) in m.corners.iter().enumerate() {
            let root = d.find(c as u32);
            fans[v as usize].insert(root);
        }
        let bow: Vec<u32> = (0..nv as u32).filter(|&v| fans[v as usize].len() > 1).collect();
        if !bow.is_empty() {
            issues.push(Issue {
                code: "non_manifold_vertices", severity: "warning", count: bow.len(),
                message: format!("{} vertices join separate surface fans that only touch at a point", bow.len()),
                element: "vertex", samples: sample(&bow),
                locations: bow.iter().take(3).map(|&v| m.positions[v as usize]).collect(),
                fix: "move the parts apart or overlap them and use boolean union",
            });
        }
    }

    let (comp, ncomp) = face_components(m);
    rep.components = ncomp;
    rep.manifold = nonmanifold.is_empty() && nf > 0;
    rep.consistent_winding = inconsistent.is_empty();
    rep.watertight = nf > 0 && boundary.is_empty() && nonmanifold.is_empty();
    rep.euler = used.iter().filter(|u| **u).count() as i64 - rep.edges as i64 + nf as i64;
    if rep.watertight && rep.consistent_winding {
        rep.genus = Some(ncomp as i64 - rep.euler / 2);
    }

    // Orientation and volume, per component.
    if rep.watertight && rep.consistent_winding {
        let mut vol = vec![0.0f64; ncomp];
        let mut moment = vec![V3::ZERO; ncomp];
        for f in 0..nf {
            let vs = m.face(f);
            let p0 = m.positions[vs[0] as usize];
            for i in 1..vs.len() - 1 {
                let (p1, p2) = (m.positions[vs[i] as usize], m.positions[vs[i + 1] as usize]);
                let v = p0.dot(p1.cross(p2)) / 6.0;
                vol[comp[f] as usize] += v;
                moment[comp[f] as usize] += (p0 + p1 + p2) * 0.25 * v;
            }
        }
        let inverted: Vec<u32> = (0..ncomp as u32).filter(|&c| vol[c as usize] < 0.0).collect();
        // A negative shell inside a positive one is a legitimate cavity, so only flag when
        // every shell is inverted or the total is negative.
        let total: f64 = vol.iter().sum();
        if !inverted.is_empty() && (inverted.len() == ncomp || total < 0.0) {
            let faces: Vec<u32> = (0..nf as u32).filter(|&f| vol[comp[f as usize] as usize] < 0.0).collect();
            rep.flagged_faces.extend(faces.iter().copied());
            issues.push(Issue {
                code: "inverted_normals", severity: "error", count: faces.len(),
                message: format!("{} of {} shell(s) are inside out: normals point inward", inverted.len(), ncomp),
                element: "face", samples: sample(&faces),
                locations: faces.iter().take(3).map(|&f| m.face_centroid(f as usize)).collect(),
                fix: "recalc_normals",
            });
        }
        rep.volume = Some(total.abs());
        if total.abs() > 1e-300 {
            rep.center_of_mass = Some(moment.iter().copied().sum::<V3>() / total);
        }
    } else if rep.area > 0.0 {
        let mut c = V3::ZERO;
        for f in 0..nf {
            c += m.face_centroid(f) * m.face_area(f);
        }
        rep.center_of_mass = Some(c / rep.area);
    }

    // Non-planar polygons.
    let mut nonplanar = Vec::new();
    for f in 0..nf {
        let vs = m.face(f);
        if vs.len() < 4 {
            continue;
        }
        let n = m.face_normal(f);
        let c = m.face_centroid(f);
        let dev = vs.iter().map(|&v| (m.positions[v as usize] - c).dot(n).abs()).fold(0.0, f64::max);
        let size = vs.iter().map(|&v| (m.positions[v as usize] - c).length()).fold(0.0, f64::max);
        if dev > size * 0.08 && dev > diag * 1e-6 {
            nonplanar.push(f as u32);
        }
    }
    if !nonplanar.is_empty() {
        issues.push(Issue {
            code: "non_planar_faces", severity: "info", count: nonplanar.len(),
            message: format!("{} quads or n-gons are bent out of plane; they will shade and triangulate unpredictably", nonplanar.len()),
            element: "face", samples: sample(&nonplanar),
            locations: nonplanar.iter().take(3).map(|&f| m.face_centroid(f as usize)).collect(),
            fix: "triangulate",
        });
    }

    // Disconnected shells.
    if ncomp > 1 {
        issues.push(Issue {
            code: "multiple_shells", severity: "info", count: ncomp,
            message: format!("the object is made of {ncomp} disconnected shells; if they should be one solid, overlap them and use boolean union"),
            element: "component", samples: vec![], locations: vec![],
            fix: "boolean union with itself is not needed: use `separate` to split, or `boolean` to fuse overlapping parts",
        });
    }

    // Self-intersections.
    if opt.self_intersections && nf > 0 {
        let (hits, complete) = self_intersections(m, &canon, 40_000_000);
        rep.self_intersection_checked = complete;
        // Faces of one shell passing through each other are a defect. Separate shells that
        // overlap are how assets are normally assembled, so that is only noted.
        let (own, cross): (Vec<(u32, u32)>, Vec<(u32, u32)>) = hits.iter().partition(|&&(a, b)| comp[a as usize] == comp[b as usize]);
        if !own.is_empty() {
            let mut faces: Vec<u32> = own.iter().flat_map(|&(a, b)| [a, b]).collect();
            faces.sort_unstable();
            faces.dedup();
            rep.flagged_faces.extend(faces.iter().copied());
            issues.push(Issue {
                code: "self_intersections", severity: "error", count: own.len(),
                message: format!("{} pairs of faces of the same shell pass through each other ({} faces involved)", own.len(), faces.len()),
                element: "face", samples: sample(&faces),
                locations: faces.iter().take(3).map(|&f| m.face_centroid(f as usize)).collect(),
                fix: "undo the operation that pushed faces through each other. After a boolean: run it again with \"ngons\": false, and move the cutter so none of its faces lies in the same plane as a face of the part (push it 1% past). Last resort: `remesh` rebuilds a clean skin but rounds edges",
            });
        }
        if !cross.is_empty() {
            let mut faces: Vec<u32> = cross.iter().flat_map(|&(a, b)| [a, b]).collect();
            faces.sort_unstable();
            faces.dedup();
            issues.push(Issue {
                code: "overlapping_shells", severity: "info", count: cross.len(),
                message: format!("separate shells of this object overlap ({} face pairs cross). Fine for a game or render asset; not for printing or for volume and booleans", cross.len()),
                element: "face", samples: sample(&faces),
                locations: faces.iter().take(3).map(|&f| m.face_centroid(f as usize)).collect(),
                fix: "leave it for a visual asset; to make one solid, `separate` then `boolean` union the parts, or `remesh`",
            });
        }
    }

    issues.sort_by_key(|i| match i.severity {
        "error" => 0,
        "warning" => 1,
        _ => 2,
    });
    rep.issues = issues;
    rep
}

/// Map each vertex to the lowest-index vertex within `eps` of it.
pub fn canonical_vertices(m: &Mesh, eps: f64) -> Vec<u32> {
    let n = m.num_verts();
    let mut canon: Vec<u32> = (0..n as u32).collect();
    let inv = 1.0 / eps.max(1e-300);
    let mut grid: HashMap<(i64, i64, i64), Vec<u32>> = HashMap::with_capacity(n);
    let e2 = eps * eps;
    for i in 0..n {
        let p = m.positions[i];
        if !p.is_finite() {
            continue;
        }
        let c = ((p.x * inv).floor() as i64, (p.y * inv).floor() as i64, (p.z * inv).floor() as i64);
        let mut found = None;
        'outer: for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(l) = grid.get(&(c.0 + dx, c.1 + dy, c.2 + dz)) {
                        for &j in l {
                            if (m.positions[j as usize] - p).length_squared() <= e2 {
                                found = Some(j);
                                break 'outer;
                            }
                        }
                    }
                }
            }
        }
        match found {
            Some(j) => canon[i] = j,
            None => grid.entry(c).or_default().push(i as u32),
        }
    }
    canon
}

fn seg_tri(p: V3, q: V3, a: V3, b: V3, c: V3) -> bool {
    let d = q - p;
    let (e1, e2) = (b - a, c - a);
    let h = d.cross(e2);
    let det = e1.dot(h);
    let scale = e1.length() * e2.length() * d.length();
    if det.abs() <= 1e-9 * scale.max(1e-300) {
        return false;
    }
    let inv = 1.0 / det;
    let s = p - a;
    let u = s.dot(h) * inv;
    let eps = 1e-7;
    // Inclusive on the triangle's edges (a segment through a shared diagonal still counts),
    // strict along the segment (an endpoint resting on a surface does not).
    if u < -eps || u > 1.0 + eps {
        return false;
    }
    let qv = s.cross(e1);
    let v = d.dot(qv) * inv;
    if v < -eps || u + v > 1.0 + eps {
        return false;
    }
    let t = e2.dot(qv) * inv;
    t > eps && t < 1.0 - eps
}

/// Find pairs of faces whose triangles cross. Returns (face pairs, finished within budget).
pub fn self_intersections(m: &Mesh, canon: &[u32], budget: u64) -> (Vec<(u32, u32)>, bool) {
    let (tris, src) = m.triangulate();
    let nt = tris.len();
    let tri: Vec<[u32; 3]> = tris.iter().map(|t| [canon[t[0] as usize], canon[t[1] as usize], canon[t[2] as usize]]).collect();
    let p = |v: u32| m.positions[v as usize];
    let mut boxes: Vec<(V3, V3)> = Vec::with_capacity(nt);
    for t in &tri {
        let (a, b, c) = (p(t[0]), p(t[1]), p(t[2]));
        boxes.push((a.min(b).min(c), a.max(b).max(c)));
    }
    let Some((lo, hi)) = m.bbox() else { return (vec![], true) };
    let ext = hi - lo;
    let axis = if ext.x >= ext.y && ext.x >= ext.z { 0 } else if ext.y >= ext.z { 1 } else { 2 };
    let mut order: Vec<u32> = (0..nt as u32).collect();
    order.sort_unstable_by(|&a, &b| boxes[a as usize].0[axis].partial_cmp(&boxes[b as usize].0[axis]).unwrap_or(std::cmp::Ordering::Equal));
    let mut hits: HashSet<(u32, u32)> = HashSet::new();
    let mut work = 0u64;
    for i in 0..nt {
        let a = order[i] as usize;
        let (alo, ahi) = boxes[a];
        for &bj in &order[i + 1..] {
            let b = bj as usize;
            let (blo, bhi) = boxes[b];
            if blo[axis] > ahi[axis] {
                break;
            }
            work += 1;
            if work > budget {
                let mut v: Vec<_> = hits.into_iter().collect();
                v.sort_unstable();
                return (v, false);
            }
            if blo.x > ahi.x || bhi.x < alo.x || blo.y > ahi.y || bhi.y < alo.y || blo.z > ahi.z || bhi.z < alo.z {
                continue;
            }
            if src[a] == src[b] {
                continue;
            }
            let (ta, tb) = (tri[a], tri[b]);
            let shared: Vec<u32> = ta.iter().copied().filter(|v| tb.contains(v)).collect();
            if shared.len() >= 2 {
                continue;
            }
            let (a0, a1, a2) = (p(ta[0]), p(ta[1]), p(ta[2]));
            let (b0, b1, b2) = (p(tb[0]), p(tb[1]), p(tb[2]));
            let hit = if shared.len() == 1 {
                let s = shared[0];
                let oa: Vec<V3> = ta.iter().filter(|v| **v != s).map(|&v| p(v)).collect();
                let ob: Vec<V3> = tb.iter().filter(|v| **v != s).map(|&v| p(v)).collect();
                oa.len() == 2 && ob.len() == 2 && (seg_tri(oa[0], oa[1], b0, b1, b2) || seg_tri(ob[0], ob[1], a0, a1, a2))
            } else {
                seg_tri(a0, a1, b0, b1, b2) || seg_tri(a1, a2, b0, b1, b2) || seg_tri(a2, a0, b0, b1, b2)
                    || seg_tri(b0, b1, a0, a1, a2) || seg_tri(b1, b2, a0, a1, a2) || seg_tri(b2, b0, a0, a1, a2)
            };
            if hit {
                let (fa, fb) = (src[a].min(src[b]), src[a].max(src[b]));
                hits.insert((fa, fb));
            }
        }
    }
    let mut v: Vec<_> = hits.into_iter().collect();
    v.sort_unstable();
    (v, true)
}
