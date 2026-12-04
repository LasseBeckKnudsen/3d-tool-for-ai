//! Session state and the operation dispatcher. A session is a scene (named objects)
//! plus the log of operations that built it. Operations are plain JSON objects:
//! `{"op": "box", "name": "body", "size": [2, 1, 1]}`.

use crate::analysis::{self, v3json, Report};
use crate::mesh::{Mesh, V3};
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct KilnError {
    pub code: &'static str,
    pub message: String,
    pub hint: Option<String>,
}

impl KilnError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        KilnError { code, message: message.into(), hint: None }
    }
    pub fn hint(mut self, h: impl Into<String>) -> Self {
        self.hint = Some(h.into());
        self
    }
    pub fn to_json(&self) -> Value {
        let mut v = json!({"code": self.code, "message": self.message});
        if let Some(h) = &self.hint {
            v["hint"] = json!(h);
        }
        v
    }
}

pub type R = Result<Value, KilnError>;

#[derive(Clone)]
pub struct Object {
    pub mesh: Arc<Mesh>,
    pub color: Option<[f32; 3]>,
    /// Smooth shading: faces meeting at less than this angle (degrees) share normals. None is flat.
    pub shade: Option<f64>,
    pub mat: crate::material::Material,
}

#[derive(Clone, Default)]
pub struct Scene {
    pub objects: Vec<(String, Object)>,
    /// Acceptance checks per object name ("" for the whole scene), set with `spec`.
    pub specs: Vec<(String, Value)>,
    /// Triangle budget for the whole model, set with `budget`.
    pub budget: Option<u64>,
    /// The agent's reason for that number.
    pub budget_why: Option<String>,
}

impl Scene {
    pub fn index(&self, name: &str) -> Option<usize> {
        self.objects.iter().position(|(n, _)| n == name)
    }
    pub fn names(&self) -> Vec<String> {
        self.objects.iter().map(|(n, _)| n.clone()).collect()
    }
    pub fn color_of(&self, i: usize) -> [f32; 3] {
        self.objects[i].1.color.unwrap_or(crate::render::PALETTE[i % crate::render::PALETTE.len()])
    }
}

pub struct Session {
    pub scene: Scene,
    /// Every successful mutating operation, in order. Replaying it rebuilds the scene.
    pub log: Vec<Value>,
    /// Scene snapshots taken before each log entry (cheap: meshes are shared).
    history: Vec<Scene>,
    /// Relative paths in import, export and render resolve against this directory.
    pub base_dir: PathBuf,
    render_counter: u32,
    /// Where pictures without a path go; beside the project file when there is one.
    pub render_dir: Option<PathBuf>,
    /// Named scene snapshots (`checkpoint` / `restore`).
    pub checkpoints: Vec<(String, Scene)>,
    /// Issue codes last reported per object, used to tell an agent what a step broke.
    health: RefCell<HashMap<String, (bool, Vec<String>)>>,
    /// Pictures and exports made so far, to say when one no longer matches the model.
    pub outputs: Vec<crate::track::Output>,
}

/// A point in the session's history that `rollback` can return to.
pub struct Mark {
    scene: Scene,
    log: usize,
    history: usize,
}

/// Parameter description used for validation and for the generated documentation.
pub struct P {
    pub name: &'static str,
    pub ty: &'static str,
    pub req: bool,
    pub default: &'static str,
    pub doc: &'static str,
}

pub const fn req(name: &'static str, ty: &'static str, doc: &'static str) -> P {
    P { name, ty, req: true, default: "", doc }
}
pub const fn opt(name: &'static str, ty: &'static str, default: &'static str, doc: &'static str) -> P {
    P { name, ty, req: false, default, doc }
}

pub struct OpDef {
    pub name: &'static str,
    pub group: &'static str,
    pub summary: &'static str,
    pub params: &'static [P],
    /// Creates an object: also accepts the shared placement parameters.
    pub creates: bool,
    pub mutates: bool,
    pub run: fn(&mut Session, &Args) -> R,
    pub example: &'static str,
}

