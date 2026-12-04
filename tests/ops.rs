//! End-to-end tests through the same JSON interface agents use.
use kiln::session::Session;
use serde_json::{json, Value};

fn session() -> Session {
    let dir = std::env::temp_dir().join(format!("kiln_test_{}", std::process::id()));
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

/// Assert an object is a clean closed solid and return its volume.
fn clean(s: &mut Session, name: &str) -> f64 {
    let r = run(s, json!({"op": "inspect", "object": name}));
    assert_eq!(r["verdict"], "clean", "{name} is not clean: {}", serde_json::to_string_pretty(&r["issues"]).unwrap());
    assert_eq!(r["topology"]["watertight"], true, "{name} is not watertight");
    r["volume"].as_f64().unwrap()
}

fn close(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol * b.abs().max(1e-9)
}

#[test]
fn primitives_are_clean_solids() {
    let mut s = session();
    let pi = std::f64::consts::PI;
    let cases: Vec<(Value, f64, f64)> = vec![
        (json!({"op": "box", "name": "a", "size": [2, 3, 4]}), 24.0, 1e-9),
        (json!({"op": "box", "name": "b", "size": 1, "segments": [2, 3, 4]}), 1.0, 1e-9),
        (json!({"op": "sphere", "name": "c", "radius": 1, "segments": 64}), 4.0 / 3.0 * pi, 0.01),
        (json!({"op": "icosphere", "name": "d", "radius": 1, "subdivisions": 4}), 4.0 / 3.0 * pi, 0.01),
        (json!({"op": "cylinder", "name": "e", "radius": 1, "height": 2, "segments": 128}), 2.0 * pi, 0.001),
        (json!({"op": "cone", "name": "f", "radius": 1, "height": 3, "segments": 128}), pi, 0.001),
        (json!({"op": "cone", "name": "g", "radius": 1, "top_radius": 0.5, "height": 1, "segments": 128}), pi * 1.75 / 3.0, 0.001),
        (json!({"op": "torus", "name": "h", "radius": 1, "tube_radius": 0.25, "segments": 128, "tube_segments": 64}), 2.0 * pi * pi * 0.0625, 0.005),
        (json!({"op": "capsule", "name": "i", "radius": 0.5, "height": 1, "segments": 64, "rings": 16}), pi * 0.25 + 4.0 / 3.0 * pi * 0.125, 0.01),
        (json!({"op": "prism", "name": "j", "points": [[0, 0], [2, 0], [2, 1], [1, 1], [1, 2], [0, 2]], "height": 2}), 6.0, 1e-9),
        (json!({"op": "prism", "name": "j2", "points": [[0, 0], [0, 2], [1, 2], [1, 1], [2, 1], [2, 0]], "height": 2}), 6.0, 1e-9),
        (json!({"op": "lathe", "name": "k", "profile": [[0, 0], [1, 0], [1, 2], [0, 2]], "segments": 128}), 2.0 * pi, 0.001),
        (json!({"op": "lathe", "name": "k2", "profile": [[0.5, 0], [1, 0], [1, 2], [0.5, 2]], "segments": 128}), 2.0 * pi, 0.001),
        (json!({"op": "lathe", "name": "k3", "profile": [[0.5, 0], [1, 0], [1, 2], [0.5, 2]], "segments": 128, "closed": true}), 2.0 * pi * 0.75, 0.001),
        (json!({"op": "lathe", "name": "k4", "profile": [[0.5, 2], [1, 2], [1, 0], [0.5, 0]], "segments": 64, "closed": true, "angle": 90}), 0.5 * pi * 0.75, 0.002),
        (json!({"op": "lathe", "name": "l", "profile": [[0, 0], [1, 0], [1, 2], [0, 2]], "segments": 64, "angle": 90}), pi / 2.0, 0.002),
        (json!({"op": "lathe", "name": "l2", "profile": [[0.5, 0], [1, 0], [1, 2], [0.5, 2]], "segments": 64, "angle": 180}), pi, 0.002),
        (json!({"op": "tube", "name": "m", "path": [[0, 0, 0], [0, 0, 2]], "radius": 0.5, "segments": 128}), pi * 0.5, 0.001),
        (json!({"op": "tube", "name": "n", "path": [[0, 0, 0], [1, 0, 0], [1, 1, 0], [1, 1, 1]], "radius": 0.1, "smooth": 2}), 0.0, 0.0),
        (json!({"op": "tube", "name": "o", "path": [[1, 0, 0], [0, 1, 0], [-1, 0, 0], [0, -1, 0]], "radius": 0.1, "closed": true, "smooth": 3}), 0.0, 0.0),
        (json!({"op": "hull", "name": "p", "points": [[0, 0, 0], [1, 0, 0], [0, 1, 0], [0, 0, 1], [1, 1, 1], [0.2, 0.2, 0.2]]}), 0.0, 0.0),
    ];
    for (op, want, tol) in cases {
        let r = run(&mut s, op.clone());
        let name = r["object"].as_str().unwrap().to_string();
        let vol = clean(&mut s, &name);
        if want > 0.0 {
            assert!(close(vol, want, tol.max(1e-12)), "{op}: volume {vol}, expected {want}");
        } else {
            assert!(vol > 0.0);
        }
    }
}

#[test]
fn extrude_inset_and_selection() {
    let mut s = session();
    run(&mut s, json!({"op": "box", "name": "b", "size": 2, "anchor": "bottom"}));
    let r = run(&mut s, json!({"op": "extrude", "object": "b", "faces": {"side": "+z"}, "distance": 1}));
    assert_eq!(r["side_faces"].as_array().unwrap().len(), 4);
    assert!(close(clean(&mut s, "b"), 12.0, 1e-9));
    run(&mut s, json!({"op": "inset", "object": "b", "faces": {"side": "+z", "extreme": true}, "thickness": 0.5, "depth": -0.5}));
    assert!(close(clean(&mut s, "b"), 12.0 - 0.5 * (1.0 + 4.0 + 2.0) / 3.0 * 1.0, 0.2));
    // inward extrusion makes a pocket
    run(&mut s, json!({"op": "box", "name": "c", "size": 2, "segments": [3, 3, 1]}));
    let f = run(&mut s, json!({"op": "faces", "object": "c", "faces": {"side": "+z"}}));
    assert_eq!(f["matched"], 9);
    run(&mut s, json!({"op": "extrude", "object": "c", "faces": {"side": "+z", "box": [[-0.4, -0.4, 0.9], [0.4, 0.4, 1.1]]}, "distance": -0.5}));
    assert!(close(clean(&mut s, "c"), 8.0 - 0.5 * 4.0 / 9.0, 1e-6));
    assert_eq!(fail(&mut s, json!({"op": "extrude", "object": "c", "faces": {"side": "+z", "box": [[5, 5, 5], [6, 6, 6]]}, "distance": 1})), "E_SELECTION_EMPTY");
    // sheet to solid
    run(&mut s, json!({"op": "plane", "name": "p", "size": 2, "segments": 2}));
    run(&mut s, json!({"op": "extrude", "object": "p", "faces": "all", "distance": 0.5, "keep_original": true}));
    assert!(close(clean(&mut s, "p"), 2.0, 1e-9));
    // individual
    run(&mut s, json!({"op": "box", "name": "d", "size": 1}));
    run(&mut s, json!({"op": "extrude", "object": "d", "faces": "all", "distance": 1, "individual": true}));
    assert!(close(clean(&mut s, "d"), 7.0, 1e-9));
}

#[test]
fn booleans() {
    let mut s = session();
    run(&mut s, json!({"op": "box", "name": "a", "size": 2}));
    run(&mut s, json!({"op": "box", "name": "b", "size": 2, "at": [1, 1, 1]}));
    run(&mut s, json!({"op": "boolean", "object": "a", "tool": "b", "mode": "union", "keep_tools": true}));
    assert!(close(clean(&mut s, "a"), 15.0, 1e-9));
    run(&mut s, json!({"op": "boolean", "object": "a", "tool": "b", "mode": "intersection", "keep_tools": true}));
    assert!(close(clean(&mut s, "a"), 8.0, 1e-9));
    run(&mut s, json!({"op": "box", "name": "c", "size": 1, "at": [1, 1, 1]}));
    run(&mut s, json!({"op": "boolean", "object": "a", "tool": "c", "mode": "difference"}));
    assert!(close(clean(&mut s, "a"), 7.0, 1e-9));
    assert_eq!(s.scene.names(), vec!["a", "b"]);
    // the merged result should be polygons again, not triangle soup
    let r = run(&mut s, json!({"op": "inspect", "object": "b"}));
    assert_eq!(r["counts"]["faces"], 6);
    // an open mesh is rejected with guidance
    run(&mut s, json!({"op": "plane", "name": "p"}));
    assert_eq!(fail(&mut s, json!({"op": "boolean", "object": "a", "tool": "p", "mode": "difference"})), "E_GEOMETRY");
    // trim
    run(&mut s, json!({"op": "sphere", "name": "s", "radius": 1, "segments": 64}));
    run(&mut s, json!({"op": "trim", "object": "s", "normal": [0, 0, 1]}));
    assert!(close(clean(&mut s, "s"), 2.0 / 3.0 * std::f64::consts::PI, 0.01));
    // cylinder through a box
    run(&mut s, json!({"op": "box", "name": "body", "size": [2, 1, 1]}));
    run(&mut s, json!({"op": "cylinder", "name": "hole", "radius": 0.3, "height": 3}));
    run(&mut s, json!({"op": "boolean", "object": "body", "tool": "hole", "mode": "difference"}));
    let v = clean(&mut s, "body");
    assert!(close(v, 2.0 - std::f64::consts::PI * 0.09, 0.01), "{v}");
}

#[test]
fn modifiers_keep_solids_clean() {
    let mut s = session();
    run(&mut s, json!({"op": "box", "name": "a", "size": 2}));
    run(&mut s, json!({"op": "subdivide", "object": "a", "levels": 3}));
    let v = clean(&mut s, "a");
    assert!(v > 2.5 && v < 8.0, "{v}");
    run(&mut s, json!({"op": "displace", "object": "a", "strength": 0.1, "scale": 0.5}));
    run(&mut s, json!({"op": "smooth", "object": "a", "iterations": 2}));
    run(&mut s, json!({"op": "decimate", "object": "a", "ratio": 0.3}));
    let r = run(&mut s, json!({"op": "inspect", "object": "a"}));
    assert_eq!(r["topology"]["watertight"], true);
    assert!(r["counts"]["faces"].as_u64().unwrap() <= 240);
    run(&mut s, json!({"op": "triangulate", "object": "a"}));

    run(&mut s, json!({"op": "box", "name": "half", "size": [1, 2, 2], "at": [0.5, 0, 0]}));
    run(&mut s, json!({"op": "mirror", "object": "half", "axis": "x"}));
    assert!(close(clean(&mut s, "half"), 8.0, 1e-9));

    run(&mut s, json!({"op": "box", "name": "arr", "size": 1}));
    run(&mut s, json!({"op": "array", "object": "arr", "count": 3, "offset": [2, 0, 0]}));
    let r = run(&mut s, json!({"op": "inspect", "object": "arr"}));
    assert_eq!(r["counts"]["components"], 3);
    assert!(close(r["volume"].as_f64().unwrap(), 3.0, 1e-9));
    let sep = run(&mut s, json!({"op": "separate", "object": "arr"}));
    assert_eq!(sep["objects"].as_array().unwrap().len(), 3);

    run(&mut s, json!({"op": "box", "name": "spoke", "size": [1, 0.1, 0.1], "at": [1, 0, 0]}));
    run(&mut s, json!({"op": "radial_array", "object": "spoke", "count": 6}));
    assert_eq!(run(&mut s, json!({"op": "inspect", "object": "spoke"}))["counts"]["components"], 6);

    run(&mut s, json!({"op": "sphere", "name": "cup", "radius": 1}));
    run(&mut s, json!({"op": "delete_faces", "object": "cup", "faces": {"box": [[-2, -2, 0.3], [2, 2, 2]]}}));
    let r = run(&mut s, json!({"op": "inspect", "object": "cup"}));
    assert_eq!(r["issues"][0]["code"], "open_boundary");
    assert_eq!(r["counts"]["holes"], 1);
    run(&mut s, json!({"op": "solidify", "object": "cup", "thickness": 0.1}));
    clean(&mut s, "cup");

    run(&mut s, json!({"op": "cylinder", "name": "col", "radius": 0.5, "height": 4, "segments": 16}));
    run(&mut s, json!({"op": "subdivide", "object": "col", "levels": 2, "smooth": false}));
    run(&mut s, json!({"op": "twist", "object": "col", "angle": 90}));
    run(&mut s, json!({"op": "taper", "object": "col", "factor": 0.5}));
    run(&mut s, json!({"op": "bend", "object": "col", "angle": 45}));
    clean(&mut s, "col");
}

#[test]
fn bevel() {
    let mut s = session();
    run(&mut s, json!({"op": "box", "name": "a", "size": 2}));
    run(&mut s, json!({"op": "bevel", "object": "a", "width": 0.2}));
    let v = clean(&mut s, "a");
    assert!(v < 8.0 && v > 7.5, "{v}");
    let r = run(&mut s, json!({"op": "inspect", "object": "a"}));
    assert_eq!(r["counts"]["faces"], 26);
    run(&mut s, json!({"op": "cylinder", "name": "c", "radius": 1, "height": 1, "segments": 24}));
    run(&mut s, json!({"op": "bevel", "object": "c", "width": 0.1, "segments": 2}));
    let v = clean(&mut s, "c");
    assert!(v < std::f64::consts::PI && v > 2.8, "{v}");
    run(&mut s, json!({"op": "prism", "name": "l", "points": [[0, 0], [2, 0], [2, 1], [1, 1], [1, 2], [0, 2]], "height": 1}));
    run(&mut s, json!({"op": "bevel", "object": "l", "width": 0.1}));
    clean(&mut s, "l");
}

#[test]
fn issue_detection_and_repair() {
    let mut s = session();
    // flipped faces
    run(&mut s, json!({"op": "box", "name": "a"}));
    run(&mut s, json!({"op": "flip", "object": "a", "faces": {"side": "+z"}}));
    let r = run(&mut s, json!({"op": "inspect", "object": "a"}));
    assert_eq!(r["verdict"], "broken");
    assert!(r["issues"].as_array().unwrap().iter().any(|i| i["code"] == "inconsistent_winding"));
    run(&mut s, json!({"op": "recalc_normals", "object": "a"}));
    clean(&mut s, "a");
    // inside out
    run(&mut s, json!({"op": "flip", "object": "a"}));
    let r = run(&mut s, json!({"op": "inspect", "object": "a"}));
    assert!(r["issues"].as_array().unwrap().iter().any(|i| i["code"] == "inverted_normals"));
    // unwelded soup, hole, then one-step repair
    run(&mut s, json!({"op": "mesh", "name": "soup", "vertices": [[0,0,0],[1,0,0],[0,1,0], [0,0,0],[1,0,0],[0,0,1], [1,0,0],[0,1,0],[0,0,1]], "faces": [[0,2,1],[3,4,5],[6,7,8]]}));
    let r = run(&mut s, json!({"op": "inspect", "object": "soup"}));
    let codes: Vec<&str> = r["issues"].as_array().unwrap().iter().map(|i| i["code"].as_str().unwrap()).collect();
    assert!(codes.contains(&"duplicate_vertices") && codes.contains(&"open_boundary"), "{codes:?}");
    let rep = run(&mut s, json!({"op": "repair", "object": "soup"}));
    assert_eq!(rep["stages"]["vertices_welded"], 5);
    assert_eq!(rep["stages"]["holes_filled"], 1);
    clean(&mut s, "soup");
    // overlapping shells in one object are noted, not an error
    run(&mut s, json!({"op": "box", "name": "x1"}));
    run(&mut s, json!({"op": "box", "name": "x2", "at": [0.5, 0.5, 0.5]}));
    run(&mut s, json!({"op": "join", "objects": ["x1", "x2"]}));
    let r = run(&mut s, json!({"op": "inspect", "object": "x1"}));
    assert!(r["issues"].as_array().unwrap().iter().any(|i| i["code"] == "overlapping_shells"), "{}", r["issues"]);
    // non-manifold edge: two boxes sharing one edge
    run(&mut s, json!({"op": "box", "name": "n1"}));
    run(&mut s, json!({"op": "box", "name": "n2", "at": [1, 1, 0]}));
    run(&mut s, json!({"op": "join", "objects": ["n1", "n2"]}));
    run(&mut s, json!({"op": "weld", "object": "n1"}));
    let r = run(&mut s, json!({"op": "inspect", "object": "n1"}));
    assert!(r["issues"].as_array().unwrap().iter().any(|i| i["code"] == "non_manifold_edges"), "{}", r["issues"]);
}

#[test]
fn strict_errors_guide_the_agent() {
    let mut s = session();
    let e = s.exec(&json!({"op": "boxx"})).unwrap_err();
    assert_eq!(e.code, "E_UNKNOWN_OP");
    assert!(e.hint.unwrap().contains("'box'"));
    let e = s.exec(&json!({"op": "box", "sise": 2})).unwrap_err();
    assert_eq!(e.code, "E_UNKNOWN_PARAM");
    assert!(e.hint.unwrap().contains("'size'"));
    run(&mut s, json!({"op": "box", "name": "body"}));
    assert_eq!(fail(&mut s, json!({"op": "box", "name": "body"})), "E_EXISTS");
    let e = s.exec(&json!({"op": "extrude", "object": "bdy", "faces": "all", "distance": 1})).unwrap_err();
    assert_eq!(e.code, "E_NOT_FOUND");
    assert!(e.hint.unwrap().contains("'body'"));
    assert_eq!(fail(&mut s, json!({"op": "sphere", "radius": -1})), "E_PARAM");
    assert_eq!(fail(&mut s, json!({"op": "extrude", "object": "body", "distance": 1})), "E_MISSING_PARAM");
    assert_eq!(fail(&mut s, json!({"op": "prism", "points": [[0, 0], [1, 1], [1, 0], [0, 1]]})), "E_GEOMETRY");
}

#[test]
fn batches_undo_and_projects() {
    let mut s = session();
    let r = s.run_batch(&[json!({"op": "box", "name": "a"}), json!({"op": "nope"})], true);
    assert_eq!(r["ok"], false);
    assert_eq!(r["failed_index"], 1);
    assert!(s.scene.objects.is_empty(), "atomic batch must roll back");
    let r = s.run_batch(&[json!({"op": "box", "name": "a"}), json!({"op": "sphere", "name": "b"}), json!({"op": "transform", "object": "a", "scale": 2})], true);
    assert_eq!(r["ok"], true);
    run(&mut s, json!({"op": "undo"}));
    assert_eq!(run(&mut s, json!({"op": "measure", "object": "a"}))["size"], json!([1.0, 1.0, 1.0]));
    // save, load, undo by replay
    let project = s.to_project();
    let mut t = session();
    t.load_project(&project).unwrap();
    assert_eq!(t.scene.names(), vec!["a", "b"]);
    run(&mut t, json!({"op": "undo"}));
    assert_eq!(t.scene.names(), vec!["a"]);
}

#[test]
fn placement_helpers() {
    let mut s = session();
    run(&mut s, json!({"op": "box", "name": "base", "size": [4, 4, 1], "anchor": "bottom"}));
    run(&mut s, json!({"op": "cylinder", "name": "post", "radius": 0.5, "height": 2, "at": [9, 9, 9]}));
    run(&mut s, json!({"op": "align", "object": "post", "to": "base", "x": "center", "y": "center", "z": "outside_max"}));
    let m = run(&mut s, json!({"op": "measure", "object": "post", "to": "base"}));
    assert_eq!(m["min"], json!([-0.5, -0.5, 1.0]));
    assert_eq!(m["bbox_gap"], json!([0.0, 0.0, 0.0]));
    run(&mut s, json!({"op": "transform", "object": "post", "rotate": [90, 0, 0], "pivot": "bottom"}));
    let m = run(&mut s, json!({"op": "measure", "object": "post"}));
    assert_eq!(m["size"], json!([1.0, 2.0, 1.0]));
    run(&mut s, json!({"op": "transform", "object": "post", "scale": [-1, 1, 1]}));
    clean(&mut s, "post");
    run(&mut s, json!({"op": "box", "name": "far", "at": [50, 0, 0]}));
    let r = run(&mut s, json!({"op": "inspect"}));
    assert_eq!(r["floating_objects"]["names"], json!(["far"]));
}

#[test]
fn files_round_trip_and_render() {
    let mut s = session();
    run(&mut s, json!({"op": "box", "name": "a", "size": [1, 2, 3], "at": [1, 2, 3]}));
    run(&mut s, json!({"op": "torus", "name": "t"}));
    for ext in ["obj", "stl", "ply", "glb"] {
        let path = format!("rt.{ext}");
        run(&mut s, json!({"op": "export", "path": path, "objects": ["a"]}));
        let r = run(&mut s, json!({"op": "import", "path": path, "name": format!("in_{ext}")}));
        let name = r["objects"][0]["object"].as_str().unwrap().to_string();
        assert!(close(clean(&mut s, &name), 6.0, 1e-5), "{ext}");
        let m = run(&mut s, json!({"op": "measure", "object": name, "to": "a"}));
        let off = m["center_offset"].as_array().unwrap();
        assert!(off.iter().all(|c| c.as_f64().unwrap().abs() < 1e-5), "{ext}: axis conversion moved the object: {off:?}");
    }
    let r = run(&mut s, json!({"op": "export", "path": "scene.glb"}));
    let bytes = std::fs::read(r["path"].as_str().unwrap()).unwrap();
    assert_eq!(&bytes[..4], b"glTF");
    assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize, bytes.len());
    let r = run(&mut s, json!({"op": "render", "views": ["iso", {"azimuth": 120, "elevation": 40}], "size": 128, "wireframe": true}));
    let png = std::fs::read(r["path"].as_str().unwrap()).unwrap();
    assert_eq!(&png[1..4], b"PNG");
    assert_eq!(r["width"], 258);
}

