//! `skin`: one connected body from a skeleton of limbs, either given by hand or read from a picture.

use crate::handlers::{create, err};
use crate::imgcmp;
use crate::mesh::{Mesh, V3};
use crate::remesh;
use crate::session::{Args, KilnError, Session, R};
use serde_json::{json, Value};
use std::sync::Arc;

struct Limb {
    name: String,
    path: Vec<V3>,
    radii: Vec<f64>,
    depth: Vec<f64>,
    color: Option<[f32; 3]>,
    /// Cut this shape out of the body instead of adding it (smooth subtraction).
    carve: bool,
}

fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

fn parse_color(v: &Value) -> Option<[f32; 3]> {
    match v {
        Value::String(s) => {
            let s = s.trim_start_matches('#');
            if s.len() != 6 {
                return None;
            }
            let p = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok().map(|b| b as f32 / 255.0);
            Some([p(0)?, p(2)?, p(4)?])
        }
        Value::Array(a) if a.len() == 3 => Some([a[0].as_f64()? as f32, a[1].as_f64()? as f32, a[2].as_f64()? as f32]),
        _ => None,
    }
}

fn parse_limbs(v: &Value) -> Result<Vec<Limb>, KilnError> {
    let bad = |i: usize, m: &str| err("E_PARAM", format!("skin: limb {i}: {m}")).hint("a limb is {\"name\":\"arm\",\"path\":[[x,y,z],...],\"radii\":[r,...] or r,\"depth\":1,\"color\":\"#rrggbb\"}");
    let list = v.as_array().ok_or_else(|| err("E_PARAM", "skin: 'limbs' must be a list"))?;
    let mut out = Vec::new();
    for (i, l) in list.iter().enumerate() {
        let path: Vec<V3> = l.get("path").and_then(|p| p.as_array()).ok_or_else(|| bad(i, "needs 'path'"))?.iter().map(|p| crate::session::parse_vec3(p).ok_or_else(|| bad(i, "'path' must be a list of [x, y, z] points"))).collect::<Result<_, _>>()?;
        if path.is_empty() {
            return Err(bad(i, "'path' is empty"));
        }
        let per = |key: &str, d: f64| -> Result<Vec<f64>, KilnError> {
            match l.get(key) {
                None => Ok(vec![d; path.len()]),
                Some(Value::Number(n)) => Ok(vec![n.as_f64().unwrap_or(d); path.len()]),
                Some(Value::Array(a)) if a.len() == path.len() => a.iter().map(|x| x.as_f64().ok_or_else(|| bad(i, &format!("'{key}' must hold numbers")))).collect(),
                Some(_) => Err(bad(i, &format!("'{key}' must be one number or one per path point ({})", path.len()))),
            }
        };
        let radii = per("radii", f64::NAN)?;
        if radii.iter().any(|r| !(*r > 0.0)) {
            return Err(bad(i, "needs 'radii' above 0"));
        }
        let depth = per("depth", 1.0)?;
        if depth.iter().any(|d| !(*d > 0.02)) {
            return Err(bad(i, "'depth' must be above 0.02"));
        }
        out.push(Limb { name: l.get("name").and_then(|n| n.as_str()).map(String::from).unwrap_or_else(|| format!("limb_{}", i + 1)), path, radii, depth, color: l.get("color").and_then(parse_color), carve: l.get("carve").and_then(|c| c.as_bool()).unwrap_or(false) });
    }
    if out.is_empty() {
        return Err(err("E_PARAM", "skin: 'limbs' is empty"));
    }
    Ok(out)
}

/// The picture's outline, for limiting the skin to it.
struct Outline {
    mask: imgcmp::Mask,
    cx: f64,
    y1: f64,
    s: f64,
    /// Half thickness (model units) allowed anywhere inside the outline, so thin spikes survive.
    dt: Vec<f32>,
    f: f64,
    gw: usize,
    gh: usize,
    bx0: f64,
    by0: f64,
    /// The picture's colour areas, when the skin should carry their flat colours.
    regions: Option<imgcmp::Regions>,
}

impl Outline {
    fn inside(&self, x: f64, z: f64) -> bool {
        let (px, py) = (self.cx + x / self.s, self.y1 - z / self.s);
        px >= 0.0 && py >= 0.0 && (px as usize) < self.mask.w && (py as usize) < self.mask.h && self.mask.on[py as usize * self.mask.w + px as usize]
    }
    fn region_color(&self, x: f64, z: f64) -> Option<[f32; 3]> {
        let rg = self.regions.as_ref()?;
        let (px, py) = (self.cx + x / self.s, self.y1 - z / self.s);
        if px < 0.0 || py < 0.0 || px as usize >= rg.w || py as usize >= rg.h {
            return None;
        }
        let id = rg.label[py as usize * rg.w + px as usize];
        rg.list.iter().find(|r| r.id == id).map(|r| [r.color[0] as f32 / 255.0, r.color[1] as f32 / 255.0, r.color[2] as f32 / 255.0])
    }
    fn thin_half(&self, x: f64, z: f64) -> f64 {
        let (px, py) = (self.cx + x / self.s, self.y1 - z / self.s);
        let (i, j) = (((px - self.bx0) / self.f + 2.0).floor(), ((py - self.by0) / self.f + 2.0).floor());
        if i < 0.0 || j < 0.0 || i as usize >= self.gw || j as usize >= self.gh {
            return 0.0;
        }
        self.dt[j as usize * self.gw + i as usize] as f64 * self.f * self.s * 0.8
    }
}

