# Blender source study: design input for a headless, agent-first 3D modeling tool

Source studied: shallow clone of `github.com/blender/blender` (main, December 2026) at `/home/claude/ref/blender`.
All paths below are relative to that clone. Nothing was built or run from it.

Licence note: Blender is GPL. Everything here is paraphrase: ideas, parameter sets, behaviour. No code is reproduced. Do not port functions line by line from the clone into the Rust tool; implement from the descriptions (or from the cited papers / permissively licensed libraries).

How to read confidence in this report:

- **Verified** = I read it in the clone (defaults, parameter names, check lists, enum items).
- **Recalled** = from prior knowledge of Blender, not re-read in this clone. Marked "(recalled)".
- The 3D-Print Toolbox add-on is **not in this repository any more** (`scripts/addons_core/` contains only `bl_pkg, hydra_storm, io_anim_bvh, io_curve_svg, io_mesh_uv_layout, io_scene_fbx, io_scene_gltf2, node_wrangler, pose_library, rigify, ui_translate, viewport_vr_preview`). It moved to the extensions platform. Its checks are described from recall in section 4.3; the in-tree mesh-analysis overlay (verified) covers almost the same ground.

---

## 1. Mesh data model

### 1.1 `Mesh`: the storage / evaluation format (struct of arrays)

Files: `source/blender/makesdna/DNA_mesh_types.h`, `source/blender/blenkernel/BKE_mesh.hh`, `BKE_mesh_types.hh`, `blenkernel/intern/mesh.cc`, `mesh_attributes.cc`, `mesh_calc_edges.cc`.

Four element domains, each just a count plus named attribute arrays:

| Domain | Count | Built-in topology attribute | Meaning |
|---|---|---|---|
| point (vertex) | `verts_num` | `position` (float3) | vertex coordinates |
| edge | `edges_num` | `.edge_verts` (int2) | the two vertex indices |
| corner ("loop") | `corners_num` | `.corner_vert` (int), `.corner_edge` (int) | per face-corner: which vertex, and which edge leads to the next corner |
| face | `faces_num` | `face_offset_indices` (int array of length `faces_num + 1`) | face *i* owns corners `[off[i], off[i+1])` |

Key properties:

- Faces are n-gons stored as contiguous corner ranges (CSR / offsets layout). There is no per-face struct. Face size is `off[i+1] - off[i]` and must be >= 3.
- Edges are explicit and unique (unordered vertex pair). They can be regenerated from faces (`mesh_calc_edges`); loose edges (wire) are allowed.
- **Everything else is a generic named attribute** on one of the domains with a type (bool, int8, int, int2, float, float2, float3, color, quaternion, matrix, string). Conventional names seen in the code: `material_index` (face int), `sharp_edge` (edge bool), `sharp_face` (face bool), `.select_vert/.select_edge/.select_poly`, `.hide_*`, crease and bevel-weight layers (`bevel_weight_edge`, `bevel_weight_vert` are referenced by the bevel modifier), UV maps (corner float2), colour attributes, custom normals. A leading dot means "internal, hidden from UI".
- Attributes that are stored on one domain can be interpolated to another on request (domain adaptation).
- Arrays are **copy-on-write shared** between meshes ("implicit sharing"): copying a mesh that only gets its positions changed shares all topology arrays.
- **Derived data is cached lazily on the mesh** (`MeshRuntime` in `BKE_mesh_types.hh`): bounds, triangulation (`corner_tris` plus a `corner_tri_faces` map back to the owning face), face normals, vertex normals, corner normals, loose-edge and loose-vert bitmaps, vert-to-face / vert-to-corner / edge-to-corner maps, several BVH trees (verts, edges, faces, corner tris, loose elements), material index range. Caches are invalidated by tagging ("positions changed", "topology changed"), not by diffing.
- Shading smoothness is data: `sharp_face` and `sharp_edge` attributes drive which normal domain is needed (all flat -> face normals; any sharp -> corner normals; else vertex normals).

### 1.2 `BMesh`: the editing format (pointer-linked, non-manifold)

Files: `source/blender/bmesh/bmesh_class.hh`, `bmesh/intern/bmesh_structure.cc`, `bmesh_core.cc` (Euler operators), `bmesh_query.cc`, `bmesh_walkers*.cc`, `bmesh_mesh_convert.cc`.

- Four heap-allocated element kinds: vert, edge, loop, face. Each has a header (custom-data block pointer, index, type, flags such as select / hidden / seam / smooth / tag).
- **Disk cycle**: each edge holds, for each of its two verts, prev/next links into a circular list of all edges around that vert. A vert points at one edge. Gives "edges around vertex" without any face information, so wire edges work.
- **Radial cycle**: each edge points at one loop; loops using that edge are linked in a circular list (`radial_next/prev`). Length 0 = wire, 1 = boundary, 2 = manifold, >2 = non-manifold. This is why BMesh handles arbitrary non-manifold input.
- **Loop cycle**: each face holds a circular list of its loops (`next/prev`); each loop references its vert, the edge to the next vert, and its face.
- Low-level edits are Euler operators (split edge + make vert, join edge kill vert, split face, join faces, splice verts, ...) in `bmesh_core.cc`; every higher tool is built from these and so cannot break the cycles.
- Converting `Mesh` <-> `BMesh` is a full rebuild each way (`bmesh_mesh_convert.cc`). Most modifiers that need topology edits round-trip through BMesh; the newer geometry-nodes code path (`source/blender/geometry/intern/*`) operates directly on the SoA mesh and is much faster (extrude, triangulate, merge, split edges, primitives, boolean all have direct implementations there).
- BMesh *operators* (`bmesh/intern/bmesh_opdefines.cc`) are the most agent-relevant idea in the whole codebase: each operator declares **typed input slots and typed output slots**. Inputs are element buffers (`verts`, `edges`, `faces`, `geom`), scalars, enums, matrices, and maps; outputs are named buffers such as `faces.out`, `geom.out`, `geom_inner.out`, `geom_split.out`, `boundary_map.out`, `faces_fail.out`. Operators never read global selection; the selection-driven UI operators in `editors/mesh/` are thin wrappers that convert "selected" into an explicit buffer.

### 1.3 What the Rust tool should adopt

| Decision | Recommendation | Why |
|---|---|---|
| Canonical in-memory mesh | SoA n-gon mesh exactly in the `Mesh` shape: `positions`, `edge_verts`, `corner_vert`, `corner_edge`, `face_offsets`, plus a typed attribute map per domain | Trivially serialisable, hashable, diffable, cache-friendly; maps 1:1 onto OBJ/PLY/glTF; matches what a JSON API wants to return |
| Editing structure | Index-based half-edge-with-radial structure built on demand (arena `Vec`s and `u32` handles, not pointers). Must support radial length != 2 | Blender's lesson is that real input is non-manifold; a strict half-edge mesh that rejects it makes import and repair impossible. Indices instead of pointers suits Rust ownership |
| Do you need BMesh at all for v1? | Not for every op. Follow the geometry-nodes direction: implement primitives, extrude, triangulate, merge-by-distance, edge split, transform, boolean, subdivision directly on SoA. Use the editing structure for bevel, inset, dissolve, collapse decimate, loop cut, bridge | Fewer conversions, simpler determinism |
| Derived caches | Lazy, keyed by a topology generation counter and a position generation counter: tri fan/tessellation with tri->face map, normals (face/vertex/corner), adjacency maps, BVH, bounds | Same idea as `MeshRuntime`; validation and analysis reuse them |
| Element identity | Stable 64-bit element IDs as an attribute per domain, separate from array index, propagated by every op, plus an explicit "provenance" output per op | Blender's indices shift after any topology op and it only has best-effort `CD_ORIGINDEX`. Agents need to refer to "the face I just made" |
| Selections | First-class named sets (stored as bool attributes) and query expressions; ops take a set or a query, never implicit state | Mirrors BMesh operator slots; removes Blender's largest agent hazard |
| Attributes | Generic typed attributes with interpolation rules per op (copy, average, interpolate) | Needed for UVs, material slots, sharp flags, creases surviving operations |
| Precision | f64 for positions internally (Blender uses f32 and compensates with epsilons everywhere, e.g. the `0.00002` ray offset in the thickness analysis) | A headless tool has no GPU-memory pressure; f64 removes a class of tolerance bugs. Export as f32 |

---

## 2. Operator catalogue

Parameter defaults and ranges are **verified** from `editors/mesh/editmesh_*.cc`, `bmesh/intern/bmesh_opdefines.cc`, `makesdna/DNA_modifier_types.h`, `editors/uvedit/uvedit_unwrap_ops.cc` unless marked (recalled). Ranges are given as hard min..max; "soft" means UI slider range. Algorithm notes are my own summaries.

Every op below should, in our tool, take an explicit element set and return explicit output sets (new faces, new edges, side faces, cap faces, failed elements), following the `.out` slot convention.

### 2.1 Primitives

`editors/mesh/editmesh_add.cc`, `bmesh/operators/bmo_primitive.cc`, `geometry/GEO_mesh_primitive_*.hh`.

| Primitive | Parameters (default; range) | Notes |
|---|---|---|
| Plane / Grid | `x_subdivisions` 10 (1..), `y_subdivisions` 10, `size` 2.0 | Grid of quads in XY, normal +Z |
| Cube | `size` 2.0 | 8 verts, 6 quads, outward winding |
| Circle | `vertices` 32 (3..; soft 500), `radius` 1.0, `fill_type` none / n-gon / triangle fan (default none) | |
| Cylinder | `vertices` 32, `radius` 1.0, `depth` 2.0 (0..), `end_fill_type` default n-gon | Geometry-nodes version adds side and fill segment counts |
| Cone | `vertices` 32, `radius1` 1.0, `radius2` 0.0, `depth` 2.0, base fill n-gon | A zero radius collapses that ring to one apex vertex |
| UV sphere | `segments` 32 (3..), `ring_count` 16 (3..), `radius` 1.0 | Tri fans at poles, quads elsewhere |
| Ico sphere | `subdivisions` 2 (1..10; soft 8), `radius` 1.0 | Icosahedron, each tri split 4-way per level, verts pushed to radius. Face count = 20 * 4^(n-1) |
| Quad sphere | `segments` 4 (1..500), `method` (default: equi-angular even-area) | Subdivided cube projected to a sphere; several projection formulas to even out quad area. New relative to older Blender |
| Torus | major/minor radius 1.0 / 0.25, major/minor segments 48 / 12 (implemented in Python, `scripts/startup/bl_operators/add_mesh_torus.py`) | |
| Monkey | none | Test asset. We should ship an equivalent non-trivial test mesh |

All BMesh primitives accept a `matrix` and a `calc_uvs` flag. Recommendation: every primitive takes `transform`, generates UVs by default, and returns named face groups (`top`, `bottom`, `side`) so agents can address parts without picking.

### 2.2 Extrude family

`bmesh/operators/bmo_extrude.cc`, `geometry/intern/` (extrude mesh), `nodes/geometry/nodes/node_geo_extrude_mesh.cc`.

| Op | Parameters | Algorithm idea |
|---|---|---|
| Extrude face region | `geom`, `use_keep_orig` false, `use_normal_flip` false, `use_normal_from_adjacent` false, `use_dissolve_ortho_edges` false; then a translate | Duplicate the selected faces; find boundary edges of the region (edges with exactly one selected face); build a quad side wall per boundary edge between old and new copies; delete the original interior faces unless kept. Geometry is created in place; the move is a separate transform |
| Extrude individual faces | `faces` | Each face duplicated separately and walled all round |
| Extrude edges only | `edges`, `use_normal_flip` | New edge per input edge, quad between; winding chosen from adjacent face when present |
| Extrude verts | `verts` | New vert + connecting wire edge |
| Geometry-nodes extrude | `mode` vertices / edges / faces, `offset` vector field (default along normal), `offset_scale` 1.0, `individual` bool; outputs `top` and `side` selections | The right shape for our API: one op, mode enum, returns top and side sets |

