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

/// One leaf card: the outline `poly` of an atlas cell (cell UVs, v up; the whole cell when None), base
/// at the origin, tip along +Y, face along +Z, curled back a little at the tip. `flip` mirrors it.
pub fn card_mesh(poly: Option<&[(f64, f64)]>, flip: bool) -> Mesh {
    let square = [(0.02, 0.02), (0.98, 0.02), (0.98, 0.98), (0.02, 0.98)];
    let poly = poly.filter(|p| p.len() >= 3).unwrap_or(&square);
    let mut m = Mesh::new();
    for &(u, v) in poly {
        let x = if flip { 0.5 - u } else { u - 0.5 };
        m.add_vert(V3::new(x, v, -0.1 * v * v));
    }
    let n = poly.len() as u32;
    let mut ids: Vec<u32> = (0..n).collect();
    if flip {
        ids.reverse();
    }
    m.push_face(&ids);
    m.uvs = ids.iter().map(|&i| [poly[i as usize].0 as f32, poly[i as usize].1 as f32]).collect();
    m
}

/// The smallest octagon (sides along the axes and diagonals) around a cell's leaves, in cell UVs (v up),
/// grown by `pad`: drawn instead of the whole square it skips about half the clear pixels.
fn octagon(pts: &[(f64, f64)], pad: f64) -> Vec<(f64, f64)> {
    if pts.is_empty() {
        return vec![];
    }
    let f = |g: &dyn Fn(&(f64, f64)) -> f64| pts.iter().map(g).fold((f64::MAX, f64::MIN), |a, v| (a.0.min(v), a.1.max(v)));
    let (x, y, s, d) = (f(&|p| p.0), f(&|p| p.1), f(&|p| p.0 + p.1), f(&|p| p.0 - p.1));
    let (x0, x1, y0, y1) = ((x.0 - pad).max(0.0), (x.1 + pad).min(1.0), (y.0 - pad).max(0.0), (y.1 + pad).min(1.0));
    let mut poly = vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
    let k = pad * std::f64::consts::SQRT_2;
    // Keep the side of each diagonal line where `side(p) >= 0`.
    let cuts: [&dyn Fn((f64, f64)) -> f64; 4] = [&|p| p.0 + p.1 - (s.0 - k), &|p| (s.1 + k) - (p.0 + p.1), &|p| p.0 - p.1 - (d.0 - k), &|p| (d.1 + k) - (p.0 - p.1)];
    for side in cuts {
        let mut out = vec![];
        for i in 0..poly.len() {
            let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
            let (sa, sb) = (side(a), side(b));
            if sa >= 0.0 {
                out.push(a);
            }
            if (sa >= 0.0) != (sb >= 0.0) {
                let t = sa / (sa - sb);
                out.push((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t));
            }
        }
        poly = out;
    }
    poly.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6);
    poly
}

/// Atlas size in pixels; four 256-pixel cells.
pub const ATLAS: usize = 512;