/// Read limbs from a picture: skeleton branches with radii, a guessed depth and the picture's colours.
fn limbs_from_image(s: &Session, a: &Args, height: f64) -> Result<(Vec<Limb>, Outline), KilnError> {
    let p = s.resolve(a.str_req("image")?);
    let data = std::fs::read(&p).map_err(|e| err("E_IO", format!("skin: cannot read {}: {e}", p.display())))?;
    let pic = imgcmp::load(&data).map_err(|e| err("E_IO", format!("skin: {e}")))?;
    // A higher default than trace: a soft ground shadow must not join the feet together.
    let mask = imgcmp::mask(&pic, a.num_or("threshold", 80.0)?.clamp(1.0, 400.0));
    let (bx0, by0, bx1, by1) = mask.bbox().ok_or_else(|| err("E_GEOMETRY", "skin: no subject found in the image").hint("use an image with the subject on a plain or transparent background; adjust `threshold`"))?;
    let scale = height / (by1 - by0).max(1) as f64;
    let (cx, y1) = ((bx0 + bx1) as f64 * 0.5, by1 as f64);
    let f = (((bx1 - bx0).max(by1 - by0)) as f64 / 180.0).max(1.0);
    let (gw, gh) = (((bx1 - bx0 + 1) as f64 / f).ceil() as usize + 4, ((by1 - by0 + 1) as f64 / f).ceil() as usize + 4);
    let img_of = |i: f64, j: f64| -> (f64, f64) { (bx0 as f64 + (i - 2.0) * f, by0 as f64 + (j - 2.0) * f) };
    let mut grid = vec![false; gw * gh];
    for j in 0..gh {
        for i in 0..gw {
            let (px, py) = img_of(i as f64 + 0.5, j as f64 + 0.5);
            if px >= 0.0 && py >= 0.0 && (px as usize) < pic.w && (py as usize) < pic.h {
                grid[j * gw + i] = mask.on[py as usize * pic.w + px as usize];
            }
        }
    }
    // Small holes (gaps between leaves, a highlight read as background) would each put a loop
    // in the skeleton; close the ones under half a percent of the subject.
    {
        let mut comp = vec![0u32; gw * gh];
        let mut sizes: Vec<(usize, bool)> = vec![(0, false)];
        for start in 0..gw * gh {
            if grid[start] || comp[start] != 0 {
                continue;
            }
            let id = sizes.len() as u32;
            let (mut stack, mut size, mut border) = (vec![start], 0usize, false);
            comp[start] = id;
            while let Some(c) = stack.pop() {
                size += 1;
                let (x, y) = (c % gw, c / gw);
                border |= x == 0 || y == 0 || x == gw - 1 || y == gh - 1;
                for (dx, dy) in [(1i32, 0i32), (-1, 0), (0, 1), (0, -1)] {
                    let (xx, yy) = (x as i32 + dx, y as i32 + dy);
                    if xx >= 0 && yy >= 0 && (xx as usize) < gw && (yy as usize) < gh {
                        let q = yy as usize * gw + xx as usize;
                        if !grid[q] && comp[q] == 0 {
                            comp[q] = id;
                            stack.push(q);
                        }
                    }
                }
            }
            sizes.push((size, border));
        }
        let subject = grid.iter().filter(|b| **b).count();
        for c in 0..gw * gh {
            let (size, border) = sizes[comp[c] as usize];
            if comp[c] != 0 && !border && size * 200 < subject {
                grid[c] = true;
            }
        }
    }
    let dt = crate::skeleton::distance(&grid, gw, gh);
    let branches = crate::skeleton::branches(&grid, gw, gh);
    if branches.is_empty() {
        return Err(err("E_GEOMETRY", "skin: could not find a skeleton in the image"));
    }
    let model = |g: &[f64; 3]| -> (V3, f64, (f64, f64)) {
        let (px, py) = img_of(g[0], g[1]);
        (V3::new((px - cx) * scale, 0.0, (y1 - py) * scale), g[2] * f * scale, (px, py))
    };
    let reference = 0.055 * height;
    let mut limbs = Vec::new();
    let mut counts: std::collections::HashMap<String, usize> = Default::default();
    for b in &branches {
        // Tips first, so a limb reads from the body outward... keep junction end first.
        let mut pts: Vec<[f64; 3]> = b.pts.clone();
        if b.tip_a && !b.tip_b {
            pts.reverse();
        }
        let conv: Vec<(V3, f64, (f64, f64))> = pts.iter().map(model).collect();
        let tip = b.tip_a != b.tip_b;
        let (root, end) = (conv[0].0, conv.last().unwrap().0);
        let rmax = conv.iter().map(|c| c.1).fold(0.0, f64::max);
        // A ball on a stalk (a head) stays round; other wide parts are flatter than they are wide.
        // A ball on a neck (a head, a tree crown, a knob): the limb narrows and then swells again
        // toward its free end. It stays round from the neck outward.
        let imax = (1..conv.len()).max_by(|x, y| conv[*x].1.partial_cmp(&conv[*y].1).unwrap()).unwrap_or(0);
        let (ineck, rneck) = (1..=imax).map(|i| (i, conv[i].1)).fold((0usize, f64::INFINITY), |acc, x| if x.1 < acc.1 { x } else { acc });
        let swell = conv[imax].1;
        let ball = tip && imax >= 2 && swell > rneck * 1.5 && swell > reference * 0.8;
        let _ = rmax;
        let depth: Vec<f64> = conv.iter().enumerate().map(|(i, c)| if ball && i >= ineck { 1.0 } else { guess_depth(c.1 / height) }).collect();
        let base = if !tip {
            if b.tip_a && b.tip_b { "body" } else { "torso" }
        } else if ball && end.z > root.z && end.x.abs() < height * 0.2 {
            "head"
        } else if end.z < height * 0.2 {
            if end.x < 0.0 { "leg_left" } else { "leg_right" }
        } else if end.x.abs() > height * 0.2 {
            if end.x < 0.0 { "arm_left" } else { "arm_right" }
        } else {
            "part"
        };
        let n = counts.entry(base.to_string()).or_insert(0);
        *n += 1;
        let name = if *n == 1 { base.to_string() } else { format!("{base}_{n}") };
        // Colour: average of the picture along the limb.
        let (mut acc, mut cnt) = ([0f64; 3], 0.0);
        for c in &conv {
            let (px, py) = c.2;
            if px >= 0.0 && py >= 0.0 && (px as usize) < pic.w && (py as usize) < pic.h {
                let q = pic.px[py as usize * pic.w + px as usize];
                for k in 0..3 {
                    acc[k] += q[k] as f64;
                }
                cnt += 1.0;
            }
        }
        let color = (cnt > 0.0).then(|| [(acc[0] / cnt / 255.0) as f32, (acc[1] / cnt / 255.0) as f32, (acc[2] / cnt / 255.0) as f32]);
        limbs.push(Limb { name, path: conv.iter().map(|c| c.0).collect(), radii: conv.iter().map(|c| c.1).collect(), depth, color, carve: false });
    }
    let regions = if a.bool_or("colors", false)? { Some(imgcmp::segment(&pic, &mask, 6, 0.012)) } else { None };
    Ok((limbs, Outline { mask, cx, y1, s: scale, dt, f, gw, gh, bx0: bx0 as f64, by0: by0 as f64, regions }))
}

