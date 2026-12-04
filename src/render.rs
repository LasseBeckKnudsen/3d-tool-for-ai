//! Deterministic software renderer for verification previews. No GPU, no windowing:
//! an orthographic z-buffer rasteriser with flat shading, crease and silhouette lines,
//! optional wireframe, and an issue overlay. Visible back faces are painted magenta so
//! flipped normals and holes are obvious at a glance.

use crate::analysis::EdgeFlag;
use crate::mesh::{Mesh, V3};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum View {
    Front,
    Back,
    Left,
    Right,
    Top,
    Bottom,
    Iso,
    Custom { azimuth: f64, elevation: f64 },
}

impl View {
    pub fn parse(s: &str) -> Option<View> {
        Some(match s {
            "front" => View::Front,
            "back" => View::Back,
            "left" => View::Left,
            "right" => View::Right,
            "top" => View::Top,
            "bottom" => View::Bottom,
            "iso" => View::Iso,
            _ => return None,
        })
    }
    pub fn label(&self) -> String {
        match self {
            View::Front => "FRONT (FROM -Y)".into(),
            View::Back => "BACK (FROM +Y)".into(),
            View::Left => "LEFT (FROM -X)".into(),
            View::Right => "RIGHT (FROM +X)".into(),
            View::Top => "TOP (FROM +Z)".into(),
            View::Bottom => "BOTTOM (FROM -Z)".into(),
            View::Iso => "ISO".into(),
            View::Custom { azimuth, elevation } => {
                // Say which sides the camera sees: the sign of the azimuth is the most common mix-up.
                let az = ((azimuth % 360.0) + 540.0) % 360.0 - 180.0;
                let fb = if az.abs() < 80.0 { "FRONT" } else if az.abs() > 100.0 { "BACK" } else { "" };
                let lr = if az > 10.0 && az < 170.0 { "+X SIDE" } else if az < -10.0 && az > -170.0 { "-X SIDE" } else { "" };
                let sees = [fb, lr].iter().filter(|t| !t.is_empty()).cloned().collect::<Vec<_>>().join(" AND ");
                format!("AZ {azimuth:.0} EL {elevation:.0}  SEES {sees}")
            }
        }
    }
    /// (azimuth, elevation) in degrees. Azimuth 0 looks from -Y, 90 from +X.
    fn angles(&self) -> (f64, f64) {
        match *self {
            View::Front => (0.0, 0.0),
            View::Right => (90.0, 0.0),
            View::Back => (180.0, 0.0),
            View::Left => (270.0, 0.0),
            View::Top => (0.0, 90.0),
            View::Bottom => (0.0, -90.0),
            View::Iso => (35.0, 28.0),
            View::Custom { azimuth, elevation } => (azimuth, elevation.clamp(-90.0, 90.0)),
        }
    }
    /// Camera basis: (right, up, to_camera).
    fn basis(&self) -> (V3, V3, V3) {
        let (az, el) = self.angles();
        let (az, el) = (az.to_radians(), el.to_radians());
        let d = V3::new(az.sin() * el.cos(), -az.cos() * el.cos(), el.sin());
        let fwd = -d;
        let right = if d.z.abs() > 0.9999 {
            V3::new(az.cos(), az.sin(), 0.0)
        } else {
            fwd.cross(V3::Z).normalize()
        };
        let up = right.cross(fwd).normalize();
        (right, up, d)
    }
}

pub struct RenderObject<'a> {
    pub mesh: &'a Mesh,
    pub color: [f32; 3],
    pub flagged_edges: &'a [(V3, V3, EdgeFlag)],
    pub flagged_faces: &'a [u32],
    /// Smooth shading angle in degrees; None renders flat facets.
    pub shade: Option<f64>,
    /// Per-face colour override (selection highlight, face names).
    pub face_colors: Option<Vec<[f32; 3]>>,
    pub mat: Option<&'a crate::material::Material>,
    /// True when the colour was set by hand, so it tints a texture.
    pub tint: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Shaded,
    /// World-space normals as colours: x red, y green, z blue.
    Normals,
    /// Distance from the camera: near is bright.
    Depth,
    /// Checkerboard through the UVs: stretched squares show stretched UVs.
    Uv,
    /// Black shape on white, for comparing outlines.
    Silhouette,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        Some(match s {
            "shaded" => Mode::Shaded,
            "normals" => Mode::Normals,
            "depth" => Mode::Depth,
            "uv" | "checker" => Mode::Uv,
            "silhouette" => Mode::Silhouette,
            _ => return None,
        })
    }
}

