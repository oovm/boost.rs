# `data-binary-glb`

The binary glTF (GLB) container: the twelve-byte header, the JSON and binary
chunks, their four-byte alignment and padding, and the byte boundaries a reader
must check. It carries a document produced by `data-text-gltf`; it does not
know what the JSON says and never rewrites it. A caller supplies its own bytes
and gets either the packed file or a structural error.