/// Front-to-back thickness as a share of the width, guessed from how wide a part is compared
/// with the whole subject: thin parts are round (limbs, branches), medium ones are flatter
/// (a chest, a hip), and very big ones are masses again (a creature's body, a tree's crown).
fn guess_depth(rel_radius: f64) -> f64 {
    let t = rel_radius;
    if t <= 0.055 {
        1.0
    } else if t <= 0.11 {
        1.0 - 0.28 * (t - 0.055) / 0.055
    } else if t <= 0.2 {
        0.72 + 0.28 * (t - 0.11) / 0.09
    } else {
        1.0
    }
}

fn limbs_json(limbs: &[Limb]) -> Value {
    Value::Array(
        limbs
            .iter()
            .map(|l| {
                let same = l.depth.iter().all(|d| (d - l.depth[0]).abs() < 1e-9);
                let mut v = json!({
                    "name": l.name,
                    "path": l.path.iter().map(|p| json!([r3(p.x), r3(p.y), r3(p.z)])).collect::<Vec<_>>(),
                    "radii": l.radii.iter().map(|r| r3(*r)).collect::<Vec<_>>(),
                    "depth": if same { json!(r3(l.depth[0])) } else { json!(l.depth.iter().map(|d| r3(*d)).collect::<Vec<_>>()) },
                });
                if let Some(c) = l.color {
                    v["color"] = json!(crate::handlers::hex(c));
                }
                if l.carve {
                    v["carve"] = json!(true);
                }
                v
            })
            .collect(),
    )
}

/// Distance to one limb: round cones between its points, squashed front to back by `depth`
/// and widened sideways by `fat` (used when the picture's outline does the trimming).
fn limb_dist(l: &Limb, p: V3, fat: f64) -> f64 {
    let one = |c: V3, r: f64, k: f64| -> f64 {
        let q = p - c;
        (((q.x / fat).powi(2) + (q.y / k).powi(2) + (q.z / fat).powi(2)).sqrt() - r) * k.min(1.0)
    };
    if l.path.len() == 1 {
        return one(l.path[0], l.radii[0], l.depth[0]);
    }
    let mut best = f64::INFINITY;
    for i in 0..l.path.len() - 1 {
        let (a, b) = (l.path[i], l.path[i + 1]);
        let ab = b - a;
        let t = if ab.length_squared() < 1e-18 { 0.0 } else { ((p - a).dot(ab) / ab.length_squared()).clamp(0.0, 1.0) };
        best = best.min(one(a + ab * t, l.radii[i] + (l.radii[i + 1] - l.radii[i]) * t, l.depth[i] + (l.depth[i + 1] - l.depth[i]) * t));
    }
    best
}