#[test]
fn every_documented_example_runs() {
    // The examples in the op table are the documentation: they must be valid operations.
    for d in kiln::handlers::ops() {
        let ex: Value = serde_json::from_str(d.example).unwrap_or_else(|e| panic!("{}: example is not JSON: {e}", d.name));
        assert_eq!(ex["op"], d.name, "example of {} uses a different op", d.name);
        let known: Vec<&str> = d.params.iter().chain(if d.creates { kiln::session::CREATE_PARAMS.iter() } else { [].iter() }).map(|p| p.name).collect();
        for k in ex.as_object().unwrap().keys().filter(|k| *k != "op") {
            assert!(known.contains(&k.as_str()), "{}: example uses unknown parameter {k}", d.name);
        }
        for p in d.params.iter().filter(|p| p.req) {
            assert!(ex.get(p.name).is_some(), "{}: example is missing required parameter {}", d.name, p.name);
        }
        if d.creates && !["hull", "trace", "carve", "strands"].contains(&d.name) {
            let mut s = session();
            run(&mut s, ex);
        }
    }
}

#[test]
fn generators_colour_with_a_tone_map() {
    let mut s = session();
    // The rock stays one closed object and carries its colour variation as UVs into a small texture.
    let r = run(&mut s, json!({"op": "rock", "seed": 2, "moss": 0.5, "cracks": 2}));
    assert_eq!(r["tones"], true);
    assert!(r.get("moss_object").is_none());
    let l = run(&mut s, json!({"op": "scene"}));
    let o = l["objects"].as_array().unwrap();
    assert_eq!(o.len(), 1);
    assert_eq!(o[0]["uvs"], true);
    let plain = run(&mut s, json!({"op": "rock", "name": "plain", "seed": 2, "moss": 0.5, "tones": false}));
    assert!(plain.get("moss_object").is_some());
    // The same number of triangles either way: colour costs nothing.
    let both = run(&mut s, json!({"op": "rock", "name": "a", "seed": 5}))["triangles"].as_u64().unwrap();
    let flat = run(&mut s, json!({"op": "rock", "name": "b", "seed": 5, "tones": false}))["triangles"].as_u64().unwrap();
    assert_eq!(both, flat);
    let t = run(&mut s, json!({"op": "tree", "name": "oak", "style": "stylised", "foliage": "clumps"}));
    assert_eq!(t["crown_objects"].as_array().unwrap().len(), 1);
    assert!(t.get("crown_tones").is_some());
}

