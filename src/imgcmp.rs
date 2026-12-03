//! Reference images: read a picture, separate the subject from the background, measure
//! its proportions, trace its outline into geometry, and compare it with a render.

use crate::render::Image;
use serde_json::{json, Value};

pub struct Picture {
    pub w: usize,
    pub h: usize,
    pub px: Vec<[u8; 4]>,
}

pub fn load(data: &[u8]) -> Result<Picture, String> {
    if data.len() >= 8 && &data[..8] == b"\x89PNG\r\n\x1a\n" {
        let mut dec = png::Decoder::new(std::io::Cursor::new(data));
        dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = dec.read_info().map_err(|e| format!("cannot read the PNG: {e}"))?;
        let mut buf = vec![0u8; reader.output_buffer_size().ok_or("the PNG is too large")?];
        let info = reader.next_frame(&mut buf).map_err(|e| format!("cannot decode the PNG: {e}"))?;
        let (w, h) = (info.width as usize, info.height as usize);
        let ch = match info.color_type {
            png::ColorType::Grayscale => 1,
            png::ColorType::GrayscaleAlpha => 2,
            png::ColorType::Rgb => 3,
            png::ColorType::Rgba => 4,
            png::ColorType::Indexed => return Err("indexed PNG did not expand".into()),
        };
        let px = buf[..w * h * ch]
            .chunks_exact(ch)
            .map(|c| match ch {
                1 => [c[0], c[0], c[0], 255],
                2 => [c[0], c[0], c[0], c[1]],
                3 => [c[0], c[1], c[2], 255],
                _ => [c[0], c[1], c[2], c[3]],
            })
            .collect();
        return Ok(Picture { w, h, px });
    }
    if data.len() >= 3 && data[0] == 0xFF && data[1] == 0xD8 {
        let mut dec = jpeg_decoder::Decoder::new(std::io::Cursor::new(data));
        let buf = dec.decode().map_err(|e| format!("cannot decode the JPEG: {e}"))?;
        let info = dec.info().ok_or("the JPEG has no header")?;
        let (w, h) = (info.width as usize, info.height as usize);
        let px = match info.pixel_format {
            jpeg_decoder::PixelFormat::L8 => buf.iter().map(|g| [*g, *g, *g, 255]).collect(),
            jpeg_decoder::PixelFormat::RGB24 => buf.chunks_exact(3).map(|c| [c[0], c[1], c[2], 255]).collect(),
            _ => return Err("this JPEG colour format is not supported (use RGB or greyscale)".into()),
        };
        return Ok(Picture { w, h, px });
    }
    Err("the reference image must be a PNG or JPEG file".into())
}

pub struct Mask {
    pub w: usize,
    pub h: usize,
    pub on: Vec<bool>,
    /// How the subject was separated, for the report.
    pub method: &'static str,
}

impl Mask {
    /// Edges of the picture the subject runs into: it is probably cut off there.
    pub fn cut_edges(&self) -> Vec<&'static str> {
        let mut out = vec![];
        if self.w < 4 || self.h < 4 {
            return out;
        }
        let row = |y: usize| (0..self.w).filter(|x| self.on[y * self.w + x]).count();
        let col = |x: usize| (0..self.h).filter(|y| self.on[y * self.w + x]).count();
        for (name, n, len) in [("top", row(0), self.w), ("bottom", row(self.h - 1), self.w), ("left", col(0), self.h), ("right", col(self.w - 1), self.h)] {
            if n * 50 > len {
                out.push(name);
            }
        }
        out
    }
    /// Bounding box of the subject: (x0, y0, x1, y1), end exclusive.
    pub fn bbox(&self) -> Option<(usize, usize, usize, usize)> {
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
        for y in 0..self.h {
            for x in 0..self.w {
                if self.on[y * self.w + x] {
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x + 1);
                    y1 = y1.max(y + 1);
                }
            }
        }
        (x1 > x0).then_some((x0, y0, x1, y1))
    }
    pub fn crop(&self) -> Option<Mask> {
        let (x0, y0, x1, y1) = self.bbox()?;
        let (w, h) = (x1 - x0, y1 - y0);
        let mut on = Vec::with_capacity(w * h);
        for y in y0..y1 {
            on.extend_from_slice(&self.on[y * self.w + x0..y * self.w + x1]);
        }
        Some(Mask { w, h, on, method: self.method })
    }
    /// Sample with u to the right and v up, both 0..1 across the mask.
    pub fn at(&self, u: f64, v: f64) -> bool {
        if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
            return false;
        }
        let (x, y) = ((u * self.w as f64) as usize, ((1.0 - v) * self.h as f64) as usize);
        self.on[y.min(self.h - 1) * self.w + x.min(self.w - 1)]
    }
    /// Left and right edge of the subject (0..1 of the width) in the band of rows v0..v1 (0 is the bottom).
    pub fn span(&self, v0: f64, v1: f64) -> Option<(f64, f64)> {
        let (ya, yb) = (((1.0 - v1) * self.h as f64) as usize, (((1.0 - v0) * self.h as f64).ceil() as usize).min(self.h));
        let (mut l, mut r, mut n) = (0.0, 0.0, 0.0);
        for y in ya..yb.max(ya + 1).min(self.h) {
            let row = &self.on[y * self.w..(y + 1) * self.w];
            if let (Some(a), Some(b)) = (row.iter().position(|b| *b), row.iter().rposition(|b| *b)) {
                l += a as f64;
                r += (b + 1) as f64;
                n += 1.0;
            }
        }
        (n > 0.0).then(|| (l / n / self.w as f64, r / n / self.w as f64))
    }
}

