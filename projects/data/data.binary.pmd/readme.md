# data-binary-pmd

Legacy PMD 1.0 static geometry reader and staged import pipeline for the
`data.binary` domain. PMD is the pre-PMX MMD mesh container; this crate reads
its static geometry beside the PMX companion and projects it onto the same
neutral scene vocabulary.

## Boundary

This crate owns the PMD container layout: the `Pmd` magic, version, fixed-length
Shift-JIS strings, vertex / face / material / texture-sphere-toon records and the
retained bone names. It does **not** evaluate the skeleton, morphs or physics,
and it never invokes an external process, temporary GLB or host codec.

Resolved PNG/JPEG bytes are decoded to RGBA8 through the shared
`media.image` decoders. BMP/TGA/spa/sph containers that the shared image stage
cannot decode yet are reported as a stable unsupported-format loss instead of
being guessed. Sphere-map and shared toon references are retained verbatim and
listed as retained-but-unevaluated soft losses; they are not hard-wired to a
default shading channel.

## Stages

1. [`probe`](src/pipeline.rs) — signature, version and header recognition.
2. [`import_pmd`](src/pipeline.rs) — read the vertex/face/material records,
   resolve textures against a [`ResourceResolver`](src/pipeline.rs), and
   publish the neutral document only after every bound, index and budget check
   has passed.

The resolver and neutral records (vertex, face, texture, source mapping, loss
report) are reused from the PMX companion; this crate adds only the PMD
segment layout and the PMD-attributed diagnostics.

## Evaluation status

- Evaluated in this stage: header, version, model name/comment, positions,
  normals, UVs, face triangles, material source values (diffuse/specular/power/
  ambient, main and sphere texture paths, sphere blend mode, shared toon index,
  edge and membrane flags, face range), retained bone names with parent/child/
  type/IK target, and the stable source-index mapping.
- Unevaluated and retained as source data: bone hierarchy and axes, skinning
  weights, vertex/bone/UV/material morphs, rigid bodies and physics.
- Image containers recognized by content signature; extension hint applies to
  spa/sph. PNG/JPEG decode to RGBA8 pixels through `media.image`; a decodable
  family whose bytes fail decode is recorded as `pmd.resource.decode-failed`,
  and BMP/TGA/spa/sph report a stable "not decoded yet" diagnostic instead of
  being guessed.
- Sphere maps (`.spa`/`.sph`) and shared toon references are kept on the
  material record; the static stage does not evaluate their shading, so each
  retained reference appears in the loss report as a
  `pmd.material.sphere-retained` / `toon-shared-retained` soft entry.
- Strings are Shift-JIS in the source. No Shift-JIS code table is bundled in
  this stage; non-UTF-8 bytes are decoded lossily and the record count is still
  retained, so Japanese glyphs outside the ASCII range may be garbled.
