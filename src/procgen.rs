//! Generators built on published procedural-modelling methods, so an agent gets a whole tree,
//! roof or facade from a few numbers and then refines it with the ordinary operations.
//!
//! - `tree`: space colonisation (Runions, Lane, Prusinkiewicz 2007) for the branch skeleton,
//!   the pipe model / da Vinci rule for branch radii, golden-angle leaf placement.
//! - `roof`: the standard roof forms over a rectangle (the straight-skeleton solution for that case).
//! - `facade`: a split grammar in the spirit of CGA shape (Mueller et al. 2006): wall into floors,
//!   floors into bays, bays into wall, opening, frame, sill, glass.
//!
//! Ideas only; no code from any other project.

use crate::handlers::{done, err, guard, rot_matrix};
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
    fn unit(&mut self) -> V3 {
        loop {
            let v = V3::new(self.range(-1.0, 1.0), self.range(-1.0, 1.0), self.range(-1.0, 1.0));
            let l = v.length();
            if l > 1e-3 && l <= 1.0 {
                return v / l;
            }
        }
    }
}

/// Apply the shared `rotate` and `at` parameters to a part, so every part of a generated set moves together.
fn place(a: &Args, m: &mut Mesh) -> Result<(), KilnError> {
    if let Some(r) = a.vec3("rotate")? {
        m.transform(&rot_matrix(r));
    }
    if let Some(t) = a.vec3("at")? {
        for p in &mut m.positions {
            *p += t;
        }
    }
    Ok(())
}

fn add_part(s: &mut Session, a: &Args, name: &str, mut m: Mesh, color: [f32; 3], shade: Option<f64>) -> Result<String, KilnError> {
    place(a, &mut m)?;
    let n = s.add(Some(name), "part", m, Some(color), a.bool_or("replace", false)?)?;
    if let Some(i) = s.scene.index(&n) {
        s.scene.objects[i].1.shade = shade;
    }
    Ok(n)
}