/// Separate the subject from the background: by transparency when the image has it,
/// otherwise by colour distance from the border colour.
pub fn mask(p: &Picture, threshold: f64) -> Mask {
    let n = p.w * p.h;
    let transparent = p.px.iter().filter(|c| c[3] < 128).count();
    let mut on: Vec<bool>;
    let method;
    if transparent * 200 > n {
        on = p.px.iter().map(|c| c[3] >= 128).collect();
        method = "transparency";
    } else {
        // Background colour: median of the border pixels.
        let mut border: Vec<[u8; 4]> = Vec::new();
        for x in 0..p.w {
            border.push(p.px[x]);
            border.push(p.px[(p.h - 1) * p.w + x]);
        }
        for y in 0..p.h {
            border.push(p.px[y * p.w]);
            border.push(p.px[y * p.w + p.w - 1]);
        }
        let med = |k: usize| {
            let mut v: Vec<u8> = border.iter().map(|c| c[k]).collect();
            v.sort_unstable();
            v[v.len() / 2] as f64
        };
        let bg = [med(0), med(1), med(2)];
        let t2 = threshold * threshold;
        on = p.px.iter().map(|c| (0..3).map(|k| (c[k] as f64 - bg[k]).powi(2)).sum::<f64>() > t2).collect();
        method = "difference from the border colour";
        // A soft floor shadow is the background made a little darker, with no colour of its own, under the subject.
        let lb = (bg[0] + bg[1] + bg[2]) / 3.0;
        let rows: Vec<usize> = (0..p.h).filter(|y| (0..p.w).any(|x| on[y * p.w + x])).collect();
        if lb > 150.0 && rows.len() > 8 {
            let (y0, y1) = (rows[0], rows[rows.len() - 1]);
            let from = y0 + (y1 - y0) * 65 / 100;
            let mut dropped = vec![false; n];
            for y in from..=y1 {
                for x in 0..p.w {
                    let i = y * p.w + x;
                    if !on[i] {
                        continue;
                    }
                    let d: Vec<f64> = (0..3).map(|k| p.px[i][k] as f64 - bg[k]).collect();
                    let spread = d.iter().cloned().fold(f64::MIN, f64::max) - d.iter().cloned().fold(f64::MAX, f64::min);
                    let ratio = (p.px[i][0] as f64 + p.px[i][1] as f64 + p.px[i][2] as f64) / 3.0 / lb;
                    if spread < 16.0 && (0.7..0.98).contains(&ratio) {
                        on[i] = false;
                        dropped[i] = true;
                    }
                }
            }
            // Light grey parts inside the subject were not shadow: whatever the background cannot reach comes back.
            let mut reach = vec![false; n];
            let mut stack: Vec<usize> = Vec::new();
            for x in 0..p.w {
                stack.push(x);
                stack.push((p.h - 1) * p.w + x);
            }
            for y in 0..p.h {
                stack.push(y * p.w);
                stack.push(y * p.w + p.w - 1);
            }
            while let Some(i) = stack.pop() {
                if on[i] || reach[i] {
                    continue;
                }
                reach[i] = true;
                let (x, y) = (i % p.w, i / p.w);
                if x > 0 { stack.push(i - 1); }
                if x + 1 < p.w { stack.push(i + 1); }
                if y > 0 { stack.push(i - p.w); }
                if y + 1 < p.h { stack.push(i + p.w); }
            }
            for i in 0..n {
                if dropped[i] && !reach[i] {
                    on[i] = true;
                }
            }
        }
    }
    // Drop specks: keep connected pieces of at least 0.2% of the subject.
    let total = on.iter().filter(|b| **b).count();
    let mut label = vec![0u32; n];
    let mut next = 0u32;
    let mut stack = Vec::new();
    for start in 0..n {
        if !on[start] || label[start] != 0 {
            continue;
        }
        next += 1;
        let mut members = vec![start];
        label[start] = next;
        stack.push(start);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % p.w, i / p.w);
            let mut visit = |j: usize| {
                if on[j] && label[j] == 0 {
                    label[j] = next;
                    members.push(j);
                    stack.push(j);
                }
            };
            if x > 0 {
                visit(i - 1);
            }
            if x + 1 < p.w {
                visit(i + 1);
            }
            if y > 0 {
                visit(i - p.w);
            }
            if y + 1 < p.h {
                visit(i + p.w);
            }
        }
        // Small pieces at the picture's edge are bits of something else that the crop caught.
        let at_edge = members.iter().any(|&i| i % p.w == 0 || i % p.w == p.w - 1 || i / p.w == 0 || i / p.w == p.h - 1);
        if members.len() * 500 < total || (at_edge && members.len() * 25 < total) {
            for j in members {
                on[j] = false;
            }
        }
    }
    Mask { w: p.w, h: p.h, on, method }
}

fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Proportions of the subject, in numbers an agent can model from.
pub fn describe(p: &Picture, m: &Mask, bands: usize) -> Result<Value, String> {
    let (x0, y0, x1, y1) = m.bbox().ok_or("no subject found: the image looks empty or is all background. Use an image with a plain or transparent background, or adjust `threshold`")?;
    let c = m.crop().unwrap();
    let (w, h) = (c.w as f64, c.h as f64);
    let area = c.on.iter().filter(|b| **b).count() as f64;
    let mut rows = Vec::new();
    for b in (0..bands).rev() {
        let (v0, v1) = (b as f64 / bands as f64, (b + 1) as f64 / bands as f64);
        match c.span(v0, v1) {
            Some((l, r)) => rows.push(json!({
                "height_from": r3(v0), "height_to": r3(v1),
                "left": r3((l - 0.5) * w / h), "right": r3((r - 0.5) * w / h), "width": r3((r - l) * w / h),
            })),
            None => rows.push(json!({"height_from": r3(v0), "height_to": r3(v1), "width": 0})),
        }
    }
    // Left-right symmetry about the centre of the bounding box.
    let (mut both, mut either) = (0usize, 0usize);
    for y in 0..c.h {
        for x in 0..c.w {
            let (a, b) = (c.on[y * c.w + x], c.on[y * c.w + (c.w - 1 - x)]);
            both += (a && b) as usize;
            either += (a || b) as usize;
        }
    }
    let symmetry = both as f64 / either.max(1) as f64;
    // Enclosed holes: background regions that do not reach the edge of the crop.
    let mut seen = vec![false; c.w * c.h];
    let mut holes = 0;
    for start in 0..c.w * c.h {
        if c.on[start] || seen[start] {
            continue;
        }
        let (mut touches, mut size) = (false, 0usize);
        let mut stack = vec![start];
        seen[start] = true;
        while let Some(i) = stack.pop() {
            size += 1;
            let (x, y) = (i % c.w, i / c.w);
            touches |= x == 0 || y == 0 || x + 1 == c.w || y + 1 == c.h;
            for j in [(x > 0).then(|| i - 1), (x + 1 < c.w).then(|| i + 1), (y > 0).then(|| i - c.w), (y + 1 < c.h).then(|| i + c.w)].into_iter().flatten() {
                if !c.on[j] && !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            }
        }
        if !touches && size as f64 > area * 0.002 {
            holes += 1;
        }
    }
    // Main colours of the subject.
    let mut hist: std::collections::HashMap<[u8; 3], usize> = Default::default();
    for y in y0..y1 {
        for x in x0..x1 {
            if m.on[y * m.w + x] {
                let q = p.px[y * p.w + x];
                *hist.entry([q[0] >> 5, q[1] >> 5, q[2] >> 5]).or_default() += 1;
            }
        }
    }
    let mut cols: Vec<([u8; 3], usize)> = hist.into_iter().collect();
    cols.sort_by(|a, b| b.1.cmp(&a.1));
    let colors: Vec<Value> = cols
        .iter()
        .take(5)
        .map(|(k, n)| json!({"color": format!("#{:02x}{:02x}{:02x}", k[0] * 32 + 16, k[1] * 32 + 16, k[2] * 32 + 16), "share": r3(*n as f64 / area.max(1.0))}))
        .collect();
    let mut notes = Vec::new();
    if symmetry > 0.92 {
        notes.push("the outline is left-right symmetric: a `lathe` (if it is round) or modelling one half and `mirror` will fit");
    }
    if holes > 0 {
        notes.push("the outline has enclosed openings (handles, windows, gaps): `trace` keeps the outer outline only; cut the openings with boolean difference");
    }
    if x0 == 0 || y0 == 0 || x1 == m.w || y1 == m.h {
        notes.push("the subject touches the edge of the image, so it may be cropped or the background was not separated cleanly");
    }
    Ok(json!({
        "image_size": [p.w, p.h],
        "subject_found_by": m.method,
        "subject_box_pixels": {"x": x0, "y": y0, "width": x1 - x0, "height": y1 - y0},
        "width_to_height": r3(w / h),
        "fill_of_bounding_box": r3(area / (w * h)),
        "left_right_symmetry": r3(symmetry),
        "enclosed_openings": holes,
        "main_colors": colors,
        "profile": rows,
        "profile_units": "fractions of the subject's height, top band first; left and right are measured from the centre line",
        "notes": notes,
    }))
}

