//! Import and export. Kiln is Z-up, right-handed, unitless (treat units as metres).
//! OBJ and glTF are written Y-up by convention; STL and PLY keep Z-up.

use crate::mesh::{Mesh, V3};
use std::collections::HashMap;
use std::fmt::Write as _;

pub struct Named<'a> {
    pub name: &'a str,
    pub mesh: &'a Mesh,
    pub color: [f32; 3],
    /// Smooth shading angle; None exports flat normals.
    pub shade: Option<f64>,
    /// True when the colour was set explicitly, so it tints a texture instead of being ignored.
    pub tint: bool,
    pub mat: Option<&'a crate::material::Material>,
}

pub struct Imported {
    pub name: Option<String>,
    pub mesh: Mesh,
    /// Colour and material read from the file (GLB only).
    pub look: Option<Look>,
    /// Smooth-shading angle recovered from stored normals (GLB only); None is flat.
    pub shade: Option<f64>,
}

pub struct Look {
    pub color: [f32; 3],
    pub mat: crate::material::Material,
    /// Embedded base colour image: (file bytes, is PNG).
    pub image: Option<(Vec<u8>, bool)>,
}

fn to_y_up(p: V3) -> V3 {
    V3::new(p.x, p.z, -p.y)
}
fn from_y_up(p: V3) -> V3 {
    V3::new(p.x, -p.z, p.y)
}

pub fn format_of(path: &str) -> Option<&'static str> {
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "obj" => "obj",
        "stl" => "stl",
        "ply" => "ply",
        "glb" => "glb",
        _ => return None,
    })
}

// ------------------------------------------------------------------ export

pub fn export(objects: &[Named], format: &str, y_up: bool) -> Result<Vec<u8>, String> {
    match format {
        "obj" => Ok(export_obj(objects, y_up).into_bytes()),
        "stl" => Ok(export_stl(objects, y_up)),
        "ply" => Ok(export_ply(objects, y_up).into_bytes()),
        "glb" => Ok(export_glb(objects, y_up)),
        other => Err(format!("unsupported export format '{other}'. Supported: obj, stl, ply, glb")),
    }
}

fn conv(p: V3, y_up: bool) -> V3 {
    if y_up { to_y_up(p) } else { p }
}

fn export_obj(objects: &[Named], y_up: bool) -> String {
    let mut s = String::from("# kiln\n");
    let (mut base, mut vt_base, mut vn_base) = (1usize, 1usize, 1usize);
    for o in objects {
        let m = o.mesh;
        let _ = writeln!(s, "o {}", o.name);
        for p in &m.positions {
            let q = conv(*p, y_up);
            let _ = writeln!(s, "v {} {} {}", q.x as f32, q.y as f32, q.z as f32);
        }
        let uv = m.has_uvs();
        if uv {
            for t in &m.uvs {
                let _ = writeln!(s, "vt {} {}", t[0], t[1]);
            }
        }
        let normals = crate::material::shading_normals(m, o.shade, o.mat);
        if let Some(ns) = &normals {
            for n in ns {
                let q = conv(*n, y_up);
                let _ = writeln!(s, "vn {} {} {}", q.x as f32, q.y as f32, q.z as f32);
            }
            let _ = writeln!(s, "s 1");
        }
        let mut c = 0usize;
        for f in m.faces() {
            s.push('f');
            for &v in f {
                let _ = match (uv, normals.is_some()) {
                    (false, false) => write!(s, " {}", v as usize + base),
                    (true, false) => write!(s, " {}/{}", v as usize + base, c + vt_base),
                    (false, true) => write!(s, " {}//{}", v as usize + base, c + vn_base),
                    (true, true) => write!(s, " {}/{}/{}", v as usize + base, c + vt_base, c + vn_base),
                };
                c += 1;
            }
            s.push('\n');
        }
        base += m.num_verts();
        if uv {
            vt_base += m.corners.len();
        }
        if normals.is_some() {
            vn_base += m.corners.len();
        }
    }
    s
}

fn export_stl(objects: &[Named], y_up: bool) -> Vec<u8> {
    let mut out = vec![0u8; 80];
    out[..11].copy_from_slice(b"kiln export");
    let total: usize = objects.iter().map(|o| o.mesh.num_triangles()).sum();
    out.extend_from_slice(&(total as u32).to_le_bytes());
    for o in objects {
        let (tris, _) = o.mesh.triangulate();
        for t in tris {
            let p: Vec<V3> = t.iter().map(|&v| conv(o.mesh.positions[v as usize], y_up)).collect();
            let n = (p[1] - p[0]).cross(p[2] - p[0]).normalize_or_zero();
            for v in [n, p[0], p[1], p[2]] {
                for c in [v.x, v.y, v.z] {
                    out.extend_from_slice(&(c as f32).to_le_bytes());
                }
            }
            out.extend_from_slice(&[0, 0]);
        }
    }
    out
}