pub struct RenderOpts {
    pub views: Vec<View>,
    /// Size of one view in pixels.
    pub size: u32,
    pub wireframe: bool,
    pub issues: bool,
    pub axes: bool,
    pub labels: bool,
    /// Fit the camera to this box instead of the objects (lets separate renders share a framing).
    pub frame: Option<(V3, V3)>,
    pub caption: Option<String>,
    pub mode: Mode,
    /// Cut plane (point, normal): everything on the side the normal points to is removed,
    /// and the exposed inside is painted as a hatched cut.
    pub section: Option<(V3, V3)>,
    /// Draw overall width and height with their values on the axis-aligned views.
    pub dimensions: bool,
}

impl Default for RenderOpts {
    fn default() -> Self {
        RenderOpts {
            views: vec![View::Front, View::Right, View::Top, View::Iso],
            size: 300,
            wireframe: false,
            issues: true,
            axes: true,
            labels: true,
            frame: None,
            caption: None,
            mode: Mode::Shaded,
            section: None,
            dimensions: false,
        }
    }
}

pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

impl Image {
    pub fn to_png(&self) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, self.width, self.height);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().map_err(|e| e.to_string())?;
            w.write_image_data(&self.rgb).map_err(|e| e.to_string())?;
        }
        Ok(out)
    }
    pub fn new(width: u32, height: u32, c: [u8; 3]) -> Image {
        let mut rgb = Vec::with_capacity((width * height * 3) as usize);
        for _ in 0..width * height {
            rgb.extend_from_slice(&c);
        }
        Image { width, height, rgb }
    }
    pub fn get(&self, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * self.width + x) * 3) as usize;
        [self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]]
    }
    /// Copy another image in with its top-left corner at (x, y).
    pub fn blit(&mut self, src: &Image, x: u32, y: u32) {
        for sy in 0..src.height {
            for sx in 0..src.width {
                self.put((x + sx) as i32, (y + sy) as i32, src.get(sx, sy));
            }
        }
    }
    pub fn line2d(&mut self, a: (f32, f32), b: (f32, f32), c: [u8; 3]) {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let steps = dx.abs().max(dy.abs()).ceil().clamp(1.0, 20_000.0) as i32;
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            self.put((a.0 + dx * t) as i32, (a.1 + dy * t) as i32, c);
        }
    }
    pub fn fill_tri(&mut self, a: (f32, f32), b: (f32, f32), c: (f32, f32), col: [u8; 3]) {
        let area = (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
        if area.abs() < 1e-9 {
            return;
        }
        let (x0, x1) = (a.0.min(b.0).min(c.0).floor().max(0.0) as i32, a.0.max(b.0).max(c.0).ceil().min(self.width as f32 - 1.0) as i32);
        let (y0, y1) = (a.1.min(b.1).min(c.1).floor().max(0.0) as i32, a.1.max(b.1).max(c.1).ceil().min(self.height as f32 - 1.0) as i32);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let w0 = ((b.0 - px) * (c.1 - py) - (b.1 - py) * (c.0 - px)) / area;
                let w1 = ((c.0 - px) * (a.1 - py) - (c.1 - py) * (a.0 - px)) / area;
                if w0 >= 0.0 && w1 >= 0.0 && w0 + w1 <= 1.0 {
                    self.put(x, y, col);
                }
            }
        }
    }
    pub fn put(&mut self, x: i32, y: i32, c: [u8; 3]) {
        if x >= 0 && y >= 0 && (x as u32) < self.width && (y as u32) < self.height {
            let i = ((y as u32 * self.width + x as u32) * 3) as usize;
            self.rgb[i..i + 3].copy_from_slice(&c);
        }
    }
    pub fn text(&mut self, x: i32, y: i32, s: &str, scale: i32, c: [u8; 3]) {
        let mut cx = x;
        for ch in s.chars() {
            let g = glyph(ch.to_ascii_uppercase());
            for (row, bits) in g.iter().enumerate() {
                for col in 0..5 {
                    if bits & (0b10000 >> col) != 0 {
                        for dy in 0..scale {
                            for dx in 0..scale {
                                self.put(cx + col * scale + dx, y + row as i32 * scale + dy, c);
                            }
                        }
                    }
                }
            }
            cx += 6 * scale;
        }
    }
}

