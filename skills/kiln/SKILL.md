---
name: kiln
description: Build 3D game assets (props, characters, vehicles, buildings, plants) as GLB with the kiln CLI or MCP server. Use when asked to model, block out, fix or export a 3D model, or to turn a reference picture into one.
---

# kiln: 3D modelling for agents

kiln is a headless modeller. You send JSON operations; every change answers with the
object's size, triangle count, watertight flag and issues, and `render` draws labelled
PNG views you can look at. The models are for games: shape over painted texture, and
triangles only where the picture clearly gets better for them.

## Set up

- CLI: `kiln` on the PATH (`cargo build --release` in the repository, binary in `target/release/`).
- MCP: `{"mcpServers": {"kiln": {"command": "kiln", "args": ["mcp", "--project", "model.kiln", "--dir", "out"]}}}`.
  The main tool is `kiln_run` with `{"ops": [...]}`; the others are shortcuts.
- Keep one `--project FILE` per model: the scene is saved after every call, so separate calls continue it.

## The loop

1. **Read the recipe for the subject** before building:
   `kiln guide humanoid` (or `creature`, `plant`, `building`, `nature`, `vehicle`, `environment`, `prop`).
   `kiln guide tools` says which tool fits which job. Several topics in one call is fine.
2. **Start from the picture** when there is one. A straight front view of a character or creature:
   `{"op":"blockout","image":"ref.jpg","height":1.7}`. Anything else: write down the main parts with
   width, depth and height read off the picture (`{"op":"zoom","image":"ref.jpg","height":H}` puts a ruler on it).
3. **Set a triangle budget with a reason**: `{"op":"budget","triangles":4000,"why":"hero prop, seen close"}`.
   `{"op":"budget"}` lists typical ranges. Every batch then reports the total.
4. **Build in batches**: 3 to 8 operations while trying an unfamiliar tool, whole passes (10 to 40)
   once the plan is clear. A whole build can go in one file with `kiln run build.json --project m.kiln`. Use real forms (`prism`, `lathe`, `tube` with `radii`, `skin`,
   `loft`, `tree`, `facade`, `roof`), not plain boxes and spheres. Place parts with `align`.
   Also available, to use when they fit better (not required): curved and organic forms with `sweep` (a section along a spline: horns, tails, vines, trim),
   `patch` (a curved sheet through a grid of points: leaves, wings, panels), `profile_loft`
   (a body from its side and top outlines: cars, boats, fish), `"curve": true` on `prism` and `lathe`.
   Bulky volumes can be blocked out in cubes with `voxels` (`shapes`, `mirror`, `"smooth": 0`),
   then `rebuild` into clean rings or low-poly facets.
5. **Read every result**: `hints` (what the step broke), `warnings`, `changes` (which objects the batch
   added, changed, removed) and `stale` (an export the batch made out of date).
6. **Look**: `{"op":"render"}` (add `"beside":"ref.jpg"` to compare with the picture). Fix the three largest
   differences in shape, render again; plan two such passes.
7. **Check how parts meet**: `{"op":"contacts"}` lists every close pair as crossing, touching, almost or
   inside. A part that touches nothing and hangs just off another comes with the `transform` that closes the gap.
8. **Finish**: `{"op":"review"}` (mesh issues, loose parts, heavy parts, plain primitives, a stale last
   picture), one last `render`, then `{"op":"export","path":"model.glb","merge":true}`.

## Saving turns and tokens

Every call is a turn, and turns cost more than operations.

- End a batch of changes with the checks you want, in the same call:
  `[...changes, {"op":"render"}, {"op":"contacts"}, {"op":"review"}]`. Do not call render, review or
  inspect separately afterwards.
- Look things up several at a time: `kiln ops loft tube skin`, `kiln guide vehicle game_asset`
  (over MCP or inside a batch: `{"op":"ops","name":["loft","tube"]}`, `{"op":"guide","topic":[...]}`).
- Do not re-read the scene after a change: the result already gives size, triangles, issues and the
  `changes` list. `scene` and `inspect` are for when you are lost, not for every step.
- Render once per pass, not after every part. One render with `"beside"` replaces a look at the reference.
- Long batches already print a short result; use `--full` only when you need every summary.
- Fix a failed batch by editing it and running it again: atomic batches leave nothing half done.

## Rules that save time

- Strict input: a misspelt parameter, an empty face selection or a change that does nothing is an error
  with a hint. Read the hint; do not retry blindly. `kiln ops NAME` shows every parameter and an example.
- Batches are atomic: if one operation fails, none are applied.
- `checkpoint` before risky steps, `restore` or `undo` to go back, `variants` to try several values in one picture.
- Pictures go to `<project>_renders/` unless you give a `path`. Open them; a number is not a look.
- Do not paint detail that should be shape. Bevel big forms with one segment; keep small repeated parts cheap.

## Studying a run

`--log run.jsonl` (or `KILN_LOG=run.jsonl`) appends every call with its operations, result and time.
`kiln logstats run.jsonl` totals calls, failures, time, output size and operation counts.

More: `llms.txt` (every operation on one line), `docs/reference.html` (the full reference).