pub const CREATE_PARAMS: &[P] = &[
    opt("name", "string", "auto", "Unique object name. Auto-generated (e.g. box_1) when omitted; the result reports it."),
    opt("at", "vec3", "[0,0,0]", "Where the shape's own origin goes (translation applied last). What that origin is depends on the shape, so use `anchor` \"center\" or \"bottom\" to place by the bounding box."),
    opt("rotate", "vec3", "[0,0,0]", "Rotation in degrees about X, then Y, then Z, applied before placement."),
    opt("anchor", "string", "origin", "origin: keep the shape's native origin. bottom: centre it in X/Y and rest its lowest point on `at`. center: put its bounding-box centre on `at`. top, left, right, front, back: put the middle of that side on `at`."),
    opt("color", "color", "auto", "[r,g,b] in 0..1 or \"#rrggbb\". Used in renders and glTF/PLY export."),
    opt("replace", "boolean", "false", "Overwrite an existing object of the same name instead of failing."),
];

pub struct Args<'a> {
    pub op: &'static str,
    pub map: &'a Map<String, Value>,
}

impl<'a> Args<'a> {
    fn bad(&self, key: &str, want: &str) -> KilnError {
        KilnError::new("E_PARAM", format!("{}: parameter '{key}' must be {want}, got {}", self.op, self.map.get(key).map(|v| v.to_string()).unwrap_or_default()))
    }
    pub fn get(&self, key: &str) -> Option<&'a Value> {
        self.map.get(key).filter(|v| !v.is_null())
    }
    pub fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
    pub fn num(&self, key: &str) -> Result<Option<f64>, KilnError> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => v.as_f64().filter(|f| f.is_finite()).map(Some).ok_or_else(|| self.bad(key, "a number")),
        }
    }
    pub fn num_or(&self, key: &str, d: f64) -> Result<f64, KilnError> {
        Ok(self.num(key)?.unwrap_or(d))
    }
    pub fn num_req(&self, key: &str) -> Result<f64, KilnError> {
        self.num(key)?.ok_or_else(|| KilnError::new("E_MISSING_PARAM", format!("{}: missing required parameter '{key}'", self.op)))
    }
    /// A number that must be greater than zero.
    pub fn pos(&self, key: &str, d: f64) -> Result<f64, KilnError> {
        let v = self.num_or(key, d)?;
        if v <= 0.0 {
            return Err(KilnError::new("E_PARAM", format!("{}: '{key}' must be greater than 0, got {v}", self.op)));
        }
        Ok(v)
    }
    pub fn int_or(&self, key: &str, d: u32) -> Result<u32, KilnError> {
        match self.get(key) {
            None => Ok(d),
            Some(v) => v.as_u64().map(|u| u.min(u32::MAX as u64) as u32).ok_or_else(|| self.bad(key, "a non-negative integer")),
        }
    }
    pub fn bool_or(&self, key: &str, d: bool) -> Result<bool, KilnError> {
        match self.get(key) {
            None => Ok(d),
            Some(v) => v.as_bool().ok_or_else(|| self.bad(key, "true or false")),
        }
    }
    pub fn str(&self, key: &str) -> Result<Option<&'a str>, KilnError> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => v.as_str().map(Some).ok_or_else(|| self.bad(key, "a string")),
        }
    }
    pub fn str_req(&self, key: &str) -> Result<&'a str, KilnError> {
        self.str(key)?.ok_or_else(|| KilnError::new("E_MISSING_PARAM", format!("{}: missing required parameter '{key}'", self.op)))
    }
    pub fn vec3(&self, key: &str) -> Result<Option<V3>, KilnError> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => parse_vec3(v).map(Some).ok_or_else(|| self.bad(key, "[x, y, z]")),
        }
    }
    /// A vec3, or a single number meaning the same value on all three axes.
    pub fn vec3_or_scalar(&self, key: &str) -> Result<Option<V3>, KilnError> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => v.as_f64().map(V3::splat).or_else(|| parse_vec3(v)).map(Some).ok_or_else(|| self.bad(key, "a number or [x, y, z]")),
        }
    }
    pub fn axis(&self, key: &str, d: usize) -> Result<usize, KilnError> {
        match self.str(key)? {
            None => Ok(d),
            Some("x") | Some("X") => Ok(0),
            Some("y") | Some("Y") => Ok(1),
            Some("z") | Some("Z") => Ok(2),
            Some(_) => Err(self.bad(key, "\"x\", \"y\" or \"z\"")),
        }
    }
    pub fn strings(&self, key: &str) -> Result<Option<Vec<String>>, KilnError> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(vec![s.clone()])),
            Some(Value::Array(a)) => a.iter().map(|v| v.as_str().map(String::from)).collect::<Option<Vec<_>>>().map(Some).ok_or_else(|| self.bad(key, "a list of strings")),
            Some(_) => Err(self.bad(key, "a list of strings")),
        }
    }
    pub fn color(&self, key: &str) -> Result<Option<[f32; 3]>, KilnError> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::String(s)) => {
                let h = s.trim_start_matches('#');
                if h.len() == 6 {
                    if let Ok(n) = u32::from_str_radix(h, 16) {
                        return Ok(Some([((n >> 16) & 255) as f32 / 255.0, ((n >> 8) & 255) as f32 / 255.0, (n & 255) as f32 / 255.0]));
                    }
                }
                Err(self.bad(key, "[r, g, b] in 0..1 or \"#rrggbb\""))
            }
            Some(v) => parse_vec3(v)
                .map(|c| Some([c.x.clamp(0.0, 1.0) as f32, c.y.clamp(0.0, 1.0) as f32, c.z.clamp(0.0, 1.0) as f32]))
                .ok_or_else(|| self.bad(key, "[r, g, b] in 0..1 or \"#rrggbb\"")),
        }
    }
}