pub fn op_skin(s: &mut Session, a: &Args) -> R {
    let height = a.pos("height", 1.0)?;
    let from_image = a.has("image");
    let (limbs, outline) = match (a.get("limbs"), from_image) {
        (Some(l), true) => (parse_limbs(l)?, Some(limbs_from_image(s, a, height)?.1)),
        (Some(l), false) => (parse_limbs(l)?, None),
        (None, true) => {
            let (l, o) = limbs_from_image(s, a, height)?;
            (l, Some(o))
        }
        (None, false) => return Err(err("E_MISSING_PARAM", "skin: give 'limbs', or 'image' to read them from a picture")),
    };
    let mut limbs = limbs;
    limbs.sort_by_key(|l| l.carve);
    if limbs.iter().all(|l| l.carve) {
        return Err(err("E_PARAM", "skin: every limb is a carve; at least one must add material"));
    }
    let outline = if a.bool_or("outline", false)? { outline } else { None };
    let res = a.int_or("resolution", 110)?.clamp(24, 260) as usize;
    let smooth = a.int_or("smooth", 2)?.min(10);
    let fat = if outline.is_some() { 1.5 } else { 1.0 };
    let (mut lo, mut hi) = (V3::splat(f64::MAX), V3::splat(f64::MIN));
    for l in &limbs {
        for (i, p) in l.path.iter().enumerate() {
            let e = V3::new(l.radii[i] * fat, l.radii[i] * l.depth[i], l.radii[i] * fat);
            lo = lo.min(*p - e);
            hi = hi.max(*p + e);
        }
    }
    let ext = hi - lo;
    let cell = ext.max_element() / res as f64;
    if !(cell > 0.0) {
        return Err(err("E_GEOMETRY", "skin: the limbs have no size"));
    }
    let blend = a.num_or("blend", cell * 2.0)?.max(0.0) as f32;
    let pad = (blend as f64 / cell).ceil() as usize + 3;
    let origin = lo - V3::splat(cell * pad as f64);
    let n = [(ext.x / cell).ceil() as usize + 2 * pad + 1, (ext.y / cell).ceil() as usize + 2 * pad + 1, (ext.z / cell).ceil() as usize + 2 * pad + 1];
    let total = n[0] * n[1] * n[2];
    if total > 40_000_000 {
        return Err(err("E_PARAM", "skin: the grid would be too large").hint("lower `resolution`"));
    }
    let far = 1e9f32;
    let mut field = vec![far; total];
    let reach = blend as f64 + cell * 2.0;
    for l in &limbs {
        let (mut l0, mut l1) = (V3::splat(f64::MAX), V3::splat(f64::MIN));
        for (i, p) in l.path.iter().enumerate() {
            let e = V3::new(l.radii[i] * fat, l.radii[i] * l.depth[i], l.radii[i] * fat) + V3::splat(reach);
            l0 = l0.min(*p - e);
            l1 = l1.max(*p + e);
        }
        let idx = |v: f64, o: f64, cap: usize, up: bool| -> usize { (if up { ((v - o) / cell).ceil() } else { ((v - o) / cell).floor() }).clamp(0.0, cap as f64 - 1.0) as usize };
        for k in idx(l0.z, origin.z, n[2], false)..=idx(l1.z, origin.z, n[2], true) {
            for j in idx(l0.y, origin.y, n[1], false)..=idx(l1.y, origin.y, n[1], true) {
                for i in idx(l0.x, origin.x, n[0], false)..=idx(l1.x, origin.x, n[0], true) {
                    let p = origin + V3::new(i as f64, j as f64, k as f64) * cell;
                    let d = limb_dist(l, p, fat) as f32;
                    let id = (k * n[1] + j) * n[0] + i;
                    let cur = field[id];
                    if l.carve {
                        // Smooth subtraction: the mirror image of the smooth union below.
                        if cur < far * 0.5 {
                            let nd = -d;
                            field[id] = if blend > 0.0 {
                                let h = (blend - (cur - nd).abs()).max(0.0) / blend;
                                cur.max(nd) + h * h * blend * 0.25
                            } else {
                                cur.max(nd)
                            };
                        }
                        continue;
                    }
                    field[id] = if blend > 0.0 && cur < far * 0.5 {
                        let h = (blend - (cur - d).abs()).max(0.0) / blend;
                        cur.min(d) - h * h * blend * 0.25
                    } else {
                        cur.min(d)
                    };
                }
            }
        }
    }
    let sample = |p: V3| -> f32 {
        let q = (p - origin) / cell;
        let (i, j, k) = ((q.x.floor().max(0.0) as usize).min(n[0] - 2), (q.y.floor().max(0.0) as usize).min(n[1] - 2), (q.z.floor().max(0.0) as usize).min(n[2] - 2));
        let (fx, fy, fz) = ((q.x - i as f64).clamp(0.0, 1.0) as f32, (q.y - j as f64).clamp(0.0, 1.0) as f32, (q.z - k as f64).clamp(0.0, 1.0) as f32);
        let at = |a: usize, b: usize, c: usize| field[(c * n[1] + b) * n[0] + a].min(1e3);
        let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
        let x00 = lerp(at(i, j, k), at(i + 1, j, k), fx);
        let x10 = lerp(at(i, j + 1, k), at(i + 1, j + 1, k), fx);
        let x01 = lerp(at(i, j, k + 1), at(i + 1, j, k + 1), fx);
        let x11 = lerp(at(i, j + 1, k + 1), at(i + 1, j + 1, k + 1), fx);
        lerp(lerp(x00, x10, fy), lerp(x01, x11, fy), fz)
    };
    let inside = |p: V3| -> bool {
        match &outline {
            None => sample(p) < 0.0,
            // Spikes and tufts the limbs do not reach still get a thin, rounded slab.
            Some(o) => o.inside(p.x, p.z) && (sample(p) < 0.0 || (p.y.abs() < o.thin_half(p.x, p.z).min(cell * 4.0) && sample(V3::new(p.x, 0.0, p.z)) >= 0.0)),
        }
    };
    let mut g = remesh::Grid::new(n, origin, cell);
    for k in 0..n[2] {
        for j in 0..n[1] {
            for i in 0..n[0] {
                if inside(g.node(i, j, k)) {
                    let id = g.idx(i, j, k);
                    g.inside[id] = true;
                }
            }
        }
    }
    let mut m: Mesh = remesh::surface_nets_with(&g, Some(&inside));
    if m.num_faces() == 0 {
        return Err(err("E_GEOMETRY", "skin: nothing came out").hint("the limbs may be thinner than a grid cell: raise `resolution` or the radii"));
    }
    crate::ops::smooth(&mut m, smooth, 0.5, false);
    // A skin does not need voxel density: small parts would otherwise come out with tens of thousands of triangles.
    let dense = m.num_triangles();
    let budget = match a.get("max_triangles") {
        Some(_) => a.int_or("max_triangles", 0)? as usize,
        None => (limbs.iter().map(|l| l.path.len()).sum::<usize>() * 220).clamp(1200, 6000),
    };
    if budget >= 20 && dense > budget {
        m = crate::ops::decimate(&m, budget);
    }
    // Colour per face from the nearest limb, stored in a small palette texture.
    let fallback = [0.72f32, 0.70, 0.67];
    let mut palette: Vec<[f32; 3]> = Vec::new();
    let quant = |c: [f32; 3]| [(c[0] * 255.0).round() / 255.0, (c[1] * 255.0).round() / 255.0, (c[2] * 255.0).round() / 255.0];
    let cols: Vec<[f32; 3]> = limbs.iter().map(|l| quant(l.color.unwrap_or(fallback))).collect();
    for c in &cols {
        if !palette.contains(c) {
            palette.push(*c);
        }
    }
    // Limbs that carry a colour show it unless colours are switched off.
    let want_colors = a.bool_or("colors", !from_image && limbs.iter().any(|l| l.color.is_some()))?;
    let mut face_col: Vec<[f32; 3]> = Vec::new();
    if want_colors {
        for f in 0..m.num_faces() {
            let c = m.face_centroid(f);
            // The picture's colour area where there is one, otherwise the nearest limb's colour.
            let col = outline.as_ref().and_then(|o| o.region_color(c.x, c.z)).map(quant).unwrap_or_else(|| {
                let best = (0..limbs.len()).filter(|i| !limbs[*i].carve).min_by(|x, y| limb_dist(&limbs[*x], c, 1.0).partial_cmp(&limb_dist(&limbs[*y], c, 1.0)).unwrap()).unwrap();
                cols[best]
            });
            if !palette.contains(&col) {
                palette.push(col);
            }
            face_col.push(col);
        }
    }
    let colored = want_colors && palette.len() > 1;
    if colored {
        let mut uvs = Vec::with_capacity(m.corners.len());
        for f in 0..m.num_faces() {
            let ci = palette.iter().position(|p| *p == face_col[f]).unwrap_or(0);
            for _ in 0..m.face(f).len() {
                uvs.push([(ci as f32 + 0.5) / palette.len() as f32, 0.5]);
            }
        }
        m.uvs = uvs;
    }
    let mut v = create(s, a, "skin", m)?;
    let name = v["object"].as_str().unwrap_or("skin").to_string();
    if let Some(ix) = s.scene.index(&name) {
        s.scene.objects[ix].1.shade = Some(60.0);
        if colored {
            let block = 8usize;
            let mut img = crate::render::Image { width: (palette.len() * block) as u32, height: block as u32, rgb: vec![0; palette.len() * block * block * 3] };
            for y in 0..block {
                for (ci, c) in palette.iter().enumerate() {
                    for x in 0..block {
                        let o = (y * palette.len() * block + ci * block + x) * 3;
                        for ch in 0..3 {
                            img.rgb[o + ch] = (c[ch].clamp(0.0, 1.0) * 255.0).round() as u8;
                        }
                    }
                }
            }
            let dir = s.base_dir.join("kiln_textures");
            let file = dir.join(format!("{name}_colors.png"));
            if let Ok(png) = img.to_png() {
                if std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, &png)).is_ok() {
                    let mut mat = crate::material::Material::default();
                    mat.texture = crate::material::Texture::load(&file).ok().map(Arc::new);
                    s.scene.objects[ix].1.mat = mat;
                }
            }
        } else if a.get("color").is_none() {
            // Limbs that all carry the same colour need no palette: the object simply gets that colour.
            s.scene.objects[ix].1.color = Some(if want_colors && palette.len() == 1 { palette[0] } else { fallback });
        }
    }
    // A limb whose surface lies mostly inside its neighbours has been swallowed: a head inside a wide torso
    // end, a face behind a beard. Nothing shows it except a close render, so say it here.
    let mut swallowed: Vec<String> = Vec::new();
    for (i, l) in limbs.iter().enumerate() {
        if l.carve {
            continue;
        }
        let (mut total, mut inside) = (0usize, 0usize);
        for (k, c) in l.path.iter().enumerate() {
            let (r, d) = (l.radii[k], l.depth[k]);
            for off in [V3::new(r, 0.0, 0.0), V3::new(-r, 0.0, 0.0), V3::new(0.0, -r * d, 0.0), V3::new(0.0, r * d, 0.0), V3::new(0.0, 0.0, r), V3::new(0.0, 0.0, -r)] {
                let pt = *c + off * 0.92;
                total += 1;
                if limbs.iter().enumerate().any(|(j, o)| j != i && !o.carve && limb_dist(o, pt, 1.0) < 0.0) {
                    inside += 1;
                }
            }
        }
        if total > 0 && inside * 10 >= total * 7 {
            swallowed.push(format!("{} ({}% inside other limbs)", l.name, inside * 100 / total));
        }
    }
    if !swallowed.is_empty() {
        v["swallowed"] = json!({"limbs": swallowed, "fix": "these limbs are mostly buried in their neighbours and will not show: move their points out (a head sits above the torso's end and a little forward, -y), make them wider, or shorten or narrow the limb that covers them. A limb ends in a round cap one radius past its last point"});
    }
    v["limbs"] = limbs_json(&limbs);
    v["voxel_size"] = json!(r3(cell));
    v["outline_from_picture"] = json!(outline.is_some());
    v["how_to_edit"] = json!(if from_image && a.get("limbs").is_none() {
        "the limbs were read from the picture's skeleton: each is a path of [x, y, z] points with a radius at every point, so positions and widths match the picture. Everything lies flat at y = 0 and `depth` (front-to-back thickness as a share of the width) is a guess. To correct the shape, copy `limbs`, change them and run skin again with \"limbs\": [...] (and \"replace\": true): move points in y (feet run forward to negative y, a head sits slightly forward), set `depth` per limb or per point (a head 0.9 to 1.1, a chest 0.6 to 0.75, limbs 1), widen or narrow radii, add limbs the front view hides (a nose, hair mass, fingers, a tail). Loose clothing widens the picture's outline: the body under a tunic or skirt is narrower than the skeleton suggests there."
    } else {
        "change `limbs` and run again to adjust: points move the limb, `radii` set its width, `depth` its front-to-back thickness as a share of the width"
    });
    Ok(v)
}

