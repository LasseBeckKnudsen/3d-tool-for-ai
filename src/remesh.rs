//! Mesh optimisation beyond edge collapse: voxel remeshing (surface nets), vertex
//! clustering, triangle-to-quad pairing, and the scoring that lets an agent compare
//! candidates instead of guessing which method suits a mesh.

use crate::analysis;
use crate::bvh::{self, Bvh};
use crate::mesh::{Mesh, V3};
use crate::ops;
use serde_json::{json, Value};
use std::collections::HashMap;

/// Inside/outside samples on a regular grid of nodes.
pub struct Grid {
    pub n: [usize; 3],
    pub origin: V3,
    pub cell: f64,
    pub inside: Vec<bool>,
}

impl Grid {
    pub fn new(n: [usize; 3], origin: V3, cell: f64) -> Grid {
        Grid { n, origin, cell, inside: vec![false; n[0] * n[1] * n[2]] }
    }
    #[inline]
    pub fn idx(&self, i: usize, j: usize, k: usize) -> usize {
        (k * self.n[1] + j) * self.n[0] + i
    }
    pub fn node(&self, i: usize, j: usize, k: usize) -> V3 {
        self.origin + V3::new(i as f64, j as f64, k as f64) * self.cell
    }
}

/// Surface nets: one vertex per grid cell the surface passes through, one quad per grid
/// edge that crosses it. The outermost layer of nodes must be outside.
pub fn surface_nets(g: &Grid) -> Mesh {
    surface_nets_with(g, None)
}

/// Surface nets with an optional exact inside test, used to place each crossing by
/// bisection instead of at the middle of its grid edge.
pub fn surface_nets_with(g: &Grid, inside_at: Option<&dyn Fn(V3) -> bool>) -> Mesh {
    let fixed;
    let g = if has_checker(g) {
        fixed = fill_checkers(g);
        &fixed
    } else {
        g
    };
    let [nx, ny, nz] = g.n;
    let mut m = Mesh::new();
    if nx < 2 || ny < 2 || nz < 2 {
        return m;
    }
    let (cx, cy) = (nx - 1, ny - 1);
    let cell_id = |i: usize, j: usize, k: usize| (k * cy + j) * cx + i;
    let mut vert: HashMap<usize, u32> = HashMap::new();
    for k in 0..nz - 1 {
        for j in 0..ny - 1 {
            for i in 0..nx - 1 {
                let mut inside = 0;
                for c in 0..8 {
                    if g.inside[g.idx(i + (c & 1), j + ((c >> 1) & 1), k + (c >> 2))] {
                        inside += 1;
                    }
                }
                if inside == 0 || inside == 8 {
                    continue;
                }
                // Average of the midpoints of the cell edges that change sign.
                let (mut sum, mut cnt) = (V3::ZERO, 0.0);
                for c in 0..8usize {
                    for axis in 0..3 {
                        if (c >> axis) & 1 == 1 {
                            continue;
                        }
                        let d = c | (1 << axis);
                        let a = [i + (c & 1), j + ((c >> 1) & 1), k + (c >> 2)];
                        let b = [i + (d & 1), j + ((d >> 1) & 1), k + (d >> 2)];
                        let ia = g.inside[g.idx(a[0], a[1], a[2])];
                        if ia != g.inside[g.idx(b[0], b[1], b[2])] {
                            let (pa, pb) = (g.node(a[0], a[1], a[2]), g.node(b[0], b[1], b[2]));
                            let mut t = 0.5;
                            if let Some(f) = inside_at {
                                let (mut lo, mut hi) = (0.0, 1.0);
                                for _ in 0..7 {
                                    t = (lo + hi) * 0.5;
                                    if f(pa + (pb - pa) * t) == ia {
                                        lo = t;
                                    } else {
                                        hi = t;
                                    }
                                }
                                t = (lo + hi) * 0.5;
                            }
                            sum += pa + (pb - pa) * t;
                            cnt += 1.0;
                        }
                    }
                }
                vert.insert(cell_id(i, j, k), m.add_vert(sum / cnt));
            }
        }
    }
    for k in 0..nz {
        for j in 0..ny {
            for i in 0..nx {
                let a = g.inside[g.idx(i, j, k)];
                for axis in 0..3 {
                    let p = [i, j, k];
                    if p[axis] + 1 >= g.n[axis] {
                        continue;
                    }
                    let mut q = p;
                    q[axis] += 1;
                    let b = g.inside[g.idx(q[0], q[1], q[2])];
                    if a == b {
                        continue;
                    }
                    let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                    if p[u] == 0 || p[v] == 0 || p[u] + 1 >= g.n[u] || p[v] + 1 >= g.n[v] {
                        continue;
                    }
                    let mut quad = [0u32; 4];
                    let mut ok = true;
                    for (n, (du, dv)) in [(1usize, 1usize), (0, 1), (0, 0), (1, 0)].iter().enumerate() {
                        let mut c = p;
                        c[u] -= du;
                        c[v] -= dv;
                        match vert.get(&cell_id(c[0], c[1], c[2])) {
                            Some(id) => quad[n] = *id,
                            None => ok = false,
                        }
                    }
                    if !ok {
                        continue;
                    }
                    if !a {
                        quad.reverse();
                    }
                    m.push_face(&quad);
                }
            }
        }
    }
    m
}