fn glyph(c: char) -> [u8; 7] {
    match c {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '.' => [0, 0, 0, 0, 0, 0x0C, 0x0C],
        '-' => [0, 0, 0, 0x1F, 0, 0, 0],
        '+' => [0, 0x04, 0x04, 0x1F, 0x04, 0x04, 0],
        ':' => [0, 0x0C, 0x0C, 0, 0x0C, 0x0C, 0],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '=' => [0, 0, 0x1F, 0, 0x1F, 0, 0],
        ',' => [0, 0, 0, 0, 0x0C, 0x04, 0x08],
        '%' => [0x19, 0x1A, 0x02, 0x04, 0x08, 0x0B, 0x13],
        '_' => [0, 0, 0, 0, 0, 0, 0x1F],
        '*' => [0, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0],
        _ => [0; 7],
    }
}

/// Per-triangle shading inputs.
struct Frag<'a> {
    /// False when an overlay colour (issue, highlight, back face) replaces the texture.
    textured: bool,
    base: [f32; 3],
    id: u32,
    back: bool,
    mode: Mode,
    cut: bool,
    key: [f32; 3],
    fill: [f32; 3],
    eye: [f32; 3],
    has_uv: bool,
    tex: Option<&'a crate::material::Texture>,
    tint: bool,
    cutout: f32,
    opacity: f32,
    glow: [f32; 3],
}

struct Target {
    w: usize,
    h: usize,
    color: Vec<[f32; 3]>,
    depth: Vec<f32>,
    normal: Vec<[f32; 3]>,
    id: Vec<u32>,
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

impl Target {
    fn new(w: usize, h: usize, mode: Mode) -> Self {
        let mut color = Vec::with_capacity(w * h);
        for y in 0..h {
            let t = y as f32 / h as f32;
            let c = 0.93 - 0.10 * t;
            let px = match mode {
                Mode::Silhouette => [1.0, 1.0, 1.0],
                Mode::Depth => [0.08, 0.09, 0.13],
                _ => [c, c, c + 0.015],
            };
            for _ in 0..w {
                color.push(px);
            }
        }
        Target { w, h, color, depth: vec![f32::NEG_INFINITY; w * h], normal: vec![[0.0; 3]; w * h], id: vec![0; w * h] }
    }