fn export_ply(objects: &[Named], y_up: bool) -> String {
    let nv: usize = objects.iter().map(|o| o.mesh.num_verts()).sum();
    let nf: usize = objects.iter().map(|o| o.mesh.num_faces()).sum();
    let mut s = format!(
        "ply\nformat ascii 1.0\ncomment kiln\nelement vertex {nv}\nproperty float x\nproperty float y\nproperty float z\nproperty uchar red\nproperty uchar green\nproperty uchar blue\nelement face {nf}\nproperty list uchar int vertex_indices\nend_header\n"
    );
    for o in objects {
        let c = o.color.map(|c| (c.clamp(0.0, 1.0) * 255.0) as u8);
        for p in &o.mesh.positions {
            let q = conv(*p, y_up);
            let _ = writeln!(s, "{} {} {} {} {} {}", q.x as f32, q.y as f32, q.z as f32, c[0], c[1], c[2]);
        }
    }
    let mut base = 0usize;
    for o in objects {
        for f in o.mesh.faces() {
            let _ = write!(s, "{}", f.len());
            for &v in f {
                let _ = write!(s, " {}", v as usize + base);
            }
            s.push('\n');
        }
        base += o.mesh.num_verts();
    }
    s
}

fn export_glb(objects: &[Named], y_up: bool) -> Vec<u8> {
    let mut bin: Vec<u8> = Vec::new();
    let (mut views, mut accessors, mut meshes, mut nodes, mut materials) = (vec![], vec![], vec![], vec![], vec![]);
    let mut images: Vec<serde_json::Value> = vec![];
    let mut tex_index: Vec<String> = vec![];
    let mut emissive_ext = false;
    for o in objects {
        let (tris, cor, src) = o.mesh.triangulate_corners();
        if tris.is_empty() {
            continue;
        }
        let smooth = crate::material::shading_normals(o.mesh, o.shade, o.mat);
        let has_uv = o.mesh.has_uvs();
        let mut pos: Vec<f32> = Vec::with_capacity(tris.len() * 9);
        let mut nrm: Vec<f32> = Vec::with_capacity(tris.len() * 9);
        let mut tex: Vec<f32> = Vec::new();
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for ((t, co), &f) in tris.iter().zip(&cor).zip(&src) {
            let flat = conv(o.mesh.face_normal(f as usize), y_up);
            for (&v, &c) in t.iter().zip(co) {
                let n = smooth.as_ref().map_or(flat, |s| conv(s[c as usize], y_up));
                if has_uv {
                    // glTF puts the texture origin at the top left.
                    let u = o.mesh.uvs[c as usize];
                    tex.extend_from_slice(&[u[0], 1.0 - u[1]]);
                }
                let p = conv(o.mesh.positions[v as usize], y_up);
                let a = [p.x as f32, p.y as f32, p.z as f32];
                for k in 0..3 {
                    lo[k] = lo[k].min(a[k]);
                    hi[k] = hi[k].max(a[k]);
                }
                pos.extend_from_slice(&a);
                nrm.extend_from_slice(&[n.x as f32, n.y as f32, n.z as f32]);
            }
        }
        let count = tris.len() * 3;
        let mut push = |data: &[f32], bin: &mut Vec<u8>| -> usize {
            let offset = bin.len();
            for f in data {
                bin.extend_from_slice(&f.to_le_bytes());
            }
            views.push(serde_json::json!({"buffer": 0, "byteOffset": offset, "byteLength": data.len() * 4, "target": 34962}));
            views.len() - 1
        };
        let pv = push(&pos, &mut bin);
        let nv = push(&nrm, &mut bin);
        accessors.push(serde_json::json!({"bufferView": pv, "componentType": 5126, "count": count, "type": "VEC3", "min": lo, "max": hi}));
        accessors.push(serde_json::json!({"bufferView": nv, "componentType": 5126, "count": count, "type": "VEC3"}));
        let mut attributes = serde_json::json!({"POSITION": accessors.len() - 2, "NORMAL": accessors.len() - 1});
        if has_uv {
            let tv = push(&tex, &mut bin);
            accessors.push(serde_json::json!({"bufferView": tv, "componentType": 5126, "count": count, "type": "VEC2"}));
            attributes["TEXCOORD_0"] = serde_json::json!(accessors.len() - 1);
        }
        let mut pbr = serde_json::json!({"baseColorFactor": [srgb_to_linear(o.color[0]), srgb_to_linear(o.color[1]), srgb_to_linear(o.color[2]), 1.0], "metallicFactor": 0.0, "roughnessFactor": 0.7});
        let mut material = serde_json::json!({"name": o.name});
        if let Some(mt) = o.mat {
            pbr["metallicFactor"] = serde_json::json!(mt.metallic);
            pbr["roughnessFactor"] = serde_json::json!(mt.roughness);
            pbr["baseColorFactor"][3] = serde_json::json!(mt.opacity);
            if let (Some(t), true) = (&mt.texture, has_uv) {
                // Each distinct image file is embedded once.
                let key = t.path.clone();
                let ti = match tex_index.iter().position(|k| *k == key) {
                    Some(i) => i,
                    None => {
                        while bin.len() % 4 != 0 {
                            bin.push(0);
                        }
                        let offset = bin.len();
                        bin.extend_from_slice(&t.bytes);
                        views.push(serde_json::json!({"buffer": 0, "byteOffset": offset, "byteLength": t.bytes.len()}));
                        images.push(serde_json::json!({"bufferView": views.len() - 1, "mimeType": t.mime}));
                        while bin.len() % 4 != 0 {
                            bin.push(0);
                        }
                        tex_index.push(key);
                        tex_index.len() - 1
                    }
                };
                pbr["baseColorTexture"] = serde_json::json!({"index": ti});
                // The texture carries the colour; the object's colour only tints it when set by hand.
                if !o.tint {
                    pbr["baseColorFactor"] = serde_json::json!([1.0, 1.0, 1.0, mt.opacity]);
                }
            }
            if mt.glows() {
                let k = mt.emission_strength.min(1.0);
                material["emissiveFactor"] = serde_json::json!([srgb_to_linear(mt.emission[0]) * k, srgb_to_linear(mt.emission[1]) * k, srgb_to_linear(mt.emission[2]) * k]);
                if mt.emission_strength > 1.0 {
                    material["extensions"] = serde_json::json!({"KHR_materials_emissive_strength": {"emissiveStrength": mt.emission_strength}});
                    material["emissiveFactor"] = serde_json::json!([srgb_to_linear(mt.emission[0]), srgb_to_linear(mt.emission[1]), srgb_to_linear(mt.emission[2])]);
                    emissive_ext = true;
                }
            }
            if mt.double_sided {
                material["doubleSided"] = serde_json::json!(true);
            }
            if let (Some(c), true) = (mt.cutout, mt.texture.is_some()) {
                material["alphaMode"] = serde_json::json!("MASK");
                material["alphaCutoff"] = serde_json::json!(c);
            } else if mt.translucent() {
                material["alphaMode"] = serde_json::json!("BLEND");
            }
        }
        material["pbrMetallicRoughness"] = pbr;
        materials.push(material);
        meshes.push(serde_json::json!({
            "name": o.name,
            "primitives": [{"attributes": attributes, "material": materials.len() - 1, "mode": 4}]
        }));
        nodes.push(serde_json::json!({"name": o.name, "mesh": meshes.len() - 1}));
    }
    let node_ids: Vec<usize> = (0..nodes.len()).collect();
    let mut doc = serde_json::json!({
        "asset": {"version": "2.0", "generator": "kiln"},
        "scene": 0,
        "scenes": [{"nodes": node_ids}],
        "nodes": nodes,
    });
    if !meshes.is_empty() {
        doc["meshes"] = meshes.into();
        doc["materials"] = materials.into();
        if !images.is_empty() {
            let n = images.len();
            doc["images"] = images.into();
            doc["samplers"] = serde_json::json!([{"magFilter": 9729, "minFilter": 9987, "wrapS": 10497, "wrapT": 10497}]);
            doc["textures"] = (0..n).map(|i| serde_json::json!({"source": i, "sampler": 0})).collect::<Vec<_>>().into();
        }
        if emissive_ext {
            doc["extensionsUsed"] = serde_json::json!(["KHR_materials_emissive_strength"]);
        }
        doc["accessors"] = accessors.into();
        doc["bufferViews"] = views.into();
        doc["buffers"] = serde_json::json!([{"byteLength": bin.len()}]);
    }
    let mut json = serde_json::to_vec(&doc).unwrap_or_default();
    while json.len() % 4 != 0 {
        json.push(b' ');
    }
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let has_bin = !bin.is_empty();
    let total = 12 + 8 + json.len() + if has_bin { 8 + bin.len() } else { 0 };
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&json);
    if has_bin {
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&bin);
    }
    out
}

