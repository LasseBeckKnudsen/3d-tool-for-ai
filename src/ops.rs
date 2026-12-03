//! Mesh operators. Each takes a mesh (and usually a per-face selection mask) and
//! returns a new mesh or edits in place. None of them depend on hidden state.

use crate::mesh::{face_components, Mesh, V3};
use std::collections::{BinaryHeap, HashMap, HashSet};

// ---------------------------------------------------------------- weld / cleanup

/// Merge vertices closer than `dist`. Faces that collapse are dropped. Returns removed vertex count.
pub fn weld(m: &mut Mesh, dist: f64) -> usize {
    let n = m.num_verts();
    let mut remap: Vec<u32> = (0..n as u32).collect();
    if dist <= 0.0 {
        let mut seen: HashMap<[u64; 3], u32> = HashMap::with_capacity(n);
        for (i, p) in m.positions.iter().enumerate() {
            let key = [(p.x + 0.0).to_bits(), (p.y + 0.0).to_bits(), (p.z + 0.0).to_bits()];
            remap[i] = *seen.entry(key).or_insert(i as u32);
        }
    } else {
        let inv = 1.0 / dist;
        let cell = |p: V3| ((p.x * inv).floor() as i64, (p.y * inv).floor() as i64, (p.z * inv).floor() as i64);
        let mut grid: HashMap<(i64, i64, i64), Vec<u32>> = HashMap::with_capacity(n);
        let d2 = dist * dist;
        for i in 0..n {
            let p = m.positions[i];
            if !p.is_finite() {
                continue;
            }
            let c = cell(p);
            let mut found = None;
            'search: for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        if let Some(list) = grid.get(&(c.0 + dx, c.1 + dy, c.2 + dz)) {
                            for &j in list {
                                if (m.positions[j as usize] - p).length_squared() <= d2 {
                                    found = Some(j);
                                    break 'search;
                                }
                            }
                        }
                    }
                }
            }
            match found {
                Some(j) => remap[i] = j,
                None => grid.entry(c).or_default().push(i as u32),
            }
        }
    }
    let mut out = Mesh::with_positions(std::mem::take(&mut m.positions));
    let mut buf: Vec<u32> = Vec::new();
    for f in 0..m.num_faces() {
        buf.clear();
        for &v in m.face(f) {
            let r = remap[v as usize];
            if buf.last() != Some(&r) {
                buf.push(r);
            }
        }
        while buf.len() > 1 && buf[0] == buf[buf.len() - 1] {
            buf.pop();
        }
        if buf.len() >= 3 {
            out.push_face(&buf);
        }
    }
    *m = out;
    let before = m.num_verts();
    m.compact();
    before - m.num_verts()
}

/// Remove zero-area faces, duplicate faces and unused vertices. Returns (faces removed, verts removed).
pub fn cleanup(m: &mut Mesh, area_eps: f64) -> (usize, usize) {
    let nf = m.num_faces();
    let mut seen: HashSet<Vec<u32>> = HashSet::new();
    let keep: Vec<bool> = (0..nf)
        .map(|f| {
            let vs = m.face(f);
            let distinct: HashSet<u32> = vs.iter().copied().collect();
            if distinct.len() < 3 || distinct.len() != vs.len() || m.face_area(f) <= area_eps {
                return false;
            }
            let mut key: Vec<u32> = vs.to_vec();
            key.sort_unstable();
            seen.insert(key)
        })
        .collect();
    m.retain_faces(|f| keep[f]);
    let nv = m.num_verts();
    m.compact();
    (nf - m.num_faces(), nv - m.num_verts())
}

// ---------------------------------------------------------------- extrude / inset

pub enum ExtrudeDir {
    /// Move along the selection's vertex normals by this distance.
    Normal(f64),
    /// Move by this exact vector.
    Vector(V3),
}

pub struct ExtrudeResult {
    pub moved_faces: Vec<u32>,
    pub side_faces: Vec<u32>,
}

/// Extrude the selected faces as connected regions (or each face on its own).
pub fn extrude(m: &mut Mesh, sel: &[bool], dir: ExtrudeDir, individual: bool, keep_original: bool) -> ExtrudeResult {
    let nf = m.num_faces();
    let mut out = Mesh::with_positions(m.positions.clone());
    let mut side_faces = Vec::new();
    let mut moved = Vec::new();
    let mut walls: Vec<[u32; 4]> = Vec::new();
    let mut caps: Vec<Vec<u32>> = Vec::new();

    if individual {
        for f in 0..nf {
            let vs = m.face(f).to_vec();
            if !sel[f] {
                out.push_face(&vs);
                continue;
            }
            let d = match dir {
                ExtrudeDir::Normal(dist) => m.face_normal(f) * dist,
                ExtrudeDir::Vector(v) => v,
            };
            let new: Vec<u32> = vs.iter().map(|&v| out.add_vert(m.positions[v as usize] + d)).collect();
            out.push_face(&new);
            moved.push(f as u32);
            for i in 0..vs.len() {
                let j = (i + 1) % vs.len();
                walls.push([vs[i], vs[j], new[j], new[i]]);
            }
            if keep_original {
                let mut c = vs.clone();
                c.reverse();
                caps.push(c);
            }
        }
    } else {
        // Per-vertex direction from the selected faces only.
        let mut vdir: HashMap<u32, V3> = HashMap::new();
        for f in 0..nf {
            if sel[f] {
                let n = m.face_normal(f);
                for &v in m.face(f) {
                    *vdir.entry(v).or_insert(V3::ZERO) += n;
                }
            }
        }
        let edges = m.edges();
        // Region boundary: edges used by exactly one selected face.
        let mut boundary: HashSet<(u32, u32)> = HashSet::new();
        for e in edges.iter() {
            if e.iter().filter(|u| sel[u.face as usize]).count() == 1 {
                boundary.insert((e[0].a, e[0].b));
            }
        }
        let mut newv: HashMap<u32, u32> = HashMap::new();
        for f in 0..nf {
            let vs = m.face(f).to_vec();
            if !sel[f] {
                out.push_face(&vs);
                continue;
            }
            let new: Vec<u32> = vs
                .iter()
                .map(|&v| {
                    *newv.entry(v).or_insert_with(|| {
                        let d = match dir {
                            ExtrudeDir::Normal(dist) => vdir[&v].normalize_or_zero() * dist,
                            ExtrudeDir::Vector(vec) => vec,
                        };
                        out.add_vert(m.positions[v as usize] + d)
                    })
                })
                .collect();
            out.push_face(&new);
            moved.push(f as u32);
            for i in 0..vs.len() {
                let j = (i + 1) % vs.len();
                let key = (vs[i].min(vs[j]), vs[i].max(vs[j]));
                if boundary.contains(&key) {
                    walls.push([vs[i], vs[j], new[j], new[i]]);
                }
            }
            if keep_original {
                let mut c = vs.clone();
                c.reverse();
                caps.push(c);
            }
        }
    }
    for w in walls {
        side_faces.push(out.num_faces() as u32);
        out.push_face(&w);
    }
    for c in caps {
        out.push_face(&c);
    }
    out.compact();
    *m = out;
    ExtrudeResult { moved_faces: moved, side_faces }
}