/// A 2x2 atlas of leaf sprays drawn from a leaf preset: each cell a twig of leaves fanning up from a
/// stem at the bottom centre, back leaves darker, each leaf shaded base to tip with a pale midrib.
/// Cells 0 and 1 are mostly `color`, 2 and 3 mostly `color2` (the sunlit tone). Returns RGBA pixels
/// (rows top to bottom) and the opaque share of a cell.
pub fn atlas(kind: &str, color: [f32; 3], color2: [f32; 3], seed: u64) -> Option<(Vec<[u8; 4]>, f64, Vec<Vec<(f64, f64)>>)> {
    let polys = leaf_polys(kind)?;
    let thin = ["needle", "blade", "pointed"].contains(&kind);
    let (cell, ss) = (ATLAS / 2, 3usize);
    let mut px = vec![[0u8; 4]; ATLAS * ATLAS];
    let mut opaque = 0usize;
    let mut shapes = vec![];
    struct Leaf {
        base: (f64, f64),
        dir: (f64, f64),
        len: f64,
        wid: f64,
        tone: [f32; 3],
    }
    for c in 0..4 {
        let mut rng = Rng(seed.wrapping_mul(31).wrapping_add(c as u64 * 7919 + 17));
        let main = if c < 2 { color } else { color2 };
        let other = if c < 2 { color2 } else { color };
        let n = if thin { 18 } else { 6 } + (rng.next() * 3.0) as usize;
        let mut leaves: Vec<Leaf> = vec![];
        for i in 0..n {
            // Back to front: early leaves sit low and dark, later ones higher and lighter.
            let k = i as f64 / (n - 1) as f64;
            let ang = rng.range(-1.0, 1.0) * (if thin { 0.6 } else { 1.2 }) * (1.0 - 0.3 * k);
            let along = rng.range(0.0, 0.36);
            let len = if thin { rng.range(0.5, 0.66) } else { rng.range(0.46, 0.6) } * (1.0 - 0.25 * along);
            let base = (0.5 + rng.range(-0.06, 0.06) + along * ang.sin() * 0.3, 0.05 + along);
            let dark = 0.9 + 0.12 * k as f32 + rng.range(-0.04, 0.04) as f32;
            let pick = if rng.next() < 0.12 { other } else { main };
            leaves.push(Leaf { base, dir: (ang.sin(), ang.cos()), len, wid: if thin { 1.0 } else { rng.range(0.85, 1.15) }, tone: pick.map(|v| v * dark) });
        }
        let (ox, oy) = ((c % 2) * cell, (1 - c / 2) * cell);
        let mut solid = vec![];
        for py in 0..cell {
            for pxl in 0..cell {
                let (mut cov, mut acc) = (0usize, [0.0f32; 3]);
                for sy in 0..ss {
                    for sx in 0..ss {
                        // Cell space: x right, y up from the stem row, 0..1.
                        let qx = (pxl as f64 + (sx as f64 + 0.5) / ss as f64) / cell as f64;
                        let qy = 1.0 - (py as f64 + (sy as f64 + 0.5) / ss as f64) / cell as f64;
                        if !(0.025..0.975).contains(&qx) || !(0.025..0.975).contains(&qy) {
                            continue;
                        }
                        let mut hit: Option<[f32; 3]> = None;
                        for l in leaves.iter().rev() {
                            let (dx, dy) = (qx - l.base.0, qy - l.base.1);
                            let (ly, lx) = ((dx * l.dir.0 + dy * l.dir.1) / l.len, (dx * l.dir.1 - dy * l.dir.0) / (l.len * l.wid));
                            if !(0.0..=1.0).contains(&ly) || lx.abs() > 1.0 {
                                continue;
                            }
                            if polys.iter().any(|(p, _)| inside(p, lx, ly)) {
                                let grad = 0.9 + 0.18 * ly as f32;
                                let rib = if lx.abs() < 0.025 && ly < 0.85 { 1.12 } else { 1.0 };
                                hit = Some(l.tone.map(|v| (v * grad * rib).min(1.0)));
                                break;
                            }
                        }
                        // The twig: a short dark stem up the middle of the spray.
                        if hit.is_none() && (qx - 0.5).abs() < 0.008 && qy < 0.42 {
                            hit = Some(color.map(|v| v * 0.45));
                        }
                        if let Some(h) = hit {
                            cov += 1;
                            for k in 0..3 {
                                acc[k] += h[k];
                            }
                        }
                    }
                }
                let o = (oy + py) * ATLAS + ox + pxl;
                if cov > 0 {
                    let srgb = |v: f32| (v / cov as f32).clamp(0.0, 1.0) * 255.0;
                    px[o] = [srgb(acc[0]) as u8, srgb(acc[1]) as u8, srgb(acc[2]) as u8, (cov * 255 / (ss * ss)) as u8];
                    if cov * 2 >= ss * ss {
                        opaque += 1;
                    }
                    if cov * 4 >= ss * ss {
                        let (u, v) = ((pxl as f64 + 0.5) / cell as f64, 1.0 - (py as f64 + 0.5) / cell as f64);
                        solid.extend([(u - 0.5 / cell as f64, v - 0.5 / cell as f64), (u + 0.5 / cell as f64, v + 0.5 / cell as f64)]);
                    }
                } else {
                    // Clear texels carry the leaf colour, so mipmaps do not fringe the edges dark.
                    let d = color.map(|v| (v * 0.8 * 255.0) as u8);
                    px[o] = [d[0], d[1], d[2], 0];
                }
            }
        }
        shapes.push(octagon(&solid, 1.5 / cell as f64));
    }
    Some((px, opaque as f64 / (ATLAS * ATLAS) as f64, shapes))
}