/// One cross-section of a loft: position along the axis, half sizes, centre shift, squareness.
#[derive(Clone, Copy)]
struct Section {
    at: f64,
    a: f64,
    b: f64,
    u: f64,
    v: f64,
    sq: f64,
}

fn section_lerp(p: &[Section], i: usize, t: f64) -> Section {
    // Catmull-Rom through the sections, so the sides curve instead of kinking.
    let n = p.len();
    let g = |k: isize| p[k.clamp(0, n as isize - 1) as usize];
    let (p0, p1, p2, p3) = (g(i as isize - 1), g(i as isize), g(i as isize + 1), g(i as isize + 2));
    let cr = |a: f64, b: f64, c: f64, d: f64| 0.5 * ((2.0 * b) + (-a + c) * t + (2.0 * a - 5.0 * b + 4.0 * c - d) * t * t + (-a + 3.0 * b - 3.0 * c + d) * t * t * t);
    let lo = |x: f64, y: f64| x.min(y);
    let hi = |x: f64, y: f64| x.max(y);
    // Keep interpolated values inside the range of the two sections they sit between.
    let cl = |val: f64, x: f64, y: f64| val.clamp(lo(x, y) - 0.15 * (x - y).abs(), hi(x, y) + 0.15 * (x - y).abs());
    Section {
        at: p1.at + (p2.at - p1.at) * t,
        a: cl(cr(p0.a, p1.a, p2.a, p3.a), p1.a, p2.a).max(1e-5),
        b: cl(cr(p0.b, p1.b, p2.b, p3.b), p1.b, p2.b).max(1e-5),
        u: cl(cr(p0.u, p1.u, p2.u, p3.u), p1.u, p2.u),
        v: cl(cr(p0.v, p1.v, p2.v, p3.v), p1.v, p2.v),
        sq: (p1.sq + (p2.sq - p1.sq) * t).clamp(0.0, 1.0),
    }
}