/// Inset each selected face on its own: shrink it by `thickness` inside its plane and
/// optionally move the inner face along the normal by `depth` (negative recesses).
/// Returns the ids of the new rim faces.
pub fn inset(m: &mut Mesh, sel: &[bool], thickness: f64, depth: f64) -> Vec<u32> {
    let nf = m.num_faces();
    let mut out = Mesh::with_positions(m.positions.clone());
    let mut rims: Vec<[u32; 4]> = Vec::new();
    for f in 0..nf {
        let vs = m.face(f).to_vec();
        if !sel[f] {
            out.push_face(&vs);
            continue;
        }
        let nrm = m.face_normal(f);
        let k = vs.len();
        let mut inner = Vec::with_capacity(k);
        for i in 0..k {
            let p = m.positions[vs[i] as usize];
            let pp = m.positions[vs[(i + k - 1) % k] as usize];
            let pn = m.positions[vs[(i + 1) % k] as usize];
            let n_prev = nrm.cross((p - pp).normalize_or_zero());
            let n_next = nrm.cross((pn - p).normalize_or_zero());
            let denom = (1.0 + n_prev.dot(n_next)).max(0.2);
            let off = (n_prev + n_next) * (thickness / denom);
            inner.push(out.add_vert(p + off + nrm * depth));
        }
        out.push_face(&inner);
        for i in 0..k {
            let j = (i + 1) % k;
            rims.push([vs[i], vs[j], inner[j], inner[i]]);
        }
    }
    let mut ids = Vec::new();
    for r in rims {
        ids.push(out.num_faces() as u32);
        out.push_face(&r);
    }
    *m = out;
    ids
}

// ---------------------------------------------------------------- subdivision

/// Subdivide every face into quads. `smooth` applies Catmull-Clark positions;
/// otherwise the shape is kept and only the density changes.
pub fn subdivide(m: &Mesh, smooth: bool) -> Mesh {
    let edges = m.edges();
    let emap = edges.index_map();
    let (nv, ne, nf) = (m.num_verts(), edges.len(), m.num_faces());
    let face_pts: Vec<V3> = (0..nf).map(|f| m.face_centroid(f)).collect();
    let mut edge_pts: Vec<V3> = Vec::with_capacity(ne);
    let mut edge_mid: Vec<V3> = Vec::with_capacity(ne);
    for e in edges.iter() {
        let mid = (m.positions[e[0].a as usize] + m.positions[e[0].b as usize]) * 0.5;
        edge_mid.push(mid);
        if smooth && e.len() == 2 {
            edge_pts.push((mid * 2.0 + face_pts[e[0].face as usize] + face_pts[e[1].face as usize]) * 0.25);
        } else {
            edge_pts.push(mid);
        }
    }
    let mut pos = Vec::with_capacity(nv + ne + nf);
    if smooth {
        let mut f_sum = vec![V3::ZERO; nv];
        let mut f_cnt = vec![0u32; nv];
        for f in 0..nf {
            for &v in m.face(f) {
                f_sum[v as usize] += face_pts[f];
                f_cnt[v as usize] += 1;
            }
        }
        let mut e_sum = vec![V3::ZERO; nv];
        let mut e_cnt = vec![0u32; nv];
        let mut b_sum = vec![V3::ZERO; nv];
        let mut b_cnt = vec![0u32; nv];
        let mut irregular = vec![false; nv];
        for (i, e) in edges.iter().enumerate() {
            for v in [e[0].a, e[0].b] {
                e_sum[v as usize] += edge_mid[i];
                e_cnt[v as usize] += 1;
                if e.len() == 1 {
                    b_sum[v as usize] += edge_mid[i];
                    b_cnt[v as usize] += 1;
                } else if e.len() > 2 {
                    irregular[v as usize] = true;
                }
            }
        }
        for v in 0..nv {
            let p = m.positions[v];
            let np = if irregular[v] || e_cnt[v] == 0 {
                p
            } else if b_cnt[v] > 0 {
                if b_cnt[v] == 2 { p * 0.5 + b_sum[v] * 0.25 } else { p }
            } else {
                let n = e_cnt[v] as f64;
                let fa = f_sum[v] / f_cnt[v].max(1) as f64;
                let ra = e_sum[v] / n;
                (fa + ra * 2.0 + p * (n - 3.0)) / n
            };
            pos.push(np);
        }
    } else {
        pos.extend_from_slice(&m.positions);
    }
    pos.extend_from_slice(&edge_pts);
    pos.extend_from_slice(&face_pts);
    let mut out = Mesh::with_positions(pos);
    for f in 0..nf {
        let vs = m.face(f);
        let k = vs.len();
        let fp = (nv + ne + f) as u32;
        let eid = |a: u32, b: u32| nv as u32 + emap[&(a.min(b), a.max(b))];
        for i in 0..k {
            let prev = vs[(i + k - 1) % k];
            let next = vs[(i + 1) % k];
            if vs[i] == prev || vs[i] == next {
                continue;
            }
            out.push_face(&[vs[i], eid(vs[i], next), fp, eid(prev, vs[i])]);
        }
    }
    out
}

