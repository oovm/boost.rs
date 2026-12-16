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
- **A clip becomes an animation.** Each joint track is sampled once per whole
  frame, so easing and curves are baked into linear samples and the file needs no
  curve evaluator; times are seconds at the requested frame rate, rotations are
  written `x, y, z, w`, and the input accessor carries the bounds glTF requires.
- **Embedded textures travel byte for byte.** Each document texture becomes one
  `image` in the binary chunk with its own buffer view, one shared repeat sampler,
  and a `texture` entry at the document's own index, so a material only says
  which one it means and its `baseColorTexture` points there.

## What it deliberately does not own

No normal or metallic-roughness maps, and no decoding: the writer moves the bytes
the document holds and never re-encodes them. A document without a visible
placement is refused rather than written as an empty scene.
