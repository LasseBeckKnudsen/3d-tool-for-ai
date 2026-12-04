//! Generates the HTML reference page (`kiln reference`). The operation tables come
//! straight from the op table, so the page cannot drift from what the binary accepts.
//! A test fails when `docs/reference.html` is stale.

use crate::handlers;
use crate::session::CREATE_PARAMS;
use std::fmt::Write as _;

/// (code, severity, what it means, suggested fix)
pub const ISSUES: &[(&str, &str, &str, &str)] = &[
    ("non_finite_vertices", "error", "A vertex has NaN or infinite coordinates.", "rebuild the object"),
    ("non_manifold_edges", "error", "An edge is shared by three or more faces: internal faces or fins.", "delete_faces, or boolean union instead of overlapping parts"),
    ("inconsistent_winding", "error", "Neighbouring faces point opposite ways.", "recalc_normals"),
    ("inverted_normals", "error", "A whole shell is inside out.", "recalc_normals"),
    ("duplicate_faces", "error", "Two faces use the same vertices: a doubled surface.", "cleanup"),
    ("self_intersections", "error", "Faces of one shell pass through each other.", "undo; after a boolean retry with ngons false and no coplanar cutter faces; or remesh"),
    ("overlapping_shells", "info", "Separate shells of one object overlap. Normal for a visual asset, wrong for a printable solid.", "leave it, or separate then boolean union"),
    ("open_boundary", "warning", "Edges with only one face: the mesh has holes and no defined volume.", "fill_holes, weld or solidify"),
    ("duplicate_vertices", "warning", "Vertices on top of each other, so the surface is not connected there.", "weld"),
    ("degenerate_faces", "warning", "Faces with zero area or a repeated vertex.", "cleanup"),
    ("non_manifold_vertices", "warning", "Separate surface fans that touch only at one point.", "move apart, or overlap and boolean union"),
    ("non_planar_faces", "info", "Quads or n-gons bent out of plane.", "triangulate"),
    ("loose_vertices", "info", "Vertices no face uses.", "cleanup"),
    ("multiple_shells", "info", "The object is several disconnected shells.", "separate or boolean union"),
];

const CLI: &[(&str, &str)] = &[
    ("kiln run [FILE|-]", "Run operations from a JSON file or stdin: an array of operations, one operation, or {\"ops\": [...], \"atomic\": bool}."),
    ("kiln do '<json>'", "Run operations given inline on the command line."),
    ("kiln ops [NAME]", "List every operation as JSON, or describe one in full. `kiln ops selection` explains face queries."),
    ("kiln mcp", "Serve the Model Context Protocol on stdio."),
    ("kiln inspect FILE", "Statistics and issue report for a mesh file."),
    ("kiln render FILE [-o OUT.png]", "Multi-view preview of a mesh file. Flags: --wireframe, --size N."),
    ("kiln convert IN OUT", "Convert between mesh formats."),
    ("kiln replay PROJECT", "Rebuild a project from its operation log and report the result."),
    ("kiln reference", "Print this page as HTML."),
    ("kiln guide [TOPIC...]", "Print one or more playbooks as plain text."),
    ("kiln llms", "Print llms.txt: a compact plain-text index of kiln for agents (also in the repository root)."),
    ("kiln logstats LOG", "Totals over a call log written with --log: calls, failures, time, output size and how often each operation ran. For comparing A/B runs."),
];

const CLI_FLAGS: &[(&str, &str)] = &[
    ("--project P", "Load the scene from P first and save it afterwards, so separate invocations continue the same model. Works with run, do and mcp."),
    ("--dir D", "Directory that relative import, export and render paths resolve against. Default: the current directory."),
    ("--no-atomic", "Keep the operations that succeeded before a failure instead of rolling the batch back."),
    ("--pretty", "Indent the JSON output."),
    ("--full", "Print every result in full. Without it, long batches are shortened and a health summary that a later operation in the same batch repeats for the same object is cut to its size."),
    ("--log FILE", "Append every call to FILE as one JSON line: time, duration, the operations sent, success, error and the result. Works with run, do and mcp. The KILN_LOG environment variable does the same without changing the command."),
];

const ERRORS: &[(&str, &str)] = &[
    ("E_UNKNOWN_OP", "No such operation. The hint names the closest match."),
    ("E_UNKNOWN_PARAM", "A parameter the operation does not have. Misspellings are never ignored; the hint lists the valid names."),
    ("E_MISSING_PARAM", "A required parameter is absent. The hint shows a working example."),
    ("E_PARAM", "A parameter has the wrong type or an impossible value."),
    ("E_NOT_FOUND", "No object with that name. The hint lists the objects that exist."),
    ("E_EXISTS", "The name is taken. Names are never silently changed to something like Cube.001."),
    ("E_SELECTION", "The face query is malformed."),
    ("E_SELECTION_EMPTY", "The face query matched nothing. The hint shows how the faces are distributed by direction."),
    ("E_NO_OP", "The operation would change nothing, which is almost always a mistake."),
    ("E_GEOMETRY", "The geometry cannot support the operation, for example a boolean on an open mesh or a bevel wider than the faces."),
    ("E_TOO_BIG", "The result would exceed 4 million faces."),
    ("E_IO", "A file could not be read, written or parsed."),
    ("E_NOTHING_TO_UNDO", "The operation log is empty."),
    ("E_REPEAT", "A pass of a repeat failed. Nothing from the repeat was applied; the message names the pass and step."),
    ("E_NO_UVS", "A texture needs UVs and the object has none. Unwrap first, or use project_texture."),
    ("E_RECIPE", "A recipe step failed. Nothing from the recipe was applied; the message names the step."),
];

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

const GROUPS: &[(&str, &str, &str)] = &[
    ("create", "Create", "Make new objects. Every create operation also takes the placement parameters listed under it."),
    ("object", "Arrange", "Move, align, copy, combine and name whole objects."),
    ("edit", "Edit", "Change an object's geometry."),
    ("verify", "Verify", "Look, measure, compare and judge. Only `spec` (and `variants` with `keep`) change anything."),
    ("io", "Files", "Read and write mesh files."),
    ("session", "Session", "Undo, checkpoints, reusable recipes, playbooks and self-documentation."),
];

