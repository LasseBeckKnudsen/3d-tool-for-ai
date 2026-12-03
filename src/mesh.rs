//! Core polygon mesh: a flat, cache-friendly layout (positions + face offsets + corner
//! vertex indices). Faces may be triangles, quads or n-gons. There is no edit-mode
//! structure; operators read this layout, build whatever adjacency they need, and
//! write a new mesh.

use glam::{DMat4, DVec3};
use std::collections::HashMap;

pub type V3 = DVec3;

#[derive(Clone, Debug, Default)]
pub struct Mesh {
    pub positions: Vec<V3>,
    /// `face_start[f]..face_start[f+1]` indexes `corners`. Length is `faces + 1`.
    pub face_start: Vec<u32>,
    pub corners: Vec<u32>,
    /// Texture coordinates, one per corner. Empty when the mesh has no UVs.
    pub uvs: Vec<[f32; 2]>,
    /// Named face groups: per face, 0 for none or 1 + index into `tag_names`. Empty when unused.
    pub face_tag: Vec<u32>,
    pub tag_names: Vec<String>,
}

/// One use of an undirected edge by a face.
#[derive(Clone, Copy, Debug)]
pub struct EdgeUse {
    pub a: u32,
    pub b: u32,
    pub face: u32,
    /// True when the face walks the edge from `a` to `b` (with `a < b`).
    pub fwd: bool,
}

/// Undirected edges with the faces that use them, sorted and grouped.
pub struct Edges {
    pub uses: Vec<EdgeUse>,
    /// Range into `uses` for every unique edge.
    pub ranges: Vec<(u32, u32)>,
}

impl Edges {
    pub fn len(&self) -> usize {
        self.ranges.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }
    pub fn edge(&self, i: usize) -> &[EdgeUse] {
        let (s, e) = self.ranges[i];
        &self.uses[s as usize..e as usize]
    }
    pub fn iter(&self) -> impl Iterator<Item = &[EdgeUse]> {
        self.ranges.iter().map(move |&(s, e)| &self.uses[s as usize..e as usize])
    }
    /// Map from (lo, hi) vertex pair to edge index.
    pub fn index_map(&self) -> HashMap<(u32, u32), u32> {
        let mut m = HashMap::with_capacity(self.ranges.len());
        for (i, &(s, _)) in self.ranges.iter().enumerate() {
            let u = &self.uses[s as usize];
            m.insert((u.a, u.b), i as u32);
        }
        m
    }
}

impl Mesh {
    pub fn new() -> Self {
        Mesh { face_start: vec![0], ..Default::default() }
    }

    pub fn with_positions(positions: Vec<V3>) -> Self {
        Mesh { positions, face_start: vec![0], ..Default::default() }
    }

    pub fn from_faces<F: AsRef<[u32]>>(positions: Vec<V3>, faces: &[F]) -> Self {
        let mut m = Mesh::with_positions(positions);
        for f in faces {
            m.push_face(f.as_ref());
        }
        m
    }

    #[inline]
    pub fn num_verts(&self) -> usize {
        self.positions.len()
    }
    #[inline]
    pub fn num_faces(&self) -> usize {
        self.face_start.len().saturating_sub(1)
    }
    #[inline]
    pub fn face(&self, f: usize) -> &[u32] {
        &self.corners[self.face_start[f] as usize..self.face_start[f + 1] as usize]
    }
    pub fn faces(&self) -> impl Iterator<Item = &[u32]> {
        (0..self.num_faces()).map(move |f| self.face(f))
    }
    pub fn push_face(&mut self, verts: &[u32]) {
        if self.face_start.is_empty() {
            self.face_start.push(0);
        }
        self.corners.extend_from_slice(verts);
        self.face_start.push(self.corners.len() as u32);
    }
    pub fn add_vert(&mut self, p: V3) -> u32 {
        self.positions.push(p);
        (self.positions.len() - 1) as u32
    }

    pub fn num_triangles(&self) -> usize {
        self.faces().map(|f| f.len().saturating_sub(2)).sum()
    }