/// Grid faces whose corners alternate inside/outside make four quads meet on one edge.
fn checker_faces(g: &Grid, mut hit: impl FnMut([usize; 4])) {
    let [nx, ny, nz] = g.n;
    for k in 0..nz {
        for j in 0..ny {
            for i in 0..nx {
                for axis in 0..3 {
                    let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                    let p = [i, j, k];
                    if p[u] + 1 >= g.n[u] || p[v] + 1 >= g.n[v] {
                        continue;
                    }
                    let at = |du: usize, dv: usize| {
                        let mut q = p;
                        q[u] += du;
                        q[v] += dv;
                        g.idx(q[0], q[1], q[2])
                    };
                    let c = [at(0, 0), at(1, 0), at(1, 1), at(0, 1)];
                    if g.inside[c[0]] == g.inside[c[2]] && g.inside[c[1]] == g.inside[c[3]] && g.inside[c[0]] != g.inside[c[1]] {
                        hit(c);
                    }
                }
            }
        }
    }
}

fn has_checker(g: &Grid) -> bool {
    let mut any = false;
    checker_faces(g, |_| any = true);
    any
}

/// Fill the pinched spots so the extracted surface has no edge shared by four faces.
fn fill_checkers(g: &Grid) -> Grid {
    let mut out = Grid { n: g.n, origin: g.origin, cell: g.cell, inside: g.inside.clone() };
    for _ in 0..12 {
        let mut fill: Vec<usize> = Vec::new();
        checker_faces(&out, |c| fill.extend_from_slice(&c));
        if fill.is_empty() {
            break;
        }
        for i in fill {
            out.inside[i] = true;
        }
    }
    out
}

/// Rebuild a closed mesh as an even, all-quad shell at a chosen resolution.
/// Fuses overlapping shells and removes internal faces and self-intersections.
pub fn voxel_remesh(m: &Mesh, resolution: usize, smooth: u32) -> Mesh {
    let Some((lo, hi)) = m.bbox() else { return Mesh::new() };
    let ext = hi - lo;
    let cell = (ext.max_element() / resolution.max(2) as f64).max(1e-12);
    let pad = 2.0;
    let origin = lo - V3::splat(cell * pad);
    let n = [(ext.x / cell).ceil() as usize + 5, (ext.y / cell).ceil() as usize + 5, (ext.z / cell).ceil() as usize + 5];
    let mut g = Grid::new(n, origin, cell);
    let bvh = Bvh::build(m);
    // Winding number along X for every row of nodes. The tiny offset keeps rays off
    // vertices and edges, where one crossing would be counted twice.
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
    let mut out = surface_nets(&g);
    // Pull the vertices onto the original surface, then relax them along it.
    let snap = |out: &mut Mesh| {
        for p in &mut out.positions {
            if let Some(h) = bvh.closest(*p) {
                if h.dist < cell * 1.8 {
                    *p = h.point;
                }
            }
        }
    };
    snap(&mut out);
    for _ in 0..smooth {
        ops::smooth(&mut out, 1, 0.5, false);
        snap(&mut out);
    }
    out
}