/// Tone map: a small texture whose u runs from dark to light and whose v runs from colour `ca` to colour `cb`
/// with a fairly crisp border. Corners carry (tone, mix) as UVs, so one closed object gets shading gradients
/// and patches of a second colour without a single extra triangle. Works in any engine: it is a plain texture.
fn tone_map(s: &mut Session, name: &str, ca: [f32; 3], cb: [f32; 3]) -> bool {
    let Some(ix) = s.scene.index(name) else { return false };
    let n = 32usize;
    let mut img = crate::render::Image { width: n as u32, height: n as u32, rgb: vec![0; n * n * 3] };
    for y in 0..n {
        // Image rows run top to bottom, v runs bottom to top.
        let v = 1.0 - (y as f32 + 0.5) / n as f32;
        let k = ((v - 0.4) / 0.2).clamp(0.0, 1.0);
        let k = k * k * (3.0 - 2.0 * k);
        for x in 0..n {
            let mult = tone_mult((x as f32 + 0.5) / n as f32);
            for c in 0..3 {
                img.rgb[(y * n + x) * 3 + c] = (((ca[c] * (1.0 - k) + cb[c] * k) * mult).clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
    }
    let dir = s.base_dir.join("kiln_textures");
    let file = dir.join(format!("{name}_tones.png"));
    let Ok(png) = img.to_png() else { return false };
    if std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, &png)).is_err() {
        return false;
    }
    match crate::material::Texture::load(&file) {
        Ok(t) => {
            s.scene.objects[ix].1.mat.texture = Some(std::sync::Arc::new(t));
            true
        }
        Err(_) => false,
    }
}

/// Brightness at tone `u`: 0 is a deep shadow (crack insides), TONE_BASE is the plain colour, 1 a highlight.
fn tone_mult(u: f32) -> f32 {
    0.35 + 0.85 * u
}
const TONE_BASE: f64 = 0.765;

fn no_anchor(a: &Args) -> Result<(), KilnError> {
    if a.has("anchor") && !matches!(a.str("anchor")?, Some("bottom") | Some("origin")) {
        return Err(err("E_PARAM", format!("{}: only anchor \"bottom\" fits here (it is what you get anyway): the base sits at z = 0 and 'at' moves it", a.op)));
    }
    Ok(())
}

fn box_mesh(lo: V3, hi: V3) -> Mesh {
    let (a, b) = (lo.min(hi), lo.max(hi));
    let p = vec![
        V3::new(a.x, a.y, a.z), V3::new(b.x, a.y, a.z), V3::new(b.x, b.y, a.z), V3::new(a.x, b.y, a.z),
        V3::new(a.x, a.y, b.z), V3::new(b.x, a.y, b.z), V3::new(b.x, b.y, b.z), V3::new(a.x, b.y, b.z),
    ];
    Mesh::from_faces(p, &[[0u32, 3, 2, 1], [4, 5, 6, 7], [0, 1, 5, 4], [1, 2, 6, 5], [2, 3, 7, 6], [3, 0, 4, 7]])
}

// ------------------------------------------------------------------ tree

struct Node {
    p: V3,
    parent: usize,
    r: f64,
    kids: Vec<usize>,
}

pub fn op_tree(s: &mut Session, a: &Args) -> R {
    no_anchor(a)?;
    let name = a.str("name")?.unwrap_or("tree").to_string();
    let h = a.pos("height", 4.0)?;
    let mut rng = Rng((a.int_or("seed", 1)? as u64).wrapping_mul(0x9E3779B97F4A7C15) + 0xABCDEF);
    if a.str("foliage")? == Some("tiers") {
        // Low-poly conifer: stacked star-shaped cones whose rim points droop, each turned differently, on a short trunk.
        let tiers = a.int_or("tiers", 4)?.clamp(1, 12) as usize;
        let pts = a.int_or("points", 6)?.clamp(3, 16) as usize;
        let width = a.pos("width", h * 0.27)?;
        let trunk_h = a.num_or("trunk_height", h * 0.17)?.clamp(0.0, h * 0.8);
        let trunk_r = a.pos("trunk_radius", h * 0.04)?;
        let droop = a.num_or("droop", 0.14)?.clamp(0.0, 1.0);
        let notch = a.num_or("notch", 0.2)?.clamp(0.0, 0.8);
        let bulge = a.num_or("bulge", 0.0)?.clamp(0.0, 1.0);
        let tier_widths: Vec<f64> = a.get("tier_widths").and_then(|v| v.as_array()).map(|l| l.iter().filter_map(|x| x.as_f64()).filter(|x| *x > 0.0).collect()).unwrap_or_default();
        let (mut leaves, mut light) = (Mesh::new(), Mesh::new());
        let two_tone = a.bool_or("two_tone", true)?;
        let span = h - trunk_h;
        let step = span / (tiers as f64 + 0.55);
        for i in 0..tiers {
            let f = if tiers == 1 { 0.0 } else { i as f64 / (tiers - 1) as f64 };
            let r = match tier_widths.get(i) {
                Some(w) => *w,
                None => width * (1.0 - 0.52 * f) * rng.range(0.93, 1.07),
            };
            let zb = trunk_h + step * i as f64;
            let zt = if i + 1 == tiers { h } else { zb + step * 1.7 };
            let turn = rng.range(0.0, 6.283);
            let b = leaves.positions.len() as u32;
            leaves.add_vert(V3::new(0.0, 0.0, zt));
            leaves.add_vert(V3::new(0.0, 0.0, zb + r * 0.12));
            let n = 2 * pts as u32;
            for k in 0..n {
                let ang = turn + k as f64 * std::f64::consts::TAU / n as f64;
                let tip = k % 2 == 0;
                let rr = if tip { r * rng.range(0.9, 1.08) } else { r * (1.0 - notch) };
                let z = if tip { zb - r * droop * rng.range(0.8, 1.15) } else { zb + r * 0.1 };
                leaves.add_vert(V3::new(rr * ang.cos(), rr * ang.sin(), z));
            }
            for k in 0..n {
                let (p, q) = (b + 2 + k, b + 2 + (k + 1) % n);
                leaves.push_face(&[b + 1, q, p]);
                // Some facets in a second green: the faceted look without relying on lighting.
                let pale = two_tone && rng.range(0.0, 1.0) < 0.42;
                let (pp, qq, top) = (leaves.positions[p as usize], leaves.positions[q as usize], leaves.positions[b as usize]);
                // `bulge` swells each tier with a ring a third of the way up, so the cone sides curve outward.
                let mid = |v: V3| {
                    let m = v + (top - v) * 0.36;
                    V3::new(m.x * (1.0 + bulge * 0.45), m.y * (1.0 + bulge * 0.45), m.z)
                };
                let tris: Vec<[V3; 3]> = if bulge > 0.0 { vec![[mid(pp), pp, qq], [mid(pp), qq, mid(qq)], [top, mid(pp), mid(qq)]] } else { vec![[top, pp, qq]] };
                let dst = if pale { &mut light } else { &mut leaves };
                for t in tris {
                    let lb = dst.positions.len() as u32;
                    for v in t {
                        dst.add_vert(v);
                    }
                    dst.push_face(&[lb, lb + 1, lb + 2]);
                }
            }
        }
        let mut names = Vec::new();
        if trunk_h > 0.0 {
            let mut t = prim::frustum(trunk_r * 1.25, trunk_r, trunk_h + step * 0.3, 5, true);
            let lo = t.bbox().map_or(0.0, |b| b.0.z);
            for p in &mut t.positions {
                p.z -= lo;
            }
            names.push(add_part(s, a, &name, t, a.color("color")?.unwrap_or([0.33, 0.22, 0.14]), None)?);
        }
        crate::ops::weld(&mut leaves, 1e-9);
        crate::ops::weld(&mut light, 1e-9);
        let tris = leaves.num_triangles() + light.num_triangles();
        let ln = if names.is_empty() { name.clone() } else { format!("{name}_leaves") };
        let lc = a.color("leaf_color")?.unwrap_or([0.2, 0.38, 0.2]);
        let made_l = add_part(s, a, &ln, leaves, lc, None)?;
        if two_tone {
            // Both tones are open on their own and close each other: draw them two-sided.
            if let Some(i) = s.scene.index(&made_l) {
                s.scene.objects[i].1.mat.double_sided = true;
            }
            let l2 = add_part(s, a, &format!("{name}_leaves_2"), light, [(lc[0] * 1.5 + 0.12).min(1.0), (lc[1] * 1.2 + 0.05).min(1.0), lc[2] * 0.9], None)?;
            if let Some(i) = s.scene.index(&l2) {
                s.scene.objects[i].1.mat.double_sided = true;
            }
            names.push(l2);
        }
        names.push(made_l);
        let first = names[0].clone();
        let total: usize = names.iter().filter_map(|n| s.scene.index(n)).map(|i| s.scene.objects[i].1.mesh.num_triangles()).sum();
        return done(s, a, &first, json!({"parts": names, "foliage_triangles": tris, "triangles_whole_tree": total, "note": "`result` below describes the trunk only; the whole tree is `triangles_whole_tree`",
            "next": "flat shaded on purpose. `tiers`, `points` (star points per tier), `width`, `droop` (how far the rim points hang), `notch` (how deep the rim is cut between points), `bulge` (fat rounded tiers) and `tier_widths` (a radius per tier, bottom to top, read off the picture) set the look; another `seed` turns and varies the tiers. A second green on some faces: `color` with `faces` and `as`"}));
    }
    // Crown volumes: ellipsoids the branches grow into.
    let mut crowns: Vec<(V3, V3)> = vec![];
    if let Some(v) = a.get("crown") {
        let bad = || err("E_PARAM", "tree: 'crown' is a list of ellipsoids like [{\"center\":[0,0,3],\"size\":[1.5,1.5,1.2]}], size being the three radii");
        for e in v.as_array().ok_or_else(bad)? {
            let g = |k: &str| -> Option<V3> {
                let l = e.get(k)?.as_array()?;
                Some(V3::new(l.first()?.as_f64()?, l.get(1)?.as_f64()?, l.get(2)?.as_f64()?))
            };
            let (c, sz) = (g("center").ok_or_else(bad)?, g("size").ok_or_else(bad)?);
            if sz.min_element() <= 0.0 {
                return Err(bad());
            }
            crowns.push((c, sz));
        }
        if crowns.is_empty() {
            return Err(bad());
        }
    }
    if let Some(v) = a.get("crown_from") {
        let names: Vec<String> = match v {
            Value::String(n) => vec![n.clone()],
            Value::Array(l) => l.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
            _ => vec![],
        };
        for pat in names {
            let mut hit = false;
            for (n, o) in &s.scene.objects {
                let m = match pat.strip_suffix('*') {
                    Some(pre) => n.starts_with(pre),
                    None => *n == pat,
                };
                if m {
                    if let Some((lo, hi)) = o.mesh.bbox() {
                        crowns.push(((lo + hi) * 0.5, ((hi - lo) * 0.5).max(V3::splat(1e-6))));
                        hit = true;
                    }
                }
            }
            if !hit {
                return Err(err("E_NOT_FOUND", format!("tree: 'crown_from' matches no object: '{pat}'")));
            }
        }
    }
    let custom = !crowns.is_empty();
    // Cartoon trees carry their foliage as a few big rounded clumps, not as leaves.
    let clumpy = match a.str("foliage")? {
        None | Some("leaves") => false,
        Some("clumps") => true,
        Some(o) => return Err(err("E_PARAM", format!("tree: 'foliage' is \"leaves\" or \"clumps\", got \"{o}\""))),
    };
    if !custom {
        let spread = a.pos("spread", h * if clumpy { 1.0 } else { 0.75 })?;
        crowns.push((V3::new(0.0, 0.0, h * 0.68), V3::new(spread * 0.5, spread * 0.5, h * if clumpy { 0.3 } else { 0.32 })));
    } else if a.has("spread") {
        return Err(err("E_PARAM", "tree: give either 'spread' or crown volumes ('crown' / 'crown_from'), not both"));
    }
    let top = crowns.iter().map(|c| c.0.z + c.1.z).fold(f64::MIN, f64::max);
    let bottom = crowns.iter().map(|c| c.0.z - c.1.z * 0.7).fold(f64::MAX, f64::min);
    let h = if custom { top.max(1e-3) } else { h };
    let trunk_h = a.pos("trunk_height", bottom.max(h * 0.12))?;
    // Stylised: the chunky, hand-made look of game and concept art. Fewer, fatter, more crooked branches
    // fused into one smooth skin, and a small number of big leaves.
    let sty = match a.str("style")? {
        None if clumpy => true,
        None | Some("realistic") => false,
        Some("stylised") | Some("stylized") => true,
        Some(o) => return Err(err("E_PARAM", format!("tree: 'style' is \"realistic\" or \"stylised\", got \"{o}\""))),
    };
    let step = h / a.int_or("resolution", if sty { 24 } else { 34 })?.clamp(10, 90) as f64;
    let twigs = a.int_or("twigs", if clumpy { 12 } else if sty { 60 } else { 260 })?.clamp(10, 3000) as usize;
    let trunk_r = a.pos("trunk_radius", h * if clumpy { 0.09 } else if sty { 0.085 } else { 0.045 })?;
    let gnarl = a.num_or("gnarl", if clumpy { 0.2 } else if sty { 0.6 } else { 0.25 })?.clamp(0.0, 1.5);
    let lift = a.num_or("lift", 0.1)?.clamp(-1.0, 1.0);
    let seg = a.int_or("segments", 10)?.clamp(4, 24);
    let leaves = a.int_or("leaves", if clumpy { 0 } else if sty { 150 } else { 320 })?.min(6000) as usize;
    let leaf_size = a.pos("leaf_size", h * if sty { 0.2 } else { 0.07 })?;
    let root_count = a.int_or("roots", 5)?.min(12);
    guard("tree", twigs * 40 + leaves * 10)?;

    // Attraction points fill the crown volumes, more in bigger ones.
    let vols: Vec<f64> = crowns.iter().map(|c| c.1.x * c.1.y * c.1.z).collect();
    let vt: f64 = vols.iter().sum();
    let mut pts: Vec<V3> = Vec::with_capacity(twigs);
    while pts.len() < twigs {
        let mut pick = rng.range(0.0, vt);
        let mut ci = 0;
        for (i, v) in vols.iter().enumerate() {
            ci = i;
            if pick < *v {
                break;
            }
            pick -= v;
        }
        // Bias toward the shell: leaves live near the outside of a crown.
        let u = rng.unit() * rng.next().powf(0.35);
        pts.push(crowns[ci].0 + u * crowns[ci].1);
    }
    // Trunk: from the ground toward the middle of the crown, wandering a little.
    let centre = crowns.iter().zip(&vols).fold(V3::ZERO, |acc, (c, v)| acc + c.0 * *v) / vt;
    let lean = if clumpy { 0.25 } else { 0.6 };
    let target = V3::new(centre.x * lean, centre.y * lean, trunk_h);
    let mut nodes: Vec<Node> = vec![Node { p: V3::ZERO, parent: usize::MAX, r: 0.0, kids: vec![] }];
    let tn = ((trunk_h / step).ceil() as usize).max(2);
    let (wx, wy) = (rng.range(-1.0, 1.0), rng.range(-1.0, 1.0));
    for i in 1..=tn {
        let t = i as f64 / tn as f64;
        let wob = (t * std::f64::consts::PI).sin() * gnarl * trunk_r * 1.5;
        let p = V3::new(target.x * t * t + wx * wob * (t * 5.0).sin(), target.y * t * t + wy * wob * (t * 4.0).cos(), trunk_h * t);
        let parent = nodes.len() - 1;
        nodes.push(Node { p, parent, r: 0.0, kids: vec![] });
        nodes[parent].kids.push(parent + 1);
    }
    // A cartoon tree forks: one limb from the trunk top out and up into each crown mass that sits to a side,
    // so the fork shows below the leaves. Without this every point pulls the top node the same way and the
    // trunk just carries on as one pole into the crown.
    if clumpy && crowns.len() >= 2 {
        let top = nodes.len() - 1;
        let tp = nodes[top].p;
        let mut order: Vec<usize> = (0..crowns.len()).collect();
        order.sort_by(|x, y| vols[*y].partial_cmp(&vols[*x]).unwrap_or(std::cmp::Ordering::Equal));
        let mut dirs: Vec<V3> = Vec::new();
        for ci in order {
            let aim = crowns[ci].0 - V3::Z * crowns[ci].1.z * 0.35;
            let off = aim - tp;
            let flat = V3::new(off.x, off.y, 0.0);
            if dirs.len() >= 4 || off.z < step || flat.length() < h * 0.12 || dirs.iter().any(|d| d.dot(flat.normalize()) > 0.8) {
                continue;
            }
            dirs.push(flat.normalize());
            let n = ((off.length() / step).ceil() as usize).max(2);
            let mut parent = top;
            for k in 1..=n {
                let t = k as f64 / n as f64;
                // Out first, then up: the limb leaves the trunk at a wide angle and curves into the leaves.
                let p = tp + flat * t.powf(0.75) + V3::Z * off.z * t.powf(1.35);
                let id = nodes.len();
                nodes.push(Node { p, parent, r: 0.0, kids: vec![] });
                nodes[parent].kids.push(id);
                parent = id;
            }
        }
    }
    // Space colonisation: each point pulls its nearest node; pulled nodes grow one step; reached points die.
    let kill = step * 2.0;
    let reach = a.pos("reach", h)?;
    for _ in 0..400 {
        if pts.is_empty() || nodes.len() > 9000 {
            break;
        }
        let mut pull: Vec<(V3, u32)> = vec![(V3::ZERO, 0); nodes.len()];
        for p in &pts {
            let mut best = (f64::MAX, 0usize);
            for (i, n) in nodes.iter().enumerate() {
                let d = (n.p - *p).length_squared();
                if d < best.0 {
                    best = (d, i);
                }
            }
            if best.0 <= reach * reach {
                pull[best.1].0 += (*p - nodes[best.1].p).normalize_or_zero();
                pull[best.1].1 += 1;
            }
        }
        let mut grew = false;
        let count = nodes.len();
        for i in 0..count {
            if pull[i].1 == 0 {
                continue;
            }
            let dir = (pull[i].0.normalize_or_zero() + V3::Z * lift + rng.unit() * gnarl * 0.35).normalize_or_zero();
            if dir == V3::ZERO {
                continue;
            }
            let np = nodes[i].p + dir * step;
            // Two points pulling the same node the same way must not stack branches on each other.
            if nodes[i].kids.iter().any(|k| (nodes[*k].p - np).length() < step * 0.35) || np.z < step * 0.5 {
                continue;
            }
            let k = nodes.len();
            nodes.push(Node { p: np, parent: i, r: 0.0, kids: vec![] });
            nodes[i].kids.push(k);
            grew = true;
        }
        let before = pts.len();
        let fresh = &nodes[count..];
        pts.retain(|p| !fresh.iter().any(|n| (n.p - *p).length_squared() < kill * kill));
        if !grew || (pts.len() == before && fresh.is_empty()) {
            break;
        }
    }
    if nodes.len() < tn + 3 {
        return Err(err("E_NO_OP", "tree: the branches could not reach the crown volumes").hint("put the crown above and near the trunk top, or raise 'reach'"));
    }
    // Pipe model: a branch's cross-section is the sum of its children's (exponent about 2.4).
    let ex = a.num_or("taper", if clumpy { 2.7 } else if sty { 1.9 } else { 2.4 })?.clamp(1.6, 3.5);
    for i in (0..nodes.len()).rev() {
        if nodes[i].kids.is_empty() {
            nodes[i].r = 1.0;
        } else {
            let sum: f64 = nodes[i].kids.iter().map(|k| nodes[*k].r.powf(ex)).sum();
            nodes[i].r = sum.powf(1.0 / ex);
        }
    }
    let scale = trunk_r / nodes[0].r;
    let twig_r = (scale).max(h * if sty { 0.012 } else { 0.0022 });
    for n in &mut nodes {
        n.r = (n.r * scale).max(twig_r);
    }
    // Flare at the base.
    let fz = h * 0.1;
    for n in &mut nodes {
        if n.p.z < fz && n.parent == usize::MAX || (n.p.z < fz && n.p.length() < fz * 1.5 && n.r > trunk_r * 0.6) {
            n.r *= 1.0 + 0.55 * (1.0 - n.p.z / fz).powi(2);
        }
    }
    // Chains: follow the thickest child; every other child starts its own tube inside the parent.
    let mut wood = Mesh::new();
    let mut starts: Vec<(usize, usize)> = vec![(usize::MAX, 0)];
    let mut tubes = 0;
    while let Some((from, first)) = starts.pop() {
        let mut path = vec![];
        let mut radii = vec![];
        if from != usize::MAX {
            path.push(nodes[from].p);
            radii.push(nodes[first].r);
        }
        let mut cur = first;
        loop {
            path.push(nodes[cur].p);
            radii.push(nodes[cur].r);
            let kids = &nodes[cur].kids;
            if kids.is_empty() {
                break;
            }
            let main = *kids.iter().max_by(|x, y| nodes[**x].r.total_cmp(&nodes[**y].r)).unwrap();
            for k in kids {
                if *k != main {
                    starts.push((cur, *k));
                }
            }
            cur = main;
        }
        // Relax kinks: a tube that turns sharply within its own radius folds through itself.
        for _ in 0..2 {
            let old = path.clone();
            for i in 1..old.len().saturating_sub(1) {
                path[i] = old[i] * 0.5 + (old[i - 1] + old[i + 1]) * 0.25;
            }
        }
        // Twigs end in a point.
        if let Some(l) = radii.last_mut() {
            *l *= 0.35;
        }
        // Drop points on nearly straight runs to save triangles.
        let mut keep = vec![true; path.len()];
        let mut last = 0;
        for i in 1..path.len().saturating_sub(1) {
            let (d0, d1) = ((path[i] - path[last]).normalize_or_zero(), (path[i + 1] - path[i]).normalize_or_zero());
            if d0.dot(d1) > 0.985 && (path[i] - path[last]).length() < step * 3.5 {
                keep[i] = false;
            } else {
                last = i;
            }
        }
        let path: Vec<V3> = path.into_iter().zip(&keep).filter(|x| *x.1).map(|x| x.0).collect();
        let radii: Vec<f64> = radii.into_iter().zip(&keep).filter(|x| *x.1).map(|x| x.0).collect();
        if path.len() < 2 {
            continue;
        }
        let rmax = radii.iter().cloned().fold(0.0, f64::max);
        let sg = if rmax > trunk_r * 0.45 { seg } else if rmax > trunk_r * 0.15 { (seg * 2 / 3).max(5) } else if rmax > twig_r * 1.6 { 5 } else { 4 };
        wood.append(&prim::tube(&path, &radii, sg, false, true));
        tubes += 1;
    }
    for i in 0..root_count {
        let ang = (i as f64 + rng.range(-0.3, 0.3)) / root_count as f64 * std::f64::consts::TAU;
        let d = V3::new(ang.cos(), ang.sin(), 0.0);
        let len = trunk_r * rng.range(2.4, 3.6);
        // Roots leave the trunk above the ground, arch down and run out along it.
        let side = V3::new(-d.y, d.x, 0.0) * rng.range(-0.5, 0.5);
        let path = [V3::new(0.0, 0.0, fz * 1.6), d * trunk_r * 0.8 + V3::Z * fz * 1.0, d * trunk_r * 1.5 + V3::Z * fz * 0.45, (d + side * 0.4) * len * 0.72 + V3::Z * trunk_r * 0.3, (d + side) * len + V3::Z * trunk_r * 0.1];
        wood.append(&prim::tube(&path, &[trunk_r * 0.6, trunk_r * 0.6, trunk_r * 0.48, trunk_r * 0.3, trunk_r * 0.1], (seg * 2 / 3).max(6), false, true));
    }
    let mut fused = false;
    if a.bool_or("fuse", sty)? {
        // One skin: joints between trunk, branches and roots are rounded and hidden faces removed.
        let res = a.int_or("skin_resolution", 130)?.clamp(40, 260) as usize;
        let mut one = crate::remesh::voxel_remesh(&wood, res, 2);
        // Cut flat at the ground: a leaning trunk dips its base ring under it.
        if one.bbox().is_some_and(|b| b.0.z < -1e-6) {
            if let Ok(t) = crate::boolean::trim(&one, V3::ZERO, V3::Z) {
                if t.num_faces() > 0 {
                    one = crate::ops::triangulated(&t);
                }
            }
        }
        let budget = a.int_or("max_triangles", if clumpy { 500 } else { 3000 })? as usize;
        if budget >= 200 && one.num_triangles() > budget {
            // Decimation now and then folds two triangles onto the same three corners: drop both, which
            // leaves the surface around them closed, then tidy up.
            let mut d = crate::ops::decimate(&one, budget);
            let mut seen: std::collections::HashMap<[u32; 3], usize> = std::collections::HashMap::new();
            for f in 0..d.num_faces() {
                let fv = d.face(f);
                if fv.len() == 3 {
                    let mut k = [fv[0], fv[1], fv[2]];
                    k.sort();
                    *seen.entry(k).or_default() += 1;
                }
            }
            let twice: std::collections::HashSet<[u32; 3]> = seen.into_iter().filter(|(_, n)| *n > 1).map(|(k, _)| k).collect();
            if !twice.is_empty() {
                let faces: Vec<[u32; 3]> = (0..d.num_faces()).map(|f| {
                    let fv = d.face(f);
                    let mut k = [fv[0], fv[1], *fv.get(2).unwrap_or(&fv[0])];
                    k.sort();
                    k
                }).collect();
                d.retain_faces(|f| !twice.contains(&faces[f]));
            }
            crate::ops::cleanup(&mut d, 1e-16);
            one = d;
        }
        if one.num_faces() > 0 {
            wood = one;
            fused = true;
        }
    }
    // Leaves on the thin ends, turned by the golden angle from one to the next.
    let mut leaf_mesh = Mesh::new();
    let ends: Vec<usize> = (0..nodes.len()).filter(|i| nodes[*i].parent != usize::MAX && nodes[*i].r <= twig_r * 1.9).collect();
    if leaves > 0 && !ends.is_empty() {
        let droop = a.num_or("leaf_droop", 0.3)?.clamp(-1.0, 2.0);
        for k in 0..leaves {
            let n = &nodes[ends[(rng.next() * ends.len() as f64) as usize % ends.len()]];
            let axis = (n.p - nodes[n.parent].p).normalize_or_zero();
            let hx = if axis.z.abs() < 0.9 { axis.cross(V3::Z).normalize() } else { V3::X };
            let hy = axis.cross(hx);
            let ang = k as f64 * 2.399963;
            let out = hx * ang.cos() + hy * ang.sin();
            let dir = (out * 0.85 + axis * 0.45 - V3::Z * droop * 0.5).normalize_or_zero();
            let len = leaf_size * rng.range(0.7, 1.15);
            let base = n.p - axis * step * rng.next();
            let path = [base, base + dir * len * 0.35 + V3::Z * len * 0.05, base + dir * len * 0.7 + V3::Z * len * 0.03, base + dir * len - V3::Z * len * droop * 0.15];
            let wide = dir.cross(V3::Z);
            let wide = if wide.length() > 0.1 { wide.normalize() } else { hx };
            let lw = if sty { 0.34 } else { 0.2 };
            // One creased, single-layer card per leaf (8 triangles, drawn from both sides).
            let up = wide.cross(dir).normalize_or_zero();
            let b = leaf_mesh.positions.len() as u32;
            let (w1, w2) = (len * lw, len * lw * 0.8);
            for q in [path[0], path[1] + up * w1 * 0.25, path[1] - wide * w1, path[1] + wide * w1, path[2] + up * w2 * 0.25, path[2] - wide * w2, path[2] + wide * w2, path[3]] {
                leaf_mesh.add_vert(q);
            }
            for f in [[0u32, 2, 1], [0, 1, 3]] {
                leaf_mesh.push_face(&[b + f[0], b + f[1], b + f[2]]);
            }
            leaf_mesh.push_face(&[b + 2, b + 5, b + 4, b + 1]);
            leaf_mesh.push_face(&[b + 1, b + 4, b + 6, b + 3]);
            for f in [[5u32, 7, 4], [4, 7, 6]] {
                leaf_mesh.push_face(&[b + f[0], b + f[1], b + f[2]]);
            }
        }
    }
    let wood_color = a.color("color")?.unwrap_or([0.36, 0.25, 0.16]);
    let leaf_color = a.color("leaf_color")?.unwrap_or(if clumpy { [0.38, 0.62, 0.22] } else { [0.3, 0.5, 0.2] });
    // Clumps: big squashed balls of clearly different sizes filling each crown volume, smaller ones round
    // their outer rims for the scalloped edge. Upper clumps are lighter than lower ones.
    let (mut clump_hi, mut clump_lo) = (Mesh::new(), Mesh::new());
    let lumpy = if clumpy { a.num_or("lumpy", 0.6)?.clamp(0.0, 1.0) } else { 0.0 };
    let mut clump_count = 0;
    if clumpy {
        let total = a.int_or("clumps", 12)?.clamp(1, 60) as usize;
        let vols: Vec<f64> = crowns.iter().map(|c| c.1.x * c.1.y * c.1.z).collect();
        // Light green above, dark below, judged over the whole crown so the tones read as light from above.
        let (zl, zh) = crowns.iter().fold((f64::MAX, f64::MIN), |m, c| (m.0.min(c.0.z - c.1.z), m.1.max(c.0.z + c.1.z)));
        let tone_z = zl + (zh - zl) * 0.42;
        let tones = a.bool_or("tones", true)?;
        // Lumpy: every clump is a cluster of leaves, not a smooth ball. Each vertex is pushed in or out at
        // random and some poke out as tufts, and the small clumps become more, smaller faceted clusters
        // that cost about the same triangles in total.
        let vt: f64 = vols.iter().sum::<f64>().max(1e-12);
        // A dark inner mass behind them all: whatever the crown volumes leave open shows dark leaves, not sky,
        // and a crown drawn only from the front still gets depth.
        if crowns.len() >= 3 && a.bool_or("core", true)? {
            let (lo, hi) = crowns.iter().fold((V3::splat(f64::MAX), V3::splat(f64::MIN)), |m, c| (m.0.min(c.0 - c.1), m.1.max(c.0 + c.1)));
            let (cc, mut half) = ((lo + hi) * 0.5, (hi - lo) * 0.5 * 0.56);
            half.y = half.y.max(half.x * 0.5);
            // Sit in the upper part of the crown: the underside stays open, so the fork and limbs show from below.
            half.z *= 0.8;
            let cc = cc + V3::Z * half.z * 0.45;
            let mut b = prim::icosphere(1.0, 1);
            for p in &mut b.positions {
                *p = V3::new(p.x * half.x, p.y * half.y, p.z * half.z) + cc;
            }
            if tones {
                b.uvs = vec![[0.3, 0.04]; b.corners.len()];
                clump_hi.append(&b);
            } else {
                clump_lo.append(&b);
            }
            clump_count += 1;
        }
        for (ci, (c, sz)) in crowns.iter().enumerate() {
            // One mass per crown volume: the ellipsoid itself, a little lumpy, so the crown has no holes.
            // Smaller clumps then ride on its upper and outer surface and scallop the outline.
            // Lumpy small clumps are 20-triangle clusters instead of 42-triangle balls: twice as many, smaller.
            let mult = if lumpy > 0.0 { 1.5 } else { 1.0 };
            let n = ((total as f64 * mult * vols[ci] / vt).round() as usize).max(2);
            let small = (sz.min_element() + (sz.x + sz.y + sz.z - sz.min_element() - sz.max_element())) * 0.5;
            let mut put = |centre: V3, rad: V3, sub: u32, rng: &mut Rng| {
                // Small clumps are a 7 x 4 ball: 42 triangles and a rounder outline than a bare icosahedron.
                let mut b = if sub == 0 {
                    if lumpy > 0.0 {
                        prim::icosphere(1.0, 0)
                    } else { prim::uv_sphere(1.0, 7, 4) }
                } else {
                    prim::icosphere(1.0, sub)
                };
                if lumpy > 0.0 {
                    for p in &mut b.positions {
                        let mut k = 1.0 + rng.range(-0.22, 0.22) * lumpy;
                        if rng.range(0.0, 1.0) < 0.28 {
                            k += 0.3 * lumpy;
                        }
                        *p = *p * k;
                    }
                }
                let turn = rng.range(0.0, 6.283);
                let (cs, sn) = (turn.cos(), turn.sin());
                if tones {
                    // Light from above: each clump is pale on top and dark underneath, clumps high in the crown are
                    // paler than low ones, and about a third of them take the sunlit second green.
                    let lift = ((centre.z - zl) / (zh - zl).max(1e-9) - 0.5) * 0.22 + rng.range(-0.04, 0.04);
                    let sunlit = if sub == 0 && rng.range(0.0, 1.0) < 0.36 { 0.96 } else { 0.04 };
                    b.uvs = b.corners.iter().map(|&v| [(TONE_BASE - 0.02 + lift + 0.2 * b.positions[v as usize].z).clamp(0.04, 0.97) as f32, sunlit]).collect();
                }
                for p in &mut b.positions {
                    let q = V3::new(p.x * cs - p.y * sn, p.x * sn + p.y * cs, p.z);
                    *p = V3::new(q.x * rad.x, q.y * rad.y, q.z * rad.z) + centre;
                }
                if tones || centre.z >= tone_z { clump_hi.append(&b) } else { clump_lo.append(&b) }
                clump_count += 1;
            };
            put(*c, *sz * 0.86, 1, &mut rng);
            for k in 0..n {
                // Golden-spiral directions from the top down to a little below the widest ring.
                let zc = 0.92 - 1.2 * (k as f64 + 0.5) / n as f64;
                let ring = (1.0 - zc * zc).max(0.0).sqrt();
                let ang = k as f64 * 2.399963 + rng.range(-0.3, 0.3) + ci as f64;
                let dir = V3::new(ring * ang.cos(), ring * ang.sin(), zc);
                let r = small * rng.range(0.42, 0.62) * if lumpy > 0.0 { 0.8 } else { 1.0 };
                // Sticking out of the mass by about a third of its own size.
                let centre = *c + V3::new(dir.x * sz.x, dir.y * sz.y, dir.z * sz.z) * 0.86 - dir * r * 0.3;
                put(centre, V3::new(r, r, r * rng.range(0.72, 0.9)), 0, &mut rng);
            }
        }
    }
    let made = add_part(s, a, &name, wood, wood_color, Some(50.0))?;
    let mut extra = json!({
        "branches": tubes,
        "style": if sty { "stylised" } else { "realistic" },
        "one_skin": fused,
        "twig_ends": ends.len(),
        "method": "space colonisation skeleton, pipe-model radii, golden-angle leaves",
        "crown": crowns.iter().map(|c| json!({"center": [r3(c.0.x), r3(c.0.y), r3(c.0.z)], "size": [r3(c.1.x), r3(c.1.y), r3(c.1.z)]})).collect::<Vec<_>>(),
    });
    if !leaf_mesh.positions.is_empty() {
        let ln = add_part(s, a, &format!("{name}_leaves"), leaf_mesh, leaf_color, Some(60.0))?;
        if let Some(i) = s.scene.index(&ln) {
            s.scene.objects[i].1.mat.double_sided = true;
        }
        extra["leaves_object"] = json!(ln);
        extra["leaves"] = json!(leaves);
    }
    if !clump_hi.positions.is_empty() || !clump_lo.positions.is_empty() {
        let mut names = vec![];
        if !clump_hi.positions.is_empty() {
            let toned = clump_hi.has_uvs();
            let cn = add_part(s, a, &format!("{name}_crown"), clump_hi, leaf_color, Some(if lumpy > 0.0 { 180.0 } else { 62.0 }))?;
            if toned {
                let sun = a.color("sun_color")?.unwrap_or([(leaf_color[0] * 1.16 + 0.05).min(1.0), (leaf_color[1] * 1.07 + 0.02).min(1.0), leaf_color[2] * 0.9]);
                if tone_map(s, &cn, leaf_color, sun) {
                    extra["crown_tones"] = json!("one crown object with a tone map texture: pale tops, dark undersides, some clumps in a sunlit green ('sun_color'), no extra triangles. \"tones\": false gives two plain flat-coloured objects instead");
                }
            }
            names.push(cn);
        }
        if !clump_lo.positions.is_empty() {
            names.push(add_part(s, a, &format!("{name}_crown_dark"), clump_lo, [leaf_color[0] * 0.72, leaf_color[1] * 0.74, leaf_color[2] * 0.72], Some(if lumpy > 0.0 { 180.0 } else { 62.0 }))?);
        }
        extra["crown_objects"] = json!(names);
        extra["clumps"] = json!(clump_count);
        extra["clumps_note"] = json!("big clumps fill each crown volume and small ones scallop their rims. Give several 'crown' ellipsoids read from the picture (one per visible foliage mass) to set the outline; 'clumps' sets how many big ones; another 'seed' rearranges them. Add or move single clumps by hand with `icosphere` subdivisions 1");
    }
    extra["next"] = json!("render it beside the reference. Shape the crown with 'crown' ellipsoids (several for a lobed or leaning crown), 'lift' (negative weeps), 'gnarl', 'twigs' (density). Then add bark with `reshape` push noise or `displace` at a small strength, darker crown masses inside the leaves if it looks thin, and a second leaf tone with `scatter`. For a bare or winter tree pass \"leaves\": 0");
    done(s, a, &made, extra)
}

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

// ------------------------------------------------------------------ roof

/// Clip a convex polygon to the band lo <= p.dot(dir) - base <= hi.
fn clip_band(poly: &[V3], dir: V3, lo: f64, hi: f64) -> Vec<V3> {
    let mut cur = poly.to_vec();
    for (sign, lim) in [(1.0, lo), (-1.0, -hi)] {
        let mut out = vec![];
        for i in 0..cur.len() {
            let (p, q) = (cur[i], cur[(i + 1) % cur.len()]);
            let (dp, dq) = (sign * p.dot(dir) - lim, sign * q.dot(dir) - lim);
            if dp >= -1e-12 {
                out.push(p);
            }
            if (dp > 1e-12 && dq < -1e-12) || (dp < -1e-12 && dq > 1e-12) {
                out.push(p + (q - p) * (dp / (dp - dq)));
            }
        }
        cur = out;
        if cur.len() < 3 {
            return vec![];
        }
    }
    cur
}

pub fn op_roof(s: &mut Session, a: &Args) -> R {
    no_anchor(a)?;
    let name = a.str("name")?.unwrap_or("roof").to_string();
    let (w, d) = (a.pos("width", 4.0)?, a.pos("depth", 3.0)?);
    let kind = a.str("type")?.unwrap_or("gable");
    let pitch = a.num_or("pitch", 40.0)?;
    if !(3.0..=80.0).contains(&pitch) {
        return Err(err("E_PARAM", "roof: 'pitch' is the slope in degrees, from 3 to 80"));
    }
    let tan = pitch.to_radians().tan();
    let over = a.num_or("overhang", w.min(d) * 0.06)?.max(0.0);
    let thick = a.pos("thickness", w.min(d) * 0.03)?;
    // The ridge runs along x unless told otherwise; swap at the end for y.
    let ridge_y = match a.str("ridge")? {
        None => d > w,
        Some("x") => false,
        Some("y") => true,
        Some(o) => return Err(err("E_PARAM", format!("roof: 'ridge' is \"x\" or \"y\", got \"{o}\""))),
    };
    let (w, d) = if ridge_y { (d, w) } else { (w, d) };
    let (hw, hd) = (w * 0.5 + over, d * 0.5 + over);
    // The slope passes through the wall line at z = 0, so the eave hangs a little below.
    let ze = -over * tan;
    let v = V3::new;
    let mut planes: Vec<Vec<V3>> = vec![];
    let ridge_z;
    match kind {
        "gable" => {
            ridge_z = ze + hd * tan;
            planes.push(vec![v(-hw, -hd, ze), v(hw, -hd, ze), v(hw, 0.0, ridge_z), v(-hw, 0.0, ridge_z)]);
            planes.push(vec![v(hw, hd, ze), v(-hw, hd, ze), v(-hw, 0.0, ridge_z), v(hw, 0.0, ridge_z)]);
        }
        "shed" => {
            ridge_z = ze + 2.0 * hd * tan;
            planes.push(vec![v(-hw, -hd, ze), v(hw, -hd, ze), v(hw, hd, ridge_z), v(-hw, hd, ridge_z)]);
        }
        "hip" | "pyramid" => {
            let run = hd.min(hw);
            ridge_z = ze + run * tan;
            let (rx, ry) = if kind == "pyramid" { (0.0, 0.0) } else { ((hw - run).max(0.0), (hd - run).max(0.0)) };
            let (a0, a1, a2, a3) = (v(-hw, -hd, ze), v(hw, -hd, ze), v(hw, hd, ze), v(-hw, hd, ze));
            let (r0, r1, r2, r3) = (v(-rx, -ry, ridge_z), v(rx, -ry, ridge_z), v(rx, ry, ridge_z), v(-rx, ry, ridge_z));
            let dedup = |p: Vec<V3>| -> Vec<V3> {
                let mut o: Vec<V3> = vec![];
                for q in p {
                    if o.iter().all(|e| (*e - q).length() > 1e-9) {
                        o.push(q);
                    }
                }
                o
            };
            planes.push(dedup(vec![a0, a1, r1, r0]));
            planes.push(dedup(vec![a1, a2, r2, r1]));
            planes.push(dedup(vec![a2, a3, r3, r2]));
            planes.push(dedup(vec![a3, a0, r0, r3]));
            if rx > 1e-9 && ry > 1e-9 {
                planes.push(vec![r0, r1, r2, r3]);
            }
        }
        "gambrel" | "mansard" => {
            // Steep lower slope to a break line, shallow upper slope above it.
            let steep = a.num_or("lower_pitch", 68.0)?.clamp(pitch + 1.0, 88.0).to_radians().tan();
            let brk = a.num_or("break", 0.3)?.clamp(0.05, 0.9);
            let run = hd.min(if kind == "mansard" { hw } else { f64::MAX });
            let inset = run * brk;
            let zb = ze + inset * steep;
            ridge_z = zb + (run - inset) * tan;
            if kind == "gambrel" {
                for sgn in [-1.0, 1.0] {
                    let y0 = sgn * hd;
                    let y1 = sgn * (hd - inset);
                    let (lo, up) = (vec![v(-hw, y0, ze), v(hw, y0, ze), v(hw, y1, zb), v(-hw, y1, zb)], vec![v(-hw, y1, zb), v(hw, y1, zb), v(hw, 0.0, ridge_z), v(-hw, 0.0, ridge_z)]);
                    for mut p in [lo, up] {
                        if sgn > 0.0 {
                            p.reverse();
                        }
                        planes.push(p);
                    }
                }
            } else {
                let (bx, by) = (hw - inset, hd - inset);
                let (rx, ry) = ((bx - (run - inset)).max(0.0), (by - (run - inset)).max(0.0));
                let ring = |x: f64, y: f64, z: f64| [v(-x, -y, z), v(x, -y, z), v(x, y, z), v(-x, y, z)];
                let (e, b, r) = (ring(hw, hd, ze), ring(bx, by, zb), ring(rx, ry, ridge_z));
                for i in 0..4 {
                    let j = (i + 1) % 4;
                    planes.push(vec![e[i], e[j], b[j], b[i]]);
                    let mut up: Vec<V3> = vec![];
                    for q in [b[i], b[j], r[j], r[i]] {
                        if up.iter().all(|x| (*x - q).length() > 1e-9) {
                            up.push(q);
                        }
                    }
                    planes.push(up);
                }
                if rx > 1e-9 && ry > 1e-9 {
                    planes.push(r.to_vec());
                }
            }
        }
        o => return Err(err("E_PARAM", format!("roof: unknown type \"{o}\"")).hint("gable (two slopes, the usual house), hip (four slopes), pyramid (four slopes to a point: towers), shed (one slope: lean-tos), gambrel (barn: steep then shallow), mansard (steep on all four sides)")),
    }
    // Old and hand-made roofs are not flat: the ridge sags in the middle and the slopes sweep out at the eaves.
    let sag = a.num_or("sag", 0.0)?;
    let sweep = a.num_or("sweep", 0.0)?;
    let span = (ridge_z - ze).max(1e-9);
    let bent = sag != 0.0 || sweep != 0.0;
    let warp = |p: V3| -> V3 {
        let f = ((p.z - ze) / span).clamp(0.0, 1.0);
        // No sag at or beyond the end walls, so gable tops still meet the roof.
        let u = (p.x / (w * 0.5)).clamp(-1.0, 1.0);
        let q = V3::new(p.x, p.y, p.z - sag * (1.0 - u * u) * f + sweep * (1.0 - f) * (1.0 - f));
        if ridge_y { V3::new(-q.y, q.x, q.z) } else { q }
    };
    let mut m = Mesh::new();
    // Sag bends along the ridge, sweep along the slope: cut only where the surface curves.
    let (cuts_up, cuts_ac) = (if sweep != 0.0 { 4 } else { 1 }, if sag != 0.0 { 6 } else { 1 });
    let _ = bent;
    for p in &planes {
        let n = (p[1] - p[0]).cross(p[2] - p[0]).normalize_or_zero();
        let up = if n.z > 0.999 { V3::Y } else { (V3::Z - n * n.z).normalize_or_zero() };
        let ac = n.cross(up).normalize_or_zero();
        let rng_of = |d: V3| p.iter().fold((f64::MAX, f64::MIN), |acc, q| (acc.0.min(q.dot(d)), acc.1.max(q.dot(d))));
        let ((u0, u1), (a0, a1)) = (rng_of(up), rng_of(ac));
        for i in 0..cuts_up {
            let strip = if cuts_up == 1 { p.clone() } else { clip_band(p, up, u0 + (u1 - u0) * i as f64 / cuts_up as f64, u0 + (u1 - u0) * (i + 1) as f64 / cuts_up as f64) };
            for k in 0..cuts_ac {
                let cell = if cuts_ac == 1 { strip.clone() } else { clip_band(&strip, ac, a0 + (a1 - a0) * k as f64 / cuts_ac as f64, a0 + (a1 - a0) * (k + 1) as f64 / cuts_ac as f64) };
                if cell.len() < 3 {
                    continue;
                }
                let base = m.positions.len() as u32;
                for q in &cell {
                    m.add_vert(warp(*q));
                }
                m.push_face(&(0..cell.len() as u32).map(|i| base + i).collect::<Vec<_>>());
            }
        }
    }
    crate::ops::weld(&mut m, 1e-6);
    crate::ops::cleanup(&mut m, 1e-16);
    crate::ops::solidify(&mut m, thick, -1.0);
    // Tiles: overlapping courses up every slope, each course cut into separate shingles.
    let rows = a.int_or("tiles", 0)?.min(200);
    let style = a.str("tile_style")?.unwrap_or("shingles");
    if !["shingles", "courses"].contains(&style) {
        return Err(err("E_PARAM", "roof: 'tile_style' is \"shingles\" (separate tiles, slightly uneven, three tones) or \"courses\" (plain overlapping strips)"));
    }
    let mut tiles = [Mesh::new(), Mesh::new(), Mesh::new()];
    let mut rng = Rng((a.int_or("seed", 1)? as u64).wrapping_mul(0x9E3779B97F4A7C15) + 0x55AA);
    let mut count = 0usize;
    if rows > 0 {
        let tt = a.pos("tile_thickness", thick * 0.5)?;
        for p in &planes {
            let n = (p[1] - p[0]).cross(p[2] - p[0]).normalize_or_zero();
            if n.z > 0.999 {
                continue;
            }
            // Up-slope direction: steepest ascent inside the plane.
            let up = (V3::Z - n * n.z).normalize_or_zero();
            let ac = n.cross(up).normalize_or_zero();
            let (lo, hi) = p.iter().fold((f64::MAX, f64::MIN), |acc, q| (acc.0.min(q.dot(up)), acc.1.max(q.dot(up))));
            let (c0, c1) = p.iter().fold((f64::MAX, f64::MIN), |acc, q| (acc.0.min(q.dot(ac)), acc.1.max(q.dot(ac))));
            let dt = (hi - lo) / rows as f64;
            let tw = a.pos("tile_width", dt * 0.85)?;
            for k in 0..rows {
                // Each course overlaps the one below.
                let (t0, t1) = (lo + k as f64 * dt - if k > 0 { dt * 0.18 } else { 0.0 }, lo + (k + 1) as f64 * dt);
                let strip = clip_band(p, up, t0, t1);
                if strip.len() < 3 {
                    continue;
                }
                let mut pieces: Vec<(Vec<V3>, f64, usize)> = vec![];
                if style == "courses" {
                    pieces.push((strip, 0.0, 0));
                } else {
                    // Alternate courses are shifted by half a tile, like real shingles.
                    let mut x = c0 - if k % 2 == 1 { tw * 0.5 } else { 0.0 };
                    while x < c1 {
                        let w = tw * rng.range(0.85, 1.15);
                        let mut tile = clip_band(&strip, ac, x + tw * 0.03, x + w - tw * 0.03);
                        x += w;
                        if tile.len() < 3 {
                            continue;
                        }
                        // Round the two lower corners.
                        for d in [(ac - up).normalize(), (-ac - up).normalize()] {
                            let far = tile.iter().map(|q| q.dot(d)).fold(f64::MIN, f64::max);
                            let cut = clip_band(&tile, d, f64::MIN / 4.0, far - tw.min(dt) * 0.16);
                            if cut.len() >= 3 {
                                tile = cut;
                            }
                        }
                        pieces.push((tile, rng.range(-0.07, 0.07) * dt, (rng.next() * 3.0) as usize % 3));
                    }
                }
                for (poly, slip, tone) in pieces {
                    let t = &mut tiles[tone];
                    let base = t.positions.len() as u32;
                    let cnt = poly.len() as u32;
                    let lift = tt * rng.range(0.8, 1.25);
                    for q in &poly {
                        t.add_vert(warp(*q - up * slip + n * tt * 0.05));
                    }
                    for q in &poly {
                        // A wedge: thick at the lower edge, thin where the next course covers it.
                        let f = ((q.dot(up) - t0) / (t1 - t0)).clamp(0.0, 1.0);
                        t.add_vert(warp(*q - up * slip + n * lift * (1.0 - 0.75 * f)));
                    }
                    t.push_face(&(0..cnt).rev().map(|i| base + i).collect::<Vec<_>>());
                    t.push_face(&(0..cnt).map(|i| base + cnt + i).collect::<Vec<_>>());
                    for i in 0..cnt {
                        let j = (i + 1) % cnt;
                        t.push_face(&[base + i, base + j, base + cnt + j, base + cnt + i]);
                    }
                    count += 1;
                }
            }
        }
        for t in &mut tiles {
            crate::ops::recalc_normals(t);
        }
    }
    crate::ops::recalc_normals(&mut m);
    let color = a.color("color")?.unwrap_or([0.45, 0.22, 0.16]);
    let made = add_part(s, a, &name, m, color, None)?;
    let mut extra = json!({
        "type": kind,
        "ridge_height": r3(ridge_z - sag),
        "eave_z": r3(ze + sweep),
        "ridge_along": if ridge_y { "y" } else { "x" },
        "note": "z = 0 of the roof is the top of the walls at the wall line; move it with 'at': [x, y, wall_height]. A gable roof leaves the two end triangles open: close them with the gable walls (a five-point `prism`, or `facade` with 'gable')",
    });
    if count > 0 {
        let tc = a.color("tile_color")?.unwrap_or([color[0] * 1.25, color[1] * 1.2, color[2] * 1.15]);
        let shade = |k: f32| [(tc[0] * k).min(1.0), (tc[1] * k).min(1.0), (tc[2] * k).min(1.0)];
        let mut names = vec![];
        for (i, (t, k)) in tiles.into_iter().zip([1.0f32, 0.84, 1.14]).enumerate() {
            if t.positions.is_empty() {
                continue;
            }
            let nm = if i == 0 { format!("{name}_tiles") } else { format!("{name}_tiles_{}", i + 1) };
            names.push(add_part(s, a, &nm, t, shade(k), None)?);
        }
        extra["tiles_objects"] = json!(names);
        extra["tiles"] = json!(count);
    }
    extra["next"] = json!("add a ridge cap (`tube` or thin box along the ridge), bargeboards on the gable edges and a chimney. For an old or fairy-tale roof pass 'sag' (ridge dips in the middle) and 'sweep' (eaves kick up and out)");
    done(s, a, &made, extra)
}

// ------------------------------------------------------------------ facade

/// Points of a circular arch over the chord x0..x1 at height zs, rising by `rise` in the middle, left to right.
fn arch_pts(x0: f64, x1: f64, zs: f64, rise: f64, n: usize) -> Vec<(f64, f64)> {
    let hw = (x1 - x0) * 0.5;
    let rise = rise.clamp(1e-6, hw);
    let r = (hw * hw + rise * rise) / (2.0 * rise);
    let (cx, cz) = ((x0 + x1) * 0.5, zs + rise - r);
    let half = (hw / r).clamp(-1.0, 1.0).asin();
    (0..=n).map(|i| {
        let a = -half + 2.0 * half * i as f64 / n as f64;
        (cx + r * a.sin(), cz + r * a.cos())
    }).collect()
}

/// A flat outline in the wall plane (x, z) given thickness from y0 to y1.
fn xz_prism(pts: &[(f64, f64)], y0: f64, y1: f64) -> Mesh {
    let mut m = Mesh::new();
    let n = pts.len() as u32;
    for y in [y0, y1] {
        for p in pts {
            m.add_vert(V3::new(p.0, y, p.1));
        }
    }
    m.push_face(&(0..n).collect::<Vec<_>>());
    m.push_face(&(0..n).rev().map(|i| n + i).collect::<Vec<_>>());
    for i in 0..n {
        let j = (i + 1) % n;
        m.push_face(&[i, n + i, n + j, j]);
    }
    if m.signed_volume() < 0.0 {
        m.flip();
    }
    m
}

/// The band between two arches (outer above inner, same point count), with thickness: an arched frame head.
fn arch_band(outer: &[(f64, f64)], inner: &[(f64, f64)], y0: f64, y1: f64) -> Mesh {
    let mut ring: Vec<(f64, f64)> = outer.to_vec();
    ring.extend(inner.iter().rev());
    xz_prism(&ring, y0, y1)
}

pub fn op_facade(s: &mut Session, a: &Args) -> R {
    no_anchor(a)?;
    let name = a.str("name")?.unwrap_or("wall").to_string();
    let (w, hgt) = (a.pos("width", 4.0)?, a.pos("height", 2.6)?);
    let floors = a.int_or("floors", 1)?.clamp(1, 60) as usize;
    let bays = a.int_or("bays", 3)?.clamp(1, 80) as usize;
    let fh = hgt / floors as f64;
    let bw = w / bays as f64;
    let t = a.pos("thickness", fh * 0.09)?;
    let ww = a.pos("window_width", bw * 0.45)?;
    let wh = a.pos("window_height", fh * 0.45)?;
    let sill = a.pos("sill_height", fh * 0.33)?;
    let dw = a.pos("door_width", (bw * 0.6).min(fh * 0.4))?;
    let dh = a.pos("door_height", fh * 0.8)?;
    if ww >= bw || dw >= bw || sill + wh >= fh || dh >= fh {
        return Err(err("E_PARAM", format!("facade: openings do not fit: each bay is {:.3} wide and each floor {:.3} high; windows are {:.3} x {:.3} with the sill at {:.3}, the door {:.3} x {:.3}", bw, fh, ww, wh, sill, dw, dh)));
    }
    let door: Option<usize> = match a.get("door") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().filter(|d| (*d as usize) < bays).ok_or_else(|| err("E_PARAM", format!("facade: 'door' is the bay number of the door on the ground floor, 0 to {}", bays - 1)))? as usize),
    };
    let mut skip: Vec<(usize, usize)> = vec![];
    if let Some(v) = a.get("skip") {
        let bad = || err("E_PARAM", "facade: 'skip' is a list of [floor, bay] pairs that get no opening, counted from 0 at the ground and the left");
        for e in v.as_array().ok_or_else(bad)? {
            let l = e.as_array().filter(|l| l.len() == 2).ok_or_else(bad)?;
            skip.push((l[0].as_u64().ok_or_else(bad)? as usize, l[1].as_u64().ok_or_else(bad)? as usize));
        }
    }
    let panes: (u32, u32) = match a.get("panes") {
        None => (2, 2),
        Some(v) => v.as_array().filter(|l| l.len() == 2).and_then(|l| Some((l[0].as_u64()? as u32, l[1].as_u64()? as u32))).filter(|p| p.0 >= 1 && p.1 >= 1 && p.0 <= 12 && p.1 <= 12).ok_or_else(|| err("E_PARAM", "facade: 'panes' is [columns, rows] of glass per window, e.g. [2, 3]"))?,
    };
    let shutters = a.bool_or("shutters", false)?;
    let gable = a.num_or("gable", 0.0)?;
    if gable != 0.0 && !(3.0..=80.0).contains(&gable) {
        return Err(err("E_PARAM", "facade: 'gable' is the roof pitch in degrees (3 to 80) for a triangular top on this wall"));
    }
    // Arched heads: 0 is square, 1 a full half circle, in between a shallower arch.
    let arch = a.num_or("arch", 0.0)?.clamp(0.0, 1.0);
    let door_arch = a.num_or("door_arch", arch)?.clamp(0.0, 1.0);
    // Openings as rectangles (x0, x1, z0, z1, is_door); an arched one stops at the spring line and `rises` holds its arch height.
    let mut open: Vec<(f64, f64, f64, f64, bool)> = vec![];
    let mut rises: Vec<f64> = vec![];
    for f in 0..floors {
        for b in 0..bays {
            if skip.contains(&(f, b)) {
                continue;
            }
            let cx = -w * 0.5 + (b as f64 + 0.5) * bw;
            let z = f as f64 * fh;
            if f == 0 && door == Some(b) {
                let rise = (door_arch * dw * 0.5).min(dh * 0.6);
                open.push((cx - dw * 0.5, cx + dw * 0.5, 0.0, dh - rise, true));
                rises.push(rise);
            } else {
                let rise = (arch * ww * 0.5).min(wh * 0.6);
                open.push((cx - ww * 0.5, cx + ww * 0.5, z + sill, z + sill + wh - rise, false));
                rises.push(rise);
            }
        }
    }
    // Free openings: anywhere on the rectangular part of the wall or inside the gable, in addition to the grid.
    let mut gable_open: Vec<(f64, f64, f64, f64, bool)> = vec![];
    if let Some(list) = a.get("openings") {
        let bad = || err("E_PARAM", "facade: 'openings' is a list of {\"x\": centre measured from the middle of the wall, \"z\": height of its lower edge, \"width\", \"height\", optional \"arch\" 0..1 and \"door\": true}");
        for o in list.as_array().ok_or_else(bad)? {
            let g = |k: &str| o.get(k).and_then(|v| v.as_f64());
            let (x, z, ow, oh) = (g("x").ok_or_else(bad)?, g("z").unwrap_or(0.0), g("width").ok_or_else(bad)?, g("height").ok_or_else(bad)?);
            // An opening wholly inside the triangular gable: cut from the gable after it is built.
            if gable != 0.0 && ow > 0.0 && oh > 0.0 && z >= hgt + t * 0.05 {
                let tan = gable.to_radians().tan();
                let half_at_top = (hgt + w * 0.5 * tan - (z + oh)) / tan;
                if x.abs() + ow * 0.5 >= half_at_top - t * 0.2 {
                    return Err(err("E_PARAM", format!("facade: the gable opening at x {x}, z {z} of {ow} x {oh} does not fit inside the gable triangle: at its top (z {:.3}) the gable is only {:.3} wide on each side of the middle. Lower it, narrow it or move it toward the middle", z + oh, half_at_top.max(0.0))));
                }
                gable_open.push((x - ow * 0.5, x + ow * 0.5, z, z + oh, false));
                continue;
            }
            if ow <= 0.0 || oh <= 0.0 || x - ow * 0.5 <= -w * 0.5 || x + ow * 0.5 >= w * 0.5 || z < 0.0 || z + oh >= hgt {
                return Err(err("E_PARAM", format!("facade: an opening at x {x}, z {z} of {ow} x {oh} does not fit inside the wall ({w} wide, {hgt} high below any gable). An opening must lie wholly in the rectangular part or wholly in the gable (z at or above {hgt}, with 'gable' set)")));
            }
            if open.iter().any(|p| x - ow * 0.5 < p.1 && x + ow * 0.5 > p.0 && z < p.3 + rises[0].max(0.0) && z + oh > p.2) {
                return Err(err("E_PARAM", format!("facade: the opening at x {x}, z {z} overlaps another opening; leave that grid position out with 'skip'")));
            }
            let rise = (g("arch").unwrap_or(0.0).clamp(0.0, 1.0) * ow * 0.5).min(oh * 0.6);
            open.push((x - ow * 0.5, x + ow * 0.5, z, z + oh - rise, o.get("door").and_then(|v| v.as_bool()).unwrap_or(false)));
            rises.push(rise);
        }
    }
    guard("facade", open.len() * 60 + 20)?;
    // Split the wall on every opening edge; cells inside an opening are left out.
    // A side wall that runs between the front and back walls stops at their inner faces, so corners do not overlap.
    let between = a.num_or("between", 0.0)?.max(0.0);
    if open.iter().any(|o| o.0 < -w * 0.5 + between + 1e-6 || o.1 > w * 0.5 - between - 1e-6) {
        return Err(err("E_PARAM", "facade: 'between' is larger than the wall margin beside the outer openings; use narrower windows or fewer bays"));
    }
    let mut xs = vec![-w * 0.5 + between, w * 0.5 - between];
    let mut zs = vec![0.0, hgt];
    for o in &open {
        xs.extend([o.0, o.1]);
        zs.extend([o.2, o.3]);
    }
    for l in [&mut xs, &mut zs] {
        l.sort_by(|p, q| p.total_cmp(q));
        l.dedup_by(|p, q| (*p - *q).abs() < 1e-9);
    }
    let (nx, nz) = (xs.len() - 1, zs.len() - 1);
    let solid = |i: isize, j: isize| -> bool {
        if i < 0 || j < 0 || i >= nx as isize || j >= nz as isize {
            return false;
        }
        let (cx, cz) = ((xs[i as usize] + xs[i as usize + 1]) * 0.5, (zs[j as usize] + zs[j as usize + 1]) * 0.5);
        !open.iter().any(|o| cx > o.0 && cx < o.1 && cz > o.2 && cz < o.3)
    };
    let mut wall = Mesh::new();
    for y in [0.0, t] {
        for z in &zs {
            for x in &xs {
                wall.add_vert(V3::new(*x, y, *z));
            }
        }
    }
    let vid = |i: usize, j: usize, back: bool| (if back { (nx + 1) * (nz + 1) } else { 0 } + j * (nx + 1) + i) as u32;
    for j in 0..nz {
        for i in 0..nx {
            if !solid(i as isize, j as isize) {
                continue;
            }
            wall.push_face(&[vid(i, j, false), vid(i + 1, j, false), vid(i + 1, j + 1, false), vid(i, j + 1, false)]);
            wall.push_face(&[vid(i, j, true), vid(i, j + 1, true), vid(i + 1, j + 1, true), vid(i + 1, j, true)]);
            let (ii, jj) = (i as isize, j as isize);
            if !solid(ii, jj - 1) {
                wall.push_face(&[vid(i, j, false), vid(i, j, true), vid(i + 1, j, true), vid(i + 1, j, false)]);
            }
            if !solid(ii, jj + 1) {
                wall.push_face(&[vid(i, j + 1, false), vid(i + 1, j + 1, false), vid(i + 1, j + 1, true), vid(i, j + 1, true)]);
            }
            if !solid(ii - 1, jj) {
                wall.push_face(&[vid(i, j, false), vid(i, j + 1, false), vid(i, j + 1, true), vid(i, j, true)]);
            }
            if !solid(ii + 1, jj) {
                wall.push_face(&[vid(i + 1, j, false), vid(i + 1, j, true), vid(i + 1, j + 1, true), vid(i + 1, j + 1, false)]);
            }
        }
    }
    wall.compact();
    // Arched heads are cut out of the wall above the square part of each opening.
    for (o, rise) in open.iter().zip(&rises) {
        if *rise <= 0.0 {
            continue;
        }
        let mut pts = arch_pts(o.0, o.1, o.3, *rise, 12);
        let lap = t * 0.05;
        pts.push((o.1, o.3 - lap));
        pts.push((o.0, o.3 - lap));
        let cutter = xz_prism(&pts, -t, t * 2.0);
        wall = crate::boolean::boolean(&wall, &cutter, crate::boolean::BoolOp::Difference).map_err(|e| err("E_GEOMETRY", format!("facade: cutting an arch failed: {e}")))?;
    }
    let mut top = hgt;
    if gable != 0.0 {
        let rise = w * 0.5 * gable.to_radians().tan();
        top = hgt + rise;
        let lap = t * 0.02;
        let mut g = prim::prism(&[(-w * 0.5 + between, hgt - lap), (w * 0.5 - between, hgt - lap), (0.0, top)], t);
        // The prism stands in the XY plane and rises along z: lay it into the wall's XZ plane.
        for p in &mut g.positions {
            *p = V3::new(p.x, p.z, p.y);
        }
        crate::ops::recalc_normals(&mut g);
        for o in &gable_open {
            let cutter = box_mesh(V3::new(o.0, -t, o.2), V3::new(o.1, t * 2.0, o.3));
            g = crate::boolean::boolean(&g, &cutter, crate::boolean::BoolOp::Difference).map_err(|e| err("E_GEOMETRY", format!("facade: cutting a gable opening failed: {e}")))?;
        }
        wall.append(&g);
        for o in gable_open.drain(..) {
            open.push(o);
            rises.push(0.0);
        }
    }
    // Frames, sills, lintels, mullions, glass, door.
    let u = fh / 2.6;
    let fwid = a.pos("frame", 0.05 * u)?;
    let (mut trim, mut glass, mut doors, mut shut) = (Mesh::new(), Mesh::new(), Mesh::new(), Mesh::new());
    // Faces nobody can see (backs against the wall, ends butted into the reveal or into each other) are left out
    // unless `closed_trim` asks for closed boxes: it halves the cost of a window.
    let closed_trim = a.bool_or("closed_trim", false)?;
    // `skip` names the sides to leave out: d bottom, u top, f front, r +x, k back, l -x.
    let bs = |m: &mut Mesh, x0: f64, x1: f64, y0: f64, y1: f64, z0: f64, z1: f64, skip: &str| {
        let full = box_mesh(V3::new(x0, y0, z0), V3::new(x1, y1, z1));
        if closed_trim || skip.is_empty() {
            m.append(&full);
            return;
        }
        let base = m.positions.len() as u32;
        for p in &full.positions {
            m.add_vert(*p);
        }
        for (fi, tag) in ['d', 'u', 'f', 'r', 'k', 'l'].iter().enumerate() {
            if !skip.contains(*tag) {
                let f: Vec<u32> = full.face(fi).iter().map(|v| base + v).collect();
                m.push_face(&f);
            }
        }
    };
    let b = |m: &mut Mesh, x0: f64, x1: f64, y0: f64, y1: f64, z0: f64, z1: f64| bs(m, x0, x1, y0, y1, z0, z1, "");
    let proud = 0.02 * u;
    for (o, rise) in open.iter().zip(&rises) {
        let (x0, x1, z0, z1, is_door) = *o;
        let arched = *rise > fwid * 1.2;
        // Frame bars sit inside the opening and stand a little proud of the wall.
        bs(&mut trim, x0, x0 + fwid, -proud, t * 0.55, z0, z1, "kldu");
        bs(&mut trim, x1 - fwid, x1, -proud, t * 0.55, z0, z1, "krdu");
        // Where the head of the frame ends: the top bar, or the spring line of an arch.
        let head = if arched { 0.0 } else { fwid };
        if arched {
            let (outer, inner) = (arch_pts(x0, x1, z1, *rise, 12), arch_pts(x0 + fwid, x1 - fwid, z1, *rise - fwid, 12));
            trim.append(&arch_band(&outer, &inner, -proud, t * 0.55));
            // Glass or door leaf fills the arch.
            let fill = if is_door { &mut doors } else { &mut glass };
            let (y0, y1) = if is_door { (t * 0.4, t * 0.55) } else { (t * 0.42, t * 0.46) };
            fill.append(&xz_prism(&inner, y0, y1));
        } else {
            bs(&mut trim, x0 + fwid, x1 - fwid, -proud, t * 0.55, z1 - fwid, z1, "klru");
            // Lintel over the opening.
            bs(&mut trim, x0 - 0.07 * u, x1 + 0.07 * u, -proud * 1.5, t * 0.3, z1, z1 + 0.11 * u, "k");
        }
        if is_door {
            b(&mut doors, x0 + fwid, x1 - fwid, t * 0.4, t * 0.55, z0, z1 - head);
            // Plank lines and a handle.
            let planks = ((x1 - x0) / (0.16 * u)).round().max(2.0) as usize;
            for k in 1..planks {
                let x = x0 + fwid + (x1 - x0 - 2.0 * fwid) * k as f64 / planks as f64;
                b(&mut trim, x - 0.004 * u, x + 0.004 * u, t * 0.4 - 0.004 * u, t * 0.4, z0 + 0.02 * u, z1 - head - 0.02 * u);
            }
            b(&mut trim, x1 - fwid - 0.12 * u, x1 - fwid - 0.07 * u, t * 0.4 - 0.05 * u, t * 0.4, z0 + (z1 - z0) * 0.45, z0 + (z1 - z0) * 0.45 + 0.05 * u);
            // Step.
            b(&mut trim, x0 - 0.12 * u, x1 + 0.12 * u, -0.3 * u, 0.0, 0.0, 0.07 * u);
        } else {
            bs(&mut trim, x0 + fwid, x1 - fwid, -proud, t * 0.55, z0, z0 + fwid, "klrd");
            // Sill sticks out and is wider than the window.
            bs(&mut trim, x0 - 0.06 * u, x1 + 0.06 * u, -0.09 * u, t * 0.3, z0 - 0.05 * u, z0, "k");
            let (ix0, ix1, iz0, iz1) = (x0 + fwid, x1 - fwid, z0 + fwid, z1 - head);
            let bar = fwid * 0.45;
            for k in 1..panes.0 {
                let x = ix0 + (ix1 - ix0) * k as f64 / panes.0 as f64;
                bs(&mut trim, x - bar * 0.5, x + bar * 0.5, t * 0.3, t * 0.5, iz0, iz1, "kdu");
            }
            for k in 1..panes.1 {
                let z = iz0 + (iz1 - iz0) * k as f64 / panes.1 as f64;
                bs(&mut trim, ix0, ix1, t * 0.3, t * 0.5, z - bar * 0.5, z + bar * 0.5, "klr");
            }
            bs(&mut glass, ix0, ix1, t * 0.42, t * 0.46, iz0, iz1, "kdulr");
            if shutters {
                let sw = (x1 - x0) * 0.5;
                b(&mut shut, x0 - sw - 0.01 * u, x0 - 0.01 * u, -0.035 * u, 0.0, z0, z1);
                b(&mut shut, x1 + 0.01 * u, x1 + sw + 0.01 * u, -0.035 * u, 0.0, z0, z1);
            }
        }
    }
    let wall_color = a.color("color")?.unwrap_or([0.86, 0.8, 0.68]);
    let made = add_part(s, a, &name, wall, wall_color, None)?;
    let mut parts = vec![made.clone()];
    let trim_color = a.color("trim_color")?.unwrap_or([0.36, 0.25, 0.17]);
    if !trim.positions.is_empty() {
        let tn = add_part(s, a, &format!("{name}_trim"), trim, trim_color, None)?;
        if !closed_trim {
            if let Some(i) = s.scene.index(&tn) {
                s.scene.objects[i].1.mat.double_sided = true;
            }
        }
        parts.push(tn);
    }
    if !glass.positions.is_empty() {
        let lit = a.bool_or("lit", false)?;
        let gc = a.color("glass_color")?.unwrap_or(if lit { [1.0, 0.82, 0.45] } else { [0.55, 0.7, 0.8] });
        let gn = add_part(s, a, &format!("{name}_glass"), glass, gc, None)?;
        if let Some(i) = s.scene.index(&gn) {
            let m = &mut s.scene.objects[i].1.mat;
            if !closed_trim {
                m.double_sided = true;
            }
            if lit {
                m.emission = gc;
                m.emission_strength = 2.0;
            } else {
                m.roughness = 0.15;
            }
        }
        parts.push(gn);
    }
    if !doors.positions.is_empty() {
        parts.push(add_part(s, a, &format!("{name}_door"), doors, a.color("door_color")?.unwrap_or([0.42, 0.28, 0.16]), None)?);
    }
    if !shut.positions.is_empty() {
        parts.push(add_part(s, a, &format!("{name}_shutters"), shut, a.color("shutter_color")?.unwrap_or([0.25, 0.4, 0.35]), None)?);
    }
    // Lap siding: one tilted strip per board between the openings, so every board casts its own shadow line.
    let boards = a.int_or("siding", 0)?.clamp(0, 60) as usize;
    if boards > 0 {
        let bh = hgt / boards as f64;
        let lap = a.pos("siding_depth", 0.02 * u)?;
        let (xl, xr) = (-w * 0.5 + between, w * 0.5 - between);
        let (mut sd, mut sd2) = (Mesh::new(), Mesh::new());
        let mut row = 0usize;
        let mut z0 = 0.0;
        while z0 < top - bh * 0.25 {
            let z1 = (z0 + bh).min(top);
            // In the gable the wall narrows toward the ridge.
            let half = |z: f64| if z <= hgt || top <= hgt { xr } else { xr * ((top - z) / (top - hgt)).max(0.0) };
            let (hb, ht) = (half(z0), half(z1));
            let mut spans: Vec<(f64, f64)> = vec![(-hb, hb)];
            for (o, rise) in open.iter().zip(&rises) {
                if o.2 < z1 - 1e-9 && o.3 + rise > z0 + 1e-9 {
                    let mut next = vec![];
                    for (p, q) in spans {
                        if o.0 > p + 1e-6 {
                            next.push((p, o.0.min(q)));
                        }
                        if o.1 < q - 1e-6 {
                            next.push((o.1.max(p), q));
                        }
                    }
                    spans = next.into_iter().filter(|(p, q)| q - p > 1e-6).collect();
                }
            }
            let _ = xl;
            for (p, q) in spans {
                // The outer ends follow the gable slope; ends at an opening stay upright.
                let tp = if p <= -hb + 1e-9 { -ht } else { p };
                let tq = if q >= hb - 1e-9 { ht } else { q };
                if tq - tp < -1e-9 || q - p < 1e-6 {
                    continue;
                }
                let sd = if row % 2 == 0 { &mut sd } else { &mut sd2 };
                let ids = [sd.add_vert(V3::new(p, -lap, z0)), sd.add_vert(V3::new(q, -lap, z0)), sd.add_vert(V3::new(tq.max(tp), -lap * 0.12, z1)), sd.add_vert(V3::new(tp, -lap * 0.12, z1))];
                if (tq - tp).abs() < 1e-6 {
                    sd.push_face(&ids[..3]);
                } else {
                    sd.push_face(&ids);
                }
            }
            row += 1;
            z0 = z1;
        }
        if !sd.positions.is_empty() {
            // Alternate boards in two close tones, so the courses read from any light.
            let sc = a.color("siding_color")?.unwrap_or([wall_color[0] * 0.96, wall_color[1] * 0.96, wall_color[2] * 0.96]);
            parts.push(add_part(s, a, &format!("{name}_siding"), sd, sc, None)?);
            if !sd2.positions.is_empty() {
                parts.push(add_part(s, a, &format!("{name}_siding_2"), sd2, [sc[0] * 0.86, sc[1] * 0.86, sc[2] * 0.86], None)?);
            }
            for n in parts.iter().filter(|n| n.contains("_siding")) {
                if let Some(i) = s.scene.index(n) {
                    s.scene.objects[i].1.mat.double_sided = true;
                }
            }
        }
    }
    done(s, a, &made, json!({
        "parts": parts,
        "openings": open.len(),
        "top": r3(top),
        "layout": "the wall stands in the XZ plane: outside face at y = 0 looking toward -Y (the front), thickness going back to +y, base at z = 0, centred on x. For the other walls use 'rotate': [0, 0, 90 | 180 | 270] and 'at'",
        "next": "one facade per wall with its own name, then `roof`. Corners: give the two side walls \"between\": the front wall's thickness, so they stop at its inner face instead of overlapping. `bevel` the trim, add corner posts or quoins, a plinth and beams as separate solids; `transform` with objects \"NAME*\" moves a whole wall set",
    }))
}