pub fn parse_vec3(v: &Value) -> Option<V3> {
    let a = v.as_array().filter(|a| a.len() == 3)?;
    let p = V3::new(a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?);
    p.is_finite().then_some(p)
}

fn levenshtein(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i];
        for j in 1..=b.len() {
            cur.push((prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + (a[i - 1] != b[j - 1]) as usize));
        }
        prev = cur;
    }
    prev[b.len()]
}

pub fn closest<'a>(name: &str, options: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    options.map(|o| (levenshtein(name, o), o)).filter(|(d, o)| *d <= (o.len().max(name.len()) / 2).max(2)).min_by_key(|(d, _)| *d).map(|(_, o)| o)
}

impl Session {
    pub fn new(base_dir: PathBuf) -> Self {
        Session { scene: Scene::default(), log: Vec::new(), history: Vec::new(), base_dir, render_counter: 0, render_dir: None, checkpoints: Vec::new(), health: RefCell::new(HashMap::new()), outputs: Vec::new() }
    }

    pub fn resolve(&self, path: &str) -> PathBuf {
        let p = PathBuf::from(path);
        let p = if p.is_absolute() { p } else { self.base_dir.join(p) };
        // Tidy "work/../out/x.png" into "out/x.png" so reported paths read plainly.
        let mut out = PathBuf::new();
        for c in p.components() {
            match c {
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir if out.file_name().map_or(false, |n| n != "..") => {
                    out.pop();
                }
                other => out.push(other.as_os_str()),
            }
        }
        if out.as_os_str().is_empty() { PathBuf::from(".") } else { out }
    }

    pub fn next_render_path(&mut self) -> PathBuf {
        // Pictures without a path collect in one folder beside the work, not loose in it.
        let dir = self.render_dir.clone().unwrap_or_else(|| self.base_dir.join("kiln_renders"));
        let dir = if std::fs::create_dir_all(&dir).is_ok() { dir } else { self.base_dir.clone() };
        // Every call is its own process, so number past the files already there.
        loop {
            self.render_counter += 1;
            let p = dir.join(format!("kiln_render_{:03}.png", self.render_counter));
            if !p.exists() || self.render_counter > 9999 {
                return p;
            }
        }
    }

    pub fn not_found(&self, name: &str) -> KilnError {
        let names = self.scene.names();
        let mut e = KilnError::new("E_NOT_FOUND", format!("no object named '{name}'"));
        e.hint = Some(match closest(name, names.iter().map(|s| s.as_str())) {
            Some(c) => format!("did you mean '{c}'? Objects in the scene: {}", names.join(", ")),
            None if names.is_empty() => "the scene is empty; create an object first (e.g. {\"op\":\"box\"})".into(),
            None => format!("objects in the scene: {}", names.join(", ")),
        });
        e
    }

    pub fn mesh(&self, name: &str) -> Result<&Mesh, KilnError> {
        self.scene.index(name).map(|i| &*self.scene.objects[i].1.mesh).ok_or_else(|| self.not_found(name))
    }

    pub fn mesh_mut(&mut self, name: &str) -> Result<&mut Mesh, KilnError> {
        match self.scene.index(name) {
            Some(i) => Ok(Arc::make_mut(&mut self.scene.objects[i].1.mesh)),
            None => Err(self.not_found(name)),
        }
    }

    pub fn set_mesh(&mut self, name: &str, mesh: Mesh) -> Result<(), KilnError> {
        match self.scene.index(name) {
            Some(i) => {
                self.scene.objects[i].1.mesh = Arc::new(mesh);
                Ok(())
            }
            None => Err(self.not_found(name)),
        }
    }

