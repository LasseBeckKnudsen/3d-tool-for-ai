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
    crate::handlers::group_names(s, a)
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

/// Enlarge part of a reference picture with a ruled grid in model units, to read positions off it.
pub fn op_zoom(s: &mut Session, a: &Args) -> R {
    let p = s.resolve(a.str_req("image")?);
    let data = std::fs::read(&p).map_err(|e| err("E_IO", format!("zoom: cannot read {}: {e}", p.display())))?;
    let pic = imgcmp::load(&data).map_err(|e| err("E_IO", format!("zoom: {e}")))?;
    let mask = imgcmp::mask(&pic, a.num_or("threshold", 40.0)?.clamp(1.0, 400.0));
    let height = a.pos("height", 1.0)?;
    let fr = Frame::of(&mask, height).ok_or_else(|| err("E_GEOMETRY", "zoom: no subject found in the image").hint("use an image with the subject on a plain or transparent background; adjust \"threshold\""))?;
    let (bx0, by0, bx1, by1) = mask.bbox().unwrap();
    // The window in model units: [x0, z0, x1, z1]; the whole subject with a margin when not given.
    let (x0, z0, x1, z1) = match a.get("box") {
        Some(v) => {
            let c: Vec<f64> = v.as_array().map(|l| l.iter().filter_map(|x| x.as_f64()).collect()).unwrap_or_default();
            if c.len() != 4 || c[2] <= c[0] || c[3] <= c[1] {
                return Err(err("E_PARAM", "zoom: 'box' is [x0, z0, x1, z1] in model units with x0 < x1 and z0 < z1").hint("x is 0 at the middle of the subject, z is 0 at its lowest point; run zoom without 'box' first to see the whole subject with its grid"));
            }
            if c.iter().any(|v| v.abs() > height * 6.0) {
                return Err(err("E_PARAM", format!("zoom: 'box' {:?} is far outside a subject {height} tall: it is in model units, not pixels", c)).hint("x is 0 at the middle of the subject, z is 0 at its lowest point and `height` at its top; run zoom without 'box' first and read the window off its ruler"));
            }
            (c[0], c[1], c[2], c[3])
        }
        None => {
            let m = height * 0.04;
            (fr.x(bx0 as f64) - m, fr.z(by1 as f64) - m, fr.x(bx1 as f64) + m, fr.z(by0 as f64) + m)
        }
    };
    let size = a.int_or("size", 1100)?.clamp(200, 2400) as f64;
    let k = size / (x1 - x0).max(z1 - z0);
    let (w, h) = (((x1 - x0) * k).round().max(8.0) as u32, ((z1 - z0) * k).round().max(8.0) as u32);
    let (ml, mb) = (64i32, 26i32);
    let mut img = crate::render::Image::new(w + ml as u32, h + mb as u32, [255, 255, 255]);
    for py in 0..h {
        for px in 0..w {
            let (mx, mz) = (x0 + (px as f64 + 0.5) / k, z1 - (py as f64 + 0.5) / k);
            let (sx, sy) = (fr.cx + mx / fr.s, fr.y1 - mz / fr.s);
            let c = if sx >= 0.0 && sy >= 0.0 && (sx as usize) < pic.w && (sy as usize) < pic.h { let q = pic.px[sy as usize * pic.w + sx as usize]; [q[0], q[1], q[2]] } else { [225, 225, 225] };
            img.put(px as i32 + ml, py as i32, c);
        }
    }
    let step = match a.num("grid")? {
        Some(g) if g > 0.0 => g,
        _ => {
            let raw = (x1 - x0).max(z1 - z0) / 10.0;
            let mag = 10f64.powf(raw.log10().floor());
            [1.0, 2.0, 5.0, 10.0].iter().map(|m| m * mag).find(|v| *v >= raw).unwrap_or(mag * 10.0)
        }
    };
    let dec = if step >= 1.0 { 0 } else { (-step.log10() - 1e-9).ceil() as usize };
    let clean = |v: f64| if v.abs() < step * 0.01 { 0.0 } else { v };
    let ink = [225u8, 30, 60];
    let mut gx = (x0 / step).ceil() * step;
    while gx <= x1 {
        let px = ((gx - x0) * k) as i32 + ml;
        for py in (0..h as i32).step_by(if gx.abs() < step * 0.01 { 1 } else { 3 }) {
            img.put(px, py, ink);
        }
        // Label only every n-th line when the labels would run into each other.
        let label = format!("{:.*}", dec, clean(gx));
        let every = (((label.len() as f64 + 1.5) * 12.0) / (step * k).max(1.0)).ceil().max(1.0) as i64;
        if ((gx / step).round() as i64).rem_euclid(every) == 0 {
            img.text(px - label.len() as i32 * 6, h as i32 + 8, &label, 2, [0, 0, 0]);
        }
        gx += step;
    }
    let mut gz = (z0 / step).ceil() * step;
    while gz <= z1 {
        let py = ((z1 - gz) * k) as i32;
        for px in (0..w as i32).step_by(if gz.abs() < step * 0.01 { 1 } else { 3 }) {
            img.put(px + ml, py, ink);
        }
        img.text(4, py - 6, &format!("{:.*}", dec, clean(gz)), 2, [0, 0, 0]);
        gz += step;
    }
    let (path, bytes) = write_png(s, a, &img)?;
    Ok(json!({
        "op": "zoom", "path": path, "bytes": bytes, "box": [r4(x0), r4(z0), r4(x1), r4(z1)], "grid": step, "height": height,
        "subject": {"x": [r4(fr.x(bx0 as f64)), r4(fr.x(bx1 as f64))], "z": [0.0, r4(height)]},
        "how_to_read": "look at the picture: the dotted lines are a ruler in model units, x across (0 at the middle of the subject, solid line) and z up (0 at its lowest point), numbered along the bottom and the left. Read each part's corners off the lines and use them as [x, z] points in `prism` with axis y, `tube` paths, `lathe` profiles or `at`. For a side view of a long object the picture's x is the model's length",
        "next": "zoom again with \"box\": [x0, z0, x1, z1] around one part for a finer ruler",
    }))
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

/// Wide areas are flatter than they are wide (a chest is not as deep as it is broad), narrow
/// ones stay round (an arm). Compresses the half-thickness above a reference value.
fn flatten_field(field: &mut [f32], reference: f32, amount: f32) {
    if amount <= 0.0 || reference <= 0.0 {
        return;
    }
    let e = 1.0 - amount.clamp(0.0, 0.95);
    for v in field.iter_mut() {
        if *v > reference {
            *v = reference * (*v / reference).powf(e);
        }
    }
}

/// Like `inflate_mesh`, but the slab at each point is given directly as (centre y, half depth).
fn inflate_slab(shape: &dyn Fn(f64, f64) -> bool, slab: &dyn Fn(f64, f64) -> (f64, f64), yrange: (f64, f64), gw: usize, gh: usize, origin: (f64, f64), cell: f64) -> Mesh {
    let ny = (((yrange.1 - yrange.0) / cell).ceil() as usize + 6).max(6);
    let n = [gw + 4, ny, gh + 4];
    let org = V3::new(origin.0 - 2.0 * cell, yrange.0 - 3.0 * cell, origin.1 - (gh as f64 + 2.0) * cell);
    let mut g = remesh::Grid::new(n, org, cell);
    let inside = |p: V3| -> bool {
        if !shape(p.x, p.z) {
            return false;
        }
        let (c, h) = slab(p.x, p.z);
        (p.y - c).abs() < h
    };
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
    let flat = a.num_or("flatten", 0.5)?.clamp(0.0, 0.95) as f32;
    let puffed = |inside: &[bool]| -> Vec<f32> {
        let mut f = imgcmp::puff(inside, gw, gh);
        flatten_field(&mut f, (0.06 * height / cell) as f32, flat);
        f
    };
    let px_at = |x: f64, z: f64| -> Option<usize> {
        let (px, py) = (fr.cx + x / fr.s, fr.y1 - z / fr.s);
        (px >= 0.0 && py >= 0.0 && (px as usize) < pic.w && (py as usize) < pic.h).then(|| py as usize * pic.w + px as usize)
    };
    let finish = |mut m: Mesh| -> Mesh {
        crate::ops::smooth(&mut m, smooth, 0.5, false);
        m
    };
    if !use_regions {
        let field = puffed(&whole);
        let shape = |x: f64, z: f64| px_at(x, z).map_or(false, |i| mask.on[i]);
        let mut with_side = false;
        let m = if let Some(sp) = a.str("side")? {
            // A side picture gives the real depth: at each height the cross-section keeps its
            // rounded front-view profile but is stretched to the side picture's extent.
            let sp = s.resolve(sp);
            let sdata = std::fs::read(&sp).map_err(|e| err("E_IO", format!("trace: cannot read {}: {e}", sp.display())))?;
            let spic = imgcmp::load(&sdata).map_err(|e| err("E_IO", format!("trace: {e}")))?;
            let smask = imgcmp::mask(&spic, a.num_or("threshold", 40.0)?.clamp(1.0, 400.0));
            let sf = Frame::of(&smask, height).ok_or_else(|| err("E_GEOMETRY", "trace: no subject found in the side image"))?;
            // Per pixel row of the side picture: (centre y, half depth) in model units.
            let rows: Vec<Option<(f64, f64)>> = (0..spic.h)
                .map(|y| {
                    let row = &smask.on[y * spic.w..(y + 1) * spic.w];
                    let (a0, a1) = (row.iter().position(|b| *b)?, row.iter().rposition(|b| *b)?);
                    Some((sf.x((a0 + a1) as f64 * 0.5), ((a1 - a0) as f64 * 0.5 * sf.s).max(cell * 0.5)))
                })
                .collect();
            let side_at = |z: f64| -> Option<(f64, f64)> {
                let y = sf.y1 - z / sf.s;
                if y < 0.0 { None } else { rows.get(y as usize).copied().flatten() }
            };
            // Largest front-view thickness in each grid row, lightly blurred, to normalise against.
            let raw: Vec<f32> = (0..gh).map(|j| field[j * gw..(j + 1) * gw].iter().copied().fold(0f32, f32::max)).collect();
            let rowmax: Vec<f32> = (0..gh).map(|j| (j.saturating_sub(1)..(j + 2).min(gh)).map(|q| raw[q]).fold(0f32, f32::max).max(1e-3)).collect();
            let bil = |x: f64, z: f64| -> f64 {
                let (fx, fy) = ((x - origin.0) / cell - 0.5, (origin.1 - z) / cell - 0.5);
                let (x0, y0) = (fx.floor(), fy.floor());
                let (tx, ty) = (fx - x0, fy - y0);
                let at = |xi: f64, yi: f64| -> f64 { if xi < 0.0 || yi < 0.0 || xi >= gw as f64 || yi >= gh as f64 { 0.0 } else { field[yi as usize * gw + xi as usize] as f64 } };
                (at(x0, y0) * (1.0 - tx) + at(x0 + 1.0, y0) * tx) * (1.0 - ty) + (at(x0, y0 + 1.0) * (1.0 - tx) + at(x0 + 1.0, y0 + 1.0) * tx) * ty
            };
            let slab = |x: f64, z: f64| -> (f64, f64) {
                let j = (((origin.1 - z) / cell) as isize).clamp(0, gh as isize - 1) as usize;
                let rel = (bil(x, z) / rowmax[j] as f64).clamp(0.0, 1.0);
                match side_at(z) {
                    // Square root keeps the section full and round rather than pointed.
                    Some((c, h)) => (c, h * rel.sqrt().max(0.05)),
                    None => (0.0, bil(x, z) * cell),
                }
            };
            let (mut y0, mut y1) = (f64::MAX, f64::MIN);
            for r in rows.iter().flatten() {
                y0 = y0.min(r.0 - r.1);
                y1 = y1.max(r.0 + r.1);
            }
            with_side = true;
            finish(inflate_slab(&shape, &slab, (y0, y1), gw, gh, origin, cell))
        } else {
            finish(inflate_mesh(&shape, &field, gw, gh, origin, cell, puff, max_half))
        };
        if m.num_faces() == 0 {
            return Err(no_subject());
        }
        let mut v = create(s, a, "trace", m)?;
        if with_side {
            v["mode"] = json!("inflate");
            v["depth_from"] = json!("side picture");
            v["note"] = json!("the front outline comes from `image` and the depth at every height from `side`, with rounded cross-sections between them. Front and side silhouettes both match their pictures");
            return Ok(v);
        }
        v["depth_from"] = json!("a guess: there is no side picture");
        v["mode"] = json!("inflate");
        v["note"] = json!("the outline is puffed up like a balloon: round where the shape is wide, thin where it is narrow, symmetric front to back, standing in the XZ plane. Thickness is a guess: scale Y with `transform`, or pass `puff` or `depth`. `segment` splits the picture into coloured parts that can be inflated one by one");
        return Ok(v);
    }
    let rg = imgcmp::segment(&pic, &mask, a.int_or("colors", 6)?.clamp(2, 24) as usize, a.num_or("min_area", 0.012)?.clamp(0.0, 0.5));
    let parts = a.bool_or("parts", false)?;
    let shared = a.bool_or("shared_body", parts)?;
    let body = if shared { Some(puffed(&whole)) } else { None };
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
                field_own = puffed(&grid_of(&|i| rmask.on[i]));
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

/// Tapering, flattened locks growing out of a surface: hair, fur, grass, fronds, feathers, tentacles.
pub fn op_strands(s: &mut Session, a: &Args) -> R {
    let on_name = a.str_req("on")?;
    let on = s.mesh(on_name)?.clone();
    let count = a.int_or("count", 40)?.clamp(1, 5000) as usize;
    let seg = a.int_or("segments", 4)?.clamp(3, 24) as u32;
    let steps = a.int_or("steps", 4)?.clamp(2, 24) as usize;
    crate::handlers::guard("strands", count * steps * seg as usize)?;
    let pair = |key: &str, d: (f64, f64)| -> Result<(f64, f64), KilnError> {
        match a.get(key) {
            None => Ok(d),
            Some(v) if v.is_number() => Ok((v.as_f64().unwrap(), v.as_f64().unwrap())),
            Some(v) => v.as_array().filter(|l| l.len() == 2).and_then(|l| Some((l[0].as_f64()?, l[1].as_f64()?))).ok_or_else(|| err("E_PARAM", format!("strands: '{key}' must be a number or [min, max]"))),
        }
    };
    let (lo, hi) = on.bbox().ok_or_else(|| err("E_NO_OP", "strands: the target has no surface"))?;
    let ext = (hi - lo).max(V3::splat(1e-12));
    let size = (hi - lo).length();
    let length = pair("length", (size * 0.25, size * 0.4))?;
    if length.0 <= 0.0 || length.1 < length.0 {
        return Err(err("E_PARAM", "strands: 'length' must be positive, as a number or [min, max]"));
    }
    let width = pair("width", (length.1 * 0.22, length.1 * 0.22))?;
    let flat = a.num_or("flat", 0.4)?.clamp(0.02, 1.0);
    let droop = a.num_or("droop", 0.5)?.clamp(-1.0, 2.0);
    let curl = a.num_or("curl", 0.15)?.clamp(0.0, 1.0);
    let lean = a.num_or("lean", if a.has("direction") { 0.5 } else { 0.0 })?.clamp(0.0, 1.0);
    let dir = a.vec3("direction")?.map(|d| d.normalize_or_zero()).unwrap_or(V3::ZERO);
    let wh = match a.str("where")? {
        None => None,
        Some(src) => Some(crate::expr::parse(src, &["x", "y", "z", "nx", "ny", "nz", "u", "v", "w"]).map_err(|e| err("E_PARAM", format!("strands: 'where': {e}")).hint("variables: x y z (root position), nx ny nz (surface normal there), u v w (0..1 across the target's box). Example: \"w > 0.5 and ny > -0.3\" keeps roots on the upper half and off the face"))?),
    };
    let mut rng = Rng(a.int_or("seed", 1)? as u64 * 0x9E3779B97F4A7C15 + 0x7654321);
    let (tris, _, _) = on.triangulate_corners();
    let mut cum = vec![];
    let mut keep = vec![];
    let mut total = 0.0;
    for t in &tris {
        let (p0, p1, p2) = (on.positions[t[0] as usize], on.positions[t[1] as usize], on.positions[t[2] as usize]);
        let nrm = (p1 - p0).cross(p2 - p0);
        if let Some(w) = &wh {
            let c = (p0 + p1 + p2) / 3.0;
            let (n, q) = (nrm.normalize_or_zero(), (c - lo) / ext);
            if crate::expr::eval(w, &[c.x, c.y, c.z, n.x, n.y, n.z, q.x, q.y, q.z]) == 0.0 {
                continue;
            }
        }
        total += nrm.length() * 0.5;
        cum.push(total);
        keep.push((p0, p1, p2));
    }
    if total <= 0.0 {
        return Err(err("E_EMPTY_SELECTION", format!("strands: 'where' leaves no surface on '{on_name}' to grow from; it spans x {:.3}..{:.3}, y {:.3}..{:.3}, z {:.3}..{:.3}", lo.x, hi.x, lo.y, hi.y, lo.z, hi.z)));
    }
    let mut out = Mesh::new();
    for _ in 0..count {
        let r = rng.range(0.0, total);
        let (p0, p1, p2) = keep[cum.partition_point(|c| *c < r).min(keep.len() - 1)];
        let (mut u, mut v) = (rng.next(), rng.next());
        if u + v > 1.0 {
            u = 1.0 - u;
            v = 1.0 - v;
        }
        let n = (p1 - p0).cross(p2 - p0).normalize_or_zero();
        let len = rng.range(length.0, length.1);
        let wd = rng.range(width.0, width.1) * 0.5;
        let mut d = (n * (1.0 - lean) + dir * lean).normalize_or_zero();
        if d == V3::ZERO {
            d = n;
        }
        // Sideways bend, random left or right, perpendicular to the growth direction.
        let helper = if d.z.abs() < 0.9 { V3::Z } else { V3::X };
        let side = d.cross(helper).normalize() * if rng.next() < 0.5 { -1.0 } else { 1.0 };
        let bend = side * curl * rng.range(0.3, 1.0);
        // Start a little inside the surface so the root is hidden.
        let mut p = p0 + (p1 - p0) * u + (p2 - p0) * v - n * wd * flat * 0.5;
        let mut path = vec![p];
        let mut radii = vec![wd * 0.8];
        for k in 1..steps {
            let t = k as f64 / (steps - 1) as f64;
            d = (d + (V3::NEG_Z * droop + bend) * (1.6 / (steps - 1) as f64)).normalize_or_zero();
            p += d * len / (steps - 1) as f64;
            path.push(p);
            // Widest a third of the way along, then down to a point.
            radii.push(wd * if t < 0.33 { 0.8 + 0.2 * t / 0.33 } else { (1.0 - (t - 0.33) / 0.67).powf(0.8).max(0.04) });
        }
        // The flat side lies against the surface.
        let flow = (path[steps - 1] - path[0]).normalize_or_zero();
        let mut wide = n.cross(flow);
        if wide.length() < 0.2 {
            let ang = rng.range(0.0, std::f64::consts::TAU);
            let hx = if flow.z.abs() < 0.9 { flow.cross(V3::Z).normalize() } else { V3::X };
            wide = hx * ang.cos() + flow.cross(hx) * ang.sin();
        }
        out.append(&crate::primitives::tube_flat(&path, &radii, seg, false, true, flat, Some(wide.normalize())));
    }
    let color = match a.get("color") {
        Some(_) => None,
        None => s.scene.index(on_name).map(|i| s.scene.objects[i].1.color),
    };
    let mut v = create(s, a, "strands", out)?;
    let name = v["object"].as_str().unwrap_or("strands").to_string();
    if let Some(ix) = s.scene.index(&name) {
        s.scene.objects[ix].1.shade = Some(50.0);
        if let Some(c) = color {
            s.scene.objects[ix].1.color = c;
        }
    }
    v["strands"] = json!(count);
    v["note"] = json!("all strands are one object. Look at it from the side and back: raise 'droop' if they stick out, lower it if they hang flat; 'where' limits where roots sit. `fuse` with the head or body joins them into one skin");
    Ok(v)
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
                    let naming = if e.code == "E_EXISTS" { "every pass must make differently named objects: put the counter in the name as \"post_${i}\" (dollar sign and braces), not \"post_{i}\". " } else { "" };
                    out.hint = Some(format!("{naming}{}nothing was applied", e.hint.map(|h| format!("{h}. ")).unwrap_or_default()));
                    return Err(out);
                }
            }
        }
    }
    Ok(json!({"op": "repeat", "passes": count, "steps": steps, "last_result": last,
        "note": "each step is recorded as its own operation. Inside the ops, \"$i\" is the pass number from 0, \"$t\" runs 0 to 1, \"=expr\" does arithmetic (sin and cos take degrees) and \"${i}\" inserts into names"}))
}