/// Merge all vertices that fall in the same grid cell. Fast and crude: good for distant
/// level-of-detail meshes, but it can pinch thin parts together.
pub fn cluster(m: &Mesh, cell: f64) -> Mesh {
    let Some((lo, _)) = m.bbox() else { return Mesh::new() };
    let cell = cell.max(1e-12);
    let mut ids: HashMap<[i64; 3], u32> = HashMap::new();
    let mut sums: Vec<(V3, f64)> = Vec::new();
    let mut map = Vec::with_capacity(m.num_verts());
    for p in &m.positions {
        let q = (*p - lo) / cell;
        let key = [q.x.floor() as i64, q.y.floor() as i64, q.z.floor() as i64];
        let id = *ids.entry(key).or_insert_with(|| {
            sums.push((V3::ZERO, 0.0));
            sums.len() as u32 - 1
        });
        sums[id as usize].0 += *p;
        sums[id as usize].1 += 1.0;
        map.push(id);
    }
    let mut out = Mesh::with_positions(sums.iter().map(|(s, c)| *s / c.max(1.0)).collect());
    let (tris, _) = m.triangulate();
    let mut seen: std::collections::HashSet<[u32; 3]> = Default::default();
    for t in tris {
        let f = [map[t[0] as usize], map[t[1] as usize], map[t[2] as usize]];
        if f[0] == f[1] || f[1] == f[2] || f[0] == f[2] {
            continue;
        }
        let mut key = f;
        key.sort_unstable();
        if seen.insert(key) {
            out.push_face(&f);
        }
    }
    out.compact();
    out
}

/// Pair neighbouring triangles into quads where the pair is flat enough and well shaped.
/// Returns the new mesh and the number of quads made.
pub fn tris_to_quads(m: &Mesh, max_angle_deg: f64) -> (Mesh, usize) {
    let nf = m.num_faces();
    let edges = m.edges();
    let cos = max_angle_deg.to_radians().cos();
    let normals: Vec<V3> = (0..nf).map(|f| m.face_normal(f)).collect();
    let mut cands: Vec<(f64, u32, u32, [u32; 4])> = Vec::new();
    for e in edges.iter() {
        if e.len() != 2 || e[0].fwd == e[1].fwd {
            continue;
        }
        let (f, g) = (e[0].face as usize, e[1].face as usize);
        if m.face(f).len() != 3 || m.face(g).len() != 3 {
            continue;
        }
        let flat = normals[f].dot(normals[g]);
        if flat < cos {
            continue;
        }
        // Walk the edge the way face f does: (u, v), with the third corners pa and pb.
        let (u, v) = if e[0].fwd { (e[0].a, e[0].b) } else { (e[0].b, e[0].a) };
        let third = |face: usize| m.face(face).iter().copied().find(|x| *x != u && *x != v);
        let (Some(pa), Some(pb)) = (third(f), third(g)) else { continue };
        if pa == pb {
            continue;
        }
        let quad = [pa, u, pb, v];
        let p: Vec<V3> = quad.iter().map(|&i| m.positions[i as usize]).collect();
        let n = (normals[f] + normals[g]).normalize_or_zero();
        let (mut convex, mut worst) = (true, 0.0f64);
        for i in 0..4 {
            let (a, b, c) = (p[(i + 3) % 4], p[i], p[(i + 1) % 4]);
            let (d1, d2) = ((a - b).normalize_or_zero(), (c - b).normalize_or_zero());
            if (c - b).cross(a - b).dot(n) <= 1e-14 {
                convex = false;
            }
            worst = worst.max(d1.dot(d2).abs());
        }
        if !convex || worst > 0.94 {
            continue;
        }
        cands.push((flat * 2.0 - worst, f as u32, g as u32, quad));
    }
    cands.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut used = vec![false; nf];
    let mut quad_of: HashMap<u32, [u32; 4]> = HashMap::new();
    for (_, f, g, q) in cands {
        if !used[f as usize] && !used[g as usize] {
            used[f as usize] = true;
            used[g as usize] = true;
            quad_of.insert(f, q);
        }
    }
    let mut out = Mesh::with_positions(m.positions.clone());
    for f in 0..nf {
        if let Some(q) = quad_of.get(&(f as u32)) {
            out.push_face(q);
        } else if !used[f] {
            out.push_face(m.face(f));
        }
    }
    (out, quad_of.len())
}

pub const METHODS: &[(&str, &str)] = &[
    ("collapse", "Quadric edge collapse. The best general choice: follows the shape closely and keeps the mesh closed."),
    ("planar", "Merge flat regions into single polygons. Lossless: removes only vertices that carry no shape. May not reach the target."),
    ("cluster", "Merge vertices on a grid. Fastest, lowest quality; can pinch thin parts. For distant level-of-detail meshes."),
    ("voxel", "Rebuild the surface as an even quad shell. Fuses overlapping parts and removes hidden interior faces; rounds sharp edges."),
];

