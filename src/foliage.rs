//! Smart foliage: many small leaf cards over a crown shape, shaded with the shape's own smooth normals
//! (the "normal transfer" trick used for game trees and bushes), so the leaves give a ragged, leafy
//! outline while the light falls over the crown as one soft mass.

use crate::handlers::{done, err, expand_names, guard};
use crate::material::shell_normal;
use crate::mesh::{Mesh, V3};
use crate::primitives as prim;
use crate::session::{Args, KilnError, Session, R};
use serde_json::{json, Value};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next()
    }
}

/// The premade leaf shapes, in the order the docs list them.
pub const LEAVES: &[(&str, &str)] = &[
    ("diamond", "4-sided low-poly leaf, 2 triangles: the cheapest, for distant or very stylised trees"),
    ("oval", "plain oval leaf, 4 triangles: beech, apple, most broadleaf trees and bushes"),
    ("pointed", "long narrow leaf, 4 triangles: willow, bamboo, olive, oleander"),
    ("round", "broad round leaf, 6 triangles: birch, aspen, lime, coin plants"),
    ("heart", "heart shape, 8 triangles: lime, ivy-like climbers, redbud"),
    ("maple", "five pointed lobes, 10 triangles: maple, plane tree"),
    ("oak", "wavy lobed edge, 12 triangles: oak"),
    ("petal", "widest near the tip, 6 triangles: flower petals, hydrangea and blossom clusters"),
    ("needle", "thin needle, 2 triangles: pine and spruce tufts, rosemary"),
    ("blade", "grass blade, 3 triangles: grass, reeds, sedges"),
    ("fan", "fan, 6 triangles: ginkgo, fan palm, fern tips"),
    ("sprig", "three oval leaves from one twig, 12 triangles: dense hedges and box bushes with fewer cards"),
];

/// Outline of one leaf preset in leaf space: base at (0,0), tip toward +y (length 1), width along x.
/// Returns polygons and whether each must be fanned from its centre (not convex).
fn leaf_polys(kind: &str) -> Option<Vec<(Vec<(f64, f64)>, bool)>> {
    let mirror = |right: &[(f64, f64)]| -> Vec<(f64, f64)> {
        let mut p = vec![(0.0, 0.0)];
        p.extend(right.iter().copied());
        p.push((0.0, 1.0));
        p.extend(right.iter().rev().map(|&(x, y)| (-x, y)));
        p
    };
    let star = |n: usize, outer: f64, inner: f64, cy: f64, sy: f64| -> Vec<(f64, f64)> {
        // Lobes spread over the upper 300 degrees, the stem notch at the bottom.
        let mut p = vec![(0.0, 0.0)];
        let k = n * 2 - 1;
        for i in 0..=k {
            let t = -150.0 + 300.0 * i as f64 / k as f64;
            let r = if i % 2 == 0 { inner } else { outer };
            let a = (90.0 - t).to_radians();
            p.push((r * a.cos() * 0.5, cy + r * a.sin() * sy));
        }
        p
    };
    Some(match kind {
        "diamond" => vec![(mirror(&[(0.36, 0.42)]), false)],
        "oval" => vec![(mirror(&[(0.28, 0.22), (0.3, 0.64)]), false)],
        "pointed" => vec![(mirror(&[(0.15, 0.25), (0.12, 0.64)]), false)],
        "round" => vec![(mirror(&[(0.34, 0.12), (0.46, 0.45), (0.34, 0.82)]), false)],
        "heart" => vec![(vec![(0.0, 0.12), (0.26, 0.0), (0.44, 0.2), (0.38, 0.58), (0.0, 1.0), (-0.38, 0.58), (-0.44, 0.2), (-0.26, 0.0)], true)],
        "maple" => vec![(star(5, 1.0, 0.42, 0.45, 0.6), true)],
        "oak" => vec![(mirror(&[(0.2, 0.12), (0.12, 0.25), (0.3, 0.4), (0.17, 0.55), (0.3, 0.7), (0.14, 0.86)]), true)],
        "petal" => vec![(mirror(&[(0.2, 0.18), (0.4, 0.62), (0.3, 0.9)]), false)],
        "needle" => vec![(mirror(&[(0.035, 0.5)]), false)],
        "blade" => vec![(vec![(-0.07, 0.0), (0.07, 0.0), (0.045, 0.62), (0.0, 1.0), (-0.045, 0.62)], false)],
        "fan" => {
            let mut p = vec![(0.0, 0.0)];
            for i in 0..7 {
                let a = (90.0 - 55.0 + 110.0 * i as f64 / 6.0).to_radians();
                let r = if i % 2 == 0 { 0.82 } else { 1.0 };
                p.push((r * a.cos(), r * a.sin()));
            }
            vec![(p, false)]
        }
        "sprig" => {
            let leaf = mirror(&[(0.28, 0.22), (0.3, 0.64)]);
            [-38.0f64, 0.0, 38.0]
                .iter()
                .map(|deg| {
                    let (s, c) = deg.to_radians().sin_cos();
                    let sc = if *deg == 0.0 { 0.62 } else { 0.55 };
                    (leaf.iter().map(|&(x, y)| ((x * c - y * s) * sc, (x * s + y * c) * sc + if *deg == 0.0 { 0.38 } else { 0.0 })).collect(), false)
                })
                .collect()
        }
        _ => return None,
    })
}

