//! Surface look beyond a flat colour: glow, transparency, two-sided faces and image textures.

use crate::imgcmp;
use serde_json::{json, Value};
use std::sync::Arc;

pub struct Texture {
    /// Absolute path the image was loaded from (projects reload it from here).
    pub path: String,
    pub w: usize,
    pub h: usize,
    pub px: Vec<[u8; 4]>,
    /// The original file, embedded as-is in GLB exports.
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub has_alpha: bool,
}

impl Texture {
    pub fn load(path: &std::path::Path) -> Result<Texture, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Texture::from_bytes(path, bytes)
    }

    pub fn from_bytes(path: &std::path::Path, bytes: Vec<u8>) -> Result<Texture, String> {
        let pic = imgcmp::load(&bytes)?;
        let png = bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n";
        let has_alpha = pic.px.iter().any(|p| p[3] < 250);
        Ok(Texture { path: path.to_string_lossy().into_owned(), w: pic.w, h: pic.h, px: pic.px, bytes, mime: if png { "image/png" } else { "image/jpeg" }, has_alpha })
    }

    /// Bilinear sample with wrap-around. UV origin is the bottom-left of the image.
    pub fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        let x = u.rem_euclid(1.0) * self.w as f32 - 0.5;
        let y = (1.0 - v.rem_euclid(1.0)) * self.h as f32 - 0.5;
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let at = |xi: f32, yi: f32| -> [f32; 4] {
            let xi = (xi as i64).rem_euclid(self.w as i64) as usize;
            let yi = (yi as i64).clamp(0, self.h as i64 - 1) as usize;
            let p = self.px[yi * self.w + xi];
            [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0, p[3] as f32 / 255.0]
        };
        let (a, b, c, d) = (at(x0, y0), at(x0 + 1.0, y0), at(x0, y0 + 1.0), at(x0 + 1.0, y0 + 1.0));
        let mut o = [0.0; 4];
        for k in 0..4 {
            o[k] = (a[k] * (1.0 - fx) + b[k] * fx) * (1.0 - fy) + (c[k] * (1.0 - fx) + d[k] * fx) * fy;
        }
        o
    }
}

#[derive(Clone)]
pub struct Material {
    pub emission: [f32; 3],
    pub emission_strength: f32,
    pub opacity: f32,
    pub double_sided: bool,
    pub metallic: f32,
    pub roughness: f32,
    pub texture: Option<Arc<Texture>>,
    /// Alpha below this is cut away. Some when the texture's transparency is used as a cut-out.
    pub cutout: Option<f32>,
    /// Multiply the texture by the object's colour.
    pub tint: bool,
    /// Foliage shading: ellipsoids [cx, cy, cz, rx, ry, rz] whose smooth surface normals replace the faces' own,
    /// so many small leaf cards light as one soft mass. Empty for ordinary shading.
    pub normal_shell: Vec<[f64; 6]>,
    /// The object's bounding box [min, max] when the shell was set; a moved or scaled object maps back into it.
    pub shell_box: Option<[f64; 6]>,
    /// Engine shader from kiln's shader library (`kiln shaders`) that draws this object in the game, with
    /// its parameter values. Kiln previews the look; `export` with `engine` writes the shader beside the model.
    pub shader: Option<String>,
    pub shader_params: serde_json::Map<String, Value>,
}

impl Default for Material {
    fn default() -> Self {
        Material { emission: [0.0; 3], emission_strength: 0.0, opacity: 1.0, double_sided: false, metallic: 0.0, roughness: 0.7, texture: None, cutout: None, tint: false, normal_shell: vec![], shell_box: None, shader: None, shader_params: serde_json::Map::new() }
    }
}

impl Material {
    pub fn is_default(&self) -> bool {
        !self.glows() && self.opacity >= 1.0 && !self.double_sided && self.metallic == 0.0 && self.roughness == 0.7 && self.texture.is_none() && self.normal_shell.is_empty() && self.shader.is_none()
    }
    pub fn glows(&self) -> bool {
        self.emission_strength > 0.0 && self.emission.iter().any(|c| *c > 0.0)
    }
    pub fn translucent(&self) -> bool {
        self.opacity < 1.0
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({});
        if self.glows() {
            v["emission"] = json!(self.emission);
            v["emission_strength"] = json!(self.emission_strength);
        }
        if self.translucent() {
            v["opacity"] = json!(self.opacity);
        }
        if self.double_sided {
            v["double_sided"] = json!(true);
        }
        if self.metallic != 0.0 {
            v["metallic"] = json!(self.metallic);
        }
        if self.roughness != 0.7 {
            v["roughness"] = json!(self.roughness);
        }
        if let Some(t) = &self.texture {
            v["texture"] = json!(t.path);
            v["texture_size"] = json!([t.w, t.h]);
            v["texture_has_transparency"] = json!(t.has_alpha);
        }
        if self.tint {
            v["tint"] = json!(true);
        }
        if let Some(c) = self.cutout {
            v["cutout"] = json!(c);
        }
        if !self.normal_shell.is_empty() {
            v["normal_shell"] = json!(self.normal_shell);
            if let Some(b) = self.shell_box {
                v["shell_box"] = json!(b);
            }
        }
        if let Some(sh) = &self.shader {
            v["shader"] = json!(sh);
            if !self.shader_params.is_empty() {
                v["shader_params"] = Value::Object(self.shader_params.clone());
            }
        }
        v
    }