pub fn triangulated(m: &Mesh) -> Mesh {
    let (tris, _) = m.triangulate();
    Mesh::from_faces(m.positions.clone(), &tris)
}

// ---------------------------------------------------------------- normals

/// Make winding consistent across each connected patch, then point every patch outward.
/// Returns the number of faces that were flipped.
pub fn recalc_normals(m: &mut Mesh) -> usize {
    let nf = m.num_faces();
    let edges = m.edges();
    // adjacency through manifold edges: (neighbor, same_direction)
    let mut adj: Vec<Vec<(u32, bool)>> = vec![Vec::new(); nf];
    for e in edges.iter() {
        if e.len() == 2 && e[0].face != e[1].face {
            let same = e[0].fwd == e[1].fwd;
            adj[e[0].face as usize].push((e[1].face, same));
            adj[e[1].face as usize].push((e[0].face, same));
        }
    }
    let mut flip = vec![false; nf];
    let mut comp = vec![u32::MAX; nf];
    let mut ncomp = 0u32;
    let mut stack = Vec::new();
    for s in 0..nf {
        if comp[s] != u32::MAX {
            continue;
        }
        comp[s] = ncomp;
        stack.push(s as u32);
        while let Some(f) = stack.pop() {
            for &(g, same) in &adj[f as usize] {
                if comp[g as usize] == u32::MAX {
                    comp[g as usize] = ncomp;
                    flip[g as usize] = flip[f as usize] ^ same;
                    stack.push(g);
                }
            }
        }
        ncomp += 1;
    }
    // Orient each patch outward using flux about the patch centroid.
    let mut csum = vec![V3::ZERO; ncomp as usize];
    let mut cw = vec![0.0f64; ncomp as usize];
    for f in 0..nf {
        let a = m.face_area(f);
        csum[comp[f] as usize] += m.face_centroid(f) * a;
        cw[comp[f] as usize] += a;
    }
    let mut flux = vec![0.0f64; ncomp as usize];
    for f in 0..nf {
        let c = comp[f] as usize;
        let center = if cw[c] > 0.0 { csum[c] / cw[c] } else { V3::ZERO };
        let mut n = m.face_normal_raw(f);
        if flip[f] {
            n = -n;
        }
        flux[c] += (m.face_centroid(f) - center).dot(n);
    }
    let mut count = 0;
    for f in 0..nf {
        let do_flip = flip[f] ^ (flux[comp[f] as usize] < 0.0);
        if do_flip {
            m.flip_face(f);
            count += 1;
        }
    }
    count
}

pub fn flip_faces(m: &mut Mesh, sel: &[bool]) {
    for f in 0..m.num_faces() {
        if sel[f] {
            m.flip_face(f);
        }
    }
}

// ---------------------------------------------------------------- holes

/// Boundary loops, each a list of vertices ordered so a cap polygon faces outward.
pub fn boundary_loops(m: &Mesh) -> Vec<Vec<u32>> {
    let edges = m.edges();
    let mut next: HashMap<u32, Vec<u32>> = HashMap::new();
    for e in edges.iter() {
        if e.len() == 1 {
            // The face walks from->to; the cap must walk to->from.
            let (from, to) = if e[0].fwd { (e[0].a, e[0].b) } else { (e[0].b, e[0].a) };
            next.entry(to).or_default().push(from);
        }
    }
    let mut starts: Vec<u32> = next.keys().copied().collect();
    starts.sort_unstable();
    let mut loops = Vec::new();
    for s in starts {
        loop {
            if next.get(&s).map_or(true, |v| v.is_empty()) {
                break;
            }
            let mut lp = vec![s];
            let mut cur = s;
            let mut closed = false;
            loop {
                let Some(n) = next.get_mut(&cur).and_then(|v| v.pop()) else { break };
                if n == s {
                    closed = true;
                    break;
                }
                lp.push(n);
                cur = n;
                if lp.len() > m.num_verts() + 1 {
                    break;
                }
            }
            if closed && lp.len() >= 3 {
                loops.push(lp);
            }
        }
    }
    loops
}

/// Cap boundary loops with polygons. Loops longer than `max_edges` (0 = no limit) are skipped.
pub fn fill_holes(m: &mut Mesh, max_edges: usize) -> usize {
    let loops = boundary_loops(m);
    let mut n = 0;
    for lp in loops {
        if max_edges == 0 || lp.len() <= max_edges {
            m.push_face(&lp);
            n += 1;
        }
    }
    n
}

// ---------------------------------------------------------------- mirror / array / solidify

pub fn mirror(m: &mut Mesh, axis: usize, offset: f64, weld_dist: f64, drop_plane_faces: bool) {
    if drop_plane_faces {
        let keep: Vec<bool> = (0..m.num_faces())
            .map(|f| !m.face(f).iter().all(|&v| (m.positions[v as usize][axis] - offset).abs() <= weld_dist))
            .collect();
        m.retain_faces(|f| keep[f]);
        m.compact();
    }
    let mut other = m.clone();
    for p in &mut other.positions {
        p[axis] = 2.0 * offset - p[axis];
    }
    other.flip();
    m.append(&other);
    weld(m, weld_dist);
}

pub fn array(m: &mut Mesh, count: usize, offset: V3) {
    let base = m.clone();
    for i in 1..count {
        let mut c = base.clone();
        let d = offset * i as f64;
        for p in &mut c.positions {
            *p += d;
        }
        m.append(&c);
    }
}

