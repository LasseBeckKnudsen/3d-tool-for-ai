//! Bounding volume hierarchy over a mesh's triangles: closest-point and ray queries.
//! Used for wall thickness, surface deviation, tag transfer and distance checks.

use crate::mesh::{Mesh, V3};

struct Node {
    lo: V3,
    hi: V3,
    /// Leaf: `start..start+count` into `order`. Inner: children at `left` and `left + 1`.
    left: u32,
    start: u32,
    count: u32,
}

pub struct Bvh {
    nodes: Vec<Node>,
    order: Vec<u32>,
    pub tris: Vec<[V3; 3]>,
    /// Source face of every triangle.
    pub face: Vec<u32>,
}

pub struct Hit {
    pub dist: f64,
    pub point: V3,
    pub tri: u32,
}

pub fn closest_on_triangle(p: V3, t: &[V3; 3]) -> V3 {
    let (a, b, c) = (t[0], t[1], t[2]);
    let (ab, ac, ap) = (b - a, c - a, p - a);
    let (d1, d2) = (ab.dot(ap), ac.dot(ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = p - b;
    let (d3, d4) = (ab.dot(bp), ac.dot(bp));
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return a + ab * (d1 / (d1 - d3));
    }
    let cp = p - c;
    let (d5, d6) = (ab.dot(cp), ac.dot(cp));
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return a + ac * (d2 / (d2 - d6));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        return b + (c - b) * ((d4 - d3) / ((d4 - d3) + (d5 - d6)));
    }
    let denom = va + vb + vc;
    if denom.abs() < 1e-300 {
        return a;
    }
    a + ab * (vb / denom) + ac * (vc / denom)
}

fn box_dist2(p: V3, lo: V3, hi: V3) -> f64 {
    let d = (lo - p).max(p - hi).max(V3::ZERO);
    d.length_squared()
}

impl Bvh {
    pub fn build(m: &Mesh) -> Bvh {
        let (tri_idx, face) = m.triangulate();
        let tris: Vec<[V3; 3]> = tri_idx.iter().map(|t| [m.positions[t[0] as usize], m.positions[t[1] as usize], m.positions[t[2] as usize]]).collect();
        let cent: Vec<V3> = tris.iter().map(|t| (t[0] + t[1] + t[2]) / 3.0).collect();
        let mut bvh = Bvh { nodes: Vec::new(), order: (0..tris.len() as u32).collect(), tris, face };
        if !bvh.tris.is_empty() {
            bvh.nodes.push(Node { lo: V3::ZERO, hi: V3::ZERO, left: 0, start: 0, count: bvh.tris.len() as u32 });
            let mut stack = vec![0usize];
            while let Some(ni) = stack.pop() {
                let (start, count) = (bvh.nodes[ni].start as usize, bvh.nodes[ni].count as usize);
                let (mut lo, mut hi) = (V3::splat(f64::INFINITY), V3::splat(f64::NEG_INFINITY));
                let (mut clo, mut chi) = (lo, hi);
                for &i in &bvh.order[start..start + count] {
                    for p in &bvh.tris[i as usize] {
                        lo = lo.min(*p);
                        hi = hi.max(*p);
                    }
                    clo = clo.min(cent[i as usize]);
                    chi = chi.max(cent[i as usize]);
                }
                bvh.nodes[ni].lo = lo;
                bvh.nodes[ni].hi = hi;
                if count <= 4 {
                    continue;
                }
                let ext = chi - clo;
                let axis = if ext.x >= ext.y && ext.x >= ext.z { 0 } else if ext.y >= ext.z { 1 } else { 2 };
                let mid = count / 2;
                bvh.order[start..start + count].select_nth_unstable_by(mid, |a, b| {
                    cent[*a as usize][axis].partial_cmp(&cent[*b as usize][axis]).unwrap_or(std::cmp::Ordering::Equal)
                });
                let left = bvh.nodes.len();
                bvh.nodes.push(Node { lo, hi, left: 0, start: start as u32, count: mid as u32 });
                bvh.nodes.push(Node { lo, hi, left: 0, start: (start + mid) as u32, count: (count - mid) as u32 });
                bvh.nodes[ni].left = left as u32;
                bvh.nodes[ni].count = 0;
                stack.push(left);
                stack.push(left + 1);
            }
        }
        bvh
    }