#[test]
fn reference_page_is_current() {
    // docs/reference.html is the published reference. Regenerate it with:
    //   cargo run --release -- reference > docs/reference.html
    let on_disk = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/reference.html")).unwrap_or_default();
    assert!(on_disk == kiln::reference::html(), "docs/reference.html is stale: run `cargo run --release -- reference > docs/reference.html` and republish the artifact");
    // Every issue code the analyser can emit is documented.
    let src = include_str!("../src/analysis.rs");
    for (code, ..) in kiln::reference::ISSUES {
        assert!(src.contains(&format!("code: \"{code}\"")), "documented issue {code} is not emitted by analysis.rs");
    }
    assert_eq!(src.matches("code: \"").count(), kiln::reference::ISSUES.len(), "an issue code is missing from the reference");
}

#[test]
fn splines_make_clean_solids() {
    let mut s = session();
    run(&mut s, json!({"op":"sweep","name":"horn","path":[[0,0,0],[0.1,0,0.25],[0.3,0,0.4],[0.45,0,0.35]],"size":0.08,"scale":[1,0.7,0.35,0]}));
    assert!(clean(&mut s, "horn") > 0.0);
    run(&mut s, json!({"op":"sweep","name":"frame","path":[[0,0,0],[1,0,0],[1,0,1],[0,0,1]],"closed":true,"path_corners":true,"profile":"half","size":[0.06,0.03]}));
    assert!(clean(&mut s, "frame") > 0.0);
    run(&mut s, json!({"op":"sweep","name":"morph","path":[[0,0,0],[0,0.1,0.3],[0,0.3,0.5]],"profiles":[{"at":0,"profile":"circle","size":0.02},{"at":1,"profile":"lens","size":[0.1,0.02]}]}));
    assert!(clean(&mut s, "morph") > 0.0);
    run(&mut s, json!({"op":"patch","name":"leaf","grid":[[[0,0,0],[0,0,0],[0,0,0]],[[-0.06,0.1,0.02],[0,0.1,0],[0.06,0.1,0.02]],[[0,0.28,-0.03],[0,0.28,-0.03],[0,0.28,-0.03]]],"thickness":0.006}));
    assert!(clean(&mut s, "leaf") > 0.0);
    let r = run(&mut s, json!({"op":"profile_loft","name":"body","side":[[-2,0.25],[-2.05,0.6],[-0.9,0.8],[-0.3,1.35],[0.9,1.35],[1.6,0.95],[2.05,0.85],[2.05,0.3],[1.6,0.2],[-1.6,0.2]],"top":[[-2.05,0],[-1.9,0.85],[1.9,0.88],[2.05,0],[1.9,-0.88],[-1.9,-0.85]],"square":[0.45,0.85]}));
    assert!(r["rings"].as_u64().unwrap() <= 18);
    clean(&mut s, "body");
    let r = run(&mut s, json!({"op":"inspect","object":"body"}));
    let size = &r["bbox"]["size"];
    assert!(close(size[0].as_f64().unwrap(), 4.1, 0.03) && close(size[1].as_f64().unwrap(), 1.76, 0.12) && close(size[2].as_f64().unwrap(), 1.15, 0.07), "{size}");
    run(&mut s, json!({"op":"lathe","name":"vase","profile":[[0,0],[0.3,0],[0.45,0.4],[0.2,0.9],[0.28,1.1]],"curve":true,"corners":[1]}));
    run(&mut s, json!({"op":"prism","name":"blob","points":[[0,0],[1,0.2],[0.8,1],[-0.2,0.8]],"curve":true,"height":0.2}));
    assert!(clean(&mut s, "blob") > 0.0);
    assert_eq!(fail(&mut s, json!({"op":"prism","points":[[0,0],[1,0],[1,1]],"corners":[0]})), "E_PARAM");
}

