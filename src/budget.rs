//! Triangle economy: a budget for the whole model, a cost table that shows where the
//! triangles go against how much of the picture each part is, and a one-call fit.

use crate::mesh::Mesh;
use crate::session::{Args, KilnError, R, Session};
use serde_json::{Value, json};

/// Reference ranges for a finished stylised game asset. They inform the agent's own choice; they are not limits.
pub const KINDS: &[(&str, u64, u64, &str)] = &[
    ("prop", 100, 1500, "small item: crate, barrel, lamp, tool, chest, rock"),
    ("plant", 150, 2000, "bush, flower, fern, cactus, potted plant"),
    ("tree", 150, 4000, "low-poly tree a few hundred, cartoon tree one to two thousand, realistic with leaf cards up to four"),
    ("creature", 1500, 5000, "animal or monster"),
    ("character", 1200, 6000, "toy or blocky figure at the low end, detailed person with clothes and hair at the high end"),
    ("building", 500, 5000, "boxy modern block at the low end, timbered house with porch and trim at the high end"),
    ("small_vehicle", 500, 2000, "rowing boat, cart, bicycle"),
    ("vehicle", 1500, 6000, "car, truck, ship"),
    ("weapon", 500, 2500, "rifle, sword, bow held in view"),
];

const HOW_TO_CHOOSE: &str = "Choose the number yourself from the task: what the asset is, how large it is on screen, how many copies a scene holds, whether it is a centrepiece or background, how complex its outline is, and anything the brief says about platform or style. Low-poly, cartoon, toy and other simple styles sit at the LOW end of a range, as do small, repeated or distant assets; only a detailed centrepiece seen close reaches the upper end. A skilled artist builds a stylised car in about 2000 triangles and a stylised house in about 1000: count the forms the picture actually shows and budget for those. The budget is a ceiling, not a target: finishing well under it with the same look is the better result. Then measure against it. Revise it with a reason when the render shows that more triangles clearly improve the look, or that fewer lose nothing.";

fn ranges() -> Vec<String> {
    KINDS.iter().map(|r| format!("{}: {} to {} ({})", r.0, r.1, r.2, r.3)).collect()
}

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

fn pct(x: f64) -> u64 {
    (x * 100.0).round() as u64
}

/// Short status for batch results and export: total, budget, and what is heavy when over.
pub fn status(s: &Session) -> Option<Value> {
    let total: usize = s.scene.objects.iter().map(|(_, o)| o.mesh.num_triangles()).sum();
    match s.scene.budget {
        Some(b) if total as u64 > b => {
            let (_, rs) = rows(s);
            let top: Vec<String> = rs.iter().filter(|r| r.heavy).chain(rs.iter().filter(|r| !r.heavy)).take(3).map(|r| format!("{} {} ({}% of triangles, {}% of surface)", r.name, r.tris, pct(r.tri_share), pct(r.area_share))).collect();
            Some(json!({"total": total, "budget": b, "over_by": total as u64 - b,
                "warning": format!("over the budget you set. Heaviest: {}. Rebuild those lighter (fewer segments, no bevel on small parts, lower max_triangles) or run {{\"op\":\"budget\",\"fit\":true}}. If a render shows these triangles clearly improve the look, raise the budget instead and say why.", top.join("; "))}))
        }
        Some(b) => Some(json!({"total": total, "budget": b, "note": "under budget. The budget is a ceiling, not a target: ending well below it with the same look is the better result, so do not add detail to use it up."})),
        None if total > 4000 => Some(json!({"total": total, "note": "no triangle budget is set. Decide what is fair for this asset and record it: {\"op\":\"budget\",\"triangles\":N,\"why\":\"...\"} ({\"op\":\"budget\"} lists reference ranges). Triangles that do not change the picture are a cost in a game."})),
        None => None,
    }
}

pub fn table(s: &Session) -> Value {
    let (total, rs) = rows(s);
    let list: Vec<Value> = rs
        .iter()
        .take(14)
        .map(|r| {
            let mut v = json!({"object": r.name, "triangles": r.tris, "triangle_share": format!("{}%", pct(r.tri_share)), "surface_share": format!("{}%", pct(r.area_share))});
            if r.heavy {
                v["verdict"] = json!("heavy for how much of the picture it is");
            }
            v
        })
        .collect();
    let mut v = json!({"total": total, "objects": list});
    if rs.len() > 14 {
        v["more_objects"] = json!(rs.len() - 14);
    }
    if let Some(b) = s.scene.budget {
        v["budget"] = json!(b);
        v["within_budget"] = json!(total as u64 <= b);
    }
    v
}

