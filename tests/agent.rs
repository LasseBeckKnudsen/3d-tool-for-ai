//! Tests for the agent-loop features: face names, shading, UVs, optimisation, sections,
//! specs, checkpoints, variants, recipes, reference images and guidance.
use kiln::session::Session;
use serde_json::{json, Value};

fn session(tag: &str) -> Session {
    let dir = std::env::temp_dir().join(format!("kiln_agent_{}_{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Session::new(dir)
}

fn run(s: &mut Session, op: Value) -> Value {
    match s.exec(&op) {
        Ok(v) => v,
        Err(e) => panic!("{op} failed: {} ({:?})", e.message, e.hint),
    }
}

fn fail(s: &mut Session, op: Value) -> String {
    match s.exec(&op) {
        Ok(v) => panic!("{op} should have failed, got {v}"),
        Err(e) => e.code.to_string(),
    }
}

fn clean(s: &mut Session, name: &str) -> Value {
    let r = run(s, json!({"op": "inspect", "object": name}));
    assert_eq!(r["verdict"], "clean", "{name} is not clean: {}", serde_json::to_string_pretty(&r["issues"]).unwrap());
    r
}

fn names(s: &Session, object: &str) -> Vec<(String, usize)> {
    s.mesh(object).unwrap().tag_counts()
}

fn count(s: &Session, object: &str, name: &str) -> usize {
    names(s, object).into_iter().find(|n| n.0 == name).map_or(0, |n| n.1)
}

#[test]
fn face_names_follow_edits() {
    let mut s = session("names");
    run(&mut s, json!({"op": "box", "name": "b", "size": [2, 1, 1], "anchor": "bottom"}));
    assert_eq!(names(&s, "b").len(), 6);
    // Select by name, and the name stays on the moved face.
    let r = run(&mut s, json!({"op": "extrude", "object": "b", "faces": "top", "distance": 0.5}));
    assert_eq!(r["result"]["size"][2], 1.5);
    assert_eq!(count(&s, "b", "top"), 1);
    let f = run(&mut s, json!({"op": "faces", "object": "b", "faces": {"tag": "top"}}));
    assert_eq!(f["faces"][0]["center"][2], 1.5);
    // A boolean names the faces its tool made, and keeps the rest.
    run(&mut s, json!({"op": "cylinder", "name": "hole", "radius": 0.2, "height": 4, "segments": 16}));
    run(&mut s, json!({"op": "boolean", "object": "b", "tool": "hole", "mode": "difference"}));
    assert_eq!(count(&s, "b", "hole.side"), 16);
    assert!(count(&s, "b", "top") >= 1 && count(&s, "b", "left") == 1);
    let f = run(&mut s, json!({"op": "faces", "object": "b", "faces": "hole.*"}));
    assert_eq!(f["matched"], 16);
    // Topology edits that rebuild the mesh keep the names.
    run(&mut s, json!({"op": "triangulate", "object": "b"}));
    assert_eq!(count(&s, "b", "hole.side"), 32);
    assert_eq!(count(&s, "b", "left"), 2);
    run(&mut s, json!({"op": "subdivide", "object": "b", "smooth": false}));
    assert!(count(&s, "b", "left") > 2);
    // Custom names, and helpful failures.
    run(&mut s, json!({"op": "name_faces", "object": "b", "faces": {"side": "-z"}, "name": "underside"}));
    assert!(count(&s, "b", "underside") > 0 && count(&s, "b", "bottom") == 0);
    assert_eq!(fail(&mut s, json!({"op": "faces", "object": "b", "faces": "lid"})), "E_SELECTION");
    // Highlight and colour-by-name renders.
    let r = run(&mut s, json!({"op": "render", "object": "b", "highlight": "hole.*", "views": ["iso"], "size": 96}));
    assert_eq!(r["highlighted_faces"], count(&s, "b", "hole.side"));
    let r = run(&mut s, json!({"op": "render", "object": "b", "color_by": "names", "views": ["iso"], "size": 96}));
    assert!(r["face_name_colors"].as_array().unwrap().len() >= 6);
}

#[test]
fn shading_and_uvs() {
    let mut s = session("uv");
    run(&mut s, json!({"op": "cylinder", "name": "c", "radius": 0.5, "height": 1, "segments": 24}));
    run(&mut s, json!({"op": "shade", "object": "c", "angle": 40}));
    for (method, max_islands) in [("smart", 12), ("box", 6), ("cylinder", 30), ("sphere", 30), ("planar", 30)] {
        let r = run(&mut s, json!({"op": "unwrap", "object": "c", "method": method}));
        let uv = &r["uv"];
        assert_eq!(uv["has_uvs"], true, "{method}");
        assert!(uv["islands"].as_u64().unwrap() <= max_islands, "{method}: {uv}");
        assert!(uv["coverage"].as_f64().unwrap() > 0.05, "{method}: {uv}");
        if method == "smart" || method == "box" {
            assert_eq!(uv["inside_unit_square"], true, "{method}");
            assert!(uv["area_distortion_max"].as_f64().unwrap() < 2.0, "{method}: packed islands share one scale: {uv}");
        }
    }
    run(&mut s, json!({"op": "unwrap", "object": "c", "method": "smart"}));
    for mode in ["uv", "normals", "depth", "silhouette"] {
        run(&mut s, json!({"op": "render", "object": "c", "mode": mode, "views": ["iso"], "size": 96}));
    }
    run(&mut s, json!({"op": "uv_layout", "object": "c", "size": 128}));
    // GLB carries UVs; OBJ carries UVs and smooth normals and reads the UVs back.
    let r = run(&mut s, json!({"op": "export", "path": "c.glb"}));
    let glb = std::fs::read(r["path"].as_str().unwrap()).unwrap();
    assert!(String::from_utf8_lossy(&glb).contains("TEXCOORD_0"));
    let r = run(&mut s, json!({"op": "export", "path": "c.obj"}));
    let obj = std::fs::read_to_string(r["path"].as_str().unwrap()).unwrap();
    assert!(obj.contains("\nvt ") && obj.contains("\nvn "));
    let r = run(&mut s, json!({"op": "import", "path": "c.obj", "name": "back"}));
    assert_eq!(r["objects"][0]["result"]["uvs"], true);
    // Topology edits drop UVs and say so.
    let r = run(&mut s, json!({"op": "extrude", "object": "c", "faces": "top", "distance": 0.2}));
    assert!(r["hints"][0].as_str().unwrap().contains("lost its UVs"), "{r}");
    assert!(!s.mesh("c").unwrap().has_uvs());
    assert_eq!(fail(&mut s, json!({"op": "uv_layout", "object": "c"})), "E_GEOMETRY");
}

#[test]
fn optimizers() {
    let mut s = session("opt");
    run(&mut s, json!({"op": "icosphere", "name": "s", "radius": 1, "subdivisions": 4}));
    let before = s.mesh("s").unwrap().num_triangles();
    // Report only: nothing changes.
    let r = run(&mut s, json!({"op": "optimize", "object": "s", "ratio": 0.25}));
    assert_eq!(r["applied"], Value::Null);
    assert_eq!(s.mesh("s").unwrap().num_triangles(), before);
    // The optimized version as a second object: the original is untouched.
    let r = run(&mut s, json!({"op": "optimize", "object": "s", "ratio": 0.25, "as": "s_low"}));
    assert_eq!(r["applied_to"], "s_low");
    assert_eq!(s.mesh("s").unwrap().num_triangles(), before);
    assert!(s.mesh("s_low").unwrap().num_triangles() <= before / 4 + 8);
    assert_eq!(fail(&mut s, json!({"op": "optimize", "object": "s", "ratio": 0.25, "as": "s_low"})), "E_EXISTS");
    assert_eq!(fail(&mut s, json!({"op": "optimize", "object": "s", "ratio": 0.25, "as": "x", "apply": "none"})), "E_PARAM");
    run(&mut s, json!({"op": "delete", "object": "s_low"}));
    assert_eq!(r["candidates"].as_array().unwrap().len(), 4);
    assert_eq!(r["best"], "collapse");
    // Apply the best: on target, still a clean solid, close to the original.
    run(&mut s, json!({"op": "checkpoint", "name": "full"}));
    let r = run(&mut s, json!({"op": "optimize", "object": "s", "ratio": 0.25, "apply": "best"}));
    assert_eq!(r["applied"], "collapse");
    let after = s.mesh("s").unwrap().num_triangles();
    assert!(after <= before / 4 + 8, "{after}");
    clean(&mut s, "s");
    let c = run(&mut s, json!({"op": "compare", "object": "s", "checkpoint": "full"}));
    assert!(c["max_deviation_percent_of_size"].as_f64().unwrap() < 1.0, "{c}");
    // One undo takes the optimisation back.
    run(&mut s, json!({"op": "undo"}));
    assert_eq!(s.mesh("s").unwrap().num_triangles(), before);
    let c = run(&mut s, json!({"op": "compare", "object": "s", "checkpoint": "full"}));
    assert_eq!(c["verdict"], "same surface");
    // Voxel remesh fuses overlapping shells into one clean closed skin.
    run(&mut s, json!({"op": "icosphere", "name": "t", "radius": 0.7, "subdivisions": 3, "at": [0.9, 0, 0.2]}));
    run(&mut s, json!({"op": "join", "objects": ["s", "t"], "name": "blob"}));
    for res in [16, 40] {
        run(&mut s, json!({"op": "remesh", "object": "blob", "resolution": res}));
        let r = clean(&mut s, "blob");
        assert_eq!(r["counts"]["components"], 1);
        assert_eq!(r["topology"]["watertight"], true);
        run(&mut s, json!({"op": "undo"}));
    }
    // Triangles pair back into quads.
    run(&mut s, json!({"op": "box", "name": "q", "segments": 4}));
    run(&mut s, json!({"op": "triangulate", "object": "q"}));
    let r = run(&mut s, json!({"op": "quads", "object": "q"}));
    assert_eq!(r["triangles_left"], 0);
    clean(&mut s, "q");
    // Merging flat regions never leaves T-junctions next to faces it did not merge.
    run(&mut s, json!({"op": "box", "name": "m", "segments": 6}));
    run(&mut s, json!({"op": "extrude", "object": "m", "faces": [3], "distance": 0.2}));
    run(&mut s, json!({"op": "merge_coplanar", "object": "m"}));
    clean(&mut s, "m");
    for method in ["planar", "cluster", "voxel"] {
        run(&mut s, json!({"op": "icosphere", "name": "d", "radius": 1, "subdivisions": 4, "replace": true}));
        let r = run(&mut s, json!({"op": "decimate", "object": "d", "ratio": 0.2, "method": method}));
        assert_eq!(r["result"]["watertight"], true, "{method}: {r}");
    }
}

#[test]
fn sections_and_measurement() {
    let mut s = session("section");
    run(&mut s, json!({"op": "box", "name": "b", "size": [2, 1, 1]}));
    run(&mut s, json!({"op": "cylinder", "name": "h", "radius": 0.3, "height": 3, "segments": 64}));
    run(&mut s, json!({"op": "boolean", "object": "b", "tool": "h", "mode": "difference"}));
    let r = run(&mut s, json!({"op": "section", "object": "b", "axis": "z", "at": 0.1, "size": 96}));
    let o = &r["objects"][0];
    assert!((o["area"].as_f64().unwrap() - (2.0 - std::f64::consts::PI * 0.09)).abs() < 2e-3, "{o}");
    assert_eq!(o["outlines"], 2);
    assert_eq!(o["width"], 2.0);
    let r = run(&mut s, json!({"op": "section", "object": "b", "axis": "x", "at": 5, "render": false}));
    assert_eq!(r["objects"][0]["cut"], false);
    run(&mut s, json!({"op": "render", "object": "b", "section": {"axis": "y", "at": 0, "flip": true}, "dimensions": true, "size": 96}));
    // Wall thickness and surface distance.
    let r = run(&mut s, json!({"op": "inspect", "object": "b"}));
    assert!((r["min_wall_thickness"]["value"].as_f64().unwrap() - 0.2).abs() < 0.02, "{}", r["min_wall_thickness"]);
    run(&mut s, json!({"op": "sphere", "name": "ball", "radius": 0.5, "at": [3, 0, 0]}));
    let r = run(&mut s, json!({"op": "measure", "object": "ball", "to": "b"}));
    assert!((r["surface_distance"]["value"].as_f64().unwrap() - 1.5).abs() < 0.01, "{r}");
}

#[test]
fn specs_hints_and_review() {
    let mut s = session("spec");
    run(&mut s, json!({"op": "box", "name": "part", "size": [2, 1, 1], "anchor": "bottom"}));
    let r = run(&mut s, json!({"op": "spec", "object": "part", "size": {"x": 3, "z": [0.9, 1.1]}, "watertight": true, "single_shell": true, "max_triangles": 100, "on_ground": true, "min_thickness": 0.5}));
    assert_eq!(r["failing"], 1);
    // Every later result reports the score.
    let r = run(&mut s, json!({"op": "transform", "object": "part", "scale": [1.5, 1, 1], "pivot": "bottom"}));
    assert_eq!(r["spec"]["passing"], r["spec"]["of"]);
    assert_eq!(run(&mut s, json!({"op": "check"}))["verdict"], "pass");
    // A step that breaks something says so.
    let r = run(&mut s, json!({"op": "delete_faces", "object": "part", "faces": "top"}));
    assert!(r["hints"][0].as_str().unwrap().contains("open_boundary"), "{r}");
    assert_eq!(r["spec"]["failing"].as_array().unwrap().len(), 1);
    assert_eq!(run(&mut s, json!({"op": "check"}))["verdict"], "fail");
    run(&mut s, json!({"op": "undo"}));
    // Review finds a floating part and reports ready once it is attached.
    run(&mut s, json!({"op": "box", "name": "lid", "size": [1, 1, 0.1], "at": [0, 0, 5]}));
    let r = run(&mut s, json!({"op": "review"}));
    assert!(r["findings"].as_array().unwrap().iter().any(|f| f["object"] == "lid" && f["message"].as_str().unwrap().contains("floats")), "{r}");
    run(&mut s, json!({"op": "align", "object": "lid", "to": "part", "x": "center", "y": "center", "z": "outside_max"}));
    assert_eq!(run(&mut s, json!({"op": "review"}))["verdict"], "ready");
    // Playbooks.
    let g = run(&mut s, json!({"op": "guide"}));
    for t in g["topics"].as_array().unwrap() {
        let p = run(&mut s, json!({"op": "guide", "topic": t["topic"]}));
        assert!(p["steps"].as_array().unwrap().len() >= 4);
    }
    assert_eq!(fail(&mut s, json!({"op": "guide", "topic": "printible"})), "E_PARAM");
}

#[test]
fn checkpoints_and_projects() {
    let mut s = session("ckpt");
    run(&mut s, json!({"op": "box", "name": "b"}));
    run(&mut s, json!({"op": "shade", "object": "b", "angle": 45}));
    run(&mut s, json!({"op": "unwrap", "object": "b", "method": "box"}));
    run(&mut s, json!({"op": "spec", "object": "b", "watertight": true}));
    run(&mut s, json!({"op": "checkpoint", "name": "good"}));
    run(&mut s, json!({"op": "delete", "object": "b"}));
    run(&mut s, json!({"op": "sphere", "name": "other"}));
    run(&mut s, json!({"op": "restore", "name": "good"}));
    assert_eq!(s.scene.names(), vec!["b"]);
    run(&mut s, json!({"op": "undo"}));
    assert_eq!(s.scene.names(), vec!["other"]);
    run(&mut s, json!({"op": "restore", "name": "good"}));
    assert_eq!(fail(&mut s, json!({"op": "restore", "name": "nope"})), "E_NOT_FOUND");
    // Everything survives a save and load.
    let project = s.to_project();
    let mut t = session("ckpt2");
    t.load_project(&project).unwrap();
    let m = t.mesh("b").unwrap();
    assert!(m.has_uvs() && m.tag_counts().len() == 6);
    assert_eq!(t.scene.objects[0].1.shade, Some(45.0));
    assert_eq!(t.scene.specs.len(), 1);
    assert_eq!(t.checkpoints.len(), 1);
    // And the log replays, checkpoints included.
    let log = s.log.clone();
    let mut u = session("ckpt3");
    u.replay(&log).unwrap();
    assert_eq!(u.scene.names(), vec!["b"]);
    assert!(u.mesh("b").unwrap().has_uvs());
}

#[test]
fn variants_and_recipes() {
    let mut s = session("var");
    run(&mut s, json!({"op": "box", "name": "base", "size": [2, 2, 0.2]}));
    let log = s.log.len();
    let r = run(&mut s, json!({"op": "variants", "size": 96, "vary": {"r": [0.2, 0.4, 0.6], "h": [1, 2, 3]},
        "ops": [{"op": "cylinder", "name": "post", "radius": "$r", "height": "=h/2", "anchor": "bottom"}, {"op": "taper", "object": "post", "factor": 0.5}]}));
    let v = r["variants"].as_array().unwrap();
    assert_eq!(v.len(), 3);
    assert_eq!(v[2]["result"]["size"][2], 1.5);
    assert_eq!(s.scene.names(), vec!["base"], "variants must leave the scene alone");
    assert_eq!(s.log.len(), log);
    // A failing variant is reported, not fatal; keep applies one.
    let r = run(&mut s, json!({"op": "variants", "size": 96, "vary": {"r": [0.3, -1]}, "keep": 1,
        "ops": [{"op": "sphere", "name": "ball", "radius": "$r"}]}));
    assert_eq!(r["variants"][1]["ok"], false);
    assert_eq!(s.scene.names(), vec!["base", "ball"]);
    let r = run(&mut s, json!({"op": "variants", "size": 96, "combine": true, "vary": {"a": [1, 2], "b": [1, 2, 3]}, "ops": [{"op": "box", "name": "v", "size": ["$a", "$b", 1]}]}));
    assert_eq!(r["variants"].as_array().unwrap().len(), 6);

    // Recipes: saved only if they work, run with arguments, all or nothing.
    let ops = json!([
        {"op": "cylinder", "name": "$name", "radius": "$r", "height": "$h", "anchor": "bottom"},
        {"op": "sphere", "name": "${name}_cap", "radius": "=r*1.5", "at": [0, 0, "$h"]},
        {"op": "boolean", "object": "$name", "tool": "${name}_cap", "mode": "union"}
    ]);
    run(&mut s, json!({"op": "recipe_save", "name": "post", "params": {"name": "post", "h": 2, "r": 0.1}, "ops": ops}));
    assert_eq!(s.scene.names(), vec!["base", "ball"]);
    let before = s.log.len();
    let r = run(&mut s, json!({"op": "recipe", "name": "post", "args": {"name": "gate", "h": 3}}));
    assert_eq!(r["steps"], 3);
    assert_eq!(s.log.len(), before + 3, "recipe steps are logged individually");
    let m = run(&mut s, json!({"op": "measure", "object": "gate"}));
    assert!((m["size"][2].as_f64().unwrap() - 3.15).abs() < 1e-6);
    assert_eq!(fail(&mut s, json!({"op": "recipe", "name": "post", "args": {"name": "gate"}})), "E_RECIPE");
    assert_eq!(s.log.len(), before + 3);
    assert_eq!(fail(&mut s, json!({"op": "recipe", "name": "post", "args": {"height": 3}})), "E_UNKNOWN_PARAM");
    assert_eq!(fail(&mut s, json!({"op": "recipe_save", "name": "bad", "ops": [{"op": "box", "size": "=nope*2"}]})), "E_RECIPE");
    assert_eq!(run(&mut s, json!({"op": "recipes"}))["recipes"].as_array().unwrap().len(), 1);
    let vars = json!({"w": 2, "n": 3});
    assert_eq!(kiln::guide::eval("max(w, n) ^ 2 - (1 + w) * -n / 3", vars.as_object().unwrap()).unwrap(), 12.0);
}

#[test]
fn reference_images() {
    let mut s = session("ref");
    let shot = |s: &mut Session, object: &str, view: &str, path: &str| {
        run(s, json!({"op": "render", "object": object, "mode": "silhouette", "views": [view], "labels": false, "axes": false, "size": 360, "path": path}));
    };
    run(&mut s, json!({"op": "lathe", "name": "vase", "profile": [[0, 0], [0.5, 0], [0.7, 0.8], [0.3, 1.6], [0.4, 1.8]], "segments": 64}));
    shot(&mut s, "vase", "front", "vase.png");
    let vol = clean(&mut s, "vase")["volume"].as_f64().unwrap();
    // Measure the picture.
    let r = run(&mut s, json!({"op": "reference_info", "image": "vase.png"}));
    assert!((r["width_to_height"].as_f64().unwrap() - 1.4 / 1.8).abs() < 0.01, "{r}");
    assert!(r["left_right_symmetry"].as_f64().unwrap() > 0.98);
    // Trace it back into a lathe: same shape as the original.
    let r = run(&mut s, json!({"op": "trace", "image": "vase.png", "mode": "lathe", "height": 1.8, "name": "copy", "segments": 64}));
    assert!(r["profile_points"].as_u64().unwrap() <= 8, "{r}");
    let v2 = clean(&mut s, "copy")["volume"].as_f64().unwrap();
    assert!((v2 / vol - 1.0).abs() < 0.02, "{v2} vs {vol}");
    // The copy matches the picture; a plain cylinder does not, and the report says where.
    let r = run(&mut s, json!({"op": "reference", "image": "vase.png", "object": "copy"}));
    assert!(r["match"].as_f64().unwrap() > 0.98, "{r}");
    run(&mut s, json!({"op": "cylinder", "name": "cyl", "radius": 0.5, "height": 1.8}));
    let r = run(&mut s, json!({"op": "reference", "image": "vase.png", "object": "cyl"}));
    assert!(r["match"].as_f64().unwrap() < 0.9, "{r}");
    assert!(r["biggest_differences"][0].as_str().unwrap().contains("too narrow"), "{r}");
    // The match can be an acceptance check.
    let r = run(&mut s, json!({"op": "spec", "object": "cyl", "matches_reference": {"image": "vase.png", "min": 0.95}}));
    assert_eq!(r["failing"], 1);
    let r = run(&mut s, json!({"op": "spec", "object": "copy", "matches_reference": {"image": "vase.png", "min": 0.95}}));
    assert_eq!(r["failing"], 0);
    // Trace an outline as an upright prism.
    run(&mut s, json!({"op": "prism", "name": "ell", "points": [[0, 0], [2, 0], [2, 0.5], [0.5, 0.5], [0.5, 1.5], [0, 1.5]], "height": 0.4, "rotate": [90, 0, 0]}));
    shot(&mut s, "ell", "front", "ell.png");
    let r = run(&mut s, json!({"op": "trace", "image": "ell.png", "height": 1.5, "depth": 0.4, "name": "ell2"}));
    assert_eq!(r["outline_points"], 6, "{r}");
    let v = clean(&mut s, "ell2")["volume"].as_f64().unwrap();
    assert!((v / (1.5 * 0.4) - 1.0).abs() < 0.02, "{v}");
    assert!(run(&mut s, json!({"op": "reference", "image": "ell.png", "object": "ell2"}))["match"].as_f64().unwrap() > 0.98);
    // Carve a solid from three views of a stepped block.
    run(&mut s, json!({"op": "box", "name": "car", "size": [1, 2.2, 0.5], "anchor": "bottom"}));
    run(&mut s, json!({"op": "box", "name": "cab", "size": [0.8, 1, 0.4], "at": [0, 0.1, 0.65]}));
    run(&mut s, json!({"op": "boolean", "object": "car", "tool": "cab", "mode": "union"}));
    let want = clean(&mut s, "car")["volume"].as_f64().unwrap();
    for v in ["front", "right", "top"] {
        shot(&mut s, "car", v, &format!("car_{v}.png"));
    }
    let r = run(&mut s, json!({"op": "carve", "front": "car_front.png", "right": "car_right.png", "top": "car_top.png", "height": 0.85, "name": "hull", "resolution": 72}));
    let size = r["result"]["size"].as_array().unwrap();
    for (i, w) in [1.0, 2.2, 0.85].iter().enumerate() {
        assert!((size[i].as_f64().unwrap() - w).abs() < 0.03, "axis {i}: {size:?}");
    }
    let got = clean(&mut s, "hull")["volume"].as_f64().unwrap();
    assert!((got / want - 1.0).abs() < 0.05, "{got} vs {want}");
    for v in ["front", "right", "top"] {
        let r = run(&mut s, json!({"op": "reference", "image": format!("car_{v}.png"), "object": "hull", "view": v}));
        assert!(r["match"].as_f64().unwrap() > 0.96, "{v}: {r}");
    }
    assert_eq!(fail(&mut s, json!({"op": "carve", "front": "car_front.png"})), "E_MISSING_PARAM");
    assert_eq!(fail(&mut s, json!({"op": "trace", "image": "missing.png"})), "E_IO");
}

#[test]
fn fixes_from_the_blender_comparison() {
    let mut s = session("ab");
    // Rounded bevels work on plain shapes.
    for (i, segments) in [2, 3].iter().enumerate() {
        let name = format!("b{i}");
        run(&mut s, json!({"op": "box", "name": name}));
        let r = run(&mut s, json!({"op": "bevel", "object": name, "width": 0.1, "segments": segments}));
        assert_eq!(r["result"]["watertight"], true);
        clean(&mut s, &name);
    }
    run(&mut s, json!({"op": "cylinder", "name": "c", "segments": 16}));
    run(&mut s, json!({"op": "bevel", "object": "c", "width": 0.08, "segments": 3}));
    clean(&mut s, "c");
    // Overlapping shells in one object are noted, not flagged as broken; join keeps shading.
    run(&mut s, json!({"op": "box", "name": "p"}));
    run(&mut s, json!({"op": "box", "name": "q", "at": [0.5, 0.2, 0.3]}));
    run(&mut s, json!({"op": "shade", "object": "p", "angle": 40}));
    run(&mut s, json!({"op": "join", "objects": ["p", "q"]}));
    let r = run(&mut s, json!({"op": "inspect", "object": "p"}));
    let text = r.to_string();
    assert!(text.contains("overlapping_shells") && !text.contains("self_intersections\""), "{text}");
    assert_eq!(r["shading"]["smooth_angle"], 40.0, "{}", r["shading"]);
    // GLB base colour is linear: sRGB 0.5 is about 0.214.
    run(&mut s, json!({"op": "box", "name": "g", "color": [0.5, 0.5, 0.5], "at": [5, 0, 0]}));
    let e = run(&mut s, json!({"op": "export", "path": "g.glb", "objects": ["g"]}));
    let bytes = std::fs::read(s.base_dir.join(e["path"].as_str().unwrap().trim_start_matches("./"))).unwrap();
    let n = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let doc: Value = serde_json::from_slice(&bytes[20..20 + n]).unwrap();
    let c = doc["materials"][0]["pbrMetallicRoughness"]["baseColorFactor"][0].as_f64().unwrap();
    assert!((c - 0.214).abs() < 0.005, "{c}");
}

#[test]
fn materials_textures_and_helpers() {
    let mut s = session("mat");
    // A leaf card: drawn texture with a cut-out, two-sided, scattered over a canopy.
    run(&mut s, json!({"op": "draw_texture", "path": "leaf.png", "size": 64, "shapes": [{"polygon": [[0.5, 0.0], [0.9, 0.5], [0.5, 1.0], [0.1, 0.5]], "color": "#4f8a2b"}]}));
    run(&mut s, json!({"op": "plane", "name": "leaf", "size": [0.3, 0.4]}));
    assert_eq!(fail(&mut s, json!({"op": "material", "object": "leaf", "texture": "leaf.png"})), "E_NO_UVS");
    run(&mut s, json!({"op": "unwrap", "object": "leaf", "method": "planar"}));
    let r = run(&mut s, json!({"op": "material", "object": "leaf", "texture": "leaf.png", "double_sided": true}));
    assert_eq!(r["materials"][0]["cutout"], 0.5);
    run(&mut s, json!({"op": "icosphere", "name": "canopy", "radius": 1, "at": [0, 0, 2]}));
    let r = run(&mut s, json!({"op": "scatter", "object": "leaf", "on": "canopy", "count": 40, "name": "leaves", "droop": 0.3}));
    assert_eq!(r["result"]["triangles"], 80);
    let r = run(&mut s, json!({"op": "inspect", "object": "leaves"}));
    assert_eq!(r["material"]["double_sided"], true);
    // Glow and glass.
    run(&mut s, json!({"op": "box", "name": "lamp", "color": "#ffcc66"}));
    run(&mut s, json!({"op": "material", "object": "lamp", "emission": "#ffcc66", "emission_strength": 2}));
    run(&mut s, json!({"op": "box", "name": "glass", "at": [2, 0, 0]}));
    run(&mut s, json!({"op": "material", "object": "glass", "opacity": 0.4}));
    assert_eq!(fail(&mut s, json!({"op": "material", "object": "glass", "opacity": 3})), "E_PARAM");
    run(&mut s, json!({"op": "render", "views": ["iso"], "size": 96}));
    // The GLB carries all of it, with the texture embedded.
    let e = run(&mut s, json!({"op": "export", "path": "m.glb", "merge": true}));
    assert_eq!(e["meshes_in_file"], 4);
    let bytes = std::fs::read(e["path"].as_str().unwrap()).unwrap();
    let n = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let doc: Value = serde_json::from_slice(&bytes[20..20 + n]).unwrap();
    let text = doc.to_string();
    for want in ["\"alphaMode\":\"MASK\"", "\"alphaMode\":\"BLEND\"", "\"doubleSided\":true", "emissiveFactor", "KHR_materials_emissive_strength", "baseColorTexture", "image/png"] {
        assert!(text.contains(want), "missing {want}");
    }
    // Materials survive a project round trip.
    let p = s.to_project();
    let mut s2 = Session::new(s.base_dir.clone());
    s2.load_project(&p).unwrap();
    let r = run(&mut s2, json!({"op": "inspect", "object": "leaves"}));
    assert_eq!(r["material"]["texture_size"], json!([64, 64]));
    // Loops, tapered tubes and a twist about a chosen point.
    let r = run(&mut s, json!({"op": "repeat", "count": 5, "ops": [{"op": "box", "name": "step_${i}", "size": [1, 0.3, 0.1], "at": [5, "=i*0.3", "=i*0.1"]}]}));
    assert_eq!(r["steps"], 5);
    assert!((s.mesh("step_4").unwrap().bbox().unwrap().1.z - 0.45).abs() < 1e-9);
    assert_eq!(fail(&mut s, json!({"op": "repeat", "count": 3, "ops": [{"op": "box", "name": "dup"}]})), "E_REPEAT");
    assert!(s.scene.index("dup").is_none());
    let r = run(&mut s, json!({"op": "tube", "name": "limb", "path": [[8, 0, 0], [8, 0, 1]], "radii": [0.3, 0.1], "segments": 12}));
    let size = r["result"]["size"].as_array().unwrap();
    assert!((size[0].as_f64().unwrap() - 0.6).abs() < 0.02, "{size:?}");
    clean(&mut s, "limb");
    run(&mut s, json!({"op": "twist", "object": "limb", "angle": 90, "pivot": [0, 0, 0]}));
}

#[test]
fn shapes_from_a_picture() {
    let mut s = session("seg");
    // A two-colour figure: a red body with a blue head.
    run(&mut s, json!({"op": "draw_texture", "path": "fig.png", "size": 200, "background": "#ffffff", "shapes": [{"rect": [0.3, 0.05, 0.7, 0.6], "color": "#c0392b"}, {"circle": [0.5, 0.75, 0.18], "color": "#2e5fb3"}]}));
    let r = run(&mut s, json!({"op": "segment", "image": "fig.png", "height": 2, "colors": 2}));
    let regions = r["regions"].as_array().unwrap();
    assert_eq!(regions.len(), 2, "{r}");
    assert!(regions[0]["color"].as_str().unwrap().starts_with("#b") || regions[0]["color"].as_str().unwrap().starts_with("#c"), "{}", regions[0]);
    // Inflate the whole outline: closed, as tall as asked, rounder than a slab.
    let r = run(&mut s, json!({"op": "trace", "image": "fig.png", "mode": "inflate", "height": 2, "name": "fig", "resolution": 60}));
    assert_eq!(r["result"]["watertight"], true);
    let size = r["result"]["size"].as_array().unwrap();
    assert!((size[2].as_f64().unwrap() - 2.0).abs() < 0.08, "{size:?}");
    assert!(size[1].as_f64().unwrap() > 0.3, "{size:?}");
    assert!(run(&mut s, json!({"op": "reference", "image": "fig.png", "object": "fig"}))["match"].as_f64().unwrap() > 0.93);
    // The picture goes onto the model.
    let r = run(&mut s, json!({"op": "project_texture", "object": "fig", "image": "fig.png"}));
    assert!(r["texture"].as_str().unwrap().ends_with("fig_projected.png"));
    assert!(s.mesh("fig").unwrap().has_uvs());
    run(&mut s, json!({"op": "render", "object": "fig", "beside": "fig.png", "views": ["front"], "size": 96}));
    // Parts: one coloured object per area, and a single area on request.
    let r = run(&mut s, json!({"op": "trace", "image": "fig.png", "mode": "inflate", "parts": true, "height": 2, "colors": 2, "name": "p", "resolution": 60}));
    assert_eq!(r["objects"].as_array().unwrap().len(), 2);
    assert!(s.scene.index("p_1").is_some() && s.scene.index("p_2").is_some());
    run(&mut s, json!({"op": "trace", "image": "fig.png", "region": 2, "height": 2, "colors": 2, "name": "head", "resolution": 60}));
    assert_eq!(fail(&mut s, json!({"op": "trace", "image": "fig.png", "region": 9, "height": 2, "colors": 2})), "E_NOT_FOUND");
}

#[test]
fn fixes_from_the_second_comparison() {
    let mut s = session("round2");
    // Several objects move as one rigid group; a trailing * matches by prefix.
    run(&mut s, json!({"op": "box", "name": "arm", "size": [1, 0.2, 0.2], "at": [1, 0, 1]}));
    run(&mut s, json!({"op": "box", "name": "arm_hand", "size": [0.2, 0.2, 0.2], "at": [1.6, 0, 1]}));
    let r = run(&mut s, json!({"op": "transform", "objects": ["arm*"], "rotate": [0, 0, 90], "pivot": [0.5, 0, 1]}));
    assert_eq!(r["moved_as_one"], true);
    let r = run(&mut s, json!({"op": "measure", "object": "arm_hand"}));
    let c = &r["center"];
    assert!((c[0].as_f64().unwrap() - 0.5).abs() < 1e-6 && (c[1].as_f64().unwrap() - 1.1).abs() < 1e-6, "{r}");
    assert_eq!(fail(&mut s, json!({"op": "transform", "objects": ["leg*"], "translate": [1, 0, 0]})), "E_NOT_FOUND");
    // A bevel that is too wide says which width would work.
    run(&mut s, json!({"op": "box", "name": "b", "size": [1, 1, 1]}));
    let e = s.exec(&json!({"op": "bevel", "object": "b", "width": 0.9, "segments": 3})).unwrap_err();
    assert!(e.hint.unwrap_or_default().contains("works here"));
    // A close-up keeps the rest of the scene in the picture.
    let r = run(&mut s, json!({"op": "render", "focus": ["arm_hand"], "views": ["front"], "size": 96, "path": "close.png"}));
    assert_eq!(r["objects"].as_array().unwrap().len(), 3);
    // A GLB comes back with its colours, glow and textures.
    run(&mut s, json!({"op": "reset"}));
    run(&mut s, json!({"op": "draw_texture", "path": "leaf.png", "size": 32, "shapes": [{"circle": [0.5, 0.5, 0.4], "color": "#4f8a2b"}]}));
    run(&mut s, json!({"op": "plane", "name": "leaf", "size": [0.3, 0.4]}));
    run(&mut s, json!({"op": "unwrap", "object": "leaf", "method": "planar"}));
    run(&mut s, json!({"op": "material", "object": "leaf", "texture": "leaf.png", "double_sided": true}));
    run(&mut s, json!({"op": "box", "name": "lamp", "size": [1, 1, 1], "at": [2, 0, 0], "color": "#ff8800"}));
    run(&mut s, json!({"op": "material", "object": "lamp", "emission": "#ffcc66"}));
    run(&mut s, json!({"op": "export", "path": "look.glb"}));
    run(&mut s, json!({"op": "reset"}));
    run(&mut s, json!({"op": "import", "path": "look.glb"}));
    let r = run(&mut s, json!({"op": "inspect", "object": "leaf"}));
    assert_eq!(r["material"]["double_sided"], true, "{r}");
    assert_eq!(r["material"]["cutout"], 0.5, "{r}");
    assert!(r["material"]["texture"].as_str().unwrap().contains("kiln_textures"));
    let r = run(&mut s, json!({"op": "inspect", "object": "lamp"}));
    assert!(r["material"]["emission"].is_array(), "{r}");
}

#[test]
fn image_start_and_detail_guidance() {
    let mut s = session("blockout");
    // A plain picture: dark figure (body, head) on white.
    run(&mut s, json!({"op": "draw_texture", "path": "ref.png", "size": 160, "background": "#ffffff", "shapes": [
        {"rect": [0.35, 0.05, 0.65, 0.6], "color": "#7a5a2a"}, {"circle": [0.5, 0.75, 0.16], "color": "#d9a880"}]}));
    let r = run(&mut s, json!({"op": "blockout", "image": "ref.png", "height": 2}));
    assert_eq!(r["guide"], "guide");
    assert!(r["parts"].as_array().unwrap().len() >= 2, "{r}");
    // The guide comes with the limbs it was built from, and they can be edited and rebuilt.
    let mut limbs = r["limbs"].clone();
    assert!(limbs.as_array().unwrap().len() >= 1, "{r}");
    limbs[0]["depth"] = json!(1.0);
    let rebuilt = run(&mut s, json!({"op": "skin", "image": "ref.png", "height": 2, "name": "guide", "replace": true, "limbs": limbs}));
    assert_eq!(rebuilt["result"]["watertight"], true, "{rebuilt}");
    // A skin by hand: two limbs become one closed body.
    let hand = run(&mut s, json!({"op": "skin", "name": "hand_made", "limbs": [
        {"name": "torso", "path": [[0, 0, 0.8], [0, 0, 1.3]], "radii": [0.16, 0.19], "depth": 0.65},
        {"name": "arm", "path": [[-0.18, 0, 1.3], [-0.6, 0, 1.0]], "radii": [0.07, 0.045]}]}));
    assert_eq!(hand["result"]["watertight"], true, "{hand}");
    assert_eq!(run(&mut s, json!({"op": "inspect", "object": "hand_made"}))["counts"]["components"], 1);
    run(&mut s, json!({"op": "delete", "object": "hand_made"}));
    assert!(r["picture"].as_str().unwrap().ends_with("guide_start.png"));
    let g = run(&mut s, json!({"op": "inspect", "object": "guide"}));
    assert!((r["result"]["size"][2].as_f64().unwrap() - 2.0).abs() < 0.08, "{r}");
    assert!(g["material"].get("texture").is_none(), "the guide is a plain shape");
    // With a side picture the depth follows it.
    run(&mut s, json!({"op": "draw_texture", "path": "side.png", "size": 160, "background": "#ffffff", "shapes": [{"rect": [0.45, 0.05, 0.55, 0.91], "color": "#7a5a2a"}]}));
    let r2 = run(&mut s, json!({"op": "blockout", "image": "ref.png", "side": "side.png", "height": 2, "name": "g2"}));
    let depth = r2["result"]["size"][1].as_f64().unwrap();
    assert!((depth - 0.233).abs() < 0.06, "{r2}");
    assert_eq!(fail(&mut s, json!({"op": "blockout", "image": "missing.png"})), "E_IO");

    // Sculpt: a mirrored bulge moves vertices outward on both sides.
    run(&mut s, json!({"op": "reset"}));
    run(&mut s, json!({"op": "icosphere", "name": "head", "radius": 1, "subdivisions": 3}));
    let before = run(&mut s, json!({"op": "measure", "object": "head"}))["size"][0].as_f64().unwrap();
    let r = run(&mut s, json!({"op": "sculpt", "object": "head", "at": [1, 0, 0], "radius": 0.5, "strength": 0.2, "mirror": "x"}));
    assert!(r["vertices_moved"].as_u64().unwrap() > 5);
    let after = run(&mut s, json!({"op": "measure", "object": "head"}))["size"][0].as_f64().unwrap();
    assert!((after - before - 0.4).abs() < 0.05, "{before} {after}");
    run(&mut s, json!({"op": "sculpt", "object": "head", "path": [[0, -1, -0.5], [0, -1, 0.5]], "radius": 0.2, "strength": -0.05}));
    run(&mut s, json!({"op": "sculpt", "object": "head", "at": [0, 0, 1], "radius": 0.4, "mode": "smooth"}));
    assert_eq!(fail(&mut s, json!({"op": "sculpt", "object": "head", "at": [9, 9, 9], "radius": 0.1})), "E_NO_OP");

    // A model of untouched basic shapes is called a blockout by review and export.
    run(&mut s, json!({"op": "reset"}));
    run(&mut s, json!({"op": "repeat", "count": 8, "ops": [{"op": "box", "name": "b${i}", "size": 1, "at": ["=i*1.0", 0, 0.5]}]}));
    // Boxes alone are a building or a crate: no note.
    assert!(run(&mut s, json!({"op": "review"})).get("detail").is_none());
    run(&mut s, json!({"op": "sphere", "name": "ball", "radius": 0.4, "at": [0, 0, 1.5]}));
    let r = run(&mut s, json!({"op": "review"}));
    assert_eq!(r["detail"]["plain_primitives"], 9, "{r}");
    let r = run(&mut s, json!({"op": "export", "path": "plain.glb"}));
    assert!(r["detail"]["do_next"].is_string());
    for i in 0..8 {
        run(&mut s, json!({"op": "bevel", "object": format!("b{i}"), "width": 0.05}));
    }
    let r = run(&mut s, json!({"op": "review"}));
    assert!(r.get("detail").is_none(), "{r}");
}

#[test]
fn fuse_previews_then_connects() {
    let mut s = session("fuse");
    run(&mut s, json!({"op": "capsule", "name": "torso", "radius": 0.22, "height": 0.5, "at": [0, 0, 1], "color": "#7a6a3a"}));
    run(&mut s, json!({"op": "icosphere", "name": "head", "radius": 0.2, "subdivisions": 2, "at": [0, 0, 1.6], "color": "#e0b090"}));
    run(&mut s, json!({"op": "tube", "name": "arm_l", "path": [[0.15, 0, 1.2], [0.7, 0, 0.9]], "radii": [0.09, 0.05], "color": "#7a6a3a"}));
    // Preview: a picture and numbers, and nothing changed.
    let r = run(&mut s, json!({"op": "fuse", "objects": ["torso", "head", "arm_*"], "name": "body", "blend": 0.05, "resolution": 48}));
    assert_eq!(r["applied"], false);
    assert!(std::path::Path::new(r["preview"]["picture"].as_str().unwrap()).exists());
    assert_eq!(s.scene.names().len(), 3);
    // Applied: one closed skin that keeps both colours.
    let r = run(&mut s, json!({"op": "fuse", "objects": ["torso", "head", "arm_*"], "name": "body", "blend": 0.05, "resolution": 48, "apply": true}));
    assert_eq!(r["colors_kept"], 2, "{r}");
    assert_eq!(r["result"]["watertight"], true, "{r}");
    assert_eq!(s.scene.names(), vec!["body".to_string()]);
    let i = run(&mut s, json!({"op": "inspect", "object": "body"}));
    assert_eq!(i["counts"]["components"], 1, "{i}");
    // The project replays to the same scene.
    run(&mut s, json!({"op": "export", "path": "body.glb"}));
}

#[test]
fn generators_and_vertex_rules() {
    let mut s = session("gen");
    // Loft: boxy to round sections, closed and smooth shaded.
    let r = run(&mut s, json!({"op": "loft", "name": "torso", "sections": [{"at": 0.8, "size": [0.16, 0.1]}, {"at": 1.2, "size": [0.2, 0.11], "square": 0.5}, {"at": 1.35, "size": [0.07, 0.06]}]}));
    assert_eq!(r["result"]["watertight"], true, "{r}");
    assert_eq!(fail(&mut s, json!({"op": "loft", "sections": [{"at": 0, "size": [1, 1]}, {"at": 0, "size": [1, 1]}]})), "E_PARAM");
    // Reshape: rule-based move, delete, and helpful errors.
    let r = run(&mut s, json!({"op": "reshape", "object": "torso", "where": "w < 0.2", "x": "x*1.3", "y": "y*1.3"}));
    assert!(r["vertices_matched"].as_u64().unwrap() > 0 && r["largest_move"].as_f64().unwrap() > 0.0, "{r}");
    run(&mut s, json!({"op": "sphere", "name": "cap", "radius": 0.2}));
    let r = run(&mut s, json!({"op": "reshape", "object": "cap", "where": "y < 0 and z < 0", "delete": true}));
    assert!(r["faces_deleted"].as_u64().unwrap() > 10, "{r}");
    assert!(fail(&mut s, json!({"op": "reshape", "object": "cap", "where": "q > 1", "delete": true})) == "E_PARAM");
    assert!(fail(&mut s, json!({"op": "reshape", "object": "cap", "where": "z > 99", "delete": true})) == "E_NO_OP");
    assert!(fail(&mut s, json!({"op": "reshape", "object": "cap", "push": "sin(", "where": "1"})) == "E_PARAM");
    // Flat tube and strands.
    let r = run(&mut s, json!({"op": "tube", "name": "lock", "path": [[0, 0, 0], [0, 0, 1]], "radii": [0.1, 0.01], "flat": 0.3}));
    let sz = r["result"]["size"].as_array().unwrap();
    let (sx, sy) = (sz[0].as_f64().unwrap(), sz[1].as_f64().unwrap());
    assert!(sx.min(sy) < sx.max(sy) * 0.5, "{r}");
    run(&mut s, json!({"op": "sphere", "name": "head", "radius": 0.12, "at": [0, 0, 1.6]}));
    let r = run(&mut s, json!({"op": "strands", "name": "hair", "on": "head", "where": "w > 0.5", "count": 30}));
    assert_eq!(r["strands"], 30, "{r}");
    assert!(fail(&mut s, json!({"op": "strands", "on": "head", "where": "z > 50"})) == "E_EMPTY_SELECTION");
    // Skin: carve limbs cut, colours show without asking, triangles stay within the budget.
    let r = run(&mut s, json!({"op": "skin", "name": "bowl", "resolution": 60, "limbs": [{"path": [[0, 0, 3]], "radii": 0.3, "color": "#884422"}, {"path": [[0, 0, 3.15]], "radii": 0.26, "carve": true}]}));
    assert!(r["result"]["size"][2].as_f64().unwrap() < 0.5, "the hollow should remove the top: {r}");
    assert!(r["result"]["triangles"].as_u64().unwrap() <= 4000, "{r}");
    // Tree, facade, roof.
    let r = run(&mut s, json!({"op": "tree", "name": "oak", "height": 4, "twigs": 80, "leaves": 60, "at": [10, 0, 0]}));
    assert!(r["branches"].as_u64().unwrap() > 10 && r["leaves_object"] == "oak_leaves", "{r}");
    let h = r["result"]["size"][2].as_f64().unwrap();
    assert!(h > 3.0 && h < 5.0, "{r}");
    let r = run(&mut s, json!({"op": "facade", "name": "front", "width": 4, "height": 5.2, "floors": 2, "bays": 3, "door": 1, "shutters": true, "gable": 40, "at": [20, 0, 0]}));
    assert_eq!(r["openings"], 6, "{r}");
    assert_eq!(r["result"]["watertight"], true, "{r}");
    for p in ["front_trim", "front_glass", "front_door", "front_shutters"] {
        assert!(s.scene.index(p).is_some(), "{p} missing");
    }
    assert!(fail(&mut s, json!({"op": "facade", "width": 1, "bays": 4, "window_width": 0.5})) == "E_PARAM");
    for kind in ["gable", "hip", "pyramid", "shed", "gambrel", "mansard"] {
        let r = run(&mut s, json!({"op": "roof", "name": format!("roof_{kind}"), "type": kind, "width": 4, "depth": 3, "tiles": 6, "at": [30, 0, 0]}));
        assert_eq!(r["result"]["watertight"], true, "{kind}: {r}");
        let i = run(&mut s, json!({"op": "inspect", "object": format!("roof_{kind}_tiles")}));
        assert_eq!(i["topology"]["watertight"], true, "{kind} tiles: {i}");
    }
    assert!(fail(&mut s, json!({"op": "roof", "type": "dome"})) == "E_PARAM");
    // Stylised variants: one fused trunk skin, a sagging swept roof with separate shingles, arched openings.
    let r = run(&mut s, json!({"op": "tree", "name": "toon", "style": "stylised", "leaves": 40, "skin_resolution": 70, "max_triangles": 3000, "at": [40, 0, 0]}));
    assert_eq!(r["one_skin"], true, "{r}");
    assert!(r["result"]["triangles"].as_u64().unwrap() <= 3000, "{r}");
    let r = run(&mut s, json!({"op": "roof", "name": "old", "width": 4, "depth": 3, "tiles": 6, "sag": 0.2, "sweep": 0.2, "at": [50, 0, 0]}));
    assert!(r["tiles"].as_u64().unwrap() > 30 && r["tiles_objects"].as_array().unwrap().len() == 3, "{r}");
    assert_eq!(r["result"]["watertight"], true, "{r}");
    let r = run(&mut s, json!({"op": "facade", "name": "arched", "width": 4, "bays": 2, "door": 0, "arch": 1, "at": [60, 0, 0]}));
    assert_eq!(r["result"]["watertight"], true, "{r}");
    assert!(r["result"]["triangles"].as_u64().unwrap() > 100, "the arches should be cut into the wall: {r}");
    // Prism along other axes, and transform says which pivot it used.
    let r = run(&mut s, json!({"op": "prism", "name": "side", "points": [[0, 0], [2, 0], [1, 1]], "height": 0.5, "axis": "x", "at": [70, 0, 0]}));
    let sz = r["result"]["size"].as_array().unwrap();
    assert!((sz[0].as_f64().unwrap() - 0.5).abs() < 1e-9 && (sz[2].as_f64().unwrap() - 1.0).abs() < 1e-9, "{r}");
    let i = run(&mut s, json!({"op": "inspect", "object": "side"}));
    assert!(i["volume"].as_f64().unwrap() > 0.0, "{i}");
    let r = run(&mut s, json!({"op": "prism", "name": "frontal", "points": [[0, 0], [2, 0], [1, 1]], "height": 0.5, "axis": "y", "at": [80, 0, 0]}));
    assert!((r["result"]["size"][1].as_f64().unwrap() - 0.5).abs() < 1e-9, "{r}");
    let r = run(&mut s, json!({"op": "transform", "object": "side", "rotate": [0, 0, 90]}));
    assert!(r["pivot_note"].is_string(), "{r}");
}

#[test]
fn triangle_budget_reports_and_fits() {
    let mut s = session("budget");
    let r = s.run_batch(&[
        serde_json::json!({"op":"budget","triangles":1500,"why":"small prop"}),
        serde_json::json!({"op":"box","name":"body","size":[2,2,2]}),
        serde_json::json!({"op":"sphere","name":"knob","radius":0.1,"segments":64,"at":[0,0,1.1]}),
    ], true);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["triangles"]["budget"], 1500);
    assert!(r["triangles"]["over_by"].as_u64().unwrap() > 0, "{r}");
    let c = s.exec(&serde_json::json!({"op":"budget"})).unwrap();
    assert_eq!(c["cost"]["objects"][0]["object"], "knob");
    assert!(c["cost"]["objects"][0]["verdict"].is_string(), "{c}");
    let rev = s.exec(&serde_json::json!({"op":"review"})).unwrap();
    assert!(rev.to_string().contains("over the budget"), "{rev}");
    let k = s.exec(&serde_json::json!({"op":"budget","kind":"tree"})).unwrap();
    assert!(k["reference_range"].is_string() && k["cost"]["budget"] == 1500, "{k}");
    let f = s.exec(&serde_json::json!({"op":"budget","fit":true})).unwrap();
    assert_eq!(f["fit"]["fits"], true, "{f}");
    // The budget survives a save and load.
    let p = s.to_project();
    let mut s2 = Session::new(s.base_dir.clone());
    s2.load_project(&p).unwrap();
    assert_eq!(s2.scene.budget, Some(1500));
    assert_eq!(s2.scene.budget_why.as_deref(), Some("small prop"));
}