#[test]
fn voxel_blockout_rebuilds_clean() {
    let mut s = session();
    run(&mut s, json!({"op":"voxels","name":"b","cell":0.1,"smooth":0,"mirror":true,"shapes":[{"box":[[0,-1,0],[0.5,1,0.6]]},{"ball":[0.5,0.6,0.3],"radius":0.2,"carve":true}]}));
    let r = run(&mut s, json!({"op":"inspect","object":"b"}));
    let size = &r["bbox"]["size"];
    assert!(close(size[0].as_f64().unwrap(), 1.0, 0.01), "mirrored width {size}");
    let r = run(&mut s, json!({"op":"rebuild","object":"b","axis":"y","as":"sec"}));
    assert_eq!(r["pieces"], 1);
    assert!(r["triangles"].as_u64().unwrap() < 600, "{}", r["triangles"]);
    clean(&mut s, "sec");
    // A plain box needs only its two end rings.
    run(&mut s, json!({"op":"voxels","name":"slab","cell":0.1,"smooth":0,"shapes":[{"box":[[-1,-0.5,0],[1,0.5,0.6]]}]}));
    let r = run(&mut s, json!({"op":"rebuild","object":"slab","axis":"x","as":"slab2"}));
    assert_eq!(r["pieces"], 1);
    assert!(r["triangles"].as_u64().unwrap() < 120, "{}", r["triangles"]);
    // Two legs under a body come out as separate pieces.
    run(&mut s, json!({"op":"voxels","name":"guy","cell":0.05,"smooth":0,"mirror":true,"shapes":[{"line":[[0.12,0,0],[0.12,0,0.8]],"radius":0.08},{"line":[[0,0,0.8],[0,0,1.3]],"radius":0.2}]}));
    let r = run(&mut s, json!({"op":"rebuild","object":"guy","as":"guy2"}));
    assert_eq!(r["pieces"], 3, "{r}");
    let r = run(&mut s, json!({"op":"rebuild","object":"guy","method":"planes","triangles":200,"as":"guy3"}));
    assert!(r["triangles"].as_u64().unwrap() <= 200);
    clean(&mut s, "guy3");
}

