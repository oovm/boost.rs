# data-binary-vpd

Vocaloid Pose Data (VPD) companion reader and staged import pipeline for the
`data.binary` domain. A VPD carries bone and expression poses for an MMD
model; this crate reads it as standalone companion source data.

## Boundary

This crate owns the VPD text layout: the `Vocaloid Pose Data file` signature
line, model name line, and bone / expression pose records. It produces a
neutral companion document and **never applies a pose to a target model by
itself**; matching a retained bone to a skeleton or a pose to a model is the
scene stage's decision.

It does not reconcile skeleton hierarchy or coordinate frames, and it never
invokes an external process or host codec.

## Stages

1. [`probe`](src/pipeline.rs) — signature line and header recognition.
2. [`import_vpd`](src/pipeline.rs) — read the retained poses and publish the
   neutral companion document only after every layout and bound check has
   passed.

The neutral loss report and unevaluated-section vocabulary are reused from the
PMX companion; this crate adds only the VPD text segment layout and the
VPD-attributed diagnostics.

## Evaluation status

- Evaluated in this stage: header model name(s), bone poses (name, translation,
  rotation quaternion, source segment ordinal), expression poses (name, weight
  in `0..=1`), and the stable source-index mapping.
- A value line with seven floats is a bone pose; one float is an expression
  pose. Any other field count is rejected as a malformed segment instead of
  being guessed.
- Retained as duplicate-name diagnostics: a bone name reused by another pose.
  Both poses are kept; the conflict is recorded as a soft loss instead of being
  silently resolved.
- Unevaluated and retained as source data: bone-to-skeleton matching, local/world
  coordinate frame reconciliation, and expression-to-morph matching.
- A VPD may concatenate several segments (one model name per segment); each
  record keeps its source segment ordinal.
- Strings are Shift-JIS in the source. No Shift-JIS code table is bundled in
  this stage; non-UTF-8 bytes are decoded lossily and the record count is still
  retained, so Japanese glyphs outside the ASCII range may be garbled.
