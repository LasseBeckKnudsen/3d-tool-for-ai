# Kiln

A headless 3D modeling tool built for AI agents. No window, no viewport, no human UI.
An agent sends JSON operations and gets back JSON results, a health check on every
change, and rendered previews it can look at.

![A four-view preview rendered by kiln](docs/preview.png)

The small box in that image was broken on purpose. Kiln drew the open edge in red, the
flipped faces' edges in yellow and the visible inside face in magenta.

## Why

Blender was made for people, and agents reach it through a thin bridge. Its tools act on
a hidden selection, an active object and a mode; operators return only a status; and
checking the result means taking a screenshot. Kiln keeps the modeling ideas and drops
the human layer:

- **No ambient state.** Every operation names its object and its faces.
- **A health summary on every change**: size, bounding box, watertight, issue codes.
- **Strict input.** A misspelt parameter, an empty selection or a no-op is an error with
  a hint, never silently ignored.
- **Verification built in.** Labelled multi-view renders with defects drawn on them,
  plus statistics and 14 issue checks that each name their fix.
- **Atomic batches and undo.** A failed batch changes nothing.
- **Guidance in the loop.** Results carry next-step hints, `guide` returns playbooks,
  `spec` stores acceptance checks that are re-evaluated after every change, and `review`
  gives a critique of the whole scene.
- **Named faces that survive edits.** Primitives name their faces (`top`, `side`, ...),
  booleans name the faces a tool cut, and the names follow the geometry through later edits.
- **Try before committing.** `variants` renders several alternatives side by side,
  `checkpoint` and `restore` bookmark states, and recipes turn op lists into parametric macros.
- **Measuring views.** Cross-sections with exact cut area, dimension lines, depth,
  normals and UV checker renders, and a highlight view for any selection.
- **Shading and UVs.** Smooth shading with an angle limit, five UV unwrap methods with
  quality statistics, a checker preview and a layout picture. Both export to GLB and OBJ.
- **Mesh optimization.** `optimize` tries four reduction methods (collapse, planar,
  cluster, voxel) and measures each against the original. It only reports by default, so
  the agent decides: apply one in place, or keep it as a second object beside the original.
  `remesh`, `quads` and `compare` are available on their own.
- **Materials and textures.** Glow, opacity, two-sided faces, image textures with cut-outs,
  a shape painter for cards and decals, and projection of a picture onto a model.
- **Guided start and detail.** `blockout` builds an outline guide, part map and first
  render from a reference picture in one call. `fuse` melts overlapping parts into one
  skin (preview first, apply when it looks better), `sculpt` adds bulges, grooves and
  folds, and `review`/`export` flag models that are still plain primitives.
- **Shapes from a picture.** `segment` splits a reference into its colour areas, and
  `trace` in inflate mode puffs an outline or an area into a rounded solid.
- **Built to be cheap to drive.** `kiln ops` is one line per operation, long batches print
  a short result, `repeat` and `scatter` replace outside scripts, and `export` reports
  what an agent would otherwise re-import to check.
- **Fit between parts.** `contacts` checks every close pair of objects: crossing, touching,
  almost touching (with the gap) or hidden inside. A wheel or hat that hangs just off the part
  it belongs on comes with the exact move that closes the gap; `review` runs the same check.
- **Staying in step.** Every batch lists which objects it added, changed and removed, and says
  when an earlier export no longer matches the model; `review` also flags a stale last picture.
  A health summary that a later step in the same batch repeats is cut to save tokens.
- **Run logs for A/B tests.** `--log run.jsonl` (or `KILN_LOG`) records every call with its
  operations, result and time; `kiln logstats run.jsonl` totals it.
- **Reference images.** `reference_info` reads a picture's silhouette, `trace` turns it
  into a prism or a lathed solid, `carve` builds a solid from front, side and top views,
  and `reference` scores the model against the picture and says where it differs.

## Build

```
cargo build --release      # one binary: target/release/kiln
cargo test --release
```

Pure Rust, no GPU and no system libraries, so it builds the same on Linux, macOS and Windows.

## Use from a shell

```
kiln run examples/mug.json --dir out
kiln do '[{"op":"box","name":"body","size":[2,1,1]},{"op":"render"}]'
kiln ops                 # every operation, as JSON
kiln ops extrude         # one operation in full, with an example
kiln inspect part.stl    # statistics and issues for a file
kiln render part.stl -o part.png
```

Add `--project model.kiln` to keep one model across separate invocations.

## Use over MCP

```json
{"mcpServers": {"kiln": {"command": "kiln", "args": ["mcp", "--project", "model.kiln", "--dir", "out"]}}}
```

Eight tools: `kiln_run`, `kiln_ops`, `kiln_render`, `kiln_inspect`, `kiln_scene`, `kiln_undo`,
`kiln_review`, `kiln_guide`.

## For agents

[skills/kiln/SKILL.md](skills/kiln/SKILL.md) is a drop-in skill that teaches the loop in one page.
[llms.txt](llms.txt) lists every command, MCP tool and operation on one line each; it is generated
by `kiln llms` and a test fails when it is stale.

## Reference

[docs/reference.html](docs/reference.html) documents every MCP tool, CLI command and
operation, the verification features, the file formats and the architecture. It is
generated from the operation table inside the binary:

```
cargo run --release -- reference > docs/reference.html
```

A test fails when that file is stale, so the reference cannot drift from the code.

## Blender

Blender's source was studied for ideas (notes in [docs/blender-study.md](docs/blender-study.md)).
No Blender code is used. Booleans run on [manifold-rust](https://crates.io/crates/manifold-rust) (Apache-2.0).
