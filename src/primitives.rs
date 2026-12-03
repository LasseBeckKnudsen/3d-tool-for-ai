//! Primitive generators. All are Z-up, centred on the origin unless noted, with
//! outward-facing counter-clockwise faces and quads wherever a quad is natural.

use crate::mesh::{Mesh, V3};
use std::collections::HashMap;
use std::f64::consts::{PI, TAU};

/// Box with optional per-axis subdivisions.
pub fn cuboid(size: V3, seg: [u32; 3]) -> Mesh {
    let h = size * 0.5;
    let seg = [seg[0].max(1), seg[1].max(1), seg[2].max(1)];
    let mut m = Mesh::new();
    let mut lookup: HashMap<(u32, u32, u32), u32> = HashMap::new();
    let mut vert = |m: &mut Mesh, i: u32, j: u32, k: u32| -> u32 {
        *lookup.entry((i, j, k)).or_insert_with(|| {
            m.add_vert(V3::new(
                -h.x + size.x * i as f64 / seg[0] as f64,
                -h.y + size.y * j as f64 / seg[1] as f64,
                -h.z + size.z * k as f64 / seg[2] as f64,
            ))
        })
    };
    // For each axis, emit the two faces perpendicular to it.
    for axis in 0..3 {
        let (a, b) = ((axis + 1) % 3, (axis + 2) % 3);
        for side in 0..2 {
            for i in 0..seg[a] {
                for j in 0..seg[b] {
                    let mut q = [0u32; 4];
                    let cornersq = [(i, j), (i + 1, j), (i + 1, j + 1), (i, j + 1)];
                    for (n, &(ci, cj)) in cornersq.iter().enumerate() {
                        let mut ijk = [0u32; 3];
                        ijk[axis] = if side == 1 { seg[axis] } else { 0 };
                        ijk[a] = ci;
                        ijk[b] = cj;
                        q[n] = vert(&mut m, ijk[0], ijk[1], ijk[2]);
                    }
                    if side == 0 {
                        q.reverse();
                    }
                    m.push_face(&q);
                }
            }
        }
    }
    m
}

/// Flat grid in the XY plane facing +Z.
pub fn plane(size_x: f64, size_y: f64, seg_x: u32, seg_y: u32) -> Mesh {
    let (sx, sy) = (seg_x.max(1), seg_y.max(1));
    let mut m = Mesh::new();
    for j in 0..=sy {
        for i in 0..=sx {
            m.add_vert(V3::new(
                -size_x * 0.5 + size_x * i as f64 / sx as f64,
                -size_y * 0.5 + size_y * j as f64 / sy as f64,
                0.0,
            ));
        }
    }
    let w = sx + 1;
    for j in 0..sy {
        for i in 0..sx {
            m.push_face(&[j * w + i, j * w + i + 1, (j + 1) * w + i + 1, (j + 1) * w + i]);
        }
    }
    m
}

pub fn uv_sphere(radius: f64, segments: u32, rings: u32) -> Mesh {
    let (seg, rings) = (segments.max(3), rings.max(2));
    let mut m = Mesh::new();
    let top = m.add_vert(V3::new(0.0, 0.0, radius));
    for r in 1..rings {
        let phi = PI * r as f64 / rings as f64;
        for s in 0..seg {
            let th = TAU * s as f64 / seg as f64;
            m.add_vert(V3::new(radius * phi.sin() * th.cos(), radius * phi.sin() * th.sin(), radius * phi.cos()));
        }
    }
    let bottom = m.add_vert(V3::new(0.0, 0.0, -radius));
    let ring = |r: u32, s: u32| 1 + (r - 1) * seg + (s % seg);
    for s in 0..seg {
        m.push_face(&[top, ring(1, s), ring(1, s + 1)]);
    }
    for r in 1..rings - 1 {
        for s in 0..seg {
            m.push_face(&[ring(r, s), ring(r + 1, s), ring(r + 1, s + 1), ring(r, s + 1)]);
        }
    }
    for s in 0..seg {
        m.push_face(&[bottom, ring(rings - 1, s + 1), ring(rings - 1, s)]);
    }
    m
}

