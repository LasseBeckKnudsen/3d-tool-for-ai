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
        out.push(Limb { name: l.get("name").and_then(|n| n.as_str()).map(String::from).unwrap_or_else(|| format!("limb_{}", i + 1)), path, radii, depth, color: l.get("color").and_then(parse_color) });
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
        limbs.push(Limb { name, path: conv.iter().map(|c| c.0).collect(), radii: conv.iter().map(|c| c.1).collect(), depth, color });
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
    let want_colors = a.bool_or("colors", false)?;
    let mut face_col: Vec<[f32; 3]> = Vec::new();
    if want_colors {
        for f in 0..m.num_faces() {
            let c = m.face_centroid(f);
            // The picture's colour area where there is one, otherwise the nearest limb's colour.
            let col = outline.as_ref().and_then(|o| o.region_color(c.x, c.z)).map(quant).unwrap_or_else(|| {
                let best = (0..limbs.len()).min_by(|x, y| limb_dist(&limbs[*x], c, 1.0).partial_cmp(&limb_dist(&limbs[*y], c, 1.0)).unwrap()).unwrap();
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
            s.scene.objects[ix].1.color = Some(fallback);
        }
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