    /// `p` is screen x, y and depth; `n` world shading normals; `uv` texture coordinates;
    /// `clip` the signed distance to the cut plane (positive is removed).
    fn tri(&mut self, p: [[f32; 3]; 3], n: [[f32; 3]; 3], uv: [[f32; 2]; 3], clip: [f32; 3], fr: &Frag<'_>) {
        if clip[0] > 0.0 && clip[1] > 0.0 && clip[2] > 0.0 {
            return;
        }
        let clipped = clip[0] > 0.0 || clip[1] > 0.0 || clip[2] > 0.0;
        let minx = p[0][0].min(p[1][0]).min(p[2][0]).floor().max(0.0) as i32;
        let maxx = p[0][0].max(p[1][0]).max(p[2][0]).ceil().min(self.w as f32 - 1.0) as i32;
        let miny = p[0][1].min(p[1][1]).min(p[2][1]).floor().max(0.0) as i32;
        let maxy = p[0][1].max(p[1][1]).max(p[2][1]).ceil().min(self.h as f32 - 1.0) as i32;
        let area = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[1][1] - p[0][1]) * (p[2][0] - p[0][0]);
        if area.abs() < 1e-9 {
            return;
        }
        let inv = 1.0 / area;
        let flat = n[0] == n[1] && n[1] == n[2];
        for y in miny..=maxy {
            for x in minx..=maxx {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let w0 = ((p[1][0] - px) * (p[2][1] - py) - (p[1][1] - py) * (p[2][0] - px)) * inv;
                let w1 = ((p[2][0] - px) * (p[0][1] - py) - (p[2][1] - py) * (p[0][0] - px)) * inv;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                if clipped && w0 * clip[0] + w1 * clip[1] + w2 * clip[2] > 0.0 {
                    continue;
                }
                let z = w0 * p[0][2] + w1 * p[1][2] + w2 * p[2][2];
                let i = y as usize * self.w + x as usize;
                if z <= self.depth[i] {
                    continue;
                }
                // Texture colour, with transparent texels cut away before anything is written.
                let mut base = fr.base;
                if let (Some(tx), true) = (fr.tex, fr.has_uv && !fr.cut) {
                    let (u, v) = (w0 * uv[0][0] + w1 * uv[1][0] + w2 * uv[2][0], w0 * uv[0][1] + w1 * uv[1][1] + w2 * uv[2][1]);
                    let c = tx.sample(u, v);
                    if c[3] < fr.cutout {
                        continue;
                    }
                    if fr.textured {
                        base = if fr.tint { [c[0] * base[0], c[1] * base[1], c[2] * base[2]] } else { [c[0], c[1], c[2]] };
                    }
                }
                if fr.opacity < 1.0 && !fr.cut && fr.mode == Mode::Shaded {
                    // See-through surfaces tint what is behind them and leave depth alone.
                    let nn = if fr.back { [-n[0][0], -n[0][1], -n[0][2]] } else { n[0] };
                    let light = (0.44 + 0.54 * dot3(nn, fr.key).max(0.0) + 0.16 * dot3(nn, fr.fill).max(0.0)).min(1.25);
                    let (a, c) = (fr.opacity, &mut self.color[i]);
                    for k in 0..3 {
                        c[k] = c[k] * (1.0 - a) + (base[k] * light + fr.glow[k]).min(1.0) * a;
                    }
                    continue;
                }
                self.depth[i] = z;
                self.id[i] = fr.id;
                let mut nn = if flat {
                    n[0]
                } else {
                    let v = [w0 * n[0][0] + w1 * n[1][0] + w2 * n[2][0], w0 * n[0][1] + w1 * n[1][1] + w2 * n[2][1], w0 * n[0][2] + w1 * n[1][2] + w2 * n[2][2]];
                    let l = dot3(v, v).sqrt().max(1e-12);
                    [v[0] / l, v[1] / l, v[2] / l]
                };
                if fr.back {
                    nn = [-nn[0], -nn[1], -nn[2]];
                }
                self.normal[i] = nn;
                if fr.cut {
                    // The inside of a solid seen through the cut plane.
                    let stripe = ((x + y) / 7) % 2 == 0;
                    self.color[i] = if stripe { [0.93, 0.56, 0.22] } else { [0.80, 0.42, 0.14] };
                    self.normal[i] = [9.0, 9.0, 9.0];
                    continue;
                }
                let light = (0.44 + 0.54 * dot3(nn, fr.key).max(0.0) + 0.16 * dot3(nn, fr.fill).max(0.0) + 0.06 * dot3(nn, fr.eye).max(0.0)).min(1.25);
                self.color[i] = match fr.mode {
                    Mode::Silhouette => [0.0, 0.0, 0.0],
                    Mode::Normals => [nn[0] * 0.5 + 0.5, nn[1] * 0.5 + 0.5, nn[2] * 0.5 + 0.5],
                    Mode::Uv if fr.has_uv && !fr.back => {
                        let (u, v) = (w0 * uv[0][0] + w1 * uv[1][0] + w2 * uv[2][0], w0 * uv[0][1] + w1 * uv[1][1] + w2 * uv[2][1]);
                        let check = ((u * 16.0).floor() as i64 + (v * 16.0).floor() as i64).rem_euclid(2) == 0;
                        // Hue drifts across the texture so islands and orientation can be told apart.
                        let (fu, fv) = (u.rem_euclid(1.0), v.rem_euclid(1.0));
                        let c = if check { [0.92, 0.92, 0.92] } else { [0.25 + 0.5 * fu, 0.30, 0.25 + 0.5 * fv] };
                        [(c[0] * light).min(1.0), (c[1] * light).min(1.0), (c[2] * light).min(1.0)]
                    }
                    _ => [(base[0] * light + fr.glow[0]).min(1.0), (base[1] * light + fr.glow[1]).min(1.0), (base[2] * light + fr.glow[2]).min(1.0)],
                };
            }
        }
    }