/// One leaf preset as a small mesh: folded a little along the midrib and curled back at the tip,
/// so the silhouette is not paper-flat. Base at the origin, tip along +Y, face along +Z.
pub fn leaf_mesh(kind: &str, width: f64) -> Option<Mesh> {
    let mut m = Mesh::new();
    for (poly, fan) in leaf_polys(kind)? {
        let b = m.positions.len() as u32;
        for &(x, y) in &poly {
            m.add_vert(V3::new(x * width, y, -x.abs() * width * 0.25 - 0.12 * y * y));
        }
        let n = poly.len() as u32;
        if fan {
            let (cx, cy) = poly.iter().fold((0.0, 0.0), |s, p| (s.0 + p.0, s.1 + p.1));
            let (cx, cy) = (cx / n as f64, cy / n as f64);
            let c = m.add_vert(V3::new(cx * width, cy, 0.04 - 0.12 * cy * cy));
            for i in 0..n {
                m.push_face(&[b + i, b + (i + 1) % n, c]);
            }
        } else {
            for i in 1..n - 1 {
                m.push_face(&[b, b + i, b + i + 1]);
            }
        }
    }
    Some(m)
}

fn leaf_area(m: &Mesh) -> f64 {
    (0..m.num_faces()).map(|f| m.face_area(f)).sum()
}

/// Leaf cards over a set of shapes. `shell` are the shading ellipsoids, `surf` the surfaces to sample.
pub struct Spec {
    pub leaf: String,
    pub width: f64,
    pub size: (f64, f64),
    /// True when `size` is a share of the nearest crown volume's radius, not a length.
    pub relative: bool,
    /// With `on`: one leaf scale for the whole crown (its pieces can be tiny tufts).
    pub size_ref: Option<f64>,
    pub count: Option<usize>,
    pub density: f64,
    pub depth: f64,
    pub tilt: f64,
    pub droop: f64,
    pub mix: f64,
    pub seed: u64,
    /// "shingle": evenly spaced leaves laid down the surface like scales, tips out and down, lighter on top.
    /// "random": scattered at random depth and angle.
    pub arrange: String,
    pub lift: f64,
}