// ------------------------------------------------------------------ import

pub fn import(data: &[u8], format: &str, y_up: bool) -> Result<Vec<Imported>, String> {
    let mut objs = match format {
        "obj" => import_obj(data)?,
        "stl" => vec![Imported { name: None, mesh: import_stl(data)?, look: None, shade: None }],
        "ply" => vec![Imported { name: None, mesh: import_ply(data)?, look: None, shade: None }],
        "glb" => import_glb(data)?,
        other => return Err(format!("unsupported import format '{other}'. Supported: glb, obj, stl, ply")),
    };
    if y_up {
        for o in &mut objs {
            for p in &mut o.mesh.positions {
                *p = from_y_up(*p);
            }
        }
    }
    objs.retain(|o| o.mesh.num_faces() > 0);
    if objs.is_empty() {
        return Err("the file contains no faces".into());
    }
    Ok(objs)
}

fn import_obj(data: &[u8]) -> Result<Vec<Imported>, String> {
    let text = String::from_utf8_lossy(data);
    let mut verts: Vec<V3> = Vec::new();
    let mut texs: Vec<[f32; 2]> = Vec::new();
    // Per group: faces, and per face the texture index of each corner (when every corner has one).
    let mut groups: Vec<(Option<String>, Vec<Vec<u32>>)> = vec![(None, Vec::new())];
    let mut group_uvs: Vec<Vec<Option<Vec<[f32; 2]>>>> = vec![Vec::new()];
    for (ln, line) in text.lines().enumerate() {
        let mut it = line.split_whitespace();
        match it.next() {
            Some("v") => {
                let c: Vec<f64> = it.take(3).filter_map(|t| t.parse().ok()).collect();
                if c.len() < 3 {
                    return Err(format!("OBJ line {}: vertex needs 3 numbers", ln + 1));
                }
                verts.push(V3::new(c[0], c[1], c[2]));
            }
            Some("vt") => {
                let c: Vec<f32> = it.take(2).filter_map(|t| t.parse().ok()).collect();
                texs.push([c.first().copied().unwrap_or(0.0), c.get(1).copied().unwrap_or(0.0)]);
            }
            Some("f") => {
                let mut f = Vec::new();
                let mut fuv: Option<Vec<[f32; 2]>> = Some(Vec::new());
                for tok in it {
                    let mut parts = tok.split('/');
                    let idx: i64 = parts.next().unwrap_or("").parse().map_err(|_| format!("OBJ line {}: bad face index '{tok}'", ln + 1))?;
                    let t = parts.next().and_then(|t| t.parse::<i64>().ok()).map(|t| if t < 0 { texs.len() as i64 + t } else { t - 1 }).filter(|t| *t >= 0 && (*t as usize) < texs.len());
                    match (t, &mut fuv) {
                        (Some(t), Some(l)) => l.push(texs[t as usize]),
                        _ => fuv = None,
                    }
                    let v = if idx < 0 { verts.len() as i64 + idx } else { idx - 1 };
                    if v < 0 || v as usize >= verts.len() {
                        return Err(format!("OBJ line {}: face index {idx} is out of range", ln + 1));
                    }
                    f.push(v as u32);
                }
                if f.len() >= 3 {
                    groups.last_mut().unwrap().1.push(f);
                    group_uvs.last_mut().unwrap().push(fuv);
                }
            }
            Some("o") => {
                let name = line[1..].trim().to_string();
                groups.push((Some(name), Vec::new()));
                group_uvs.push(Vec::new());
            }
            _ => {}
        }
    }
    Ok(groups
        .into_iter()
        .zip(group_uvs)
        .filter(|(g, _)| !g.1.is_empty())
        .map(|((name, faces), uvs)| {
            let mut mesh = Mesh::from_faces(verts.clone(), &faces);
            if uvs.iter().all(|u| u.is_some()) {
                mesh.uvs = uvs.into_iter().flatten().flatten().collect();
            }
            mesh.compact();
            mesh.sanitize();
            Imported { name, mesh, look: None, shade: None }
        })
        .collect())
}