    pub fn is_empty(&self) -> bool {
        self.tris.is_empty()
    }

    /// Closest point on the surface to `p`.
    pub fn closest(&self, p: V3) -> Option<Hit> {
        if self.nodes.is_empty() {
            return None;
        }
        let mut best = Hit { dist: f64::INFINITY, point: p, tri: 0 };
        let mut best2 = f64::INFINITY;
        let mut stack = vec![0u32];
        while let Some(ni) = stack.pop() {
            let n = &self.nodes[ni as usize];
            if box_dist2(p, n.lo, n.hi) >= best2 {
                continue;
            }
            if n.count > 0 {
                for &i in &self.order[n.start as usize..(n.start + n.count) as usize] {
                    let q = closest_on_triangle(p, &self.tris[i as usize]);
                    let d2 = (q - p).length_squared();
                    if d2 < best2 {
                        best2 = d2;
                        best = Hit { dist: 0.0, point: q, tri: i };
                    }
                }
            } else {
                let (l, r) = (n.left, n.left + 1);
                let (dl, dr) = (box_dist2(p, self.nodes[l as usize].lo, self.nodes[l as usize].hi), box_dist2(p, self.nodes[r as usize].lo, self.nodes[r as usize].hi));
                // Visit the nearer child first (pushed last).
                if dl < dr {
                    stack.push(r);
                    stack.push(l);
                } else {
                    stack.push(l);
                    stack.push(r);
                }
            }
        }
        best.dist = best2.sqrt();
        Some(best)
    }

    /// First triangle hit by the ray `origin + t * dir` with `t > t_min`. Returns (t, triangle).
    pub fn ray(&self, origin: V3, dir: V3, t_min: f64) -> Option<(f64, u32)> {
        if self.nodes.is_empty() {
            return None;
        }
        let inv = V3::new(1.0 / dir.x, 1.0 / dir.y, 1.0 / dir.z);
        let mut best: Option<(f64, u32)> = None;
        let mut stack = vec![0u32];
        while let Some(ni) = stack.pop() {
            let n = &self.nodes[ni as usize];
            let t1 = (n.lo - origin) * inv;
            let t2 = (n.hi - origin) * inv;
            let near = t1.min(t2).max_element().max(t_min);
            let far = t1.max(t2).min_element().min(best.map_or(f64::INFINITY, |b| b.0));
            if !(near <= far) {
                continue;
            }
            if n.count > 0 {
                for &i in &self.order[n.start as usize..(n.start + n.count) as usize] {
                    let t = &self.tris[i as usize];
                    let (e1, e2) = (t[1] - t[0], t[2] - t[0]);
                    let h = dir.cross(e2);
                    let det = e1.dot(h);
                    if det.abs() < 1e-300 {
                        continue;
                    }
                    let f = 1.0 / det;
                    let s = origin - t[0];
                    let u = f * s.dot(h);
                    if !(-1e-9..=1.0 + 1e-9).contains(&u) {
                        continue;
                    }
                    let q = s.cross(e1);
                    let v = f * dir.dot(q);
                    if v < -1e-9 || u + v > 1.0 + 1e-9 {
                        continue;
                    }
                    let tt = f * e2.dot(q);
                    if tt > t_min && best.map_or(true, |b| tt < b.0) {
                        best = Some((tt, i));
                    }
                }
            } else {
                stack.push(n.left);
                stack.push(n.left + 1);
            }
        }
        best
    }