#[test]
fn voxel_shapes_keep_position_and_upright_loft() {
    let mut s = session();
    let r = run(&mut s, json!({"op":"voxels","name":"v","cell":0.1,"smooth":0,"shapes":[{"box":[[1,1,1],[1.5,1.4,1.3]]}]}));
    assert_eq!(r["result"]["bbox"], json!([[1.0,1.0,1.0],[1.5,1.4,1.3]]));
    let r = run(&mut s, json!({"op":"profile_loft","name":"torso","axis":"z","side":[[-0.2,0.8],[0.2,0.8],[0.28,1.3],[0.1,1.5],[-0.1,1.5],[-0.28,1.3]],"top":[[-0.12,0.8],[0.12,0.8],[0.15,1.3],[0,1.5],[-0.15,1.3]]}));
    let size = &r["result"]["size"];
    assert!(size[2].as_f64().unwrap() > 0.65 && size[0].as_f64().unwrap() > size[1].as_f64().unwrap(), "{size}");
    clean(&mut s, "torso");
}

#[test]
fn rebuild_slanted_limbs_in_pieces() {
    let mut s = session();
    // A body with one arm sloping down and out at 45 degrees.
    run(&mut s, json!({"op":"voxels","name":"fig","cell":0.04,"smooth":0,"shapes":[{"line":[[0,0,0.4],[0,0,1.2]],"radius":0.18},{"line":[[0.15,0,1.1],[0.65,0,0.6]],"radius":0.06}]}));
    // A slanted axis follows the arm: one piece, few rings.
    let r = run(&mut s, json!({"op":"rebuild","object":"fig","axis":[1,0,-1],"as":"arm_only"}));
    assert!(r["triangles"].as_u64().unwrap() > 0, "{r}");
    let r = run(&mut s, json!({"op":"rebuild","object":"fig","as":"parts","pieces":[
        {"name":"torso","box":[[-0.3,-0.3,0.3],[0.2,0.3,1.3]],"axis":"z"},
        {"name":"arm","box":[[0.2,-0.3,0.4],[0.8,0.3,1.2]],"axis":[0.7,0,-0.7]}
    ]}));
    let built = r["pieces_built"].as_array().unwrap();
    assert_eq!(built.len(), 2, "{r}");
    assert!(built.iter().all(|p| p["triangles"].as_u64().unwrap() > 0), "{r}");
    let r = run(&mut s, json!({"op":"inspect","object":"parts"}));
    let bb = &r["bbox"];
    assert!(bb["max"][0].as_f64().unwrap_or(bb["size"][0].as_f64().unwrap()) > 0.5, "arm kept: {bb}");
    // A piece box that misses the blockout is an error naming the piece.
    let e = s.exec(&json!({"op":"rebuild","object":"fig","pieces":[{"name":"nothing","box":[[5,5,5],[6,6,6]]}]}));
    assert!(e.is_err());
}

