//! Booleans, convex hull and plane trimming, backed by the pure-Rust `manifold-rust` kernel.

use crate::mesh::{Mesh, V3};
use manifold_rust::linalg::Vec3;
use manifold_rust::manifold::Manifold;
use manifold_rust::types::{BooleanEngine, Error, MeshGL64, OpType};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BoolOp {
    Union,
    Difference,
    Intersection,
}

fn to_gl(m: &Mesh) -> MeshGL64 {
    let (tris, _) = m.triangulate();
    let mut gl = MeshGL64::default();
    gl.num_prop = 3;
    gl.vert_properties = m.positions.iter().flat_map(|p| [p.x, p.y, p.z]).collect();
    gl.tri_verts = tris.iter().flat_map(|t| [t[0] as u64, t[1] as u64, t[2] as u64]).collect();
    gl
}

fn from_manifold(man: &Manifold) -> Mesh {
    let gl = man.get_mesh_gl64(0);
    let np = gl.num_prop as usize;
    let positions: Vec<V3> = gl.vert_properties.chunks(np.max(3)).map(|c| V3::new(c[0], c[1], c[2])).collect();
    let tris: Vec<[u32; 3]> = gl.tri_verts.chunks(3).map(|t| [t[0] as u32, t[1] as u32, t[2] as u32]).collect();
    let mut out = Mesh::from_faces(positions, &tris);
    crate::ops::weld(&mut out, 0.0);
    out
}

/// Import a mesh as a solid. Clean closed meshes take the exact path; anything else
/// goes through the kernel's robust importer. Returns the solid and whether the
/// robust path was needed.
fn to_manifold(m: &Mesh, label: &str) -> Result<(Manifold, bool), String> {
    if m.num_faces() == 0 {
        return Err(format!("{label} has no faces"));
    }
    let gl = to_gl(m);
    let man = Manifold::from_mesh_gl64(&gl);
    if man.status() == Error::NoError && !man.is_empty() {
        return Ok((man, false));
    }
    let robust = Manifold::from_mesh_gl64_robust(&gl);
    if robust.status() == Error::NoError && !robust.is_empty() {
        return Ok((robust, true));
    }
    Err(format!(
        "{label} is not a closed solid ({:?}). Booleans need watertight meshes: run `inspect` on it, then `weld`, `fill_holes` or `solidify` to close it.",
        man.status()
    ))
}

pub fn boolean(a: &Mesh, b: &Mesh, op: BoolOp) -> Result<Mesh, String> {
    let (ma, ra) = to_manifold(a, "target object")?;
    let (mb, rb) = to_manifold(b, "tool object")?;
    let op_t = match op {
        BoolOp::Union => OpType::Add,
        BoolOp::Difference => OpType::Subtract,
        BoolOp::Intersection => OpType::Intersect,
    };
    let engine = if ra || rb { BooleanEngine::Auto } else { BooleanEngine::Exact };
    let res = ma.boolean_with_engine(&mb, op_t, engine);
    if res.status() != Error::NoError {
        return Err(format!("boolean failed: {:?}", res.status()));
    }
    Ok(from_manifold(&res))
}

pub fn convex_hull(points: &[V3]) -> Result<Mesh, String> {
    let pts: Vec<Vec3> = points.iter().map(|p| Vec3::new(p.x, p.y, p.z)).collect();
    let h = Manifold::hull(&pts);
    if h.status() != Error::NoError || h.is_empty() {
        return Err("convex hull is empty: the points are coplanar or there are fewer than 4".into());
    }
    Ok(from_manifold(&h))
}

/// Keep the part of a solid on the side of the plane that `normal` points to.
pub fn trim(m: &Mesh, point: V3, normal: V3) -> Result<Mesh, String> {
    let (man, _) = to_manifold(m, "object")?;
    let n = normal.normalize_or_zero();
    if n == V3::ZERO {
        return Err("normal must not be zero".into());
    }
    let res = man.trim_by_plane(Vec3::new(n.x, n.y, n.z), n.dot(point));
    if res.status() != Error::NoError {
        return Err(format!("trim failed: {:?}", res.status()));
    }
    Ok(from_manifold(&res))
}