/// Outer outline of the largest piece of the subject, counter-clockwise, in pixels with y up.
pub fn contour(m: &Mask) -> Vec<(f64, f64)> {
    use std::collections::HashMap;
    let on = |x: i64, y: i64| x >= 0 && y >= 0 && (x as usize) < m.w && (y as usize) < m.h && m.on[y as usize * m.w + x as usize];
    // Directed boundary edges on the pixel corner lattice, subject on the left (y down).
    let mut next: HashMap<(i64, i64), Vec<(i64, i64)>> = HashMap::new();
    for y in 0..m.h as i64 {
        for x in 0..m.w as i64 {
            if !on(x, y) {
                continue;
            }
            if !on(x, y - 1) {
                next.entry((x + 1, y)).or_default().push((x, y));
            }
            if !on(x, y + 1) {
                next.entry((x, y + 1)).or_default().push((x + 1, y + 1));
            }
            if !on(x - 1, y) {
                next.entry((x, y)).or_default().push((x, y + 1));
            }
            if !on(x + 1, y) {
                next.entry((x + 1, y + 1)).or_default().push((x + 1, y));
            }
        }
    }
    let mut best: Vec<(f64, f64)> = Vec::new();
    let mut best_area = 0.0;
    let starts: Vec<(i64, i64)> = next.keys().copied().collect();
    for s in starts {
        let mut pts = Vec::new();
        let mut cur = s;
        loop {
            let Some(list) = next.get_mut(&cur) else { break };
            let Some(n) = list.pop() else { break };
            pts.push(cur);
            cur = n;
            if cur == s {
                break;
            }
        }
        if pts.len() < 4 {
            continue;
        }
        let area: f64 = (0..pts.len()).map(|i| {
            let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
            (a.0 * b.1 - b.0 * a.1) as f64
        }).sum::<f64>() * 0.5;
        if area.abs() > best_area {
            best_area = area.abs();
            // Flip y so the result is y-up; that also flips the winding.
            best = pts.iter().map(|p| (p.0 as f64, m.h as f64 - p.1 as f64)).collect();
            let a2: f64 = (0..best.len()).map(|i| best[i].0 * best[(i + 1) % best.len()].1 - best[(i + 1) % best.len()].0 * best[i].1).sum();
            if a2 < 0.0 {
                best.reverse();
            }
        }
    }
    best
}

/// Douglas-Peucker on an open polyline.
fn simplify_open(p: &[(f64, f64)], eps: f64, out: &mut Vec<(f64, f64)>) {
    if p.len() < 3 {
        out.extend_from_slice(&p[..p.len().saturating_sub(1)]);
        return;
    }
    let (a, b) = (p[0], p[p.len() - 1]);
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = (dx * dx + dy * dy).sqrt();
    let (mut worst, mut at) = (0.0, 0);
    for (i, q) in p.iter().enumerate().skip(1).take(p.len() - 2) {
        let d = if len < 1e-12 { ((q.0 - a.0).powi(2) + (q.1 - a.1).powi(2)).sqrt() } else { ((q.0 - a.0) * dy - (q.1 - a.1) * dx).abs() / len };
        if d > worst {
            worst = d;
            at = i;
        }
    }
    if worst > eps {
        simplify_open(&p[..=at], eps, out);
        simplify_open(&p[at..], eps, out);
    } else {
        out.push(a);
    }
}

/// Simplify a closed outline to within `eps`.
pub fn simplify_closed(p: &[(f64, f64)], eps: f64) -> Vec<(f64, f64)> {
    if p.len() < 8 {
        return p.to_vec();
    }
    // Split at the two points furthest apart along x so both halves are open polylines.
    let a = (0..p.len()).min_by(|i, j| p[*i].0.partial_cmp(&p[*j].0).unwrap()).unwrap();
    let mut q: Vec<(f64, f64)> = p[a..].to_vec();
    q.extend_from_slice(&p[..a]);
    let b = (0..q.len()).max_by(|i, j| q[*i].0.partial_cmp(&q[*j].0).unwrap()).unwrap();
    let mut out = Vec::new();
    simplify_open(&q[..=b], eps, &mut out);
    let mut second: Vec<(f64, f64)> = q[b..].to_vec();
    second.push(q[0]);
    simplify_open(&second, eps, &mut out);
    out
}

/// Simplified outline of the subject, scaled so its height is `height`, centred in x with the base at 0.
pub fn outline(m: &Mask, height: f64, detail: f64, max_points: usize) -> Result<Vec<(f64, f64)>, String> {
    let (x0, y0, x1, y1) = m.bbox().ok_or("no subject found in the image")?;
    let raw = contour(m);
    if raw.len() < 4 {
        return Err("could not trace an outline from the image".into());
    }
    let diag = (((x1 - x0) as f64).powi(2) + ((y1 - y0) as f64).powi(2)).sqrt();
    let mut eps = diag * detail.clamp(0.0005, 0.2);
    let mut pts = simplify_closed(&raw, eps);
    while pts.len() > max_points.max(8) {
        eps *= 1.4;
        pts = simplify_closed(&raw, eps);
    }
    // The two split points of the simplification can sit on a straight run: drop those.
    let mut i = 0;
    while pts.len() > 3 && i < pts.len() {
        let n = pts.len();
        let (a, b, c) = (pts[(i + n - 1) % n], pts[i], pts[(i + 1) % n]);
        let (dx, dy) = (c.0 - a.0, c.1 - a.1);
        let len = (dx * dx + dy * dy).sqrt();
        let off = if len > 0.0 { ((b.0 - a.0) * dy - (b.1 - a.1) * dx).abs() / len } else { 0.0 };
        let between = (b.0 - a.0) * dx + (b.1 - a.1) * dy >= 0.0 && (b.0 - c.0) * dx + (b.1 - c.1) * dy <= 0.0;
        if off <= eps && between {
            pts.remove(i);
        } else {
            i += 1;
        }
    }
    let s = height / (y1 - y0) as f64;
    let (cx, base) = ((x0 + x1) as f64 * 0.5, (m.h - y1) as f64);
    Ok(pts.iter().map(|p| (r3x((p.0 - cx) * s), r3x((p.1 - base) * s))).collect())
}