    pub fn remove(&mut self, name: &str) -> Result<Object, KilnError> {
        match self.scene.index(name) {
            Some(i) => Ok(self.scene.objects.remove(i).1),
            None => Err(self.not_found(name)),
        }
    }

    pub fn unique_name(&self, prefix: &str) -> String {
        (1..).map(|i| format!("{prefix}_{i}")).find(|n| self.scene.index(n).is_none()).unwrap()
    }

    /// Add an object, failing on a name clash unless `replace` is set.
    pub fn add(&mut self, name: Option<&str>, prefix: &str, mesh: Mesh, color: Option<[f32; 3]>, replace: bool) -> Result<String, KilnError> {
        let name = match name {
            Some(n) if n.trim().is_empty() => return Err(KilnError::new("E_PARAM", "object name must not be empty")),
            Some(n) => n.to_string(),
            None => self.unique_name(prefix),
        };
        let mut obj = Object { mesh: Arc::new(mesh), color, shade: None, mat: Default::default() };
        match self.scene.index(&name) {
            Some(i) if replace => {
                obj.shade = self.scene.objects[i].1.shade;
                obj.mat = self.scene.objects[i].1.mat.clone();
                self.scene.objects[i].1 = obj
            }
            Some(_) => {
                return Err(KilnError::new("E_EXISTS", format!("an object named '{name}' already exists"))
                    .hint("pick another name, pass \"replace\": true, or omit the name to get a generated one"))
            }
            None => self.scene.objects.push((name.clone(), obj)),
        }
        Ok(name)
    }

    pub fn report(&self, name: &str, full: bool) -> Result<Report, KilnError> {
        let m = self.mesh(name)?;
        let opt = analysis::Options { self_intersections: full || m.num_triangles() <= 30_000, max_samples: if full { 8 } else { 0 } };
        Ok(analysis::analyze(m, &opt))
    }

    /// Compact health summary of an object, attached to every mutating result.
    pub fn brief(&self, name: &str) -> Value {
        match self.report(name, false) {
            Ok(r) => {
                let codes = r.issues.iter().filter(|i| i.severity != "info").map(|i| i.code.to_string()).collect();
                self.health.borrow_mut().insert(name.to_string(), (r.watertight, codes));
                let mut v = r.brief();
                if let Some(i) = self.scene.index(name) {
                    let (m, o) = (&self.scene.objects[i].1.mesh, &self.scene.objects[i].1);
                    v["triangles"] = json!(m.num_triangles());
                    if m.has_uvs() {
                        v["uvs"] = json!(true);
                    }
                    if let Some(a) = o.shade {
                        v["shade_smooth_angle"] = json!(a);
                    }
                    let tags = m.tag_counts();
                    if !tags.is_empty() {
                        v["face_names"] = json!(tags.iter().map(|(n, c)| format!("{n}:{c}")).collect::<Vec<_>>());
                    }
                }
                v
            }
            Err(_) => Value::Null,
        }
    }

    pub fn mark(&self) -> Mark {
        Mark { scene: self.scene.clone(), log: self.log.len(), history: self.history.len() }
    }
    pub fn rollback(&mut self, m: Mark) {
        self.scene = m.scene;
        self.log.truncate(m.log);
        self.history.truncate(m.history);
    }

    // ---------------------------------------------------------------- execution

    /// Run one operation. Mutating operations are logged and can be undone.
    pub fn exec(&mut self, op: &Value) -> R {
        let dir = self.base_dir.clone();
        let r = self.exec_inner(op);
        if let Ok(v) = &r {
            crate::track::note(self, op, v);
        }
        r.map_err(|mut e| {
            if e.code == "E_IO" && e.hint.is_none() && e.message.contains("cannot read") {
                e.hint = Some(format!("relative paths are taken from the --dir folder, here '{}' (the current directory when --dir is not given), not from where the project file is. Use a path relative to that folder or an absolute path", dir.display()));
            }
            e
        })
    }

