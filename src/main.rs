use kiln::handlers;
use kiln::mcp::Server;
use kiln::session::Session;
use serde_json::{json, Value};
use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = r#"kiln - headless 3D modeling for AI agents. JSON in, JSON out, no UI.

USAGE
  kiln run [FILE|-] [--project P] [--dir D] [--no-atomic] [--full] [--pretty]
      Run operations from a JSON file or stdin. The input is an array of
      operations, one operation object, or {"ops": [...], "atomic": bool}.
      Batches of more than 12 operations print a short result: full output
      for checks and renders, a short form for each change. --full prints all.
      Every batch of 2 or more starts with "at_a_glance": total triangles,
      objects with mesh issues, and how many hints and warnings to read.
  kiln do '<json>' [--project P] [--dir D] [--pretty]
      Run operations given inline.
  kiln ops [NAME...] [--json]
      List every operation on one line each, or describe the named ones (or
      "selection") in full. Plain text; --json gives the same as JSON.
  kiln guide [TOPIC...]
      Print playbooks as plain text, several at once: kiln guide building plant
  kiln mcp [--project P] [--dir D]
      Serve the Model Context Protocol on stdio.
  kiln inspect FILE [--pretty]
      Report statistics and issues for a mesh file (.glb .obj .stl .ply).
  kiln render FILE [-o OUT.png] [--wireframe] [--size N]
      Render a multi-view preview of a mesh file.
  kiln convert IN OUT
      Convert between mesh formats (.glb .obj .stl .ply).
  kiln replay PROJECT [--pretty]
      Rebuild a project from its operation log and report the result.
  kiln reference
      Print the HTML reference page (every tool, operation and the architecture).
  kiln llms
      Print llms.txt: a compact plain-text index of kiln for agents.
  kiln logstats LOG [--pretty]
      Totals over a call log: calls, failures, time, output size, operations.