pub fn html() -> String {
    let ops = handlers::ops();
    let tools = crate::mcp::tools();
    let tools = tools.as_array().cloned().unwrap_or_default();
    let img = crate::mcp::base64(include_bytes!("../docs/preview.png"));
    let mut h = String::with_capacity(200_000);
    h.push_str(HEAD);
    let _ = write!(
        h,
        r##"<header class="top"><div class="wrap">
<p class="eyebrow">Reference · version {ver}</p>
<h1>Kiln</h1>
<p class="lede">A headless 3D modeling tool built for AI agents. There is no window and no viewport: an agent sends JSON operations, and gets back JSON results, a health check on every change, and rendered previews it can look at.</p>
<ul class="facts">
<li><b>{nops}</b> operations</li><li><b>{ntools}</b> MCP tools</li><li><b>{ncli}</b> CLI commands</li><li><b>4</b> file formats</li><li><b>14</b> issue checks</li>
</ul>
<nav class="toc" aria-label="Sections"><a href="#loop">How it works</a><a href="#features">Features</a><a href="#mcp">MCP tools</a><a href="#cli">CLI</a><a href="#ops">Operations</a><a href="#selection">Selection</a><a href="#verify">Verification</a><a href="#files">Files</a><a href="#arch">Architecture</a><a href="#limits">Limits</a></nav>
</div></header>
<main class="wrap">
"##,
        ver = env!("CARGO_PKG_VERSION"),
        nops = ops.len(),
        ntools = tools.len(),
        ncli = CLI.len(),
    );

    // ---- loop
    h.push_str(r##"<section id="loop"><h2>How an agent works with it</h2>
<p>Every operation that changes the scene answers with a compact summary of the object it touched: size, bounding box, whether it is watertight, and any issue codes. The agent finds out a step went wrong on that step, without asking.</p>
<ol class="steps">
<li><b>Build</b><span>Send a batch of operations. A failing batch rolls back completely.</span></li>
<li><b>Read the summary</b><span>Each change reports size, watertightness, issues, what the step broke and which spec checks still fail.</span></li>
<li><b>Look</b><span>Render a labelled four-view sheet with problems drawn on it, or a section, selection preview or variant sheet.</span></li>
<li><b>Check numbers</b><span>Inspect volume, area, wall thickness, topology and issue locations.</span></li>
<li><b>Fix or undo</b><span>Each issue names the operation that fixes it. Checkpoints give a way back.</span></li>
<li><b>Review and export</b><span>One critique of the whole scene, then GLB, OBJ, STL or PLY.</span></li>
</ol>
<div class="split">
<figure class="shot"><img alt="Four-view preview: a mug with a handle, a displaced rock and a deliberately broken box on a table. The broken box shows a red open edge, yellow flipped-normal edges and a magenta inside face." src="data:image/png;base64,"##);
    h.push_str(&img);
    h.push_str(r##""><figcaption>A real <code>render</code> result. The small box was broken on purpose: its top is deleted and one side is flipped.</figcaption></figure>
<div>
<h3>What the preview marks</h3>
<ul class="legend">
<li><i style="background:var(--m-back)"></i><span><b>Magenta face</b> A back face seen from outside: flipped normals or a hole.</span></li>
<li><i style="background:var(--m-open)"></i><span><b>Red edge</b> Open boundary. The mesh is not closed there.</span></li>
<li><i style="background:var(--m-nonman)"></i><span><b>Orange edge</b> Non-manifold: three or more faces share it.</span></li>
<li><i style="background:var(--m-wind)"></i><span><b>Yellow edge</b> The two faces across it point opposite ways.</span></li>
<li><i style="background:var(--m-bad)"></i><span><b>Red face</b> Self-intersecting or inside out.</span></li>
</ul>
<p class="small">Views are orthographic and share one scale, so sizes compare across the sheet. Each view is labelled with the direction it looks from and which world axes run right and up. Axis lines from the origin are X red, Y green, Z blue. The footer gives the overall size.</p>
<pre class="code"><code>[{"op":"lathe","name":"mug","segments":48,
  "profile":[[0,0],[0.42,0],[0.45,0.05],[0.45,1],
             [0.40,1],[0.40,0.08],[0,0.08]]},
 {"op":"bevel","object":"mug","width":0.012,"angle":50},
 {"op":"torus","name":"handle","radius":0.28,
  "tube_radius":0.06,"rotate":[90,0,0],"at":[0.5,0,0.5]},
 {"op":"boolean","object":"mug","tool":"handle","mode":"union"},
 {"op":"render"}]</code></pre>
</div></div>
<h3>Conventions</h3>
<p>Z is up, right-handed, and the front view looks along +Y. Units are unitless; treat them as metres. Angles are degrees. Objects are addressed by unique name. There is no selection, no mode and no active object: every operation names its target and its faces.</p>
</section>
"##);

    // ---- features
    h.push_str(r##"<section id="features"><h2>What it supports</h2>
<div class="scroll"><table><thead><tr><th>Area</th><th>What an agent can do</th><th>Operations</th></tr></thead><tbody>
<tr><td>Modeling</td><td>Primitives, 2D outlines extruded, profiles revolved, tubes along paths, exact booleans, extrude, inset, bevel, subdivide, mirror, arrays, solidify, deform, displace, repair.</td><td>the create and edit groups</td></tr>
<tr><td>Named faces</td><td>Refer to faces by name instead of id. Primitives name their own (top, bottom, side, left, right, front, back), a boolean names the faces its tool made after the tool, and names follow the faces through later edits.</td><td><code>name_faces</code>, any <code>faces</code> query</td></tr>
<tr><td>Normals</td><td>Flat by default. Smooth shading with an angle limit so curved parts look round and hard edges stay crisp. Used in renders and written to GLB and OBJ.</td><td><code>shade</code>, <code>recalc_normals</code>, <code>flip</code>, render mode <code>normals</code></td></tr>
<tr><td>UV mapping</td><td>Five unwrap methods with quality numbers (islands, coverage, area distortion), a checker preview on the model and a layout picture in texture space. UVs are written to GLB and OBJ and read from OBJ.</td><td><code>unwrap</code>, <code>uv_layout</code>, render mode <code>uv</code></td></tr>
<tr><td>Optimisation</td><td>Four reduction methods. <code>optimize</code> runs them all, measures each against the original (deviation, volume, watertightness, issues), and by default only reports, so the agent decides. It can then apply one in place or keep it as a second object next to the original. Voxel remesh fuses overlapping shells into one clean skin.</td><td><code>optimize</code>, <code>decimate</code>, <code>remesh</code>, <code>quads</code>, <code>merge_coplanar</code>, <code>compare</code></td></tr>
<tr><td>Materials and textures</td><td>Glow, see-through, two-sided faces, metal and roughness per object. Image textures through UVs with transparent cut-outs, a small shape painter for cards and decals, and projection of a picture straight onto a model. Shown in previews and written into GLB with the image embedded.</td><td><code>material</code>, <code>draw_texture</code>, <code>project_texture</code></td></tr>
<tr><td>Recipes by subject</td><td><code>guide</code> has a recipe for each kind of subject: humanoid, creature, plant, building, nature, vehicle, environment and prop, plus <code>tools</code> (which tool to use when, and when it is the wrong choice) and <code>organic</code> (what to do when primitives cannot make the shape). <code>blockout</code> takes a <code>subject</code> and returns the matching recipe.</td></tr>
<tr><td>Generators</td><td><code>tree</code>: space colonisation for the branch skeleton, pipe-model radii, golden-angle leaves, shaped by crown ellipsoids. <code>facade</code>: a split grammar that divides a wall into floors and bays and cuts windows and a door through it, with frames, sills, lintels, glazing bars and recessed glass. <code>roof</code>: gable, hip, pyramid, shed, gambrel and mansard with overhang, thickness and stepped tile courses. <code>strands</code>: tapering flattened locks on a surface for hair, fur, grass and fronds. <code>loft</code>: one surface through cross-sections that change width, depth, centre and squareness. <code>skin</code> limbs can carve as well as add.</td></tr>
<tr><td>Vertex rules</td><td><code>reshape</code> moves or deletes vertices by a small expression over position, normal and box coordinates (with sin, noise, smoothstep and friends): openings, waves, ribs, furrows, flares, sagging roofs.</td></tr>
<tr><td>Triangle economy</td><td>No budget numbers: the agent judges from the render whether triangles earn their place. Every batch result and <code>export</code> report the total; <code>review</code> names parts whose share of the triangles is far above their share of the visible surface. Default densities of primitives, <code>skin</code>, <code>fuse</code>, <code>tree</code>, <code>loft</code> and <code>strands</code> are set for game assets.</td></tr>
<tr><td>Voxel-first block-out</td><td><code>voxels</code> takes a shape as layers of characters (one character per block, a colour per character) or as boxes, balls and capsule lines filled with blocks (some can carve), optionally mirrored, and returns plain cubes or one rounded surface. <code>rebuild</code> then turns any closed block-out (cubes, a pile of primitives, a carved visual hull) into clean game geometry: it samples the volume on a grid, cuts it into cross-section outlines (marching squares), smooths their block steps away (Taubin), tracks each outline from slice to slice so legs, arms and branches become their own pieces, samples every outline at the same angles round its own box so rings line up, places stations where the shape changes and drops rings that a straight blend would reproduce. <code>"method": "planes"</code> gives a faceted low-poly shell instead. It reports how far the result strays from the block-out.</td><td><code>voxels</code>, <code>rebuild</code></td></tr>
<tr><td>Splines</td><td>Centripetal Catmull-Rom curves that pass through their points without loops or cusps, with chosen points kept as sharp corners and resampling by arc length that keeps those corners. <code>sweep</code> carries a profile (eight presets or a spline outline) along a 3D spline with rotation-minimising frames, scale, twist and morphing between profiles. <code>patch</code> is a Catmull-Rom surface through a grid of points, optionally thickened. <code>profile_loft</code> builds a body from a side and a top outline with rounded-box sections fitted inside both. <code>prism</code> and <code>lathe</code> take <code>"curve": true</code>.</td><td><code>sweep</code>, <code>patch</code>, <code>profile_loft</code>, <code>prism</code>, <code>lathe</code></td></tr>
<tr><td>Plain-text guides</td><td><code>kiln guide TOPIC...</code> prints one or more playbooks as plain text in a single call.</td></tr>
<tr><td>Many instances</td><td>No server and no shared state: each call is a process of a few milliseconds and about 13 MB. Agents use separate project files; calls on the same file queue on a lock, and saves are atomic.</td></tr>
<tr><td>Humanoid starting bodies</td><td><code>humanoid</code> builds a body from one of 18 limb sets fitted from free CC0 models (MakeHuman realistic builds, Quaternius stylised and chibi characters, Kenney blocky figures), scaled to a height, with knobs for arm pose (T, A or down), head size, build, leg length and shoulders, per-limb edits and extra limbs. Limbs carry the game engine's humanoid joint names. Sources, licences and the fitting scripts: <code>tools/humanoids/</code>.</td><td><code>humanoid</code>, <code>skin</code></td></tr>
<tr><td>Guided start and detail</td><td><code>blockout</code> turns a reference picture into a painted outline guide, a part map with sizes and colours, and a render beside the reference in one call; the help text and playbooks tell agents to begin there. <code>fuse</code> melts overlapping parts into one skin with rounded joints and keeps their colours; it previews before and after and only applies when asked. <code>sculpt</code> is a soft brush for bulges, grooves, folds and ridges. <code>review</code> and <code>export</code> say when a model is still mostly plain boxes, spheres and cylinders.</td></tr>
<tr><td>Shapes from a picture</td><td>Split a reference image into its colour areas with position and size in model units, and puff an outline or any area into a rounded solid. Two operations give a textured base that matches the picture from the front.</td><td><code>segment</code>, <code>trace</code> (inflate, parts, region)</td></tr>
<tr><td>Less typing, fewer calls</td><td>Loops with a counter and arithmetic, copies scattered over a surface, tapered tubes, a one-line-per-operation help text, short output for long batches, a preview with the reference beside it, and an export that merges same-looking objects and reports triangles, size and ground contact.</td><td><code>repeat</code>, <code>scatter</code>, <code>tube</code> radii, <code>kiln ops</code>, <code>render</code> beside, <code>export</code> merge</td></tr>
<tr><td>Reference images</td><td>Measure a picture's proportions, trace its outline into a prism or a lathe, carve a solid from front, side and top views, and score the model's outline against the picture with an overlay that shows where it differs.</td><td><code>reference_info</code>, <code>trace</code>, <code>carve</code>, <code>reference</code></td></tr>
<tr><td>Seeing more</td><td>Preview a face selection before using it, cut the model open, draw dimensions on the views, view depth, normals or outline only.</td><td><code>render</code> with <code>highlight</code>, <code>section</code>, <code>dimensions</code>, <code>mode</code>; <code>section</code></td></tr>
<tr><td>Trying options</td><td>Run the same steps with several parameter values and get one picture with all results side by side, without touching the scene.</td><td><code>variants</code></td></tr>
<tr><td>Knowing when it is done</td><td>Record acceptance checks (sizes, closed, one shell, triangle cap, wall thickness, UVs, outline match to a reference). Every later result reports the score.</td><td><code>spec</code>, <code>check</code>, <code>review</code></td></tr>
<tr><td>Safety net</td><td>Atomic batches, undo, named checkpoints, and measuring what changed since a checkpoint.</td><td><code>undo</code>, <code>checkpoint</code>, <code>restore</code>, <code>compare</code></td></tr>
<tr><td>Reuse</td><td>Save a parametric sequence with arithmetic on its parameters and run it again with other values.</td><td><code>recipe_save</code>, <code>recipe</code>, <code>recipes</code></td></tr>
<tr><td>Fit between parts</td><td>Pairwise check between separate objects: crossing (with depth), touching, almost touching (with the gap) or hidden inside. A part that touches nothing and hangs just off another (a wheel off its axle, a hat above the head) comes with the exact <code>transform</code> that closes the gap. Objects that form separate groups are listed. <code>review</code> runs it on every scene.</td><td><code>contacts</code>, <code>review</code></td></tr>
<tr><td>Staying in step</td><td>Kiln remembers the last picture and every export with a fingerprint of the model at that moment. A batch that changes an exported object says the file is out of date; <code>review</code> also says when the last picture no longer shows the model. Every batch that changes something lists which objects were added, changed and removed and only counts the unchanged ones, and a health summary that a later step in the same batch repeats is cut to its size.</td><td>batch <code>changes</code> and <code>stale</code>, <code>review</code></td></tr>
<tr><td>Studying runs</td><td>An optional log of every call (operations, result, time) as JSON lines, for A/B runs and for finding where an agent wastes calls. <code>kiln logstats</code> totals it.</td><td><code>--log</code>, <code>KILN_LOG</code>, <code>kiln logstats</code></td></tr>
<tr><td>Agent packaging</td><td>A drop-in <code>SKILL.md</code> (skills/kiln/) that teaches an agent the loop in one page, and <code>llms.txt</code> in the repository root, generated by <code>kiln llms</code> from the operation table.</td><td><code>kiln llms</code></td></tr>
<tr><td>Game engine delivery</td><td>Kiln is a standalone modeller built to work with the Tactile game engine. <code>shader</code> pulls an engine shader from kiln's library onto objects; <code>export</code> with <code>engine</code> writes the GLB, its <code>.gmeta</code> (which sub-materials the engine draws with which <code>*.material.ts</code>, and their parameters) and the shader source into the game project. The <code>foliage</code> shader: alpha cut-out, both faces lit by the crown normals kiln bakes, light through leaves against the sun, softened self-shadow, wind sway by height and leaf-tip flutter. <code>foliage</code> with <code>style: "cards"</code> paints leaf sprays into a 512 px atlas and puts one cut-out card per spray, trimmed to an octagon around its leaves, at a quarter to two thirds of the triangles of mesh leaves.</td><td><code>shader</code>, <code>export</code> <code>engine</code>, <code>foliage</code> <code>style</code></td></tr>
<tr><td>Guidance</td><td>Ten playbooks by task type, hints in results when a step introduces a problem, and a scene critique with a fix per finding.</td><td><code>guide</code>, <code>review</code></td></tr>
</tbody></table></div>
<h3>Hints and spec status in results</h3>
<p>A result gains a <code>hints</code> list when the step introduced an issue the object did not have, opened a closed mesh or dropped its UVs, and a <code>spec</code> entry when the object has acceptance checks.</p>
<pre class="code"><code>{"op": "transform", "object": "body", "result": {"size": [2.4, 1, 1.3], "watertight": true, ...},
 "spec": {"passing": 2, "of": 4,
          "failing": ["size.x: x is 2.4, wanted 1.96 to 2.04",
                      "max_triangles: 216 triangles, limit 100; `optimize` can reduce them"]}}</code></pre>
</section>
"##);

    // ---- MCP
    h.push_str(r##"<section id="mcp"><h2>MCP tools</h2>
<p>Start the server with <code>kiln mcp</code>. It speaks the Model Context Protocol over stdio. The tool list is short on purpose: one tool runs any operation, and the rest are shortcuts for what agents do constantly. The description of <code>kiln_run</code> carries the whole operation catalogue, so an agent can start modeling without a discovery call.</p>
<div class="scroll"><table><thead><tr><th>Tool</th><th>What it does</th><th>Arguments</th><th>Changes the scene</th></tr></thead><tbody>
"##);
    for t in &tools {
        let name = t["name"].as_str().unwrap_or("");
        let desc = t["description"].as_str().unwrap_or("");
        let first = desc.split("\n").next().unwrap_or("");
        let short = if name == "kiln_run" { "Run a batch of operations in order and return a JSON result for each. Atomic by default. Operations that draw a picture return the image." } else { first.split(". ").next().unwrap_or(first) };
        let args: Vec<String> = t["inputSchema"]["properties"].as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
        let read_only = t["annotations"]["readOnlyHint"] == serde_json::json!(true);
        let _ = writeln!(
            h,
            "<tr><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td></tr>",
            esc(name),
            esc(short.trim_end_matches('.')),
            if args.is_empty() { "none".to_string() } else { args.iter().map(|a| format!("<code>{}</code>", esc(a))).collect::<Vec<_>>().join(" ") },
            if read_only { "No" } else { "Yes" }
        );
    }
    h.push_str(r##"</tbody></table></div>
<p class="small">Tool results are JSON text. <code>kiln_render</code>, and any operation inside <code>kiln_run</code> that draws a picture (<code>render</code>, <code>section</code>, <code>variants</code>, <code>uv_layout</code>, <code>reference</code>), also return the PNG as an image block. With <code>--project</code> the scene is saved after every call.</p>
<pre class="code"><code>{"mcpServers": {"kiln": {"command": "kiln", "args": ["mcp", "--project", "model.kiln", "--dir", "out"]}}}</code></pre>
</section>
"##);

    // ---- CLI
    h.push_str(r##"<section id="cli"><h2>Command line</h2>
<p>The same operations, for agents that have a shell. Output is always JSON on stdout. Exit code 0 means success, 1 means an operation failed (the JSON says which and why), 2 means bad usage.</p>
<div class="scroll"><table><thead><tr><th>Command</th><th>What it does</th></tr></thead><tbody>
"##);
    for (c, d) in CLI {
        let _ = writeln!(h, "<tr><td><code>{}</code></td><td>{}</td></tr>", esc(c), esc(d));
    }
    h.push_str("</tbody></table></div>\n<div class=\"scroll\"><table><thead><tr><th>Option</th><th>Meaning</th></tr></thead><tbody>\n");
    for (c, d) in CLI_FLAGS {
        let _ = writeln!(h, "<tr><td><code>{}</code></td><td>{}</td></tr>", esc(c), esc(d));
    }
    h.push_str(r##"</tbody></table></div>
<pre class="code"><code>kiln do '[{"op":"box","name":"body","size":[2,1,1],"anchor":"bottom"},
          {"op":"cylinder","name":"hole","radius":0.3,"height":3},
          {"op":"boolean","object":"body","tool":"hole","mode":"difference"},
          {"op":"render"},{"op":"export","path":"body.glb"}]'</code></pre>
</section>
"##);

    // ---- operations
    let _ = write!(
        h,
        r##"<section id="ops"><h2>Operations</h2>
<p>All {} operations, generated from the table the binary validates against. An operation is a JSON object: <code>{{"op": name, ...parameters}}</code>. Open one for its parameters and a working example.</p>
<div class="filter"><label for="opfilter">Filter operations</label><input id="opfilter" type="search" placeholder="extrude, hole, mirror…" autocomplete="off"><span id="opcount" class="small"></span></div>
"##,
        ops.len()
    );
    for (key, title, blurb) in GROUPS {
        let list: Vec<_> = ops.iter().filter(|d| d.group == *key).collect();
        let _ = write!(h, "<div class=\"group\" data-group><h3>{} <span class=\"count\">{}</span></h3><p class=\"small\">{}</p>\n", title, list.len(), esc(blurb));
        for d in list {
            let sig: Vec<String> = d.params.iter().map(|p| if p.req { format!("<b>{}</b>", esc(p.name)) } else { esc(p.name) }).collect();
            let _ = write!(
                h,
                "<details class=\"op\" data-op=\"{name} {sum_l}\"><summary><code class=\"opname\">{name}</code><span class=\"sig\">{sig}</span><span class=\"sum\">{sum}</span></summary>\n",
                name = esc(d.name),
                sum_l = esc(&d.summary.to_lowercase()),
                sig = if sig.is_empty() { "no parameters".to_string() } else { sig.join(", ") },
                sum = esc(d.summary),
            );
            if !d.params.is_empty() {
                h.push_str("<div class=\"scroll\"><table class=\"params\"><thead><tr><th>Parameter</th><th>Type</th><th>Default</th><th>Meaning</th></tr></thead><tbody>\n");
                for p in d.params {
                    let _ = writeln!(
                        h,
                        "<tr><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td></tr>",
                        esc(p.name),
                        esc(p.ty),
                        if p.req { "<span class=\"req\">required</span>".to_string() } else { format!("<code>{}</code>", esc(p.default)) },
                        esc(p.doc)
                    );
                }
                h.push_str("</tbody></table></div>\n");
            }
            if d.creates {
                h.push_str("<p class=\"small\">Also takes the placement parameters: name, at, rotate, anchor, color, replace.</p>\n");
            }
            let _ = writeln!(h, "<pre class=\"code\"><code>{}</code></pre></details>", esc(d.example));
        }
        if *key == "create" {
            h.push_str("<details class=\"op\" data-op=\"placement name at rotate anchor color replace\"><summary><code class=\"opname\">placement</code><span class=\"sig\">shared by every create operation</span><span class=\"sum\">Name, position, rotation, anchor and colour of the new object.</span></summary>\n<div class=\"scroll\"><table class=\"params\"><thead><tr><th>Parameter</th><th>Type</th><th>Default</th><th>Meaning</th></tr></thead><tbody>\n");
            for p in CREATE_PARAMS {
                let _ = writeln!(h, "<tr><td><code>{}</code></td><td>{}</td><td><code>{}</code></td><td>{}</td></tr>", esc(p.name), esc(p.ty), esc(p.default), esc(p.doc));
            }
            h.push_str("</tbody></table></div></details>\n");
        }
        h.push_str("</div>\n");
    }
    h.push_str("<p id=\"opnone\" class=\"small\" hidden>No operation matches that filter.</p></section>\n");

    // ---- selection
    let _ = write!(
        h,
        r##"<section id="selection"><h2>Face selection</h2>
<p>Blender keeps a selection that every tool silently reads. Kiln keeps none. An operation that works on faces takes a <code>faces</code> query and resolves it against the mesh as it is at that moment. Queries describe faces by where they are and which way they point, which survives edits; raw ids are also accepted but change after any topology edit.</p>
<pre class="code"><code>{}</code></pre>
<p class="small">Check a query before editing with it: <code>{{"op":"render","object":"body","highlight":"top"}}</code> paints the matched faces orange. When a query matches nothing the operation fails and the error reports how many faces point each way, so the next query can be right. The <code>faces</code> operation lists matches with id, centre, normal and area.</p>
</section>
"##,
        esc(handlers::SELECTION_DOC)
    );

    // ---- verification
    h.push_str(r##"<section id="verify"><h2>Verification</h2>
<p>Three ways to check work, cheapest first.</p>
<div class="cols3">
<div><h3>Automatic summary</h3><p>Attached to every change: vertex and face counts, size, bounding box, watertight flag and the codes of any errors or warnings. Self-intersection is included for meshes up to 30,000 triangles.</p></div>
<div><h3><code>inspect</code></h3><p>Counts by face type, bounding box, surface area, volume, centre of mass, shell count, hole count, sharp edges, Euler characteristic and genus, plus flags for watertight, manifold and consistent winding. Then every issue with a count, sample element ids, sample locations and the fix.</p></div>
<div><h3><code>render</code></h3><p>Front, right, top and iso by default; any of six sides, custom azimuth and elevation, an eight-view turntable, optional wireframe. Modes: shaded, normals, depth, UV checker, silhouette. Extras: selection highlight, colour by face name, a cut section, dimension lines. Software rasteriser: no GPU, same pixels on every machine.</p></div>
</div>
<p><code>inspect</code> gives one verdict: <b>clean</b>, <b>needs_attention</b> (warnings), <b>broken</b> (errors) or <b>empty</b>. On a whole scene it also names objects that float apart from everything else. <code>inspect</code> on one object also reports the thinnest wall, UV quality, shading and face names. <code>measure</code> reports the gap, overlap, offset and closest surface distance between two objects, <code>contacts</code> classifies how every close pair of objects meets and gives the move that closes a small gap, <code>section</code> measures a cross-section, <code>compare</code> measures how far two surfaces are apart, and <code>faces</code> lists faces by query. <code>review</code> puts it together for the whole scene.</p>
<div class="scroll"><table><thead><tr><th>Issue code</th><th>Severity</th><th>Meaning</th><th>Suggested fix</th></tr></thead><tbody>
"##);
    for (code, sev, what, fix) in ISSUES {
        let _ = writeln!(h, "<tr><td><code>{}</code></td><td><span class=\"sev {}\">{}</span></td><td>{}</td><td>{}</td></tr>", code, sev, sev, esc(what), esc(fix));
    }
    h.push_str("</tbody></table></div>\n<h3>Errors</h3><p>A failed operation returns a code, a message and usually a hint that says what to do next.</p>\n<div class=\"scroll\"><table><thead><tr><th>Error code</th><th>Meaning</th></tr></thead><tbody>\n");
    for (c, d) in ERRORS {
        let _ = writeln!(h, "<tr><td><code>{}</code></td><td>{}</td></tr>", c, esc(d));
    }
    h.push_str(r##"</tbody></table></div>
<pre class="code"><code>{"ok": false, "failed_index": 0, "failed_op": "box",
 "error": {"code": "E_UNKNOWN_PARAM", "message": "box: unknown parameter 'sise'",
           "hint": "did you mean 'size'? Valid parameters: size, segments, name, at, rotate, anchor, color, replace"},
 "note": "nothing was changed"}</code></pre>
</section>
"##);

    // ---- files
    h.push_str(r##"<section id="files"><h2>Files</h2>
<div class="scroll"><table><thead><tr><th>Format</th><th>Import</th><th>Export</th><th>Up axis</th><th>Notes</th></tr></thead><tbody>
<tr><td>GLB (binary glTF 2.0)</td><td>Yes</td><td>Yes</td><td>Y</td><td>Export writes one mesh, node and coloured material per object, with normals (flat, or smooth where <code>shade</code> is set) and UVs when the object has them. Import reads triangle primitives, applies node transforms and merges split vertices; UVs are not imported.</td></tr>
<tr><td>OBJ</td><td>Yes</td><td>Yes</td><td>Y</td><td>Keeps quads and n-gons. One <code>o</code> group per object. Negative indices are understood. UVs are written and read; smooth normals are written.</td></tr>
<tr><td>STL</td><td>Yes</td><td>Yes (binary)</td><td>Z</td><td>Binary files are recognised by size, not by the word "solid". Loose triangles are welded back into a connected mesh on import.</td></tr>
<tr><td>PLY</td><td>Yes (ASCII and binary little-endian)</td><td>Yes (ASCII)</td><td>Z</td><td>Keeps polygons. Export writes object colour per vertex.</td></tr>
</tbody></table></div>
<p>Kiln converts between its Z-up space and Y-up files automatically; <code>up_axis</code> overrides the default. <code>export</code> still writes a file with problems but lists them as warnings, including open meshes when the target is STL.</p>
<p><b>Reference images</b> are PNG or JPEG. <b>Recipes</b> are JSON files in <code>kiln_recipes/</code> under the working directory.</p>
<p><b>Projects.</b> <code>--project model.kiln</code> stores the scene (with UVs, face names, shading, specs and checkpoints) and the log of operations that built it as JSON. The log is a readable recipe: <code>kiln replay</code> rebuilds the model from it, and undo works across separate command-line invocations.</p>
</section>
"##);

    // ---- architecture
    h.push_str(r##"<section id="arch"><h2>Architecture</h2>
<p>One Rust crate, one binary, no GPU, no windowing and no system libraries. It builds the same on Linux, macOS and Windows with <code>cargo build --release</code>.</p>
<pre class="mermaid">
flowchart TD
  A[AI agent] -->|JSON-RPC over stdio| M[mcp: 8 tools]
  A -->|shell| C[cli: run, do, inspect, render...]
  M --> S
  C --> S
  S[session: dispatcher, validation, batches, op log, undo, checkpoints, name carry-over] --> H[handlers: the operation table]
  S --> G[guide: hints, specs, review, playbooks, recipes]
  S --> T[track: stale outputs, batch changes, call log]
  G --> K[contact: how parts meet]
  H --> U[uv: unwrap and UV stats]
  H --> X[remesh: voxel, cluster, quads, scoring]
  H --> F[imgcmp: reference images]
  U --> D
  X --> D
  D --> V[bvh: closest point and ray queries]
  H --> HU[humanoid: starting bodies from data/humanoids.json]
  HU --> H
  H --> P[primitives]
  H --> O[ops: extrude, bevel, subdivide, decimate...]
  H --> B[boolean: manifold-rust kernel]
  H --> Q[select: face queries]
  P --> D[(mesh: positions, face offsets, corner indices)]
  O --> D
  B --> D
  D --> N[analysis: stats and issues]
  D --> R[render: software rasteriser to PNG]
  D --> I[io: GLB, OBJ, STL, PLY]
  N --> R
</pre>
<div class="scroll"><table><thead><tr><th>Module</th><th>Role</th></tr></thead><tbody>
<tr><td><code>mesh</code></td><td>The one mesh representation: flat arrays of f64 positions, face offsets and corner vertex indices, plus optional per-corner UVs and per-face names. Triangles, quads and n-gons. Edge tables and adjacency are built on demand by the operator that needs them.</td></tr>
<tr><td><code>primitives</code></td><td>Box, plane, spheres, cylinder, cone, torus, capsule, prism from a 2D outline, lathe from a profile, tube along a path.</td></tr>
<tr><td><code>ops</code></td><td>Mesh operators as pure functions over a mesh and a face mask.</td></tr>
<tr><td><code>boolean</code></td><td>Union, difference, intersection, plane trim and convex hull through <code>manifold-rust</code>, a pure-Rust port of the Manifold kernel. Clean solids take the exact path; messy input falls back to its robust engine.</td></tr>
<tr><td><code>select</code></td><td>Resolves a face query to a mask. Stateless.</td></tr>
<tr><td><code>analysis</code></td><td>Statistics and the 14 issue checks, with element ids, locations and fixes.</td></tr>
<tr><td><code>render</code></td><td>Orthographic z-buffer rasteriser with 2x supersampling, flat or smooth shading, crease and silhouette lines, wireframe, issue overlay, display modes, clip-plane sections, dimension lines, sheet composition and a built-in bitmap font for labels.</td></tr>
<tr><td><code>bvh</code></td><td>Bounding volume hierarchy over triangles: closest point and ray queries. Behind wall thickness, surface deviation, surface distance, name carry-over and voxel remeshing.</td></tr>
<tr><td><code>uv</code></td><td>Unwrap methods, island packing, UV quality numbers and the layout picture.</td></tr>
<tr><td><code>remesh</code></td><td>Surface nets on a voxel grid, vertex clustering, triangle-to-quad pairing, and the scoring that compares optimisation candidates.</td></tr>
<tr><td><code>spline</code></td><td>Centripetal Catmull-Rom curves with sharp corners, corner-keeping arc-length resampling, rotation-minimising frames and value interpolation along a curve.</td></tr>
<tr><td><code>curves</code></td><td><code>sweep</code>, <code>patch</code>, <code>profile_loft</code> and <code>rebuild</code>: the spline modellers and the voxel-first rebuild (inside grid, marching-squares contours, slice-to-slice tracking, ring pruning).</td></tr>
<tr><td><code>imgcmp</code></td><td>Reads PNG and JPEG, separates subject from background, measures proportions, traces outlines and compares silhouettes.</td></tr>
<tr><td><code>contact</code></td><td>How separate objects meet: sampled closest approach refined between the two surfaces, inside tests by winding number along three rays, the groups the contacts form, and the move that closes a gap.</td></tr>
<tr><td><code>track</code></td><td>Content fingerprints of the model for stale pictures and exports, the per-batch list of changed objects, cutting superseded summaries, and the JSONL call log with its totals.</td></tr>
<tr><td><code>guide</code></td><td>Playbooks, per-step hints, acceptance specs, the scene review, and the parameter substitution and arithmetic used by recipes and variants.</td></tr>
<tr><td><code>io</code></td><td>Readers and writers for GLB, OBJ, STL and PLY.</td></tr>
<tr><td><code>shaders</code></td><td>The engine shader library: each shader's <code>*.material.ts</code> source (the engine's material DSL), parameters and fixed GUID, and the writer of the engine files beside an exported GLB (finds the game project by its <code>project.gameengine.json</code>).</td></tr>
<tr><td><code>foliage</code></td><td>Leaf presets, shingled leaf placement with gap filling over crown shells, crown-shell normals, and for cards the leaf-spray atlas painter and the octagon card outlines.</td></tr>
<tr><td><code>session</code></td><td>Scene of named objects, the dispatcher, strict parameter validation, atomic batches, the operation log, undo, checkpoints and project files. After each change it drops data that no longer fits the topology and carries face names across by matching new faces to the old surface.</td></tr>
<tr><td><code>handlers</code>, <code>handlers2</code></td><td>The operation table: name, parameters, documentation, example and implementation for each operation. Validation, <code>kiln ops</code>, the MCP tool description and this page all read it.</td></tr>
<tr><td><code>mcp</code>, <code>main</code></td><td>The two front ends. Both are thin: they parse input, call the session and print JSON.</td></tr>
</tbody></table></div>
<h3>What changed from Blender, and why</h3>
<p>Blender's source was studied for ideas only; no code was copied. Its internal mesh operators already take explicit inputs and return named outputs. The parts that trip agents up live in the layer built for people on top of that.</p>
<div class="scroll"><table><thead><tr><th>In Blender</th><th>In Kiln</th></tr></thead><tbody>
<tr><td>Tools act on the current selection, active object and mode.</td><td>No ambient state. Every operation names its object and its faces.</td></tr>
<tr><td>Objects carry a transform that must be applied before many tools behave.</td><td>Transforms are applied to the vertices immediately. There is nothing to forget.</td></tr>
<tr><td>A name clash silently becomes <code>Cube.001</code>.</td><td>A name clash is an error unless <code>replace</code> is set.</td></tr>
<tr><td>Operators return a status only. Stats are counts; there is no built-in area, volume or manifold report.</td><td>Every change returns a health summary, and <code>inspect</code> reports the rest.</td></tr>
<tr><td>Unknown keyword arguments and no-op defaults such as an inset of 0 pass quietly.</td><td>Unknown parameters, empty selections and no-ops are errors with a hint.</td></tr>
<tr><td>One idea has several names: the weld distance is threshold, dist, merge_dist or merge_threshold.</td><td>One name per idea: distance, angle, segments, count, axis, seed.</td></tr>
<tr><td>Verification is a viewport screenshot.</td><td>Deterministic labelled views with defects drawn on, plus numbers.</td></tr>
<tr><td>The usual MCP bridge is one tool that runs arbitrary Python.</td><td>A typed, documented, validated operation set.</td></tr>
<tr><td>Face ids change after every edit, and vertex groups need manual upkeep.</td><td>Face names are assigned automatically and follow the faces through edits.</td></tr>
<tr><td>Trying alternatives means duplicating objects and collections by hand.</td><td><code>variants</code> runs the alternatives, pictures them together and leaves the scene alone.</td></tr>
<tr><td>Nothing says whether the model meets the brief.</td><td><code>spec</code> records the brief as checks; every result reports the score.</td></tr>
<tr><td>Matching a reference image is done by eye against a background image.</td><td><code>trace</code> and <code>carve</code> start from the image; <code>reference</code> scores the match and says where it is off.</td></tr>
</tbody></table></div>
</section>
"##);

    // ---- limits
    h.push_str(r##"<section id="limits"><h2>Limits today</h2>
<ul class="plain">
<li><b>Materials</b> are one per object, with one base-colour texture. No normal or roughness maps, no painting on the model, no baking. No armatures or animation.</li>
<li><b>Projected textures</b> are right from the side they were projected from; the far side is mirrored and the rim is streaked. <b>Inflated shapes</b> are symmetric front to back and their thickness is a guess from the outline.</li>
<li><b>Colour areas</b> from <code>segment</code> follow colour, not meaning: shading can split one garment and similar colours can merge two.</li>
<li><b>UVs</b> are dropped by any operation that changes topology (the result says so), so unwrap last. Islands are packed in rows, not nested tightly. UVs are imported from OBJ only.</li>
<li><b>Reference images</b> are compared by outline only, from the six axis views, and need a plain or transparent background. Perspective photos give rough proportions at best. <code>trace</code> ignores enclosed openings; <code>carve</code> cannot see hollows that no outline shows.</li>
<li><b>Voxel remesh</b> rounds sharp edges and loses detail smaller than a voxel. Pinched spots thinner than a voxel are filled.</li>
<li><b>Face names</b> are one per face. After edits that move the surface a long way (heavy smoothing or displacement) some faces can lose their name.</li>
<li><b>Bevel</b> works on closed meshes and fails cleanly, rather than producing bad geometry, when the width is larger than the faces around an edge. Bevel parts before a boolean, not after.</li>
<li><b>Inset</b> treats each face on its own; there is no region inset.</li>
<li><b>Booleans</b> need closed solids. Flat regions of the result that contain a hole stay in pieces.</li>
<li><b>Not yet built:</b> loop cut, bridge, edge and vertex selection, overhang analysis for 3D printing, perspective views.</li>
<li><b>Platforms.</b> Built and tested on Linux. macOS and Windows should build unchanged (no system libraries) but have not been run.</li>
<li><b>Self-intersection</b> detection finds faces that cross. Faces that overlap exactly in the same plane are not reported.</li>
</ul>
</section>
</main>
<footer class="wrap small"><p>Generated by <code>kiln reference</code> from the operation table of the build it documents.</p></footer>
<script>
(function () {
  var input = document.getElementById('opfilter'), count = document.getElementById('opcount'), none = document.getElementById('opnone');
  var ops = Array.prototype.slice.call(document.querySelectorAll('details.op'));
  function apply() {
    var q = input.value.trim().toLowerCase(), shown = 0;
    ops.forEach(function (d) { var ok = !q || d.getAttribute('data-op').indexOf(q) !== -1; d.hidden = !ok; if (ok) shown++; });
    Array.prototype.forEach.call(document.querySelectorAll('[data-group]'), function (g) { g.hidden = !g.querySelector('details.op:not([hidden])'); });
    count.textContent = q ? shown + ' shown' : '';
    none.hidden = shown !== 0;
  }
  input.addEventListener('input', apply);
})();
</script>
"##);
    h
}

const HEAD: &str = r##"<title>Kiln Reference</title>
<meta name="claude:viewport-fit-sides" content="cover">
<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=IBM+Plex+Mono:wght@400;500&family=IBM+Plex+Sans:wght@400;500;600&family=IBM+Plex+Sans+Condensed:wght@600&display=swap">
<style>
/* Layout: a drafting sheet. One reading column, tables and code allowed to run wide, a cool paper ground and one cobalt ink. */
:root {
  --paper: #f3f5f8; --sheet: #ffffff; --ink: #18202b; --muted: #556171; --line: #d5dbe4; --tint: #e8edf4;
  --accent: #1f4fbf; --accent-soft: #dfe7fb; --code-bg: #101722; --code-fg: #dbe4f2;
  --err: #b3261e; --warn: #8a5a00; --info: #3d5a80;
  --m-back: #f240bf; --m-open: #ff1a1a; --m-nonman: #ff8c00; --m-wind: #e6c800; --m-bad: #f2594d;
  --display: "IBM Plex Sans Condensed", "IBM Plex Sans", "Segoe UI", Arial, sans-serif;
  --body: "IBM Plex Sans", "Segoe UI", Helvetica, Arial, sans-serif;
  --mono: "IBM Plex Mono", ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
}
@media (prefers-color-scheme: dark) { :root:not([data-theme="light"]) {
  --paper: #0f141b; --sheet: #161d27; --ink: #e4eaf3; --muted: #9aa7b8; --line: #2b3646; --tint: #1c2531;
  --accent: #8fb0ff; --accent-soft: #1d2b4d; --code-bg: #0a0f16; --code-fg: #d3dded;
  --err: #ff8a80; --warn: #f0c060; --info: #9db8dc; color-scheme: dark } }
:root[data-theme="dark"] {
  --paper: #0f141b; --sheet: #161d27; --ink: #e4eaf3; --muted: #9aa7b8; --line: #2b3646; --tint: #1c2531;
  --accent: #8fb0ff; --accent-soft: #1d2b4d; --code-bg: #0a0f16; --code-fg: #d3dded;
  --err: #ff8a80; --warn: #f0c060; --info: #9db8dc; color-scheme: dark }
body { background: var(--paper); color: var(--ink); font: 16px/1.6 var(--body); }
.wrap { max-width: 1040px; margin-inline: auto; padding-left: max(16px, env(safe-area-inset-left, 0px)); padding-right: max(16px, env(safe-area-inset-right, 0px)); }
.top { background: var(--sheet); border-bottom: 1px solid var(--line); padding-block: 2.5rem 1.25rem; }
.eyebrow { margin: 0; font: 500 0.75rem/1 var(--mono); letter-spacing: 0.08em; text-transform: uppercase; color: var(--muted); }
h1 { font: 600 3.25rem/1 var(--display); margin: 0.5rem 0 0.75rem; letter-spacing: -0.01em; }
h2 { font: 600 1.75rem/1.2 var(--display); margin: 0 0 0.75rem; text-wrap: balance; }
h3 { font: 600 1.05rem/1.3 var(--body); margin: 1.5rem 0 0.4rem; }
p { margin: 0 0 0.9rem; max-width: 68ch; }
.lede { font-size: 1.15rem; color: var(--ink); max-width: 62ch; }
.small { font-size: 0.875rem; color: var(--muted); }
a { color: var(--accent); }
a:focus-visible, summary:focus-visible, input:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
code { font: 0.875em var(--mono); background: var(--tint); padding: 0.1em 0.3em; border-radius: 3px; }
.facts { list-style: none; display: flex; flex-wrap: wrap; gap: 0.5rem 1.75rem; padding: 0; margin: 1rem 0 1.25rem; color: var(--muted); font-size: 0.95rem; }
.facts b { font: 600 1.35rem var(--display); color: var(--ink); font-variant-numeric: tabular-nums; margin-right: 0.3rem; }
.toc { display: flex; flex-wrap: wrap; gap: 0.25rem 1.1rem; font-size: 0.925rem; }
.toc a { text-decoration: none; padding-block: 0.2rem; border-bottom: 1px solid transparent; }
.toc a:hover { border-bottom-color: var(--accent); }
main { display: flex; flex-direction: column; gap: 3.25rem; padding-block: 2.5rem 3rem; }
section { min-width: 0; scroll-margin-top: 1rem; }
.steps { list-style: none; counter-reset: s; display: grid; grid-template-columns: repeat(auto-fit, minmax(150px, 1fr)); gap: 0; padding: 0; margin: 1.25rem 0 1.75rem; border: 1px solid var(--line); background: var(--sheet); }
.steps li { counter-increment: s; padding: 0.9rem 1rem 1rem; border-right: 1px solid var(--line); border-bottom: 1px solid var(--line); margin: 0 -1px -1px 0; display: flex; flex-direction: column; gap: 0.25rem; }
.steps li::before { content: counter(s); font: 500 0.75rem var(--mono); color: var(--accent); }
.steps span { font-size: 0.875rem; color: var(--muted); }
.split { display: grid; grid-template-columns: minmax(0, 1.15fr) minmax(0, 1fr); gap: 1.75rem; align-items: start; }
.split > div { min-width: 0; }
.split h3 { margin-top: 0; }
.shot { margin: 0; }
.shot img { display: block; width: 100%; height: auto; border: 1px solid var(--line); }
.shot figcaption { font-size: 0.85rem; color: var(--muted); margin-top: 0.5rem; }
.legend { list-style: none; padding: 0; margin: 0 0 1rem; display: flex; flex-direction: column; gap: 0.45rem; font-size: 0.925rem; }
.legend li { display: flex; gap: 0.6rem; align-items: baseline; }
.legend i { flex: none; width: 0.85rem; height: 0.85rem; transform: translateY(0.1rem); border: 1px solid var(--line); }
.cols3 { display: grid; grid-template-columns: repeat(auto-fit, minmax(240px, 1fr)); gap: 0 1.75rem; margin-bottom: 0.5rem; }
.cols3 > div { min-width: 0; border-top: 2px solid var(--ink); }
.cols3 h3 { margin-top: 0.7rem; }
.cols3 p { font-size: 0.925rem; }
.scroll { overflow-x: auto; margin: 0.75rem 0 1.1rem; }
table { border-collapse: collapse; width: 100%; font-size: 0.9rem; background: var(--sheet); }
th, td { text-align: left; vertical-align: top; padding: 0.5rem 0.75rem; border: 1px solid var(--line); }
th { font: 500 0.72rem var(--mono); letter-spacing: 0.06em; text-transform: uppercase; color: var(--muted); background: var(--tint); white-space: nowrap; }
td:first-child { white-space: nowrap; }
table.params td:nth-child(4) { min-width: 16rem; }
.code { background: var(--code-bg); color: var(--code-fg); padding: 0.9rem 1rem; overflow-x: auto; margin: 0.6rem 0 1rem; font: 0.82rem/1.55 var(--mono); }
.code code { background: none; padding: 0; font: inherit; color: inherit; white-space: pre; }
.filter { display: flex; flex-wrap: wrap; align-items: center; gap: 0.5rem 0.75rem; margin: 1rem 0 0.5rem; }
.filter label { font: 500 0.75rem var(--mono); letter-spacing: 0.06em; text-transform: uppercase; color: var(--muted); }
.filter input { font: 0.95rem var(--body); padding: 0.45rem 0.65rem; border: 1px solid var(--line); background: var(--sheet); color: var(--ink); min-width: 0; width: min(22rem, 100%); border-radius: 2px; }
.group h3 { font: 600 1.25rem var(--display); margin: 1.75rem 0 0.2rem; }
.count { font: 500 0.75rem var(--mono); color: var(--muted); margin-left: 0.35rem; }
.op { border: 1px solid var(--line); background: var(--sheet); margin-top: -1px; }
.op summary { cursor: pointer; padding: 0.55rem 0.8rem; display: grid; grid-template-columns: 9.5rem minmax(0, 1fr); gap: 0.1rem 0.9rem; align-items: baseline; list-style-position: outside; }
.op summary:hover { background: var(--tint); }
.opname { background: none; padding: 0; font-weight: 500; color: var(--accent); font-size: 0.95rem; }
.sig { font: 0.8rem var(--mono); color: var(--muted); min-width: 0; overflow-wrap: anywhere; }
.sig b { color: var(--ink); font-weight: 500; }
.sum { grid-column: 2; font-size: 0.9rem; min-width: 0; }
.op[open] summary { border-bottom: 1px solid var(--line); background: var(--tint); }
.op > .scroll, .op > .code, .op > p { margin-inline: 0.8rem; }
.op > .scroll { margin-top: 0.8rem; }
.req { font: 500 0.72rem var(--mono); color: var(--accent); }
.sev { font: 500 0.72rem var(--mono); text-transform: uppercase; letter-spacing: 0.05em; }
.sev.error { color: var(--err); } .sev.warning { color: var(--warn); } .sev.info { color: var(--info); }
.plain { padding-left: 1.1rem; margin: 0; display: flex; flex-direction: column; gap: 0.5rem; max-width: 72ch; }
.mermaid { background: var(--sheet); border: 1px solid var(--line); padding: 1rem; overflow-x: auto; margin: 0.75rem 0 1.25rem; }
footer { padding-block: 0 2.5rem; }
@media (max-width: 760px) {
  h1 { font-size: 2.5rem; }
  .split { grid-template-columns: minmax(0, 1fr); }
  .op summary { grid-template-columns: minmax(0, 1fr); }
  .sum { grid-column: 1; }
  td:first-child { white-space: normal; }
}
</style>
"##;

/// llms.txt: a compact plain-text index for agents, generated from the same tables as the page.
/// A test fails when the copy in the repository root is stale (`kiln llms > llms.txt`).
pub fn llms_txt() -> String {
    let mut t = String::new();
    t.push_str("# kiln\n\n> Headless 3D modelling for AI agents, made for game assets. JSON operations in; JSON results with a health check on every change, and labelled PNG previews out. One Rust binary with a CLI and an MCP server. Z up, metres, angles in degrees.\n\n");
    t.push_str("## The loop\n\n");
    for l in [
        "Read the proportions off the picture. `kiln guide tools` says which tool fits which job; `kiln guide plant` (or humanoid, creature, building, nature, vehicle, prop) is a short recipe.",
        "Write the whole model as one JSON file, `{\"op\":\"reset\"}` first and `{\"op\":\"render\"}` last, and run it: `kiln run m.json --project m.kiln`. Look, edit the file, run again. Every call is a turn, so keep checks in the same batch.",
        "Triangles are a cost and there is no budget: every batch reports the total, and extra triangles must show in the render.",
        "Finish with `{\"op\":\"review\"}` and `{\"op\":\"export\",\"path\":\"model.glb\",\"merge\":true}`.",
    ] {
        t.push_str(&format!("- {l}\n"));
    }
    t.push_str("\n## Conventions\n\n");
    t.push_str(handlers::CONVENTIONS);
    t.push_str("\n\nCommands: `kiln --help`.\n");
    t.push_str("\n## MCP tools\n\n");
    for tool in crate::mcp::tools().as_array().into_iter().flatten() {
        let desc = tool["description"].as_str().unwrap_or("");
        let first = desc.split(". ").next().unwrap_or(desc).trim_end_matches('.');
        t.push_str(&format!("- `{}`: {first}.\n", tool["name"].as_str().unwrap_or("")));
    }
    t.push_str("\n## Operations\n\nEach is {\"op\": name, ...}. `kiln ops` gives one line on each; `kiln ops NAME NAME...` every parameter and an example (`--full` adds detailed advice). Create operations also take name, at, rotate, anchor, color, replace.\n");
    let mut group = "";
    for d in handlers::ops() {
        if d.group != group {
            group = d.group;
            t.push_str(&format!("\n{group}:"));
        }
        t.push_str(&format!(" {}", d.name));
    }
    t.push('\n');
    t.push_str("\nMore: docs/reference.html (every tool, check and the architecture), skills/kiln/SKILL.md.\n");
    t
}