// ------------------------------------------------------------------ plant

/// A leafy plant: stems that arch out from one spot, one shaped leaf blade on each, optionally in a pot.
pub fn op_plant(s: &mut Session, a: &Args) -> R {
    no_anchor(a)?;
    let name = a.str("name")?.unwrap_or("plant").to_string();
    // Leaves placed by hand: the middle of each blade, read from the picture.
    let placed: Option<Vec<V3>> = match a.get("leaf_at") {
        Some(v) => {
            let rows = v.as_array().filter(|r| !r.is_empty()).ok_or_else(|| err("E_PARAM", "plant: 'leaf_at' is a list of [x, y, z] points, the middle of each leaf blade"))?;
            let mut out = Vec::new();
            for r in rows {
                let c: Vec<f64> = r.as_array().map(|c| c.iter().filter_map(|x| x.as_f64()).collect()).unwrap_or_default();
                if c.len() != 3 {
                    return Err(err("E_PARAM", "plant: every 'leaf_at' entry is [x, y, z], the middle of one leaf blade").hint("x is right, y is depth (negative toward the front camera), z is up; give leaves at the front and back different y so they do not lie in one plane"));
                }
                out.push(V3::new(c[0], c[1], c[2]));
            }
            Some(out)
        }
        None => None,
    };
    let n = match &placed { Some(p) => p.len(), None => a.int_or("leaves", 8)?.clamp(1, 200) as usize };
    let h = match &placed { Some(p) if !a.has("height") => p.iter().map(|q| q.z).fold(0.0, f64::max).max(1e-3) * 1.12, _ => a.pos("height", 1.0)? };
    let len = a.pos("leaf_length", h * 0.42)?;
    let wid = a.pos("leaf_width", len * 0.7)?;
    let shape = a.str("leaf_shape")?.unwrap_or("oval").to_string();
    if !["oval", "round", "round_tip", "pointed", "heart", "blade"].contains(&shape.as_str()) {
        return Err(err("E_PARAM", format!("plant: 'leaf_shape' is oval, round, round_tip, pointed, heart or blade, got \"{shape}\"")));
    }
    let thick = a.num_or("leaf_thickness", len * 0.1)?.max(0.0);
    let fold = a.num_or("fold", 0.15)?.clamp(-1.0, 1.0);
    let droop = a.num_or("droop", 0.25)?.clamp(-1.0, 2.0);
    let spread = a.num_or("spread", 60.0)?.clamp(0.0, 110.0);
    let stem_r = a.pos("stem_radius", h * 0.02)?;
    let leaf_pitch = a.num_or("leaf_pitch", -35.0)?.clamp(-90.0, 90.0);
    let segs = a.int_or("leaf_segments", 6)?.clamp(2, 16) as usize;
    let pot = a.bool_or("pot", true)?;
    let pot_h = if pot { a.pos("pot_height", h * 0.32)? } else { 0.0 };
    let pot_r = a.pos("pot_radius", h * 0.24)?;
    let mut rng = Rng(a.int_or("seed", 1)? as u64 * 0x9E37_79B9 + 5);
    guard("plant", n * (segs * 8 + 40) + 200)?;
    // Half-width of the blade along its length, 0 at the stem and at the tip.
    let half = |t: f64| -> f64 {
        let t = t.clamp(0.0, 1.0);
        match shape.as_str() {
            "round" => (1.0 - (2.0 * t - 1.0).powi(2)).max(0.0).sqrt(),
            "pointed" => (std::f64::consts::PI * t.powf(0.62)).sin().max(0.0),
            // A disc that ends in a small point: the common houseplant leaf.
            "round_tip" => if t < 0.8 { (1.0 - (2.0 * t - 1.0).powi(2)).max(0.0).sqrt() } else { 0.8 * (1.0 - t) / 0.2 },
            // Two round lobes behind the stem end, widest a quarter of the way along, then a point.
            "heart" => if t < 0.3 { 0.62 + 0.38 * (t / 0.3 * std::f64::consts::FRAC_PI_2).sin() } else { ((t - 0.3) / 0.7 * std::f64::consts::FRAC_PI_2).cos().max(0.0).powf(0.8) },
            "blade" => (std::f64::consts::PI * t.powf(0.8)).sin().max(0.0).powf(0.5) * (1.0 - 0.6 * t),
            _ => (std::f64::consts::PI * t).sin().max(0.0).powf(0.75),
        }
    };
    let soil_z = pot_h * 0.9;
    let (mut leaf, mut stems) = (Mesh::new(), Mesh::new());
    let mut vein = Mesh::new();
    let veins = a.bool_or("veins", placed.is_some())?;
    let stem_sides = a.int_or("stem_segments", 4)?.clamp(3, 12) as u32;
    // Leaves placed from a front picture show their faces to the front unless told otherwise ([0,0,0] turns it off).
    let face_toward = match a.vec3("face_toward")? {
        Some(v) => Some(v).filter(|v| v.length() > 1e-9).map(|v| v.normalize()),
        None if placed.is_some() => Some(V3::new(0.0, -1.0, 0.9).normalize()),
        None => None,
    };
    let face_outward = a.num_or("face_outward", 0.7)?.clamp(0.0, 3.0);
    for i in 0..n {
        let f = if n == 1 { 0.0 } else { i as f64 / (n - 1) as f64 };
        let az = i as f64 * 2.399963 + rng.range(-0.25, 0.25);
        let out = V3::new(az.cos(), az.sin(), 0.0);
        // The blade's middle, given or laid out in a spiral: inner leaves high, outer leaves lower and further out.
        let c = match &placed {
            Some(pl) => pl[i],
            None => out * h * 0.5 * spread.to_radians().sin() * (0.3 + 0.7 * f) * rng.range(0.85, 1.1) + V3::Z * (soil_z + (h - soil_z) * (0.9 - 0.5 * f) * rng.range(0.92, 1.05)),
        };
        let o = V3::new(c.x, c.y, 0.0);
        let o = if o.length() > 1e-6 { o.normalize() } else { out };
        // Blade: a spine with a rim on each side; folded along the spine, drooping toward the tip. It points away from the plant's axis.
        let pitch = (leaf_pitch + rng.range(-8.0, 8.0) + 25.0 * (1.0 - f)).to_radians();
        let mut d = (o * pitch.cos() + V3::Z * pitch.sin()).normalize();
        // Each leaf also turns its face a little outward from the plant, so side and back leaves are not edge-on from there.
        // Never away from the side the faces are meant for: a leaf at the back still shows its face to the front.
        let face_toward = face_toward.map(|ft| {
            let fh = V3::new(ft.x, ft.y, 0.0).normalize_or_zero();
            let oo = o - fh * o.dot(fh).min(0.0);
            (ft + oo * face_outward).normalize_or_zero()
        }).filter(|v| v.length() > 1e-6);
        if let (Some(ft), true) = (face_toward, placed.is_some()) {
            // Placed from a picture: the blade lies as it is drawn, pointing away from the middle of the plant
            // in the plane that faces the viewer, so its whole face shows and it never hangs end-on.
            let pivot = V3::Z * (soil_z + (h - soil_z) * 0.12);
            let away = c - pivot;
            let flat = away - ft * away.dot(ft) * 0.75;
            d = if flat.length() > 1e-6 { flat.normalize() } else { V3::Z };
        } else if let Some(ft) = face_toward {
            // A blade that would point at the viewer is seen end-on: swing it sideways and let it hang instead.
            let fh = V3::new(ft.x, ft.y, 0.0).normalize_or_zero();
            let along = d.dot(fh);
            if along.abs() > 0.2 {
                d = (d - fh * along * 0.85 - V3::Z * along.abs() * 0.55).normalize_or_zero();
            }
        }
        let tip = c - d * len * 0.5 + V3::Z * droop * len * 0.125;
        let b0 = o * pot_r.min(h * 0.2) * 0.2 + V3::Z * soil_z;
        // The stem: up out of the soil, then over to the blade, as one even arch.
        let hor = V3::new(tip.x - b0.x, tip.y - b0.y, 0.0);
        let knee = b0 + V3::Z * (tip.z - b0.z).max(len * 0.1) * 1.05 + hor * 0.25;
        let reach = (tip - b0).length();
        let arch: Vec<V3> = if placed.is_some() {
            // Up out of the soil and into the blade along the blade's own direction: one curve, no elbow.
            let (k1, k2) = (b0 + V3::Z * reach * 0.45, tip - d * reach * 0.38);
            (0..=5).map(|k| {
                let (t, u) = (k as f64 / 5.0, 1.0 - k as f64 / 5.0);
                b0 * u * u * u + k1 * 3.0 * u * u * t + k2 * 3.0 * u * t * t + tip * t * t * t
            }).collect()
        } else {
            (0..=4).map(|k| {
                let t = k as f64 / 4.0;
                b0 * (1.0 - t) * (1.0 - t) + knee * 2.0 * t * (1.0 - t) + tip * t * t
            }).collect()
        };
        let radii: Vec<f64> = (0..arch.len()).map(|k| stem_r * (1.2 - 0.1 * k as f64)).collect();
        stems.append(&prim::tube(&arch, &radii, stem_sides, false, true));
        let mut side = d.cross(V3::Z).normalize_or_zero();
        let mut up = side.cross(d);
        if let Some(ft) = face_toward {
            let t = ft - d * ft.dot(d);
            if t.length() > 1e-6 {
                up = (up * 0.25 + t.normalize() * 0.75).normalize_or_zero();
                side = d.cross(up).normalize_or_zero();
                up = side.cross(d);
            }
        }
        let b = leaf.positions.len() as u32;
        let spine = |t: f64| tip + d * len * t - V3::Z * droop * len * t * t * 0.5;
        for k in 0..=segs {
            // Stations crowd toward the two ends, where the outline turns fastest: round ends at the same triangle count.
            let lin = k as f64 / segs as f64;
            let t = lin * 0.35 + 0.65 * (1.0 - (std::f64::consts::PI * lin).cos()) * 0.5;
            let w = half(t) * wid * 0.5;
            let p = spine(t);
            leaf.add_vert(p + up * thick * (std::f64::consts::PI * t).sin());
            // A heart's lobes reach back past the stem end.
            let back = if shape == "heart" && k == 0 { d * len * -0.1 } else { V3::ZERO };
            leaf.add_vert(p - side * w + up * fold * w + back);
            leaf.add_vert(p + side * w + up * fold * w + back);
            if thick > 0.0 {
                leaf.add_vert(p - up * thick * 0.35 * (std::f64::consts::PI * t).sin());
                // A rim with its own thickness: the blade is a slab of clay, not a lens with a knife edge,
                // so it still reads as a leaf when seen edge-on.
                let rim = up * thick * 0.45 * (std::f64::consts::PI * t).sin().max(0.0).powf(0.4);
                leaf.add_vert(p - side * w + up * fold * w + back - rim);
                leaf.add_vert(p + side * w + up * fold * w + back - rim);
            }
        }
        if veins {
            // A raised midrib and three pairs of side veins, in a darker green: they show on a big leaf.
            let (rh, pi) = (wid * 0.028, std::f64::consts::PI);
            let surf = |t: f64, x: f64| {
                let w = (half(t) * wid * 0.5).max(1e-9);
                spine(t) + side * x + up * (thick * (pi * t).sin() * (1.0 - x.abs() / w).max(0.0) + fold * x.abs())
            };
            let vb = vein.positions.len() as u32;
            for k in 0..=segs {
                let t = 0.04 + 0.88 * k as f64 / segs as f64;
                let rw = wid * 0.032 * (1.0 - 0.6 * t);
                vein.add_vert(surf(t, 0.0) + up * rh);
                vein.add_vert(surf(t, -rw) - up * rh * 0.2);
                vein.add_vert(surf(t, rw) - up * rh * 0.2);
            }
            for k in 0..segs as u32 {
                let (r0, r1) = (vb + k * 3, vb + (k + 1) * 3);
                vein.push_face(&[r0, r0 + 2, r1 + 2, r1]);
                vein.push_face(&[r0, r1, r1 + 1, r0 + 1]);
            }
            for tj in [0.28, 0.46, 0.64] {
                for sg in [-1.0, 1.0] {
                    let te = tj + 0.14;
                    let reach = half(te) * wid * 0.5 * 0.72;
                    let vb = vein.positions.len() as u32;
                    vein.add_vert(surf(tj - 0.035, 0.0) + up * rh * 0.7);
                    vein.add_vert(surf(tj + 0.035, 0.0) + up * rh * 0.7);
                    vein.add_vert(surf(te, sg * reach) + up * rh * 0.5);
                    vein.push_face(&if sg > 0.0 { [vb, vb + 2, vb + 1] } else { [vb, vb + 1, vb + 2] });
                }
            }
        }
        let per = if thick > 0.0 { 6 } else { 3 };
        for k in 0..segs as u32 {
            let (r0, r1) = (b + k * per, b + (k + 1) * per);
            let quad = |m: &mut Mesh, q: [u32; 4]| {
                // Rims meet in one point at the stem and at the tip: drop the doubled corner.
                let mut v: Vec<u32> = Vec::new();
                for x in q {
                    let px = m.positions[x as usize];
                    if !v.iter().any(|y| (m.positions[*y as usize] - px).length() < 1e-9) {
                        v.push(x);
                    }
                }
                if v.len() >= 3 {
                    m.push_face(&v);
                }
            };
            if k == 0 && shape == "heart" {
                // The notch makes these quads concave at the stem end: split them from that corner.
                let lo = if thick > 0.0 { r0 + 3 } else { r0 };
                let l1 = if thick > 0.0 { r1 + 3 } else { r1 };
                for t in [[r0 + 2, r1 + 2, r1], [r0 + 2, r1, r0], [r0 + 1, r1, r1 + 1], [r0 + 1, r0, r1]] {
                    leaf.push_face(&t);
                }
                if thick > 0.0 {
                    for t in [[r0 + 5, l1, r1 + 5], [r0 + 5, lo, l1], [r0 + 4, r1 + 4, l1], [r0 + 4, l1, lo]] {
                        leaf.push_face(&t);
                    }
                    quad(&mut leaf, [r1 + 2, r0 + 2, r0 + 5, r1 + 5]);
                    quad(&mut leaf, [r0 + 1, r1 + 1, r1 + 4, r0 + 4]);
                    quad(&mut leaf, [r0 + 1, r0 + 4, r0 + 5, r0 + 2]);
                }
                continue;
            }
            quad(&mut leaf, [r0, r0 + 2, r1 + 2, r1]);
            quad(&mut leaf, [r0, r1, r1 + 1, r0 + 1]);
            if thick > 0.0 {
                quad(&mut leaf, [r0 + 3, r1 + 3, r1 + 5, r0 + 5]);
                quad(&mut leaf, [r0 + 3, r0 + 4, r1 + 4, r1 + 3]);
                quad(&mut leaf, [r1 + 2, r0 + 2, r0 + 5, r1 + 5]);
                quad(&mut leaf, [r0 + 1, r1 + 1, r1 + 4, r0 + 4]);
            }
        }
    }
    crate::ops::weld(&mut leaf, wid * 1e-6);
    let leaf_color = a.color("color")?.unwrap_or([0.3, 0.58, 0.28]);
    let made = add_part(s, a, &name, leaf, leaf_color, Some(60.0))?;
    if thick == 0.0 {
        if let Some(i) = s.scene.index(&made) {
            s.scene.objects[i].1.mat.double_sided = true;
        }
    }
    let mut parts = vec![made.clone()];
    parts.push(add_part(s, a, &format!("{name}_stems"), stems, a.color("stem_color")?.unwrap_or([leaf_color[0] * 0.8, leaf_color[1] * 0.85, leaf_color[2] * 0.7]), Some(60.0))?);
    if !vein.positions.is_empty() {
        crate::ops::weld(&mut vein, wid * 1e-6);
        let vn = add_part(s, a, &format!("{name}_veins"), vein, [leaf_color[0] * 0.72, leaf_color[1] * 0.78, leaf_color[2] * 0.7], Some(60.0))?;
        if let Some(i) = s.scene.index(&vn) {
            s.scene.objects[i].1.mat.double_sided = true;
        }
        parts.push(vn);
    }
    if pot {
        let (rb, rt) = (pot_r * 0.72, pot_r);
        let rolled = match a.str("pot_rim")?.unwrap_or("band") {
            "band" => false,
            "rolled" => true,
            o => return Err(err("E_PARAM", format!("plant: pot_rim must be band or rolled, got \"{o}\""))),
        };
        let prof: Vec<(f64, f64)> = if rolled {
            vec![(0.0, 0.0), (rb, 0.0), (rt * 0.94, pot_h * 0.76), (rt * 1.07, pot_h * 0.79), (rt * 1.13, pot_h * 0.88), (rt * 1.1, pot_h * 0.97), (rt * 1.0, pot_h), (rt * 0.9, pot_h * 0.97), (rt * 0.88, soil_z), (0.0, soil_z)]
        } else {
            vec![(0.0, 0.0), (rb, 0.0), (rt * 0.94, pot_h * 0.8), (rt * 1.08, pot_h * 0.8), (rt * 1.08, pot_h), (rt * 0.92, pot_h), (rt * 0.88, soil_z), (0.0, soil_z)]
        };
        let pm = prim::lathe(&prof, a.int_or("pot_segments", 14)?.clamp(5, 48), 360.0, false, false);
        parts.push(add_part(s, a, &format!("{name}_pot"), pm, a.color("pot_color")?.unwrap_or([0.72, 0.38, 0.24]), Some(40.0))?);
        let mut soil = prim::frustum(rt * 0.89, rt * 0.89, pot_h * 0.02, 14, true);
        for p in &mut soil.positions {
            p.z += soil_z + pot_h * 0.012;
        }
        parts.push(add_part(s, a, &format!("{name}_soil"), soil, [0.25, 0.17, 0.12], None)?);
    }
    let tris: usize = parts.iter().filter_map(|p| s.mesh(p).ok()).map(|m| m.num_triangles()).sum();
    // Leaves read off a front picture tend to end up in one plane: say so.
    let flat = placed.as_ref().filter(|p| p.len() >= 3).map_or(false, |p| {
        let (xl, xh) = p.iter().fold((f64::MAX, f64::MIN), |m, q| (m.0.min(q.x), m.1.max(q.x)));
        let (yl, yh) = p.iter().fold((f64::MAX, f64::MIN), |m, q| (m.0.min(q.y), m.1.max(q.y)));
        yh - yl < (xh - xl) * 0.5
    });
    if flat {
        return done(s, a, &made, json!({
            "parts": parts, "triangles_all_parts": tris,
            "warning": "the leaves lie almost in one plane: the y values in `leaf_at` span less than half of what the x values do, so the plant is a flat fan from the side. A real plant is as deep as it is wide: move about a third of the leaves to the back (positive y) and a third to the front (negative y)",
        }));
    }
    done(s, a, &made, json!({
        "parts": parts, "triangles_all_parts": tris,
        "layout": "the pot stands on z = 0 at the origin; stems rise from the soil and arch outward all round, inner leaves upright, outer leaves leaning out by `spread` degrees",
        "next": "compare with the picture from the front and from above. `leaf_shape`, `leaf_length`, `leaf_width` and `leaf_thickness` set the blade; `spread` and `droop` how far the leaves splay and hang; `leaves` and `seed` the arrangement. Move or turn single leaves afterwards only if the picture needs a particular one: {\"op\":\"separate\"} splits them apart",
    }))
}