    fn exec_inner(&mut self, op: &Value) -> R {
        let map = op.as_object().ok_or_else(|| KilnError::new("E_PARAM", "an operation must be a JSON object such as {\"op\": \"box\", \"size\": 1}"))?;
        let name = map.get("op").and_then(|v| v.as_str()).ok_or_else(|| {
            KilnError::new("E_PARAM", "operation is missing the \"op\" field").hint("call `ops` to list available operations")
        })?;
        let ops = crate::handlers::ops();
        let def = ops.iter().find(|d| d.name == name).ok_or_else(|| {
            let mut e = KilnError::new("E_UNKNOWN_OP", format!("unknown operation '{name}'"));
            e.hint = Some(match closest(name, ops.iter().map(|d| d.name)) {
                Some(c) => format!("did you mean '{c}'? Call `ops` for the full list"),
                None => "call `ops` for the full list".into(),
            });
            e
        })?;
        // Strict parameter check: a misspelt parameter is an error, never silently ignored.
        for k in map.keys() {
            if k == "op" {
                continue;
            }
            let known = def.params.iter().chain(if def.creates { CREATE_PARAMS.iter() } else { [].iter() });
            let names: Vec<&str> = known.map(|p| p.name).collect();
            if !names.contains(&k.as_str()) {
                let mut e = KilnError::new("E_UNKNOWN_PARAM", format!("{name}: unknown parameter '{k}'"));
                e.hint = Some(match closest(k, names.iter().copied()) {
                    Some(c) => format!("did you mean '{c}'? Valid parameters: {}", names.join(", ")),
                    None => format!("valid parameters: {}", names.join(", ")),
                });
                return Err(e);
            }
        }
        for p in def.params.iter().filter(|p| p.req) {
            if map.get(p.name).map_or(true, |v| v.is_null()) {
                return Err(KilnError::new("E_MISSING_PARAM", format!("{name}: missing required parameter '{}' ({}): {}", p.name, p.ty, p.doc))
                    .hint(format!("example: {}", def.example)));
            }
        }
        let args = Args { op: def.name, map };
        if !def.mutates {
            return (def.run)(self, &args);
        }
        let before = self.scene.clone();
        let health = self.health.borrow().clone();
        match (def.run)(self, &args) {
            Ok(mut v) => {
                let mut hints = self.after_change(&before, op);
                // Face names may have been carried over after the handler built its summary.
                if let Some(name) = v.get("object").and_then(|o| o.as_str()).map(String::from) {
                    if let (Some(i), true) = (self.scene.index(&name), v.get("result").map_or(false, |r| r.is_object())) {
                        let tags = self.scene.objects[i].1.mesh.tag_counts();
                        if !tags.is_empty() {
                            v["result"]["face_names"] = json!(tags.iter().map(|(n, c)| format!("{n}:{c}")).collect::<Vec<_>>());
                        }
                    }
                }
                crate::guide::step_hints(self, &health, &mut v, &mut hints);
                if !hints.is_empty() {
                    v["hints"] = json!(hints);
                }
                if self.history.len() == self.log.len() {
                    self.history.push(before);
                }
                self.log.push(op.clone());
                Ok(v)
            }
            Err(e) => {
                self.scene = before;
                Err(e)
            }
        }
    }