fn r3x(x: f64) -> f64 {
    (x * 1e5).round() / 1e5
}

/// Lathe profile [radius, z] from the subject's half-width at each height.
pub fn lathe_profile(m: &Mask, height: f64, detail: f64) -> Result<Vec<(f64, f64)>, String> {
    let c = m.crop().ok_or("no subject found in the image")?;
    let steps = c.h.min(400).max(2);
    let s = height / c.h as f64;
    let mut pts: Vec<(f64, f64)> = Vec::new();
    for i in 0..=steps {
        let v = i as f64 / steps as f64;
        let d = 0.5 / steps as f64;
        let Some((l, r)) = c.span((v - d).max(0.0), (v + d).min(1.0)) else { continue };
        pts.push(((r - l) * 0.5 * c.w as f64 * s, v * height));
    }
    if pts.len() < 2 {
        return Err("could not measure a profile from the image".into());
    }
    let mut out = Vec::new();
    simplify_open(&pts, height * detail.clamp(0.0005, 0.2), &mut out);
    out.push(pts[pts.len() - 1]);
    Ok(out.iter().map(|p| (r3x(p.0.max(0.0)), r3x(p.1))).collect())
}

/// Compare a model's silhouette with the reference's. Both are fitted to the same height,
/// centred and stood on the same base line. Returns the numbers and a two-panel picture.
pub fn compare(pic: &Picture, reference: &Mask, model: &Mask, bands: usize) -> Result<(Value, Image), String> {
    let rb = reference.bbox().ok_or("no subject found in the reference image")?;
    let r = reference.crop().unwrap();
    let m = model.crop().ok_or("the model is not visible in this view")?;
    let hpx = 320usize;
    let (ra, ma) = (r.w as f64 / r.h as f64, m.w as f64 / m.h as f64);
    let wpx = ((ra.max(ma) * hpx as f64).ceil() as usize).clamp(8, 1600);
    let sample = |k: &Mask, aspect: f64, x: usize, y: usize| -> bool {
        let v = 1.0 - (y as f64 + 0.5) / hpx as f64;
        let u = ((x as f64 + 0.5) - wpx as f64 * 0.5) / (aspect * hpx as f64) + 0.5;
        k.at(u, v)
    };
    let (mut both, mut only_ref, mut only_model) = (0usize, 0usize, 0usize);
    let pad = 10usize;
    let mut img = Image::new((wpx * 2 + pad * 3) as u32, (hpx + pad * 2 + 18) as u32, [34, 36, 44]);
    let (rx0, ry0, rx1, ry1) = rb;
    for y in 0..hpx {
        for x in 0..wpx {
            let (a, b) = (sample(&r, ra, x, y), sample(&m, ma, x, y));
            both += (a && b) as usize;
            only_ref += (a && !b) as usize;
            only_model += (!a && b) as usize;
            let col = match (a, b) {
                (true, true) => [96, 170, 110],
                (true, false) => [214, 72, 72],
                (false, true) => [72, 120, 220],
                _ => [245, 245, 247],
            };
            img.put((pad * 2 + wpx + x) as i32, (pad + y) as i32, col);
            // Left panel: the reference picture with the model's outline on top.
            let v = (y as f64 + 0.5) / hpx as f64;
            let u = ((x as f64 + 0.5) - wpx as f64 * 0.5) / (ra * hpx as f64) + 0.5;
            let mut c = [245u8, 245, 247];
            if (0.0..1.0).contains(&u) {
                let (sx, sy) = (rx0 + (u * (rx1 - rx0) as f64) as usize, ry0 + (v * (ry1 - ry0) as f64) as usize);
                let q = pic.px[sy.min(pic.h - 1) * pic.w + sx.min(pic.w - 1)];
                let al = q[3] as f32 / 255.0;
                c = [(q[0] as f32 * al + 245.0 * (1.0 - al)) as u8, (q[1] as f32 * al + 245.0 * (1.0 - al)) as u8, (q[2] as f32 * al + 247.0 * (1.0 - al)) as u8];
            }
            let edge = b != sample(&m, ma, x + 1, y) || b != sample(&m, ma, x, y + 1) || (x > 0 && b != sample(&m, ma, x - 1, y)) || (y > 0 && b != sample(&m, ma, x, y - 1));
            if edge {
                c = [235, 30, 160];
            }
            img.put((pad + x) as i32, (pad + y) as i32, c);
        }
    }
    img.text(pad as i32, (pad + hpx + 5) as i32, "REFERENCE + MODEL OUTLINE", 1, [225, 225, 232]);
    img.text((pad * 2 + wpx) as i32, (pad + hpx + 5) as i32, "GREEN MATCH  RED MISSING  BLUE EXTRA", 1, [225, 225, 232]);
    let union = (both + only_ref + only_model).max(1) as f64;
    let iou = both as f64 / union;
    let mut rows = Vec::new();
    let mut diffs: Vec<(f64, String)> = Vec::new();
    for b in (0..bands).rev() {
        let (v0, v1) = (b as f64 / bands as f64, (b + 1) as f64 / bands as f64);
        let (rs, ms) = (r.span(v0, v1), m.span(v0, v1));
        let width = |s: Option<(f64, f64)>, a: f64| s.map_or(0.0, |(l, r)| (r - l) * a);
        let center = |s: Option<(f64, f64)>, a: f64| s.map_or(0.0, |(l, r)| ((l + r) * 0.5 - 0.5) * a);
        let (rw, mw) = (width(rs, ra), width(ms, ma));
        let shift = center(ms, ma) - center(rs, ra);
        rows.push(json!({"height_from": r3(v0), "height_to": r3(v1), "reference_width": r3(rw), "model_width": r3(mw), "width_difference": r3(mw - rw), "sideways_offset": r3(shift)}));
        let at = format!("{:.0}%-{:.0}% of the height", v0 * 100.0, v1 * 100.0);
        if (mw - rw).abs() > 0.03 {
            let pct = if rw > 1e-9 { format!(" ({:+.0}%)", (mw / rw - 1.0) * 100.0) } else { String::new() };
            diffs.push(((mw - rw).abs(), format!("at {at} the model is {} than the reference by {:.2} of the height{pct}", if mw > rw { "wider" } else { "narrower" }, (mw - rw).abs())));
        }
        if shift.abs() > 0.04 {
            diffs.push((shift.abs(), format!("at {at} the model sits {:.2} of the height too far {}", shift.abs(), if shift > 0.0 { "right" } else { "left" })));
        }
    }
    diffs.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut fixes: Vec<String> = Vec::new();
    if (ma / ra - 1.0).abs() > 0.04 {
        fixes.push(format!("overall the model is {:.0}% too {} for its height (width to height: model {:.3}, reference {:.3})", (ma / ra - 1.0).abs() * 100.0, if ma > ra { "wide" } else { "narrow" }, ma, ra));
    }
    fixes.extend(diffs.into_iter().take(4).map(|d| d.1));
    let verdict = if iou > 0.93 { "close match" } else if iou > 0.8 { "roughly right; proportions need adjusting" } else if iou > 0.55 { "recognisably similar, large differences" } else { "poor match" };
    Ok((
        json!({
            "match": r3(iou),
            "match_meaning": "overlap of the two outlines after fitting both to the same height and base line: 1 is identical, above 0.93 is a close match",
            "verdict": verdict,
            "reference_width_to_height": r3(ra),
            "model_width_to_height": r3(ma),
            "missing_fraction": r3(only_ref as f64 / union),
            "extra_fraction": r3(only_model as f64 / union),
            "biggest_differences": fixes,
            "bands": rows,
        }),
        img,
    ))
}