// ------------------------------------------------------------------ voxels

/// A shape laid out as coarse blocks in text, then rounded into a smooth surface.
/// A solid that fills (or carves) blocks in `voxels`.
struct VoxShape {
    kind: u8, // 0 box, 1 ball, 2 line
    a: V3,
    b: V3,
    pts: Vec<V3>,
    radii: Vec<f64>,
    carve: bool,
    ch: char,
}

impl VoxShape {
    fn bounds(&self) -> (V3, V3) {
        match self.kind {
            0 => (self.a.min(self.b), self.a.max(self.b)),
            1 => (self.a - self.b, self.a + self.b),
            _ => {
                let r = self.radii.iter().cloned().fold(0.0, f64::max);
                let lo = self.pts.iter().fold(V3::splat(f64::INFINITY), |m, p| m.min(*p));
                let hi = self.pts.iter().fold(V3::splat(f64::NEG_INFINITY), |m, p| m.max(*p));
                (lo - V3::splat(r), hi + V3::splat(r))
            }
        }
    }
    fn contains(&self, p: V3, cell: f64) -> bool {
        let e = cell * 1e-6;
        match self.kind {
            0 => {
                let (lo, hi) = (self.a.min(self.b), self.a.max(self.b));
                p.x >= lo.x - e && p.y >= lo.y - e && p.z >= lo.z - e && p.x <= hi.x + e && p.y <= hi.y + e && p.z <= hi.z + e
            }
            1 => ((p - self.a) / self.b.max(V3::splat(1e-9))).length_squared() <= 1.0 + 1e-9,
            _ => {
                for i in 0..self.pts.len().saturating_sub(1) {
                    let (q0, q1) = (self.pts[i], self.pts[i + 1]);
                    let d = q1 - q0;
                    let t = if d.length_squared() < 1e-18 { 0.0 } else { ((p - q0).dot(d) / d.length_squared()).clamp(0.0, 1.0) };
                    let r = self.radii[i] + (self.radii[i + 1] - self.radii[i]) * t;
                    if (q0 + d * t - p).length() <= r + e {
                        return true;
                    }
                }
                false
            }
        }
    }
}

