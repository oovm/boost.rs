# media.skeletal-animation

Skeletons, poses and skinning for the modelling products: the four facts a
skeletal animation system has to keep apart — rest hierarchy, bind matrices,
solved pose and the deformation they produce.

## What this crate owns

- **Rest is authored, pose is solved.** A joint is defined by `head`, `tail` and
  an `up` hint in skeleton space; its local basis has `+Y` along the bone and
  `+Z` as the up hint projected off that axis. A pose is a rotation per joint
  about its own head, and nothing in a pose can rewrite the rest.
- **Binding records the matrices it was made with.** Skinning computes
  `M(t)⁻¹ · J(t) · J(bind)⁻¹ · M(bind) · v` per influence, so a non-identity
  parent node still returns the original vertex at the bind pose.
- **IK reports what it could not do.** Two bones with a pole hint solve to a
  bent chain, and an unreachable target keeps the bone lengths: the answer says
  how far short it fell instead of quietly stretching an arm.
- **A clip is keyed joints, not a second pose type.** `Clip` holds one
  `Track<Quat>` per joint on the shared frame clock, samples it into a `Pose`,
  and closes a repeating clip by walking the last key back to the first, so the
  seam is the same pose on both sides. A key carries its own ease or bezier
  curve, so timing is data and not a second evaluation path. `LoopMode` decides
  what happens after one pass: hold the last key, repeat, or retrace.

## What it deliberately does not own

No document, no scene graph and no renderer: poses arrive as explicit rotations
and matrices, a clip is sampled on request, and nothing here schedules playback.
