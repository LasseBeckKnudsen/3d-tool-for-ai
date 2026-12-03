//! Materials, textures, colour regions of a reference image, inflating, scattering, loops.

use crate::handlers::{create, done, err, hex, object_name, write_png};
use crate::imgcmp;
use crate::material::Texture;
use crate::mesh::{Mesh, V3};
use crate::remesh;
use crate::session::{Args, KilnError, Session, R};
use serde_json::{json, Value};
use std::sync::Arc;

fn color_value(v: &Value) -> Option<[f32; 3]> {
    if let Some(s) = v.as_str() {
        let h = s.trim_start_matches('#');
        let n = u32::from_str_radix(h, 16).ok().filter(|_| h.len() == 6)?;
        return Some([((n >> 16) & 255) as f32 / 255.0, ((n >> 8) & 255) as f32 / 255.0, (n & 255) as f32 / 255.0]);
    }
    let a = v.as_array().filter(|a| a.len() == 3)?;
    Some([a[0].as_f64()? as f32, a[1].as_f64()? as f32, a[2].as_f64()? as f32].map(|c| c.clamp(0.0, 1.0)))
}

fn targets(s: &Session, a: &Args) -> Result<Vec<String>, KilnError> {
    let names = match (a.str("object")?, a.strings("objects")?) {
        (Some(o), None) => vec![o.to_string()],
        (None, Some(l)) if !l.is_empty() => l,
        _ => return Err(err("E_MISSING_PARAM", format!("{}: give 'object' or 'objects'", a.op))),
    };
    for n in &names {
        s.scene.index(n).ok_or_else(|| s.not_found(n))?;
    }
    Ok(names)
}

fn unit(a: &Args, key: &str) -> Result<Option<f32>, KilnError> {
    match a.num(key)? {
        None => Ok(None),
        Some(x) if (0.0..=1.0).contains(&x) => Ok(Some(x as f32)),
        Some(x) => Err(err("E_PARAM", format!("{}: '{key}' must be between 0 and 1, got {x}", a.op))),
    }
}

pub fn op_material(s: &mut Session, a: &Args) -> R {
    let names = targets(s, a)?;
    let tex = match a.str("texture")? {
        None => None,
        Some("none") => Some(None),
        Some(p) => Some(Some(Arc::new(Texture::load(&s.resolve(p)).map_err(|e| err("E_IO", format!("material: {e}")))?))),
    };
    let (color, emission) = (a.color("color")?, a.color("emission")?);
    let strength = a.num("emission_strength")?;
    let (opacity, metallic, roughness) = (unit(a, "opacity")?, unit(a, "metallic")?, unit(a, "roughness")?);
    let cutout = match a.get("cutout") {
        None => None,
        Some(Value::Bool(b)) => Some(b.then_some(0.5)),
        Some(v) => Some(Some(v.as_f64().filter(|x| (0.0..=1.0).contains(x)).ok_or_else(|| err("E_PARAM", "material: 'cutout' must be true, false or a number between 0 and 1"))? as f32)),
    };
    let (double_sided, tint) = (a.get("double_sided").and_then(|v| v.as_bool()), a.get("tint").and_then(|v| v.as_bool()));
    if color.is_none() && emission.is_none() && strength.is_none() && opacity.is_none() && metallic.is_none() && roughness.is_none() && cutout.is_none() && double_sided.is_none() && tint.is_none() && tex.is_none() {
        return Err(err("E_MISSING_PARAM", "material: nothing to change").hint("set any of color, emission, emission_strength, opacity, double_sided, metallic, roughness, texture, cutout, tint"));
    }
    let mut out = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    for n in &names {
        let i = s.scene.index(n).unwrap();
        if let Some(Some(_)) = &tex {
            if !s.scene.objects[i].1.mesh.has_uvs() {
                return Err(err("E_NO_UVS", format!("material: '{n}' has no UVs, so a texture cannot be placed on it")).hint("run `unwrap` first (method \"planar\" for a flat card), or use `project_texture` to project an image straight onto the model"));
            }
        }
        let o = &mut s.scene.objects[i].1;
        if let Some(c) = color {
            o.color = Some(c);
        }
        let m = &mut o.mat;
        if let Some(e) = emission {
            m.emission = e;
            if m.emission_strength == 0.0 {
                m.emission_strength = 1.0;
            }
        }
        if let Some(x) = strength {
            m.emission_strength = x.max(0.0) as f32;
            if m.emission == [0.0; 3] && x > 0.0 {
                m.emission = o.color.unwrap_or([1.0, 1.0, 1.0]);
            }
        }
        if let Some(x) = opacity {
            m.opacity = x;
        }
        if let Some(x) = metallic {
            m.metallic = x;
        }
        if let Some(x) = roughness {
            m.roughness = x;
        }
        if let Some(b) = double_sided {
            m.double_sided = b;
        }
        if let Some(b) = tint {
            m.tint = b;
        }
        if let Some(t) = &tex {
            m.texture = t.clone();
            match t {
                Some(t) if t.has_alpha && cutout.is_none() => {
                    m.cutout = Some(0.5);
                    notes.push("the texture has transparent areas, so they are cut out (cutout 0.5). Pass \"cutout\": false to keep them solid".into());
                }
                None => m.cutout = None,
                _ => {}
            }
        }
        if let Some(c) = cutout {
            m.cutout = c;
        }
        let mut v = m.to_json();
        v["object"] = json!(n);
        v["color"] = json!(o.color.map(hex));
        out.push(v);
    }
    notes.dedup();
    let mut v = json!({"op": "material", "materials": out, "note": "renders show textures, cut-outs, glow and see-through surfaces; GLB export carries all of it"});
    if !notes.is_empty() {
        v["notes"] = json!(notes);
    }
    Ok(v)
}