pub fn op_loft(s: &mut Session, a: &Args) -> R {
    let caps = a.bool_or("caps", true)?;
    let mut loops: Vec<Vec<V3>> = vec![];
    if let Some(r) = a.get("rings") {
        let bad = || err("E_PARAM", "loft: 'rings' must be a list of 2 or more loops, each a list of 3 or more [x,y,z] points, all loops the same length");
        for l in r.as_array().ok_or_else(bad)? {
            let mut pts = vec![];
            for p in l.as_array().ok_or_else(bad)? {
                let c: Vec<f64> = p.as_array().map(|c| c.iter().filter_map(|x| x.as_f64()).collect()).unwrap_or_default();
                if c.len() != 3 {
                    return Err(bad());
                }
                pts.push(V3::new(c[0], c[1], c[2]));
            }
            loops.push(pts);
        }
        if loops.len() < 2 || loops[0].len() < 3 || loops.iter().any(|l| l.len() != loops[0].len()) {
            return Err(bad());
        }
        // `smooth` adds rings between the given ones on a curve through them (Catmull-Rom, point by point).
        let smooth = a.int_or("smooth", 0)?.clamp(0, 12) as usize;
        if smooth > 0 {
            let n = loops.len();
            let mut all = vec![];
            for i in 0..n - 1 {
                all.push(loops[i].clone());
                let (p0, p1, p2, p3) = (&loops[i.saturating_sub(1)], &loops[i], &loops[i + 1], &loops[(i + 2).min(n - 1)]);
                for k in 1..=smooth {
                    let t = k as f64 / (smooth + 1) as f64;
                    let (t2, t3) = (t * t, t * t * t);
                    all.push((0..p1.len()).map(|j| (p1[j] * 2.0 + (p2[j] - p0[j]) * t + (p0[j] * 2.0 - p1[j] * 5.0 + p2[j] * 4.0 - p3[j]) * t2 + (p1[j] * 3.0 - p0[j] - p2[j] * 3.0 + p3[j]) * t3) * 0.5).collect());
                }
            }
            all.push(loops[n - 1].clone());
            loops = all;
        }
    } else {
        let bad = |why: &str| err("E_PARAM", &format!("loft: {why}. Give 'sections' like [{{\"at\":0,\"size\":[0.2,0.1]}},{{\"at\":0.5,\"size\":[0.1,0.1],\"square\":0.5}}]"));
        let list = a.get("sections").and_then(|v| v.as_array()).ok_or_else(|| bad("needs 'sections' (or 'rings')"))?;
        let mut secs = vec![];
        for e in list {
            let o = e.as_object().ok_or_else(|| bad("every section is an object"))?;
            for k in o.keys() {
                if !["at", "size", "offset", "square"].contains(&k.as_str()) {
                    return Err(bad(&format!("unknown section field '{k}' (use at, size, offset, square)")));
                }
            }
            let at = o.get("at").and_then(|v| v.as_f64()).ok_or_else(|| bad("every section needs a number 'at'"))?;
            let pair = |k: &str| -> Option<(f64, f64)> {
                let v = o.get(k)?;
                if let Some(n) = v.as_f64() {
                    return Some((n, n));
                }
                let l = v.as_array()?;
                Some((l.first()?.as_f64()?, l.get(1)?.as_f64()?))
            };
            let (sa, sb) = pair("size").ok_or_else(|| bad("every section needs 'size': [half width, half depth]"))?;
            if sa < 0.0 || sb < 0.0 {
                return Err(bad("sizes must not be negative"));
            }
            let (u, v) = if o.contains_key("offset") { pair("offset").ok_or_else(|| bad("'offset' is [u, v]"))? } else { (0.0, 0.0) };
            let sq = o.get("square").and_then(|v| v.as_f64()).unwrap_or(0.0).clamp(0.0, 1.0);
            secs.push(Section { at, a: sa.max(1e-5), b: sb.max(1e-5), u, v, sq });
        }
        if secs.len() < 2 {
            return Err(bad("needs at least 2 sections"));
        }
        if secs.windows(2).any(|w| (w[1].at - w[0].at).abs() < 1e-9) || !(secs.windows(2).all(|w| w[1].at > w[0].at) || secs.windows(2).all(|w| w[1].at < w[0].at)) {
            return Err(bad("'at' must keep rising (or keep falling) from one section to the next"));
        }
        let smooth = a.int_or("smooth", 2)?.clamp(0, 12) as usize;
        let seg = a.int_or("segments", 16)?.clamp(3, 256) as usize;
        let mut all = vec![];
        for i in 0..secs.len() - 1 {
            all.push(secs[i]);
            for k in 1..=smooth {
                all.push(section_lerp(&secs, i, k as f64 / (smooth + 1) as f64));
            }
        }
        all.push(*secs.last().unwrap());
        let axis = a.str("axis")?.unwrap_or("z").to_string();
        if !["x", "y", "z"].contains(&axis.as_str()) {
            return Err(err("E_PARAM", "loft: axis must be x, y or z"));
        }
        for sc in &all {
            // Superellipse: exponent 2 is an ellipse, higher is boxier.
            let e = 2.0 / (2.0 + sc.sq * 8.0);
            let mut ring = vec![];
            for j in 0..seg {
                let t = std::f64::consts::TAU * j as f64 / seg as f64;
                let (c, sn) = (t.cos(), t.sin());
                let u = sc.u + sc.a * c.signum() * c.abs().powf(e);
                let v = sc.v + sc.b * sn.signum() * sn.abs().powf(e);
                ring.push(match axis.as_str() {
                    "x" => V3::new(sc.at, u, v),
                    "y" => V3::new(u, sc.at, v),
                    _ => V3::new(u, v, sc.at),
                });
            }
            loops.push(ring);
        }
    }
    let n = loops[0].len() as u32;
    let mut m = Mesh::new();
    for l in &loops {
        for p in l {
            m.add_vert(*p);
        }
    }
    for i in 0..loops.len() as u32 - 1 {
        for j in 0..n {
            let j1 = (j + 1) % n;
            m.push_face(&[i * n + j, i * n + j1, (i + 1) * n + j1, (i + 1) * n + j]);
        }
    }
    if caps {
        let first: Vec<u32> = (0..n).rev().collect();
        let last: Vec<u32> = (0..n).map(|j| (loops.len() as u32 - 1) * n + j).collect();
        m.push_face(&first);
        m.push_face(&last);
    }
    if m.signed_volume() < 0.0 {
        m.flip();
    }
    let v = create(s, a, "loft", m)?;
    if let Some(ix) = v["object"].as_str().and_then(|n| s.scene.index(n)) {
        s.scene.objects[ix].1.shade = Some(40.0);
    }
    Ok(v)
}