fn inside(poly: &[(f64, f64)], x: f64, y: f64) -> bool {
    let mut c = false;
    let n = poly.len();
    for i in 0..n {
        let (a, b) = (poly[i], poly[(i + n - 1) % n]);
        if (a.1 > y) != (b.1 > y) && x < (b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0 {
            c = !c;
        }
    }
    c
}

pub fn rgba_png(w: usize, h: usize, px: &[[u8; 4]]) -> Result<Vec<u8>, String> {
    let mut out = vec![];
    {
        let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc.write_header().map_err(|e| e.to_string())?;
        wr.write_image_data(&px.iter().flatten().copied().collect::<Vec<u8>>()).map_err(|e| e.to_string())?;
    }
    Ok(out)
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
    /// Leaf cards: one textured quad per spot instead of a leaf mesh (see `card_mesh`, `atlas`).
    pub cards: bool,
    /// Opaque share of a card's square (the atlas's coverage), used for spacing and gap filling.
    pub card_cover: f64,
    /// Outline of each atlas cell's leaves (cell UVs, v up): the card's shape.
    pub card_shapes: Vec<Vec<(f64, f64)>>,
}

/// Builds the two leaf meshes (main tone, second tone). Returns them with the leaf count.
pub fn grow(spec: &Spec, shell: &[[f64; 6]], surf: &[Mesh]) -> Result<(Mesh, Mesh, usize, f64), String> {
    let leaf = leaf_mesh(&spec.leaf, spec.width).ok_or_else(|| format!("unknown leaf '{}'. Choose one of: {}", spec.leaf, LEAVES.iter().map(|l| l.0).collect::<Vec<_>>().join(", ")))?;
    let leaf = if spec.cards { card_mesh(None, false) } else { leaf };
    let leaf_area = |m: &Mesh| if spec.cards { spec.card_cover } else { leaf_area(m) };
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
        // Cards: cells 0 and 1 hold the main tone, 2 and 3 the sunlit one; half are mirrored. Each card is
        // the cell's leaf outline (a tight octagon), so few clear pixels are drawn and thrown away.
        let cell = if light { 2 } else { 0 } + (rng.next() < 0.5) as usize;
        let mut c = if spec.cards { card_mesh(spec.card_shapes.get(cell).map(|v| v.as_slice()), rng.next() < 0.5) } else { leaf.clone() };
        for p in &mut c.positions {
            *p = base + (x * p.x + y * p.y + z * p.z) * size;
        }
        if spec.cards {
            let (cu, cv) = ((cell % 2) as f32 * 0.5, (cell / 2) as f32 * 0.5);
            for uv in &mut c.uvs {
                *uv = [cu + uv[0] * 0.5, cv + uv[1] * 0.5];
            }
            a.append(&c);
            continue;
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
    let cards = match a.str("style")? {
        None | Some("mesh") => false,
        Some("cards") => true,
        Some(o) => return Err(err("E_PARAM", format!("foliage: style must be \"mesh\" or \"cards\", got \"{o}\""))),
    };
    let size = match a.get("size") {
        None if cards => (0.8, 1.05),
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
        cards,
        card_cover: 0.5,
        card_shapes: vec![],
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
    let color = a.color("color")?.unwrap_or([0.33, 0.56, 0.2]);
    let c2 = a.color("color2")?.unwrap_or(second_tone(color));
    // Cards carry their leaves in a texture: draw it first, so spacing follows how much of a card is leaf.
    let mut atlas_file = None;
    if spec.cards {
        let (px, cover, shapes) = atlas(&spec.leaf, color, c2, spec.seed).ok_or_else(|| err("E_PARAM", format!("foliage: unknown leaf '{}'", spec.leaf)))?;
        spec.card_cover = cover.max(0.15);
        match a.str("card_shape")? {
            None | Some("outline") => spec.card_shapes = shapes,
            Some("square") => {}
            Some(o) => return Err(err("E_PARAM", format!("foliage: card_shape must be \"outline\" or \"square\", got \"{o}\""))),
        }
        let png = rgba_png(ATLAS, ATLAS, &px).map_err(|e| err("E_IO", format!("foliage: {e}")))?;
        let dir = s.base_dir.join("kiln_textures");
        let tag = a.str("name")?.unwrap_or("foliage").to_string();
        let file = dir.join(format!("{tag}_{}_atlas.png", spec.leaf));
        std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, &png)).map_err(|e| err("E_IO", format!("foliage: cannot write {}: {e}", file.display())))?;
        atlas_file = Some(file);
    }
    let (main, second, count, coverage) = grow(&spec, &shell, &surf).map_err(|m| err("E_PARAM", format!("foliage: {m}")).hint(format!("leaves: {}", LEAVES.iter().map(|l| l.0).collect::<Vec<_>>().join(", "))))?;
    let replace = a.bool_or("replace", false)?;
    let name = s.add(a.str("name")?, "foliage", main, Some(color), replace)?;
    set_shell(s, &name, &shell, true);
    let mut objects = vec![name.clone()];
    if !second.positions.is_empty() {
        let n2 = s.add(Some(&format!("{name}_2")), "foliage", second, Some(c2), replace)?;
        set_shell(s, &n2, &shell, true);
        objects.push(n2);
    }
    // Every leaf object is drawn in the engine with the foliage shader: wind, light through the leaves,
    // both faces on the crown normal, and for cards the atlas cut-out.
    let top = shell.iter().map(|e| e[2] + e[5]).fold(0.0, f64::max);
    for n in &objects {
        if let Some(i) = s.scene.index(n) {
            let m = &mut s.scene.objects[i].1.mat;
            m.shader = Some("foliage".into());
            m.shader_params.insert("windHeight".into(), json!((top.max(0.1) * 100.0).round() / 100.0));
            if let Some(f) = &atlas_file {
                m.texture = crate::material::Texture::load(f).ok().map(std::sync::Arc::new);
                m.cutout = Some(0.5);
            }
        }
    }
    // The shape under the leaves: dark, and lit by the same shell, so gaps show shadowed leaves, not sky.
    // The core is only worth its triangles where the leaves leave gaps: lacy leaves, or a thin cover.
    let lacy = spec.cards || ["maple", "oak", "needle", "blade", "fan", "sprig", "diamond"].contains(&spec.leaf.as_str());
    let want_core = match a.get("core") {
        Some(v) if v.is_boolean() => v.as_bool().unwrap(),
        Some(v) if v.as_str() == Some("auto") => lacy || coverage < 1.3,
        None => lacy || coverage < 1.3,
        Some(_) => return Err(err("E_PARAM", "foliage: core must be true, false or \"auto\"")),
    };
    if want_core {
        let k = if spec.cards { 0.82 } else { 0.64 };
        let cc = a.color("core_color")?.unwrap_or([color[0] * k, color[1] * (k + 0.03), color[2] * k]);
        if on.is_empty() {
            let mut m = Mesh::new();
            for e in &shell {
                // Behind cut-out cards the core only shows through small gaps: the coarsest ball will do.
                m.append(&ellipsoid_mesh(&[e[0], e[1], e[2], e[3] * 0.9, e[4] * 0.9, e[5] * 0.9], if spec.cards { 0 } else { 1 }));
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
        "style": if spec.cards { "cards" } else { "mesh" },
        "atlas": atlas_file.map(|f| f.to_string_lossy().into_owned()),
        "shader": "foliage",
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