    /// Rebuild from `to_json`. A texture whose file is gone is dropped.
    pub fn from_json(v: &Value) -> Material {
        let mut m = Material::default();
        let f = |k: &str| v.get(k).and_then(|x| x.as_f64()).map(|x| x as f32);
        if let Some(e) = v.get("emission").and_then(|e| e.as_array()) {
            for (i, c) in e.iter().take(3).enumerate() {
                m.emission[i] = c.as_f64().unwrap_or(0.0) as f32;
            }
            m.emission_strength = f("emission_strength").unwrap_or(1.0);
        }
        m.opacity = f("opacity").unwrap_or(1.0);
        m.double_sided = v.get("double_sided").and_then(|x| x.as_bool()).unwrap_or(false);
        m.metallic = f("metallic").unwrap_or(0.0);
        m.roughness = f("roughness").unwrap_or(0.7);
        m.cutout = f("cutout");
        m.tint = v.get("tint").and_then(|x| x.as_bool()).unwrap_or(false);
        let six = |x: &Value| -> Option<[f64; 6]> {
            let l = x.as_array().filter(|l| l.len() == 6)?;
            let mut o = [0.0; 6];
            for (k, e) in l.iter().enumerate() {
                o[k] = e.as_f64()?;
            }
            Some(o)
        };
        m.normal_shell = v.get("normal_shell").and_then(|x| x.as_array()).map(|l| l.iter().filter_map(six).collect()).unwrap_or_default();
        m.shell_box = v.get("shell_box").and_then(six);
        m.shader = v.get("shader").and_then(|x| x.as_str()).map(str::to_string);
        m.shader_params = v.get("shader_params").and_then(|x| x.as_object()).cloned().unwrap_or_default();
        if let Some(p) = v.get("texture").and_then(|p| p.as_str()) {
            m.texture = Texture::load(std::path::Path::new(p)).ok().map(Arc::new);
        }
        m
    }
}

/// Smooth normal of a set of ellipsoids at `p`: each one's gradient, weighted strongly toward the nearest,
/// so lobes blend without seams.
pub fn shell_normal(shell: &[[f64; 6]], p: crate::mesh::V3) -> crate::mesh::V3 {
    use crate::mesh::V3;
    let mut n = V3::ZERO;
    for e in shell {
        let (c, r) = (V3::new(e[0], e[1], e[2]), V3::new(e[3], e[4], e[5]).max(V3::splat(1e-9)));
        let q = (p - c) / r;
        let d = q.length().max(1e-3);
        n += (q / r).normalize_or_zero() / d.powi(8);
    }
    n.normalize_or_zero()
}

/// Per-corner shading normals for an object: the foliage shell when it has one, else its smooth angle, else None (flat).
pub fn shading_normals(mesh: &crate::mesh::Mesh, shade: Option<f64>, mat: Option<&Material>) -> Option<Vec<crate::mesh::V3>> {
    use crate::mesh::V3;
    let Some(m) = mat.filter(|m| !m.normal_shell.is_empty()) else { return shade.map(|a| mesh.corner_normals(a)) };
    let (lo, hi) = mesh.bbox()?;
    let map = |p: V3| match m.shell_box {
        Some(b) => {
            let (blo, bhi) = (V3::new(b[0], b[1], b[2]), V3::new(b[3], b[4], b[5]));
            blo + (p - lo) / (hi - lo).max(V3::splat(1e-12)) * (bhi - blo)
        }
        None => p,
    };
    let mut out = Vec::with_capacity(mesh.corners.len());
    for f in 0..mesh.num_faces() {
        let fallback = mesh.face_normal(f);
        for &v in mesh.face(f) {
            let n = shell_normal(&m.normal_shell, map(mesh.positions[v as usize]));
            out.push(if n == V3::ZERO { fallback } else { n });
        }
    }
    Some(out)
}