OPTIONS
  --project P   Load the scene from P before running and save it afterwards, so
                separate invocations continue the same model. Created if missing.
                The scene stays between calls: to run a whole build script
                again from the start, begin its batch with {\"op\":\"reset\"}
                (or pass \"replace\": true on the parts you rebuild).
  --dir D       Folder that every relative path inside an operation is taken
                from (images, imports, exports, renders). Default: the current
                directory. It is not the project file's folder: with
                --project work/m.kiln and no --dir, "refs/a.jpg" is ./refs/a.jpg.
  --pretty      Indent the JSON output.
  --full        Print every operation's full result, however long the batch.
                Without it, a health summary that a later operation in the same
                batch repeats for the same object is cut to its size.
  --log FILE    Append every call (input, result, time) to FILE as one JSON
                line each; for studying a run later. KILN_LOG=FILE does the same.

EXIT CODES
  0 success    1 an operation failed (details in the JSON)    2 bad usage

START
  First decide what the subject is. A character or creature seen from the
  front starts with blockout, which builds a base body from the picture's
  skeleton and lists its parts with sizes:
    kiln do '{"op":"blockout","image":"ref.jpg","height":1.7}' --project m.kiln
  Anything else (building, vehicle, weapon, prop, toy, plant, rock), or a
  picture at a three-quarter angle: skip blockout. Read the proportions off
  the picture, note the main parts with sizes, and build them directly.
  Match the picture's style: low-poly stays faceted, a toy stays crisp.
  Plain boxes, spheres and cylinders are for blocking out only; the steps from
  blockout to finished asset: kiln guide detail
  There is a recipe per kind of subject. Read yours before building:
    kiln guide humanoid   (or creature, plant, building, nature, vehicle,
    environment, prop; several at once is fine)
  Generators do the heavy lifting: tree, facade, roof, strands, skin, loft.
  Which tool for which job: kiln guide tools
  Soft or irregular shapes:  kiln guide organic
  Also there when they fit:  splines (sweep, patch, profile_loft) and
                             voxels blockout -> rebuild (kiln guide tools)
  These models are for games. Decide a fair triangle budget for the asset
  from the task and record it (kiln do '{"op":"budget"}' lists typical ranges):
    kiln do '{"op":"budget","triangles":4000,"why":"..."}' --project m.kiln
  Every batch then reports the total against your number. Extra triangles must show
  clearly in the render, or they are a loss. Rules: kiln guide game_asset

MANY INSTANCES
  kiln has no server and no shared state: every call is its own process
  (a few ms, about 13 MB). Give each agent, or each part built in parallel,
  its own --project file. Calls on the same project file wait for each other.

EXAMPLE
  kiln do '[{"op":"box","name":"body","size":[2,1,1],"anchor":"bottom"},
            {"op":"cylinder","name":"hole","radius":0.3,"height":3},
            {"op":"boolean","object":"body","tool":"hole","mode":"difference"},
            {"op":"render"},{"op":"export","path":"body.glb"}]'
"#;

struct Cli {
    positional: Vec<String>,
    project: Option<PathBuf>,
    dir: Option<PathBuf>,
    out: Option<String>,
    size: Option<u32>,
    pretty: bool,
    atomic: bool,
    full: bool,
    json: bool,
    wireframe: bool,
    log: Option<PathBuf>,
}

fn parse(args: &[String]) -> Result<Cli, String> {
    let mut c = Cli { positional: vec![], project: None, dir: None, out: None, size: None, pretty: false, atomic: true, wireframe: false, full: false, json: false, log: None };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| it.next().cloned().ok_or(format!("{name} needs a value"));
        match a.as_str() {
            "--project" | "-p" => c.project = Some(PathBuf::from(val("--project")?)),
            "--dir" | "-d" => c.dir = Some(PathBuf::from(val("--dir")?)),
            "--log" => c.log = Some(PathBuf::from(val("--log")?)),
            "-o" | "--out" => c.out = Some(val("-o")?),
            "--size" => c.size = Some(val("--size")?.parse().map_err(|_| "--size needs an integer")?),
            "--pretty" => c.pretty = true,
            "--no-atomic" => c.atomic = false,
            "--full" => c.full = true,
            "--json" => c.json = true,
            "--wireframe" => c.wireframe = true,
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            _ => c.positional.push(a.clone()),
        }
    }
    Ok(c)
}

fn print(v: &Value, pretty: bool) {
    let s = if pretty { serde_json::to_string_pretty(v) } else { serde_json::to_string(v) };
    println!("{}", s.unwrap_or_default());
}

fn usage_error(msg: &str) -> ExitCode {
    print(&json!({"ok": false, "error": {"code": "E_USAGE", "message": msg, "hint": "run `kiln help`"}}), false);
    ExitCode::from(2)
}

fn open_session(c: &Cli) -> Result<Session, String> {
    let dir = c.dir.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let mut s = Session::new(dir);
    if let Some(p) = &c.project {
        // Pictures without a path collect beside the project file, named after it.
        let stem = p.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "kiln".into());
        s.render_dir = Some(p.parent().filter(|d| !d.as_os_str().is_empty()).map(|d| d.to_path_buf()).unwrap_or_else(|| PathBuf::from(".")).join(format!("{stem}_renders")));
    }
    if let Some(p) = &c.project {
        if p.exists() {
            let text = std::fs::read_to_string(p).map_err(|e| format!("cannot read project {}: {e}", p.display()))?;
            let v: Value = serde_json::from_str(&text).map_err(|e| format!("project {} is not valid JSON: {e}", p.display()))?;
            s.load_project(&v).map_err(|e| e.message)?;
        }
    }
    Ok(s)
}

fn save_session(c: &Cli, s: &Session) -> Result<(), String> {
    if let Some(p) = &c.project {
        let text = serde_json::to_string(&s.to_project()).map_err(|e| e.to_string())?;
        kiln::session::write_atomic(p, text.as_bytes()).map_err(|e| format!("cannot write project {}: {e}", p.display()))?;
    }
    Ok(())
}