/// Builds the two leaf meshes (main tone, second tone). Returns them with the leaf count.
pub fn grow(spec: &Spec, shell: &[[f64; 6]], surf: &[Mesh]) -> Result<(Mesh, Mesh, usize, f64), String> {
    let leaf = leaf_mesh(&spec.leaf, spec.width).ok_or_else(|| format!("unknown leaf '{}'. Choose one of: {}", spec.leaf, LEAVES.iter().map(|l| l.0).collect::<Vec<_>>().join(", ")))?;
    let inside_other = |p: V3, own: Option<usize>| {
        shell.iter().enumerate().any(|(k, e)| {
            if Some(k) == own {
                return false;
            }
            let q = (p - V3::new(e[0], e[1], e[2])) / V3::new(e[3], e[4], e[5]).max(V3::splat(1e-9));
            q.length() < 0.88
        })
    };
    // Area-weighted triangles of every surface, tagged with the surface they came from.
    let mut cum = vec![];
    let mut tris = vec![];
    let mut total = 0.0;
    for (si, m) in surf.iter().enumerate() {
        let (t, _, _) = m.triangulate_corners();
        for t in t {
            let (p0, p1, p2) = (m.positions[t[0] as usize], m.positions[t[1] as usize], m.positions[t[2] as usize]);
            let c = (p0 + p1 + p2) / 3.0;
            if surf.len() == shell.len() && inside_other(c, Some(si)) {
                continue;
            }
            total += (p1 - p0).cross(p2 - p0).length() * 0.5;
            cum.push(total);
            tris.push((p0, p1, p2));
        }
    }
    if total <= 0.0 {
        return Err("there is no free surface to put leaves on".into());
    }
    // Leaf size near a point: the nearest crown volume sets the scale when no size is given, so small
    // clumps get small leaves and the big mass big ones.
    let local = |p: V3| -> f64 {
        if !spec.relative {
            return 1.0;
        }
        if let Some(r) = spec.size_ref {
            return r;
        }
        shell
            .iter()
            .map(|e| {
                let q = (p - V3::new(e[0], e[1], e[2])) / V3::new(e[3], e[4], e[5]).max(V3::splat(1e-9));
                (q.length(), (e[3] + e[4] + e[5]) / 3.0)
            })
            .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap())
            .map_or(1.0, |x| x.1)
    };
    let mean_r = if let (true, Some(r)) = (spec.relative, spec.size_ref) { r } else if spec.relative { shell.iter().map(|e| (e[3] + e[4] + e[5]) / 3.0).sum::<f64>() / shell.len().max(1) as f64 } else { 1.0 };
    let mean = 0.5 * (spec.size.0 + spec.size.1) * mean_r;
    let per = leaf_area(&leaf).max(1e-6) * mean * mean;
    let shingle = spec.arrange != "random";
    let mut rng = Rng(spec.seed.wrapping_mul(0x9E3779B97F4A7C15).wrapping_add(0xF011A6E));
    let pick = |rng: &mut Rng| -> (V3, V3) {
        let r = rng.range(0.0, total);
        let ti = cum.partition_point(|c| *c < r).min(tris.len() - 1);
        let (p0, p1, p2) = tris[ti];
        let (mut u, mut v) = (rng.next(), rng.next());
        if u + v > 1.0 {
            u = 1.0 - u;
            v = 1.0 - v;
        }
        let p = p0 + (p1 - p0) * u + (p2 - p0) * v;
        let mut n = shell_normal(shell, p);
        if n == V3::ZERO {
            n = (p1 - p0).cross(p2 - p0).normalize_or_zero();
        }
        (p, n)
    };
    // Where the leaves go. Shingle: blue-noise spacing (no two leaf centres closer than about half a
    // leaf), so the leaves sit in an even, overlapping cover like the scales of a cone; random: plain.
    let mut spots: Vec<(V3, V3)> = vec![];
    if shingle {
        // Spacing follows how much of its length a leaf covers: lacy shapes (maple, star) sit closer.
        let fill = (leaf_area(&leaf).sqrt() * 0.62 * spec.width.sqrt()).clamp(0.22, 0.6);
        let gap = mean * fill / spec.density.sqrt();
        let gap_at = |p: V3| 0.5 * (spec.size.0 + spec.size.1) * local(p) * fill / spec.density.sqrt();
        let want = spec.count.unwrap_or(usize::MAX);
        let max_r = if let (true, Some(r)) = (spec.relative, spec.size_ref) { r } else if spec.relative { shell.iter().map(|e| (e[3] + e[4] + e[5]) / 3.0).fold(0.0, f64::max) } else { 1.0 };
        let cell = (0.5 * (spec.size.0 + spec.size.1) * max_r * fill / spec.density.sqrt()).max(gap).max(1e-9);
        let mut grid: std::collections::HashMap<(i64, i64, i64), Vec<V3>> = std::collections::HashMap::new();
        let key = |p: V3| ((p.x / cell).floor() as i64, (p.y / cell).floor() as i64, (p.z / cell).floor() as i64);
        let tries = ((total / (gap * gap)) * 12.0) as usize + 200;
        for _ in 0..tries.min(400_000) {
            if spots.len() >= want {
                break;
            }
            let (p, n) = pick(&mut rng);
            let k = key(p);
            let mut ok = true;
            'near: for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        if let Some(l) = grid.get(&(k.0 + dx, k.1 + dy, k.2 + dz)) {
                            if l.iter().any(|q| (*q - p).length() < gap_at(p)) {
                                ok = false;
                                break 'near;
                            }
                        }
                    }
                }
            }
            if ok {
                grid.entry(k).or_default().push(p);
                spots.push((p, n));
            }
        }
        // Fill pass: any surface point farther than a leaf's reach from every leaf centre is a hole that
        // would show the inside; put a leaf there.
        if spec.count.is_none() {
            let reach = |p: V3| 0.5 * (spec.size.0 + spec.size.1) * local(p) * (leaf_area(&leaf) / std::f64::consts::PI).sqrt() * 1.05;
            for _ in 0..(tries / 3) {
                let (p, n) = pick(&mut rng);
                let k = key(p);
                let r = reach(p);
                let span = (r / cell).ceil() as i64;
                let mut hit = false;
                'f: for dx in -span..=span {
                    for dy in -span..=span {
                        for dz in -span..=span {
                            if let Some(l) = grid.get(&(k.0 + dx, k.1 + dy, k.2 + dz)) {
                                if l.iter().any(|q| (*q - p).length() < r) {
                                    hit = true;
                                    break 'f;
                                }
                            }
                        }
                    }
                }
                if !hit {
                    grid.entry(k).or_default().push(p);
                    spots.push((p, n));
                }
            }
        }
    } else {
        let count = spec.count.unwrap_or_else(|| (total * spec.density * 1.25 / per).round() as usize).clamp(1, 20_000);
        for _ in 0..count {
            spots.push(pick(&mut rng));
        }
    }
    let count = spots.len();
    guard("foliage", count * leaf.num_faces()).map_err(|e| e.message)?;
    let (mut a, mut b) = (Mesh::new(), Mesh::new());
    let mut covered = 0.0;
    let unit = leaf_area(&leaf);
    for (surf_p, n) in spots {
        let size = rng.range(spec.size.0, spec.size.1) * local(surf_p);
        let (pos, z, y, light);
        if shingle {
            // Tip runs down the surface (away from the top of the crown) and lifts off it by `lift`.
            let mut t = -V3::Z - n * (-V3::Z).dot(n);
            if t.length() < 0.25 {
                // Near the top: radiate out from the crown's highest point.
                let r = V3::new(n.x, n.y, 0.0);
                t = if r.length() > 1e-3 { r } else { V3::new(rng.range(-1.0, 1.0), rng.range(-1.0, 1.0), 0.0) };
                t = t - n * t.dot(n);
            }
            let t = t.normalize_or_zero();
            let side = n.cross(t);
            let turn = rng.range(-spec.tilt, spec.tilt).to_radians() * 0.5;
            let t = (t * turn.cos() + side * turn.sin()).normalize_or_zero();
            // Flatter on top, so the crown's upper outline stays tidy.
            let l = ((spec.lift + rng.range(-8.0, 8.0)) * (1.0 - 0.55 * n.z.max(0.0))).to_radians();
            let yy = (t * l.cos() + n * l.sin()).normalize_or_zero();
            let zz = (n * l.cos() - t * l.sin()).normalize_or_zero();
            let yy = (yy - V3::Z * spec.droop * 0.3).normalize_or_zero();
            pos = surf_p - n * size * spec.depth * 0.3 * rng.next();
            z = zz;
            y = (yy - zz * yy.dot(zz)).normalize_or_zero();
            // Leaves facing the sky catch the light: the second, paler tone goes mostly on top.
            let up = ((n.z + 0.15) / 0.9).clamp(0.0, 1.0);
            light = rng.next() < spec.mix * 2.2 * up * up;
        } else {
            pos = surf_p - n * size * spec.depth * rng.next();
            let tr = spec.tilt.to_radians();
            let jitter = V3::new(rng.range(-1.0, 1.0), rng.range(-1.0, 1.0), rng.range(-1.0, 1.0)) * tr.sin();
            let zz = (n + jitter).normalize_or_zero();
            let zz = if zz == V3::ZERO { V3::Z } else { zz };
            let helper = if zz.z.abs() < 0.95 { V3::Z } else { V3::X };
            let (e1, e2) = (helper.cross(zz).normalize(), zz.cross(helper.cross(zz).normalize()));
            let ang = rng.range(0.0, std::f64::consts::TAU);
            let mut yy = e1 * ang.cos() + e2 * ang.sin();
            yy = (yy - V3::Z * spec.droop * 1.5).normalize_or_zero();
            yy = (yy - zz * yy.dot(zz)).normalize_or_zero();
            z = zz;
            y = if yy == V3::ZERO { e1 } else { yy };
            light = rng.next() < spec.mix;
        }
        covered += unit * size * size;
        let x = y.cross(z);
        // The stem end tucks under the leaf above it.
        let base = pos - y * size * if shingle { 0.5 } else { 0.3 };
        let mut c = leaf.clone();
        for p in &mut c.positions {
            *p = base + (x * p.x + y * p.y + z * p.z) * size;
        }
        if light {
            b.append(&c);
        } else {
            a.append(&c);
        }
    }
    Ok((a, b, count, covered / total))
}