/// Paint simple shapes into a PNG to use as a texture (leaf cards, decals, signs).
pub fn op_draw_texture(s: &mut Session, a: &Args) -> R {
    let path = s.resolve(a.str_req("path")?);
    let (w, h) = match a.get("size") {
        None => (256usize, 256usize),
        Some(v) if v.is_u64() => (v.as_u64().unwrap() as usize, v.as_u64().unwrap() as usize),
        Some(v) => {
            let l = v.as_array().filter(|l| l.len() == 2).and_then(|l| Some((l[0].as_u64()? as usize, l[1].as_u64()? as usize)));
            l.ok_or_else(|| err("E_PARAM", "draw_texture: 'size' must be a number or [width, height]"))?
        }
    };
    if !(8..=2048).contains(&w) || !(8..=2048).contains(&h) {
        return Err(err("E_PARAM", "draw_texture: size must be between 8 and 2048 pixels"));
    }
    let bg = match a.get("background") {
        None => [0.0, 0.0, 0.0, 0.0],
        Some(Value::String(t)) if t == "transparent" => [0.0, 0.0, 0.0, 0.0],
        Some(v) => {
            let c = color_value(v).ok_or_else(|| err("E_PARAM", "draw_texture: 'background' must be \"transparent\" or a colour"))?;
            [c[0], c[1], c[2], 1.0]
        }
    };
    let shapes = a.get("shapes").and_then(|v| v.as_array()).ok_or_else(|| err("E_MISSING_PARAM", "draw_texture: 'shapes' must be a list").hint("each shape has a colour and one of: \"polygon\": [[x,y],...], \"circle\": [cx, cy, radius], \"rect\": [x0, y0, x1, y1]; coordinates run 0..1 with the origin at the bottom-left"))?;
    enum Shape {
        Poly(Vec<(f32, f32)>),
        Circle(f32, f32, f32),
        Rect(f32, f32, f32, f32),
    }
    let nums = |v: &Value, n: usize| -> Option<Vec<f32>> { v.as_array().filter(|l| l.len() == n)?.iter().map(|x| x.as_f64().map(|f| f as f32)).collect() };
    let mut parsed: Vec<(Shape, [f32; 4])> = Vec::new();
    for (i, sh) in shapes.iter().enumerate() {
        let bad = |m: &str| err("E_PARAM", format!("draw_texture: shape {i}: {m}"));
        let c = sh.get("color").and_then(color_value).ok_or_else(|| bad("needs a 'color'"))?;
        let al = sh.get("opacity").and_then(|o| o.as_f64()).unwrap_or(1.0).clamp(0.0, 1.0) as f32;
        let shape = if let Some(p) = sh.get("polygon") {
            let pts: Option<Vec<(f32, f32)>> = p.as_array().and_then(|l| l.iter().map(|q| nums(q, 2).map(|v| (v[0], v[1]))).collect());
            Shape::Poly(pts.filter(|p| p.len() >= 3).ok_or_else(|| bad("'polygon' must be a list of at least 3 [x, y] points"))?)
        } else if let Some(c) = sh.get("circle") {
            let v = nums(c, 3).ok_or_else(|| bad("'circle' must be [cx, cy, radius]"))?;
            Shape::Circle(v[0], v[1], v[2])
        } else if let Some(r) = sh.get("rect") {
            let v = nums(r, 4).ok_or_else(|| bad("'rect' must be [x0, y0, x1, y1]"))?;
            Shape::Rect(v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3]))
        } else {
            return Err(bad("needs one of 'polygon', 'circle' or 'rect'"));
        };
        parsed.push((shape, [c[0], c[1], c[2], al]));
    }
    let hit = |sh: &Shape, x: f32, y: f32| -> bool {
        match sh {
            Shape::Circle(cx, cy, r) => (x - cx).powi(2) + (y - cy).powi(2) <= r * r,
            Shape::Rect(x0, y0, x1, y1) => x >= *x0 && x <= *x1 && y >= *y0 && y <= *y1,
            Shape::Poly(p) => {
                let mut inside = false;
                let mut j = p.len() - 1;
                for i in 0..p.len() {
                    if (p[i].1 > y) != (p[j].1 > y) && x < (p[j].0 - p[i].0) * (y - p[i].1) / (p[j].1 - p[i].1) + p[i].0 {
                        inside = !inside;
                    }
                    j = i;
                }
                inside
            }
        }
    };
    let mut data = Vec::with_capacity(w * h * 4);
    let ss = 3;
    for py in 0..h {
        for px in 0..w {
            let mut acc = [0f32; 4];
            for sy in 0..ss {
                for sx in 0..ss {
                    let x = (px as f32 + (sx as f32 + 0.5) / ss as f32) / w as f32;
                    let y = 1.0 - (py as f32 + (sy as f32 + 0.5) / ss as f32) / h as f32;
                    let mut c = bg;
                    for (sh, col) in &parsed {
                        if hit(sh, x, y) {
                            let al = col[3];
                            let na = al + c[3] * (1.0 - al);
                            if na > 0.0 {
                                for k in 0..3 {
                                    c[k] = (col[k] * al + c[k] * c[3] * (1.0 - al)) / na;
                                }
                            }
                            c[3] = na;
                        }
                    }
                    for k in 0..3 {
                        acc[k] += c[k] * c[3];
                    }
                    acc[3] += c[3];
                }
            }
            let al = acc[3] / (ss * ss) as f32;
            for k in 0..3 {
                data.push(if acc[3] > 0.0 { (acc[k] / acc[3] * 255.0) as u8 } else { 0 });
            }
            data.push((al * 255.0) as u8);
        }
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc.write_header().map_err(|e| err("E_IO", e.to_string()))?;
        wr.write_image_data(&data).map_err(|e| err("E_IO", e.to_string()))?;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&path, &out).map_err(|e| err("E_IO", format!("draw_texture: cannot write {}: {e}", path.display())))?;
    Ok(json!({"op": "draw_texture", "path": path.to_string_lossy(), "size": [w, h], "shapes": parsed.len(), "transparent_background": bg[3] == 0.0,
        "next": "put it on an object that has UVs with {\"op\":\"material\",\"object\":...,\"texture\":<path>}; a `plane` with \"double_sided\": true makes a card"}))
}