fn parse_voxel_shapes(a: &Args) -> Result<Vec<VoxShape>, KilnError> {
    let bad = |m: &str| err("E_PARAM", format!("voxels: {m}")).hint("'shapes' is a list like [{\"box\": [[x0,y0,z0],[x1,y1,z1]]}, {\"ball\": [x,y,z], \"radius\": 0.3}, {\"line\": [[x,y,z],[x,y,z]], \"radius\": 0.1}, {\"ball\": [x,y,z], \"radius\": [rx,ry,rz], \"carve\": true}] in scene units; \"block\": \"c\" picks the palette character");
    let Some(list) = a.get("shapes") else { return Ok(vec![]) };
    let list = list.as_array().ok_or_else(|| bad("'shapes' must be a list"))?;
    let mut out = vec![];
    for e in list {
        let o = e.as_object().ok_or_else(|| bad("every shape is an object"))?;
        for k in o.keys() {
            if !["box", "ball", "line", "radius", "radii", "carve", "block"].contains(&k.as_str()) {
                return Err(bad(&format!("unknown shape field '{k}'")));
            }
        }
        let carve = o.get("carve").and_then(|v| v.as_bool()).unwrap_or(false);
        let ch = o.get("block").and_then(|v| v.as_str()).and_then(|t| t.chars().next()).unwrap_or('#');
        let v3 = |v: &Value| crate::session::parse_vec3(v);
        let sh = if let Some(b) = o.get("box") {
            let l = b.as_array().filter(|l| l.len() == 2).ok_or_else(|| bad("'box' is two opposite corners [[x0,y0,z0],[x1,y1,z1]]"))?;
            VoxShape { kind: 0, a: v3(&l[0]).ok_or_else(|| bad("box corner"))?, b: v3(&l[1]).ok_or_else(|| bad("box corner"))?, pts: vec![], radii: vec![], carve, ch }
        } else if let Some(c) = o.get("ball") {
            let c = v3(c).ok_or_else(|| bad("'ball' is a centre [x,y,z]"))?;
            let r = o.get("radius").and_then(|r| r.as_f64().map(V3::splat).or_else(|| v3(r))).ok_or_else(|| bad("a ball needs 'radius': a number or [rx, ry, rz]"))?;
            VoxShape { kind: 1, a: c, b: r, pts: vec![], radii: vec![], carve, ch }
        } else if let Some(l) = o.get("line") {
            let pts: Vec<V3> = l.as_array().and_then(|l| l.iter().map(|p| v3(p)).collect()).filter(|p: &Vec<V3>| p.len() >= 2).ok_or_else(|| bad("'line' is 2 or more points [[x,y,z], ...]"))?;
            let radii: Vec<f64> = match (o.get("radii"), o.get("radius")) {
                (Some(r), _) => r.as_array().and_then(|l| l.iter().map(|x| x.as_f64()).collect::<Option<Vec<f64>>>()).filter(|l| l.len() == pts.len()).ok_or_else(|| bad("'radii' needs one number per line point"))?,
                (None, Some(r)) => vec![r.as_f64().ok_or_else(|| bad("'radius' is a number"))?; pts.len()],
                _ => return Err(bad("a line needs 'radius' or 'radii'")),
            };
            VoxShape { kind: 2, a: V3::ZERO, b: V3::ZERO, pts, radii, carve, ch }
        } else {
            return Err(bad("every shape has 'box', 'ball' or 'line'"));
        };
        out.push(sh);
    }
    Ok(out)
}

