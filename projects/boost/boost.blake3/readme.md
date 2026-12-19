# boost-blake3

Boost 自有 BLAKE3 摘要实现，覆盖仓内使用的 `blake3::hash`、`Hasher::new/update/finalize`、
`Hash::as_bytes/to_hex` 子集。测试包含空输入、单块、多块、跨 1024 字节分块边界与分段
`update` 的固定向量。