/// Polar array: copies rotated about an axis through `center`.
pub fn array_radial(m: &mut Mesh, count: usize, axis: V3, center: V3, total_angle_deg: f64) {
    let base = m.clone();
    let full = (total_angle_deg.abs() - 360.0).abs() < 1e-9;
    let step = if full { total_angle_deg / count as f64 } else { total_angle_deg / (count.max(2) - 1) as f64 };
    for i in 1..count {
        let q = glam::DQuat::from_axis_angle(axis.normalize(), (step * i as f64).to_radians());
        let mut c = base.clone();
        for p in &mut c.positions {
            *p = center + q * (*p - center);
        }
        m.append(&c);
    }
}

/// Give a surface thickness. `offset` -1 grows inward, 0 is centred, 1 grows outward.
pub fn solidify(m: &mut Mesh, thickness: f64, offset: f64) {
    let normals = m.vertex_normals();
    // Scale the offset so flat-shaded corners keep an even wall thickness.
    let mut scale = vec![1.0f64; m.num_verts()];
    let mut acc = vec![(0.0f64, 0u32); m.num_verts()];
    for f in 0..m.num_faces() {
        let fnm = m.face_normal(f);
        for &v in m.face(f) {
            let d = fnm.dot(normals[v as usize]);
            if d > 1e-6 {
                acc[v as usize].0 += d;
                acc[v as usize].1 += 1;
            }
        }
    }
    for v in 0..m.num_verts() {
        if acc[v].1 > 0 {
            scale[v] = (1.0 / (acc[v].0 / acc[v].1 as f64)).min(4.0);
        }
    }
    let nv = m.num_verts() as u32;
    let out_d = thickness * (1.0 + offset) * 0.5;
    let in_d = thickness * (1.0 - offset) * 0.5;
    let mut pos = Vec::with_capacity(nv as usize * 2);
    for v in 0..nv as usize {
        pos.push(m.positions[v] + normals[v] * out_d * scale[v]);
    }
    for v in 0..nv as usize {
        pos.push(m.positions[v] - normals[v] * in_d * scale[v]);
    }
    let edges = m.edges();
    let mut out = Mesh::with_positions(pos);
    for f in m.faces() {
        out.push_face(f);
    }
    for f in m.faces() {
        let inner: Vec<u32> = f.iter().rev().map(|v| v + nv).collect();
        out.push_face(&inner);
    }
    for e in edges.iter() {
        if e.len() == 1 {
            let (u, v) = if e[0].fwd { (e[0].a, e[0].b) } else { (e[0].b, e[0].a) };
            out.push_face(&[u + nv, v + nv, v, u]);
        }
    }
    *m = out;
}

// ---------------------------------------------------------------- smooth / displace / deform

pub fn smooth(m: &mut Mesh, iterations: u32, factor: f64, pin_boundary: bool) {
    let edges = m.edges();
    let nv = m.num_verts();
    let mut boundary = vec![false; nv];
    for e in edges.iter() {
        if e.len() != 2 {
            boundary[e[0].a as usize] = true;
            boundary[e[0].b as usize] = true;
        }
    }
    for _ in 0..iterations {
        let mut sum = vec![V3::ZERO; nv];
        let mut cnt = vec![0u32; nv];
        for e in edges.iter() {
            let (a, b) = (e[0].a as usize, e[0].b as usize);
            // Boundary vertices only follow boundary neighbours so open rims keep their outline.
            let e_boundary = e.len() != 2;
            if !boundary[a] || e_boundary {
                sum[a] += m.positions[b];
                cnt[a] += 1;
            }
            if !boundary[b] || e_boundary {
                sum[b] += m.positions[a];
                cnt[b] += 1;
            }
        }
        for v in 0..nv {
            if cnt[v] == 0 || (pin_boundary && boundary[v]) {
                continue;
            }
            let avg = sum[v] / cnt[v] as f64;
            m.positions[v] = m.positions[v].lerp(avg, factor);
        }
    }
}