pub fn icosphere(radius: f64, subdivisions: u32) -> Mesh {
    let t = (1.0 + 5f64.sqrt()) / 2.0;
    let mut pos: Vec<V3> = [
        (-1.0, t, 0.0), (1.0, t, 0.0), (-1.0, -t, 0.0), (1.0, -t, 0.0),
        (0.0, -1.0, t), (0.0, 1.0, t), (0.0, -1.0, -t), (0.0, 1.0, -t),
        (t, 0.0, -1.0), (t, 0.0, 1.0), (-t, 0.0, -1.0), (-t, 0.0, 1.0),
    ]
    .iter()
    .map(|&(x, y, z)| V3::new(x, y, z).normalize())
    .collect();
    let mut tris: Vec<[u32; 3]> = vec![
        [0, 11, 5], [0, 5, 1], [0, 1, 7], [0, 7, 10], [0, 10, 11],
        [1, 5, 9], [5, 11, 4], [11, 10, 2], [10, 7, 6], [7, 1, 8],
        [3, 9, 4], [3, 4, 2], [3, 2, 6], [3, 6, 8], [3, 8, 9],
        [4, 9, 5], [2, 4, 11], [6, 2, 10], [8, 6, 7], [9, 8, 1],
    ];
    for _ in 0..subdivisions.min(7) {
        let mut mid: HashMap<(u32, u32), u32> = HashMap::new();
        let mut next = Vec::with_capacity(tris.len() * 4);
        let mut midpoint = |pos: &mut Vec<V3>, a: u32, b: u32| -> u32 {
            let key = (a.min(b), a.max(b));
            *mid.entry(key).or_insert_with(|| {
                pos.push(((pos[a as usize] + pos[b as usize]) * 0.5).normalize());
                (pos.len() - 1) as u32
            })
        };
        for t in &tris {
            let ab = midpoint(&mut pos, t[0], t[1]);
            let bc = midpoint(&mut pos, t[1], t[2]);
            let ca = midpoint(&mut pos, t[2], t[0]);
            next.push([t[0], ab, ca]);
            next.push([t[1], bc, ab]);
            next.push([t[2], ca, bc]);
            next.push([ab, bc, ca]);
        }
        tris = next;
    }
    for p in &mut pos {
        *p *= radius;
    }
    Mesh::from_faces(pos, &tris)
}

/// Cone frustum along Z: `r_bottom` at -depth/2, `r_top` at +depth/2. A zero radius
/// collapses that end to a single apex vertex. Covers cylinders and cones.
pub fn frustum(r_bottom: f64, r_top: f64, depth: f64, segments: u32, caps: bool) -> Mesh {
    let seg = segments.max(3);
    let mut m = Mesh::new();
    let hz = depth * 0.5;
    let ring = |m: &mut Mesh, r: f64, z: f64| -> Vec<u32> {
        if r <= 1e-12 {
            vec![m.add_vert(V3::new(0.0, 0.0, z))]
        } else {
            (0..seg)
                .map(|s| {
                    let th = TAU * s as f64 / seg as f64;
                    m.add_vert(V3::new(r * th.cos(), r * th.sin(), z))
                })
                .collect()
        }
    };
    let bot = ring(&mut m, r_bottom, -hz);
    let top = ring(&mut m, r_top, hz);
    for s in 0..seg as usize {
        let s1 = (s + 1) % seg as usize;
        match (bot.len() > 1, top.len() > 1) {
            (true, true) => m.push_face(&[bot[s], bot[s1], top[s1], top[s]]),
            (true, false) => m.push_face(&[bot[s], bot[s1], top[0]]),
            (false, true) => m.push_face(&[bot[0], top[s1], top[s]]),
            (false, false) => {}
        }
    }
    if caps {
        if bot.len() > 1 {
            let mut b = bot.clone();
            b.reverse();
            m.push_face(&b);
        }
        if top.len() > 1 {
            m.push_face(&top);
        }
    }
    m
}

pub fn torus(major_radius: f64, minor_radius: f64, major_segments: u32, minor_segments: u32) -> Mesh {
    let (ms, ns) = (major_segments.max(3), minor_segments.max(3));
    let mut m = Mesh::new();
    for i in 0..ms {
        let th = TAU * i as f64 / ms as f64;
        for j in 0..ns {
            let ph = TAU * j as f64 / ns as f64;
            let r = major_radius + minor_radius * ph.cos();
            m.add_vert(V3::new(r * th.cos(), r * th.sin(), minor_radius * ph.sin()));
        }
    }
    for i in 0..ms {
        for j in 0..ns {
            let (i1, j1) = ((i + 1) % ms, (j + 1) % ns);
            m.push_face(&[i * ns + j, i1 * ns + j, i1 * ns + j1, i * ns + j1]);
        }
    }
    m
}

/// Capsule along Z. `depth` is the length of the cylindrical section.
pub fn capsule(radius: f64, depth: f64, segments: u32, rings: u32) -> Mesh {
    let (seg, rings) = (segments.max(3), rings.max(1));
    let mut profile = Vec::new();
    for r in 0..=rings {
        let a = -PI / 2.0 + (PI / 2.0) * r as f64 / rings as f64;
        profile.push((radius * a.cos(), -depth * 0.5 + radius * a.sin()));
    }
    for r in 0..=rings {
        let a = (PI / 2.0) * r as f64 / rings as f64;
        profile.push((radius * a.cos(), depth * 0.5 + radius * a.sin()));
    }
    lathe(&profile, seg, 360.0, true, false)
}

