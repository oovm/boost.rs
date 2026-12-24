# data-binary-fbx

FBX 7.x static reader and staged import pipeline for the `data.binary` domain.

## Boundary

This crate owns the FBX container layout: the binary `Kaydara` node record
stream, typed scalar and array properties (with zlib-compressed arrays), the
ASCII record form, and the stable source-id mapping for geometry, models,
bones, clusters, skins, animation tracks, materials and textures. It retains
bone/Cluster/Skin/animation source records and transforms verbatim; it does
**not** compose world transforms, evaluate the bind pose, evaluate skinning,
interpolate animation curves, or evaluate morphs/deformers, constraints or
physics. It does not invoke an external process, a temporary GLB/OBJ or a host
codec, and does not decode pixels. Texture bytes and URI references are handed
to the downstream image stage, which decodes them through the shared image
decoders.

## Stages

1. [`probe`](src/pipeline.rs) — signature, version and header recognition.
2. [`build_manifest`](src/pipeline.rs) — texture dependency list and declared counts.
3. [`resolve_plan`](src/pipeline.rs) — resolve resources against a [`ResourceResolver`](src/resolve.rs).
4. [`build_loss`](src/pipeline.rs) — loss and unevaluated report.
5. [`build_document`](src/pipeline.rs) — publish the neutral document only on full success.

[`import_fbx`](src/pipeline.rs) ties the stages together. The staged functions
are the I4 integration entry points.

## Evaluation status

- **Binary 7.x (evaluated):** 23-byte `Kaydara` magic, version word (7000–7500),
  node records (name, property list, children, sentinel), scalar types
  `Y/C/I/F/D/L`, string `S`, raw block `R`, arrays `f/i/d/l/b` with raw and
  zlib-compressed encodings, Geometry `Vertices` / `PolygonVertexIndex`
  (high-bit polygon-end marker, index range check), LayerElementNormal,
  LayerElementUV / UVIndex, LayerElementMaterial, Model/LimbNode/Bone `Lcl
  Translation` / `Rotation` / `Scaling`, `PreRotation`, `RotationOffset` /
  `RotationPivot`, `ScalingOffset` / `ScalingPivot`, `GeometricTranslation` /
  `GeometricRotation` / `GeometricScaling`, Cluster `WeightIndexArray` /
  `WeightArray` / `Transform` / `TransformLink`, Skin cluster grouping,
  `AnimationStack → AnimationLayer → AnimationCurveNode → AnimationCurve`
  `KeyValueTime` / `KeyValueFloat`, Material diffuse/ambient/specular/
  shininess/opacity/transparent color / double-sided, Texture
  `RelativeFilename` / `FileName` / `EmbeddedContent`, Video `Content`,
  Connections (`OO`/`OP`, source/destination/property), axis/unit settings
  from `GlobalSettings`.
- **ASCII 7.x (partially evaluated):** common nested `Geometry:` / `Model:` /
  `LimbNode:` / `Bone:` / `Material:` / `Texture:` / `Connections` / `Takes`
  records, `P` property lists under `Properties70` and `* { a: ... }` array
  bodies, shared with the same extraction pipeline.
- **Retained but not composed:** bone hierarchy, cluster weights and bind
  matrices, skin grouping, animation curve times/values. World transform,
  bind pose, evaluated skinning and curve interpolation are deferred to the
  skeleton/skin and animation stages.
- **Unevaluated and listed in the loss report:** BlendShape/Shape, Constraint,
  RigidBody, Camera, Light, tangents, color layers.
- Image containers recognized by content signature: PNG, JPEG, BMP, DDS, PSD;
  TGA and other formats are extension hint only. PNG/JPEG/BMP/TGA are the
  containers the shared decoders handle today; DDS/PSD/EXR and other unknown
  containers report a stable "not decoded yet" diagnostic instead of being
  guessed.

## Resource paths

Stored texture paths are normalized to package-relative URIs: backslashes
become forward slashes, `.` segments collapse, and `..` traversal or absolute
shapes are rejected. Unicode is preserved verbatim. A basename collision
between two stored directories is reported as an ambiguity rather than merged
by name.