/// Run one optimisation method toward a triangle target.
pub fn run_method(m: &Mesh, method: &str, target: usize) -> Result<Mesh, String> {
    let tris = m.num_triangles();
    match method {
        "collapse" => Ok(if target < tris { ops::decimate(m, target.max(4)) } else { m.clone() }),
        "planar" => Ok(ops::merge_coplanar(m, 1.0)),
        "cluster" => {
            let diag = m.diag();
            if diag <= 0.0 {
                return Err("the mesh has no size".into());
            }
            // Bisect the cell size until the triangle count lands at the target.
            let (mut lo, mut hi) = (diag * 1e-4, diag * 0.5);
            let mut best = cluster(m, lo);
            for _ in 0..14 {
                let mid = (lo * hi).sqrt();
                let c = cluster(m, mid);
                if c.num_triangles() > target {
                    lo = mid;
                } else {
                    hi = mid;
                    best = c;
                }
            }
            if best.num_triangles() > target {
                best = cluster(m, hi);
            }
            Ok(best)
        }
        "voxel" => {
            let mut res = 24usize;
            let mut out = voxel_remesh(m, res, 1);
            for _ in 0..3 {
                let t = out.num_triangles().max(1);
                if (t as f64 / target.max(1) as f64 - 1.0).abs() < 0.12 {
                    break;
                }
                let next = ((res as f64) * (target as f64 / t as f64).sqrt()).round().clamp(4.0, 220.0) as usize;
                if next == res {
                    break;
                }
                res = next;
                out = voxel_remesh(m, res, 1);
            }
            if out.num_faces() == 0 {
                return Err("voxel remeshing needs a closed mesh; this one has no enclosed volume".into());
            }
            Ok(out)
        }
        other => Err(format!("unknown method '{other}'. Methods: {}", METHODS.iter().map(|m| m.0).collect::<Vec<_>>().join(", "))),
    }
}

fn r6(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

/// How far two surfaces are apart and how their basic numbers differ.
pub fn compare(a: &Mesh, a_bvh: &Bvh, b: &Mesh, samples: usize) -> Value {
    let b_bvh = Bvh::build(b);
    let (max_ab, mean_ab) = bvh::deviation(a, &b_bvh, samples);
    let (max_ba, mean_ba) = bvh::deviation(b, a_bvh, samples);
    let diag = a.diag().max(1e-300);
    let (va, vb) = (a.signed_volume().abs(), b.signed_volume().abs());
    let (max_d, mean_d) = (max_ab.max(max_ba), (mean_ab + mean_ba) * 0.5);
    let lopsided = max_ab > 4.0 * max_ba.max(diag * 1e-4);
    let mut v = json!({
        "max_deviation": r6(max_d),
        "mean_deviation": r6(mean_d),
        "max_deviation_percent_of_size": r6(max_d / diag * 100.0),
        "mean_deviation_percent_of_size": r6(mean_d / diag * 100.0),
        "area_change_percent": r6((b.surface_area() / a.surface_area().max(1e-300) - 1.0) * 100.0),
    });
    v["max_deviation_by_direction"] = json!({"original_to_result": r6(max_ab), "result_to_original": r6(max_ba)});
    if lopsided {
        v["note"] = json!("every part of the result lies close to the original, but parts of the original have no counterpart in the result: surface was removed (typically hidden interior faces or small features). If only interior faces went, the visible shape is unchanged");
    }
    if va > 1e-300 {
        v["volume_change_percent"] = json!(r6((vb / va - 1.0) * 100.0));
    }
    if let (Some((alo, ahi)), Some((blo, bhi))) = (a.bbox(), b.bbox()) {
        v["size_change"] = analysis::v3json((bhi - blo) - (ahi - alo));
    }
    v
}

/// Score one candidate against the original.
pub fn evaluate(orig: &Mesh, orig_bvh: &Bvh, cand: &Mesh) -> Value {
    let rep = analysis::analyze(cand, &analysis::Options { self_intersections: cand.num_triangles() <= 30_000, max_samples: 0 });
    let mut v = compare(orig, orig_bvh, cand, 3000);
    v["triangles"] = json!(cand.num_triangles());
    v["faces"] = json!(cand.num_faces());
    v["vertices"] = json!(cand.num_verts());
    v["quads"] = json!(rep.quads);
    v["watertight"] = json!(rep.watertight);
    let issues: Vec<String> = rep.issues.iter().filter(|i| i.severity != "info").map(|i| format!("{}:{}", i.code, i.count)).collect();
    v["issues"] = json!(issues);
    v["errors"] = json!(rep.errors());
    v
}
