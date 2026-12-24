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

## One evaluation, review image plus authoritative frame

`evaluate(...)` runs the visibility pass once and returns both the requested
review images (`Review`) and a read-only authoritative `Frame`. The frame
reports per pixel: object, material, source face, depth, normal, uv, tangent
and tangent handedness sign, the transparent fragments in far-to-near order,
and whether real geometry reached the pixel. Outline decoration is reported by
a separate flag and never adds a surface, depth or id.

`StyleOverrides` replaces `doubleSided`, `alphaMode` or `cutoff` for one
evaluation; unset fields inherit the source material. The fixed checkable Toon
shares the material pass's base surface resolver (sRGB-decoded base map times
the linear factor); configurable cel ramps, rim or outline styling belong to
the product. A missing or undecodable texture yields a `TextureDiagnostic`
instead of silently painting white or crashing.

### Blend visibility and the fragment list

A BLEND fragment whose sampled alpha is `<= 0` contributes nothing to
visibility: it does not take the pixel surface and does not occupy a blend
layer. The frame keeps the nearest valid layer behind it (an opaque fragment
or another valid blend), so a host reads the frame directly for object,
material, depth and hit; it must not run a second zero-alpha visibility check
on the product side. The frame's `blend_fragments_at(index)` lists only
contributing layers (alpha `> 0`), ordered far to near for compositor
read-back. MASK fragments are dropped before depth by their cutoff; OPAQUE
ignores the base-map alpha.