/// Project an image straight onto objects from one side: the picture's subject is fitted
/// to the objects' outline in that view, and becomes their texture.
pub fn op_project_texture(s: &mut Session, a: &Args) -> R {
    let names = targets(s, a)?;
    let ipath = s.resolve(a.str_req("image")?);
    let mut tex = Arc::new(Texture::load(&ipath).map_err(|e| err("E_IO", format!("project_texture: {e}")))?);
    let pic = imgcmp::Picture { w: tex.w, h: tex.h, px: tex.px.clone() };
    let mask = imgcmp::mask(&pic, a.num_or("threshold", 40.0)?.clamp(1.0, 400.0));
    if a.str("fit")?.unwrap_or("subject") == "subject" && mask.on.iter().any(|b| *b) {
        // Spread the subject's edge colours over the background, so faces at the rim of the
        // model pick up the subject's colour instead of the backdrop.
        let (w, h) = (pic.w, pic.h);
        let mut px = pic.px.clone();
        // The outermost ring of the subject is blended with the backdrop: treat it as unknown too.
        let mut done = mask.on.clone();
        for _ in 0..(w.max(h) / 300).max(2) {
            let prev = done.clone();
            for i in 0..w * h {
                let (x, y) = (i % w, i / w);
                if prev[i] && (x == 0 || y == 0 || x + 1 == w || y + 1 == h || !prev[i - 1] || !prev[i + 1] || !prev[i - w] || !prev[i + w]) {
                    done[i] = false;
                }
            }
        }
        let mut queue: std::collections::VecDeque<usize> = (0..w * h).filter(|i| done[*i]).collect();
        while let Some(i) = queue.pop_front() {
            let (x, y) = (i % w, i / w);
            for j in [(x > 0).then(|| i - 1), (x + 1 < w).then(|| i + 1), (y > 0).then(|| i - w), (y + 1 < h).then(|| i + w)].into_iter().flatten() {
                if !done[j] {
                    done[j] = true;
                    px[j] = [px[i][0], px[i][1], px[i][2], 255];
                    queue.push_back(j);
                }
            }
        }
        let mut data = Vec::with_capacity(w * h * 3);
        for c in &px {
            data.extend_from_slice(&c[..3]);
        }
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut wr = enc.write_header().map_err(|e| err("E_IO", e.to_string()))?;
            wr.write_image_data(&data).map_err(|e| err("E_IO", e.to_string()))?;
        }
        let dir = s.base_dir.join("kiln_textures");
        let _ = std::fs::create_dir_all(&dir);
        let fill = dir.join(format!("{}_projected.png", ipath.file_stem().and_then(|n| n.to_str()).unwrap_or("image")));
        std::fs::write(&fill, &out).map_err(|e| err("E_IO", format!("project_texture: cannot write {}: {e}", fill.display())))?;
        tex = Arc::new(Texture::load(&fill).map_err(|e| err("E_IO", format!("project_texture: {e}")))?);
    }
    let (x0, y0, x1, y1) = match a.str("fit")?.unwrap_or("subject") {
        "subject" => mask.bbox().ok_or_else(|| err("E_GEOMETRY", "project_texture: no subject found in the image").hint("use \"fit\": \"image\" to map the whole picture"))?,
        "image" => (0, 0, pic.w, pic.h),
        o => return Err(err("E_PARAM", format!("project_texture: fit must be \"subject\" (the picture's subject fills the objects' outline) or \"image\" (the whole picture does), got \"{o}\""))),
    };
    let view = a.str("view")?.unwrap_or("front");
    // Screen right and up for each side, matching the render views.
    let (right, up) = match view {
        "front" => (V3::X, V3::Z),
        "back" => (-V3::X, V3::Z),
        "right" => (V3::Y, V3::Z),
        "left" => (-V3::Y, V3::Z),
        "top" => (V3::X, V3::Y),
        o => return Err(err("E_PARAM", format!("project_texture: view must be front, back, left, right or top, got \"{o}\""))),
    };
    let (mut lo, mut hi) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
    for n in &names {
        for p in &s.mesh(n)?.positions {
            let q = [p.dot(right), p.dot(up)];
            for k in 0..2 {
                lo[k] = lo[k].min(q[k]);
                hi[k] = hi[k].max(q[k]);
            }
        }
    }
    if !(hi[0] > lo[0] && hi[1] > lo[1]) {
        return Err(err("E_GEOMETRY", "project_texture: the objects have no extent in that view"));
    }
    for n in &names {
        let i = s.scene.index(n).unwrap();
        let mut m = (*s.scene.objects[i].1.mesh).clone();
        let mut uvs = Vec::with_capacity(m.corners.len());
        for &v in &m.corners {
            let p = m.positions[v as usize];
            let (u, w) = ((p.dot(right) - lo[0]) / (hi[0] - lo[0]), (p.dot(up) - lo[1]) / (hi[1] - lo[1]));
            let px = x0 as f64 + u * (x1 - x0) as f64;
            let py = y1 as f64 - w * (y1 - y0) as f64;
            uvs.push([(px / pic.w as f64) as f32, (1.0 - py / pic.h as f64) as f32]);
        }
        m.uvs = uvs;
        let o = &mut s.scene.objects[i].1;
        o.mesh = Arc::new(m);
        o.mat.texture = Some(tex.clone());
        o.mat.cutout = None;
        o.mat.tint = false;
    }
    Ok(json!({"op": "project_texture", "objects": names, "image": ipath.to_string_lossy(), "view": view,
        "texture": tex.path,
        "note": "the picture is pushed straight through the model from that side: faces seen from the opposite side show it mirrored (a face on the back of the head), and faces edge-on to the view show streaks. To fix the far side, give those parts their own object with a plain colour, or project a second picture onto them from that side. Objects projected together share one fit, so parts keep their place in the picture. Later edits that change the topology drop the UVs: project again as the last step",
        "next": "render to check; `reference` still compares outlines"}))
}