// ---------------------------------------------------------------- colour regions

pub struct Region {
    pub id: u16,
    pub color: [u8; 3],
    pub area: usize,
    /// (x0, y0, x1, y1) in pixels, end exclusive.
    pub bbox: (usize, usize, usize, usize),
    pub centroid: (f64, f64),
}

pub struct Regions {
    pub w: usize,
    pub h: usize,
    /// 0 is background; otherwise a region id.
    pub label: Vec<u16>,
    pub list: Vec<Region>,
}

impl Regions {
    pub fn mask_of(&self, ids: &[u16]) -> Mask {
        Mask { w: self.w, h: self.h, on: self.label.iter().map(|l| *l != 0 && ids.contains(l)).collect(), method: "region" }
    }
}

/// Split the subject into areas of similar colour: blur, cluster the colours, take
/// connected areas, then fold areas too small to matter into their biggest neighbour.
/// Deterministic, so the same image and settings always give the same region ids.
pub fn segment(p: &Picture, m: &Mask, k: usize, min_frac: f64) -> Regions {
    let (w, h) = (p.w, p.h);
    let n = w * h;
    let fg: usize = m.on.iter().filter(|b| **b).count();
    if fg == 0 {
        return Regions { w, h, label: vec![0; n], list: vec![] };
    }
    // Masked box blur (two passes) so brush strokes and shading do not split regions.
    let r = (w.max(h) / 170).max(1) as isize;
    // Work in brightness + two colour axes, with brightness counted less, so that light
    // and shadow on one material stay together while different hues split apart.
    let mut col: Vec<[f32; 3]> = p
        .px
        .iter()
        .map(|c| {
            let (r, g, b) = (c[0] as f32, c[1] as f32, c[2] as f32);
            [(r + g + b) / 3.0 * 0.45, (r - g) * 1.6, ((r + g) * 0.5 - b) * 1.6]
        })
        .collect();
    for _ in 0..2 {
        for horizontal in [true, false] {
            let src = col.clone();
            let (outer, inner) = if horizontal { (h, w) } else { (w, h) };
            for o in 0..outer {
                let at = |i: usize| if horizontal { o * w + i } else { i * w + o };
                let (mut sum, mut cnt) = ([0f32; 3], 0f32);
                let add = |i: isize, sign: f32, sum: &mut [f32; 3], cnt: &mut f32| {
                    if i >= 0 && (i as usize) < inner && m.on[at(i as usize)] {
                        let c = src[at(i as usize)];
                        for q in 0..3 {
                            sum[q] += sign * c[q];
                        }
                        *cnt += sign;
                    }
                };
                for i in 0..=r.min(inner as isize - 1) {
                    add(i, 1.0, &mut sum, &mut cnt);
                }
                for i in 0..inner as isize {
                    let j = at(i as usize);
                    if m.on[j] && cnt > 0.0 {
                        col[j] = [sum[0] / cnt, sum[1] / cnt, sum[2] / cnt];
                    }
                    add(i + r + 1, 1.0, &mut sum, &mut cnt);
                    add(i - r, -1.0, &mut sum, &mut cnt);
                }
            }
        }
    }
    // k-means on a sample, seeded by farthest points.
    let k = k.clamp(2, 24);
    let stride = (fg / 30_000).max(1);
    let sample: Vec<[f32; 3]> = (0..n).filter(|i| m.on[*i]).step_by(stride).map(|i| col[i]).collect();
    let d2 = |a: [f32; 3], b: [f32; 3]| (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2);
    let mean = {
        let mut s = [0f32; 3];
        for c in &sample {
            for q in 0..3 {
                s[q] += c[q];
            }
        }
        [s[0] / sample.len() as f32, s[1] / sample.len() as f32, s[2] / sample.len() as f32]
    };
    let mut cents = vec![*sample.iter().max_by(|a, b| d2(**a, mean).total_cmp(&d2(**b, mean))).unwrap()];
    while cents.len() < k {
        let far = sample.iter().max_by(|a, b| {
            let da = cents.iter().map(|c| d2(**a, *c)).fold(f32::INFINITY, f32::min);
            let db = cents.iter().map(|c| d2(**b, *c)).fold(f32::INFINITY, f32::min);
            da.total_cmp(&db)
        });
        cents.push(*far.unwrap());
    }
    let nearest = |c: [f32; 3], cents: &[[f32; 3]]| (0..cents.len()).min_by(|a, b| d2(c, cents[*a]).total_cmp(&d2(c, cents[*b]))).unwrap();
    for _ in 0..14 {
        let mut sum = vec![[0f32; 3]; k];
        let mut cnt = vec![0f32; k];
        for c in &sample {
            let j = nearest(*c, &cents);
            for q in 0..3 {
                sum[j][q] += c[q];
            }
            cnt[j] += 1.0;
        }
        for j in 0..k {
            if cnt[j] > 0.0 {
                cents[j] = [sum[j][0] / cnt[j], sum[j][1] / cnt[j], sum[j][2] / cnt[j]];
            }
        }
    }
    let cluster: Vec<u8> = (0..n).map(|i| if m.on[i] { nearest(col[i], &cents) as u8 } else { 255 }).collect();
    // Connected areas of one cluster.
    let mut comp = vec![u32::MAX; n];
    let mut sizes: Vec<usize> = Vec::new();
    let mut stack = Vec::new();
    for start in 0..n {
        if !m.on[start] || comp[start] != u32::MAX {
            continue;
        }
        let id = sizes.len() as u32;
        let mut size = 0;
        comp[start] = id;
        stack.push(start);
        while let Some(i) = stack.pop() {
            size += 1;
            let (x, y) = (i % w, i / w);
            let mut go = |j: usize| {
                if m.on[j] && comp[j] == u32::MAX && cluster[j] == cluster[start] {
                    comp[j] = id;
                    stack.push(j);
                }
            };
            if x > 0 {
                go(i - 1);
            }
            if x + 1 < w {
                go(i + 1);
            }
            if y > 0 {
                go(i - w);
            }
            if y + 1 < h {
                go(i + w);
            }
        }
        sizes.push(size);
    }
    // Shared border lengths between areas.
    let mut border: std::collections::HashMap<(u32, u32), usize> = std::collections::HashMap::new();
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if comp[i] == u32::MAX {
                continue;
            }
            for j in [if x + 1 < w { Some(i + 1) } else { None }, if y + 1 < h { Some(i + w) } else { None }].into_iter().flatten() {
                if comp[j] != u32::MAX && comp[j] != comp[i] {
                    let key = (comp[i].min(comp[j]), comp[i].max(comp[j]));
                    *border.entry(key).or_insert(0) += 1;
                }
            }
        }
    }
    let mut adj: Vec<Vec<(u32, usize)>> = vec![Vec::new(); sizes.len()];
    for (&(a, b), &len) in &border {
        adj[a as usize].push((b, len));
        adj[b as usize].push((a, len));
    }
    let mut parent: Vec<u32> = (0..sizes.len() as u32).collect();
    fn find(p: &mut Vec<u32>, mut x: u32) -> u32 {
        while p[x as usize] != x {
            p[x as usize] = p[p[x as usize] as usize];
            x = p[x as usize];
        }
        x
    }
    let min_area = ((fg as f64 * min_frac) as usize).max(4);
    let mut total = sizes.clone();
    let mut order: Vec<u32> = (0..sizes.len() as u32).collect();
    order.sort_by_key(|c| (sizes[*c as usize], *c));
    for c in order {
        let rc = find(&mut parent, c);
        if total[rc as usize] >= min_area {
            continue;
        }
        // Fold into the neighbour it shares the longest border with.
        let mut best: std::collections::BTreeMap<u32, usize> = Default::default();
        for &(nb, len) in &adj[c as usize] {
            let rn = find(&mut parent, nb);
            if rn != rc {
                *best.entry(rn).or_insert(0) += len;
            }
        }
        if let Some((&to, _)) = best.iter().max_by_key(|(id, len)| (**len, std::cmp::Reverse(**id))) {
            parent[rc as usize] = to;
            total[to as usize] += total[rc as usize];
            let moved = std::mem::take(&mut adj[c as usize]);
            adj[to as usize].extend(moved);
        }
    }
    // Number the surviving areas by size, biggest first.
    let mut roots: Vec<u32> = (0..sizes.len() as u32).filter(|c| find(&mut parent, *c) == *c).collect();
    roots.sort_by_key(|c| (std::cmp::Reverse(total[*c as usize]), *c));
    roots.truncate(60);
    let mut id_of = vec![0u16; sizes.len()];
    for (i, r) in roots.iter().enumerate() {
        id_of[*r as usize] = i as u16 + 1;
    }
    let mut label = vec![0u16; n];
    let mut acc = vec![([0f64; 3], 0usize, (usize::MAX, usize::MAX, 0usize, 0usize), (0f64, 0f64)); roots.len() + 1];
    for i in 0..n {
        if comp[i] == u32::MAX {
            continue;
        }
        let id = id_of[find(&mut parent, comp[i]) as usize];
        label[i] = id;
        if id == 0 {
            continue;
        }
        let (x, y) = (i % w, i / w);
        let a = &mut acc[id as usize];
        for q in 0..3 {
            a.0[q] += p.px[i][q] as f64;
        }
        a.1 += 1;
        a.2 = (a.2.0.min(x), a.2.1.min(y), a.2.2.max(x + 1), a.2.3.max(y + 1));
        a.3 = (a.3.0 + x as f64, a.3.1 + y as f64);
    }
    let list = (1..acc.len())
        .filter(|i| acc[*i].1 > 0)
        .map(|i| {
            let a = &acc[i];
            let c = a.1 as f64;
            Region { id: i as u16, color: [(a.0[0] / c) as u8, (a.0[1] / c) as u8, (a.0[2] / c) as u8], area: a.1, bbox: a.2, centroid: (a.3.0 / c, a.3.1 / c) }
        })
        .collect();
    Regions { w, h, label, list }
}