const RESHAPE_VARS: &[&str] = &["x", "y", "z", "nx", "ny", "nz", "u", "v", "w", "i"];

/// Pick vertices by a rule and move or delete them: the "small script on vertices" that a tool call otherwise cannot do.
pub fn op_reshape(s: &mut Session, a: &Args) -> R {
    let name = crate::handlers::object_name(a)?;
    let compile = |key: &str| -> Result<Option<crate::expr::Node>, KilnError> {
        match a.get(key) {
            None => Ok(None),
            Some(v) => {
                let src = match v {
                    Value::String(t) => t.clone(),
                    Value::Number(n) => n.to_string(),
                    Value::Bool(b) => (if *b { "1" } else { "0" }).to_string(),
                    _ => return Err(err("E_PARAM", format!("reshape: '{key}' must be an expression in a string, e.g. \"z > 0.5 and y < 0\""))),
                };
                crate::expr::parse(&src, RESHAPE_VARS).map(Some).map_err(|e| err("E_PARAM", format!("reshape: '{key}': {e}")).hint("variables: x y z (position), nx ny nz (normal), u v w (0..1 across the object's box in x, y, z), i (vertex number). Operators: + - * / % ^, < > <= >= == !=, and or not. Functions: sin cos tan abs sqrt floor ceil sign exp log min max pow atan2 mod step clamp mix smoothstep noise(x,y,z) length(x,y,z) if(cond,a,b). Constant: pi"))
            }
        }
    };
    let (wh, ex, ey, ez, push, strength) = (compile("where")?, compile("x")?, compile("y")?, compile("z")?, compile("push")?, compile("weight")?);
    let delete = a.bool_or("delete", false)?;
    let moves = ex.is_some() || ey.is_some() || ez.is_some() || push.is_some();
    if delete == moves {
        return Err(err("E_PARAM", "reshape: give either new positions ('x', 'y', 'z' and/or 'push') or 'delete': true").hint("example: {\"op\":\"reshape\",\"object\":\"trunk\",\"push\":\"0.03*noise(x*3,y*3,z*0.6)\"} or {\"op\":\"reshape\",\"object\":\"hair\",\"where\":\"y < 0 and z < 1.4\",\"delete\":true}"));
    }
    let m = s.mesh_mut(name)?;
    let (lo, hi) = m.bbox().ok_or_else(|| err("E_NO_OP", "reshape: the object has no vertices"))?;
    let ext = (hi - lo).max(V3::splat(1e-12));
    let normals = m.vertex_normals();
    let mut picked = vec![false; m.num_verts()];
    let mut count = 0usize;
    let mut moved_max = 0.0f64;
    let old = m.positions.clone();
    for (i, p) in old.iter().enumerate() {
        let n = normals[i];
        let q = (*p - lo) / ext;
        let vars = [p.x, p.y, p.z, n.x, n.y, n.z, q.x, q.y, q.z, i as f64];
        if let Some(w) = &wh {
            if crate::expr::eval(w, &vars) == 0.0 {
                continue;
            }
        }
        picked[i] = true;
        count += 1;
        if moves {
            let mut t = V3::new(
                ex.as_ref().map_or(p.x, |e| crate::expr::eval(e, &vars)),
                ey.as_ref().map_or(p.y, |e| crate::expr::eval(e, &vars)),
                ez.as_ref().map_or(p.z, |e| crate::expr::eval(e, &vars)),
            );
            if let Some(e) = &push {
                t += n * crate::expr::eval(e, &vars);
            }
            let k = strength.as_ref().map_or(1.0, |e| crate::expr::eval(e, &vars).clamp(0.0, 1.0));
            let t = *p + (t - *p) * k;
            if !t.is_finite() {
                return Err(err("E_PARAM", format!("reshape: the expressions give a non-finite position at vertex {i} ({:.4}, {:.4}, {:.4}); check for division by zero", p.x, p.y, p.z)));
            }
            moved_max = moved_max.max((t - *p).length());
            m.positions[i] = t;
        }
    }
    if count == 0 {
        m.positions = old;
        return Err(err("E_NO_OP", format!("reshape: 'where' matches none of the {} vertices; the object spans x {:.3}..{:.3}, y {:.3}..{:.3}, z {:.3}..{:.3}", picked.len(), lo.x, hi.x, lo.y, hi.y, lo.z, hi.z)));
    }
    let mut extra = json!({"vertices_matched": count, "vertices_total": picked.len()});
    if delete {
        if count == picked.len() {
            return Err(err("E_PARAM", "reshape: 'where' matches every vertex; use `delete` to remove the whole object"));
        }
        let before = m.num_faces();
        let drop: Vec<bool> = (0..before).map(|f| m.face(f).iter().any(|v| picked[*v as usize])).collect();
        m.retain_faces(|f| !drop[f]);
        m.compact();
        extra["faces_deleted"] = json!(before - m.num_faces());
        extra["note"] = json!("the object now has an open edge where the faces were; `solidify` gives it thickness, `fill_holes` closes it");
    } else {
        extra["largest_move"] = json!((moved_max * 1e5).round() / 1e5);
    }
    crate::handlers::done(s, a, name, extra)
}
