# `data-text-gltf`

The glTF 2.0 document model: one typed definition of the format's fields,
references and accessor constraints, plus its JSON read and write. The binary
container is `data-binary-glb`; both carriers share this document and neither
rewrites it. A caller that only builds and checks glTF documents needs no media
crate.
