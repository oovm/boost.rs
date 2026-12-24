# data-binary-vmd

Vocaloid Motion Data (VMD) companion reader and staged import pipeline for the
`data.binary` domain. A VMD carries bone, expression and camera motion tracks
for an MMD model; this crate reads it as standalone companion source data.

## Boundary

This crate owns the VMD container layout: the `Vocaloid Motion Data` signature,
version tag, fixed-name bone / expression / camera keyframe records and the
retained interpolation curves. It produces a neutral companion document and
**never applies a track to a target model by itself**; matching a track to a
bone or expression on a model is the scene stage's decision.

It does not evaluate physics, camera host reconciliation or later VMD blocks
(light, self-shadow, IK on/off, impulse), and it never invokes an external
process or host codec.

## Stages

1. [`probe`](src/pipeline.rs) — signature, version tag and header recognition.
2. [`import_vmd`](src/pipeline.rs) — read the retained tracks and publish the
   neutral companion document only after every bound and budget check has
   passed.

The neutral loss report and unevaluated-section vocabulary are reused from the
PMX companion; this crate adds only the VMD segment layout and the
VMD-attributed diagnostics.

## Evaluation status

- Evaluated in this stage: header version tag, bound model name, bone keyframes
  (name, frame, translation, rotation quaternion, 64-byte interpolation),
  expression keyframes (name, frame, weight in `0..=1`), camera keyframes
  (frame, target position, rotation, distance, FOV, perspective flag, 24-byte
  interpolation), and the stable source-index mapping.
- Retained as duplicate-name diagnostics: a bone or expression name reused by
  another track. Both keyframes are kept; the conflict is recorded as a soft
  loss instead of being silently resolved.
- Unevaluated and retained as source data: physics and impulse motion, camera
  host object / up vector / lens reconciliation, and any bytes after the camera
  block (later VMD blocks).
- Strings are Shift-JIS in the source. No Shift-JIS code table is bundled in
  this stage; non-UTF-8 bytes are decoded lossily and the record count is still
  retained, so Japanese glyphs outside the ASCII range may be garbled.
- Version tags `0001` and `0002` are recognized; any other tag is rejected with
  an `vmd.probe.unsupported-version` diagnostic instead of being guessed.