struct Frame {
    y1: f64,
    cx: f64,
    /// Model units per pixel.
    s: f64,
}

impl Frame {
    fn of(mask: &imgcmp::Mask, height: f64) -> Option<Frame> {
        let (x0, y0, x1, y1) = mask.bbox()?;
        Some(Frame { y1: y1 as f64, cx: (x0 + x1) as f64 * 0.5, s: height / (y1 - y0) as f64 })
    }
    fn x(&self, px: f64) -> f64 {
        (px - self.cx) * self.s
    }
    fn z(&self, py: f64) -> f64 {
        (self.y1 - py) * self.s
    }
}

fn r4(x: f64) -> f64 {
    (x * 1e4).round() / 1e4
}

fn load_regions(s: &Session, a: &Args) -> Result<(imgcmp::Picture, imgcmp::Mask, imgcmp::Regions), KilnError> {
    let p = s.resolve(a.str_req("image")?);
    let data = std::fs::read(&p).map_err(|e| err("E_IO", format!("{}: cannot read {}: {e}", a.op, p.display())))?;
    let pic = imgcmp::load(&data).map_err(|e| err("E_IO", format!("{}: {e}", a.op)))?;
    let mask = imgcmp::mask(&pic, a.num_or("threshold", 40.0)?.clamp(1.0, 400.0));
    let rg = imgcmp::segment(&pic, &mask, a.int_or("colors", 6)?.clamp(2, 24) as usize, a.num_or("min_area", 0.012)?.clamp(0.0, 0.5));
    if rg.list.is_empty() {
        return Err(err("E_GEOMETRY", format!("{}: no subject found in the image", a.op)).hint("use an image with the subject on a plain or transparent background; adjust `threshold`"));
    }
    Ok((pic, mask, rg))
}

