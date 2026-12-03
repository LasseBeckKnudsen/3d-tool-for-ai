//! UV unwrapping. Every method writes one texture coordinate per face corner, so seams
//! need no vertex splitting. Chart methods (box, smart) pack their islands into the unit
//! square at one shared scale, which keeps texel density even across the object.

use crate::mesh::{Dsu, Mesh, V3};
use crate::render::Image;
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Method {
    /// Six projections, one island per side of the bounding box.
    Box,
    /// Islands of faces that point roughly the same way, each projected flat.
    Smart { angle: f64 },
    /// One flat projection along an axis.
    Planar { axis: usize },
    /// Wrapped around an axis: u is the angle, v the height.
    Cylinder { axis: usize },
    /// Longitude and latitude around an axis.
    Sphere { axis: usize },
}

fn basis(n: V3) -> (V3, V3) {
    let up = if n.z.abs() > 0.9 { V3::Y } else { V3::Z };
    let u = up.cross(n).normalize_or_zero();
    (u, n.cross(u))
}

/// Split faces into charts and give each a projection normal.
fn charts(m: &Mesh, method: Method) -> Vec<(V3, Vec<u32>)> {
    let nf = m.num_faces();
    let normals: Vec<V3> = (0..nf).map(|f| m.face_normal(f)).collect();
    match method {
        Method::Box => {
            let dirs = [V3::X, -V3::X, V3::Y, -V3::Y, V3::Z, -V3::Z];
            let mut out: Vec<(V3, Vec<u32>)> = dirs.iter().map(|d| (*d, Vec::new())).collect();
            for f in 0..nf {
                let n = normals[f];
                let mut best = 4;
                for (i, d) in dirs.iter().enumerate() {
                    if n.dot(*d) > n.dot(dirs[best]) + 1e-9 {
                        best = i;
                    }
                }
                out[best].1.push(f as u32);
            }
            out.retain(|c| !c.1.is_empty());
            out
        }
        _ => {
            let angle = if let Method::Smart { angle } = method { angle } else { 66.0 };
            let cos = angle.clamp(1.0, 89.0).to_radians().cos();
            // Face adjacency across edges.
            let edges = m.edges();
            let mut adj: Vec<Vec<u32>> = vec![Vec::new(); nf];
            for e in edges.iter() {
                if e.len() == 2 {
                    adj[e[0].face as usize].push(e[1].face);
                    adj[e[1].face as usize].push(e[0].face);
                }
            }
            let mut order: Vec<u32> = (0..nf as u32).collect();
            let areas: Vec<f64> = (0..nf).map(|f| m.face_area(f)).collect();
            order.sort_by(|a, b| areas[*b as usize].partial_cmp(&areas[*a as usize]).unwrap_or(std::cmp::Ordering::Equal));
            let mut done = vec![false; nf];
            let mut out = Vec::new();
            for &seed in &order {
                if done[seed as usize] {
                    continue;
                }
                let n0 = normals[seed as usize];
                let mut faces = vec![seed];
                done[seed as usize] = true;
                let mut sum = n0 * areas[seed as usize];
                let mut i = 0;
                while i < faces.len() {
                    let f = faces[i];
                    i += 1;
                    for &g in &adj[f as usize] {
                        if !done[g as usize] && normals[g as usize].dot(n0) >= cos {
                            done[g as usize] = true;
                            sum += normals[g as usize] * areas[g as usize];
                            faces.push(g);
                        }
                    }
                }
                let n = sum.normalize_or_zero();
                out.push((if n == V3::ZERO { n0 } else { n }, faces));
            }
            out
        }
    }
}