/// Revolve a profile of (radius, z) points around the Z axis. Points with radius 0
/// become a single pole vertex. For a full turn the open ends are capped when `caps`
/// is set; for a partial turn the two end sections are also closed.
/// List the profile from bottom to top with the surface on its outer side.
pub fn lathe(profile: &[(f64, f64)], segments: u32, angle_deg: f64, caps: bool, closed: bool) -> Mesh {
    let seg = segments.max(3) as usize;
    let full = angle_deg.abs() >= 360.0 - 1e-9;
    let steps = if full { seg } else { seg + 1 };
    let sweep = angle_deg.clamp(-360.0, 360.0).to_radians();
    let mut m = Mesh::new();
    // rows[i] holds the vertex ids of profile point i for every step (1 entry when on the axis).
    let mut rows: Vec<Vec<u32>> = Vec::new();
    for &(r, z) in profile {
        if r.abs() <= 1e-12 {
            rows.push(vec![m.add_vert(V3::new(0.0, 0.0, z))]);
        } else {
            rows.push(
                (0..steps)
                    .map(|s| {
                        let th = sweep * s as f64 / seg as f64;
                        m.add_vert(V3::new(r * th.cos(), r * th.sin(), z))
                    })
                    .collect(),
            );
        }
    }
    let at = |row: &Vec<u32>, s: usize| if row.len() == 1 { row[0] } else { row[s % row.len()] };
    let spans = if closed { profile.len() } else { profile.len().saturating_sub(1) };
    for i in 0..spans {
        let (a, b) = (&rows[i], &rows[(i + 1) % rows.len()]);
        for s in 0..seg {
            let s1 = s + 1;
            if !full && s1 >= steps {
                break;
            }
            let quad = [at(a, s), at(a, s1), at(b, s1), at(b, s)];
            let mut f: Vec<u32> = Vec::with_capacity(4);
            for v in quad {
                if !f.contains(&v) {
                    f.push(v);
                }
            }
            if f.len() >= 3 {
                m.push_face(&f);
            }
        }
    }
    if closed && !full {
        // The profile is already a closed outline: it is its own end section.
        let mut start: Vec<u32> = rows.iter().map(|r| at(r, 0)).collect();
        let mut end: Vec<u32> = rows.iter().map(|r| if r.len() == 1 { r[0] } else { r[steps - 1] }).collect();
        dedup_ring(&mut start);
        dedup_ring(&mut end);
        if start.len() >= 3 {
            m.push_face(&start);
            end.reverse();
            m.push_face(&end);
        }
    } else if caps && !closed && profile.len() >= 2 {
        if full {
            let first = &rows[0];
            if first.len() > 1 {
                let mut c = first.clone();
                c.reverse();
                m.push_face(&c);
            }
            let last = &rows[rows.len() - 1];
            if last.len() > 1 {
                m.push_face(last);
            }
        } else {
            // Close the two cut sections and the axis-facing ends with profile-shaped polygons.
            let mut start: Vec<u32> = rows.iter().map(|r| at(r, 0)).collect();
            let mut end: Vec<u32> = rows.iter().map(|r| if r.len() == 1 { r[0] } else { r[steps - 1] }).collect();
            let on_axis_first = rows[0].len() == 1;
            let on_axis_last = rows[rows.len() - 1].len() == 1;
            if !(on_axis_first && on_axis_last) {
                // Add axis points so the section is a closed polygon.
                let z0 = profile[0].1;
                let z1 = profile[profile.len() - 1].1;
                let a1 = if on_axis_last { None } else { Some(m.add_vert(V3::new(0.0, 0.0, z1))) };
                let a0 = if on_axis_first { None } else { Some(m.add_vert(V3::new(0.0, 0.0, z0))) };
                for sec in [&mut start, &mut end] {
                    if let Some(a) = a1 {
                        sec.push(a);
                    }
                    if let Some(a) = a0 {
                        sec.push(a);
                    }
                }
                // Top and bottom fans between the axis point and the open rims.
                if let Some(a) = a1 {
                    let row = &rows[rows.len() - 1];
                    let mut f = vec![a];
                    f.extend(row.iter().copied());
                    m.push_face(&f);
                }
                if let Some(a) = a0 {
                    let row = &rows[0];
                    let mut f = vec![a];
                    f.extend(row.iter().rev().copied());
                    m.push_face(&f);
                }
            }
            dedup_ring(&mut start);
            dedup_ring(&mut end);
            if start.len() >= 3 {
                m.push_face(&start);
            }
            if end.len() >= 3 {
                end.reverse();
                m.push_face(&end);
            }
        }
    }
    if sweep < 0.0 {
        m.flip();
    }
    // A profile listed top to bottom would come out inverted; fix by orientation.
    if m.signed_volume() < 0.0 {
        m.flip();
    }
    m
}

