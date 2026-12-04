---
name: kiln
description: Build 3D game assets (props, characters, vehicles, buildings, plants) as GLB with the kiln CLI or MCP server. Use when asked to model, block out, fix or export a 3D model, or to turn a reference picture into one.
---

# kiln: 3D modelling for agents

You send JSON operations; every change answers with the object's size, triangles and issues, and
`render` draws labelled views to look at. The models are for games: shape over painted texture, and
triangles only where the render shows them. There is no triangle budget: you judge.

- CLI: `kiln do '[...ops]' --project m.kiln` or `kiln run build.json --project m.kiln` (one project file per model).
- MCP: `kiln mcp --project m.kiln`; the main tool is `kiln_run` with `{"ops": [...]}`.

## The loop

1. Read proportions off the picture: overall size, then each main part's size and position.
2. Pick tools: `kiln guide tools` (one page), and a short recipe per subject: `kiln guide plant`
   (or humanoid, creature, building, nature, vehicle, prop). Then `kiln ops NAME NAME...` for the tools
   you use: each tool explains itself there, with every parameter and an example.
3. Write the whole model as one JSON file starting with `{"op":"reset"}` and ending with `{"op":"render"}`.
   Run it, look at the picture, fix what clearly differs from the reference, run again. Stop when a
   round would not change what the render shows: extra rounds cost turns, not quality. Batches are atomic.
4. Read `hints` and `warnings` in the result. Errors say what to fix.
5. Finish with `{"op":"review"}` and `{"op":"export","path":"model.glb","merge":true}`. When the model
   goes into a game engine project, add `"engine":true`: objects with a `shader` (see `kiln ops shader`;
   `foliage` sets one on its leaves) are drawn with that engine shader.

Save turns: put checks (`render`, `review`) in the same batch as the changes, look up several ops at
once, and do not re-read the scene after a change (the result already has it).