pub fn op_segment(s: &mut Session, a: &Args) -> R {
    let (_pic, mask, rg) = load_regions(s, a)?;
    let height = a.pos("height", 1.0)?;
    let fr = Frame::of(&mask, height).unwrap();
    let total: usize = rg.list.iter().map(|r| r.area).sum();
    let list: Vec<Value> = rg
        .list
        .iter()
        .map(|r| {
            let (x0, y0, x1, y1) = r.bbox;
            json!({
                "region": r.id, "color": hex([r.color[0] as f32 / 255.0, r.color[1] as f32 / 255.0, r.color[2] as f32 / 255.0]),
                "area_percent": (r.area as f64 / total as f64 * 1000.0).round() / 10.0,
                "x": [r4(fr.x(x0 as f64)), r4(fr.x(x1 as f64))], "z": [r4(fr.z(y1 as f64)), r4(fr.z(y0 as f64))],
                "center": [r4(fr.x(r.centroid.0)), r4(fr.z(r.centroid.1))],
            })
        })
        .collect();
    let img = imgcmp::region_map(&rg, 900);
    let (path, bytes) = write_png(s, a, &img)?;
    Ok(json!({
        "op": "segment", "path": path, "bytes": bytes, "regions": list, "height": height,
        "how_to_read": "the picture is split into areas of similar colour, numbered biggest first; the map image shows each number on its area. x and z are each area's extent in model units, with the whole subject centred on x = 0, standing on z = 0 and `height` tall, as seen from the front",
        "next": "{\"op\":\"trace\",\"image\":...,\"mode\":\"inflate\",\"parts\":true} builds every area as a rounded, coloured part in place; \"region\": [ids] builds chosen areas as one part. Use the same `colors`, `min_area`, `threshold` and `height` so the numbers match. More `colors` splits finer; a larger `min_area` merges specks",
    }))
}

/// Rounded solid from a flat shape: thickness follows the puffed-up height field.
/// `shape` says which cells belong to this part; `field` is the half-thickness in cells.
fn inflate_mesh(shape: &dyn Fn(f64, f64) -> bool, field: &[f32], gw: usize, gh: usize, origin: (f64, f64), cell: f64, puff: f64, max_half: f64) -> Mesh {
    let sample = |x: f64, z: f64| -> f64 {
        // Bilinear lookup; the grid's row 0 is the top of the picture.
        let (fx, fy) = ((x - origin.0) / cell - 0.5, (origin.1 - z) / cell - 0.5);
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = (fx - x0, fy - y0);
        let at = |xi: f64, yi: f64| -> f64 {
            if xi < 0.0 || yi < 0.0 || xi >= gw as f64 || yi >= gh as f64 {
                0.0
            } else {
                field[yi as usize * gw + xi as usize] as f64
            }
        };
        let v = (at(x0, y0) * (1.0 - tx) + at(x0 + 1.0, y0) * tx) * (1.0 - ty) + (at(x0, y0 + 1.0) * (1.0 - tx) + at(x0 + 1.0, y0 + 1.0) * tx) * ty;
        (v * cell * puff).min(max_half)
    };
    let hmax = (field.iter().copied().fold(0f32, f32::max) as f64 * cell * puff).min(max_half);
    let ny = ((2.0 * hmax / cell).ceil() as usize + 5).max(6);
    let n = [gw + 4, ny, gh + 4];
    let org = V3::new(origin.0 - 2.0 * cell, -(ny as f64) * cell * 0.5, origin.1 - (gh as f64 + 2.0) * cell);
    let mut g = remesh::Grid::new(n, org, cell);
    let inside = |p: V3| -> bool { shape(p.x, p.z) && p.y.abs() < sample(p.x, p.z) };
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
    remesh::surface_nets_with(&g, Some(&inside))
}