/// Unwrap `m`. `margin` is the gap around each island as a fraction of the texture.
pub fn unwrap(m: &mut Mesh, method: Method, margin: f64) {
    let nc = m.corners.len();
    let mut uv = vec![[0f32; 2]; nc];
    let Some((lo, hi)) = m.bbox() else {
        m.uvs = uv;
        return;
    };
    let ext = (hi - lo).max(V3::splat(1e-12));
    match method {
        Method::Planar { axis } => {
            let (a, b) = ((axis + 1) % 3, (axis + 2) % 3);
            let s = ext[a].max(ext[b]);
            for (c, &v) in m.corners.iter().enumerate() {
                let p = m.positions[v as usize];
                uv[c] = [((p[a] - lo[a]) / s) as f32, ((p[b] - lo[b]) / s) as f32];
            }
        }
        Method::Cylinder { axis } | Method::Sphere { axis } => {
            let (a, b) = ((axis + 1) % 3, (axis + 2) % 3);
            let c0 = (lo + hi) * 0.5;
            let sphere = matches!(method, Method::Sphere { .. });
            for f in 0..m.num_faces() {
                let (s, e) = (m.face_start[f] as usize, m.face_start[f + 1] as usize);
                let cen = m.face_centroid(f) - c0;
                let ref_u = cen[b].atan2(cen[a]) / std::f64::consts::TAU + 0.5;
                for c in s..e {
                    let p = m.positions[m.corners[c] as usize] - c0;
                    let r = (p[a] * p[a] + p[b] * p[b]).sqrt();
                    // On the axis the angle is undefined: borrow the face's.
                    let mut u = if r < ext.max_element() * 1e-9 { ref_u } else { p[b].atan2(p[a]) / std::f64::consts::TAU + 0.5 };
                    // Keep a face that straddles the seam in one piece.
                    if u - ref_u > 0.5 {
                        u -= 1.0;
                    } else if ref_u - u > 0.5 {
                        u += 1.0;
                    }
                    let v = if sphere {
                        let len = p.length().max(1e-300);
                        0.5 + (p[axis] / len).clamp(-1.0, 1.0).asin() / std::f64::consts::PI
                    } else {
                        (p[axis] + ext[axis] * 0.5) / ext[axis]
                    };
                    uv[c] = [u as f32, v as f32];
                }
            }
        }
        Method::Box | Method::Smart { .. } => {
            let ch = charts(m, method);
            // Project every chart and measure it.
            let mut boxes: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(ch.len()); // min u, min v, w, h
            let mut local: Vec<[f64; 2]> = vec![[0.0; 2]; nc];
            for (n, faces) in &ch {
                let (bu, bv) = basis(*n);
                let (mut l, mut h) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
                for &f in faces {
                    for c in m.face_start[f as usize] as usize..m.face_start[f as usize + 1] as usize {
                        let p = m.positions[m.corners[c] as usize];
                        let q = [p.dot(bu), p.dot(bv)];
                        local[c] = q;
                        for k in 0..2 {
                            l[k] = l[k].min(q[k]);
                            h[k] = h[k].max(q[k]);
                        }
                    }
                }
                boxes.push((l[0], l[1], (h[0] - l[0]).max(0.0), (h[1] - l[1]).max(0.0)));
            }
            let area: f64 = boxes.iter().map(|b| b.2 * b.3).sum::<f64>().max(1e-300);
            let longest = boxes.iter().map(|b| b.2.max(b.3)).fold(0.0, f64::max);
            let mut order: Vec<usize> = (0..ch.len()).collect();
            order.sort_by(|a, b| boxes[*b].3.partial_cmp(&boxes[*a].3).unwrap_or(std::cmp::Ordering::Equal));
            // Shelf packing; try a few row widths and keep the tightest square.
            let mut best: Option<(f64, Vec<(f64, f64)>)> = None;
            for k in 0..12 {
                let row_w = (area.sqrt() * (0.9 + 0.12 * k as f64)).max(longest);
                let pad = row_w * margin.clamp(0.0, 0.2);
                let (mut x, mut y, mut shelf_h, mut used_w) = (pad, pad, 0.0f64, 0.0f64);
                let mut place = vec![(0.0, 0.0); ch.len()];
                for &i in &order {
                    let (w, h) = (boxes[i].2, boxes[i].3);
                    if x + w + pad > row_w + 2.0 * pad && x > pad {
                        x = pad;
                        y += shelf_h + pad;
                        shelf_h = 0.0;
                    }
                    place[i] = (x, y);
                    x += w + pad;
                    used_w = used_w.max(x);
                    shelf_h = shelf_h.max(h);
                }
                let side = used_w.max(y + shelf_h + pad);
                if best.as_ref().map_or(true, |b| side < b.0) {
                    best = Some((side, place));
                }
            }
            let (side, place) = best.unwrap();
            let s = 1.0 / side.max(1e-300);
            for (ci, (_, faces)) in ch.iter().enumerate() {
                for &f in faces {
                    for c in m.face_start[f as usize] as usize..m.face_start[f as usize + 1] as usize {
                        uv[c] = [((local[c][0] - boxes[ci].0 + place[ci].0) * s) as f32, ((local[c][1] - boxes[ci].1 + place[ci].1) * s) as f32];
                    }
                }
            }
        }
    }
    m.uvs = uv;
}