fn run_ops(c: &Cli, input: &str) -> ExitCode {
    let t0 = std::time::Instant::now();
    let v: Value = match serde_json::from_str(input) {
        Ok(v) => v,
        Err(e) => return usage_error(&format!("the operations are not valid JSON: {e}")),
    };
    let (ops, atomic) = match &v {
        Value::Array(a) => (a.clone(), c.atomic),
        Value::Object(o) if o.contains_key("ops") && !o.contains_key("op") => (
            o["ops"].as_array().cloned().unwrap_or_default(),
            o.get("atomic").and_then(|a| a.as_bool()).unwrap_or(c.atomic),
        ),
        Value::Object(_) => (vec![v.clone()], c.atomic),
        _ => return usage_error("expected an array of operations or one operation object"),
    };
    // Several processes may share one project file: each waits for its turn, so no change is lost.
    let _lock = match &c.project {
        Some(p) => match kiln::session::lock_project(p, true) {
            Ok(l) => Some(l),
            Err(e) => return usage_error(&e),
        },
        None => None,
    };
    let mut s = match open_session(c) {
        Ok(s) => s,
        Err(e) => return usage_error(&e),
    };
    let mut result = s.run_batch(&ops, atomic);
    // The numbers an agent looks for after a batch, in one place at the top of the output.
    if ops.len() > 1 && result["ok"] == json!(true) {
        let mut issues = serde_json::Map::new();
        let (mut hints, mut warnings) = (0, 0);
        for r in result["results"].as_array().into_iter().flatten() {
            hints += r["hints"].as_array().map_or(0, |h| h.len());
            warnings += usize::from(r["result"].get("warning").is_some() || r.get("warning").is_some());
            let Some(name) = r["object"].as_str() else { continue };
            match r["result"]["issues"].as_array().filter(|i| !i.is_empty()) {
                Some(i) => issues.insert(name.to_string(), json!(i)),
                None => issues.remove(name),
            };
        }
        // An open edge on a two-sided sheet (a card, a leaf, faces split off by colour) is intended, not an issue.
        let names: Vec<String> = issues.keys().cloned().collect();
        for n in names {
            let sheet = s.scene.index(&n).map_or(false, |i| s.scene.objects[i].1.mat.double_sided);
            if !sheet {
                continue;
            }
            let kept: Vec<Value> = issues[&n].as_array().into_iter().flatten().filter(|x| !x.as_str().map_or(false, |t| t.starts_with("open_boundary"))).cloned().collect();
            if kept.is_empty() {
                issues.remove(&n);
            } else {
                issues.insert(n, json!(kept));
            }
        }
        let live = s.scene.names();
        issues.retain(|k, _| live.contains(k));
        let tris: usize = s.scene.objects.iter().map(|(_, o)| o.mesh.num_triangles()).sum();
        result["at_a_glance"] = json!({"operations": ops.len(), "objects": live.len(), "triangles_total": tris, "objects_with_issues": issues, "hints": hints, "warnings": warnings});
        // Pictures and the review verdict, so nobody has to dig through a long result list for them.
        let mut pics = Vec::new();
        let mut verdict = None;
        if let Some(list) = result["results"].as_array() {
            for r in list {
                if let Some(p) = r["path"].as_str().filter(|p| p.ends_with(".png")) {
                    pics.push(json!(p));
                }
                if r["op"] == json!("review") {
                    verdict = Some(json!({"verdict": r["verdict"], "errors": r["errors"], "warnings": r["warnings"]}));
                }
            }
        }
        if let Some(v) = verdict {
            result["at_a_glance"]["review"] = v;
        }
        if !pics.is_empty() {
            result["at_a_glance"]["pictures"] = json!(pics);
        }
    }
    if let Err(e) = save_session(c, &s) {
        return usage_error(&e);
    }
    if !c.full {
        kiln::track::drop_superseded(&mut result);
        shorten(&mut result);
    }
    if let Some(l) = kiln::track::log_path(c.log.as_deref()) {
        kiln::track::log_call(&l, "cli", "run", c.project.as_deref(), &json!(ops), &result, t0.elapsed().as_secs_f64() * 1000.0);
    }
    print(&result, c.pretty);
    if result["ok"] == json!(true) { ExitCode::SUCCESS } else { ExitCode::from(1) }
}