// ------------------------------------------------------------------ start from a picture

/// One call that turns a reference picture into a starting point: an inflated, painted
/// guide with the picture's exact front outline, a numbered part map, and a first render.
pub fn op_blockout(s: &mut Session, a: &Args) -> R {
    let mark = s.mark();
    let r = blockout_steps(s, a);
    if r.is_err() {
        s.rollback(mark);
    }
    r
}

fn blockout_steps(s: &mut Session, a: &Args) -> R {
    let image = a.str_req("image")?.to_string();
    let height = a.pos("height", 1.0)?;
    let name = a.str("name")?.unwrap_or("guide").to_string();
    let step = |s: &mut Session, mut op: Value| -> R {
        if let Some(t) = a.get("threshold") {
            op["threshold"] = t.clone();
        }
        s.exec(&op)
    };
    let has_side = a.has("side");
    // With a side picture the depth is measured; without one the body is built from the
    // picture's skeleton, so limbs are round and the result can be corrected limb by limb.
    let mut tr = if has_side {
        json!({"op": "trace", "image": image, "mode": "inflate", "height": height, "name": name, "replace": true, "color": "#b9b4ac"})
    } else {
        json!({"op": "skin", "image": image, "height": height, "name": name, "replace": true})
    };
    for k in if has_side { &["puff", "depth", "resolution", "side", "flatten"][..] } else { &["resolution"][..] } {
        if let Some(v) = a.get(k) {
            tr[*k] = v.clone();
        }
    }
    let built = step(s, tr)?;

    let mut sg = json!({"op": "segment", "image": image, "height": height, "path": format!("{name}_parts.png")});
    for k in ["colors", "min_area"] {
        if let Some(v) = a.get(k) {
            sg[k] = v.clone();
        }
    }
    let seg = step(s, sg)?;
    let info = s.exec(&json!({"op": "reference_info", "image": image, "bands": 8})).ok();
    let pic = s.exec(&json!({"op": "render", "objects": [name], "beside": image, "views": ["front", "right", {"azimuth": 35, "elevation": 15}, "back"], "size": 384, "path": format!("{name}_start.png")}))?;
    let mut v = json!({
        "op": "blockout", "guide": name, "result": built["result"],
        "picture": pic["path"], "parts_map": seg["path"], "parts": seg["regions"], "limbs": built["limbs"],
        "how_to_use": [
            format!("Open `picture` now. '{name}' is a plain grey base shape, {height} tall, standing on z = 0 and centred on x = 0, with its limbs at the positions and widths the picture shows. It is your template for proportions: no width or height in the model should be guessed from here on. It is a body, not the finished model: clothes, hair, face and gear are yours to add."),
            if has_side { "Its depth comes from the side picture, so the side outline is right too.".to_string() } else { format!("Its DEPTH IS A GUESS: one front picture says nothing about front-to-back. The guide was built from the picture's skeleton, listed in `limbs`: each limb is a path of [x, y, z] points with a radius at each point and a `depth` (thickness front to back as a share of the width). Everything lies flat at y = 0. LOOK AT THE RIGHT VIEW, then correct it the way the subject really is and rebuild: {{\"op\":\"skin\",\"image\":...,\"height\":{height},\"name\":\"{name}\",\"replace\":true,\"limbs\":[...edited...]}}. Typical corrections for a character: head depth 1 and its points 0.02 to 0.05 forward (negative y); chest depth 0.6 to 0.75; feet: add points that run forward to negative y; add limbs the front view hides (nose, hair mass at the back, a tail, a backpack). Or pass a side picture as \"side\" if one exists.") },
            "`parts` lists each coloured area of the picture with its colour and its extent in model units (x across, z up); `parts_map` shows the numbers. Read the position, size and colour of each part from there.",
            format!("Organic subject seen from the front (character, creature, tree, plant): keep building ON the guide. First correct its limbs as described above and rebuild it. Then add each visible part over it at the position, size and colour `parts` gives: clothing as shells slightly larger than the body under them (a `lathe` or `tube` with radii a little above the limb's, or {{\"op\":\"trace\",\"image\":...,\"mode\":\"inflate\",\"region\":[ids],\"height\":{height}}} for a part with a distinctive outline), then hair, face, hands and feet with real form (`skin` again for fingers and locks, `sculpt` for the face)."),
            format!("Hard subject or a three-quarter view (vehicle, building, prop): use the guide for proportions and colours only. Build the parts properly (prism outlines, lathe, boolean cuts, bevels), compare with {{\"op\":\"render\",\"beside\":...}}, then delete '{name}' before export."),
format!("Parts with a distinctive outline (hair above all, also a ragged hem, a cape, leaves): build them from the picture's own area instead of from tubes and balls: {{\"op\":\"trace\",\"image\":...,\"mode\":\"inflate\",\"region\":[id from parts],\"height\":{height},\"puff\":1.6,\"name\":\"hair\"}}, then `sculpt` the lock or fold lines into it."),
            "Then work down the detail ladder: {\"op\":\"guide\",\"topic\":\"detail\"}. A model made of untouched boxes, spheres and cylinders is a blockout, not a finished asset.",
        ],
    });
    const SUBJECTS: &[&str] = &["humanoid", "creature", "plant", "building", "nature", "vehicle", "environment", "prop"];
    match a.str("subject")? {
        Some(sub) if SUBJECTS.contains(&sub) => v["recipe"] = crate::guide::playbook(sub).map(|p| p["steps"].clone()).unwrap_or(Value::Null),
        Some(sub) => return Err(err("E_PARAM", format!("blockout: unknown subject '{sub}'")).hint(format!("use one of: {}", SUBJECTS.join(", ")))),
        None => v["recipe_next"] = json!("read the recipe for this kind of subject before building: {\"op\":\"guide\",\"topic\":\"humanoid\"} or creature, plant, building, nature, vehicle, environment, prop (or pass \"subject\" to blockout to get it here)"),
    }
    if let Some(i) = info {
        for k in ["aspect", "width_to_height", "bands", "symmetry"] {
            if let Some(x) = i.get(k) {
                v["measurements"][k] = x.clone();
            }
        }
    }
    Ok(v)
}