fn import_stl(data: &[u8]) -> Result<Mesh, String> {
    let mut tri_pos: Vec<V3> = Vec::new();
    // Binary is identified by size, not by the absence of "solid": many binary files start with it.
    let is_binary = data.len() >= 84 && {
        let n = u32::from_le_bytes([data[80], data[81], data[82], data[83]]) as usize;
        84 + n * 50 == data.len()
    };
    if is_binary {
        for rec in data[84..].chunks_exact(50) {
            for v in 0..3 {
                let o = 12 + v * 12;
                let f = |i: usize| f32::from_le_bytes([rec[o + i], rec[o + i + 1], rec[o + i + 2], rec[o + i + 3]]) as f64;
                tri_pos.push(V3::new(f(0), f(4), f(8)));
            }
        }
    } else {
        let text = String::from_utf8_lossy(data);
        for line in text.lines() {
            let mut it = line.split_whitespace();
            if it.next() == Some("vertex") {
                let c: Vec<f64> = it.take(3).filter_map(|t| t.parse().ok()).collect();
                if c.len() == 3 {
                    tri_pos.push(V3::new(c[0], c[1], c[2]));
                }
            }
        }
        if tri_pos.is_empty() {
            return Err("not a valid STL file: no triangles found".into());
        }
    }
    // STL stores loose triangles: merge identical positions to recover connectivity.
    let mut map: HashMap<[u64; 3], u32> = HashMap::new();
    let mut m = Mesh::new();
    for tri in tri_pos.chunks_exact(3) {
        let mut f = [0u32; 3];
        for (i, p) in tri.iter().enumerate() {
            let key = [(p.x + 0.0).to_bits(), (p.y + 0.0).to_bits(), (p.z + 0.0).to_bits()];
            f[i] = *map.entry(key).or_insert_with(|| m.add_vert(*p));
        }
        if f[0] != f[1] && f[1] != f[2] && f[0] != f[2] {
            m.push_face(&f);
        }
    }
    Ok(m)
}