    /// Depth-tested line. Hidden parts are drawn faintly when `xray` > 0.
    fn line(&mut self, a: [f32; 3], b: [f32; 3], col: [f32; 3], thick: i32, bias: f32, xray: f32) {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as i32;
        if steps > 100_000 {
            return;
        }
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            let (x, y, z) = (a[0] + dx * t, a[1] + dy * t, a[2] + (b[2] - a[2]) * t + bias);
            for oy in -(thick / 2)..=(thick - 1) / 2 {
                for ox in -(thick / 2)..=(thick - 1) / 2 {
                    let (xi, yi) = (x as i32 + ox, y as i32 + oy);
                    if xi < 0 || yi < 0 || xi >= self.w as i32 || yi >= self.h as i32 {
                        continue;
                    }
                    let i = yi as usize * self.w + xi as usize;
                    if z >= self.depth[i] {
                        self.color[i] = col;
                    } else if xray > 0.0 {
                        let c = &mut self.color[i];
                        for k in 0..3 {
                            c[k] = c[k] * (1.0 - xray) + col[k] * xray;
                        }
                    }
                }
            }
        }
    }
}

/// Default object colours, cycled by object index.
pub const PALETTE: [[f32; 3]; 8] = [
    [0.62, 0.68, 0.76], [0.85, 0.62, 0.40], [0.52, 0.74, 0.56], [0.80, 0.52, 0.56],
    [0.60, 0.56, 0.80], [0.82, 0.76, 0.46], [0.46, 0.72, 0.76], [0.72, 0.62, 0.54],
];

fn f3(v: V3) -> [f32; 3] {
    [v.x as f32, v.y as f32, v.z as f32]
}