// ------------------------------------------------------------------ sculpt

fn seg_dist(p: glam::DVec3, a: glam::DVec3, b: glam::DVec3) -> f64 {
    let ab = b - a;
    let t = if ab.length_squared() < 1e-18 { 0.0 } else { ((p - a).dot(ab) / ab.length_squared()).clamp(0.0, 1.0) };
    (p - (a + ab * t)).length()
}

/// Soft brush: moves the vertices near a point or along a stroke, fading to nothing at the radius.
pub fn op_sculpt(s: &mut Session, a: &Args) -> R {
    use glam::DVec3;
    let name = a.str_req("object")?.to_string();
    let radius = a.pos("radius", 0.0)?;
    if radius <= 0.0 {
        return Err(err("E_MISSING_PARAM", "sculpt: 'radius' is required and must be above 0"));
    }
    let mode = a.str("mode")?.unwrap_or("inflate");
    if !["inflate", "push", "pinch", "smooth", "flatten"].contains(&mode) {
        return Err(err("E_PARAM", format!("sculpt: unknown mode '{mode}'. Use inflate, push, pinch, smooth or flatten")));
    }
    let pt = |v: &Value| -> Option<DVec3> { crate::session::parse_vec3(v) };
    let mut path: Vec<DVec3> = match (a.get("at"), a.get("path")) {
        (Some(p), None) => vec![pt(p).ok_or_else(|| err("E_PARAM", "sculpt: 'at' must be [x, y, z]"))?],
        (None, Some(Value::Array(l))) if !l.is_empty() => l.iter().map(|p| pt(p).ok_or_else(|| err("E_PARAM", "sculpt: 'path' must be a list of [x, y, z] points"))).collect::<Result<_, _>>()?,
        _ => return Err(err("E_MISSING_PARAM", "sculpt: give 'at' (one spot) or 'path' (a stroke through several points)")),
    };
    if path.len() == 1 {
        path.push(path[0]);
    }
    let strength = a.num_or("strength", if mode == "smooth" || mode == "flatten" { 0.7 } else { radius * 0.3 })?;
    let dir = a.vec3("direction")?.map(|d| d.normalize_or_zero());
    if mode == "push" && dir.map_or(true, |d| d == DVec3::ZERO) {
        return Err(err("E_MISSING_PARAM", "sculpt: mode \"push\" needs 'direction': [x, y, z]"));
    }
    let mirror = match a.str("mirror")? {
        None => None,
        Some("x") => Some(0),
        Some("y") => Some(1),
        Some("z") => Some(2),
        Some(o) => return Err(err("E_PARAM", format!("sculpt: mirror must be \"x\", \"y\" or \"z\", got \"{o}\""))),
    };
    let flip = |p: DVec3, ax: usize| -> DVec3 {
        let mut q = p;
        q[ax] = -q[ax];
        q
    };
    let mut strokes: Vec<(Vec<DVec3>, Option<DVec3>)> = vec![(path.clone(), dir)];
    if let Some(ax) = mirror {
        strokes.push((path.iter().map(|p| flip(*p, ax)).collect(), dir.map(|d| flip(d, ax))));
    }
    let mut m = s.mesh(&name)?.clone();
    // Stroke points only need to be near the surface: each is moved onto it.
    if a.bool_or("snap", true)? {
        let bvh = crate::bvh::Bvh::build(&m);
        for (stroke, _) in strokes.iter_mut() {
            for p in stroke.iter_mut() {
                if let Some(h) = bvh.closest(*p) {
                    if h.dist <= radius * 4.0 {
                        *p = h.point;
                    }
                }
            }
        }
    }
    let mut moved = 0usize;
    for (stroke, dir) in &strokes {
        let normals = m.vertex_normals();
        let weight = |p: DVec3| -> f64 {
            let d = stroke.windows(2).map(|w| seg_dist(p, w[0], w[1])).fold(f64::INFINITY, f64::min);
            if d >= radius { 0.0 } else { (1.0 - (d / radius).powi(2)).powi(2) }
        };
        let w: Vec<f64> = m.positions.iter().map(|p| weight(*p)).collect();
        let hit = w.iter().filter(|x| **x > 0.0).count();
        moved = moved.max(hit);
        if hit == 0 {
            continue;
        }
        match mode {
            "inflate" => {
                for i in 0..m.positions.len() {
                    m.positions[i] += normals[i] * (strength * w[i]);
                }
            }
            "push" => {
                let d = dir.unwrap();
                for i in 0..m.positions.len() {
                    m.positions[i] += d * (strength * w[i]);
                }
            }
            "pinch" => {
                // Pull toward the stroke line: sharpens a ridge or tightens a groove.
                for i in 0..m.positions.len() {
                    if w[i] > 0.0 {
                        let p = m.positions[i];
                        let near = stroke
                            .windows(2)
                            .map(|s2| {
                                let ab = s2[1] - s2[0];
                                let t = if ab.length_squared() < 1e-18 { 0.0 } else { ((p - s2[0]).dot(ab) / ab.length_squared()).clamp(0.0, 1.0) };
                                s2[0] + ab * t
                            })
                            .min_by(|x, y| (p - *x).length().partial_cmp(&(p - *y).length()).unwrap())
                            .unwrap();
                        m.positions[i] = p + (near - p) * (strength.clamp(-1.0, 1.0) * w[i] * 0.6);
                    }
                }
            }
            _ => {
                // smooth: toward the neighbours' average. flatten: onto the brush's average plane.
                let k = strength.clamp(0.0, 1.0);
                if mode == "smooth" {
                    let mut nb: Vec<Vec<u32>> = vec![Vec::new(); m.positions.len()];
                    for f in m.faces() {
                        for j in 0..f.len() {
                            let (x, y) = (f[j], f[(j + 1) % f.len()]);
                            nb[x as usize].push(y);
                            nb[y as usize].push(x);
                        }
                    }
                    for _ in 0..4 {
                        let old = m.positions.clone();
                        for i in 0..old.len() {
                            if w[i] > 0.0 && !nb[i].is_empty() {
                                let avg = nb[i].iter().map(|j| old[*j as usize]).sum::<DVec3>() / nb[i].len() as f64;
                                m.positions[i] = old[i] + (avg - old[i]) * (k * w[i]);
                            }
                        }
                    }
                } else {
                    let tot: f64 = w.iter().sum();
                    let c = m.positions.iter().zip(&w).map(|(p, x)| *p * *x).sum::<DVec3>() / tot;
                    let n = (normals.iter().zip(&w).map(|(n, x)| *n * *x).sum::<DVec3>()).normalize_or_zero();
                    for i in 0..m.positions.len() {
                        if w[i] > 0.0 {
                            let p = m.positions[i];
                            m.positions[i] = p - n * ((p - c).dot(n) * k * w[i]);
                        }
                    }
                }
            }
        }
    }
    if moved == 0 {
        let (lo, hi) = m.bbox().unwrap_or((DVec3::ZERO, DVec3::ZERO));
        return Err(err("E_NO_OP", format!("sculpt: no vertex of '{name}' is within {radius} of the stroke")).hint(format!("the object spans {:?} to {:?}; put the stroke on its surface or raise `radius`", lo.to_array().map(|x| (x * 1000.0).round() / 1000.0), hi.to_array().map(|x| (x * 1000.0).round() / 1000.0))));
    }
    *s.mesh_mut(&name)? = m;
    let mut extra = json!({"vertices_moved": moved, "mode": mode});
    if moved < 12 {
        extra["hint"] = json!("only a few vertices are inside the brush, so the shape will look faceted or barely change: `subdivide` the object (or build it with more segments) so the brush has something to move");
    }
    crate::handlers::done(s, a, &name, extra)
}