fn import_ply(data: &[u8]) -> Result<Mesh, String> {
    let end = data.windows(11).position(|w| w == b"end_header\n").ok_or("PLY: missing end_header")?;
    let header = String::from_utf8_lossy(&data[..end]);
    let body = &data[end + 11..];
    let mut format = "";
    // (element name, count, properties: (name, type, list count type))
    let mut elements: Vec<(String, usize, Vec<(String, String, Option<String>)>)> = Vec::new();
    for line in header.lines() {
        let t: Vec<&str> = line.split_whitespace().collect();
        match t.as_slice() {
            ["format", f, ..] => format = if *f == "ascii" { "ascii" } else if *f == "binary_little_endian" { "le" } else { "be" },
            ["element", name, n] => elements.push((name.to_string(), n.parse().map_err(|_| "PLY: bad element count")?, vec![])),
            ["property", "list", ct, it, name] => {
                if let Some(e) = elements.last_mut() {
                    e.2.push((name.to_string(), it.to_string(), Some(ct.to_string())));
                }
            }
            ["property", ty, name] => {
                if let Some(e) = elements.last_mut() {
                    e.2.push((name.to_string(), ty.to_string(), None));
                }
            }
            _ => {}
        }
    }
    if format == "be" {
        return Err("PLY: big-endian files are not supported".into());
    }
    let size = |ty: &str| match ty {
        "char" | "uchar" | "int8" | "uint8" => 1,
        "short" | "ushort" | "int16" | "uint16" => 2,
        "int" | "uint" | "float" | "int32" | "uint32" | "float32" => 4,
        _ => 8,
    };
    let mut m = Mesh::new();
    if format == "ascii" {
        let text = String::from_utf8_lossy(body);
        let mut tokens = text.split_whitespace();
        let mut next = || -> Result<f64, String> { tokens.next().ok_or("PLY: unexpected end of file")?.parse::<f64>().map_err(|_| "PLY: bad number".to_string()) };
        for (name, count, props) in &elements {
            for _ in 0..*count {
                let mut p = V3::ZERO;
                for (pn, _, list) in props {
                    if list.is_some() {
                        let k = next()? as usize;
                        let mut f = Vec::with_capacity(k);
                        for _ in 0..k {
                            f.push(next()? as u32);
                        }
                        if name == "face" && k >= 3 {
                            m.push_face(&f);
                        }
                    } else {
                        let v = next()?;
                        match pn.as_str() {
                            "x" => p.x = v,
                            "y" => p.y = v,
                            "z" => p.z = v,
                            _ => {}
                        }
                    }
                }
                if name == "vertex" {
                    m.positions.push(p);
                }
            }
        }
    } else {
        let mut at = 0usize;
        let mut read = |ty: &str| -> Result<f64, String> {
            let n = size(ty);
            let b = body.get(at..at + n).ok_or("PLY: unexpected end of file")?;
            at += n;
            Ok(match ty {
                "char" | "int8" => b[0] as i8 as f64,
                "uchar" | "uint8" => b[0] as f64,
                "short" | "int16" => i16::from_le_bytes([b[0], b[1]]) as f64,
                "ushort" | "uint16" => u16::from_le_bytes([b[0], b[1]]) as f64,
                "int" | "int32" => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
                "uint" | "uint32" => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
                "float" | "float32" => f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
                _ => f64::from_le_bytes(b.try_into().map_err(|_| "PLY: bad double")?),
            })
        };
        for (name, count, props) in &elements {
            for _ in 0..*count {
                let mut p = V3::ZERO;
                for (pn, ty, list) in props {
                    if let Some(ct) = list {
                        let k = read(ct)? as usize;
                        let mut f = Vec::with_capacity(k);
                        for _ in 0..k {
                            f.push(read(ty)? as u32);
                        }
                        if name == "face" && k >= 3 {
                            m.push_face(&f);
                        }
                    } else {
                        let v = read(ty)?;
                        match pn.as_str() {
                            "x" => p.x = v,
                            "y" => p.y = v,
                            "z" => p.z = v,
                            _ => {}
                        }
                    }
                }
                if name == "vertex" {
                    m.positions.push(p);
                }
            }
        }
    }
    let nv = m.num_verts() as u32;
    if m.corners.iter().any(|&c| c >= nv) {
        return Err("PLY: a face refers to a vertex that does not exist".into());
    }
    Ok(m)
}