    /// Every crossing of the ray with the surface as (t, entering), sorted by t.
    /// `entering` is true when the ray passes from the front of a triangle to its back.
    pub fn ray_all(&self, origin: V3, dir: V3) -> Vec<(f64, bool)> {
        let mut out = Vec::new();
        if self.nodes.is_empty() {
            return out;
        }
        let inv = V3::new(1.0 / dir.x, 1.0 / dir.y, 1.0 / dir.z);
        let mut stack = vec![0u32];
        while let Some(ni) = stack.pop() {
            let n = &self.nodes[ni as usize];
            let t1 = (n.lo - origin) * inv;
            let t2 = (n.hi - origin) * inv;
            let near = t1.min(t2).max_element();
            let far = t1.max(t2).min_element();
            if !(near <= far) {
                continue;
            }
            if n.count > 0 {
                for &i in &self.order[n.start as usize..(n.start + n.count) as usize] {
                    let t = &self.tris[i as usize];
                    let (e1, e2) = (t[1] - t[0], t[2] - t[0]);
                    let h = dir.cross(e2);
                    let det = e1.dot(h);
                    if det.abs() < 1e-300 {
                        continue;
                    }
                    let f = 1.0 / det;
                    let s = origin - t[0];
                    let u = f * s.dot(h);
                    if !(0.0..=1.0).contains(&u) {
                        continue;
                    }
                    let q = s.cross(e1);
                    let v = f * dir.dot(q);
                    if v < 0.0 || u + v > 1.0 {
                        continue;
                    }
                    out.push((f * e2.dot(q), det > 0.0));
                }
            } else {
                stack.push(n.left);
                stack.push(n.left + 1);
            }
        }
        out.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        out
    }

    pub fn tri_normal(&self, i: u32) -> V3 {
        let t = &self.tris[i as usize];
        (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero()
    }
}

/// Deterministic sample points spread over a mesh's surface (area-weighted).
pub fn surface_samples(m: &Mesh, count: usize) -> Vec<V3> {
    let (tris, _) = m.triangulate();
    let areas: Vec<f64> = tris
        .iter()
        .map(|t| (m.positions[t[1] as usize] - m.positions[t[0] as usize]).cross(m.positions[t[2] as usize] - m.positions[t[0] as usize]).length() * 0.5)
        .collect();
    let total: f64 = areas.iter().sum();
    let mut out = Vec::with_capacity(count + m.num_verts());
    if total <= 0.0 {
        return out;
    }
    let mut state = 0x9E3779B97F4A7C15u64;
    let mut rnd = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1u64 << 53) as f64
    };
    let mut carry = 0.0;
    for (t, a) in tris.iter().zip(&areas) {
        carry += a / total * count as f64;
        while carry >= 1.0 {
            carry -= 1.0;
            let (mut u, mut v) = (rnd(), rnd());
            if u + v > 1.0 {
                u = 1.0 - u;
                v = 1.0 - v;
            }
            let (a, b, c) = (m.positions[t[0] as usize], m.positions[t[1] as usize], m.positions[t[2] as usize]);
            out.push(a + (b - a) * u + (c - a) * v);
        }
    }
    out
}

/// One-sided surface deviation from `from` to the surface in `to`: (max, mean).
/// Samples vertices plus area-weighted surface points.
pub fn deviation(from: &Mesh, to: &Bvh, samples: usize) -> (f64, f64) {
    let mut pts = surface_samples(from, samples);
    let step = (from.num_verts() / 20_000).max(1);
    pts.extend(from.positions.iter().step_by(step).copied());
    let (mut max, mut sum, mut n) = (0.0f64, 0.0f64, 0usize);
    for p in pts {
        if let Some(h) = to.closest(p) {
            max = max.max(h.dist);
            sum += h.dist;
            n += 1;
        }
    }
    (max, if n > 0 { sum / n as f64 } else { 0.0 })
}

/// Thinnest wall of a closed mesh: from each face centre, cast a ray inward and measure
/// the distance to the opposite surface. Returns (minimum, face id, location).
pub fn min_thickness(m: &Mesh, bvh: &Bvh, max_faces: usize) -> Option<(f64, u32, V3)> {
    let nf = m.num_faces();
    let step = (nf / max_faces.max(1)).max(1);
    let eps = m.diag() * 1e-7;
    let mut best: Option<(f64, u32, V3)> = None;
    for f in (0..nf).step_by(step) {
        // Start on one triangle of the face: a bent quad's centroid can lie off its own surface.
        let fv = m.face(f);
        let (p0, p1, p2) = (m.positions[fv[0] as usize], m.positions[fv[1] as usize], m.positions[fv[2] as usize]);
        let n = (p1 - p0).cross(p2 - p0).normalize_or_zero();
        if n == V3::ZERO {
            continue;
        }
        let c = (p0 + p1 + p2) / 3.0;
        let eps = eps.max((p1 - p0).length() * 1e-4);
        if let Some((t, _)) = bvh.ray(c - n * eps, -n, eps) {
            if best.map_or(true, |b| t < b.0) {
                best = Some((t, f as u32, c));
            }
        }
    }
    best
}
