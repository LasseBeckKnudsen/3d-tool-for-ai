//! Triangle economy without numbers: each part's share of the triangles next to its share of the
//! visible surface, so `review` can name the parts that are heavy for how much of the picture they are.
//! There is no budget: the agent judges from the render whether triangles earn their place.

use crate::mesh::Mesh;
use crate::session::Session;

fn area(m: &Mesh) -> f64 {
    let (tris, _) = m.triangulate();
    tris.iter().map(|t| (m.positions[t[1] as usize] - m.positions[t[0] as usize]).cross(m.positions[t[2] as usize] - m.positions[t[0] as usize]).length() * 0.5).sum()
}

pub struct Row {
    pub name: String,
    pub tris: usize,
    pub tri_share: f64,
    pub area_share: f64,
    pub heavy: bool,
}

/// Every object with its share of the triangles and its share of the visible surface.
pub fn rows(s: &Session) -> (usize, Vec<Row>) {
    let objs = &s.scene.objects;
    let tris: Vec<usize> = objs.iter().map(|(_, o)| o.mesh.num_triangles()).collect();
    let areas: Vec<f64> = objs.iter().map(|(_, o)| area(&o.mesh)).collect();
    let total: usize = tris.iter().sum();
    let total_area: f64 = areas.iter().sum();
    let mut out: Vec<Row> = objs
        .iter()
        .enumerate()
        .map(|(i, (n, _))| {
            let ts = if total > 0 { tris[i] as f64 / total as f64 } else { 0.0 };
            let ar = if total_area > 0.0 { areas[i] / total_area } else { 0.0 };
            Row { name: n.clone(), tris: tris[i], tri_share: ts, area_share: ar, heavy: objs.len() > 1 && tris[i] >= 120 && ts > 0.04 && ts > ar * 2.5 + 0.02 }
        })
        .collect();
    out.sort_by(|a, b| b.tris.cmp(&a.tris));
    (total, out)
}