Pitfall to avoid: Blender's region extrude with zero offset leaves coincident duplicate geometry (a classic source of "doubles"). Our extrude should take the offset as a required parameter and refuse zero unless `allow_degenerate`.

### 2.3 Inset

`bmesh/operators/bmo_inset.cc`, `editors/mesh/editmesh_inset.cc`.

Parameters: `thickness` 0.0 (0..1e12), `depth` 0.0 (-1e12..1e12), `use_boundary` true, `use_even_offset` true, `use_relative_offset` false, `use_edge_rail` false, `use_outset` false, `use_individual` false, `use_interpolate` true.

Idea: for a region, split the boundary edges so the region gets an inner copy of its outline, then slide each inner vertex along the bisector of its two neighbouring boundary edges, in the face plane. "Even" divides by the sine of the half-angle so the visual border width is constant; "relative" scales by adjacent edge length; "edge rail" slides along existing interior edges instead of the bisector. `depth` then moves the inner region along normals. Individual mode shrinks each face toward its own centre and builds a quad ring.

### 2.4 Bevel

`bmesh/tools/bmesh_bevel.cc` (very large), `editors/mesh/editmesh_bevel.cc`, `modifiers/intern/MOD_bevel.cc`, `geometry/GEO_mesh_bevel.hh`.

Parameters:

| Name | Default | Range / items |
|---|---|---|
| `offset` (modifier `value`) | 0.1 (modifier) | >= 0 |
| `offset_type` | OFFSET | OFFSET (distance new edge moves along face), WIDTH (width of new face), DEPTH (perpendicular depth from old edge), PERCENT (of adjacent edge length), ABSOLUTE (absolute distance along adjacent edges) |
| `segments` | 1 | 1..1000 (recalled upper bound) |
| `profile` | 0.5 | 0.15..1.0 hard min (constant `PROFILE_HARD_MIN`); 0.5 = circular arc, 1.0 = square, <0.5 concave |
| `affect` | EDGES | EDGES, VERTICES |
| `clamp_overlap` | false (operator); modifier has a flag | Limit offset so bevels do not cross |
| `loop_slide` | true | Prefer sliding along unbevelled edges over keeping widths even |
| `mark_seam`, `mark_sharp` | false | |
| `material` | -1 | -1 = inherit from adjacent face |
| `harden_normals` | false | |
| `face_strength_mode` | NONE | NONE, NEW, AFFECTED, ALL |
| `miter_outer` | SHARP | SHARP, PATCH, ARC |
| `miter_inner` | SHARP | SHARP, ARC |
| `spread` | 0.1 | >= 0 (for arc/patch miters) |
| `vmesh_method` | ADJ (grid fill) | ADJ, CUTOFF |
| Modifier only: `lim_flags` | ANGLE | NONE, ANGLE (`bevel_angle` 30 deg), WEIGHT, VGROUP |

Idea: for each vertex touched by bevelled edges, order the incident edges around the vertex and compute "boundary vertices" by offsetting each bevelled edge sideways in its two faces and intersecting the offset lines of neighbouring edges. Between consecutive boundary verts, place a profile curve (superellipse parameterised by `profile`) with `segments` samples. Along each bevelled edge, connect matching profile samples at the two ends into quad strips. At each vertex, fill the hole between the profiles with a small "vertex mesh": a grid pattern derived by subdividing a cube-corner-like patch (ADJ), or a simple cut-off face (CUTOFF). Widths at the two ends of an edge may conflict; an adjustment pass solves a small least-squares problem to make them consistent. Clamp-overlap computes a per-edge maximum offset from adjacent geometry.

Decision note: full bevel is the single largest algorithm in BMesh. For v1 implement: edge bevel with `offset`, `segments`, `profile`, `clamp_overlap`, OFFSET/WIDTH types, sharp miters only, grid-fill corner for the 3-edge case and polygon cap otherwise. Vertex-only bevel and miters can wait.

### 2.5 Subdivision

Files: `modifiers/intern/MOD_subsurf.cc`, `blenkernel/intern/subdiv_*.cc` (OpenSubdiv wrapper), `bmesh/operators/bmo_subdivide.cc`, `nodes/geometry/nodes/node_geo_subdivision_surface.cc`, `node_geo_mesh_subdivide.cc`.

Catmull-Clark surface (modifier): `levels` 1 (0..11 recalled; soft 6), `render_levels` 2, `subdivision_type` Catmull-Clark or Simple, `quality` 3, `uv_smooth` default "keep boundaries", `boundary_smooth` default ALL (other option keeps corners), `use_crease` true, `use_limit_surface` flag, per-edge and per-vertex crease attributes.

