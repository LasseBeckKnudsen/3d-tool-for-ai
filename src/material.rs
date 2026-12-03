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
}

impl Default for Material {
    fn default() -> Self {
        Material { emission: [0.0; 3], emission_strength: 0.0, opacity: 1.0, double_sided: false, metallic: 0.0, roughness: 0.7, texture: None, cutout: None, tint: false }
    }
}

impl Material {
    pub fn is_default(&self) -> bool {
        !self.glows() && self.opacity >= 1.0 && !self.double_sided && self.metallic == 0.0 && self.roughness == 0.7 && self.texture.is_none()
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
        if let Some(p) = v.get("texture").and_then(|p| p.as_str()) {
            m.texture = Texture::load(std::path::Path::new(p)).ok().map(Arc::new);
        }
        m
    }
}