/// Picture of the regions: each filled with its average colour, outlined, with its id.
pub fn region_map(rg: &Regions, max_side: usize) -> Image {
    let scale = (max_side as f64 / rg.w.max(rg.h) as f64).min(1.0);
    let (w, h) = (((rg.w as f64 * scale) as usize).max(1), ((rg.h as f64 * scale) as usize).max(1));
    let mut img = Image::new(w as u32, h as u32, [245, 245, 245]);
    let at = |x: usize, y: usize| rg.label[((y as f64 / scale) as usize).min(rg.h - 1) * rg.w + ((x as f64 / scale) as usize).min(rg.w - 1)];
    for y in 0..h {
        for x in 0..w {
            let l = at(x, y);
            if l == 0 {
                continue;
            }
            let edge = (x + 1 < w && at(x + 1, y) != l) || (y + 1 < h && at(x, y + 1) != l) || (x > 0 && at(x - 1, y) != l) || (y > 0 && at(x, y - 1) != l);
            let c = rg.list.iter().find(|r| r.id == l).map_or([128; 3], |r| r.color);
            img.put(x as i32, y as i32, if edge { [20, 20, 24] } else { c });
        }
    }
    for r in &rg.list {
        let (cx, cy) = ((r.centroid.0 * scale) as i32, (r.centroid.1 * scale) as i32);
        let text = r.id.to_string();
        let tw = text.len() as i32 * 12;
        for yy in cy - 9..cy + 9 {
            for xx in cx - tw / 2 - 3..cx + tw / 2 + 3 {
                img.put(xx, yy, [255, 255, 255]);
            }
        }
        img.text(cx - tw / 2, cy - 7, &text, 2, [0, 0, 0]);
    }
    img
}

/// Height field that puffs a flat shape up like a balloon. Solves ∇²u = -4 inside the
/// shape with u = 0 on its edge; sqrt(u) is then a half-circle across a round blob and a
/// rounded ridge along a limb. Returns half-thickness in cells for a w × h grid.
pub fn puff(inside: &[bool], w: usize, h: usize) -> Vec<f32> {
    let mut u = vec![0f32; w * h];
    let omega = 2.0 / (1.0 + (std::f32::consts::PI / w.max(h) as f32).sin());
    let sweeps = (w.max(h) * 3).clamp(60, 900);
    for _ in 0..sweeps {
        for y in 1..h.saturating_sub(1) {
            for x in 1..w - 1 {
                let i = y * w + x;
                if inside[i] {
                    let gs = (u[i - 1] + u[i + 1] + u[i - w] + u[i + w] + 4.0) * 0.25;
                    u[i] += omega * (gs - u[i]);
                }
            }
        }
    }
    u.iter().map(|v| v.max(0.0).sqrt()).collect()
}