pub fn render(objects: &[RenderObject], opt: &RenderOpts) -> Image {
    let ss = 2usize;
    let cell = opt.size.clamp(64, 2048) as usize;
    let n = opt.views.len().max(1);
    let cols = (n as f64).sqrt().ceil() as usize;
    let rows = n.div_ceil(cols);
    let gap = 2usize;
    let caption_h = if opt.caption.is_some() { 22 } else { 0 };
    let (iw, ih) = (cols * cell + (cols - 1) * gap, rows * cell + (rows - 1) * gap + caption_h);
    let mut img = Image { width: iw as u32, height: ih as u32, rgb: vec![40; iw * ih * 3] };
    let plain = matches!(opt.mode, Mode::Silhouette | Mode::Depth);

    // Scene bounds.
    let mut bounds: Option<(V3, V3)> = opt.frame;
    if bounds.is_none() {
        for o in objects {
            if let Some((lo, hi)) = o.mesh.bbox() {
                bounds = Some(match bounds {
                    Some((a, b)) => (a.min(lo), b.max(hi)),
                    None => (lo, hi),
                });
            }
        }
    }
    let (lo, hi) = bounds.unwrap_or((V3::splat(-1.0), V3::splat(1.0)));
    let center = (lo + hi) * 0.5;
    let half = ((hi - lo) * 0.5).max(V3::splat(1e-9));
    let corners: Vec<V3> = (0..8)
        .map(|i| V3::new(if i & 1 == 0 { -half.x } else { half.x }, if i & 2 == 0 { -half.y } else { half.y }, if i & 4 == 0 { -half.z } else { half.z }))
        .collect();
    // One scale for every view so sizes compare across the sheet.
    let mut extent = 1e-9f64;
    for v in &opt.views {
        let (r, u, _) = v.basis();
        for c in &corners {
            extent = extent.max(c.dot(r).abs()).max(c.dot(u).abs());
        }
    }
    let sw = cell * ss;
    let scale = (sw as f64 * 0.5 * if opt.dimensions { 0.74 } else { 0.86 }) / extent;
    let depth_range = (half.length() * 2.0).max(1e-9);

    // Per-object shading data, shared by every view.
    struct Prep {
        tris: Vec<[u32; 3]>,
        cor: Vec<[u32; 3]>,
        src: Vec<u32>,
        cn: Option<Vec<V3>>,
        fnorm: Vec<V3>,
    }
    let preps: Vec<Prep> = objects
        .iter()
        .map(|o| {
            let (tris, cor, src) = o.mesh.triangulate_corners();
            Prep { tris, cor, src, cn: crate::material::shading_normals(o.mesh, o.shade, o.mat), fnorm: (0..o.mesh.num_faces()).map(|f| o.mesh.face_normal(f)).collect() }
        })
        .collect();

    for (vi, view) in opt.views.iter().enumerate() {
        let (right, up, d) = view.basis();
        let mut t = Target::new(sw, sw, opt.mode);
        let proj = |p: V3| -> [f32; 3] {
            let q = p - center;
            [
                (sw as f64 * 0.5 + q.dot(right) * scale) as f32,
                (sw as f64 * 0.5 - q.dot(up) * scale) as f32,
                (q.dot(d) / depth_range) as f32,
            ]
        };
        let key = f3((right * -0.45 + up * 0.75 + d * 0.55).normalize());
        let fill = f3((right * 0.7 + up * 0.1 + d * 0.5).normalize());

        // Solid objects first, then see-through ones over them.
        let mut order: Vec<usize> = (0..objects.len()).collect();
        order.sort_by_key(|&i| objects[i].mat.map_or(false, |m| m.translucent()));
        for oi in order {
            let o = &objects[oi];
            let (m, pr) = (o.mesh, &preps[oi]);
            let two_sided = o.mat.map_or(false, |m| m.double_sided);
            let flagged: std::collections::HashSet<u32> = if opt.issues { o.flagged_faces.iter().copied().collect() } else { Default::default() };
            let has_uv = m.has_uvs();
            for ((tr, co), &f) in pr.tris.iter().zip(&pr.cor).zip(&pr.src) {
                let ps = [m.positions[tr[0] as usize], m.positions[tr[1] as usize], m.positions[tr[2] as usize]];
                if ps.iter().any(|p| !p.is_finite()) {
                    continue;
                }
                let nrm = pr.fnorm[f as usize];
                let back = nrm.dot(d) < -1e-9;
                if back && !two_sided && o.mat.map_or(false, |m| m.translucent()) {
                    continue;
                }
                let mut textured = false;
                let base = if back && !two_sided {
                    [0.95, 0.25, 0.75]
                } else if flagged.contains(&f) {
                    [0.95, 0.35, 0.30]
                } else if let Some(fc) = &o.face_colors {
                    fc[f as usize]
                } else {
                    textured = true;
                    o.color
                };
                let mt = o.mat;
                let tex = mt.and_then(|m| m.texture.as_deref());
                let glow = match mt {
                    Some(m) if m.glows() && textured && opt.mode == Mode::Shaded => {
                        let k = m.emission_strength.min(1.0);
                        [m.emission[0] * k, m.emission[1] * k, m.emission[2] * k]
                    }
                    _ => [0.0; 3],
                };
                let ns = match &pr.cn {
                    Some(cn) => [f3(cn[co[0] as usize]), f3(cn[co[1] as usize]), f3(cn[co[2] as usize])],
                    None => [f3(nrm); 3],
                };
                let uv = if has_uv { [m.uvs[co[0] as usize], m.uvs[co[1] as usize], m.uvs[co[2] as usize]] } else { [[0.0; 2]; 3] };
                let clip = match opt.section {
                    Some((pt, nn)) => [(ps[0] - pt).dot(nn) as f32, (ps[1] - pt).dot(nn) as f32, (ps[2] - pt).dot(nn) as f32],
                    None => [-1.0; 3],
                };
                let fr = Frag {
                    textured: textured && opt.mode == Mode::Shaded, base, id: oi as u32 + 1, back: back && !o.mat.map_or(false, |m| !m.normal_shell.is_empty()), mode: opt.mode, cut: back && opt.section.is_some(), key, fill, eye: f3(d), has_uv,
                    tex, tint: o.tint, cutout: mt.and_then(|m| m.cutout).filter(|_| tex.is_some()).unwrap_or(-1.0), opacity: mt.map_or(1.0, |m| m.opacity), glow,
                };
                t.tri([proj(ps[0]), proj(ps[1]), proj(ps[2])], ns, uv, clip, &fr);
            }
        }

        if opt.mode == Mode::Depth {
            let (mut zmin, mut zmax) = (f32::INFINITY, f32::NEG_INFINITY);
            for i in 0..sw * sw {
                if t.id[i] != 0 {
                    zmin = zmin.min(t.depth[i]);
                    zmax = zmax.max(t.depth[i]);
                }
            }
            let span = (zmax - zmin).max(1e-9);
            for i in 0..sw * sw {
                if t.id[i] != 0 {
                    let g = 0.22 + 0.78 * (t.depth[i] - zmin) / span;
                    t.color[i] = [g, g, g];
                }
            }
        }

        // Crease and silhouette lines from the normal, depth and object buffers.
        if !plain {
            let mut lines = vec![0f32; sw * sw];
            let depth_step = 0.012f32;
            for y in 1..sw - 1 {
                for x in 1..sw - 1 {
                    let i = y * sw + x;
                    let mut e = 0f32;
                    for j in [i + 1, i + sw] {
                        if t.id[i] != t.id[j] {
                            e = 1.0;
                        } else if t.id[i] != 0 {
                            let (a, b) = (t.normal[i], t.normal[j]);
                            let cut = (a[0] > 8.0) != (b[0] > 8.0);
                            if cut {
                                e = 1.0;
                            } else if a[0] > 8.0 {
                                continue;
                            } else if dot3(a, b) < 0.80 {
                                e = e.max(0.75);
                            } else if (t.depth[i] - t.depth[j]).abs() > depth_step {
                                e = e.max(0.9);
                            }
                        }
                    }
                    lines[i] = e;
                }
            }
            for i in 0..sw * sw {
                if lines[i] > 0.0 {
                    let k = 1.0 - 0.72 * lines[i];
                    let c = &mut t.color[i];
                    *c = [c[0] * k, c[1] * k, c[2] * k];
                }
            }
        }

        if opt.wireframe && !plain {
            for o in objects {
                let m = o.mesh;
                for e in m.edges().iter() {
                    let (a, b) = (m.positions[e[0].a as usize], m.positions[e[0].b as usize]);
                    let cut = opt.section.map_or(false, |(pt, nn)| (a - pt).dot(nn) > 0.0 || (b - pt).dot(nn) > 0.0);
                    if a.is_finite() && b.is_finite() && !cut {
                        t.line(proj(a), proj(b), [0.10, 0.12, 0.16], 2, 0.002, 0.0);
                    }
                }
            }
        }
        if opt.axes && !plain {
            let len = extent * 0.25;
            for (axis, col) in [(V3::X, [0.85, 0.2, 0.2]), (V3::Y, [0.2, 0.65, 0.2]), (V3::Z, [0.2, 0.35, 0.9])] {
                t.line(proj(V3::ZERO), proj(axis * len), col, 3, 0.002, 0.35);
            }
        }
        if opt.issues && !plain && opt.section.is_none() {
            for o in objects {
                for (a, b, flag) in o.flagged_edges {
                    let col = match flag {
                        EdgeFlag::Boundary => [1.0, 0.1, 0.1],
                        EdgeFlag::NonManifold => [1.0, 0.55, 0.0],
                        EdgeFlag::Inconsistent => [1.0, 0.9, 0.0],
                    };
                    if a.is_finite() && b.is_finite() {
                        t.line(proj(*a), proj(*b), col, 5, 0.004, 0.45);
                    }
                }
            }
        }

        // Downsample into the sheet.
        let (ox, oy) = ((vi % cols) * (cell + gap), (vi / cols) * (cell + gap));
        for y in 0..cell {
            for x in 0..cell {
                let mut acc = [0f32; 3];
                for sy in 0..ss {
                    for sx in 0..ss {
                        let c = t.color[(y * ss + sy) * sw + x * ss + sx];
                        acc[0] += c[0];
                        acc[1] += c[1];
                        acc[2] += c[2];
                    }
                }
                let k = 255.0 / (ss * ss) as f32;
                img.put((ox + x) as i32, (oy + y) as i32, [(acc[0] * k) as u8, (acc[1] * k) as u8, (acc[2] * k) as u8]);
            }
        }
        // Which world axes run right and up in this view.
        let name = |v: V3| -> String {
            let (ax, ay, az) = (v.x.abs(), v.y.abs(), v.z.abs());
            if ax.max(ay).max(az) < 0.95 {
                return String::new();
            }
            let (c, s) = if ax >= ay && ax >= az { ('X', v.x) } else if ay >= az { ('Y', v.y) } else { ('Z', v.z) };
            format!("{}{}", if s >= 0.0 { '+' } else { '-' }, c)
        };
        let (rn, un) = (name(right), name(up));
        let ts = if cell >= 384 { 2 } else { 1 };
        if opt.dimensions && !rn.is_empty() && !un.is_empty() && opt.mode != Mode::Silhouette {
            // Extent of the drawn objects along the view's right and up axes.
            let (mut r0, mut r1, mut u0, mut u1) = (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
            for o in objects {
                for p in o.mesh.positions.iter().filter(|p| p.is_finite()) {
                    if opt.section.map_or(false, |(pt, nn)| (*p - pt).dot(nn) > 1e-9) {
                        continue;
                    }
                    let q = *p - center;
                    r0 = r0.min(q.dot(right));
                    r1 = r1.max(q.dot(right));
                    u0 = u0.min(q.dot(up));
                    u1 = u1.max(q.dot(up));
                }
            }
            if r1 > r0 || u1 > u0 {
                let k = scale / ss as f64;
                let sx = |v: f64| (ox as f64 + cell as f64 * 0.5 + v * k) as f32;
                let sy = |v: f64| (oy as f64 + cell as f64 * 0.5 - v * k) as f32;
                let ink = [20, 60, 150];
                let (xa, xb, ya, yb) = (sx(r0), sx(r1), sy(u1), sy(u0));
                // Width below the shape.
                let by = (yb + 14.0).min((oy + cell) as f32 - 30.0);
                for o in 0..2 {
                    img.line2d((xa, by + o as f32), (xb, by + o as f32), ink);
                }
                img.line2d((xa, by - 5.0), (xa, by + 6.0), ink);
                img.line2d((xb, by - 5.0), (xb, by + 6.0), ink);
                let label = format!("{} {}", &rn[1..], trim_num(r1 - r0));
                img.text(((xa + xb) * 0.5) as i32 - (label.len() as i32 * 6 * ts) / 2, by as i32 + 6, &label, ts, ink);
                // Height to the left of it.
                let bx = (xa - 14.0).max(ox as f32 + 6.0);
                for o in 0..2 {
                    img.line2d((bx + o as f32, ya), (bx + o as f32, yb), ink);
                }
                img.line2d((bx - 5.0, ya), (bx + 6.0, ya), ink);
                img.line2d((bx - 5.0, yb), (bx + 6.0, yb), ink);
                let label = format!("{} {}", &un[1..], trim_num(u1 - u0));
                img.text((bx as i32 - 4).max(ox as i32 + 4), (ya as i32 - 9 * ts - 2).max(oy as i32 + 26), &label, ts, ink);
            }
        }
        if opt.labels {
            let ink = if opt.mode == Mode::Depth { [215, 215, 225] } else { [30, 30, 40] };
            img.text(ox as i32 + 8, oy as i32 + 8, &view.label(), ts, ink);
            if !rn.is_empty() && !un.is_empty() {
                let ink = if opt.mode == Mode::Depth { [170, 170, 185] } else { [70, 70, 80] };
                img.text(ox as i32 + 8, (oy + cell) as i32 - 8 - 7 * ts, &format!("RIGHT={rn} UP={un}"), ts, ink);
            }
        }
    }
    if let Some(c) = &opt.caption {
        let y = (ih - caption_h) as i32 + 4;
        img.text(8, y, c, 2, [225, 225, 230]);
    }
    img
}

fn trim_num(v: f64) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Tile finished images into one sheet with a caption under each.
pub fn compose(cells: &[(Image, String)], cols: usize) -> Image {
    let n = cells.len().max(1);
    let cols = cols.clamp(1, n);
    let rows = n.div_ceil(cols);
    let (cw, ch) = (cells.iter().map(|c| c.0.width).max().unwrap_or(64), cells.iter().map(|c| c.0.height).max().unwrap_or(64));
    let (gap, cap) = (4u32, 22u32);
    let mut img = Image::new(cols as u32 * cw + (cols as u32 - 1) * gap, rows as u32 * (ch + cap) + (rows as u32 - 1) * gap, [40, 40, 40]);
    for (i, (c, label)) in cells.iter().enumerate() {
        let (x, y) = ((i % cols) as u32 * (cw + gap), (i / cols) as u32 * (ch + cap + gap));
        img.blit(c, x, y);
        let ts = if (label.len() as u32) * 12 + 12 <= cw { 2 } else { 1 };
        img.text(x as i32 + 6, (y + ch) as i32 + 4, label, ts, [230, 230, 235]);
    }
    img
}

/// Foreground mask of one view: true where any object covers the pixel.
pub fn silhouette(objects: &[RenderObject], view: View, size: u32) -> (Vec<bool>, usize) {
    let opt = RenderOpts { views: vec![view], size, wireframe: false, issues: false, axes: false, labels: false, frame: None, caption: None, mode: Mode::Silhouette, section: None, dimensions: false };
    let img = render(objects, &opt);
    let n = size as usize;
    let mask = (0..n * n).map(|i| img.rgb[i * 3] < 128).collect();
    (mask, n)
}