    /// Keep per-corner and per-face data honest after an edit: drop what no longer lines up,
    /// and carry face names across topology changes by matching new faces to the old surface.
    fn after_change(&mut self, before: &Scene, op: &Value) -> Vec<String> {
        let mut hints = Vec::new();
        let opname = op.get("op").and_then(|v| v.as_str()).unwrap_or("");
        let mut tools: Vec<String> = Vec::new();
        if opname == "boolean" {
            if let Some(t) = op.get("tool").and_then(|v| v.as_str()) {
                tools.push(t.to_string());
            }
            for t in op.get("tools").and_then(|v| v.as_array()).into_iter().flatten() {
                if let Some(t) = t.as_str() {
                    tools.push(t.to_string());
                }
            }
        }
        for i in 0..self.scene.objects.len() {
            let name = self.scene.objects[i].0.clone();
            let old = before.index(&name).map(|j| before.objects[j].1.mesh.clone());
            if let Some(o) = &old {
                if Arc::ptr_eq(o, &self.scene.objects[i].1.mesh) {
                    continue;
                }
            }
            let m = Arc::make_mut(&mut self.scene.objects[i].1.mesh);
            m.sanitize();
            if old.as_ref().map_or(false, |o| o.has_uvs()) && !m.has_uvs() && opname != "unwrap" {
                hints.push(format!("'{name}' lost its UVs: {opname} changed the topology. Unwrap again once the shape is final (unwrap is best done last)"));
            }
            if m.has_tags() || m.num_faces() == 0 || m.num_faces() > 400_000 {
                continue;
            }
            // (source mesh, tag prefix, strict match)
            let mut sources: Vec<(Arc<Mesh>, Option<String>)> = Vec::new();
            if let Some(o) = old.filter(|o| o.has_tags()) {
                sources.push((o, None));
            }
            for t in &tools {
                if let Some(j) = before.index(t) {
                    sources.push((before.objects[j].1.mesh.clone(), Some(t.clone())));
                }
            }
            if sources.is_empty() {
                continue;
            }
            let diag = m.diag().max(1e-12);
            let bvhs: Vec<crate::bvh::Bvh> = sources.iter().map(|(s, _)| crate::bvh::Bvh::build(s)).collect();
            let mut tags = vec![0u32; m.num_faces()];
            let mut any = false;
            for f in 0..m.num_faces() {
                let (c, n) = (m.face_centroid(f), m.face_normal(f));
                let mut best: Option<(f64, usize, u32)> = None;
                for (si, b) in bvhs.iter().enumerate() {
                    let Some(h) = b.closest(c) else { continue };
                    let strict = sources[si].1.is_some();
                    let dot = b.tri_normal(h.tri).dot(n);
                    let ok = if strict { h.dist < diag * 1e-5 && dot.abs() > 0.9 } else { h.dist < diag * 0.05 && dot > 0.5 };
                    if ok && best.map_or(true, |x| h.dist < x.0) {
                        best = Some((h.dist, si, b.face[h.tri as usize]));
                    }
                }
                if let Some((_, si, src_face)) = best {
                    let (src, prefix) = &sources[si];
                    let t = src.face_tag.get(src_face as usize).copied().unwrap_or(0);
                    let tag_name = match (prefix, t) {
                        (None, 0) => continue,
                        (None, t) => src.tag_names[t as usize - 1].clone(),
                        (Some(p), 0) => p.clone(),
                        (Some(p), t) => format!("{p}.{}", src.tag_names[t as usize - 1]),
                    };
                    tags[f] = m.tag_id(&tag_name);
                    any = true;
                }
            }
            if any {
                m.face_tag = tags;
            }
        }
        hints
    }

    /// Run a list of operations. With `atomic`, a failure rolls the whole batch back.
    pub fn run_batch(&mut self, ops: &[Value], atomic: bool) -> Value {
        let (scene0, log0, hist0) = (self.scene.clone(), self.log.len(), self.history.len());
        let mut results = Vec::with_capacity(ops.len());
        for (i, op) in ops.iter().enumerate() {
            match self.exec(op) {
                Ok(mut v) => {
                    if let Some(o) = v.as_object_mut() {
                        o.insert("ok".into(), json!(true));
                    }
                    results.push(v);
                }
                // An operation that found nothing to do is not a reason to throw away the rest of the batch.
                Err(e) if e.code == "E_NO_OP" && ops.len() > 1 => {
                    let opname = op.get("op").and_then(|v| v.as_str()).unwrap_or("?");
                    results.push(json!({"op": opname, "ok": true, "skipped": true, "warning": e.message, "note": "nothing changed for this operation; the rest of the batch ran"}));
                }
                Err(e) => {
                    let rolled_back = atomic && i > 0;
                    if atomic {
                        self.scene = scene0;
                        self.log.truncate(log0);
                        self.history.truncate(hist0);
                    }
                    let opname = op.get("op").and_then(|v| v.as_str()).unwrap_or("?");
                    return json!({
                        "ok": false,
                        "failed_index": i,
                        "failed_op": opname,
                        "error": e.to_json(),
                        "rolled_back": rolled_back,
                        "note": if rolled_back { "no operation in this batch was applied" } else if atomic { "nothing was changed" } else { "operations before the failed one were applied" },
                        "results": results,
                    });
                }
            }
        }
        let mut out = json!({"ok": true, "results": results});
        // Which objects this batch changed, so nobody re-reads the whole scene to find out.
        if let Some(c) = crate::track::changes(&scene0, &self.scene) {
            out["changes"] = c;
            let stale = crate::track::stale(self, false);
            if !stale.is_empty() {
                out["stale"] = json!(stale);
            }
        }
        if let Some(t) = crate::budget::status(self) {
            out["triangles"] = t;
        }
        out
    }

    pub fn undo(&mut self, steps: usize) -> Result<usize, KilnError> {
        if self.log.is_empty() {
            return Err(KilnError::new("E_NOTHING_TO_UNDO", "there is nothing to undo"));
        }
        let steps = steps.clamp(1, self.log.len());
        let target = self.log.len() - steps;
        if self.history.len() == self.log.len() {
            self.scene = self.history[target].clone();
            self.history.truncate(target);
            self.log.truncate(target);
        } else {
            // History was not kept (project loaded from disk): rebuild by replaying the log.
            let log: Vec<Value> = self.log[..target].to_vec();
            self.replay(&log)?;
        }
        Ok(steps)
    }