/// How much of the build so far is untouched basic shapes. Read from the operation log.
pub fn detail_note(s: &Session) -> Option<Value> {
    const PLAIN: &[&str] = &["box", "sphere", "icosphere", "cylinder", "cone", "capsule", "torus"];
    const SHAPING: &[&str] = &["prism", "lathe", "tube", "loft", "reshape", "tree", "roof", "facade", "strands", "voxels", "rock", "trace", "carve", "hull", "mesh", "extrude", "inset", "bevel", "subdivide", "smooth", "displace", "twist", "taper", "bend", "boolean", "trim", "sculpt", "fuse", "remesh", "solidify", "project_texture"];
    fn walk(v: &Value, plain: &mut usize, shaped: &mut usize, sculpt: &mut usize) {
        let Some(op) = v.get("op").and_then(|o| o.as_str()) else { return };
        if op == "reset" {
            (*plain, *shaped, *sculpt) = (0, 0, 0);
        } else if matches!(op, "facade" | "roof") {
            // A building: boxes are its finished form, so the note would only be noise.
            *shaped += 1000;
        } else if PLAIN.contains(&op) {
            *plain += 1;
            if op != "box" {
                *sculpt += 1000;
            }
        } else if SHAPING.contains(&op) {
            *shaped += 1;
            if matches!(op, "sculpt" | "displace" | "project_texture" | "bevel") {
                *sculpt += 1;
            }
        }
        if let Some(inner) = v.get("ops").and_then(|o| o.as_array()) {
            for i in inner {
                walk(i, plain, shaped, sculpt);
            }
        }
    }
    let (mut plain, mut shaped, mut fine) = (0, 0, 0);
    for e in &s.log {
        walk(e, &mut plain, &mut shaped, &mut fine);
    }
    let total = plain + shaped;
    // Round primitives are counted in `fine` by the thousand: all boxes and nothing round is a building, a crate
    // or furniture, where boxes are the finished form.
    let round = fine / 1000;
    if plain < 6 || plain * 10 < total * 6 || round * 10 < plain {
        return None;
    }
    Some(json!({
        "plain_primitives": plain, "shaping_operations": shaped,
        "message": format!("{plain} of the {total} building steps are plain boxes, spheres, cylinders, cones or capsules left as they came. For a subject that really is boxes and cylinders that is the finished form; for anything else it reads as a toy blockout."),
        "do_next": "pick the 3 to 5 parts the eye lands on first and give each real form: an outline (`prism`, `lathe`, `tube` with `radii`, or `trace` from the picture) instead of a box or ball; `bevel` hard edges; `taper`, `bend` or `twist` straight parts; `fuse` parts that are one thing in real life into a single skin; `subdivide` then `sculpt` for bulges, folds and grooves; `displace` for rough surfaces; `inset` and `extrude` for panels and trim. See {\"op\":\"guide\",\"topic\":\"detail\"}",
    }))
}