/// Binary glTF: triangle primitives with float positions, node transforms applied.
/// Vertices that were split for normals or UVs are merged back by position.
fn import_glb(data: &[u8]) -> Result<Vec<Imported>, String> {
    use glam::{DMat4, DQuat, DVec3};
    use serde_json::Value;
    if data.len() < 20 || &data[..4] != b"glTF" {
        return Err("not a binary glTF (.glb) file".into());
    }
    let u32at = |o: usize| -> Result<usize, String> { data.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize).ok_or("GLB: truncated file".to_string()) };
    let mut at = 12;
    let mut json: Option<Value> = None;
    let mut bin: &[u8] = &[];
    while at + 8 <= data.len() {
        let (len, kind) = (u32at(at)?, &data[at + 4..at + 8]);
        let body = data.get(at + 8..at + 8 + len).ok_or("GLB: truncated chunk")?;
        if kind == b"JSON" {
            json = Some(serde_json::from_slice(body).map_err(|e| format!("GLB: bad JSON chunk: {e}"))?);
        } else if kind == b"BIN\0" {
            bin = body;
        }
        at += 8 + len;
    }
    let doc = json.ok_or("GLB: missing JSON chunk")?;
    let empty = vec![];
    let arr = |key: &str| doc.get(key).and_then(|v| v.as_array()).unwrap_or(&empty);
    let (accessors, views, meshes, nodes) = (arr("accessors"), arr("bufferViews"), arr("meshes"), arr("nodes"));
    // Read an accessor as rows of f64.
    let read = |idx: usize| -> Result<Vec<Vec<f64>>, String> {
        let a = accessors.get(idx).ok_or("GLB: accessor index out of range")?;
        let view = views.get(a["bufferView"].as_u64().ok_or("GLB: sparse accessors are not supported")? as usize).ok_or("GLB: bufferView out of range")?;
        if view.get("buffer").and_then(|b| b.as_u64()).unwrap_or(0) != 0 {
            return Err("GLB: external buffers are not supported".into());
        }
        let comps = match a["type"].as_str().unwrap_or("") {
            "SCALAR" => 1,
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" => 4,
            t => return Err(format!("GLB: unsupported accessor type {t}")),
        };
        let ctype = a["componentType"].as_u64().unwrap_or(0);
        let csize = match ctype {
            5120 | 5121 => 1,
            5122 | 5123 => 2,
            5125 | 5126 => 4,
            t => return Err(format!("GLB: unsupported component type {t}")),
        };
        let count = a["count"].as_u64().unwrap_or(0) as usize;
        let base = view.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize + a.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let stride = view.get("byteStride").and_then(|v| v.as_u64()).map(|s| s as usize).filter(|s| *s > 0).unwrap_or(comps * csize);
        let mut rows = Vec::with_capacity(count);
        for i in 0..count {
            let mut row = Vec::with_capacity(comps);
            for c in 0..comps {
                let o = base + i * stride + c * csize;
                let b = bin.get(o..o + csize).ok_or("GLB: accessor reads past the end of the buffer")?;
                row.push(match ctype {
                    5120 => b[0] as i8 as f64,
                    5121 => b[0] as f64,
                    5122 => i16::from_le_bytes([b[0], b[1]]) as f64,
                    5123 => u16::from_le_bytes([b[0], b[1]]) as f64,
                    5125 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
                    _ => f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
                });
            }
            rows.push(row);
        }
        Ok(rows)
    };
    let mut out: Vec<Imported> = Vec::new();
    // Walk the node tree, accumulating transforms.
    let mut stack: Vec<(usize, DMat4)> = Vec::new();
    let roots: Vec<usize> = match doc.get("scenes").and_then(|s| s.as_array()) {
        Some(scenes) if !scenes.is_empty() => {
            let si = doc.get("scene").and_then(|s| s.as_u64()).unwrap_or(0) as usize;
            scenes.get(si).and_then(|s| s.get("nodes")).and_then(|n| n.as_array()).map(|n| n.iter().filter_map(|v| v.as_u64().map(|u| u as usize)).collect()).unwrap_or_default()
        }
        _ => (0..nodes.len()).collect(),
    };
    for r in roots.into_iter().rev() {
        stack.push((r, DMat4::IDENTITY));
    }
    let mut visited = 0usize;
    while let Some((ni, parent)) = stack.pop() {
        visited += 1;
        if visited > 100_000 {
            return Err("GLB: node graph is too large or cyclic".into());
        }
        let Some(node) = nodes.get(ni) else { continue };
        let nums = |key: &str| -> Option<Vec<f64>> { node.get(key)?.as_array()?.iter().map(|v| v.as_f64()).collect() };
        let local = if let Some(m) = nums("matrix").filter(|m| m.len() == 16) {
            DMat4::from_cols_array(&m.try_into().unwrap())
        } else {
            let t = nums("translation").filter(|v| v.len() == 3).map(|v| DVec3::new(v[0], v[1], v[2])).unwrap_or(DVec3::ZERO);
            let r = nums("rotation").filter(|v| v.len() == 4).map(|v| DQuat::from_xyzw(v[0], v[1], v[2], v[3])).unwrap_or(DQuat::IDENTITY);
            let sc = nums("scale").filter(|v| v.len() == 3).map(|v| DVec3::new(v[0], v[1], v[2])).unwrap_or(DVec3::ONE);
            DMat4::from_scale_rotation_translation(sc, r, t)
        };
        let world = parent * local;
        if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
            for c in children.iter().rev().filter_map(|v| v.as_u64()) {
                stack.push((c as usize, world));
            }
        }
        let Some(mi) = node.get("mesh").and_then(|m| m.as_u64()) else { continue };
        let Some(mesh) = meshes.get(mi as usize) else { continue };
        let prims = mesh.get("primitives").and_then(|p| p.as_array()).unwrap_or(&empty);
        let node_name = node.get("name").or(mesh.get("name")).and_then(|n| n.as_str()).map(String::from);
        // One object per material, so every part keeps its own colour and look.
        let mut parts: Vec<(Option<u64>, Mesh, Vec<[f32; 2]>, bool, f64, Vec<[f32; 3]>, bool)> = Vec::new();
        for prim in prims {
            if prim.get("mode").and_then(|m| m.as_u64()).unwrap_or(4) != 4 {
                continue; // points, lines and strips carry no surface
            }
            let Some(pa) = prim.get("attributes").and_then(|a| a.get("POSITION")).and_then(|p| p.as_u64()) else { continue };
            let pos = read(pa as usize)?;
            let mat_id = prim.get("material").and_then(|m| m.as_u64());
            let slot = match parts.iter().position(|p| p.0 == mat_id) {
                Some(i) => i,
                None => {
                    parts.push((mat_id, Mesh::new(), Vec::new(), true, -1.0, Vec::new(), true));
                    parts.len() - 1
                }
            };
            let (_, m, uvs, uv_ok, smooth_deg, vcols, vc_ok) = &mut parts[slot];
            // Stored normals say which edges are shaded smooth: where two faces share an edge and agree on the normals at its ends.
            let nrm = match prim.get("attributes").and_then(|a| a.get("NORMAL")).and_then(|p| p.as_u64()) {
                Some(t) => Some(read(t as usize)?).filter(|t| t.len() == pos.len() && t.iter().all(|r| r.len() >= 3)),
                None => None,
            };
            let mut edges: std::collections::HashMap<([u64; 3], [u64; 3]), (V3, V3, V3)> = std::collections::HashMap::new();
            let tex = match prim.get("attributes").and_then(|a| a.get("TEXCOORD_0")).and_then(|p| p.as_u64()) {
                Some(t) => Some(read(t as usize)?).filter(|t| t.len() == pos.len() && t.iter().all(|r| r.len() >= 2)),
                None => None,
            };
            if tex.is_none() {
                *uv_ok = false;
            }
            // Vertex colours (COLOR_0, linear, floats or normalised integers).
            let vcol = match prim.get("attributes").and_then(|a| a.get("COLOR_0")).and_then(|p| p.as_u64()) {
                Some(t) => {
                    let scale = match accessors.get(t as usize).and_then(|a| a["componentType"].as_u64()) {
                        Some(5121) => 1.0 / 255.0,
                        Some(5123) => 1.0 / 65535.0,
                        _ => 1.0,
                    };
                    Some(read(t as usize)?).filter(|t| t.len() == pos.len() && t.iter().all(|r| r.len() >= 3)).map(|t| t.iter().map(|r| [(r[0] * scale) as f32, (r[1] * scale) as f32, (r[2] * scale) as f32]).collect::<Vec<_>>())
                }
                None => None,
            };
            if vcol.is_none() {
                *vc_ok = false;
            }
            let base = m.num_verts() as u32;
            for p in &pos {
                if p.len() < 3 {
                    return Err("GLB: POSITION must be VEC3".into());
                }
                m.positions.push(world.transform_point3(V3::new(p[0], p[1], p[2])));
            }
            let idx: Vec<u32> = match prim.get("indices").and_then(|i| i.as_u64()) {
                Some(ia) => read(ia as usize)?.iter().map(|r| r[0] as u32).collect(),
                None => (0..pos.len() as u32).collect(),
            };
            if idx.iter().any(|&i| i as usize >= pos.len()) {
                return Err("GLB: an index refers to a vertex that does not exist".into());
            }
            for t in idx.chunks_exact(3) {
                if t[0] != t[1] && t[1] != t[2] && t[0] != t[2] {
                    m.push_face(&[base + t[0], base + t[1], base + t[2]]);
                    if let Some(nr) = &nrm {
                        let pv = |i: u32| V3::new(pos[i as usize][0], pos[i as usize][1], pos[i as usize][2]);
                        let nv = |i: u32| V3::new(nr[i as usize][0], nr[i as usize][1], nr[i as usize][2]);
                        let key = |v: V3| [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()];
                        let fnm = (pv(t[1]) - pv(t[0])).cross(pv(t[2]) - pv(t[0])).normalize_or_zero();
                        for k in 0..3 {
                            let (i, j) = (t[k], t[(k + 1) % 3]);
                            // The neighbour runs this edge the other way round.
                            if let Some((of, oi, oj)) = edges.get(&(key(pv(j)), key(pv(i)))) {
                                if oi.dot(nv(j)) > 0.9995 && oj.dot(nv(i)) > 0.9995 {
                                    *smooth_deg = smooth_deg.max(of.dot(fnm).clamp(-1.0, 1.0).acos().to_degrees());
                                }
                            }
                            edges.insert((key(pv(i)), key(pv(j))), (fnm, nv(i), nv(j)));
                        }
                    }
                    if let Some(vc) = &vcol {
                        let (a, b, c) = (vc[t[0] as usize], vc[t[1] as usize], vc[t[2] as usize]);
                        vcols.push([(a[0] + b[0] + c[0]) / 3.0, (a[1] + b[1] + c[1]) / 3.0, (a[2] + b[2] + c[2]) / 3.0]);
                    }
                    if let Some(tx) = &tex {
                        for &i in t {
                            let r = &tx[i as usize];
                            // glTF puts the texture origin at the top left.
                            uvs.push([r[0] as f32, 1.0 - r[1] as f32]);
                        }
                    }
                }
            }
        }
        let many = parts.len() > 1;
        for (pi, (mat_id, mut m, uvs, uv_ok, smooth_deg, vcols, vc_ok)) in parts.into_iter().enumerate() {
            if world.determinant() < 0.0 {
                m.flip();
            }
            let faces = m.num_faces();
            crate::ops::weld(&mut m, 0.0);
            if uv_ok && world.determinant() >= 0.0 && m.num_faces() == faces && uvs.len() == faces * 3 {
                m.uvs = uvs;
            }
            let mj = mat_id.and_then(|i| arr("materials").get(i as usize));
            let mut look = mj.map(|mj| glb_look(&doc, mj, bin));
            // Vertex colours that actually vary become a small texture, one block per triangle: kiln keeps colour
            // per object, so this is how a vertex-painted model keeps its look. A texture in the file wins.
            let varied = vcols.iter().any(|c| (0..3).any(|k| (c[k] - vcols[0][k]).abs() > 0.02));
            if vc_ok && varied && vcols.len() == faces && m.num_faces() == faces && look.as_ref().map_or(true, |l| l.image.is_none()) {
                let factor: Vec<f32> = mj.and_then(|m| m["pbrMetallicRoughness"]["baseColorFactor"].as_array()).map(|c| c.iter().map(|v| v.as_f64().unwrap_or(1.0) as f32).collect()).unwrap_or_default();
                let side = (faces as f64).sqrt().ceil().max(1.0) as usize;
                let px = 4usize;
                let mut img = crate::render::Image { width: (side * px) as u32, height: (side * px) as u32, rgb: vec![0; side * px * side * px * 3] };
                let mut fuv = Vec::with_capacity(faces * 3);
                for (f, c) in vcols.iter().enumerate() {
                    let (row, col) = (f / side, f % side);
                    for y in 0..px {
                        for x in 0..px {
                            let o = ((row * px + y) * side * px + col * px + x) * 3;
                            for k in 0..3 {
                                img.rgb[o + k] = (linear_to_srgb(c[k] * factor.get(k).copied().unwrap_or(1.0)) * 255.0).round() as u8;
                            }
                        }
                    }
                    let uv = [(col as f32 + 0.5) / side as f32, 1.0 - (row as f32 + 0.5) / side as f32];
                    fuv.extend([uv; 3]);
                }
                if let Ok(png) = img.to_png() {
                    m.uvs = fuv;
                    let mut l = look.take().unwrap_or(Look { color: [1.0; 3], mat: crate::material::Material::default(), image: None });
                    l.color = [1.0; 3];
                    l.image = Some((png, true));
                    look = Some(l);
                }
            }
            let name = match (&node_name, many) {
                (Some(n), true) => Some(mj.and_then(|m| m.get("name")).and_then(|n| n.as_str()).map(String::from).unwrap_or_else(|| format!("{n}_{}", pi + 1))),
                (n, _) => n.clone(),
            };
            out.push(Imported { name, mesh: m, look, shade: if smooth_deg > 1.0 { Some((smooth_deg + 1.0).min(180.0)) } else { None } });
        }
    }
    Ok(out)
}

fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

/// Read a glTF material back into kiln's colour and material.
fn glb_look(doc: &serde_json::Value, mj: &serde_json::Value, bin: &[u8]) -> Look {
    let mut mat = crate::material::Material::default();
    let pbr = &mj["pbrMetallicRoughness"];
    let f = |v: &serde_json::Value, d: f32| v.as_f64().map(|x| x as f32).unwrap_or(d);
    let mut color = [0.8f32; 3];
    if let Some(c) = pbr["baseColorFactor"].as_array() {
        for k in 0..3 {
            color[k] = linear_to_srgb(f(&c[k.min(c.len() - 1)], 1.0));
        }
        if c.len() > 3 {
            mat.opacity = f(&c[3], 1.0);
        }
    } else {
        color = [1.0; 3];
    }
    mat.metallic = f(&pbr["metallicFactor"], 1.0);
    mat.roughness = f(&pbr["roughnessFactor"], 1.0);
    mat.double_sided = mj["doubleSided"].as_bool().unwrap_or(false);
    if let Some(e) = mj["emissiveFactor"].as_array().filter(|e| e.len() == 3) {
        let strength = f(&mj["extensions"]["KHR_materials_emissive_strength"]["emissiveStrength"], 1.0);
        let lin = [f(&e[0], 0.0), f(&e[1], 0.0), f(&e[2], 0.0)];
        let peak = lin.iter().cloned().fold(0.0f32, f32::max);
        if peak > 0.0 {
            // Below full strength the factor was scaled down; undo that so the hue survives.
            let k = if strength > 1.0 { 1.0 } else { peak };
            mat.emission = [linear_to_srgb(lin[0] / k), linear_to_srgb(lin[1] / k), linear_to_srgb(lin[2] / k)];
            mat.emission_strength = if strength > 1.0 { strength } else { k };
        }
    }
    match mj["alphaMode"].as_str() {
        Some("MASK") => mat.cutout = Some(f(&mj["alphaCutoff"], 0.5)),
        Some("BLEND") => {}
        _ => mat.opacity = 1.0,
    }
    let mut image = None;
    if let Some(ti) = pbr["baseColorTexture"]["index"].as_u64() {
        let src = doc["textures"][ti as usize]["source"].as_u64();
        let img = src.map(|s| &doc["images"][s as usize]);
        let view = img.and_then(|i| i["bufferView"].as_u64()).map(|v| &doc["bufferViews"][v as usize]);
        if let Some(v) = view {
            let (o, l) = (v["byteOffset"].as_u64().unwrap_or(0) as usize, v["byteLength"].as_u64().unwrap_or(0) as usize);
            if let Some(b) = bin.get(o..o + l) {
                image = Some((b.to_vec(), b.starts_with(b"\x89PNG")));
                // A white factor means the texture carries the colour untinted.
                mat.tint = color.iter().any(|c| *c < 0.99);
            }
        }
    }
    Look { color, mat, image }
}

/// Kiln colours are sRGB (hex colours look as written); glTF stores base colour as linear.
fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}