pub fn op_voxels(s: &mut Session, a: &Args) -> R {
    no_anchor(a)?;
    let bad = |m: &str| err("E_PARAM", format!("voxels: {m}")).hint("'layers' is a list of layers, each a list of equally long strings; '.' or ' ' is empty, any other character is a filled block. With view \"top\" (default) layers go from the ground up and each is a plan seen from above with the BACK row first. With view \"front\" layers go from front to back and each is a picture seen from the front with the TOP row first");
    let empty = vec![];
    let layers = match a.get("layers") {
        Some(v) => v.as_array().ok_or_else(|| bad("'layers' must be a list"))?,
        None if a.has("shapes") => &empty,
        None => return Err(bad("needs 'layers' (blocks drawn as text) or 'shapes' (boxes, balls and lines filled with blocks)")),
    };
    let front = match a.str("view")?.unwrap_or("top") {
        "top" => false,
        "front" => true,
        o => return Err(bad(&format!("view must be \"top\" or \"front\", got \"{o}\""))),
    };
    let mut rows_all: Vec<Vec<Vec<char>>> = vec![];
    for l in layers {
        let rows = l.as_array().ok_or_else(|| bad("every layer is a list of strings"))?;
        let mut out = vec![];
        for r in rows {
            out.push(r.as_str().ok_or_else(|| bad("every row is a string"))?.chars().collect::<Vec<char>>());
        }
        rows_all.push(out);
    }
    let cell = a.pos("cell", 0.1)?;
    let shapes = parse_voxel_shapes(a)?;
    let mirror = a.bool_or("mirror", false)?;
    let (nx, ny, nz, origin);
    if !rows_all.is_empty() {
        let nl = rows_all.len();
        let nr = rows_all.iter().map(|l| l.len()).max().unwrap_or(0);
        let nc = rows_all.iter().flat_map(|l| l.iter().map(|r| r.len())).max().unwrap_or(0);
        if nl == 0 || nr == 0 || nc == 0 {
            return Err(bad("the layers are empty"));
        }
        // Block grid in model axes: x across, y front to back, z up.
        let d = if front { (nc, nl, nr) } else { (nc, nr, nl) };
        nx = d.0;
        ny = d.1;
        nz = d.2;
        origin = V3::new(-(nx as f64) * cell * 0.5, -(ny as f64) * cell * 0.5, 0.0);
    } else {
        // Shapes only: a grid around everything they add.
        let (mut lo, mut hi) = (V3::splat(f64::INFINITY), V3::splat(f64::NEG_INFINITY));
        for sh in shapes.iter().filter(|s| !s.carve) {
            let (l, h) = sh.bounds();
            lo = lo.min(l);
            hi = hi.max(h);
        }
        if !lo.is_finite() {
            return Err(bad("no shape adds blocks (every one carves)"));
        }
        if mirror {
            let m = lo.x.abs().max(hi.x.abs());
            lo.x = -m;
            hi.x = m;
        }
        let lo = (lo / cell).floor() * cell;
        let hi = (hi / cell).ceil() * cell;
        let d = ((hi - lo) / cell).round();
        nx = (d.x as usize).max(1);
        ny = (d.y as usize).max(1);
        nz = (d.z as usize).max(1);
        origin = lo;
    }
    if nx * ny * nz > 400_000 {
        return Err(bad(&format!("{nx} x {ny} x {nz} blocks is more than 400000; use a larger 'cell' (this is for coarse block-outs, up to about 70 a side)")));
    }
    let mut vox = vec![' '; nx * ny * nz];
    let at = |x: usize, y: usize, z: usize| (z * ny + y) * nx + x;
    for (li, l) in rows_all.iter().enumerate() {
        for (ri, r) in l.iter().enumerate() {
            for (ci, ch) in r.iter().enumerate() {
                if *ch == '.' || *ch == ' ' {
                    continue;
                }
                // Top view: first row is the back. Front view: first row is the top, first layer the front.
                let (x, y, z) = if front { (ci, li, nz - 1 - ri) } else { (ci, ny - 1 - ri, li) };
                vox[at(x, y, z)] = *ch;
            }
        }
    }
    // Shapes fill (or carve) every block whose centre they contain, in order.
    for sh in &shapes {
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    let c = origin + (V3::new(x as f64, y as f64, z as f64) + V3::splat(0.5)) * cell;
                    if sh.contains(c, cell) {
                        vox[at(x, y, z)] = if sh.carve { ' ' } else { sh.ch };
                    }
                }
            }
        }
    }
    if mirror {
        // Left half copies the right half (+x), so the blockout is symmetric about x = 0.
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx / 2 {
                    let (l, r) = (at(x, y, z), at(nx - 1 - x, y, z));
                    if vox[r] != ' ' || vox[l] == ' ' {
                        vox[l] = vox[r];
                    } else {
                        vox[r] = vox[l];
                    }
                }
            }
        }
    }
    let filled = vox.iter().filter(|c| **c != ' ').count();
    if filled == 0 {
        return Err(bad("no block is filled"));
    }
    let smooth = a.int_or("smooth", 3)?.min(12);
    let detail = a.int_or("detail", 3)?.clamp(1, 6) as usize;
    let block_of = |p: V3| -> Option<char> {
        let q = (p - origin) / cell;
        if q.x < 0.0 || q.y < 0.0 || q.z < 0.0 {
            return None;
        }
        let (x, y, z) = (q.x as usize, q.y as usize, q.z as usize);
        if x >= nx || y >= ny || z >= nz {
            return None;
        }
        Some(vox[at(x, y, z)]).filter(|c| *c != ' ')
    };
    let mut m = if smooth == 0 {
        // Blocky: only the faces between a filled block and an empty one.
        let mut m = Mesh::new();
        let dirs: [(i32, i32, i32); 6] = [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)];
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    if vox[at(x, y, z)] == ' ' {
                        continue;
                    }
                    let lo = origin + V3::new(x as f64, y as f64, z as f64) * cell;
                    let b = box_mesh(lo, lo + V3::splat(cell));
                    for (f, d) in [3usize, 5, 4, 2, 1, 0].iter().zip(dirs) {
                        let _ = f;
                        let (ax, ay, az) = (x as i32 + d.0, y as i32 + d.1, z as i32 + d.2);
                        let open = ax < 0 || ay < 0 || az < 0 || ax >= nx as i32 || ay >= ny as i32 || az >= nz as i32 || vox[at(ax as usize, ay as usize, az as usize)] == ' ';
                        if !open {
                            continue;
                        }
                        let dn = V3::new(d.0 as f64, d.1 as f64, d.2 as f64);
                        for bf in 0..b.num_faces() {
                            if b.face_normal(bf).dot(dn) > 0.9 {
                                let base = m.positions.len() as u32;
                                for vi in b.face(bf) {
                                    m.add_vert(b.positions[*vi as usize]);
                                }
                                m.push_face(&[base, base + 1, base + 2, base + 3]);
                            }
                        }
                    }
                }
            }
        }
        crate::ops::weld(&mut m, cell * 1e-6);
        m
    } else {
        // Smooth: sample the blocks on a finer grid, skin it, relax it.
        let fine = cell / detail as f64;
        let pad = 2usize;
        let n = [nx * detail + 2 * pad + 1, ny * detail + 2 * pad + 1, nz * detail + 2 * pad + 1];
        let o = origin - V3::splat(fine * pad as f64) + V3::splat(fine * 0.5);
        let mut g = crate::remesh::Grid::new(n, o, fine);
        for k in 0..n[2] {
            for j in 0..n[1] {
                for i in 0..n[0] {
                    if block_of(g.node(i, j, k)).is_some() {
                        let id = g.idx(i, j, k);
                        g.inside[id] = true;
                    }
                }
            }
        }
        let mut m = crate::remesh::surface_nets(&g);
        crate::ops::smooth(&mut m, smooth * detail as u32, 0.5, false);
        // Keep the base flat on the ground.
        for p in &mut m.positions {
            if p.z < fine {
                p.z = p.z.max(0.0);
            }
        }
        m
    };
    if m.num_faces() == 0 {
        return Err(err("E_GEOMETRY", "voxels: nothing came out"));
    }
    let budget = a.int_or("max_triangles", 2500)? as usize;
    if smooth > 0 && budget >= 200 && m.num_triangles() > budget {
        m = crate::ops::decimate(&m, budget);
        crate::ops::cleanup(&mut m, 1e-16);
    }
    // Colours: each face takes the palette colour of the block under it.
    let mut pal: Vec<(char, [f32; 3])> = vec![];
    if let Some(p) = a.get("palette").and_then(|v| v.as_object()) {
        for (k, v) in p {
            let c = v.as_str().and_then(|t| {
                let t = t.trim_start_matches('#');
                if t.len() != 6 {
                    return None;
                }
                let h = |i: usize| u8::from_str_radix(&t[i..i + 2], 16).ok().map(|b| b as f32 / 255.0);
                Some([h(0)?, h(2)?, h(4)?])
            }).ok_or_else(|| bad(&format!("palette colour for '{k}' must be \"#rrggbb\"")))?;
            pal.push((k.chars().next().unwrap_or('?'), c));
        }
    }
    let mut used: Vec<char> = vox.iter().filter(|c| **c != ' ').cloned().collect();
    used.sort();
    used.dedup();
    let grey = [0.72f32, 0.7, 0.67];
    let colors: Vec<[f32; 3]> = used.iter().map(|c| pal.iter().find(|p| p.0 == *c).map(|p| p.1).unwrap_or(grey)).collect();
    let textured = !pal.is_empty() && used.len() > 1;
    if textured {
        let mut uvs = Vec::with_capacity(m.corners.len());
        for f in 0..m.num_faces() {
            let c = m.face_centroid(f);
            let n = m.face_normal(f);
            let mut ch = None;
            for back in [0.5, 1.0, 0.15, 1.6] {
                ch = block_of(c - n * cell * back);
                if ch.is_some() {
                    break;
                }
            }
            let ci = ch.and_then(|c| used.iter().position(|u| *u == c)).unwrap_or(0);
            for _ in 0..m.face(f).len() {
                uvs.push([(ci as f32 + 0.5) / used.len() as f32, 0.5]);
            }
        }
        m.uvs = uvs;
    }
    let base_color = a.color("color")?.unwrap_or(if textured { [1.0, 1.0, 1.0] } else { colors[0] });
    let name = add_part(s, a, a.str("name")?.unwrap_or("voxels"), m, base_color, if smooth > 0 { Some(60.0) } else { None })?;
    if textured {
        if let Some(ix) = s.scene.index(&name) {
            let block = 8usize;
            let mut img = crate::render::Image { width: (used.len() * block) as u32, height: block as u32, rgb: vec![0; used.len() * block * block * 3] };
            for y in 0..block {
                for (ci, c) in colors.iter().enumerate() {
                    for x in 0..block {
                        let o = (y * used.len() * block + ci * block + x) * 3;
                        for k in 0..3 {
                            img.rgb[o + k] = (c[k].clamp(0.0, 1.0) * 255.0).round() as u8;
                        }
                    }
                }
            }
            let dir = s.base_dir.join("kiln_textures");
            let file = dir.join(format!("{name}_colors.png"));
            if let Ok(png) = img.to_png() {
                if std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, &png)).is_ok() {
                    let mut mat = crate::material::Material::default();
                    mat.texture = crate::material::Texture::load(&file).ok().map(std::sync::Arc::new);
                    s.scene.objects[ix].1.mat = mat;
                }
            }
        }
    }
    done(s, a, &name, json!({
        "blocks": filled,
        "grid": [nx, ny, nz],
        "size": [r3(nx as f64 * cell), r3(ny as f64 * cell), r3(nz as f64 * cell)],
        "note": "x runs across (left to right in every row), y front to back, z up. Layers: the base is at z = 0 and the grid is centred on x and y. Shapes alone: the blocks stay where the shapes put them. Smoothing rounds every corner by about half a block: features one block thick shrink, so make thin parts two blocks thick or lower 'smooth'",
    }))
}