/// Long batches: keep checks, renders and anything with a hint in full, and cut each
/// plain change down to its name and size, so the output stays small enough to read.
fn shorten(result: &mut Value) {
    let failed = result["ok"] == json!(false);
    let Some(list) = result.get_mut("results").and_then(|r| r.as_array_mut()) else { return };
    if list.len() <= 12 && !failed {
        return;
    }
    let mut cut = 0;
    for r in list.iter_mut() {
        let changes = r.get("op").and_then(|o| o.as_str()).and_then(|n| handlers::OPS.iter().find(|d| d.name == n)).map_or(false, |d| d.mutates);
        let quiet = r.get("hints").and_then(|h| h.as_array()).map_or(true, |h| h.is_empty());
        if changes && quiet && r.get("result").is_some() {
            let b = r["result"].clone();
            // Short form, still an object with the same keys, so a script reading results does not trip on it.
            let mut o = json!({"op": r["op"], "object": r["object"].as_str().or(b["name"].as_str()).unwrap_or(""), "ok": true, "triangles": b["triangles"], "size": b["size"]});
            if b["issues"].as_array().map_or(false, |i| !i.is_empty()) {
                o["issues"] = b["issues"].clone();
            }
            // Warnings are never cut: they are the lines a long batch must not lose.
            for key in ["warning", "swallowed", "cut_off"] {
                for src in [&b, &*r] {
                    if let Some(w) = src.get(key) {
                        o[key] = w.clone();
                    }
                }
            }
            *r = o;
            cut += 1;
        }
    }
    if cut > 0 && failed {
        result["shortened"] = json!("the failure is at the top: \"error\", \"failed_index\" and \"failed_op\". The results before it are in short form");
    } else if cut > 0 {
        result["shortened"] = json!(format!("all operations succeeded. {cut} plain results are in short form (op, object, triangles, size, issues); results with hints, checks and renders are complete, and \"at_a_glance\" lists the pictures. Use --full for everything"));
    }
}

