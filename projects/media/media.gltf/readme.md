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

## What it deliberately does not own

No skins, morphs, animations, images or textures: those arrive when the rig and
the material graph can express them. A document without a visible placement is
refused rather than written as an empty scene.