// ------------------------------------------------------------------ rock

/// A chiselled boulder: the hull of scattered points, then flat cuts that leave large planes and hard ridges.
pub fn op_rock(s: &mut Session, a: &Args) -> R {
    no_anchor(a)?;
    let name = a.str("name")?.unwrap_or("rock").to_string();
    let size = match a.get("size") {
        Some(v) if v.is_number() => V3::splat(v.as_f64().unwrap_or(1.0)),
        Some(_) => a.vec3("size")?.unwrap_or(V3::new(1.2, 1.0, 0.8)),
        None => V3::new(1.2, 1.0, 0.8),
    };
    if size.min_element() <= 0.0 {
        return Err(err("E_PARAM", "rock: 'size' must be positive"));
    }
    let mut rng = Rng(a.int_or("seed", 1)? as u64 * 0x9E37_79B9 + 77);
    let points = a.int_or("points", 26)?.clamp(8, 400) as usize;
    let cuts = a.int_or("cuts", 7)?.min(60) as usize;
    let rough = a.num_or("roughness", 0.35)?.clamp(0.0, 0.9);
    let sink = a.num_or("sink", 0.18)?.clamp(0.0, 0.8);
    // Points on a lumpy ellipsoid, or a drawn front outline given depth; the hull of them is the raw stone.
    let outline = if a.has("outline") { Some(crate::handlers::points2(a, "outline")?) } else { None };
    let pts: Vec<V3> = match &outline {
        Some(o) => {
            if o.len() < 3 {
                return Err(err("E_PARAM", "rock: 'outline' needs at least 3 [x, z] points: the stone's silhouette seen from the front"));
            }
            let (mut lo, mut hi) = ((f64::MAX, f64::MAX), (f64::MIN, f64::MIN));
            for p in o {
                lo = (lo.0.min(p.0), lo.1.min(p.1));
                hi = (hi.0.max(p.0), hi.1.max(p.1));
            }
            let (cx, cz) = ((lo.0 + hi.0) * 0.5, (lo.1 + hi.1) * 0.5);
            let depth = a.num_or("depth", (hi.0 - lo.0).min(hi.1 - lo.1) * 0.9)?.max(1e-6);
            let mut v = Vec::new();
            for p in o {
                // The outline itself sits near the middle depth; smaller copies of it make the front and back faces.
                v.push(V3::new(p.0, depth * rng.range(-0.22, 0.22), p.1));
                for side in [-1.0, 1.0] {
                    let k = rng.range(0.45, 0.75);
                    v.push(V3::new(cx + (p.0 - cx) * k, side * depth * rng.range(0.27, 0.46), cz + (p.1 - cz) * k));
                }
            }
            // Two or three high points on the front and on the back: the faces fan out from them as several
            // medium planes, where a flat cap would read as one sawn-off face.
            let (hw, hh) = ((hi.0 - lo.0) * 0.5, (hi.1 - lo.1) * 0.5);
            for side in [-1.0, 1.0] {
                for _ in 0..(2 + (rng.range(0.0, 1.0) > 0.5) as usize) {
                    v.push(V3::new(cx + hw * rng.range(-0.38, 0.38), side * depth * rng.range(0.44, 0.5), cz + hh * rng.range(-0.38, 0.38)));
                }
            }
            v
        }
        None => (0..points).map(|_| rng.unit() * rng.range(1.0 - rough, 1.0) * size * 0.5).collect(),
    };
    let cuts = if outline.is_some() && !a.has("cuts") { 14 } else { cuts };
    // With an outline the stone's size is the outline's, whatever `size` says: cracks and moss scale with it.
    let size = match pts.iter().fold(None, |b: Option<(V3, V3)>, p| Some(b.map_or((*p, *p), |(l, h)| (l.min(*p), h.max(*p))))) {
        Some((l, h)) if outline.is_some() => (h - l).max(V3::splat(1e-6)),
        _ => size,
    };
    let sink = if outline.is_some() && !a.has("sink") { 0.0 } else { sink };
    let mut m = crate::boolean::convex_hull(&pts).map_err(|e| err("E_GEOMETRY", e))?;
    // Chisel: each cut removes a corner and leaves one large flat face.
    for ci in 0..cuts {
        let mut n = rng.unit();
        n.z = n.z.abs() * 0.8 + 0.05;
        // With an outline, cuts past the ninth chip single corners off the front and back: small ledges and
        // facets that make a knobbly boulder, where more big planes would only replace the earlier ones.
        let chip = outline.is_some() && ci >= 9 && !m.positions.is_empty();
        if chip {
            let c = m.positions.iter().fold(V3::ZERO, |a, p| a + *p) / m.positions.len() as f64;
            let v = m.positions[(rng.range(0.0, 1.0) * m.positions.len() as f64) as usize % m.positions.len()];
            n = (v - c).normalize_or_zero();
            n.y = if n.y < 0.0 { -1.0 } else { 1.0 } * n.y.abs().max(0.55);
        } else if outline.is_some() {
            // Keep the drawn silhouette: chisel only the faces that look toward the front and the back.
            n = V3::new(n.x * 1.5, if n.y < 0.0 { -1.0 } else { 1.0 }, n.z * 1.5);
        }
        let n = n.normalize();
        let reach = m.positions.iter().map(|p| p.dot(n)).fold(f64::MIN, f64::max);
        let depth = reach * if chip { rng.range(0.9, 0.96) } else if outline.is_some() { rng.range(0.86, 0.95) } else { rng.range(0.72, 0.93) };
        if let Ok(t) = crate::boolean::trim(&m, n * depth, -n) {
            if t.num_faces() >= 4 {
                m = t;
            }
        }
    }
    // Without an outline the stone is brought back to the size asked for: chiselling makes it smaller.
    if outline.is_none() {
        if let Some((l, h)) = m.bbox() {
            let (c, d) = ((l + h) * 0.5, (h - l).max(V3::splat(1e-9)));
            for p in &mut m.positions {
                *p = V3::new((p.x - c.x) * size.x / d.x, (p.y - c.y) * size.y / d.y, (p.z - c.z) * size.z / d.z);
            }
        }
    }
    // Blocks: the stone as several lumps grown out of one core, each with its own planes, so deep creases run
    // where they meet and the outline is knobbly. Still one closed solid.
    let blocks = a.int_or("blocks", 1)?.clamp(1, 8) as usize;
    if let (Some(o), true) = (&outline, blocks > 1) {
        let n = o.len() as f64;
        let (cx, cz) = (o.iter().map(|p| p.0).sum::<f64>() / n, o.iter().map(|p| p.1).sum::<f64>() / n);
        let depth = size.y;
        let span = size.x.max(size.z);
        // The core: the chiselled stone, pulled in a little so the lumps stand proud of it.
        for p in &mut m.positions {
            *p = V3::new(cx + (p.x - cx) * 0.9, p.y * 0.8, cz + (p.z - cz) * 0.9);
        }
        // Seeds spread over the outline; each lump is the part of the outline nearest its seed, a little overgrown.
        let inside = |x: f64, z: f64| {
            let mut c = false;
            for i in 0..o.len() {
                let (a, b) = (o[i], o[(i + 1) % o.len()]);
                if (a.1 > z) != (b.1 > z) && x < (b.0 - a.0) * (z - a.1) / (b.1 - a.1) + a.0 {
                    c = !c;
                }
            }
            c
        };
        let mut seeds: Vec<(f64, f64)> = Vec::new();
        let mut tries = 0;
        while seeds.len() < blocks && tries < 400 {
            tries += 1;
            let q = (cx + rng.range(-0.5, 0.5) * size.x, cz + rng.range(-0.5, 0.5) * size.z);
            let gap = span * (0.9 - tries as f64 * 0.002) / (blocks as f64).sqrt();
            if inside(q.0, q.1) && seeds.iter().all(|s| ((s.0 - q.0).powi(2) + (s.1 - q.1).powi(2)).sqrt() > gap) {
                seeds.push(q);
            }
        }
        for (i, sd) in seeds.iter().enumerate() {
            let mut poly: Vec<(f64, f64)> = o.clone();
            for (j, ot) in seeds.iter().enumerate() {
                if i == j {
                    continue;
                }
                // Keep the side of the bisector nearer this seed, pushed out so neighbours overlap.
                let (nx, nz) = (ot.0 - sd.0, ot.1 - sd.1);
                let l = (nx * nx + nz * nz).sqrt().max(1e-9);
                let (nx, nz) = (nx / l, nz / l);
                let lim = (sd.0 + ot.0) * 0.5 * nx + (sd.1 + ot.1) * 0.5 * nz + span * 0.12;
                let mut out: Vec<(f64, f64)> = Vec::new();
                for k in 0..poly.len() {
                    let (p, q) = (poly[k], poly[(k + 1) % poly.len()]);
                    let (dp, dq) = (p.0 * nx + p.1 * nz - lim, q.0 * nx + q.1 * nz - lim);
                    if dp <= 0.0 {
                        out.push(p);
                    }
                    if (dp < 0.0) != (dq < 0.0) && (dp - dq).abs() > 1e-12 {
                        let t = dp / (dp - dq);
                        out.push((p.0 + (q.0 - p.0) * t, p.1 + (q.1 - p.1) * t));
                    }
                }
                poly = out;
            }
            if poly.len() < 3 {
                continue;
            }
            let (bx, bz) = (poly.iter().map(|p| p.0).sum::<f64>() / poly.len() as f64, poly.iter().map(|p| p.1).sum::<f64>() / poly.len() as f64);
            let (d, shift) = (depth * rng.range(0.88, 1.04), depth * rng.range(-0.04, 0.04));
            let mut v = Vec::new();
            for p in &poly {
                v.push(V3::new(p.0, shift + d * rng.range(-0.15, 0.15), p.1));
                for side in [-1.0, 1.0] {
                    let k = rng.range(0.62, 0.85);
                    v.push(V3::new(bx + (p.0 - bx) * k, shift + side * d * rng.range(0.4, 0.5), bz + (p.1 - bz) * k));
                }
            }
            let Ok(mut b) = crate::boolean::convex_hull(&v) else { continue };
            for _ in 0..3 {
                let u = rng.unit();
                let nrm = V3::new(u.x * 0.9, if u.y < 0.0 { -1.0 } else { 1.0 }, u.z.abs() * 0.7 + 0.05).normalize();
                let c0 = V3::new(bx, shift, bz);
                let reach = b.positions.iter().map(|p| (*p - c0).dot(nrm)).fold(f64::MIN, f64::max);
                if let Ok(t) = crate::boolean::trim(&b, c0 + nrm * reach * rng.range(0.75, 0.92), -nrm) {
                    if t.num_faces() >= 4 {
                        b = t;
                    }
                }
            }
            match crate::boolean::boolean(&m, &b, crate::boolean::BoolOp::Union) {
                Ok(u) if u.num_faces() >= 4 => m = u,
                _ => {}
            }
        }
        m = crate::ops::merge_coplanar(&m, 0.5);
    }
    // Cracks: V-shaped notches cut into the stone, so the outline is not a convex gem.
    let cracks = a.int_or("cracks", 0)?.clamp(0, 12) as usize;
    let mut wedges: Vec<Mesh> = Vec::new();
    let big = size.max_element();
    for _ in 0..cracks {
        // A crease across one of the large faces: pick the face by area, among those a viewer sees.
        let mut best: Option<(f64, V3, V3, f64)> = None;
        for f in 0..m.num_faces() {
            let fnm = m.face_normal(f);
            if (outline.is_some() && fnm.y > -0.25) || fnm.z < -0.3 {
                continue;
            }
            let vs: Vec<V3> = m.face(f).iter().map(|&v| m.positions[v as usize]).collect();
            let c = vs.iter().copied().sum::<V3>() / vs.len() as f64;
            let area: f64 = (1..vs.len() - 1).map(|k| (vs[k] - vs[0]).cross(vs[k + 1] - vs[0]).length() * 0.5).sum();
            let span = vs.iter().map(|p| (*p - c).length()).fold(0.0, f64::max);
            let score = area * rng.range(0.5, 1.0);
            if best.map_or(true, |b| score > b.0) {
                best = Some((score, c, fnm, span));
            }
        }
        let Some((_, c, n, span)) = best else { break };
        let side = if n.z.abs() > 0.9 { V3::X } else { V3::Z };
        let (u, v) = (n.cross(side).normalize(), n.cross(n.cross(side)).normalize());
        let ang = rng.range(0.0, std::f64::consts::PI);
        let t = u * ang.cos() + v * ang.sin();
        let w = n.cross(t).normalize();
        // A crack is a narrow, sharp V with a kink in it: two thin wedges meeting at a point on the face.
        let (wid, depth) = (big * rng.range(0.007, 0.011), big * rng.range(0.03, 0.045));
        let p = c + w * span * rng.range(-0.25, 0.25);
        let out = n * big * 0.02;
        let kink = rng.range(0.35, 0.7) * if rng.range(0.0, 1.0) < 0.5 { -1.0 } else { 1.0 };
        for (dir, len) in [(t, span * rng.range(0.8, 1.3)), ((-t * kink.cos() + w * kink.sin()).normalize(), span * rng.range(0.7, 1.2))] {
            let ww = n.cross(dir).normalize();
            // Blunt at the kink so the two halves join, a point at the far end.
            let pts = [p + out - dir * wid + ww * wid, p + out - dir * wid - ww * wid, p - n * depth - dir * wid * 0.5, p + out + dir * len * 0.7 + ww * wid * 0.8, p + out + dir * len * 0.7 - ww * wid * 0.8, p - n * depth * 0.8 + dir * len * 0.7, p + out + dir * len];
            if let Ok(wedge) = crate::boolean::convex_hull(&pts) {
                if let Ok(cut) = crate::boolean::boolean(&m, &wedge, crate::boolean::BoolOp::Difference) {
                    if cut.num_faces() >= 4 {
                        m = cut;
                        wedges.push(wedge);
                    }
                }
            }
        }
    }
    // Sit it in the ground: cut the underside flat and rest it on z = 0.
    let (lo, hi) = m.bbox().unwrap_or((V3::ZERO, V3::ZERO));
    let floor = lo.z + (hi.z - lo.z) * sink;
    if sink > 0.0 {
        if let Ok(t) = crate::boolean::trim(&m, V3::new(0.0, 0.0, floor), V3::Z) {
            if t.num_faces() >= 4 {
                m = t;
            }
        }
    }
    let base = m.bbox().map_or(0.0, |b| b.0.z);
    for p in &mut m.positions {
        p.z -= base;
    }
    let mut m = crate::ops::merge_coplanar(&m, 0.5);
    let tones = a.bool_or("tones", true)?;
    let moss = a.num_or("moss", 0.0)?.clamp(0.0, 1.0);
    let color = a.color("color")?.unwrap_or([0.5, 0.5, 0.47]);
    if tones {
        // One closed stone with a tone map: every plane its own grey, paler where it looks up, darker toward the
        // ground, crack insides near black, and moss creeping over the upward corners. No extra triangles.
        let eps = big * 1e-5;
        let bvs: Vec<crate::bvh::Bvh> = wedges.iter_mut().map(|w| {
            for p in &mut w.positions {
                p.z -= base;
            }
            crate::bvh::Bvh::build(w)
        }).collect();
        let nf = m.num_faces();
        let mut vn = vec![V3::ZERO; m.positions.len()];
        let mut fdark = vec![false; nf];
        for f in 0..nf {
            let vs: Vec<V3> = m.face(f).iter().map(|&v| m.positions[v as usize]).collect();
            let c = vs.iter().copied().sum::<V3>() / vs.len() as f64;
            fdark[f] = bvs.iter().any(|b| b.closest(c).map_or(false, |h| h.dist <= eps));
            let area: f64 = (1..vs.len() - 1).map(|k| (vs[k] - vs[0]).cross(vs[k + 1] - vs[0]).length() * 0.5).sum();
            if !fdark[f] {
                let n = m.face_normal(f) * area;
                for &v in m.face(f) {
                    vn[v as usize] += n;
                }
            }
        }
        let top = m.bbox().map_or(1.0, |b| b.1.z).max(1e-9);
        let (ph, fr) = (rng.range(0.0, 6.283), 5.5 / big.max(1e-9));
        let noise = |p: V3| 0.5 + 0.25 * ((p.x * fr + ph).sin() * (p.y * fr * 1.3 + ph * 2.1).cos() + (p.z * fr * 1.7 + ph * 0.7).sin());
        let thresh = 1.0 - moss * 0.75;
        let mut uvs = Vec::with_capacity(m.corners.len());
        for f in 0..nf {
            let n = m.face_normal(f);
            let plane = TONE_BASE + 0.1 * n.z + rng.range(-0.11, 0.11);
            for &v in m.face(f) {
                let p = m.positions[v as usize];
                if fdark[f] {
                    uvs.push([0.03, 0.04]);
                    continue;
                }
                let h = (p.z / top / 0.3).clamp(0.0, 1.0);
                let ground = -0.17 * (1.0 - h * h * (3.0 - 2.0 * h));
                let up = vn[v as usize].normalize_or_zero().z;
                let mix = if moss > 0.0 { (0.5 + (up - thresh) * 1.5 + (noise(p) - 0.5) * 0.7).clamp(0.04, 0.96) } else { 0.04 };
                uvs.push([(plane + ground).clamp(0.08, 0.97) as f32, mix as f32]);
            }
        }
        m.uvs = uvs;
        let tris = m.num_triangles();
        let made = add_part(s, a, &name, m, color, None)?;
        let toned = tone_map(s, &made, color, a.color("moss_color")?.unwrap_or([0.36, 0.5, 0.22]));
        let extra = json!({"triangles": tris, "one_closed_object": true, "tones": toned,
            "method": "hull of scattered points, then flat chisel cuts; flat shaded so the planes read. Colour comes from a small tone map texture: each plane its own grey, darker toward the ground, crack insides dark, moss over the upward corners. No triangles are spent on colour",
            "next": "another `seed` gives another stone; `cuts` adds planes, `outline` takes the stone's silhouette from the picture as [x, z] points, `cracks` adds shallow V-shaped creases, `moss` 0 to 1 sets how far the moss comes down, `roughness` makes it lumpier, `size` sets the proportions. Stack or `boolean` union two or three for an outcrop. Keep it flat shaded. \"tones\": false gives plain flat colours with moss and cracks as separate objects."});
        return done(s, a, &made, extra);
    }
    // The inside of each crack becomes a dark object of its own, so a crack reads as a dark line, not a pale strip.
    let mut crack_mesh = Mesh::new();
    if !wedges.is_empty() {
        let eps = big * 1e-5;
        let bvs: Vec<crate::bvh::Bvh> = wedges.iter_mut().map(|w| {
            for p in &mut w.positions {
                p.z -= base;
            }
            crate::bvh::Bvh::build(w)
        }).collect();
        let dark: Vec<bool> = (0..m.num_faces()).map(|f| {
            let vs = m.face(f);
            let c = vs.iter().map(|&v| m.positions[v as usize]).sum::<V3>() / vs.len() as f64;
            bvs.iter().any(|b| b.closest(c).map_or(false, |h| h.dist <= eps))
        }).collect();
        if dark.iter().any(|d| *d) && !dark.iter().all(|d| *d) {
            crack_mesh = m.clone();
            crack_mesh.retain_faces(|f| dark[f]);
            crack_mesh.compact();
            m.retain_faces(|f| !dark[f]);
            m.compact();
        }
    }
    // Moss: the upward faces again, lifted a little, as a separate coloured layer.
    let mut moss_mesh = Mesh::new();
    if moss > 0.0 {
        // The upward faces themselves become the moss object: no second layer, no extra triangles, no flicker.
        let area = |f: usize| -> f64 {
            let vs: Vec<V3> = m.face(f).iter().map(|&v| m.positions[v as usize]).collect();
            (1..vs.len() - 1).map(|k| (vs[k] - vs[0]).cross(vs[k + 1] - vs[0]).length() * 0.5).sum()
        };
        // Moss sits on the small upward ledges and chips first, never as one green cap: smallest faces first,
        // up to a share of the whole surface.
        let total: f64 = (0..m.num_faces()).map(area).sum();
        let mut cand: Vec<(f64, usize)> = (0..m.num_faces()).filter(|&f| m.face_normal(f).z > 1.0 - moss * 0.75).map(|f| (area(f), f)).collect();
        cand.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut green = vec![false; m.num_faces()];
        let mut used = 0.0;
        for (ar, f) in cand {
            if used + ar > total * moss * 0.3 && used > 0.0 {
                break;
            }
            green[f] = true;
            used += ar;
        }
        if green.iter().any(|g| *g) && !green.iter().all(|g| *g) {
            moss_mesh = m.clone();
            moss_mesh.retain_faces(|f| green[f]);
            moss_mesh.compact();
            m.retain_faces(|f| !green[f]);
            m.compact();
        }
    }
    let mossy = !moss_mesh.positions.is_empty();
    let tris = m.num_triangles();
    let made = add_part(s, a, &name, m, color, None)?;
    let mut extra = json!({"triangles": tris, "method": "hull of scattered points, then flat chisel cuts; flat shaded so the planes read",
        "next": "another `seed` gives another stone; `cuts` adds planes, `outline` takes the stone's silhouette from the picture as [x, z] points, `cracks` adds shallow V-shaped creases, `roughness` makes it lumpier, `size` sets the proportions. Stack or `boolean` union two or three for an outcrop. Keep it flat shaded."});
    if !crack_mesh.positions.is_empty() {
        let cn = add_part(s, a, &format!("{name}_cracks"), crack_mesh, [color[0] * 0.38, color[1] * 0.38, color[2] * 0.36], None)?;
        for n in [&cn, &made] {
            if let Some(i) = s.scene.index(n) {
                s.scene.objects[i].1.mat.double_sided = true;
            }
        }
        extra["cracks_object"] = json!(cn);
    }
    if mossy {
        let mn = add_part(s, a, &format!("{name}_moss"), moss_mesh, a.color("moss_color")?.unwrap_or([0.36, 0.5, 0.22]), None)?;
        if let Some(i) = s.scene.index(&mn) {
            s.scene.objects[i].1.mat.double_sided = true;
        }
        extra["moss_object"] = json!(mn);
        if let Some(i) = s.scene.index(&made) {
            s.scene.objects[i].1.mat.double_sided = true;
        }
    }
    done(s, a, &made, extra)
}