    /// Area-weighted face normal (Newell's method), not normalised. Its length is twice the area.
    pub fn face_normal_raw(&self, f: usize) -> V3 {
        let vs = self.face(f);
        let mut n = V3::ZERO;
        let p0 = self.positions[vs[0] as usize];
        for i in 1..vs.len().saturating_sub(1) {
            let a = self.positions[vs[i] as usize] - p0;
            let b = self.positions[vs[i + 1] as usize] - p0;
            n += a.cross(b);
        }
        n
    }
    pub fn face_normal(&self, f: usize) -> V3 {
        self.face_normal_raw(f).normalize_or_zero()
    }
    pub fn face_area(&self, f: usize) -> f64 {
        self.face_normal_raw(f).length() * 0.5
    }
    pub fn face_centroid(&self, f: usize) -> V3 {
        let vs = self.face(f);
        let mut c = V3::ZERO;
        for &v in vs {
            c += self.positions[v as usize];
        }
        c / vs.len().max(1) as f64
    }

    pub fn bbox(&self) -> Option<(V3, V3)> {
        let mut it = self.positions.iter().filter(|p| p.is_finite());
        let first = *it.next()?;
        let (mut lo, mut hi) = (first, first);
        for p in it {
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
        Some((lo, hi))
    }

    pub fn diag(&self) -> f64 {
        self.bbox().map(|(a, b)| (b - a).length()).unwrap_or(0.0)
    }

    pub fn transform(&mut self, m: &DMat4) {
        for p in &mut self.positions {
            *p = m.transform_point3(*p);
        }
        if m.determinant() < 0.0 {
            self.flip();
        }
    }

    /// Reverse the winding of every face.
    pub fn flip(&mut self) {
        for f in 0..self.num_faces() {
            self.flip_face(f);
        }
    }

    /// Reverse one face's winding, keeping its UVs attached to the right corners.
    pub fn flip_face(&mut self, f: usize) {
        let (s, e) = (self.face_start[f] as usize, self.face_start[f + 1] as usize);
        self.corners[s..e].reverse();
        if self.uvs.len() == self.corners.len() {
            self.uvs[s..e].reverse();
        }
    }

    pub fn has_uvs(&self) -> bool {
        !self.uvs.is_empty() && self.uvs.len() == self.corners.len()
    }
    pub fn has_tags(&self) -> bool {
        !self.face_tag.is_empty() && self.face_tag.len() == self.num_faces() && self.face_tag.iter().any(|t| *t != 0)
    }

    /// Drop per-corner and per-face data that no longer lines up with the topology.
    /// Returns (uvs dropped, tags dropped).
    pub fn sanitize(&mut self) -> (bool, bool) {
        let mut dropped = (false, false);
        if !self.uvs.is_empty() && self.uvs.len() != self.corners.len() {
            self.uvs.clear();
            dropped.0 = true;
        }
        if !self.face_tag.is_empty() && self.face_tag.len() != self.num_faces() {
            self.face_tag.clear();
            dropped.1 = true;
        }
        dropped
    }

    /// Id of a tag name (1-based), creating it when missing.
    pub fn tag_id(&mut self, name: &str) -> u32 {
        match self.tag_names.iter().position(|n| n == name) {
            Some(i) => i as u32 + 1,
            None => {
                self.tag_names.push(name.to_string());
                self.tag_names.len() as u32
            }
        }
    }
    pub fn find_tag(&self, name: &str) -> Option<u32> {
        self.tag_names.iter().position(|n| n == name).map(|i| i as u32 + 1)
    }
    /// Give the masked faces a tag name.
    pub fn tag_faces(&mut self, sel: &[bool], name: &str) {
        let id = self.tag_id(name);
        let nf = self.num_faces();
        if self.face_tag.len() != nf {
            self.face_tag = vec![0; nf];
        }
        for f in 0..nf {
            if sel[f] {
                self.face_tag[f] = id;
            }
        }
    }
    /// (name, face count) for every tag in use.
    pub fn tag_counts(&self) -> Vec<(String, usize)> {
        if self.face_tag.len() != self.num_faces() {
            return vec![];
        }
        let mut counts = vec![0usize; self.tag_names.len() + 1];
        for &t in &self.face_tag {
            if (t as usize) < counts.len() {
                counts[t as usize] += 1;
            }
        }
        self.tag_names.iter().enumerate().map(|(i, n)| (n.clone(), counts[i + 1])).filter(|(_, c)| *c > 0).collect()
    }

    pub fn append(&mut self, other: &Mesh) {
        let off = self.positions.len() as u32;
        let (nf0, nc0) = (self.num_faces(), self.corners.len());
        let keep_uvs = (nf0 == 0 || self.has_uvs()) && other.has_uvs();
        self.positions.extend_from_slice(&other.positions);
        for f in other.faces() {
            let vs: Vec<u32> = f.iter().map(|v| v + off).collect();
            self.push_face(&vs);
        }
        if keep_uvs {
            self.uvs.truncate(nc0);
            self.uvs.extend_from_slice(&other.uvs);
        } else {
            self.uvs.clear();
        }
        if self.has_tags() || other.has_tags() {
            self.face_tag.resize(nf0, 0);
            let map: Vec<u32> = other.tag_names.clone().iter().map(|n| self.tag_id(n)).collect();
            for f in 0..other.num_faces() {
                let t = other.face_tag.get(f).copied().unwrap_or(0);
                self.face_tag.push(if t == 0 { 0 } else { map[t as usize - 1] });
            }
        } else {
            self.face_tag.clear();
        }
    }

    /// Build the undirected edge table.
    pub fn edges(&self) -> Edges {
        let mut uses = Vec::with_capacity(self.corners.len());
        for (fi, f) in self.faces().enumerate() {
            let n = f.len();
            for i in 0..n {
                let (u, v) = (f[i], f[(i + 1) % n]);
                if u == v {
                    continue;
                }
                let (a, b, fwd) = if u < v { (u, v, true) } else { (v, u, false) };
                uses.push(EdgeUse { a, b, face: fi as u32, fwd });
            }
        }
        uses.sort_unstable_by_key(|u| (u.a, u.b, u.face));
        let mut ranges = Vec::new();
        let mut s = 0;
        while s < uses.len() {
            let mut e = s + 1;
            while e < uses.len() && uses[e].a == uses[s].a && uses[e].b == uses[s].b {
                e += 1;
            }
            ranges.push((s as u32, e as u32));
            s = e;
        }
        Edges { uses, ranges }
    }

    /// Faces around each vertex (unordered).
    pub fn vert_faces(&self) -> Vec<Vec<u32>> {
        let mut vf = vec![Vec::new(); self.positions.len()];
        for (fi, f) in self.faces().enumerate() {
            for &v in f {
                if vf[v as usize].last() != Some(&(fi as u32)) {
                    vf[v as usize].push(fi as u32);
                }
            }
        }
        vf
    }

    /// Area-weighted vertex normals.
    pub fn vertex_normals(&self) -> Vec<V3> {
        let mut n = vec![V3::ZERO; self.positions.len()];
        for fi in 0..self.num_faces() {
            let fnorm = self.face_normal_raw(fi);
            for &v in self.face(fi) {
                n[v as usize] += fnorm;
            }
        }
        for v in &mut n {
            *v = v.normalize_or_zero();
        }
        n
    }

    /// Per-corner shading normals. Faces around a vertex are averaged together when they
    /// are within `angle_deg` of the corner's own face, so creases sharper than that stay crisp.
    pub fn corner_normals(&self, angle_deg: f64) -> Vec<V3> {
        let nf = self.num_faces();
        let raw: Vec<V3> = (0..nf).map(|f| self.face_normal_raw(f)).collect();
        let unit: Vec<V3> = raw.iter().map(|n| n.normalize_or_zero()).collect();
        let vf = self.vert_faces();
        let cos_t = angle_deg.to_radians().cos() - 1e-9;
        let mut out = Vec::with_capacity(self.corners.len());
        for f in 0..nf {
            for &v in self.face(f) {
                let mut n = V3::ZERO;
                for &g in &vf[v as usize] {
                    if unit[f].dot(unit[g as usize]) >= cos_t {
                        n += raw[g as usize];
                    }
                }
                let n = n.normalize_or_zero();
                out.push(if n == V3::ZERO { unit[f] } else { n });
            }
        }
        out
    }

    /// Triangulate every face, also returning the corner index (into `corners`) of each
    /// triangle vertex so per-corner data can follow.
    pub fn triangulate_corners(&self) -> (Vec<[u32; 3]>, Vec<[u32; 3]>, Vec<u32>) {
        let (tris, src) = self.triangulate();
        let mut cor = Vec::with_capacity(tris.len());
        for (t, &f) in tris.iter().zip(&src) {
            let base = self.face_start[f as usize];
            let vs = self.face(f as usize);
            let find = |v: u32| base + vs.iter().position(|x| *x == v).unwrap_or(0) as u32;
            cor.push([find(t[0]), find(t[1]), find(t[2])]);
        }
        (tris, cor, src)
    }

    /// Triangulate every face. Returns triangles and, for each, the source face index.
    pub fn triangulate(&self) -> (Vec<[u32; 3]>, Vec<u32>) {
        let mut tris = Vec::with_capacity(self.num_triangles());
        let mut src = Vec::with_capacity(self.num_triangles());
        for fi in 0..self.num_faces() {
            let before = tris.len();
            triangulate_face(&self.positions, self.face(fi), &mut tris);
            for _ in before..tris.len() {
                src.push(fi as u32);
            }
        }
        (tris, src)
    }

    /// Drop vertices no face uses. Returns the old-to-new index map (u32::MAX when removed).
    pub fn compact(&mut self) -> Vec<u32> {
        let mut used = vec![false; self.positions.len()];
        for &c in &self.corners {
            used[c as usize] = true;
        }
        let mut map = vec![u32::MAX; self.positions.len()];
        let mut out = Vec::with_capacity(self.positions.len());
        for (i, p) in self.positions.iter().enumerate() {
            if used[i] {
                map[i] = out.len() as u32;
                out.push(*p);
            }
        }
        for c in &mut self.corners {
            *c = map[*c as usize];
        }
        self.positions = out;
        map
    }

    /// Keep only faces for which `keep` returns true (vertices are left untouched).
    pub fn retain_faces(&mut self, mut keep: impl FnMut(usize) -> bool) {
        let mut out = Mesh::with_positions(std::mem::take(&mut self.positions));
        let (uv, tags) = (self.has_uvs(), self.face_tag.len() == self.num_faces() && !self.face_tag.is_empty());
        for f in 0..self.num_faces() {
            if keep(f) {
                out.push_face(self.face(f));
                if uv {
                    out.uvs.extend_from_slice(&self.uvs[self.face_start[f] as usize..self.face_start[f + 1] as usize]);
                }
                if tags {
                    out.face_tag.push(self.face_tag[f]);
                }
            }
        }
        out.tag_names = std::mem::take(&mut self.tag_names);
        *self = out;
    }

    /// Signed volume by the divergence theorem. Positive when normals face outward.
    pub fn signed_volume(&self) -> f64 {
        let mut v = 0.0;
        for f in self.faces() {
            let p0 = self.positions[f[0] as usize];
            for i in 1..f.len().saturating_sub(1) {
                let p1 = self.positions[f[i] as usize];
                let p2 = self.positions[f[i + 1] as usize];
                v += p0.dot(p1.cross(p2));
            }
        }
        v / 6.0
    }

    pub fn surface_area(&self) -> f64 {
        (0..self.num_faces()).map(|f| self.face_area(f)).sum()
    }
}

/// Triangulate one polygon. Convex polygons get a fan; everything else is ear-clipped
/// in the polygon's best-fit plane.
pub fn triangulate_face(pos: &[V3], f: &[u32], out: &mut Vec<[u32; 3]>) {
    let n = f.len();
    if n < 3 {
        return;
    }
    if n == 3 {
        out.push([f[0], f[1], f[2]]);
        return;
    }
    // Newell normal.
    let mut nrm = V3::ZERO;
    for i in 0..n {
        let a = pos[f[i] as usize];
        let b = pos[f[(i + 1) % n] as usize];
        nrm += V3::new((a.y - b.y) * (a.z + b.z), (a.z - b.z) * (a.x + b.x), (a.x - b.x) * (a.y + b.y));
    }
    let len = nrm.length();
    if len < 1e-300 {
        for i in 1..n - 1 {
            out.push([f[0], f[i], f[i + 1]]);
        }
        return;
    }
    let nrm = nrm / len;
    if n == 4 {
        // Split along the diagonal that keeps both triangles facing the polygon normal.
        let p: Vec<V3> = f.iter().map(|&v| pos[v as usize]).collect();
        let d02 = (p[1] - p[0]).cross(p[2] - p[0]).dot(nrm).min((p[2] - p[0]).cross(p[3] - p[0]).dot(nrm));
        let d13 = (p[1] - p[0]).cross(p[3] - p[0]).dot(nrm).min((p[2] - p[1]).cross(p[3] - p[1]).dot(nrm));
        if d02 >= d13 {
            out.push([f[0], f[1], f[2]]);
            out.push([f[0], f[2], f[3]]);
        } else {
            out.push([f[0], f[1], f[3]]);
            out.push([f[1], f[2], f[3]]);
        }
        return;
    }
    // Project to 2D.
    let ax = if nrm.x.abs() < 0.9 { V3::X } else { V3::Y };
    let u = nrm.cross(ax).normalize();
    let v = nrm.cross(u);
    let p2: Vec<(f64, f64)> = f.iter().map(|&i| (pos[i as usize].dot(u), pos[i as usize].dot(v))).collect();
    let cross = |a: (f64, f64), b: (f64, f64), c: (f64, f64)| (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
    let convex = (0..n).all(|i| cross(p2[i], p2[(i + 1) % n], p2[(i + 2) % n]) >= -1e-12);
    if convex {
        // Fan from the corner with the largest angle-free start: skip collinear leading corners.
        for i in 1..n - 1 {
            out.push([f[0], f[i], f[i + 1]]);
        }
        return;
    }
    let mut idx: Vec<usize> = (0..n).collect();
    let mut guard = 0;
    while idx.len() > 3 && guard < n * n + 16 {
        guard += 1;
        let m = idx.len();
        let mut best: Option<(usize, f64)> = None;
        for i in 0..m {
            let (ia, ib, ic) = (idx[(i + m - 1) % m], idx[i], idx[(i + 1) % m]);
            let (a, b, c) = (p2[ia], p2[ib], p2[ic]);
            let area = cross(a, b, c);
            if area <= 1e-14 {
                continue;
            }
            let mut ok = true;
            for &j in &idx {
                if j == ia || j == ib || j == ic {
                    continue;
                }
                let p = p2[j];
                if cross(a, b, p) >= -1e-14 && cross(b, c, p) >= -1e-14 && cross(c, a, p) >= -1e-14 {
                    ok = false;
                    break;
                }
            }
            if ok {
                // Prefer the ear with the best minimum angle proxy (largest area over longest edge^2).
                let l = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2))
                    .max((c.0 - b.0).powi(2) + (c.1 - b.1).powi(2))
                    .max((a.0 - c.0).powi(2) + (a.1 - c.1).powi(2));
                let q = area / l.max(1e-300);
                if best.map_or(true, |(_, bq)| q > bq) {
                    best = Some((i, q));
                }
            }
        }
        let i = match best {
            Some((i, _)) => i,
            None => {
                // Degenerate polygon: clip the first non-reflex corner, or just corner 0.
                (0..m)
                    .find(|&i| cross(p2[idx[(i + m - 1) % m]], p2[idx[i]], p2[idx[(i + 1) % m]]) >= 0.0)
                    .unwrap_or(0)
            }
        };
        let m = idx.len();
        out.push([f[idx[(i + m - 1) % m]], f[idx[i]], f[idx[(i + 1) % m]]]);
        idx.remove(i);
    }
    if idx.len() == 3 {
        out.push([f[idx[0]], f[idx[1]], f[idx[2]]]);
    }
}

/// Union-find used for connected components.
pub struct Dsu {
    p: Vec<u32>,
}
impl Dsu {
    pub fn new(n: usize) -> Self {
        Dsu { p: (0..n as u32).collect() }
    }
    pub fn find(&mut self, mut x: u32) -> u32 {
        while self.p[x as usize] != x {
            self.p[x as usize] = self.p[self.p[x as usize] as usize];
            x = self.p[x as usize];
        }
        x
    }
    pub fn union(&mut self, a: u32, b: u32) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.p[a.max(b) as usize] = a.min(b);
        }
    }
}

/// Component id per face (faces sharing a vertex are connected) and the component count.
pub fn face_components(m: &Mesh) -> (Vec<u32>, usize) {
    let mut d = Dsu::new(m.num_verts());
    for f in m.faces() {
        for &v in &f[1..] {
            d.union(f[0], v);
        }
    }
    let mut ids: HashMap<u32, u32> = HashMap::new();
    let mut out = Vec::with_capacity(m.num_faces());
    for f in m.faces() {
        let r = d.find(f[0]);
        let next = ids.len() as u32;
        out.push(*ids.entry(r).or_insert(next));
    }
    (out, ids.len())
}