// ------------------------------------------------------------------ fuse

/// Melt several overlapping parts into one continuous skin, with rounded joints where they meet.
pub fn op_fuse(s: &mut Session, a: &Args) -> R {
    use crate::bvh::Bvh;
    use crate::remesh::{surface_nets_with, Grid};
    use glam::DVec3;
    let names = crate::handlers::group_names(s, a)?;
    let res = a.int_or("resolution", 96)?.clamp(16, 260) as usize;
    let keep_colors = a.bool_or("keep_colors", true)?;
    let keep_sources = a.bool_or("keep_sources", false)?;
    let smooth = a.int_or("smooth", 2)?.min(10);
    let (mut lo, mut hi) = (DVec3::splat(f64::MAX), DVec3::splat(f64::MIN));
    for n in &names {
        if let Some((l, h)) = s.mesh(n)?.bbox() {
            lo = lo.min(l);
            hi = hi.max(h);
        }
    }
    let ext = hi - lo;
    if !(ext.max_element() > 0.0) {
        return Err(err("E_GEOMETRY", "fuse: the objects have no size"));
    }
    let cell = ext.max_element() / res as f64;
    let blend = a.num_or("blend", cell * 3.0)?.max(0.0);
    // Parts thinner than two cells would vanish in the grid; they stay as they are.
    let (mut used, mut thin, mut open): (Vec<String>, Vec<String>, Vec<String>) = (vec![], vec![], vec![]);
    for n in &names {
        let m = s.mesh(n)?;
        let (l, h) = m.bbox().unwrap_or((DVec3::ZERO, DVec3::ZERO));
        if !s.report(n, false)?.watertight {
            open.push(n.clone());
        } else if (h - l).min_element() < cell * 2.0 {
            thin.push(n.clone());
        } else {
            used.push(n.clone());
        }
    }
    if used.is_empty() {
        return Err(err("E_GEOMETRY", "fuse: none of the objects can be fused").hint(format!("parts must be closed solids at least {:.4} thick at this resolution; raise `resolution` for thinner parts", cell * 2.0)));
    }
    let out_name = a.str("name")?.map(|n| n.to_string()).unwrap_or_else(|| used[0].clone());
    if !used.contains(&out_name) && s.scene.index(&out_name).is_some() {
        return Err(err("E_EXISTS", format!("fuse: an object named '{out_name}' already exists and is not one of the fused parts")));
    }
    let pad = (blend / cell).ceil() as usize + 3;
    let origin = lo - DVec3::splat(cell * pad as f64);
    let n = [(ext.x / cell).ceil() as usize + 2 * pad + 1, (ext.y / cell).ceil() as usize + 2 * pad + 1, (ext.z / cell).ceil() as usize + 2 * pad + 1];
    if n[0] * n[1] * n[2] > 40_000_000 {
        return Err(err("E_PARAM", "fuse: the grid would be too large").hint("lower `resolution` or `blend`"));
    }
    let mut g = Grid::new(n, origin, cell);
    let far = 1e9f32;
    let mut field = vec![far; n[0] * n[1] * n[2]];
    let k = blend as f32;
    let reach = blend + cell * 2.0;
    let mut bvhs: Vec<Bvh> = Vec::new();
    let mut looks: Vec<[f32; 3]> = Vec::new();
    for name in &used {
        let m = s.mesh(name)?;
        let bvh = Bvh::build(m);
        let (l, h) = m.bbox().unwrap();
        let node_lo = |v: f64, o: f64| (((v - reach - o) / cell).floor().max(0.0)) as usize;
        let node_hi = |v: f64, o: f64, cap: usize| ((((v + reach - o) / cell).ceil()) as usize).min(cap - 1);
        let (i0, j0, k0) = (node_lo(l.x, origin.x), node_lo(l.y, origin.y), node_lo(l.z, origin.z));
        let (i1, j1, k1) = (node_hi(h.x, origin.x, n[0]), node_hi(h.y, origin.y, n[1]), node_hi(h.z, origin.z, n[2]));
        let jit = DVec3::new(0.0, cell * 3.7e-5, cell * 6.1e-5);
        for kk in k0..=k1 {
            for j in j0..=j1 {
                // Inside test by winding along X, as in remesh.
                let o = g.node(0, j, kk) + jit - DVec3::X * cell;
                let hits = bvh.ray_all(o, DVec3::X);
                let (mut hix, mut wind) = (0usize, 0i32);
                for i in 0..=i1 {
                    let t = (i as f64 + 1.0) * cell;
                    while hix < hits.len() && hits[hix].0 < t {
                        wind += if hits[hix].1 { 1 } else { -1 };
                        hix += 1;
                    }
                    if i < i0 {
                        continue;
                    }
                    let p = g.node(i, j, kk);
                    let d = bvh.closest(p).map_or(far as f64, |h| h.dist);
                    let sd = if wind != 0 { -d } else { d } as f32;
                    let id = g.idx(i, j, kk);
                    let cur = field[id];
                    field[id] = if k > 0.0 && cur < far * 0.5 {
                        let hh = (k - (cur - sd).abs()).max(0.0) / k;
                        cur.min(sd) - hh * hh * k * 0.25
                    } else {
                        cur.min(sd)
                    };
                }
            }
        }
        bvhs.push(bvh);
        let ix = s.scene.index(name).unwrap();
        looks.push(s.scene.color_of(ix));
    }
    for (i, f) in field.iter().enumerate() {
        g.inside[i] = *f < 0.0;
    }
    let sample = |p: DVec3| -> bool {
        let q = (p - origin) / cell;
        let (i, j, kk) = ((q.x.floor().max(0.0) as usize).min(n[0] - 2), (q.y.floor().max(0.0) as usize).min(n[1] - 2), (q.z.floor().max(0.0) as usize).min(n[2] - 2));
        let (fx, fy, fz) = ((q.x - i as f64).clamp(0.0, 1.0) as f32, (q.y - j as f64).clamp(0.0, 1.0) as f32, (q.z - kk as f64).clamp(0.0, 1.0) as f32);
        let at = |a: usize, b: usize, c: usize| field[(c * n[1] + b) * n[0] + a].min(1e3);
        let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
        let x00 = lerp(at(i, j, kk), at(i + 1, j, kk), fx);
        let x10 = lerp(at(i, j + 1, kk), at(i + 1, j + 1, kk), fx);
        let x01 = lerp(at(i, j, kk + 1), at(i + 1, j, kk + 1), fx);
        let x11 = lerp(at(i, j + 1, kk + 1), at(i + 1, j + 1, kk + 1), fx);
        lerp(lerp(x00, x10, fy), lerp(x01, x11, fy), fz) < 0.0
    };
    let mut m = surface_nets_with(&g, Some(&sample));
    if m.num_faces() == 0 {
        return Err(err("E_GEOMETRY", "fuse: nothing came out; the objects enclose no volume"));
    }
    // Away from the joints the skin goes back onto the original surfaces, so detail survives.
    let snap = |m: &mut Mesh| {
        for p in &mut m.positions {
            let mut best: Option<crate::bvh::Hit> = None;
            let mut second = f64::INFINITY;
            for b in &bvhs {
                if let Some(h) = b.closest(*p) {
                    match &best {
                        Some(x) if x.dist <= h.dist => second = second.min(h.dist),
                        Some(x) => {
                            second = second.min(x.dist);
                            best = Some(h);
                        }
                        None => best = Some(h),
                    }
                }
            }
            if let Some(h) = best {
                if h.dist < cell * 1.8 && second > blend.max(cell * 1.5) {
                    *p = h.point;
                }
            }
        }
    };
    snap(&mut m);
    for _ in 0..smooth {
        crate::ops::smooth(&mut m, 1, 0.5, false);
        snap(&mut m);
    }
    // Keep the result near the size of what went in: a fused skin does not need voxel density.
    let source_tris: usize = used.iter().filter_map(|n| s.mesh(n).ok()).map(|m| m.num_triangles()).sum();
    let budget = match a.get("max_triangles") {
        Some(_) => a.int_or("max_triangles", 0)? as usize,
        None => (source_tris * 3 / 2).clamp(1200, 6000),
    };
    let dense = m.num_triangles();
    if budget >= 20 && dense > budget {
        m = crate::ops::decimate(&m, budget);
    }
    // Colours: each face takes the colour of the part it lies on, stored in a small palette texture.
    let mut palette: Vec<[f32; 3]> = Vec::new();
    for c in &looks {
        if !palette.iter().any(|p| p == c) {
            palette.push(*c);
        }
    }
    let colored = keep_colors && palette.len() > 1;
    let mut tex_path = None;
    if colored {
        let block = 8usize;
        let cols = palette.len();
        let mut img = crate::render::Image { width: (cols * block) as u32, height: block as u32, rgb: vec![0; cols * block * block * 3] };
        for y in 0..block {
            for (ci, c) in palette.iter().enumerate() {
                for x in 0..block {
                    let o = (y * cols * block + ci * block + x) * 3;
                    for ch in 0..3 {
                        img.rgb[o + ch] = (c[ch].clamp(0.0, 1.0) * 255.0).round() as u8;
                    }
                }
            }
        }
        let mut uvs = Vec::with_capacity(m.corners.len());
        for f in 0..m.num_faces() {
            let c = m.face_centroid(f);
            let mut best = (f64::INFINITY, 0usize);
            for (bi, b) in bvhs.iter().enumerate() {
                if let Some(h) = b.closest(c) {
                    if h.dist < best.0 {
                        best = (h.dist, bi);
                    }
                }
            }
            let ci = palette.iter().position(|p| *p == looks[best.1]).unwrap_or(0);
            let u = (ci as f32 + 0.5) / cols as f32;
            for _ in 0..m.face(f).len() {
                uvs.push([u, 0.5]);
            }
        }
        m.uvs = uvs;
        let dir = s.base_dir.join("kiln_textures");
        let file = dir.join(format!("{out_name}_colors.png"));
        let png = img.to_png().map_err(|e| err("E_IO", e))?;
        std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, &png)).map_err(|e| err("E_IO", format!("fuse: cannot write {}: {e}", file.display())))?;
        tex_path = Some(file);
    }
    let tris = m.num_triangles();
    let apply = a.bool_or("apply", false)?;
    let mark = s.mark();
    let tris_before: usize = names.iter().filter_map(|n| s.mesh(n).ok()).map(|m| m.num_triangles()).sum();
    let preview = match a.str("path")? {
        Some(p) => s.resolve(p),
        // Like `render`: without a path the picture goes beside the project file, not into the current folder.
        None => {
            let dir = s.render_dir.clone().unwrap_or_else(|| s.base_dir.clone());
            let _ = std::fs::create_dir_all(&dir);
            dir.join(format!("{out_name}_fuse_preview.png"))
        }
    };
    let tmp = preview.with_extension("before.png");
    let shot = |s: &mut Session, objects: &[String], path: &std::path::Path| -> R {
        s.exec(&json!({"op": "render", "objects": objects, "views": ["front", "iso"], "size": 380, "issues": false, "axes": false, "path": path.to_string_lossy()}))
    };
    shot(s, &names, &tmp)?;
    if !keep_sources {
        s.scene.objects.retain(|(n, _)| *n == out_name || !used.contains(n));
    }
    s.add(Some(&out_name), "fuse", m, Some(palette[0]), true)?;
    let ix = s.scene.index(&out_name).unwrap();
    s.scene.objects[ix].1.shade = Some(60.0);
    let mut mat = crate::material::Material::default();
    if let Some(p) = &tex_path {
        mat.texture = crate::material::Texture::load(p).ok().map(Arc::new);
    }
    s.scene.objects[ix].1.mat = mat;
    // Before on top, after below, in one picture.
    let mut after_set: Vec<String> = vec![out_name.clone()];
    after_set.extend(thin.iter().chain(open.iter()).filter(|n| **n != out_name).cloned());
    shot(s, &after_set, &preview)?;
    let load = |p: &std::path::Path| std::fs::read(p).map_err(|e| e.to_string()).and_then(|b| imgcmp::load(&b));
    if let (Ok(top), Ok(bot)) = (load(&tmp), load(&preview)) {
        let w = top.w.max(bot.w);
        let mut img = crate::render::Image { width: w as u32, height: (top.h + bot.h + 6) as u32, rgb: vec![255; w * (top.h + bot.h + 6) * 3] };
        for (pic, y0) in [(&top, 0usize), (&bot, top.h + 6)] {
            for y in 0..pic.h {
                for x in 0..pic.w {
                    let o = ((y0 + y) * w + x) * 3;
                    img.rgb[o..o + 3].copy_from_slice(&pic.px[y * pic.w + x][..3]);
                }
            }
        }
        if let Ok(png) = img.to_png() {
            let _ = std::fs::write(&preview, png);
        }
    }
    let _ = std::fs::remove_file(&tmp);
    let judge = json!({
        "picture": preview.to_string_lossy(),
        "how_to_read": "top row: the separate parts as they are now. Bottom row: the fused skin. Same views, same scale",
        "triangles_before": tris_before, "triangles_after": tris,
        "good_when": "the subject is one continuous thing in real life: a body with limbs, a creature, a tree trunk with branches and roots, a hand with fingers, clay-like or cast shapes, soft bodywork. Joints flow into each other and nothing pokes through",
        "bad_when": "the bottom row lost something the top row had: crisp edges or flat panels went soft (buildings, crates, machined parts), small or thin parts melted or vanished, or parts that are separate in real life got welded (a belt on a tunic is fine, a wheel to a car body is not). Then fuse fewer parts, lower `blend`, raise `resolution`, or leave them separate",
    });
    if !apply {
        s.rollback(mark);
        return Ok(json!({
            "op": "fuse", "applied": false, "would_fuse": used, "name": out_name, "voxel_size": r4(cell), "blend": r4(blend),
            "left_as_they_were_too_thin": thin, "left_as_they_were_not_closed": open,
            "preview": judge,
            "next": "nothing has changed yet. Open the picture and decide. To keep the fused result, run the same operation with \"apply\": true; to try other settings, change `blend`, `resolution` or the list of objects and preview again",
        }));
    }
    let mut extra = json!({
        "applied": true, "preview": judge,
        "fused": used, "triangles": tris, "triangles_before_reduction": dense, "voxel_size": r4(cell), "blend": r4(blend), "colors_kept": if colored { palette.len() } else { 1 },
        "note": "the parts are now one closed, smooth-shaded skin: joints are rounded over the blend distance and hidden interior faces are gone. Colours are stored per face in a small palette texture. Detail finer than the voxel size is softened: raise `resolution` to keep more, or `sculpt` it back in. the skin is reduced to `max_triangles` (default: three times the parts' own count, between 3000 and 20000)",
    });
    if !thin.is_empty() {
        extra["left_as_they_were_too_thin"] = json!(thin);
    }
    if !open.is_empty() {
        extra["left_as_they_were_not_closed"] = json!(open);
    }
    crate::handlers::done(s, a, &out_name, extra)
}
