# media.mesh

Editable polygon meshes for the modelling products: stable element identity,
adjacency diagnostics, measured bounds and the first modelling verbs.

## What this crate owns

- **Stable identity.** Every vertex and face carries an id that survives
  reordering, deletion and re-open. Attributes (UV, material, weights, sculpt
  layers) are keyed by that id, never by an array index.
- **Topology as authored.** Faces keep their authored vertex loops and winding;
  a triangle is not special and a quad does not become two triangles until
  someone asks for [`Mesh::triangulate`].
- **Measured facts.** Area, signed volume, bounding box, boundary and
  non-manifold edges, degenerate faces and duplicate vertices are computed, not
  assumed. A closed body is detected, never presumed.
- **Verbs that keep the source editable.** Extrude, inset, mirror, weld and
  transform return a mesh with new ids and leave the input untouched, so an
  undo is the old value and a modifier stack can re-evaluate from a stored base.
- **The rig is part of the document.** A document may carry one skeleton, saved
  as joint records with parents by name. Weights are joint numbers, so a skeleton
  that leaves a bound definition pointing outside itself is refused instead of
  installed, and the skeleton cannot be removed while weights still need names.
- **Textures are embedded, not referenced.** A material slot may name one PNG
  stored in the document; the bytes travel as base64 so a document stays one
  self-contained JSON file, the signature is checked on the way in, and a
  material that names a texture the document does not hold is refused on load.
- **Exchange mapping.** `model_exchange` turns a document into a glTF document
  plus its binary buffer: face corners become vertices, placements become
  nodes, shape keys become morph targets, a skeleton becomes a skin and a clip
  becomes baked samplers. The formats belong to `data.text.gltf` and
  `data.binary.glb`; this side owns metres, UV flips, inverse bind matrices and
  animation baking.

## What this crate does not own

Materials and shading rules stay in `media.scene`; encoding stays in
`media.codec`; sculpting layers, retopology and pose evaluation live in later
crates. This crate has no device, file or product dependency.

## Basis

One unit is one millimetre, Y is up, +Z points at the viewer, right-handed
(`geometry::space3`). Winding is counter-clockwise when seen from the side the
normal points to, so a face normal is the Newell normal of its loop.