/// `trace` in inflate mode, and any `trace` that names regions.
pub fn trace_inflate(s: &mut Session, a: &Args) -> R {
    let use_regions = a.has("region") || a.bool_or("parts", false)?;
    let height = a.pos("height", 1.0)?;
    let res = a.int_or("resolution", 90)?.clamp(24, 260) as usize;
    let puff = a.num_or("puff", 1.0)?.clamp(0.05, 4.0);
    let max_depth = a.num("depth")?;
    let smooth = a.int_or("smooth", 2)?.min(20);
    let p = s.resolve(a.str_req("image")?);
    let data = std::fs::read(&p).map_err(|e| err("E_IO", format!("trace: cannot read {}: {e}", p.display())))?;
    let pic = imgcmp::load(&data).map_err(|e| err("E_IO", format!("trace: {e}")))?;
    let mask = imgcmp::mask(&pic, a.num_or("threshold", 40.0)?.clamp(1.0, 400.0));
    let no_subject = || err("E_GEOMETRY", "trace: no subject found in the image").hint("use an image with the subject on a plain or transparent background; adjust `threshold`");
    let fr = Frame::of(&mask, height).ok_or_else(no_subject)?;
    let (bx0, by0, bx1, by1) = mask.bbox().unwrap();
    // Working grid over the subject's bounding box.
    let px_per_cell = ((bx1 - bx0).max(by1 - by0) as f64 / res as f64).max(1.0);
    let (gw, gh) = ((((bx1 - bx0) as f64 / px_per_cell).ceil() as usize + 2).max(4), (((by1 - by0) as f64 / px_per_cell).ceil() as usize + 2).max(4));
    let cell = px_per_cell * fr.s;
    let origin = (fr.x(bx0 as f64) - cell, fr.z(by0 as f64) + cell);
    let to_px = |i: usize, j: usize| -> Option<usize> {
        let (x, y) = (bx0 as f64 + (i as f64 - 0.5) * px_per_cell, by0 as f64 + (j as f64 - 0.5) * px_per_cell);
        (x >= 0.0 && y >= 0.0 && (x as usize) < pic.w && (y as usize) < pic.h).then(|| y as usize * pic.w + x as usize)
    };
    let grid_of = |on: &dyn Fn(usize) -> bool| -> Vec<bool> { (0..gw * gh).map(|c| to_px(c % gw, c / gw).map_or(false, |i| on(i))).collect() };
    let whole = grid_of(&|i| mask.on[i]);
    let max_half = max_depth.map_or(f64::INFINITY, |d| d * 0.5);
    let px_at = |x: f64, z: f64| -> Option<usize> {
        let (px, py) = (fr.cx + x / fr.s, fr.y1 - z / fr.s);
        (px >= 0.0 && py >= 0.0 && (px as usize) < pic.w && (py as usize) < pic.h).then(|| py as usize * pic.w + px as usize)
    };
    let finish = |mut m: Mesh| -> Mesh {
        crate::ops::smooth(&mut m, smooth, 0.5, false);
        m
    };
    if !use_regions {
        let field = imgcmp::puff(&whole, gw, gh);
        let m = finish(inflate_mesh(&|x, z| px_at(x, z).map_or(false, |i| mask.on[i]), &field, gw, gh, origin, cell, puff, max_half));
        if m.num_faces() == 0 {
            return Err(no_subject());
        }
        let mut v = create(s, a, "trace", m)?;
        v["mode"] = json!("inflate");
        v["note"] = json!("the outline is puffed up like a balloon: round where the shape is wide, thin where it is narrow, symmetric front to back, standing in the XZ plane. Thickness is a guess: scale Y with `transform`, or pass `puff` or `depth`. `segment` splits the picture into coloured parts that can be inflated one by one");
        return Ok(v);
    }
    let rg = imgcmp::segment(&pic, &mask, a.int_or("colors", 6)?.clamp(2, 24) as usize, a.num_or("min_area", 0.012)?.clamp(0.0, 0.5));
    let parts = a.bool_or("parts", false)?;
    let shared = a.bool_or("shared_body", parts)?;
    let body = if shared { Some(imgcmp::puff(&whole, gw, gh)) } else { None };
    let known = || rg.list.iter().map(|r| r.id.to_string()).collect::<Vec<_>>().join(", ");
    let groups: Vec<Vec<u16>> = if parts {
        rg.list.iter().map(|r| vec![r.id]).collect()
    } else {
        let ids: Vec<u16> = match a.get("region") {
            Some(v) if v.is_u64() => vec![v.as_u64().unwrap() as u16],
            Some(Value::Array(l)) => l.iter().map(|x| x.as_u64().map(|u| u as u16)).collect::<Option<_>>().ok_or_else(|| err("E_PARAM", "trace: 'region' must be a region number or a list of them"))?,
            _ => return Err(err("E_PARAM", "trace: 'region' must be a region number or a list of them")),
        };
        for id in &ids {
            if !rg.list.iter().any(|r| r.id == *id) {
                return Err(err("E_NOT_FOUND", format!("trace: the image has no region {id}")).hint(format!("regions: {}. Run `segment` with the same colors, min_area and threshold to see them", known())));
            }
        }
        vec![ids]
    };
    let base = a.str("name")?.map(|n| n.to_string());
    let explicit = a.color("color")?;
    let mut made = Vec::new();
    let mark = s.mark();
    for ids in &groups {
        let rmask = rg.mask_of(ids);
        let field_own;
        let field = match &body {
            Some(f) => f,
            None => {
                field_own = imgcmp::puff(&grid_of(&|i| rmask.on[i]), gw, gh);
                &field_own
            }
        };
        let m = finish(inflate_mesh(&|x, z| px_at(x, z).map_or(false, |i| rmask.on[i]), field, gw, gh, origin, cell, puff, max_half));
        if m.num_faces() == 0 {
            continue;
        }
        // Colour: area-weighted average of the regions in the part.
        let (mut c, mut n) = ([0f64; 3], 0f64);
        for r in rg.list.iter().filter(|r| ids.contains(&r.id)) {
            for k in 0..3 {
                c[k] += r.color[k] as f64 * r.area as f64;
            }
            n += r.area as f64;
        }
        let color = explicit.unwrap_or([(c[0] / n / 255.0) as f32, (c[1] / n / 255.0) as f32, (c[2] / n / 255.0) as f32]);
        let name = match (&base, parts) {
            (Some(b), true) => Some(format!("{b}_{}", ids[0])),
            (Some(b), false) => Some(b.clone()),
            (None, true) => Some(format!("part_{}", ids[0])),
            (None, false) => None,
        };
        match s.add(name.as_deref(), "trace", m, Some(color), a.bool_or("replace", false)?) {
            Ok(n) => made.push((n, ids.clone(), color)),
            Err(e) => {
                s.rollback(mark);
                return Err(e);
            }
        }
    }
    if made.is_empty() {
        return Err(no_subject());
    }
    let list: Vec<Value> = made.iter().map(|(n, ids, c)| json!({"object": n, "regions": ids, "color": hex(*c), "result": s.brief(n)})).collect();
    Ok(json!({
        "op": "trace", "mode": "inflate", "objects": list,
        "note": if shared {
            "each part is the slice of one puffed-up body that its colour area covers, so the parts fit together into the whole figure with the right colours. Parts are flat-sided where they meet their neighbours. Thickness is a guess from the outline: scale parts along Y, move them forward or back to layer them (a belt over a tunic), `smooth`, or replace a part with a hand-built one"
        } else {
            "the area is puffed up on its own: round where it is wide, thin where it is narrow. Thickness is a guess: scale Y with `transform`, or pass `puff` or `depth`"
        },
        "next": "render next to the picture with {\"op\":\"render\",\"beside\":<image>}; `project_texture` paints the picture onto the parts",
    }))
}