fn hash3(x: i64, y: i64, z: i64, seed: u64) -> f64 {
    let mut h = (x as u64).wrapping_mul(0x9E3779B97F4A7C15)
        ^ (y as u64).wrapping_mul(0xC2B2AE3D27D4EB4F)
        ^ (z as u64).wrapping_mul(0x165667B19E3779F9)
        ^ seed.wrapping_mul(0xD6E8FEB86659FD93);
    h ^= h >> 32;
    h = h.wrapping_mul(0xD6E8FEB86659FD93);
    h ^= h >> 32;
    (h >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
}

/// Smooth value noise in [-1, 1].
pub fn noise3(p: V3, seed: u64) -> f64 {
    let (xi, yi, zi) = (p.x.floor(), p.y.floor(), p.z.floor());
    let f = p - V3::new(xi, yi, zi);
    let s = |t: f64| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let (u, v, w) = (s(f.x), s(f.y), s(f.z));
    let (x, y, z) = (xi as i64, yi as i64, zi as i64);
    let l = |a: f64, b: f64, t: f64| a + (b - a) * t;
    let c = |dx, dy, dz| hash3(x + dx, y + dy, z + dz, seed);
    l(
        l(l(c(0, 0, 0), c(1, 0, 0), u), l(c(0, 1, 0), c(1, 1, 0), u), v),
        l(l(c(0, 0, 1), c(1, 0, 1), u), l(c(0, 1, 1), c(1, 1, 1), u), v),
        w,
    )
}

pub fn displace(m: &mut Mesh, strength: f64, scale: f64, octaves: u32, seed: u64) {
    let normals = m.vertex_normals();
    for (i, p) in m.positions.iter_mut().enumerate() {
        let mut amp = 1.0;
        let mut freq = 1.0 / scale.max(1e-9);
        let mut total = 0.0;
        let mut norm = 0.0;
        for o in 0..octaves.max(1) {
            total += noise3(*p * freq, seed.wrapping_add(o as u64)) * amp;
            norm += amp;
            amp *= 0.5;
            freq *= 2.0;
        }
        *p += normals[i] * (total / norm) * strength;
    }
}

pub enum Deform {
    Twist(f64),
    Taper(f64),
    Bend(f64),
}

/// Deform along `axis` over the mesh's extent on that axis.
pub fn deform(m: &mut Mesh, mode: Deform, axis: usize, pivot: Option<V3>) {
    let Some((lo, hi)) = m.bbox() else { return };
    let len = hi[axis] - lo[axis];
    if len <= 1e-12 {
        return;
    }
    let (a, b) = ((axis + 1) % 3, (axis + 2) % 3);
    let center = pivot.unwrap_or((lo + hi) * 0.5);
    for p in &mut m.positions {
        let t = (p[axis] - lo[axis]) / len;
        match mode {
            Deform::Twist(deg) => {
                let ang = deg.to_radians() * t;
                let (x, y) = (p[a] - center[a], p[b] - center[b]);
                p[a] = center[a] + x * ang.cos() - y * ang.sin();
                p[b] = center[b] + x * ang.sin() + y * ang.cos();
            }
            Deform::Taper(factor) => {
                let s = 1.0 + (factor - 1.0) * t;
                p[a] = center[a] + (p[a] - center[a]) * s;
                p[b] = center[b] + (p[b] - center[b]) * s;
            }
            Deform::Bend(deg) => {
                let theta = deg.to_radians();
                if theta.abs() < 1e-9 {
                    continue;
                }
                let r = len / theta;
                let ang = theta * t;
                let x = p[a] - center[a];
                p[a] = center[a] + r - (r - x) * ang.cos();
                p[axis] = lo[axis] + (r - x) * ang.sin();
            }
        }
    }
}

// ---------------------------------------------------------------- separate

pub fn separate(m: &Mesh) -> Vec<Mesh> {
    let (comp, n) = face_components(m);
    let mut parts: Vec<Mesh> = (0..n).map(|_| Mesh::with_positions(m.positions.clone())).collect();
    for f in 0..m.num_faces() {
        parts[comp[f] as usize].push_face(m.face(f));
    }
    for p in &mut parts {
        p.compact();
    }
    parts
}

// ---------------------------------------------------------------- merge coplanar

/// Merge neighbouring coplanar faces into polygons (a "limited dissolve"). Regions that
/// would form a polygon with holes are left as they are.
pub fn merge_coplanar(m: &Mesh, angle_deg: f64) -> Mesh {
    let nf = m.num_faces();
    let edges = m.edges();
    let cos_t = angle_deg.to_radians().cos();
    let normals: Vec<V3> = (0..nf).map(|f| m.face_normal(f)).collect();
    let mut d = crate::mesh::Dsu::new(nf);
    for e in edges.iter() {
        if e.len() == 2 && e[0].fwd != e[1].fwd {
            let (f, g) = (e[0].face as usize, e[1].face as usize);
            if normals[f].dot(normals[g]) >= cos_t && normals[f] != V3::ZERO {
                d.union(f as u32, g as u32);
            }
        }
    }
    let group: Vec<u32> = (0..nf as u32).map(|f| d.find(f)).collect();
    // A group must stay within tolerance of its root's plane, or chained merging could drift.
    let mut members: HashMap<u32, Vec<u32>> = HashMap::new();
    for f in 0..nf {
        members.entry(group[f]).or_default().push(f as u32);
    }
    // Groups touching each vertex, to decide which collinear vertices can go.
    let mut vgroups: Vec<Vec<u32>> = vec![Vec::new(); m.num_verts()];
    for f in 0..nf {
        for &v in m.face(f) {
            if !vgroups[v as usize].contains(&group[f]) {
                vgroups[v as usize].push(group[f]);
            }
        }
    }
    let mut on_open_edge = vec![false; m.num_verts()];
    for e in edges.iter() {
        if e.len() != 2 {
            on_open_edge[e[0].a as usize] = true;
            on_open_edge[e[0].b as usize] = true;
        }
    }
    let mut roots: Vec<u32> = members.keys().copied().collect();
    roots.sort_unstable();
    // First decide which groups merge into one outline; a vertex may only be dropped when
    // every group around it merges, or the faces that keep it would be left with a T-junction.
    let mut loops: HashMap<u32, Vec<u32>> = HashMap::new();
    for &root in &roots {
        let faces = &members[&root];
        if faces.len() == 1 || faces.iter().any(|&f| normals[f as usize].dot(normals[root as usize]) < cos_t) {
            continue;
        }
        // Directed boundary edges of the group.
        let mut dir: HashMap<(u32, u32), i32> = HashMap::new();
        for &f in faces {
            let vs = m.face(f as usize);
            for i in 0..vs.len() {
                let (a, b) = (vs[i], vs[(i + 1) % vs.len()]);
                if dir.remove(&(b, a)).is_none() {
                    *dir.entry((a, b)).or_insert(0) += 1;
                }
            }
        }
        let mut next: HashMap<u32, u32> = HashMap::new();
        let mut simple = true;
        for (&(a, b), &c) in &dir {
            if c != 1 || next.insert(a, b).is_some() {
                simple = false;
                break;
            }
        }
        if !simple || next.is_empty() {
            continue;
        }
        let start = *next.keys().min().unwrap();
        let mut lp = vec![start];
        let mut cur = next[&start];
        while cur != start && lp.len() <= next.len() {
            lp.push(cur);
            match next.get(&cur) {
                Some(&n) => cur = n,
                None => break,
            }
        }
        if cur != start || lp.len() != next.len() {
            continue; // more than one loop: the region has a hole
        }
        loops.insert(root, lp);
    }
    let mut out = Mesh::with_positions(m.positions.clone());
    for root in roots {
        let faces = &members[&root];
        let Some(lp) = loops.get(&root) else {
            for &f in faces {
                out.push_face(m.face(f as usize));
            }
            continue;
        };
        // Drop collinear vertices that only merged groups use.
        let k = lp.len();
        let mut poly = Vec::with_capacity(k);
        for i in 0..k {
            let v = lp[i];
            let removable = vgroups[v as usize].len() <= 2 && vgroups[v as usize].iter().all(|g| loops.contains_key(g)) && !on_open_edge[v as usize] && {
                let p = m.positions[v as usize];
                let a = (p - m.positions[lp[(i + k - 1) % k] as usize]).normalize_or_zero();
                let b = (m.positions[lp[(i + 1) % k] as usize] - p).normalize_or_zero();
                a.dot(b) > 1.0 - 1e-9
            };
            if !removable {
                poly.push(v);
            }
        }
        if poly.len() >= 3 {
            out.push_face(&poly);
        } else {
            for &f in faces {
                out.push_face(m.face(f as usize));
            }
        }
    }
    out.compact();
    out
}

// ---------------------------------------------------------------- decimate (quadric edge collapse)

#[derive(Clone, Copy, Default)]
struct Quadric([f64; 10]);

impl Quadric {
    fn plane(n: V3, d: f64, w: f64) -> Self {
        Quadric([
            w * n.x * n.x, w * n.x * n.y, w * n.x * n.z, w * n.x * d,
            w * n.y * n.y, w * n.y * n.z, w * n.y * d,
            w * n.z * n.z, w * n.z * d,
            w * d * d,
        ])
    }
    fn add(&mut self, o: &Quadric) {
        for i in 0..10 {
            self.0[i] += o.0[i];
        }
    }
    fn eval(&self, p: V3) -> f64 {
        let q = &self.0;
        q[0] * p.x * p.x + 2.0 * q[1] * p.x * p.y + 2.0 * q[2] * p.x * p.z + 2.0 * q[3] * p.x
            + q[4] * p.y * p.y + 2.0 * q[5] * p.y * p.z + 2.0 * q[6] * p.y
            + q[7] * p.z * p.z + 2.0 * q[8] * p.z
            + q[9]
    }
    fn optimum(&self) -> Option<V3> {
        let q = &self.0;
        let a = glam::DMat3::from_cols(
            glam::DVec3::new(q[0], q[1], q[2]),
            glam::DVec3::new(q[1], q[4], q[5]),
            glam::DVec3::new(q[2], q[5], q[7]),
        );
        let det = a.determinant();
        let scale = (q[0].abs() + q[4].abs() + q[7].abs()).max(1e-300);
        if det.abs() < 1e-10 * scale * scale * scale {
            return None;
        }
        Some(a.inverse() * -glam::DVec3::new(q[3], q[6], q[8]))
    }
}

#[derive(PartialEq)]
struct Cand {
    cost: f64,
    a: u32,
    b: u32,
    stamp: u32,
}
impl Eq for Cand {}
impl PartialOrd for Cand {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Cand {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        o.cost.partial_cmp(&self.cost).unwrap_or(std::cmp::Ordering::Equal).then(o.a.cmp(&self.a)).then(o.b.cmp(&self.b))
    }
}

/// Reduce the triangle count to about `target_tris`. The result is all triangles.
pub fn decimate(m: &Mesh, target_tris: usize) -> Mesh {
    let (mut tris, _) = m.triangulate();
    let mut pos = m.positions.clone();
    let nv = pos.len();
    let mut alive_t = vec![true; tris.len()];
    let mut vt: Vec<Vec<u32>> = vec![Vec::new(); nv];
    for (i, t) in tris.iter().enumerate() {
        for &v in t {
            vt[v as usize].push(i as u32);
        }
    }
    let mut quad = vec![Quadric::default(); nv];
    let tri_n = |pos: &[V3], t: &[u32; 3]| (pos[t[1] as usize] - pos[t[0] as usize]).cross(pos[t[2] as usize] - pos[t[0] as usize]);
    let mut ecount: HashMap<(u32, u32), u32> = HashMap::new();
    for t in &tris {
        let raw = tri_n(&pos, t);
        let area = raw.length() * 0.5;
        let n = raw.normalize_or_zero();
        let q = Quadric::plane(n, -n.dot(pos[t[0] as usize]), area.max(1e-12));
        for &v in t {
            quad[v as usize].add(&q);
        }
        for i in 0..3 {
            let (a, b) = (t[i], t[(i + 1) % 3]);
            *ecount.entry((a.min(b), a.max(b))).or_insert(0) += 1;
        }
    }
    // Boundary edges get a perpendicular constraint plane so outlines hold their shape.
    let mut boundary_v = vec![false; nv];
    for t in &tris {
        let n = tri_n(&pos, t).normalize_or_zero();
        for i in 0..3 {
            let (a, b) = (t[i], t[(i + 1) % 3]);
            if ecount[&(a.min(b), a.max(b))] == 1 {
                let e = pos[b as usize] - pos[a as usize];
                let pn = e.cross(n).normalize_or_zero();
                let q = Quadric::plane(pn, -pn.dot(pos[a as usize]), e.length_squared() * 10.0);
                quad[a as usize].add(&q);
                quad[b as usize].add(&q);
                boundary_v[a as usize] = true;
                boundary_v[b as usize] = true;
            }
        }
    }
    let mut stamp = vec![0u32; nv];
    let mut heap = BinaryHeap::new();
    let cand = |a: u32, b: u32, quad: &[Quadric], pos: &[V3], boundary_v: &[bool]| -> (f64, V3) {
        let mut q = quad[a as usize];
        q.add(&quad[b as usize]);
        let (pa, pb) = (pos[a as usize], pos[b as usize]);
        let mut opts = vec![pa, pb, (pa + pb) * 0.5];
        match (boundary_v[a as usize], boundary_v[b as usize]) {
            (true, false) => opts = vec![pa],
            (false, true) => opts = vec![pb],
            _ => {
                if let Some(o) = q.optimum() {
                    // Reject optima that fly far from the edge (ill-conditioned quadrics).
                    if (o - (pa + pb) * 0.5).length() <= (pb - pa).length() * 2.0 {
                        opts.push(o);
                    }
                }
            }
        }
        let mut best = (f64::INFINITY, pa);
        for p in opts {
            let c = q.eval(p);
            if c < best.0 {
                best = (c, p);
            }
        }
        best
    };
    for &(a, b) in ecount.keys() {
        let (c, _) = cand(a, b, &quad, &pos, &boundary_v);
        heap.push(Cand { cost: c, a, b, stamp: 0 });
    }
    let mut live = tris.len();
    while live > target_tris {
        let Some(c) = heap.pop() else { break };
        let (a, b) = (c.a, c.b);
        if c.stamp != stamp[a as usize].wrapping_add(stamp[b as usize]) || vt[a as usize].is_empty() || vt[b as usize].is_empty() {
            continue;
        }
        let (_, target) = cand(a, b, &quad, &pos, &boundary_v);
        // Link condition: the edge's two endpoints may share exactly the vertices opposite the edge.
        let ring = |v: u32, vt: &Vec<Vec<u32>>, tris: &Vec<[u32; 3]>| -> HashSet<u32> {
            let mut s = HashSet::new();
            for &t in &vt[v as usize] {
                for &w in &tris[t as usize] {
                    if w != v {
                        s.insert(w);
                    }
                }
            }
            s
        };
        let (ra, rb) = (ring(a, &vt, &tris), ring(b, &vt, &tris));
        if !ra.contains(&b) {
            continue;
        }
        let shared_tris = vt[a as usize].iter().filter(|t| tris[**t as usize].contains(&b)).count();
        if ra.intersection(&rb).count() != shared_tris || shared_tris > 2 {
            continue;
        }
        // Reject collapses that flip or squash a surviving triangle.
        let mut bad = false;
        for &v in &[a, b] {
            for &t in &vt[v as usize] {
                let tri = tris[t as usize];
                if tri.contains(&a) && tri.contains(&b) {
                    continue;
                }
                let before = tri_n(&pos, &tri);
                let mut p = [pos[tri[0] as usize], pos[tri[1] as usize], pos[tri[2] as usize]];
                for i in 0..3 {
                    if tri[i] == v {
                        p[i] = target;
                    }
                }
                let after = (p[1] - p[0]).cross(p[2] - p[0]);
                if before.dot(after) <= 0.2 * before.length() * after.length() || after.length() < 1e-14 {
                    bad = true;
                    break;
                }
            }
            if bad {
                break;
            }
        }
        if bad {
            continue;
        }
        // Collapse b into a.
        pos[a as usize] = target;
        let qb = quad[b as usize];
        quad[a as usize].add(&qb);
        boundary_v[a as usize] |= boundary_v[b as usize];
        let b_tris = std::mem::take(&mut vt[b as usize]);
        for t in b_tris {
            if !alive_t[t as usize] {
                continue;
            }
            if tris[t as usize].contains(&a) {
                alive_t[t as usize] = false;
                live -= 1;
                for &w in &tris[t as usize].clone() {
                    if w != b {
                        vt[w as usize].retain(|&x| x != t);
                    }
                }
            } else {
                for w in &mut tris[t as usize] {
                    if *w == b {
                        *w = a;
                    }
                }
                vt[a as usize].push(t);
            }
        }
        stamp[a as usize] = stamp[a as usize].wrapping_add(1);
        let nbrs = ring(a, &vt, &tris);
        for w in nbrs {
            let (lo, hi) = (a.min(w), a.max(w));
            let (c, _) = cand(lo, hi, &quad, &pos, &boundary_v);
            heap.push(Cand { cost: c, a: lo, b: hi, stamp: stamp[lo as usize].wrapping_add(stamp[hi as usize]) });
        }
    }
    let kept: Vec<[u32; 3]> = tris.iter().zip(&alive_t).filter(|(_, a)| **a).map(|(t, _)| *t).collect();
    let mut out = Mesh::from_faces(pos, &kept);
    out.compact();
    out
}

// ---------------------------------------------------------------- bevel (chamfer)

/// Chamfer edges whose faces meet at more than `min_angle_deg`. Works on closed,
/// consistently wound manifold meshes. Returns None when the mesh is not suitable.
///
/// Every face shrinks away from its bevelled edges, each bevelled edge becomes a quad
/// and each affected vertex a small polygon. New vertices are identified by topology
/// (corner, edge end or original vertex), never by position, so the result is closed
/// by construction.
pub fn bevel(m: &Mesh, width: f64, min_angle_deg: f64) -> Option<Mesh> {
    let edges = m.edges();
    let emap = edges.index_map();
    let nf = m.num_faces();
    let normals: Vec<V3> = (0..nf).map(|f| m.face_normal(f)).collect();
    let cos_t = min_angle_deg.to_radians().cos();
    let mut bev = vec![false; edges.len()];
    for (i, e) in edges.iter().enumerate() {
        if e.len() != 2 || e[0].fwd == e[1].fwd {
            return None;
        }
        bev[i] = normals[e[0].face as usize].dot(normals[e[1].face as usize]) < cos_t;
    }
    if !bev.iter().any(|b| *b) {
        return Some(m.clone());
    }
    let eidx = |a: u32, b: u32| emap[&(a.min(b), a.max(b))] as usize;
    // An unbevelled edge slides its end point inward wherever a bevelled edge meets it.
    let mut slide: HashMap<(usize, u32), (f64, u32)> = HashMap::new();
    for f in 0..nf {
        let vs = m.face(f);
        let k = vs.len();
        for i in 0..k {
            let (pv, v, nv) = (vs[(i + k - 1) % k], vs[i], vs[(i + 1) % k]);
            let (ep, en) = (eidx(pv, v), eidx(v, nv));
            if bev[ep] == bev[en] {
                continue;
            }
            let p = m.positions[v as usize];
            let dp = (m.positions[pv as usize] - p).normalize_or_zero();
            let dn = (m.positions[nv as usize] - p).normalize_or_zero();
            let sin = dp.cross(dn).length().max(0.05);
            let keep = if bev[ep] { en } else { ep };
            let s = slide.entry((keep, v)).or_insert((0.0, 0));
            s.0 += width / sin;
            s.1 += 1;
        }
    }
    let mut out = Mesh::new();
    let mut vert_id: HashMap<u32, u32> = HashMap::new();
    let mut slide_id: HashMap<(usize, u32), u32> = HashMap::new();
    // The vertex an unbevelled edge `e` now ends at, at its `v` end.
    let mut end_point = |out: &mut Mesh, e: usize, v: u32| -> u32 {
        match slide.get(&(e, v)) {
            Some(&(sum, cnt)) => *slide_id.entry((e, v)).or_insert_with(|| {
                let u = edges.edge(e)[0];
                let other = if u.a == v { u.b } else { u.a };
                let p = m.positions[v as usize];
                let dir = m.positions[other as usize] - p;
                let d = (sum / cnt as f64).min(dir.length() * 0.45);
                out.add_vert(p + dir.normalize_or_zero() * d)
            }),
            None => *vert_id.entry(v).or_insert_with(|| out.add_vert(m.positions[v as usize])),
        }
    };
    // One or two new vertices per face corner, in face order.
    let mut corner_pts: Vec<Vec<u32>> = Vec::with_capacity(m.corners.len());
    for f in 0..nf {
        let vs = m.face(f);
        let k = vs.len();
        let nrm = normals[f];
        for i in 0..k {
            let (pv, v, nv) = (vs[(i + k - 1) % k], vs[i], vs[(i + 1) % k]);
            let (ep, en) = (eidx(pv, v), eidx(v, nv));
            let p = m.positions[v as usize];
            let pp = m.positions[pv as usize];
            let pn = m.positions[nv as usize];
            let pts = match (bev[ep], bev[en]) {
                (true, true) => {
                    let n_prev = nrm.cross((p - pp).normalize_or_zero());
                    let n_next = nrm.cross((pn - p).normalize_or_zero());
                    let denom = (1.0 + n_prev.dot(n_next)).max(0.2);
                    let w = width.min((p - pp).length() * 0.45).min((pn - p).length() * 0.45);
                    vec![out.add_vert(p + (n_prev + n_next) * (w / denom))]
                }
                (true, false) => vec![end_point(&mut out, en, v)],
                (false, true) => vec![end_point(&mut out, ep, v)],
                (false, false) => {
                    let (a, b) = (end_point(&mut out, ep, v), end_point(&mut out, en, v));
                    if a == b { vec![a] } else { vec![a, b] }
                }
            };
            corner_pts.push(pts);
        }
    }
    let push_clean = |out: &mut Mesh, f: &[u32]| {
        let mut c: Vec<u32> = Vec::with_capacity(f.len());
        for &v in f {
            if c.last() != Some(&v) {
                c.push(v);
            }
        }
        while c.len() > 1 && c[0] == c[c.len() - 1] {
            c.pop();
        }
        if c.len() >= 3 {
            out.push_face(&c);
        }
    };
    // Shrunken faces.
    for f in 0..nf {
        let (s, e) = (m.face_start[f] as usize, m.face_start[f + 1] as usize);
        let poly: Vec<u32> = corner_pts[s..e].iter().flatten().copied().collect();
        push_clean(&mut out, &poly);
    }
    let mut corner_of: HashMap<(u32, u32), usize> = HashMap::with_capacity(m.corners.len());
    for f in 0..nf {
        let base = m.face_start[f] as usize;
        for (i, &v) in m.face(f).iter().enumerate() {
            corner_of.insert((f as u32, v), base + i);
        }
    }
    // One quad per bevelled edge. Corners next to a bevelled edge always hold a single vertex.
    for (i, e) in edges.iter().enumerate() {
        if !bev[i] {
            continue;
        }
        let (fw, bw) = if e[0].fwd { (e[0], e[1]) } else { (e[1], e[0]) };
        let (a, b) = (fw.a, fw.b);
        let quad = [
            corner_pts[corner_of[&(fw.face, b)]][0],
            corner_pts[corner_of[&(fw.face, a)]][0],
            corner_pts[corner_of[&(bw.face, a)]][0],
            corner_pts[corner_of[&(bw.face, b)]][0],
        ];
        push_clean(&mut out, &quad);
    }
    // One polygon per vertex, from the corner vertices of the faces around it in order.
    let mut next_face: HashMap<(u32, u32), u32> = HashMap::new();
    for f in 0..nf {
        let vs = m.face(f);
        let k = vs.len();
        for i in 0..k {
            let (v, nv) = (vs[i], vs[(i + 1) % k]);
            let e = edges.edge(eidx(v, nv));
            let other = if e[0].face == f as u32 { e[1].face } else { e[0].face };
            next_face.insert((v, f as u32), other);
        }
    }
    let vf = m.vert_faces();
    for v in 0..m.num_verts() as u32 {
        let faces = &vf[v as usize];
        if faces.len() < 3 {
            if faces.is_empty() {
                continue;
            }
            return None;
        }
        let start = faces[0];
        let mut ring: Vec<u32> = Vec::with_capacity(faces.len() + 2);
        let mut cur = start;
        let mut steps = 0;
        loop {
            ring.extend_from_slice(&corner_pts[corner_of[&(cur, v)]]);
            steps += 1;
            cur = match next_face.get(&(v, cur)) {
                Some(&n) => n,
                None => return None,
            };
            if cur == start || steps > faces.len() {
                break;
            }
        }
        if steps != faces.len() {
            return None; // not a simple fan
        }
        // Stepping across each face's outgoing edge circles the vertex clockwise seen
        // from outside, so reverse for an outward-facing polygon.
        ring.reverse();
        push_clean(&mut out, &ring);
    }
    out.compact();
    Some(out)
}