fn ellipsoids(a: &Args) -> Result<Vec<[f64; 6]>, KilnError> {
    let Some(v) = a.get("crown") else { return Ok(vec![]) };
    let bad = || err("E_PARAM", "foliage: 'crown' must be a list of {\"center\":[x,y,z],\"size\":[rx,ry,rz]}");
    let mut out = vec![];
    for c in v.as_array().ok_or_else(bad)? {
        let (cc, sz) = (c.get("center").and_then(crate::session::parse_vec3).ok_or_else(bad)?, c.get("size").and_then(crate::session::parse_vec3).ok_or_else(bad)?);
        out.push([cc.x, cc.y, cc.z, sz.x.abs().max(1e-6), sz.y.abs().max(1e-6), sz.z.abs().max(1e-6)]);
    }
    Ok(out)
}

fn ellipsoid_mesh(e: &[f64; 6], sub: u32) -> Mesh {
    let mut m = prim::icosphere(1.0, sub);
    for p in &mut m.positions {
        *p = V3::new(p.x * e[3] + e[0], p.y * e[4] + e[1], p.z * e[5] + e[2]);
    }
    m
}

fn box_of(m: &Mesh) -> Option<[f64; 6]> {
    let (lo, hi) = m.bbox()?;
    Some([lo.x, lo.y, lo.z, hi.x, hi.y, hi.z])
}