fn dedup_ring(r: &mut Vec<u32>) {
    r.dedup();
    while r.len() > 1 && r[0] == r[r.len() - 1] {
        r.pop();
    }
}

/// Extrude a closed 2D polygon (XY) along Z from 0 to `height`. Winding is fixed automatically.
pub fn prism(points: &[(f64, f64)], height: f64) -> Mesh {
    let mut pts: Vec<(f64, f64)> = points.to_vec();
    let area: f64 = (0..pts.len())
        .map(|i| {
            let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
            a.0 * b.1 - b.0 * a.1
        })
        .sum();
    if area < 0.0 {
        pts.reverse();
    }
    let n = pts.len() as u32;
    let mut m = Mesh::new();
    for &(x, y) in &pts {
        m.add_vert(V3::new(x, y, 0.0));
    }
    for &(x, y) in &pts {
        m.add_vert(V3::new(x, y, height));
    }
    let bottom: Vec<u32> = (0..n).rev().collect();
    let top: Vec<u32> = (n..2 * n).collect();
    m.push_face(&bottom);
    m.push_face(&top);
    for i in 0..n {
        let j = (i + 1) % n;
        m.push_face(&[i, j, n + j, n + i]);
    }
    if height < 0.0 {
        m.flip();
    }
    m
}

/// Sweep a circle of `radius` along a polyline to make a tube (pipes, handles, limbs).
pub fn tube(path: &[V3], radii: &[f64], segments: u32, closed: bool, caps: bool) -> Mesh {
    tube_flat(path, radii, segments, closed, caps, 1.0, None)
}

/// Tube whose cross-section is an ellipse: `flat` is thickness / width, `wide` the direction the width runs in.
pub fn tube_flat(path: &[V3], radii: &[f64], segments: u32, closed: bool, caps: bool, flat: f64, wide: Option<V3>) -> Mesh {
    let seg = segments.max(3);
    let n = path.len();
    let mut m = Mesh::new();
    if n < 2 {
        return m;
    }
    // Parallel-transport frames so the ring does not twist.
    let tangent = |i: usize| -> V3 {
        let prev = if i == 0 { if closed { path[n - 1] } else { path[0] } } else { path[i - 1] };
        let next = if i == n - 1 { if closed { path[0] } else { path[n - 1] } } else { path[i + 1] };
        (next - prev).normalize_or_zero()
    };
    let t0 = tangent(0);
    // Width runs level and square to the path, so a ribbon that leans outward faces up and out like a leaf.
    let mut normal = if t0.z.abs() < 0.9995 { t0.cross(V3::Z).normalize() } else { V3::X };
    let mut prev_t = t0;
    for i in 0..n {
        let t = tangent(i);
        let axis = prev_t.cross(t);
        if axis.length() > 1e-12 {
            let ang = prev_t.dot(t).clamp(-1.0, 1.0).acos();
            let q = glam::DQuat::from_axis_angle(axis.normalize(), ang);
            normal = q * normal;
        }
        normal = (normal - t * normal.dot(t)).normalize_or_zero();
        if let Some(w) = wide {
            let w = w - t * w.dot(t);
            if w.length() > 1e-6 {
                normal = w.normalize();
            }
        }
        let binormal = t.cross(normal) * flat;
        // Widen the ring at corners so the tube keeps its radius through bends.
        for s in 0..seg {
            let a = TAU * s as f64 / seg as f64;
            m.add_vert(path[i] + (normal * a.cos() + binormal * a.sin()) * radii[i.min(radii.len() - 1)]);
        }
        prev_t = t;
    }
    let rings = if closed { n } else { n - 1 };
    for i in 0..rings as u32 {
        let i1 = (i + 1) % n as u32;
        for s in 0..seg {
            let s1 = (s + 1) % seg;
            m.push_face(&[i * seg + s, i * seg + s1, i1 * seg + s1, i1 * seg + s]);
        }
    }
    if caps && !closed {
        let first: Vec<u32> = (0..seg).rev().collect();
        let last: Vec<u32> = (0..seg).map(|s| (n as u32 - 1) * seg + s).collect();
        m.push_face(&first);
        m.push_face(&last);
    }
    if m.signed_volume() < 0.0 {
        m.flip();
    }
    m
}