/// Quality numbers for a mesh's UVs.
pub fn stats(m: &Mesh) -> Value {
    if !m.has_uvs() {
        return json!({"has_uvs": false});
    }
    let (tris, cor, src) = m.triangulate_corners();
    let nf = m.num_faces();
    // Islands: faces joined across an edge whose two ends have matching UVs on both sides.
    let mut dsu = Dsu::new(nf);
    let edges = m.edges();
    let corner_of = |f: u32, v: u32| -> usize {
        let s = m.face_start[f as usize] as usize;
        s + m.face(f as usize).iter().position(|x| *x == v).unwrap_or(0)
    };
    let same = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 1e-5 && (a[1] - b[1]).abs() < 1e-5;
    let mut seam_edges = 0usize;
    for e in edges.iter() {
        if e.len() == 2 {
            let (f, g) = (e[0].face, e[1].face);
            if same(m.uvs[corner_of(f, e[0].a)], m.uvs[corner_of(g, e[0].a)]) && same(m.uvs[corner_of(f, e[0].b)], m.uvs[corner_of(g, e[0].b)]) {
                dsu.union(f, g);
            } else {
                seam_edges += 1;
            }
        }
    }
    let mut roots = std::collections::HashSet::new();
    for f in 0..nf as u32 {
        roots.insert(dsu.find(f));
    }
    let (mut uv_area, mut area3, mut flipped, mut outside) = (0.0f64, 0.0f64, 0usize, false);
    let mut per: Vec<(f64, f64)> = Vec::with_capacity(tris.len());
    for (t, c) in tris.iter().zip(&cor) {
        let p: Vec<V3> = t.iter().map(|&v| m.positions[v as usize]).collect();
        let u: Vec<[f32; 2]> = c.iter().map(|&i| m.uvs[i as usize]).collect();
        let a3 = (p[1] - p[0]).cross(p[2] - p[0]).length() * 0.5;
        let a2 = ((u[1][0] - u[0][0]) as f64 * (u[2][1] - u[0][1]) as f64 - (u[1][1] - u[0][1]) as f64 * (u[2][0] - u[0][0]) as f64) * 0.5;
        if a2 < -1e-12 {
            flipped += 1;
        }
        outside |= u.iter().any(|x| x[0] < -1e-4 || x[0] > 1.0001 || x[1] < -1e-4 || x[1] > 1.0001);
        uv_area += a2.abs();
        area3 += a3;
        per.push((a2.abs(), a3));
    }
    let _ = src;
    let scale = uv_area / area3.max(1e-300);
    let (mut worst, mut weighted, mut stretched) = (1.0f64, 0.0f64, 0usize);
    for (a2, a3) in &per {
        if *a3 <= area3 * 1e-12 {
            continue;
        }
        let r = (a2 / a3) / scale.max(1e-300);
        let d = if r <= 1e-9 { 1e9 } else { r.max(1.0 / r) };
        worst = worst.max(d);
        weighted += d.min(1e3) * a3;
        if d > 2.0 {
            stretched += 1;
        }
    }
    let r3 = |x: f64| (x * 1000.0).round() / 1000.0;
    let mut v = json!({
        "has_uvs": true,
        "islands": roots.len(),
        "seam_edges": seam_edges,
        "coverage": r3(uv_area.min(9.999)),
        "area_distortion_mean": r3(weighted / area3.max(1e-300)),
        "area_distortion_max": r3(worst.min(1e6)),
        "stretched_triangles": stretched,
        "mirrored_triangles": flipped,
        "inside_unit_square": !outside,
    });
    let mut notes = Vec::new();
    if worst > 4.0 {
        notes.push("some faces get far more or less texture than others (area_distortion_max is the worst ratio); the smart method with a smaller angle, or the box method, evens it out");
    }
    if uv_area > 1.02 {
        notes.push("coverage above 1 means islands overlap; fine for tiling textures, wrong for baked or painted ones");
    }
    if uv_area < 0.35 {
        notes.push("less than 35% of the texture is used");
    }
    if !notes.is_empty() {
        v["notes"] = json!(notes);
    }
    v
}

/// Picture of the UV layout: islands filled, face edges drawn, the unit square framed.
pub fn layout(m: &Mesh, size: u32) -> Image {
    let s = size.clamp(128, 2048) as i32;
    let pad = 12;
    let mut img = Image::new((s + 2 * pad) as u32, (s + 2 * pad) as u32, [246, 246, 248]);
    let at = |u: [f32; 2]| -> (f32, f32) { (pad as f32 + u[0] * s as f32, pad as f32 + (1.0 - u[1]) * s as f32) };
    for i in 0..=8 {
        let c = pad + s * i / 8;
        let col = if i == 0 || i == 8 { [90, 90, 100] } else { [222, 222, 228] };
        img.line2d((c as f32, pad as f32), (c as f32, (pad + s) as f32), col);
        img.line2d((pad as f32, c as f32), ((pad + s) as f32, c as f32), col);
    }
    if !m.has_uvs() {
        return img;
    }
    let (_, cor, src) = m.triangulate_corners();
    for (c, f) in cor.iter().zip(&src) {
        let tint = crate::render::PALETTE[(m.face_tag.get(*f as usize).copied().unwrap_or(0) as usize) % 8];
        let col = [(150.0 + tint[0] * 90.0) as u8, (150.0 + tint[1] * 90.0) as u8, (150.0 + tint[2] * 90.0) as u8];
        img.fill_tri(at(m.uvs[c[0] as usize]), at(m.uvs[c[1] as usize]), at(m.uvs[c[2] as usize]), col);
    }
    for f in 0..m.num_faces() {
        let (a, b) = (m.face_start[f] as usize, m.face_start[f + 1] as usize);
        for c in a..b {
            let d = if c + 1 == b { a } else { c + 1 };
            img.line2d(at(m.uvs[c]), at(m.uvs[d]), [40, 44, 60]);
        }
    }
    img
}