// ---------------------------------------------------------------- scatter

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

/// Copies of one object spread over the surface of another (leaves, roof tiles, stones, rivets).
pub fn op_scatter(s: &mut Session, a: &Args) -> R {
    let src_name = object_name(a)?;
    let on_name = a.str_req("on")?;
    let src = s.mesh(src_name)?.clone();
    let on = s.mesh(on_name)?.clone();
    let count = a.int_or("count", 100)?.clamp(1, 20_000) as usize;
    crate::handlers::guard("scatter", src.num_faces() * count)?;
    let mut rng = Rng(a.int_or("seed", 1)? as u64 * 0x9E3779B97F4A7C15 + 0x1234567);
    let scale = match a.get("scale") {
        None => (1.0, 1.0),
        Some(v) if v.is_number() => (v.as_f64().unwrap(), v.as_f64().unwrap()),
        Some(v) => v.as_array().filter(|l| l.len() == 2).and_then(|l| Some((l[0].as_f64()?, l[1].as_f64()?))).ok_or_else(|| err("E_PARAM", "scatter: 'scale' must be a number or [min, max]"))?,
    };
    let align = a.str("align")?.unwrap_or("normal");
    if !["normal", "up", "random"].contains(&align) {
        return Err(err("E_PARAM", format!("scatter: align must be \"normal\" (the copy's +Z follows the surface), \"up\" (stays upright) or \"random\", got \"{align}\"")));
    }
    let spin = a.num_or("spin", 360.0)?;
    let tilt = a.num_or("tilt", 0.0)?;
    let droop = a.num_or("droop", 0.0)?.clamp(0.0, 1.0);
    let offset = a.num_or("offset", 0.0)?;
    let faces = match a.get("faces") {
        Some(sel) => crate::select::select_faces(&on, sel).map_err(|e| err("E_PARAM", format!("scatter: {e}")))?,
        None => vec![true; on.num_faces()],
    };
    // Triangles with cumulative area for even coverage.
    let (tris, _, tsrc) = on.triangulate_corners();
    let mut cum = Vec::with_capacity(tris.len());
    let mut total = 0.0;
    let mut keep = Vec::new();
    for (t, f) in tris.iter().zip(&tsrc) {
        if !faces[*f as usize] {
            continue;
        }
        let (p0, p1, p2) = (on.positions[t[0] as usize], on.positions[t[1] as usize], on.positions[t[2] as usize]);
        total += (p1 - p0).cross(p2 - p0).length() * 0.5;
        cum.push(total);
        keep.push((p0, p1, p2));
    }
    if total <= 0.0 {
        return Err(err("E_EMPTY_SELECTION", "scatter: there is no surface to scatter on").hint("check the 'faces' selection on the target"));
    }
    let mut out = Mesh::new();
    for _ in 0..count {
        let r = rng.range(0.0, total);
        let ti = cum.partition_point(|c| *c < r).min(keep.len() - 1);
        let (p0, p1, p2) = keep[ti];
        let (mut u, mut v) = (rng.next(), rng.next());
        if u + v > 1.0 {
            u = 1.0 - u;
            v = 1.0 - v;
        }
        let pos = p0 + (p1 - p0) * u + (p2 - p0) * v;
        let n = (p1 - p0).cross(p2 - p0).normalize_or_zero();
        let mut zdir = match align {
            "normal" => n,
            "up" => V3::Z,
            _ => V3::new(rng.range(-1.0, 1.0), rng.range(-1.0, 1.0), rng.range(-1.0, 1.0)).normalize_or_zero(),
        };
        if droop > 0.0 {
            zdir = (zdir * (1.0 - droop) + (zdir - V3::Z * 1.2) * droop).normalize_or_zero();
        }
        if zdir == V3::ZERO {
            zdir = V3::Z;
        }
        let helper = if zdir.z.abs() < 0.95 { V3::Z } else { V3::X };
        let xdir = helper.cross(zdir).normalize();
        let ydir = zdir.cross(xdir);
        let sp = rng.range(-spin * 0.5, spin * 0.5).to_radians();
        let (tx, ty) = (rng.range(-tilt, tilt).to_radians(), rng.range(-tilt, tilt).to_radians());
        let sc = rng.range(scale.0, scale.1);
        let mut copy = src.clone();
        for p in &mut copy.positions {
            // Spin about the copy's own Z, tilt, then place.
            let q = V3::new(p.x * sp.cos() - p.y * sp.sin(), p.x * sp.sin() + p.y * sp.cos(), p.z) * sc;
            let q = V3::new(q.x, q.y * tx.cos() - q.z * tx.sin(), q.y * tx.sin() + q.z * tx.cos());
            let q = V3::new(q.x * ty.cos() + q.z * ty.sin(), q.y, -q.x * ty.sin() + q.z * ty.cos());
            *p = pos + n * offset + xdir * q.x + ydir * q.y + zdir * q.z;
        }
        out.append(&copy);
    }
    let i = s.scene.index(src_name).unwrap();
    let (color, shade, mat) = (s.scene.objects[i].1.color, s.scene.objects[i].1.shade, s.scene.objects[i].1.mat.clone());
    if !a.bool_or("keep_source", false)? {
        s.remove(src_name)?;
    }
    let name = s.add(a.str("name")?, "scatter", out, color, a.bool_or("replace", false)?)?;
    let j = s.scene.index(&name).unwrap();
    s.scene.objects[j].1.shade = shade;
    s.scene.objects[j].1.mat = mat;
    done(s, a, &name, json!({"copies": count, "on": on_name, "note": "all copies are one object with the source's colour and material. The same seed gives the same layout"}))
}