#[test]
fn humanoid_starting_bodies() {
    let mut s = session();
    for base in kiln::humanoid::names() {
        run(&mut s, json!({"op": "reset"}));
        let r = run(&mut s, json!({"op": "humanoid", "base": base, "height": 1.8, "max_triangles": 1500}));
        let size = r["result"]["size"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
        assert!(close(size[2], 1.8, 0.06), "{base}: height {}", size[2]);
        let names: Vec<&str> = r["limbs"].as_array().unwrap().iter().map(|l| l["name"].as_str().unwrap()).collect();
        for joint in ["Hips", "Chest", "Head", "UpperArm.L", "LowerArm.R", "Hand.L", "UpperLeg.R", "LowerLeg.L", "Foot.R"] {
            assert!(names.contains(&joint), "{base} lacks {joint}");
        }
        assert!(r["humanoid"]["source"]["licence"].as_str().unwrap().starts_with("CC0"), "{base} needs a CC0 source");
        clean(&mut s, "body");
    }
    run(&mut s, json!({"op": "reset"}));
    let r = run(&mut s, json!({"op": "humanoid", "base": "adult_male", "arms": 0, "limbs": {"Hand": {"color": "#ff0000"}, "Neck": {"remove": true}}, "add": [{"name": "ear", "path": [[0.08, -0.08, 1.64]], "radii": 0.03, "mirror": true}]}));
    let limbs = r["limbs"].as_array().unwrap();
    let get = |n: &str| limbs.iter().find(|l| l["name"] == n).cloned();
    assert!(get("Neck").is_none());
    assert_eq!(get("Hand.R").unwrap()["color"], "#ff0000");
    assert!(get("ear.L").is_some() && get("ear.R").is_some());
    let hand = get("Hand.L").unwrap();
    let sh = get("UpperArm.L").unwrap()["path"][0][2].as_f64().unwrap();
    assert!((hand["path"][0][2].as_f64().unwrap() - sh).abs() < 0.06, "arms 0 is a T-pose");
    assert!(fail(&mut s, json!({"op": "humanoid", "base": "robot"})).starts_with("E_PARAM"));
}

#[test]
fn foliage_cards_export_to_the_engine_with_the_foliage_shader() {
    let mut s = session();
    let crown = json!([{"center": [0, 0, 2], "size": [1, 1, 0.8]}]);
    let mesh = run(&mut s, json!({"op": "foliage", "crown": crown, "leaf": "oval", "name": "m"}));
    let cards = run(&mut s, json!({"op": "foliage", "crown": crown, "leaf": "oval", "style": "cards", "name": "c"}));
    assert_eq!(cards["style"], "cards");
    assert!(std::path::Path::new(cards["atlas"].as_str().unwrap()).is_file(), "the atlas is written");
    assert!(cards["triangles"].as_u64().unwrap() < mesh["triangles"].as_u64().unwrap(), "cards cost fewer triangles: {} vs {}", cards["triangles"], mesh["triangles"]);
    let square = run(&mut s, json!({"op": "foliage", "crown": crown, "leaf": "oval", "style": "cards", "card_shape": "square", "name": "q"}));
    assert!(square["triangles"].as_u64().unwrap() < cards["triangles"].as_u64().unwrap());
    // A game project folder: the shader goes to its assets/materials/kiln/.
    let game = std::env::temp_dir().join(format!("kiln_game_{}", std::process::id()));
    std::fs::create_dir_all(game.join("assets/models")).unwrap();
    std::fs::write(game.join("project.gameengine.json"), "{}").unwrap();
    let glb = game.join("assets/models/bush.glb");
    let r = run(&mut s, json!({"op": "export", "path": glb.to_string_lossy(), "objects": ["c", "c_core"], "engine": true}));
    assert_eq!(r["engine"]["materials"][0]["shader"], "foliage");
    let meta = std::fs::read_to_string(game.join("assets/models/bush.glb.gmeta")).unwrap();
    assert!(meta.contains("[settings.materials.\"c\"]") && meta.contains(kiln::shaders::SHADERS[0].guid) && meta.contains("windHeight"), "{meta}");
    assert!(!meta.contains("c_core"), "the core keeps the engine's standard material");
    let ts = std::fs::read_to_string(game.join("assets/materials/kiln/foliage.material.ts")).unwrap();
    assert!(ts.contains("blend: 'mask'") && ts.contains("vertexOffset"));
    let again = std::fs::read_to_string(game.join("assets/models/bush.glb.gmeta")).unwrap();
    run(&mut s, json!({"op": "export", "path": glb.to_string_lossy(), "objects": ["c"], "engine": true}));
    assert_eq!(std::fs::read_to_string(game.join("assets/models/bush.glb.gmeta")).unwrap().lines().next(), again.lines().next(), "re-export keeps the model's GUID");
}

#[test]
fn shader_op_lists_reads_and_assigns() {
    let mut s = session();
    let list = run(&mut s, json!({"op": "shader"}));
    assert_eq!(list["shaders"][0]["shader"], "foliage");
    let one = run(&mut s, json!({"op": "shader", "name": "foliage"}));
    assert!(one["shader"]["source"].as_str().unwrap().contains("@gameengine/materials"));
    run(&mut s, json!({"op": "box", "name": "hedge"}));
    run(&mut s, json!({"op": "shader", "name": "foliage", "objects": ["hedge"], "params": {"windStrength": 0.02}}));
    assert_eq!(fail(&mut s, json!({"op": "shader", "name": "foliage", "objects": ["hedge"], "params": {"wobble": 1}})), "E_PARAM");
    assert_eq!(fail(&mut s, json!({"op": "shader", "name": "water", "objects": ["hedge"]})), "E_PARAM");
    let info = run(&mut s, json!({"op": "inspect", "object": "hedge"}));
    let _ = info;
    run(&mut s, json!({"op": "shader", "name": "none", "objects": ["hedge"]}));
}