/// Give an object the foliage shell shading.
pub fn set_shell(s: &mut Session, name: &str, shell: &[[f64; 6]], double_sided: bool) {
    if let Some(i) = s.scene.index(name) {
        let b = box_of(&s.scene.objects[i].1.mesh);
        let o = &mut s.scene.objects[i].1;
        o.mat.normal_shell = shell.to_vec();
        o.mat.shell_box = b;
        o.shade = Some(180.0);
        if double_sided {
            o.mat.double_sided = true;
        }
    }
}

pub fn spec_from(a: &Args, mean_radius: f64) -> Result<Spec, KilnError> {
    let size = match a.get("size") {
        None => (0.42, 0.58),
        Some(v) if v.is_number() => (v.as_f64().unwrap() * 0.85, v.as_f64().unwrap() * 1.15),
        Some(v) => v.as_array().filter(|l| l.len() == 2).and_then(|l| Some((l[0].as_f64()?, l[1].as_f64()?))).ok_or_else(|| err("E_PARAM", "foliage: 'size' must be a number or [min, max]"))?,
    };
    if size.0 <= 0.0 || size.1 < size.0 {
        return Err(err("E_PARAM", "foliage: 'size' must be positive"));
    }
    let relative = !a.has("size");
    let _ = mean_radius;
    Ok(Spec {
        size_ref: None,
        relative,
        leaf: a.str("leaf")?.unwrap_or("oval").to_string(),
        width: a.num_or("width", 1.0)?.clamp(0.2, 3.0),
        size,
        count: a.get("count").and_then(|c| c.as_u64()).map(|c| c as usize),
        density: a.num_or("density", 1.0)?.clamp(0.05, 6.0),
        depth: a.num_or("depth", 0.5)?.clamp(0.0, 3.0),
        tilt: a.num_or("tilt", 35.0)?.clamp(0.0, 90.0),
        droop: a.num_or("droop", 0.25)?.clamp(0.0, 1.0),
        mix: a.num_or("mix", 0.3)?.clamp(0.0, 1.0),
        seed: a.int_or("seed", 1)? as u64,
        arrange: match a.str("arrange")? {
            None | Some("shingle") => "shingle".to_string(),
            Some("random") => "random".to_string(),
            Some(o) => return Err(err("E_PARAM", format!("foliage: arrange must be \"shingle\" or \"random\", got \"{o}\""))),
        },
        lift: a.num_or("lift", 22.0)?.clamp(0.0, 80.0),
    })
}

