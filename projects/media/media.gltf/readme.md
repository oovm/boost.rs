# media.gltf

Binary glTF (`.glb`) export for the modelling products: one file, no external
buffers, positions in metres.

## What this crate owns

- **One GLB, one buffer.** Every accessor points into the single binary chunk, so
  a consumer needs nothing beside the file.
- **Metres on the way out.** glTF is a metre format; positions and node
  translations are divided by 1000 exactly once. Rotations, scales and normals
  are not lengths and are left alone.
- **Faces as authored.** Each face corner becomes its own vertex with the face
  normal, which keeps flat shading exact and lets one vertex carry two UVs across
  a seam. Triangles are the face's own fan.
- **One primitive per material slot**, sharing the vertex accessors, and the
  atlas's `v` axis is flipped because glTF's UV origin is the top-left.
- **Shape keys become morph targets.** The written positions are the neutral cage
  with every weight at zero, each target is that one key at full weight, and
  `mesh.weights` carries the authored weights, which is exactly how glTF composes
  them. Positions and normals both get a delta, so flat shading survives the key.
  A definition whose modifier stack changes topology exports without targets
  rather than with deltas that no longer line up.

- **A document skeleton becomes a skin.** One node per joint with its rest local
  transform, `inverseBindMatrices` from each joint's rest world transform, and
  `JOINTS_0`/`WEIGHTS_0` on every skinned primitive. Joint nodes come first, so a
  skin names them by index and a consumer can pose the chain without guessing.

## What it deliberately does not own

No animations, images or textures: those arrive when the clip and the material
graph can express them. A document without a visible placement is refused rather
than written as an empty scene.