    /// Rebuild the scene from an operation log.
    pub fn replay(&mut self, log: &[Value]) -> Result<(), KilnError> {
        self.scene = Scene::default();
        self.log.clear();
        self.history.clear();
        self.checkpoints.clear();
        for (i, op) in log.iter().enumerate() {
            self.exec(op).map_err(|e| KilnError::new("E_REPLAY", format!("replay failed at step {i}: {}", e.message)))?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- persistence

    pub fn to_project(&self) -> Value {
        let checkpoints: Vec<Value> = self.checkpoints.iter().map(|(n, sc)| json!({"name": n, "objects": scene_json(sc), "specs": specs_json(sc), "budget": sc.budget, "budget_why": sc.budget_why})).collect();
        json!({
            "kiln_project": 2, "units": "unitless (metres by convention)", "up_axis": "z", "log": self.log,
            "objects": scene_json(&self.scene), "specs": specs_json(&self.scene), "budget": self.scene.budget, "budget_why": self.scene.budget_why, "checkpoints": checkpoints,
            "outputs": crate::track::to_json(&self.outputs),
        })
    }

    pub fn load_project(&mut self, v: &Value) -> Result<(), KilnError> {
        if v.get("kiln_project").is_none() {
            return Err(KilnError::new("E_IO", "invalid project file: missing kiln_project version"));
        }
        self.scene = scene_from(v)?;
        self.checkpoints.clear();
        for c in v.get("checkpoints").and_then(|c| c.as_array()).into_iter().flatten() {
            if let Some(n) = c.get("name").and_then(|n| n.as_str()) {
                self.checkpoints.push((n.to_string(), scene_from(c)?));
            }
        }
        self.log = v.get("log").and_then(|l| l.as_array()).cloned().unwrap_or_default();
        self.history.clear();
        self.outputs = crate::track::from_json(v.get("outputs"));
        Ok(())
    }

    pub fn scene_summary(&self) -> Value {
        let mut lo_hi: Option<(V3, V3)> = None;
        let objects: Vec<Value> = self
            .scene
            .objects
            .iter()
            .enumerate()
            .map(|(i, (name, o))| {
                let m = &o.mesh;
                if let Some((lo, hi)) = m.bbox() {
                    lo_hi = Some(match lo_hi {
                        Some((a, b)) => (a.min(lo), b.max(hi)),
                        None => (lo, hi),
                    });
                }
                let mut v = json!({"name": name, "vertices": m.num_verts(), "faces": m.num_faces(), "triangles": m.num_triangles(), "color": self.scene.color_of(i), "uvs": m.has_uvs(), "shading": o.shade.map_or(json!("flat"), |a| json!({"smooth_angle": a}))});
                let tags = m.tag_counts();
                if !tags.is_empty() {
                    v["face_names"] = json!(tags.iter().map(|(n, c)| json!({"name": n, "faces": c})).collect::<Vec<_>>());
                }
                if let Some((lo, hi)) = m.bbox() {
                    v["bbox"] = json!({"min": v3json(lo), "max": v3json(hi), "size": v3json(hi - lo), "center": v3json((lo + hi) * 0.5)});
                }
                v
            })
            .collect();
        let mut v = json!({"object_count": objects.len(), "objects": objects, "undo_steps_available": self.log.len(), "checkpoints": self.checkpoints.iter().map(|c| c.0.clone()).collect::<Vec<_>>(), "specs": self.scene.specs.len(), "conventions": "Z up, right-handed, front view looks along +Y, units are unitless (metres by convention), angles in degrees"});
        if let Some((lo, hi)) = lo_hi {
            v["bbox"] = json!({"min": v3json(lo), "max": v3json(hi), "size": v3json(hi - lo)});
        }
        v
    }
}

fn specs_json(sc: &Scene) -> Value {
    json!(sc.specs.iter().map(|(n, v)| json!({"object": n, "spec": v})).collect::<Vec<_>>())
}

fn scene_json(sc: &Scene) -> Vec<Value> {
    sc.objects
        .iter()
        .map(|(name, o)| {
            let m = &o.mesh;
            let pos: Vec<f64> = m.positions.iter().flat_map(|p| [p.x, p.y, p.z]).collect();
            let sizes: Vec<u32> = m.faces().map(|f| f.len() as u32).collect();
            let mut v = json!({"name": name, "color": o.color, "positions": pos, "face_sizes": sizes, "indices": m.corners});
            if let Some(a) = o.shade {
                v["shade"] = json!(a);
            }
            if !o.mat.is_default() {
                v["material"] = o.mat.to_json();
            }
            if m.has_uvs() {
                v["uvs"] = json!(m.uvs.iter().flat_map(|u| [u[0], u[1]]).collect::<Vec<f32>>());
            }
            if m.has_tags() {
                v["face_tag"] = json!(m.face_tag);
                v["tag_names"] = json!(m.tag_names);
            }
            v
        })
        .collect()
}

fn scene_from(v: &Value) -> Result<Scene, KilnError> {
    let bad = |m: &str| KilnError::new("E_IO", format!("invalid project file: {m}"));
    let mut scene = Scene::default();
    for o in v.get("objects").and_then(|o| o.as_array()).ok_or_else(|| bad("missing objects"))? {
        let name = o.get("name").and_then(|n| n.as_str()).ok_or_else(|| bad("object without a name"))?;
        let pos: Vec<f64> = serde_json::from_value(o.get("positions").cloned().unwrap_or_default()).map_err(|_| bad("positions"))?;
        let sizes: Vec<u32> = serde_json::from_value(o.get("face_sizes").cloned().unwrap_or_default()).map_err(|_| bad("face_sizes"))?;
        let idx: Vec<u32> = serde_json::from_value(o.get("indices").cloned().unwrap_or_default()).map_err(|_| bad("indices"))?;
        let mut m = Mesh::with_positions(pos.chunks_exact(3).map(|c| V3::new(c[0], c[1], c[2])).collect());
        let mut at = 0usize;
        for s in sizes {
            let f = idx.get(at..at + s as usize).ok_or_else(|| bad("indices shorter than face_sizes"))?;
            if f.iter().any(|&i| i as usize >= m.num_verts()) {
                return Err(bad("face index out of range"));
            }
            m.push_face(f);
            at += s as usize;
        }
        if let Some(u) = o.get("uvs") {
            let flat: Vec<f32> = serde_json::from_value(u.clone()).map_err(|_| bad("uvs"))?;
            m.uvs = flat.chunks_exact(2).map(|c| [c[0], c[1]]).collect();
        }
        if let Some(t) = o.get("face_tag") {
            m.face_tag = serde_json::from_value(t.clone()).map_err(|_| bad("face_tag"))?;
            m.tag_names = serde_json::from_value(o.get("tag_names").cloned().unwrap_or_default()).map_err(|_| bad("tag_names"))?;
            if m.face_tag.iter().any(|t| *t as usize > m.tag_names.len()) {
                return Err(bad("face_tag refers to a missing name"));
            }
        }
        m.sanitize();
        let color: Option<[f32; 3]> = o.get("color").and_then(|c| serde_json::from_value(c.clone()).ok());
        let shade = o.get("shade").and_then(|s| s.as_f64());
        scene.objects.push((name.to_string(), Object { mesh: Arc::new(m), color, shade, mat: o.get("material").map(crate::material::Material::from_json).unwrap_or_default() }));
    }
    for s in v.get("specs").and_then(|s| s.as_array()).into_iter().flatten() {
        if let (Some(n), Some(sp)) = (s.get("object").and_then(|n| n.as_str()), s.get("spec")) {
            scene.specs.push((n.to_string(), sp.clone()));
        }
    }
    scene.budget = v.get("budget").and_then(|b| b.as_u64());
    scene.budget_why = v.get("budget_why").and_then(|b| b.as_str()).map(String::from);
    Ok(scene)
}

/// Write a file so that a reader never sees it half written: temp file beside it, then rename.
pub fn write_atomic(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp{}", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Hold `<project>.lock` so that two processes do not load, change and save the same project at once.
/// `wait` blocks until the other process is done; without it a busy project is an error.
pub fn lock_project(path: &std::path::Path, wait: bool) -> Result<std::fs::File, String> {
    let mut l = path.as_os_str().to_owned();
    l.push(".lock");
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(std::path::PathBuf::from(&l)).map_err(|e| format!("cannot create lock file for project {}: {e}", path.display()))?;
    if wait {
        f.lock().map_err(|e| format!("cannot lock project {}: {e}", path.display()))?;
    } else if f.try_lock().is_err() {
        return Err(format!("project {} is in use by another kiln process (a running `kiln mcp` server holds it); give each agent its own --project file", path.display()));
    }
    Ok(f)
}
