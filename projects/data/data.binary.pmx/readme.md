# data-binary-pmx

PMX 2.0/2.1 static reader and staged import pipeline for the `data.binary` domain.

## Boundary

This crate owns the PMX container layout: header, text encoding, variable-width
indices, vertex / face / texture / material records, and the stable
source-index mapping. It does **not** evaluate skeletons, morphs or physics,
does not invoke an external process, temporary GLB or host codec, and does not
decode pixels. Texture bytes are handed to the I1 stage, which decodes them
through the shared `media.image` decoders.

## Stages

1. [`probe`](src/pipeline.rs) — signature, version and header recognition.
2. [`build_manifest`](src/pipeline.rs) — texture dependency list and declared counts.
3. [`resolve_plan`](src/pipeline.rs) — resolve resources against a [`ResourceResolver`](src/resolve.rs).
4. [`build_loss`](src/pipeline.rs) — loss and unevaluated report.
5. [`build_document`](src/pipeline.rs) — publish the neutral document only on full success.

[`import_pmx`](src/pipeline.rs) ties the stages together. The staged functions
are the I1 integration entry points.

## Evaluation status

- Evaluated in this stage: header, encoding, names/comments, UV and additional
  UV, positions/normals, face triangles, texture paths, material source values
  (diffuse/alpha/specular/ambient, drawing flags with the double-side bit,
  sphere texture and mode, toon reference and value, outline color and width,
  memo, face count), source-index mapping.
- Unevaluated and retained as source data: bones, morphs, rigid bodies/physics,
  skinning weights (BDEF/SDEF/QDEF), tangents.
- Image containers recognized by content signature: PNG, JPEG, BMP; TGA,
  `.spa`, `.sph` are recognized through extension hint only. PNG/JPEG are the
  containers the shared decoders handle today; BMP/TGA/spa/sph report a
  stable "not decoded yet" diagnostic instead of being guessed.