/// Run a list of operations several times with a counter, so repeated parts need no outside script.
pub fn op_repeat(s: &mut Session, a: &Args) -> R {
    let count = a.int_or("count", 0)?;
    if count == 0 || count > 5000 {
        return Err(err("E_PARAM", "repeat: 'count' must be between 1 and 5000"));
    }
    let ops = a.get("ops").and_then(|v| v.as_array()).ok_or_else(|| err("E_MISSING_PARAM", "repeat: 'ops' must be a list of operations"))?;
    let var = a.str("var")?.unwrap_or("i");
    let mut vars = a.get("vars").and_then(|v| v.as_object()).cloned().unwrap_or_default();
    let mark = s.mark();
    let mut last = Value::Null;
    let mut steps = 0;
    for i in 0..count {
        vars.insert(var.to_string(), json!(i));
        vars.insert("t".to_string(), json!(if count > 1 { i as f64 / (count - 1) as f64 } else { 0.0 }));
        vars.insert("count".to_string(), json!(count));
        for (k, op) in ops.iter().enumerate() {
            let r = crate::guide::substitute(op, &vars).map_err(|e| err("E_PARAM", format!("repeat: pass {i}, operation {k}: {e}"))).and_then(|o| s.exec(&o));
            match r {
                Ok(v) => {
                    last = v;
                    steps += 1;
                }
                Err(e) => {
                    s.rollback(mark);
                    let mut out = err("E_REPEAT", format!("repeat failed at pass {i}, operation {k}: {}", e.message));
                    out.hint = Some(format!("{}nothing was applied", e.hint.map(|h| format!("{h}. ")).unwrap_or_default()));
                    return Err(out);
                }
            }
        }
    }
    Ok(json!({"op": "repeat", "passes": count, "steps": steps, "last_result": last,
        "note": "each step is recorded as its own operation. Inside the ops, \"$i\" is the pass number from 0, \"$t\" runs 0 to 1, \"=expr\" does arithmetic (sin and cos take degrees) and \"${i}\" inserts into names"}))
}