fn main() -> ExitCode {
    // Output piped into `head` closes early: end quietly instead of printing a panic.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if info.to_string().contains("Broken pipe") {
            std::process::exit(0);
        }
        default_hook(info);
    }));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(|s| s.as_str()) else {
        print!("{HELP}");
        return ExitCode::from(2);
    };
    let c = match parse(&args[1..]) {
        Ok(c) => c,
        Err(e) => return usage_error(&e),
    };
    match cmd {
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        "version" | "--version" | "-V" => {
            println!("kiln {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "reference" => {
            print!("{}", kiln::reference::html());
            ExitCode::SUCCESS
        }
        "ops" if !c.json && !c.pretty => match handlers::describe_text(&c.positional) {
            Ok(t) => {
                print!("{t}");
                ExitCode::SUCCESS
            }
            Err(e) => usage_error(&e),
        },
        "ops" => match handlers::describe(c.positional.first().map(|s| s.as_str())) {
            Ok(v) => {
                print(&v, c.pretty);
                ExitCode::SUCCESS
            }
            Err(e) => usage_error(&e),
        },
        "guide" => {
            // Plain text, several topics in one call: cheaper to read than JSON.
            let topics: Vec<&str> = if c.positional.is_empty() { vec!["start"] } else { c.positional.iter().map(|s| s.as_str()).collect() };
            for t in &topics {
                let Some(v) = kiln::guide::playbook(t) else {
                    return usage_error(&format!("unknown guide topic '{t}'. Topics: {}", kiln::guide::TOPICS.iter().map(|t| t.0).collect::<Vec<_>>().join(", ")));
                };
                println!("{}", t.to_uppercase());
                for s in v["steps"].as_array().into_iter().flatten() {
                    println!("- {}", s.as_str().unwrap_or(""));
                }
                println!();
            }
            println!("Topics: {}", kiln::guide::TOPICS.iter().map(|t| t.0).collect::<Vec<_>>().join(", "));
            ExitCode::SUCCESS
        }
        "run" => {
            let mut input = String::new();
            let res = match c.positional.first().map(|s| s.as_str()) {
                None | Some("-") => std::io::stdin().read_to_string(&mut input).map(|_| ()),
                Some(f) => std::fs::read_to_string(f).map(|s| input = s),
            };
            if let Err(e) = res {
                return usage_error(&format!("cannot read the operations: {e}"));
            }
            run_ops(&c, &input)
        }
        "do" => match c.positional.first() {
            Some(j) => run_ops(&c, j),
            None => usage_error("`kiln do` needs a JSON argument"),
        },
        "mcp" => {
            let _lock = match &c.project {
                Some(p) => match kiln::session::lock_project(p, false) {
                    Ok(l) => Some(l),
                    Err(e) => return usage_error(&e),
                },
                None => None,
            };
            let session = match open_session(&c) {
                Ok(s) => s,
                Err(e) => return usage_error(&e),
            };
            Server { session, project: c.project.clone(), log: kiln::track::log_path(c.log.as_deref()) }.serve();
            ExitCode::SUCCESS
        }
        "inspect" | "render" | "convert" => {
            let Some(file) = c.positional.first() else { return usage_error(&format!("`kiln {cmd}` needs a mesh file")) };
            let mut ops = vec![json!({"op": "import", "path": file})];
            match cmd {
                "inspect" => ops.push(json!({"op": "inspect"})),
                "render" => {
                    let mut r = json!({"op": "render", "wireframe": c.wireframe});
                    if let Some(o) = &c.out {
                        r["path"] = json!(o);
                    }
                    if let Some(s) = c.size {
                        r["size"] = json!(s);
                    }
                    ops.push(r);
                }
                _ => match c.positional.get(1).or(c.out.as_ref()) {
                    Some(out) => ops.push(json!({"op": "export", "path": out})),
                    None => return usage_error("`kiln convert` needs an output file"),
                },
            }
            let mut s = match open_session(&c) {
                Ok(s) => s,
                Err(e) => return usage_error(&e),
            };
            let result = s.run_batch(&ops, true);
            let ok = result["ok"] == json!(true);
            let shown = if ok { result["results"][1].clone() } else { result };
            print(&shown, c.pretty);
            if ok { ExitCode::SUCCESS } else { ExitCode::from(1) }
        }
        "logstats" => {
            let Some(file) = c.positional.first() else { return usage_error("`kiln logstats` needs a log file written with --log or KILN_LOG") };
            match std::fs::read_to_string(file) {
                Ok(t) => {
                    print(&kiln::track::log_stats(&t), c.pretty);
                    ExitCode::SUCCESS
                }
                Err(e) => usage_error(&format!("cannot read log {file}: {e}")),
            }
        }
        "llms" => {
            print!("{}", kiln::reference::llms_txt());
            ExitCode::SUCCESS
        }
        "replay" => {
            let Some(file) = c.positional.first() else { return usage_error("`kiln replay` needs a project file") };
            let v: Value = match std::fs::read_to_string(file).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string())) {
                Ok(v) => v,
                Err(e) => return usage_error(&format!("cannot read project: {e}")),
            };
            let log = v.get("log").and_then(|l| l.as_array()).cloned().unwrap_or_default();
            let mut s = Session::new(c.dir.clone().unwrap_or_else(|| PathBuf::from(".")));
            match s.replay(&log) {
                Ok(()) => {
                    print(&json!({"ok": true, "steps": log.len(), "scene": s.scene_summary()}), c.pretty);
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    print(&json!({"ok": false, "error": e.to_json()}), c.pretty);
                    ExitCode::from(1)
                }
            }
        }
        other => usage_error(&format!("unknown command '{other}'")),
    }
}