pub fn second_tone(c: [f32; 3]) -> [f32; 3] {
    [(c[0] * 1.18 + 0.06).min(1.0), (c[1] * 1.08 + 0.03).min(1.0), c[2] * 0.85]
}

pub fn op_foliage(s: &mut Session, a: &Args) -> R {
    let mut shell = ellipsoids(a)?;
    let on: Vec<String> = match a.strings("on")? {
        Some(l) => expand_names(s, "foliage", l)?,
        None => vec![],
    };
    if on.is_empty() == shell.is_empty() {
        return Err(err("E_PARAM", "foliage: give either 'on' (the objects to cover) or 'crown' (ellipsoids), one of them").hint("e.g. {\"op\":\"foliage\",\"on\":\"crown_*\",\"leaf\":\"oval\"}"));
    }
    let surf: Vec<Mesh> = if on.is_empty() {
        shell.iter().map(|e| ellipsoid_mesh(e, 2)).collect()
    } else {
        let mut v = vec![];
        for n in &on {
            let m = s.mesh(n)?.clone();
            if m.bbox().is_none() {
                return Err(err("E_NO_OP", format!("foliage: '{n}' has no surface")));
            }
            // Every separate piece (each clump of a tree crown) is its own shading volume, so lumps stay lumps.
            let (ids, k) = crate::mesh::face_components(&m);
            for c in 0..k as u32 {
                let mut part = m.clone();
                part.retain_faces(|f| ids[f] == c);
                part.compact();
                let Some((lo, hi)) = part.bbox() else { continue };
                let (cc, r) = ((lo + hi) * 0.5, ((hi - lo) * 0.5).max(V3::splat(1e-6)));
                shell.push([cc.x, cc.y, cc.z, r.x, r.y, r.z]);
                v.push(part);
            }
        }
        v
    };
    let mean = shell.iter().map(|e| (e[3] + e[4] + e[5]) / 3.0).sum::<f64>() / shell.len() as f64;
    let mut spec = spec_from(a, mean)?;
    if !on.is_empty() {
        // Volume-weighted radius: the big masses set the leaf scale, not the small tufts on them.
        let (mut vs, mut rs) = (0.0, 0.0);
        for e in &shell {
            let v = e[3] * e[4] * e[5];
            vs += v;
            rs += v * (e[3] + e[4] + e[5]) / 3.0;
        }
        spec.size_ref = Some(if vs > 0.0 { rs / vs } else { mean });
    }
    let (main, second, count, coverage) = grow(&spec, &shell, &surf).map_err(|m| err("E_PARAM", format!("foliage: {m}")).hint(format!("leaves: {}", LEAVES.iter().map(|l| l.0).collect::<Vec<_>>().join(", "))))?;
    let color = a.color("color")?.unwrap_or([0.33, 0.56, 0.2]);
    let replace = a.bool_or("replace", false)?;
    let name = s.add(a.str("name")?, "foliage", main, Some(color), replace)?;
    set_shell(s, &name, &shell, true);
    let mut objects = vec![name.clone()];
    if !second.positions.is_empty() {
        let c2 = a.color("color2")?.unwrap_or(second_tone(color));
        let n2 = s.add(Some(&format!("{name}_2")), "foliage", second, Some(c2), replace)?;
        set_shell(s, &n2, &shell, true);
        objects.push(n2);
    }
    // The shape under the leaves: dark, and lit by the same shell, so gaps show shadowed leaves, not sky.
    // The core is only worth its triangles where the leaves leave gaps: lacy leaves, or a thin cover.
    let lacy = ["maple", "oak", "needle", "blade", "fan", "sprig", "diamond"].contains(&spec.leaf.as_str());
    let want_core = match a.get("core") {
        Some(v) if v.is_boolean() => v.as_bool().unwrap(),
        Some(v) if v.as_str() == Some("auto") => lacy || coverage < 1.6,
        None => lacy || coverage < 1.6,
        Some(_) => return Err(err("E_PARAM", "foliage: core must be true, false or \"auto\"")),
    };
    if want_core {
        let cc = a.color("core_color")?.unwrap_or([color[0] * 0.62, color[1] * 0.66, color[2] * 0.62]);
        if on.is_empty() {
            let mut m = Mesh::new();
            for e in &shell {
                m.append(&ellipsoid_mesh(&[e[0], e[1], e[2], e[3] * 0.9, e[4] * 0.9, e[5] * 0.9], 1));
            }
            let cn = s.add(Some(&format!("{name}_core")), "foliage", m, Some(cc), replace)?;
            set_shell(s, &cn, &shell, false);
            objects.push(cn);
        } else {
            for n in &on {
                if let Some(i) = s.scene.index(n) {
                    s.scene.objects[i].1.color = Some(cc);
                    s.scene.objects[i].1.mat.texture = None;
                    s.scene.objects[i].1.mesh = std::sync::Arc::new({
                        let mut m = (*s.scene.objects[i].1.mesh).clone();
                        m.uvs.clear();
                        m
                    });
                }
                set_shell(s, n, &shell, false);
            }
        }
    } else if !on.is_empty() {
        // The leaves cover the shape on their own: the shape under them is hidden triangles, so it goes.
        for n in &on {
            s.remove(n)?;
        }
    }
    let tris: usize = objects.iter().filter_map(|n| s.mesh(n).ok()).map(|m| m.num_triangles()).sum();
    done(s, a, &name, json!({
        "objects": objects,
        "leaves": count,
        "leaf": spec.leaf,
        "coverage": (coverage * 100.0).round() / 100.0,
        "core": want_core,
        "removed": if !want_core && !on.is_empty() { json!(on) } else { json!([]) },
        "triangles": tris,
        "note": "every leaf is lit by the crown's smooth shape (its normals), so the mass shades softly while the edge stays leafy. Fewer, bigger leaves ('size', 'density') cost fewer triangles; 'leaf' picks the shape, 'color'/'color2'/'mix' the tones",
    }))
}

pub fn leaf_list() -> Value {
    json!(LEAVES.iter().map(|(n, d)| json!({"leaf": n, "about": d})).collect::<Vec<_>>())
}