Idea: per level, add a face point (average of face verts), an edge point (average of the edge's two verts and its two adjacent face points; midpoint on boundaries), and move each original vertex to a weighted mix of the average adjacent face points, average adjacent edge midpoints and itself (weights depend on valence). Every n-gon becomes n quads. Creases blend between smooth and sharp rules. Boundary edges use the cubic B-spline curve rule. Blender delegates to OpenSubdiv; implementing the plain rules with sharp creases in Rust is about 500 lines and exact enough.

Simple subdivide edit op (`MESH_OT_subdivide`): `number_cuts` 1 (1..100; soft 10), `smoothness` 0.0 (0..1000), `ngon` true, `quadcorner` enum (inner vert / path / straight cut / fan), `fractal` 0.0, `fractal_along_normal` 0.0, `seed` 0. Idea: split each selected edge into `cuts+1` parts, then fill each face according to a pattern table keyed by how many of its edges were split (one edge, two adjacent, two opposite, three, all four -> grid), falling back to n-gons or connecting cuts.

Un-subdivide: `iterations` 2 (1..1000). Idea: pick a starting vertex, flood through the quad grid marking alternate vertices on a checkerboard, dissolve the unmarked ones. Only meaningful on quad-grid topology.

### 2.6 Loop cut / edge ring subdivide

`editors/mesh/editmesh_loopcut.cc`, `bmesh/operators/bmo_subdivide_edgering.cc`, `bmesh/intern/bmesh_walkers_impl.cc`.

Loop cut: `number_cuts` 1 (1..1,000,000; soft 100), `smoothness` 0.0 (-1000..1000), `falloff`, plus `object_index` and `edge_index` (the UI passes the picked edge **by index**, which is a concrete precedent for index-addressed ops), followed by an edge slide.

Idea: from the seed edge, walk the "edge ring": cross each quad to the opposite edge, repeatedly, in both directions, stopping at non-quads or boundaries or when returning to the start. Subdivide every ring edge at the same parametric positions and connect the new verts across each quad.

Edge-ring subdivide: `number_cuts` 10, `interpolation` path (default) / linear / surface, `smoothness` 1.0, `profile_shape_factor` 0.0.

Our API: `loop_cut(edge, cuts, positions?: [f64])` returning the new edge loops; report how many faces were crossed and why the walk stopped (boundary, triangle, n-gon, closed).

### 2.7 Bridge edge loops

`bmesh/operators/bmo_bridge.cc`. Parameters: `use_pairs` false, `use_cyclic` false, `use_merge` false, `merge_factor` 0.5 (0..1), `twist_offset` 0 (-1000..1000), `number_cuts` 0, `interpolation`, `smoothness` 1.0, `profile_shape_factor`.

Idea: turn the selected edges into ordered loops; for two loops, orient them consistently (compare loop normals), pick the rotational offset minimising total connection length (then add `twist_offset`), and build quads between corresponding verts. When vertex counts differ, distribute triangles along the strip. Optional subdivision of the bridge with interpolation.

### 2.8 Fill, grid fill, fill holes, edge-net fill

`bmo_fill_edgeloop.cc`, `bmo_fill_grid.cc`, `bmo_fill_holes.cc`, `bmo_edgenet.cc`, `bmesh/tools/bmesh_edgenet.cc`, `blenlib/intern/polyfill_2d.cc`, `polyfill_2d_beautify.cc`.

| Op | Parameters | Idea |
|---|---|---|
| Fill (triangle fill) | `use_beauty` true | Project the boundary to its best-fit plane, ear-clip/scanline triangulate, then "beautify" by flipping edges to improve triangle shape |
| Make face / edge-net fill | none | Find closed cycles in the selected edge graph and create an n-gon for each |
| Grid fill | `span` 1 (1..1000), `offset` 0, `use_interp_simple` false | Needs a closed loop (or two open rails). Split it into four sides using `span` and `offset`; interpolate interior points as a bilinear/Coons-style blend of the four boundary curves; emit quads |
| Fill holes | `sides` 4 (0 = unlimited) | Find boundary loops, fill each whose edge count <= `sides` with an n-gon |
| Beautify fill | `angle_limit` 180 deg | Edge flipping on triangle pairs within the angle limit |

For repair workflows an agent mostly needs: `fill_holes(max_sides, method: ngon|fan|triangulate)` with a report of holes found, filled, and skipped.

### 2.9 Merge by distance / weld / merge

`bmo_removedoubles.cc`, `geometry/intern/mesh_merge_verts.cc`, `modifiers/intern/MOD_weld.cc`, `nodes/geometry/nodes/node_geo_merge_by_distance.cc`.

- Edit op `remove_doubles`: `threshold` 1e-4 (min 1e-6; max 50 recalled), `use_centroid` true (merge to the cluster centroid instead of one member), `use_unselected` false (also snap selected verts onto unselected ones), `use_sharp_edge_from_normals` false.
- Weld modifier: `merge_dist` 0.001, `mode` ALL or CONNECTED (only merge verts joined by an edge), `loose_edges` flag, optional vertex-group filter.
- Other merge modes (`MESH_OT_merge`): at centre, at cursor, at first, at last, collapse (each connected selected island to its own centre); option `uvs`.
- Collapse edges, `pointmerge` (to a coordinate), `weld_verts` (explicit target map with `use_centroid`, `average_vert_data`) are the low-level ops underneath.

Idea (verified it uses a KD-tree, `BLI_kdtree_new.hh`): build a KD-tree of candidate positions, range-query each vertex at the threshold, cluster matches (sorted for determinism), produce a vertex->target map, then run the generic weld: rewrite face corners through the map, drop consecutive duplicate corners, delete faces with fewer than 3 distinct verts, drop collapsed edges, and remove faces that became duplicates. Note the clustering is order-dependent for chains of near verts (A near B near C); document the rule (lowest index wins) to stay deterministic.

Report to return: verts merged, edges removed, faces removed as degenerate, faces removed as duplicate.

### 2.10 Dissolve and delete

`bmo_dissolve.cc`, `bmesh/tools/bmesh_decimate_dissolve.cc`, `editmesh_tools.cc`.

| Op | Parameters | Idea |
|---|---|---|
| Dissolve verts | `use_face_split` false, `use_boundary_tear` false | Remove the vert and merge its surrounding faces into one; a 2-valent vert joins its two edges |
| Dissolve edges | `use_verts` true, `use_face_split` false, `angle_threshold` 180 deg, `use_preserve_quads` (new) | Join the two faces on each edge; then optionally remove leftover 2-valent verts whose angle is under the threshold |
| Dissolve faces | `use_verts` false | Merge each connected selected region into one n-gon |
| Limited dissolve | `angle_limit` 5 deg (0..180), `use_dissolve_boundaries` false, `delimit` flags default NORMAL (others: MATERIAL, SEAM, SHARP, UV) | Sort edges by dihedral angle; join face pairs whose normals differ less than the limit and which are not delimited; then dissolve collinear 2-valent verts. Greedy, cheapest first (heap) |
| Dissolve degenerate | `threshold` 1e-4 (1e-6..) | Collapse edges shorter than threshold and remove zero-area faces |
| Delete | `type`: verts / edges / faces / only edges and faces / only faces | Differ in what dependents are removed |
| Delete loose | `use_verts` true, `use_edges` true, `use_faces` false | Remove elements not connected to any face (faces: not connected to other faces) |
| Delete edge loop | `use_face_split` true | Dissolve a loop keeping the surface |

BMesh also has an internal delete-context enum (`geom` + `context`) distinguishing verts, edges, faces-only, edges+faces, faces-keep-boundary, tagged-only. Copy that enum; ambiguity about what "delete face" removes is a real source of agent errors.

### 2.11 Triangulate, tris-to-quads, poke

`bmo_triangulate.cc`, `bmesh/intern/bmesh_polygon.cc`, `bmo_join_triangles.cc`, `geometry/GEO_mesh_triangulate.hh`, `MOD_triangulate.cc`, `bmo_poke.cc`.

- Triangulate: `quad_method` BEAUTY (operator default; modifier default SHORTEST_DIAGONAL), others FIXED (split on corners 0-2), FIXED_ALTERNATE (1-3), SHORTEST_DIAGONAL, LONGEST_DIAGONAL; `ngon_method` BEAUTY (default) or EARCLIP; modifier `min_vertices` 4 (only faces with at least this many corners). Idea: quads are split along the chosen diagonal (BEAUTY picks the split giving better triangle shape, and avoids a concave fold); n-gons are projected to their normal plane, ear-clipped, and with BEAUTY post-processed by edge flips. Outputs include a `face_map` from new tris to source faces. Always keep that tri->face map.
- Tris to quads: `face_threshold` 40 deg, `shape_threshold` 40 deg, `topology_influence` 0.0 (0..2), compare flags `uvs`, `vcols`, `seam`, `sharp`, `materials` all false, `deselect_joined`, `merge_limit`. Idea: for every edge between two triangles compute a cost for the quad that would result (non-planarity from the angle between the two tri normals, and how far the quad's corners are from 90 degrees); reject over-threshold or delimited pairs; greedily join in ascending cost so each triangle is used once. Newer versions add a topology term that rewards joins which continue a regular quad grid.
- Poke: `offset` 0.0, `use_relative_offset`, `center_mode` weighted-median (default) / median / bounds. Fan each face around a new centre vertex.

### 2.12 Decimate

`bmesh/tools/bmesh_decimate_collapse.cc`, `bmesh_decimate_dissolve.cc`, `bmesh_decimate_unsubdivide.cc`, `MOD_decimate.cc`.

Modifier: `mode` COLLAPSE (default) / UNSUBDIV / DISSOLVE (planar); `ratio` 1.0 (0..1); `iterations` 0 (unsubdiv); `angle_limit` 5 deg (planar), `delimit` flags; `use_collapse_triangulate`, `use_symmetry` + `symmetry_axis`, vertex-group weighting with `vertex_group_factor` 1.0; reports resulting `face_count`.

Collapse idea: quadric error metrics. Accumulate per-vertex a quadric from the planes of adjacent triangles; add strongly weighted (the code uses a boundary weight constant of 100) perpendicular constraint planes along boundary edges so open borders hold their shape. For every edge compute the position minimising the summed quadric (falling back to the midpoint when the system is ill-conditioned) and its cost; keep edges in a min-heap; repeatedly collapse the cheapest edge, rejecting collapses that would flip a neighbouring face normal or create non-manifold topology, update neighbours' costs; stop at the target face count. Works on triangles (quads are triangulated first and optionally re-joined after). There is a topology fallback cost for flat regions where the quadric cost is numerically zero, so flat areas still reduce evenly.

Recommendation: expose `target` as one of `ratio`, `face_count`, or `max_error` (Blender lacks an error-bounded mode, and agents benefit from "simplify until deviation exceeds X mm").

### 2.13 Solidify

`MOD_solidify.cc`, `MOD_solidify_extrude.cc`, `MOD_solidify_nonmanifold.cc`, edit op `MESH_OT_solidify` (`thickness` 0.01).

Modifier parameters: `thickness` 0.01, `offset` -1.0 (range -1..1; -1 = grow inward, +1 outward, 0 centred), `thickness_clamp` 0.0 (0..100), `mode` SIMPLE (extrude) default or COMPLEX (non-manifold), `use_rim` true, `use_rim_only`, `use_even_offset`, `use_quality_normals`, `use_flip_normals`, `material_offset` 0, `material_offset_rim` 0, crease inner/outer/rim 0.0, `bevel_convex` 0.0, vertex-group thickness factor; complex mode: `nonmanifold_thickness_mode` FIXED / EVEN / CONSTRAINTS (default), `nonmanifold_boundary_mode` NONE (default) / ROUND / FLAT, `nonmanifold_merge_threshold` 1e-4.

Simple idea: duplicate all faces with flipped winding, offset each vertex along its vertex normal by thickness split according to `offset`, and stitch quads along boundary edges (the rim). "Even thickness" scales each vertex offset by a factor derived from the angles of adjacent faces so wall thickness perpendicular to faces stays constant at sharp corners. Clamp limits offset by a fraction of the shortest adjacent edge to avoid self-intersection.

Complex idea: handles edges with 3+ faces by grouping faces around each vertex into separate shells and solving per vertex for a position satisfying the plane-offset constraints of its face group.

### 2.14 Mirror, symmetrize, bisect

`MOD_mirror.cc`, `blenkernel/intern/mesh_mirror.cc`, `bmo_mirror.cc`, `bmo_symmetrize.cc`, `bmo_bisect_plane.cc`, `bmesh/tools/bmesh_bisect_plane.cc`.

- Mirror modifier: `use_axis` (X true, Y, Z false), `use_bisect_axis`, `use_bisect_flip_axis`, `use_clip` (stop verts crossing the plane), `use_mirror_merge` true, `merge_threshold` 0.001, `bisect_threshold` 0.001, `mirror_object` (plane from another object's transform), UV mirror flags and offsets. Idea: optionally cut by the plane and discard one side; copy all elements reflected, reversing face winding; weld verts lying within the threshold of the plane.
- Symmetrize: `direction` (e.g. -X to +X, default negative X), `threshold` 1e-4. Bisect, delete one half, mirror, weld.
- Bisect plane: `plane_co`, `plane_no`, `dist` (snap tolerance), `use_snap_center`, `clear_inner`, `clear_outer`; UI adds `use_fill`. Idea: classify verts by signed distance; split crossing edges at the intersection; split faces between new verts; optionally delete a side and cap the cut with a fill.

### 2.15 Array

`MOD_array.cc`. Parameters: `fit_type` FIXED_COUNT (default) / FIT_LENGTH / FIT_CURVE, `count` 2 (1..), `use_relative_offset` true with `relative_offset_displace` (1,0,0) in bounding-box units, `use_constant_offset` false with `constant_offset_displace` (1,0,0), `use_object_offset` + `offset_object`, `use_merge_vertices` false, `merge_threshold` 0.01, `use_merge_vertices_cap` (first-last merge), `start_cap`, `end_cap` objects, UV offsets.

Idea: compose one offset matrix from the enabled offset kinds (relative uses the mesh bounding box size), apply its powers to copies, concatenate, optionally weld between consecutive copies only (and first-last).

### 2.16 Boolean

Files: `geometry/GEO_mesh_boolean.hh`, `geometry/intern/mesh_boolean.cc`, `mesh_boolean_manifold.cc`, `blenlib/intern/mesh_boolean.cc`, `mesh_intersect.cc`, `delaunay_2d.cc`, `bmesh/tools/bmesh_intersect.cc`, `bmesh_boolean.cc`, `MOD_boolean.cc`, `editors/mesh/editmesh_intersect.cc`.

Operations: Intersect, Union, Difference (modifier default: Difference). Operand: one object or a collection. Three solvers:

| Solver | How it works (high level) | Strengths / weaknesses |
|---|---|---|
| **Exact** ("Mesh Arrangements", default in modifier and edit op) | Triangulate everything; compute all triangle-triangle intersections in **exact rational arithmetic** (GMP); re-triangulate each cut triangle with a constrained Delaunay triangulation (`delaunay_2d.cc`); merge coplanar/duplicate pieces; partition the triangle soup into *patches* (connected along manifold edges) and *cells* (volumes bounded by patches); compute a winding number per cell per operand by propagating across patches from the outside "ambient" cell; keep the patches whose two sides differ under the boolean function; finally dissolve the extra triangulation edges to recover n-gons. Flags: `use_self` (self-intersections), `use_hole_tolerant` (uses ray-cast/generalised winding for non-watertight operands) | Handles coplanar and overlapping faces correctly; slowest |
| **Float** (legacy "Fast", BMesh based) | BVH-find intersecting triangle pairs, compute intersection segments in floating point, cut faces along them (edge-net face split), then classify each resulting face region as inside/outside the other mesh by ray casting from a face centre; `double_threshold` 1e-6 merges near verts first | Fast; fails on coplanar faces and near-degenerate input |
| **Manifold** (newer; wraps the Manifold library) | Requires each operand to be a closed 2-manifold; uses that library's guaranteed-manifold-output boolean with symbolic perturbation | Fast and robust on valid solids; **returns an explicit error for non-manifold input** |

Design lessons verified in `GEO_mesh_boolean.hh`:

- There is a structured **error type**: `NoError`, `NonManifold` (with the indices of the offending input meshes), `ResultTooBig`, `SolverNotAvailable`, `UnknownError`. Good model; copy it.
- Callers pass **assumption flags** (`no_self_intersections`, `no_nested_components`, `watertight`) so the solver can skip expensive work. For us: compute these from the validation cache rather than trusting the caller.
- The op can output the list of **edges created by the intersection** (`r_intersecting_edges`). Returning the seam edge set is very useful for follow-up ops (bevel the cut).
- Material handling mode: index-based vs transfer.

Rust recommendation: do not write an exact-arithmetic arrangement solver first. Use a Manifold-style solver (there are Rust ports/bindings; Manifold itself is Apache-2.0) as the default with a mandatory pre-check (closed, manifold, consistently oriented, no self-intersection) and a clear error; add a tolerant fallback (generalised winding number classification) for non-watertight operands later.

### 2.17 Remesh (voxel, blocks/smooth/sharp, quad)

`MOD_remesh.cc` (dual contouring via `intern/dualcon`), `blenkernel/intern/mesh_remesh_voxel.cc` (OpenVDB and QuadriFlow), `editors/object/object_remesh.cc`.

- Modifier `mode`: VOXEL (default), BLOCKS, SMOOTH, SHARP. Voxel: `voxel_size` 0.1 (>0), `adaptivity` 0.0 (0..1), `use_smooth_shade`. Octree modes: `octree_depth` 4 (1..24 recalled), `scale` 0.9, `sharpness` 1.0 (SHARP), `use_remove_disconnected` true with `threshold` 1.0.
- Voxel idea: rasterise the surface into a narrow-band signed distance volume at `voxel_size`, then extract the zero level set as a quad-dominant mesh (dual marching cubes style); `adaptivity` merges voxels in flat regions giving larger faces/triangles. Output is always closed and manifold wherever the input encloses volume: this is the **universal repair hammer** (fixes self-intersection, non-manifold, internal faces) at the cost of sharp detail.
- Octree modes: build an octree of sign changes; BLOCKS emits axis-aligned cubes; SMOOTH places one vertex per cell at the mass point of edge crossings; SHARP uses dual contouring with Hermite data (QEF minimisation) to preserve sharp features.
- Quad remesh (QuadriFlow, object op): `target_faces` 4000, or by ratio / edge length; `use_preserve_sharp`, `use_preserve_boundary`, `use_mesh_symmetry`, `use_mesh_curvature`, `seed`. Field-aligned quad meshing; requires a manifold input.

### 2.18 Smooth

`bmo_smooth_laplacian.cc`, `MOD_laplaciansmooth.cc`, `MOD_smooth.cc`, `MOD_correctivesmooth.cc`.

- Simple vertex smooth: `factor` 0.0 op / 0.5 modifier (-10..10), `repeat` 1 (1..1000), per-axis toggles. Each vert moves toward the average of its edge-connected neighbours.
- Laplacian smooth: op `lambda_factor` 1.0, `lambda_border` 5e-5, `repeat` 1, `preserve_volume` true, per-axis; modifier `lambda` 0.01, `lambda_border` 0.01, `use_normalized` true, `use_volume_preserve` true. Idea: build the cotangent-weight Laplacian matrix; solve the implicit system (I - lambda * L) x' = x per iteration (sparse linear solve) so large steps stay stable; boundary verts use a separate curve Laplacian with their own factor; after each step rescale about the centroid to restore the original volume. Negative lambda enhances detail.
- BMesh `smooth_vert` also has mirror clipping (`mirror_clip_*`, `clip_dist`) so verts on a symmetry plane stay on it.

### 2.19 Normals

`bmo_normals.cc`, `blenkernel/intern/mesh_normals.cc`, `editmesh_tools.cc` (`normals_make_consistent`, `flip_normals`), `MOD_weighted_normal.cc`, `editmesh_set_sharpness_by_angle.cc`.

Recalculate outside (`inside` false) — verified from `bmo_normals.cc`:

1. Split the selected faces into groups connected through **manifold edges only** (an edge with exactly two faces); non-manifold edges are walls between groups.
2. For each group, compute an area-weighted centre.
3. Find a seed face whose orientation can be decided reliably: take the **vertex farthest from the centre**, and among the face corners at that vertex pick the outermost one (compared by distance, then by how much the corner's edges point away from the centre, then by the corner normal's alignment). The source explains why a plain "face normal dot direction-from-centre" test fails: a thin spike can legitimately point back at the centre. The farthest-vertex rule is immune to that. If that corner's normal points toward the centre, the seed is flagged for flipping.
4. Flood-fill from the seed across manifold edges: two neighbours are consistent when they traverse their shared edge in opposite directions; otherwise the neighbour is marked to flip.
5. Apply flips (reverse corner order; `flip_multires` fixes displacement data).

This gives per-component "outside", it does not know about nested shells (an inner cavity shell will be oriented outward too). For print-correctness add: after per-component orientation, ray-parity test each component against the others to detect cavities and flip them, and expose signed volume per component as the check.

Vertex normals are **angle-weighted** averages of adjacent face normals (verified in `mesh_normals.cc`); corner ("split") normals fan around each vertex and are split at edges marked sharp or whose faces differ by more than a `split_angle`. Shade smooth/flat/auto-smooth-by-angle are just writes to `sharp_face`/`sharp_edge`.

### 2.20 Convex hull

`bmo_hull.cc` (uses Bullet's hull code), `node_geo_convex_hull.cc`. Op parameters: `delete_unused` true, `use_existing_faces` true, `make_holes` false, `join_triangles` true (+ the tris-to-quads thresholds). Outputs: `geom.out`, `geom_interior.out`, `geom_unused.out`, `geom_holes.out`. Idea: quickhull on the input points producing triangles, then reuse input faces that already lie on the hull, and optionally merge coplanar triangles. In Rust: quickhull with exact orientation predicates.

### 2.21 Spin and screw

`bmo_dupe.cc` (spin op), `editmesh_extrude_spin.cc`, `editmesh_extrude_screw.cc`, `MOD_screw.cc`.

- Spin (lathe): `steps` 12 (0..1,000,000), `angle` 90 deg, `center`, `axis`, `use_auto_merge` true, `use_normal_flip` false, `dupli` false. Low-level slots: `cent`, `axis`, `dvec` (per-step translation, which is how screw is built), `angle`, `steps`, `use_merge`, `use_duplicate`.
- Screw op: `steps` 9 (1..100000), `turns` 1, `center`, `axis`; needs an open profile whose end points define the pitch.
- Screw modifier: `angle` 360 deg, `steps` 16, `render_steps` 16, `iterations` 1, `screw_offset` 0.0, `axis` Z, `use_merge_vertices` false with `merge_threshold` 0.01, `use_normal_calculate`, `use_normal_flip`, `use_smooth_shade` true, `use_object_screw_offset`, `use_stretch_u/v`.

Idea: repeatedly extrude the profile, each step rotated by angle/steps about the axis (plus `dvec` translation per step for a helix); if the sweep is a full turn, weld the last ring to the first; verts on the axis are merged into poles.

### 2.22 Displace, shrinkwrap, cast, simple deform

- Displace (`MOD_displace.cc`): `strength` 1.0, `mid_level` 0.5, `direction` NORMAL (default) / X / Y / Z / CUSTOM_NORMAL / RGB_TO_XYZ, `space` LOCAL / GLOBAL, texture + coordinate mode (LOCAL / GLOBAL / OBJECT / UV), vertex group. Per vertex: `pos += dir * (tex_value - mid_level) * strength`. For us: displacement source = procedural noise (seeded), image via UV, or an expression over position.
- Shrinkwrap (`MOD_shrinkwrap.cc`, `blenkernel/intern/shrinkwrap.cc`): `wrap_method` NEAREST_SURFACEPOINT (default) / PROJECT / NEAREST_VERTEX / TARGET_NORMAL_PROJECT; `wrap_mode` ON_SURFACE / INSIDE / OUTSIDE / OUTSIDE_SURFACE / ABOVE_SURFACE; `offset` 0.0; project: axis flags, `use_positive_direction` true, `use_negative_direction`, `project_limit` 0.0, `cull_face` OFF / FRONT / BACK, `auxiliary_target`, `subsurf_levels`. Idea: for each vertex, a BVH nearest-point query or ray cast against the target, then move there (keeping `offset` along the hit normal).
- Edit-mode "to sphere" / cast, bend, twist, taper (`MOD_simpledeform.cc`, `MOD_cast.cc`) are cheap, pure position functions and very agent-friendly: add `bend`, `twist`, `taper`, `stretch` with `axis`, `angle|factor`, `limits`.

### 2.23 Edge split, split, rip, separate, join

- Edge split modifier (`MOD_edgesplit.cc`, `geometry/GEO_mesh_split_edges.hh`): `split_angle` 30 deg, `use_edge_angle` true, `use_edge_sharp` true. Idea: for each selected edge, duplicate verts so the two sides no longer share the edge; a vertex is split into one copy per fan of faces separated by split edges.
- `MESH_OT_edge_split` `type` edge or vert; `split` (detach selected faces); `separate` by `type` SELECTED / MATERIAL / LOOSE (connected components into separate objects); object join.
- Our equivalents: `split_edges(set|angle)`, `separate(by: components|material|set)` returning new object ids, `join(objects)`.

### 2.24 Other useful ops (short list)

| Op | Parameters | Use |
|---|---|---|
| Wireframe | `thickness` 0.01 op / 0.02 modifier, `offset` 0.01, `use_replace` true, `use_boundary` true, `use_even_offset` true, `use_relative_offset` false, `use_crease` false | Struts along edges |
| Planar faces | `factor` 1.0, `repeat` 1 | Iteratively flatten non-planar n-gons |
| Connect verts / vert path | none | Split faces between verts |
| Split concave faces, split non-planar faces (`angle_limit` 5 deg) | | Cleanup for exporters that need convex planar polys |
| Rotate edge | `use_ccw` | Flip a quad diagonal / tri pair edge |
| Offset edge loops | `use_cap_endpoint` | Add parallel support loops |
| Transform ops | `translate`, `rotate`, `scale`, `transform` with `matrix`, `space`, explicit `verts` | Explicit pivot as a parameter |
| Flip faces, reverse winding | | |
| Scale elements (geometry nodes) | uniform or single-axis scale of each face/edge about its own centre | |
| Dual mesh (geometry nodes) | `keep_boundaries` | Voronoi-like dual |
| Sort elements | by axis, material, random with `seed`, reverse | Useful for deterministic output ordering |
| Select similar (`editmesh_select_similar.cc`) | criteria: vert normal / face count / groups / edge count / crease; edge length / direction / face count / face angle / crease / bevel / seam / sharp; face material / area / sides / perimeter / normal / coplanar / smooth; `compare` equal/greater/less, `threshold` | These are exactly the predicates our selection query language needs |
| Select by trait (non-manifold, loose, interior faces, face sides, ungrouped, sharp edges, boundary loop, linked, linked flat faces, shortest path, more/less, checker deselect, random with seed) in `editmesh_select.cc` | | Same: predicates |

### 2.25 UV unwrap basics

`editors/uvedit/uvedit_unwrap_ops.cc`, `geometry/intern/uv_parametrizer.cc`, `uv_pack.cc`, `intern/slim`.

| Op | Parameters | Idea |
|---|---|---|
| Smart UV project | `angle_limit` 66 deg (0..89), `island_margin` 0.0 (0..1), `area_weight` 0.0, `margin_method`, `rotate_method`, `correct_aspect` true, `scale_to_bounds` false | Sort faces by area; take the largest unassigned face normal as a projection direction, gather all faces whose normals are within the angle limit, average their (optionally area-weighted) normals into a direction, repeat until all faces are assigned; project each group orthographically onto the plane of its direction; split into connected islands; pack |
| Cube project | `cube_size` 1.0, `correct_aspect`, `clip_to_bounds`, `scale_to_bounds` | Per face choose the dominant axis of its normal and project along it |
| Cylinder / sphere project | `direction`, `align`, `pole` pinch/fan, `seam`, `radius` 1.0 | Cylindrical / spherical mapping about an axis with seam correction |
| Unwrap | `method` angle-based (ABF) / conformal (LSCM) / minimum-stretch (SLIM), `fill_holes`, `correct_aspect`, `margin` 0.001, `iterations` (SLIM), `no_flip`, `use_weights` | Cut along seam edges into charts; solve a sparse least-squares conformal map per chart with two pinned verts (LSCM) or angle-optimisation (ABF); SLIM minimises a distortion energy iteratively without flips |
| Pack islands | `rotate` true, `scale` true, `margin` 0.001, `shape_method` concave (default) / convex / bounding box, `merge_overlap` false, pin handling | Sort islands by size and place them with a skyline/bottom-left packer, optionally with rotation |
| Average islands scale, minimise stretch | | Normalise texel density |

For v1: cube project + smart project + box packing is enough for textured previews and glTF export. Report UV metrics: island count, coverage %, overlap flag, flipped-face count, min/max texel density.

---

## 3. Modifier stack and evaluation

Files: `makesdna/DNA_modifier_types.h`, `blenkernel/BKE_modifier.hh`, `blenkernel/intern/modifier.cc`, `blenkernel/intern/mesh_data_update.cc`, `modifiers/intern/MOD_*.cc`, `modifiers/intern/MOD_nodes.cc`, `depsgraph/`, `editors/object/object_modifier.cc`.

### 3.1 How Blender does it

- An object owns an **ordered list of modifier records**. Each record = common header (type, name unique within the object, mode flags, a persistent uid, an error string) + a plain parameter struct (section 2 lists many; defaults are in the struct definitions). Parameters are plain data: numbers, enums, flag bitfields, attribute/vertex-group names, and **references to other objects** (boolean operand, mirror object, shrinkwrap target, array caps, curve).
- The original mesh is never modified. Evaluation (`mesh_data_update.cc`) copies (cheaply, thanks to shared arrays) the base mesh and pipes it through each enabled modifier in order, producing an evaluated mesh that lives on the "evaluated" copy of the object.
- Modifier types are classified (verified in `BKE_modifier.hh`): `OnlyDeform` (changes positions only, same topology), `Constructive` (adds geometry), `Nonconstructive` (adds and removes), `DeformOrConstruct`, `NonGeometrical`. Deform-only modifiers get a fast path that passes only a position array. Type flags also say what input they accept, whether they support edit-mode mapping, and whether they require original data.
- Each record has mode flags for visibility in viewport / render / edit mode (`Realtime`, `Render`, `Editmode`, `OnCage`), so one object evaluates to different meshes in different contexts. Subdivision even has separate `levels` and `render_levels`. Exporters take an `evaluation_mode` parameter (viewport vs render) plus `apply_modifiers`.
- Each modifier type provides callbacks: init defaults, copy, modify geometry, "is disabled" (e.g. boolean with no operand), required attribute mask, **dependency registration** (which other objects' transforms/geometry it reads), and foreach-ID.
- **Depsgraph** (only the idea): a DAG of evaluation nodes (per object: transform, geometry, etc.) with edges from modifier dependencies and parenting. Edits tag nodes dirty; evaluation re-runs only dirty nodes in topological order, in parallel. Evaluated data lives on copy-on-evaluate duplicates of the originals, so original data is never polluted by evaluation.
- **Apply** (`object_modifier.cc`): evaluate the stack up to and including that modifier, replace the object's base mesh with the result, delete the record. Constraints visible in the code: applying a non-first modifier warns that the result may differ from the viewed result (later modifiers now run on different input); cannot apply to mesh data shared by several objects unless made single-user; cannot apply in edit mode; shape keys block constructive modifiers. Apply is destructive and one-way.
- A modifier failure sets a per-modifier error string and usually **passes the input through unchanged**. That is a silent failure from a script's point of view.
- **Geometry Nodes** (`MOD_nodes.cc`, `nodes/geometry/`, `geometry/`) generalises the stack into a DAG of pure functions on immutable geometry values. Notable concepts: *fields* (per-element expressions evaluated lazily in the context of a node, e.g. "position.z > 0" as a selection), *anonymous attributes* (a node outputs a boolean attribute marking, say, the top faces of an extrusion, which lives only as long as something consumes it), instances with explicit "realize", named-attribute read/write, and a node-group interface that exposes typed parameters to the modifier panel.

### 3.2 Recommended design: declarative, replayable op log

1. **One concept, not three.** Blender has destructive edit operators, a linear modifier stack, and a node DAG. Give the Rust tool a single model: a document is `{objects: {id -> {source, ops: [Op], transform}}}` where `source` is a primitive spec or an imported file hash, and `ops` is an ordered list of pure operations `Mesh -> Mesh`. "Destructive edit" and "modifier" are the same thing: an op in the list.
2. **Ops are data.** `{id, kind, params, target: SelectionExpr, enabled}` serialised as JSON with a versioned schema. Defaults are filled in and echoed back so the stored log is fully explicit (no hidden default drift between versions).
3. **Pure and deterministic.** Same input mesh hash + same op = bit-identical output. All randomness takes an explicit `seed`. Parallel code must use deterministic reduction order. Element ordering of outputs is specified.
4. **Selections are expressions or named sets, never ambient state.** An op's `target` is a query (`faces where normal.z > 0.9 and area > 1`, `edges where dihedral > 30deg`, `boundary_loops`, `set("top")`, explicit id list). Ops emit named result sets (`extrude#7.top`, `extrude#7.side`, `boolean#9.seam_edges`) that later ops can reference: this is the anonymous-attribute idea made explicit and it replaces "select then operate".
5. **Evaluation = fold with caching.** Cache the mesh after each op keyed by `hash(prev_hash, op)`. Editing op *k* re-evaluates from *k* onward; unchanged prefixes are free. Cross-object references (boolean operand, shrinkwrap target) are edges in a small object-level DAG; reject cycles at insertion time with a clear error (that is the whole depsgraph idea at our scale).
6. **Classify ops** as `deform` (positions only), `topology`, `attribute`, `analysis` so the evaluator can keep adjacency, BVH and stable-id caches when topology did not change.
7. **Apply = "bake".** Replace `source + ops[0..=k]` with a snapshot mesh (content-addressed blob). Keep the baked ops in history for provenance. Baking a prefix is always exact; baking a middle op is rejected (Blender merely warns).
8. **No per-context variants.** One evaluated result per document state. If preview decimation is wanted, it is an explicit op or an export option, never an implicit viewport/render fork.
9. **Failure is an error, not a pass-through.** An op that cannot run (non-manifold operand to boolean, loop cut seed on a triangle) fails the request with a structured error and leaves the log unchanged. Offer `dry_run` to get the would-be stats without committing.
10. **Undo/branch for free.** The log is the undo stack. Expose `checkpoint`, `revert_to(op_id)`, `fork`, and `diff(a, b)` (stat deltas plus changed bounding box).
11. **Stable element ids across replay.** New element ids derive from `(op_id, role, source_element_ids)` so replaying the log yields the same ids and explicit id references in later ops remain valid after an upstream parameter tweak, as far as topology allows. When a referenced id disappears, fail loudly and name the op that consumed it.

---

## 4. Validation and analysis (most important section)

### 4.1 `mesh_validate`: structural validity of the SoA mesh

File: `source/blender/blenkernel/intern/mesh_validate.cc` (current version is a rewrite built on index masks; `mesh_validate_test.cc` and `tests/python/bl_mesh_validate.py` test it). Two entry points: `mesh_is_valid` (check only) and `mesh_validate` (check and repair in place). Options: `verbose` (log each offending element) and `allow_missing_edges` (importers may pass faces without edges and let validate build them).

Checks, in the order the code runs them. Each later check runs only on elements still considered valid.

| # | Check | How it is detected | Repair action |
|---|---|---|---|
| 1 | Edge with out-of-range vertex index | either end < 0 or >= `verts_num` | edge removed |
| 2 | Degenerate edge (both ends the same vertex) | `v0 == v1` | edge removed |
| 3 | Duplicate edge | insert unordered vertex pair into a hash set; a second occurrence is a duplicate of the first | later copy removed |
| 4 | Face offsets array malformed | last offset != corner count; first offset != 0; offsets not monotonically increasing. Any of these marks **all** faces invalid | all faces removed |
| 5 | Face with invalid size | `off[i+1] - off[i] < 3` | face removed |
| 6 | Face referencing an out-of-range vertex | any corner vert outside `[0, verts_num)` | face removed |
| 7 | Face using the same vertex twice | duplicate value among the face's corner verts | face removed |
| 8 | Duplicate face | canonicalise each face's vertex cycle: rotate to start at the smallest index, and choose direction so the smaller neighbour comes second. Faces with the same vertex cycle in **either winding** are then identical sequences. Group by first vertex, sort, compare neighbours | later copy removed (lowest index kept) |
| 9 | Face missing an edge | for each consecutive corner pair, look up the unordered vertex pair in the edge set built in step 3 | edges regenerated (`mesh_calc_edges`); face itself kept |
| 10 | Corner edge index out of range | `corner_edge` outside `[0, edges_num)` | corner-edge map rebuilt |
| 11 | Corner edge index wrong | the referenced edge does not join this corner's vertex and the next corner's vertex | corner-edge map rebuilt |
| 12 | Vertex-group data invalid | weight entry with negative group index; weight not finite; weight outside 0..1 | weight clamped / set to 0, bad entries removed |
| 13 | Material index invalid | negative face `material_index` (the attribute is removed entirely if it has the wrong type/domain) | clamped to 0 |
| 14 | Selection history invalid | element index negative or beyond the element count | history cleared |
| 15 | Non-finite attribute values | every float-based attribute (float, float2, float3, colour, quaternion, matrices, **including `position`**) scanned with `isfinite` | set to 0 |
| 16 | Invalid bool attribute bytes | a bool whose byte is neither 0 nor 1 | normalised |
| 17 | Multires displacement non-finite | scan displacement grids | zeroed |

After removing faces/edges, all attribute layers on the affected domains are compacted consistently, and the mesh is tagged for full re-evaluation. Removed-face / removed-edge handling keeps loose vertices; nothing removes unused verts.

What it deliberately does **not** check: manifoldness, consistent winding, zero-area faces, zero-length edges with distinct vertex indices, self-intersection, coincident vertices, loose vertices/edges (legal), holes. Those are "quality", not "validity". Keep the same two-tier split.

Importer convention seen across `io/`: STL and OBJ importers have `use_mesh_validate` / `validate_meshes` **on by default**; PLY import relies on its own index checks.

### 4.2 `BM_mesh_validate`: structural validity of the linked editing structure

File: `source/blender/bmesh/intern/bmesh_mesh_validate.cc` (debug-only). Checks:

- a vert's stored edge actually contains that vert;
- an edge with both ends the same vert;
- duplicate edges (same vert pair, via hash);
- each loop in an edge's radial cycle really uses that edge, and both the loop's vert and its next loop's vert belong to the edge;
- a face's stored length equals the actual loop-cycle length;
- within one face: no loop, vertex, or edge visited twice;
- every loop's `face` pointer is the face being walked;
- `prev/next` and `radial_prev/radial_next` links are mutually consistent;
- duplicate faces (same canonicalisation as 4.1 #8);
- an element both hidden and selected.

Our editing structure should have the same checker, run in debug builds after every op and in a fuzz/property test harness (random op sequences followed by structure validation is the single best test for a mesh kernel).

### 4.3 3D-Print Toolbox checks (recalled; add-on no longer in tree)

The add-on (`object_print3d_utils`, files `mesh_helpers.py`, `operators.py`, `report.py`) ran these checks on the edit mesh and reported a count plus the offending elements for each, selectable from the report:

| Check | Parameters (defaults, recalled) | Detection |
|---|---|---|
| Volume | none | Sum of signed tetrahedron volumes over the triangulated faces (`bmesh.calc_volume`). Only meaningful when closed and consistently oriented |
| Area | none | Sum of face areas |
| Solid: non-manifold edges | none | Edges where "is manifold" is false: face count != 2 (wire, boundary, 3+ faces) |
| Solid: bad contiguous edges | none | Edges with two faces whose windings disagree across the edge (both traverse it in the same direction): inconsistent normals |
| Intersections | none | Build a BVH of the triangulated mesh, overlap it with itself, report faces of every overlapping triangle pair that does not simply share geometry |
| Degenerate: zero faces | `threshold_zero` 1e-4 | Face area below threshold |
| Degenerate: zero edges | same threshold | Edge length below threshold |
| Distorted faces | `angle_distort` 45 deg | For faces with more than 3 verts: any corner's triangle normal deviates from the face normal by more than the angle (non-planar or twisted n-gon) |
| Thickness | `thickness_min` 0.001 | For each face, cast a ray from (slightly inside) the face along the inverted normal; if it hits another face closer than the minimum, flag as thin |
| Sharp edges | `angle_sharp` 160 deg | Edges whose two faces meet at an angle sharper than the limit (knife edges that will not print) |
| Overhang | `angle_overhang` 45 deg | Faces whose normal is within the angle of straight down (-Z), i.e. need support |

It also offered **fixes**: "Make manifold" (a pipeline: delete loose geometry, dissolve degenerate, fill holes, recalculate normals, remove doubles — approximately; recalled), "Clean distorted" (triangulate faces above the distortion angle), scale to a target volume or to target bounds, and export with a scale. The pipeline idea (a named, ordered repair recipe that reports what each stage changed) is worth copying.

### 4.4 Mesh-analysis overlay (verified)

Files: `source/blender/draw/intern/mesh_extractors/extract_mesh_vbo_mesh_analysis.cc`, defaults in `makesdna/DNA_scene_types.h` (`MeshStatVis`). Five per-face (or per-vertex) scalar analyses, each with min/max thresholds:

| Analysis | Defaults | Exact method |
|---|---|---|
| **Overhang** | axis -Z, min 0 deg, max 45 deg | Angle between the face normal and the chosen axis direction (axis taken in world space, transformed into object space so object rotation counts). Faces with angle below min are full intensity, above max are "not an overhang", linear in between |
| **Thickness** | min 0, max 0.1 (world units, compensated for object scale), samples 1 (up to 32) | For every triangle: take jittered sample points across the triangle; from each, offset a tiny epsilon along the **inward** direction (reverse of the triangle normal) and cast a ray inward against a BVH of the same mesh, limited to the current best distance. On a hit, the distance is **corrected by an angle factor**: with d = abs(dot(source normal, hit normal)), divide distance by `1 - (1 - d)^3`, so that hits on faces that are far from parallel to the source (not a true opposing wall) count as thicker. Keep the minimum per face. Faces whose value is below max are flagged, graded between min and max |
| **Intersect** | none | Self-overlap of the triangle BVH. A triangle pair is ignored if both triangles belong to the same face, or if they share two or more vertices (adjacent across an edge). Otherwise do an exact triangle-triangle intersection; if they share exactly one vertex, require the intersection segment to have non-negligible length (so touching at the shared vertex is not reported). Both faces of each hit pair are flagged |
| **Distort** | min 5 deg, max 45 deg | Faces with more than 3 corners only. For each corner compute the normal of the triangle (prev, corner, next); if it points opposite to the face normal (a concave corner) negate it; take the maximum angle to the face normal over all corners, times 2. Measures non-planarity |
| **Sharp** | min 90 deg, max 180 deg | For each edge compute the **signed** dihedral angle between its two faces (sign distinguishes convex from concave); store per vertex the maximum over its edges; flag vertices above min. The equivalent non-BMesh path uses an edge hash to pair the two faces of each edge and treats non-manifold edges as maximally sharp (recalled for the non-manifold handling) |

These are GPU overlay colours in Blender. **In our tool each should be a JSON report**: per-check `{count, worst_value, element_ids (capped, with total), histogram, bbox_of_offenders}` and optionally a rendered heat-map image.

### 4.5 Statistics (`info_stats.cc`)

File: `source/blender/editors/space_info/info_stats.cc`. The status-bar/overlay statistics are deliberately minimal:

- Scene totals: objects (selected / total), vertices, edges, faces, **triangles** (computed as corners minus 2 per face, i.e. `corners - 2 * faces`, without tessellating), plus lights, bones, curve points, grease-pencil counts.
- Counts are of the **evaluated** mesh (after modifiers; for subdivision it uses precomputed counts of the subdivided result without building it), and each unique mesh datablock evaluated through several instanced objects is counted per object.
- In edit mode: selected/total for verts, edges, faces, and tris.
- In sculpt mode: active-object vertex and face counts (or dynamic-topology tri count).
- Plus memory and Blender version strings.

No area, volume, bounds, manifold status, or component count — those come from the print toolbox, `bmesh.calc_volume`, object `dimensions`, or scripts. For an agent that is far too little; see 4.7.

### 4.6 Other analysis and query facilities in the tree

| Facility | Where | What it gives |
|---|---|---|
| Edge classification | `bmesh/intern/bmesh_query.cc` | is-wire, is-boundary, is-manifold, is-contiguous (two faces with consistent winding), is-convex, face angle (signed), vert is-manifold (the faces around it form exactly one fan), vert is-boundary, edge/face/loop counts, face area / perimeter / planarity, mesh volume (signed) |
| Select non-manifold | `editors/mesh/editmesh_select.cc` | Flags (all selectable separately): `use_wire`, `use_boundary`, `use_multi_face` (3+ faces), `use_non_contiguous` (winding mismatch), `use_verts` (non-manifold vertex: "bow-tie" where two fans touch at one vertex). This five-way taxonomy is the right breakdown to report |
| Select interior faces | same | Faces that sit inside the volume, attached via edges with 3+ faces |
| Select loose | same | Verts with no edges, edges with no faces |
| Select by face sides | same | n-gon census: `number` 4, `type` less / equal / greater / not-equal |
| Connected components ("islands") | `nodes/geometry/nodes/node_geo_input_mesh_island.cc` | Island index per vertex and island count (union-find over edges) |
| Per-element measures as fields | `node_geo_input_mesh_edge_angle.cc`, `_face_area.cc`, `_face_is_planar.cc`, `_edge_neighbors.cc`, `_face_neighbors.cc`, `_vertex_neighbors.cc` | Unsigned and signed edge angle, face area, planarity test with threshold, edge face-count, face vertex-count and neighbour-count, vertex edge-count and face-count (valence) |
| Spatial queries | `node_geo_raycast.cc`, `node_geo_proximity.cc`, `node_geo_sample_nearest_surface.cc`, `blenkernel/intern/bvhutils.cc` | Ray cast (hit, position, normal, distance), nearest point on mesh (to faces / edges / points) |
| Bounds | `node_geo_bounding_box.cc`, bounds cache | Axis-aligned min / max |
| Shortest edge paths | `node_geo_input_shortest_edge_paths.cc` | Dijkstra over edges with per-edge cost |
| Mesh comparison | `blenkernel/BKE_geometry_compare.hh`, Python `Mesh.unit_test_compare` | Returns the **first mismatch category** (element counts, then topology, then attribute presence, type and values within a threshold). The comparison is tolerant of index permutation in newer versions. Used by the whole regression suite |
| Topology-state checks | `blenkernel/intern/mesh_topology_state.cc` | Queries used by the subdivision fast path (e.g. is the mesh a regular grid) |
| Symmetry | `symmetry_snap` (`threshold` 0.05, `factor` 0.5), `symmetrize` | Mirror-pair detection by position within a threshold |

### 4.7 Recommended report for our tool

One call, `inspect(object, checks?: [...])`, returning a single JSON document. Cheap parts always; expensive parts (self-intersection, thickness) opt-in or behind a size threshold, with a field stating which were skipped.

**Tier 0 — structural validity (always, must be all-clear after every op; a failure is a bug in our kernel or a bad import):** items 1–11 and 15 of 4.1.

**Tier 1 — counts and measures (always):**

- verts, edges, faces, triangles (after tessellation), corners; face-size histogram (tris / quads / n-gons, max sides);
- axis-aligned bounds min/max, dimensions, centre; bounding-sphere radius; unit label;
- surface area; signed volume **with a validity flag** (`volume_is_meaningful = closed && consistently oriented`); centre of mass (only if closed);
- connected components count, and per component: element counts, bounds, closed?, signed volume (negative = inside-out or a cavity), genus when closed manifold (`V - E + F = 2 - 2g`);
- Euler characteristic overall;
- vertex valence histogram and pole count (for quad meshes), edge length min / mean / max, face area min / mean / max, triangle aspect-ratio worst and percentile;
- attribute inventory (name, domain, type), material slots and face counts per slot, UV summary.

**Tier 2 — topology quality (always; linear time):**

| Issue code | Definition |
|---|---|
| `boundary_edges` | edges with exactly 1 face; also report number of boundary loops (holes) and each loop's length and bbox |
| `wire_edges` | edges with 0 faces |
| `nonmanifold_edges` | edges with 3+ faces |
| `nonmanifold_verts` | vertex whose incident faces form more than one fan, or a mix of fan and wire |
| `inconsistent_winding` | manifold edges whose two faces traverse it in the same direction |
| `inverted_components` | closed components with negative signed volume that are not cavities |
| `loose_verts` | verts with no edges |
| `duplicate_verts` | pairs within epsilon (KD-tree); report count at a default epsilon and the epsilon used |
| `duplicate_faces` | same vertex cycle (either winding) — also a Tier 0 failure; plus geometric duplicates (distinct verts, coincident positions) |
| `degenerate_faces` | area below epsilon; `degenerate_edges`: length below epsilon |
| `nonplanar_faces` | distort measure above threshold (default 5 deg warn, 45 deg error) |
| `concave_faces` | n-gons with a reflex corner (matter for some exporters/triangulators) |
| `interior_faces` | faces attached only through 3+ face edges |
| `nonfinite_values` | already Tier 0 |

Derived booleans: `is_closed` (no boundary, no wire), `is_manifold` (edge and vertex manifold), `is_oriented`, `is_watertight_solid` (all three, and positive volume), `is_triangulated`, `is_quad_only`.

**Tier 3 — geometric quality (opt-in or auto under a triangle budget):** `self_intersections` (pair count, face ids, using the exact pair-filter rules of 4.4), `thin_walls(min_thickness)`, `overhangs(axis, max_angle)` with total overhanging area, `sharp_edges(angle)`, `small_components(volume or bbox threshold)`, `min_feature_size`, `stability` (centre of mass projects inside the support polygon of the base contact).

Each issue entry: `{code, severity, count, sample_ids (first N, deterministic order), bbox, suggested_fix: {op, params}}`. The `suggested_fix` field is the highest-value addition over Blender: e.g. `boundary_edges -> fill_holes`, `inconsistent_winding -> recalc_normals`, `duplicate_verts -> merge_by_distance(eps)`, `nonmanifold_* -> remesh_voxel` as last resort.

**Auto-report after every mutating op:** a compact delta `{verts: +8, faces: +6, bounds_changed, volume: 8.0 -> 9.5, new_issues: [...], resolved_issues: [...]}`. Blender gives a script nothing after an operator except `{'FINISHED'}`.

**Visual verification:** deterministic software renders from canonical views (front/right/top/isometric contact sheet), with optional overlays: wireframe, boundary edges highlighted, issue heat-maps, face-orientation colouring (Blender's blue-outside / red-inside overlay is the fastest way to see flipped normals), per-component colouring, dimension annotations, and a ground grid with scale. Plus non-image "views" that LLMs read better than pixels: cross-section outlines at a given plane as 2D polylines, silhouette bounding per view, and an ASCII/SVG orthographic projection.

---

## 5. Agent-surface lessons

### 5.1 Why `bpy` is hard for LLMs (from the source) and the rule each implies

Files: `source/blender/python/intern/bpy_operator.cc`, `bpy_operator_function.cc`, `python/bmesh/`, `windowmanager/intern/wm_event_system.cc`, `editors/mesh/*.cc`, `blenkernel/intern/lib_id.cc` (naming), `tests/python/modules/mesh_test.py`.

| # | Blender behaviour | Why it hurts an agent | Rule for our API |
|---|---|---|---|
| 1 | **Context-dependent operators.** `bpy.ops.*` run against a global context (window, area, mode, active object). Each operator has a `poll` function; if it fails the call raises a generic "poll() failed, context is incorrect" (string verified in `bpy_operator_function.cc`) with usually no statement of *which* requirement failed | The model cannot tell whether it needed edit mode, an active mesh object, a 3D viewport, or a selection. Headless runs lack a viewport, so some operators can never poll true without a context override | No ambient context. Every call names its target object(s) explicitly. Preconditions are checked per parameter and errors name the unmet precondition and how to satisfy it |
| 2 | **Modes.** Object mode vs edit mode vs sculpt. Mesh data accessed through `obj.data` is stale while in edit mode (the live data is a BMesh; it syncs back on mode exit). Operators exist only in one mode | Classic silent bug: read vertices in edit mode, get old data; or modify `mesh.vertices` in edit mode and have it overwritten | No modes. One canonical mesh state per object; every op is valid at any time |
| 3 | **Implicit selection as the argument.** Nearly every `MESH_OT_*` acts on "selected elements" in the current select mode (vert/edge/face); results are returned by leaving new geometry selected. The test harness itself (`tests/python/modules/mesh_test.py`, `tests/python/operators.py`) has to do: deselect all, switch select mode, select by index set, call operator | Selection is hidden mutable state that every op both reads and rewrites. Selection also flushes between element types depending on select mode. Order of operations changes results | Ops take `target` (query / named set / id list) and return named output sets. No global selection exists. This is exactly how `bmesh.ops` and `bmesh_opdefines.cc` slots already work internally |
| 4 | **Active object / active element.** Many ops use the active object (join target, boolean modifier owner, merge "at last") or the active element | A second hidden pointer, changed as a side effect of creating or selecting things | Roles are named parameters: `join(into: A, from: [B, C])`, `boolean(target: A, cutter: B)` |
| 5 | **Name collisions.** Datablock names are unique per type; creating a second "Cube" silently yields "Cube.001" (`lib_id.cc`). Object name and mesh-data name are independent namespaces. Names are also length-limited (64 bytes, truncated silently) | The agent asks for "Cube", later refers to "Cube", and operates on the wrong one. Scripts that do `bpy.data.objects["Cube"]` break on rerun | Creation returns an immutable opaque `id`. Names are optional labels; a duplicate name is an **error** unless `on_conflict: "rename"|"replace"` is given, and the actual name is always echoed back |
| 6 | **Return values carry no information.** Operators return a status set (`FINISHED`, `CANCELLED`, ...). What was created is discovered through "what is now selected/active" | Forces a follow-up scene query after every step | Every op returns created/modified/deleted ids, stat deltas, and warnings |
| 7 | **Silent failure and pass-through.** Operators `CANCELLED` without an exception when nothing applicable is selected; modifiers with a problem store an error string and pass geometry through; boolean on bad input yields an empty or unchanged mesh; reports go to an info log rather than the caller | The agent believes the step worked | Fail loudly. `ok:false` with a machine-readable `code`, human `message`, `offending_ids`, `hint`. An op that changes nothing returns a `no_op` warning |
| 8 | **Units and scale.** Internal unit is unitless "Blender units" with a scene unit scale; object-level scale is separate from mesh data, so "bevel 0.1" on an object scaled 10x bevels unevenly unless scale is applied first; rotation mode and Z-up vs Y-up for I/O | Sizes come out wrong by 10x or 1000x; non-uniform scale distorts ops | One declared document unit (default mm or m, stated in every report). Geometry ops act in world space or reject non-identity/non-uniform object scale with a hint to bake it. Angles in degrees in the API (Blender's Python API uses radians and the UI degrees — a constant source of error) |
| 9 | **Index instability.** Vertex/edge/face indices change after almost any topology op; BMesh lookup tables must be manually refreshed (`ensure_lookup_table`), stale BMesh element references raise or crash | Agents cache indices from a previous query | Stable ids plus derived-set references; stale ids produce a specific error naming the op that removed them |
| 10 | **Stale derived data.** After editing through BMesh one must call `normal_update`, `bmesh.update_edit_mesh`, `mesh.update()`, `calc_loop_triangles()`, and evaluate the depsgraph to see modifier results | Reads return stale normals / pre-modifier geometry | Derived data is always consistent on read; no user-visible "update" calls |
| 11 | **Two/three overlapping APIs** (`bpy.ops.mesh.*`, `bmesh.ops.*`, direct `mesh.vertices` / `foreach_set`, plus modifiers, plus geometry nodes) with different parameter names for the same concept (`threshold` vs `dist` vs `merge_dist` vs `merge_threshold` for weld distance — all verified in this report) | The model mixes them up and hallucinates parameter names | One op per concept, one name per parameter concept across the whole API (`distance`, `angle`, `segments`, `count`, `seed`, `axis`...). Unknown parameters are rejected with "did you mean" |
| 12 | **Interactive defaults.** Many operator defaults are zero because the value is meant to come from a mouse drag (`inset.thickness = 0`, `bevel.offset`, `vertices_smooth.factor = 0`), and some properties remember the last used value | A call with defaults is a no-op, or depends on history | No no-op defaults: required parameters are required. No sticky state |
| 13 | **Enum/version churn.** Enum identifiers and operator signatures change between releases (e.g. the boolean solver names, `use_auto_smooth` removal) | Training data mixes versions | Versioned schema, `describe(op)` returns the JSON schema with defaults, ranges, units, examples; deprecated names keep working with a warning |
| 14 | **View-dependent ops.** Some ops depend on the viewport (project from view, knife, loop-cut preview, sort by view axis) | Meaningless headless | Every op is defined purely by data; "view" is an explicit camera parameter where needed |
| 15 | **Global mutable scene.** Frame, cursor, pivot mode, transform orientation, tool settings (e.g. auto-merge, proportional editing) silently influence ops | Hidden inputs break reproducibility | The request is the whole input. Pivot/orientation are parameters |

### 5.2 The community "blender-mcp" server

Sources: the project README (github.com/ahujasid/blender-mcp), a third-party review on dev.to, and the paper "From Idea to Co-Creation: A Planner-Actor-Critic Framework for Agent Augmented 3D Modeling" (arXiv 2601.05016).

Architecture: a Blender add-on opens a TCP socket inside the running GUI Blender (default localhost:9876, JSON commands `{type, params}`); a separate MCP server process relays tool calls to it.

Tool surface as currently documented (about a dozen tools): `execute_blender_code` (run arbitrary Python in the live session), `get_scene_info` (compact per-object summary with selectable fields and drill-down), `look` (viewport / camera / multi-angle sheet / animation-frame strip, in solid, material, rendered, wireframe or x-ray style), asset search and import (Poly Haven, Sketchfab, Poly Pizza), generative back-ends (`generate_3d` via several text/image-to-3D services, image, video, Gaussian-splat world), `get_addon_status`, and telemetry controls. Earlier versions (recalled) exposed `get_object_info`, `get_viewport_screenshot`, and separate per-service tools.

Observations and pain points:

- **The modelling surface is a single "run arbitrary Python" tool.** There is no typed modelling API at all; everything in section 5.1 therefore applies in full. The README itself advises saving first, calls the tool potentially dangerous, and now offers an opt-in "safe mode" that statically screens scripts for file, process and network access. The reviewer cites a series of security issues (SSRF, arbitrary file read, RCE) and notes the socket has no authentication or encryption.
- **Verification is by screenshot** plus a thin scene summary. There is no mesh-level validity or quality report, so the model must judge geometry from pixels. The planner-actor-critic paper's critic consumes scene metadata + viewport screenshots + execution results, and every plan must end in a screenshot step. It reports that quality converges or degrades after roughly three iterations and that the actor often does not act on critic feedback. Pixel feedback is too weak a signal to converge on.
- **Script failures are the main reliability problem**: syntax and logic errors in generated Python; mitigated by breaking work into short snippets. The README's troubleshooting similarly says to split complex operations into smaller steps and mentions timeouts.
- **Results skew toward primitive assemblies**: the paper notes code-driven modelling leans on primitives; the review notes approximate positioning and wrong proportions on first attempts, degrading as scenes grow.
- **Statefulness and fragility**: requires a running GUI Blender, one MCP client at a time, no auto-reconnect, main-thread blocking during downloads, "first command sometimes fails".
- The movement of the tool list over time (fewer, broader tools; a richer `look` with multi-angle sheets and render styles; field-selectable scene info) shows what agents actually needed: **cheap multi-view visual checks and compact, filterable state summaries**.

### 5.3 Design rules for our CLI / JSON / MCP surface

1. **Typed ops, no code execution.** Each op has a JSON schema; `describe` and `list_ops` are tools. An escape hatch, if any, is a sandboxed expression language for per-vertex math (pure, no I/O), not Python.
2. **Stateless requests over an explicit document.** `silo --doc model.silo op extrude --target '...' --offset 0,0,2` and the same over MCP. The document file is the only state; any call can be replayed from the log.
3. **Everything returns structured JSON** with: `ok`, `result` (ids, named sets), `delta` (stats before/after), `issues_new`, `issues_resolved`, `warnings`, `doc_revision`. Keep responses small by default (counts + first N ids) with pagination or `detail` levels: token budget is a first-class constraint.
4. **Batch and transaction.** `apply([...ops], atomic: true)`; on failure nothing is committed and the error says which step failed. Reduces round trips and removes half-applied states.
5. **Dry run** for every mutating op.
6. **Selection query language** small and regular (see 2.24 for the predicate list worth supporting): by id, by named set, by geometric predicate (position / normal / area / length / dihedral / inside box / nearest to point), by topological predicate (boundary, manifold class, valence, face sides, component), with set algebra and grow/shrink/loop/ring expansion. Return the matched count and a preview before use.
7. **Semantic handles from primitives and ops**: `cube.faces.top`, `cyl.edges.rim_top`, `extrude#3.side`. Most agent tasks ("fillet the top edges") become expressible without coordinates.
8. **Preconditions are data.** Each op schema lists `requires` (e.g. `closed_manifold`, `quads_only_along_ring`, `uniform_scale`) and the error for an unmet one points at the `inspect` issue code and the suggested fix.
9. **Verification built in**: `inspect`, `render` (multi-view sheet, overlays, deterministic), `measure` (distance, angle, bbox, clearance between objects, cross-section area), `compare(a, b)` (stat deltas, Hausdorff distance, volume difference, first-mismatch category in the style of `BKE_geometry_compare`), `assert` (agent states expectations, tool checks them: `assert volume ~ 125 +-1`, `assert is_watertight_solid`).
10. **Determinism and reproducibility**: fixed seeds, stable ordering, version-stamped documents; identical requests give identical bytes (enables golden-file tests exactly like Blender's `tests/python/modules/mesh_test.py`, which stores expected meshes in a .blend and compares).
11. **Naming**: ids opaque and stable; labels optional and unique-or-error; echo actual names.
12. **Units**: document unit declared at creation; all lengths in that unit; angles in degrees; axis convention fixed (right-handed, Z up) and stated in `describe`.
13. **Errors**: stable `code` enums (`E_NOT_MANIFOLD`, `E_EMPTY_SELECTION`, `E_STALE_ID`, `E_PARAM_RANGE`, `E_WOULD_SELF_INTERSECT`, `E_RESULT_TOO_BIG`...), with `hint` and, where possible, a ready-to-run `suggested_call`.
14. **Guard rails on size**: Blender marks cut counts as non-persistent precisely because large values create huge meshes; cap output size per op (`max_faces` default) and fail with `E_RESULT_TOO_BIG` plus the predicted count rather than hanging.
15. **MCP tool count**: keep it small (the paper notes tool-count limits hurt). A handful of tools: `doc`, `describe`, `apply` (generic op dispatcher taking `{op, params}`), `select`, `inspect`, `render`, `measure`, `io`. The op catalogue lives behind `describe`, not as one MCP tool per op.

---

## 6. Import / export notes

Files: `source/blender/io/stl/`, `io/wavefront_obj/`, `io/ply/`, `io/common/` (axis conversion, `IO_orientation.hh`), `scripts/addons_core/io_scene_gltf2/` (a Python add-on with its own reader/writer, plus `intern/draco_bridge` for compression), `io/usd/`, `io/fbx/` (ufbx-based importer), tests in `io/*/tests/` and `tests/python/io_*`.

Common infrastructure worth copying:

- Every importer/exporter takes `forward_axis` and `up_axis` enums plus `global_scale`; a shared helper builds the rotation matrix. Blender's internal convention is right-handed, **Z up, -Y forward**.
- `use_scene_unit` option scales by the scene's unit setting; off by default.
- Export options shared across formats: `apply_modifiers` true, `export_selected_objects` false, evaluation mode (viewport vs render), `export_triangulated_mesh` false.
- Importers are fast, hand-written parsers on memory-mapped / chunked buffers with `fast_float`; exporters format in parallel into buffers. Importers return counts of dropped elements as warnings.

### STL (`io/stl/`)

- Defaults: import and export `forward_axis` Y, `up_axis` Z, `global_scale` 1.0, `use_facet_normal` false, `use_mesh_validate` true, `ascii_format` false on export, optional batch (one file per object).
- **Binary vs ASCII detection is by file size**, not by the "solid" keyword: read the triangle count at byte 80 and test whether file size equals 84 + 50 * count; if not, treat as ASCII. The source notes that files not adhering to the "solid" convention are the reason. Copy this.
- **Vertex dedup on import**: positions are inserted into a hash set keyed on the exact float triple; identical coordinates become one vertex (exact bitwise match, no tolerance). A triangle with two equal vertex ids after dedup is dropped as degenerate and counted; a triangle whose vertex triple already exists is dropped as duplicate and counted; both counts are logged.
- Facet normals in the file are ignored by default (normals are recomputed from winding); with `use_facet_normal` they become custom corner normals.
- STL has no units, no colour, no topology. Our importer should: dedup exactly, then *report* how many additional vertices would merge at a small tolerance rather than doing it silently; run Tier 0-2 inspection and return it with the import result; ask/assume units explicitly (mm is the de facto convention for printing).
- Export: triangulates, writes per-facet normals computed from geometry, applies axis/scale, one solid.

### OBJ (`io/wavefront_obj/`)

- Defaults: import `forward_axis` -Z, `up_axis` Y (i.e. OBJ is assumed Y-up and converted to Z-up), `global_scale` 1.0, `clamp_size` 0 (off; otherwise scales the import to fit a bounding size), `use_split_objects` true (`o`), `use_split_groups` false (`g`), `import_vertex_groups` false, `validate_meshes` true, `mtl_name_collision_mode` make-unique (other option: reference existing).
- Export defaults: same axes, `export_uv` true, `export_normals` true, `export_colors` false, `export_materials` true (+ optional PBR extensions in MTL), `export_triangulated_mesh` false, `apply_modifiers` true, `apply_transform` true, grouping by object / material / vertex group off, smooth groups off (optional bit-flag variant), animation export as a file per frame.
- Quirks handled by the importer (files `obj_import_file_reader.cc`, `obj_import_mesh.cc`, `importer_mesh_utils.cc`): 1-based and **negative (relative) indices**; `v/vt/vn` in all four combinations; vertex colours as extra floats on `v` lines (and the `#MRGB` extension); n-gons kept as n-gons; faces with invalid or repeated vertex indices are fixed or dropped with a warning; polygons that the file describes with holes/self-overlap are re-tessellated; line continuation with backslash; `l` elements become loose edges; `s` smoothing groups map to sharp/smooth flags; `usemtl` to material slots; curves/NURBS (`cstype`, `curv`); vertices are global to the file but each object gets only the vertices it uses, re-indexed.
- Vertex normals from the file become custom corner normals only if they are present; otherwise flat/smooth comes from `s`.
- Lesson: OBJ is the best interchange for an agent tool for *debugging* (text, n-gons, groups survive). Preserve n-gons and named groups on round trip; map our named sets to `g` groups on export.

### PLY (`io/ply/`)

- Defaults: `forward_axis` Y, `up_axis` Z, `global_scale` 1.0; import `vertex_colors` sRGB (options: none / sRGB / linear), `import_attributes` true (any extra per-vertex properties become generic float attributes), `merge_verts` false (optional exact-position weld); export `ascii_format` false, `export_uv` true, `export_normals` false, `export_attributes` true, `export_triangulated_mesh` false.
- Handles ASCII and both binary endiannesses; faces as `vertex_indices` or `vertex_index` lists of arbitrary length (n-gons); edges element; UVs under `s,t` or `u,v` names; point clouds when there is no face element (now including detection of Gaussian-splat PLYs, imported as point clouds).
- Colour space is the classic trap: 8-bit PLY colours are conventionally sRGB while internal colour attributes are linear, hence the explicit option.
- Lesson: PLY is the right format for carrying **per-vertex scalar analysis results** (thickness, curvature) out of the tool, since arbitrary properties round-trip.

### glTF 2.0 (`scripts/addons_core/io_scene_gltf2/`)

- glTF is **right-handed, Y up, metres, +Z forward**; the add-on converts to Blender's Z up by default (`export_yup` true; import does the inverse). Triangles only on export (n-gons are triangulated); quads/n-gons do not survive a round trip. The importer has a merge option to weld the per-primitive split vertices back together (`merge_vertices`, off by default; it cannot merge vertices whose normals differ) and an `import_shading` option deciding smooth/flat from normals.
- A glTF vertex is a unique tuple of position + normal + UV + colour + ..., so the exporter must **split vertices at UV seams and hard edges**; vertex counts in the file exceed mesh vertex counts. One mesh primitive per material.
- Export options (verified names): `export_format` (GLB / separate), `export_apply` (apply modifiers; **off by default**, unlike the C++ exporters), `export_texcoords`, `export_normals`, `export_tangents`, `export_materials`, `export_vertex_color`, `export_attributes` (custom attributes prefixed with underscore), `use_mesh_edges` / `use_mesh_vertices` (loose geometry as lines/points), `export_extras` (custom properties to `extras`), Draco and meshopt compression settings, `export_gpu_instances`, `export_shared_accessors`, selection/visibility/collection filters, `export_cameras`, `export_lights`, plus a large animation/skinning block.
- Lessons: GLB is the best *delivery* format (single file, materials, units and axes defined by the spec, loads everywhere). Write node names, and put our metadata (document unit, op-log hash, named sets as extras) into `extras`. State clearly in the export report that topology was triangulated and vertices split, with before/after counts.

### Others present

`io/usd/`, `io/alembic/`, `io/fbx/` (importer on ufbx), `io/csv/`, `io/spz/` (splats), `io/otio/`, `io/grease_pencil/` (SVG/PDF). For a first Rust version: STL, OBJ, PLY, GLB. 3MF (the modern print format: units, multiple objects, colour) is not in this tree but is worth adding before USD/FBX for the print use case.

### Import report (do what Blender does not)

Return with every import: format detected and how; unit/axis assumptions applied; counts read; counts dropped by reason (degenerate, duplicate, invalid index, non-finite); whether validation repaired anything; objects/groups/materials created with their ids; and the Tier 0-2 inspection summary.

---

## 7. Testing ideas taken from the tree

- `tests/python/modules/mesh_test.py` + `tests/python/operators.py`, `modifiers.py`, `bevel_operator.py`, `boolean_operator.py`: table-driven specs `(test name, input object, expected object, [operator or modifier spec with params, select mode, element index set])`; run, then compare against a stored expected mesh with a tolerant comparison; a flag regenerates expectations. Port as golden-file tests over our op log (the op log *is* the spec format).
- `blenkernel/intern/mesh_validate_test.cc`, `tests/python/bl_mesh_validate.py`: deliberately corrupt meshes, one defect each, assert the specific check fires and the repair yields a valid mesh. Build the same corpus of "one defect each" fixtures for every issue code in 4.7.
- `bmesh/tests/`, `geometry/tests/`, `blenlib/tests/` (boolean, Delaunay, mesh-intersect unit tests with tiny hand-written inputs): keep kernel tests at this granularity.
- `io/*/tests/` and `tests/python/io_*`: round-trip and golden-output tests per format, including malformed files.
- `tests/performance/`: benchmark harness per operation with tracked history.
- Add what Blender lacks: property tests (random op sequences never violate Tier 0; idempotence of repair ops; `merge_by_distance` then `inspect` shows zero duplicates; boolean volume identities such as vol(A union B) + vol(A intersect B) = vol(A) + vol(B) within tolerance).

---

## 8. Prioritised recommendations (top 25)

1. **No ambient state**: no context, no modes, no active object, no global selection. Every op names its targets and returns its outputs (sections 1.2, 5.1). This is the core differentiator.
2. **Typed op schemas with explicit input sets and named output sets**, modelled on BMesh operator slots (`bmesh_opdefines.cc`), discoverable via `describe`.
3. **SoA n-gon mesh with generic typed attributes on four domains** as the canonical, serialisable representation (`Mesh` layout), f64 positions.
4. **Two-tier validation**: Tier 0 structural validity = the 17 checks of `mesh_validate.cc` (run after every op in debug, after every import always); Tier 1-3 quality report as specified in 4.7.
5. **Automatic stat/issue delta in every mutating response**, plus `inspect` with issue codes, capped id lists, and `suggested_fix`.
6. **The five-way non-manifold taxonomy** (wire, boundary, multi-face, non-contiguous winding, non-manifold vertex) and derived booleans `is_closed / is_manifold / is_oriented / is_watertight_solid`.
7. **Declarative, replayable op log** as the single editing model; evaluation as a cached fold; apply = bake prefix (section 3.2).
8. **Stable element ids and provenance**, derived deterministically from `(op, role, sources)`; stale-id errors name the consuming op.
9. **Selection query language** built from the select-similar / select-by-trait predicates (2.24), plus semantic handles from primitives and ops.
10. **Fail loudly with structured errors**; no pass-through on failure; `no_op` warnings; `dry_run`; atomic batches.
11. **Deterministic multi-view rendering with overlays** (wireframe, boundary edges, face orientation, issue heat-maps, dimensions) plus non-pixel views (cross-sections, projections).
12. **Self-intersection check** using the BVH self-overlap with the exact pair filter from the overlay code (skip same-face and edge-adjacent pairs; require non-point intersection for vertex-adjacent pairs).
13. **Thickness check** by inward ray casting with jittered samples and the angle correction factor; **overhang** by normal-vs-axis angle; **sharp** by signed dihedral; **distort** by corner-normal deviation (4.4), each as JSON + optional heat-map.
14. **Normals: outside-consistency algorithm** with the farthest-vertex seed rule and manifold-edge flood fill (2.19), extended with cavity detection by signed volume / ray parity.
15. **Boolean on a Manifold-style solver** with mandatory precondition check, the structured error enum from `GEO_mesh_boolean.hh`, and the intersection seam returned as a named edge set; tolerant fallback later.
16. **Voxel remesh** as the universal repair tool, and a named `repair` recipe (remove loose, dissolve degenerate, merge by distance, fill holes, recalc normals; escalate to remesh) that reports per-stage changes.
17. **Core op set for v1**: primitives (with named face groups), transform, extrude (mode enum, top/side outputs), inset, bevel (reduced), Catmull-Clark subdivide with creases, loop cut, bridge, fill holes / grid fill, merge by distance, dissolve (verts / edges / faces / limited), delete (explicit context enum), triangulate (with tri->face map), tris-to-quads, mirror, array, solidify (simple), boolean, decimate (QEM with boundary weighting), smooth (simple + Laplacian), recalc normals, convex hull, spin/screw, bisect, split edges, separate/join.
18. **One name per concept** across all ops (`distance`, `angle`, `segments`, `count`, `axis`, `seed`); degrees and document units everywhere; required parameters have no no-op defaults.
19. **Opaque ids, unique-or-error labels**; never auto-suffix names silently.
20. **Unit and axis policy fixed and declared** (right-handed, Z up); geometry ops reject or auto-bake non-uniform object scale with an explicit note.
21. **Importers that report**: STL size-based binary detection and exact-position dedup with dropped-triangle counts; OBJ negative indices / n-gons / groups; PLY arbitrary properties and colour-space option; GLB as the primary delivery format with documented triangulation and vertex splitting.
22. **Golden-file and property-based test harness** driven by the op log format; a fixture corpus with one defect per issue code; kernel-structure validator (4.2) run after every op in tests.
23. **Size guard rails**: predicted output size check and `E_RESULT_TOO_BIG` before running subdivision, array, remesh, boolean.
24. **Small MCP tool count** with a generic `apply` dispatcher and rich `describe`; compact responses with detail levels and pagination.
25. **`measure`, `compare`, `assert` tools** so agents verify numerically (dimensions, clearance, volume, Hausdorff distance, first-mismatch category) instead of by screenshot.

Deliberately out of scope for v1 (present in Blender, low value for an agent-first modeller): sculpting and multires, shape keys, vertex-group weighting of every modifier, custom-normal editing tools, view-dependent tools (knife, project from view), per-context viewport/render stack variants, the full bevel miter/profile matrix, exact-arithmetic booleans, ABF/SLIM unwrapping.
