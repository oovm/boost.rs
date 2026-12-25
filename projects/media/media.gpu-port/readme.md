# media.gpu-port

54 · A6 GPU port: real D3D12 offscreen vertex raster readback for voxel previews through `hardware-backend-dx12`, with an explicit capability report and hard `Unsupported` errors for indexed draw, instancing, depth targets, integer IDs and device-loss recovery until those paths are implemented and verified.