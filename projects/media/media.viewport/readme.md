# media.viewport

A neutral 3D viewport for the modelling products: one camera, one depth buffer,
and the review passes a host can turn into images.

## What this crate owns

- **Checkable projections.** An orthographic height of 2000 mm over a 1000 px
  frame puts a 100 mm segment parallel to the image plane at exactly 50 px, and
  a perspective camera divides by the depth it measured, so a host can verify a
  picture with arithmetic instead of a screenshot comparison.
- **Depth in millimetres.** The buffer stores the distance along the view axis,
  not a normalised value that changes with the camera. Two triangles that
  overlap on screen resolve by that number, so the draw order cannot decide what
  is in front.
- **Passes, not opinions.** Clay, wire, normals, depth and object id are derived
  from the same buffers. There are no materials, textures or lighting rigs here:
  a neutral grey body with one key light is enough to judge proportion, and
  anything richer belongs in the product that owns the material.

## What it deliberately does not own

Meshes, documents, materials and encoders stay in their own crates; this crate
imports `media.mesh` for geometry and `media.codec` for PNG bytes. No file
paths, no file writing, no viewport GUI.