/// Reduce the objects that carry more triangles than their part of the picture until the model fits.
fn fit(s: &mut Session, budget: u64) -> Result<Value, KilnError> {
    let mut changes: Vec<Value> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for _pass in 0..3 {
        let (total, rs) = rows(s);
        if total as u64 <= budget {
            break;
        }
        let scale = budget as f64 / total as f64;
        let mut progressed = false;
        for r in &rs {
            // What this object may keep: a blend of its surface share and its current share.
            let fair = budget as f64 * (0.6 * r.area_share + 0.4 * r.tri_share);
            let target = fair.max(r.tris as f64 * scale * 0.5).max(24.0) as usize;
            if r.tris <= target || r.tris < 60 {
                continue;
            }
            let m = s.mesh(&r.name)?.clone();
            if m.has_uvs() {
                if !skipped.contains(&r.name) {
                    skipped.push(r.name.clone());
                }
                continue;
            }
            // Lossless first: flat regions cut into many faces merge back for free.
            let mut out = crate::ops::merge_coplanar(&m, 1.0);
            let mut how = "merged flat faces";
            if out.num_triangles() > target {
                // Never take more than two thirds off one object in a pass: shape goes before count does.
                let t = target.max(r.tris / 3);
                let d = crate::ops::decimate(&m, t);
                if d.num_faces() > 0 && d.num_triangles() < out.num_triangles() {
                    out = d;
                    how = "collapsed edges";
                }
            }
            if out.num_faces() == 0 || out.num_triangles() >= r.tris {
                continue;
            }
            let after = out.num_triangles();
            s.set_mesh(&r.name, out)?;
            progressed = true;
            changes.push(json!({"object": r.name, "before": r.tris, "after": after, "how": how}));
        }
        if !progressed {
            break;
        }
    }
    let total: usize = s.scene.objects.iter().map(|(_, o)| o.mesh.num_triangles()).sum();
    let mut v = json!({"changed": changes, "total_after": total, "fits": total as u64 <= budget});
    if !skipped.is_empty() {
        v["not_reduced"] = json!(format!("{} carry texture coordinates, which a reduction would lose: rebuild them with a lower max_triangles or fewer copies", skipped.join(", ")));
    }
    if total as u64 > budget {
        v["note"] = json!("still over: reducing further would damage the shape. Remove or simplify parts instead: fewer repeated pieces, colour or texture in place of modelled detail.");
    } else if !v["changed"].as_array().map_or(true, |c| c.is_empty()) {
        v["note"] = json!("render and compare with the picture before the fit (`undo` returns to it): keep the fit only if the model still reads the same.");
    }
    Ok(v)
}

pub fn op_budget(s: &mut Session, a: &Args) -> R {
    if a.bool_or("clear", false)? {
        s.scene.budget = None;
        s.scene.budget_why = None;
    }
    let mut v = json!({"op": "budget"});
    if let Some(k) = a.str("kind")? {
        let Some(row) = KINDS.iter().find(|r| r.0 == k) else {
            return Err(crate::handlers::err("E_PARAM", format!("budget: unknown kind '{k}'")).hint(format!("kinds: {}", ranges().join("; "))));
        };
        v["reference_range"] = json!(format!("{}: {} to {} triangles is typical ({}). This is a reference, not the budget: set yours with \"triangles\".", row.0, row.1, row.2, row.3));
    }
    if a.has("triangles") {
        let n = a.int_or("triangles", 0)? as u64;
        if n < 12 {
            return Err(crate::handlers::err("E_PARAM", "budget: 'triangles' must be at least 12"));
        }
        if let Some(old) = s.scene.budget.filter(|o| *o != n) {
            v["changed_from"] = json!(old);
            if n as f64 > old as f64 * 1.1 {
                v["raised"] = json!(format!("raised by {}%. A raise is only right when a render with the extra triangles is clearly better than one without, seen at the size the asset has in a game. If the model merely grew past the first number, the first number was the fair one: look at the cost table below and make the heavy parts lighter instead (fewer sides on round parts, optimize after booleans, colour instead of modelled lines)", ((n as f64 / old as f64 - 1.0) * 100.0).round()));
            }
        }
        s.scene.budget = Some(n);
        s.scene.budget_why = a.str("why")?.map(|w| w.to_string());
        if s.scene.budget_why.is_none() {
            v["hint"] = json!("add \"why\": one line on how you arrived at this number, so the choice can be checked later");
        }
    }
    if a.bool_or("fit", false)? {
        let Some(b) = s.scene.budget else {
            return Err(crate::handlers::err("E_PARAM", "budget: no budget to fit to").hint("set one with \"triangles\" first"));
        };
        v["fit"] = fit(s, b)?;
    }
    v["cost"] = table(s);
    if let Some(w) = &s.scene.budget_why {
        v["why"] = json!(w);
    }
    if s.scene.budget.is_none() {
        v["how_to_choose"] = json!(HOW_TO_CHOOSE);
        v["reference_ranges"] = json!(ranges());
    } else {
        v["rule"] = json!("A part's share of the triangles should be close to its share of the surface. Spend on the outline and on the largest forms; repeated small parts (tiles, stones, bolts, treads, planks) get no bevel, 6 to 8 sides, or become colour. The budget is yours to revise with a reason.");
    }
    Ok(v)
}
