cbuffer Sky : register(b0) {
    float4 inverse_view_projection[4];
    float4 face_positive_x;
    float4 face_negative_x;
    float4 face_positive_y;
    float4 face_negative_y;
    float4 face_positive_z;
    float4 face_negative_z;
    float4 atlas_enabled;
};

Texture2D sky_atlas : register(t0);
SamplerState sky_sampler : register(s0);

struct SkyOut {
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
};

SkyOut vs_sky(uint id : SV_VertexID) {
    // One oversized triangle covering NDC clip space.
    float2 p = float2((id << 1) & 2, id & 2);
    SkyOut result;
    result.position = float4(p * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    result.uv = p;
    return result;
}

float4 unproject(float2 ndc, float z) {
    float4 clip = float4(ndc, z, 1.0);
    return float4(
        dot(clip, inverse_view_projection[0]),
        dot(clip, inverse_view_projection[1]),
        dot(clip, inverse_view_projection[2]),
        dot(clip, inverse_view_projection[3]));
}

float4 ps_sky(SkyOut input) : SV_Target {
    float2 ndc = float2(input.uv.x * 2.0 - 1.0, 1.0 - input.uv.y * 2.0);
    float4 near_point = unproject(ndc, 0.0);
    float4 far_point = unproject(ndc, 1.0);
    float3 direction = normalize(far_point.xyz / far_point.w - near_point.xyz / near_point.w);
    if (atlas_enabled.x > 0.5) {
        float3 a = abs(direction);
        float face = 0.0;
        float2 uv = float2(0.0, 0.0);
        float major = 1.0;
        if (a.x >= a.y && a.x >= a.z) {
            major = a.x;
            if (direction.x > 0.0) {
                face = 0.0;
                uv = float2(-direction.z, -direction.y);
            } else {
                face = 1.0;
                uv = float2(direction.z, -direction.y);
            }
        } else if (a.y >= a.z) {
            major = a.y;
            if (direction.y > 0.0) {
                face = 2.0;
                uv = float2(direction.x, direction.z);
            } else {
                face = 3.0;
                uv = float2(direction.x, -direction.z);
            }
        } else {
            major = a.z;
            if (direction.z > 0.0) {
                face = 4.0;
                uv = float2(direction.x, -direction.y);
            } else {
                face = 5.0;
                uv = float2(-direction.x, -direction.y);
            }
        }
        uv = uv / max(major, 1e-6) * 0.5 + 0.5;
        // Clamp sampling to each tile's texel centers: GPU linear filtering must not
        // blend across neighbouring tiles at cube edges or at the atlas borders.
        uint atlas_width = 1;
        uint atlas_height = 1;
        sky_atlas.GetDimensions(atlas_width, atlas_height);
        float tile = max(float(atlas_height), 1.0);
        float2 atlas_px = float2(
            face * tile + clamp(uv.x * tile, 0.5, tile - 0.5),
            clamp((1.0 - uv.y) * tile, 0.5, tile - 0.5));
        float2 atlas_uv = atlas_px / float2(float(atlas_width), float(atlas_height));
        return float4(sky_atlas.Sample(sky_sampler, atlas_uv).rgb, 1.0);
    }
    float3 p = max(direction, 0.0);
    float3 n = max(-direction, 0.0);
    float3 color = p.x * face_positive_x.rgb + n.x * face_negative_x.rgb
                 + p.y * face_positive_y.rgb + n.y * face_negative_y.rgb
                 + p.z * face_positive_z.rgb + n.z * face_negative_z.rgb;
    color /= max(abs(direction.x) + abs(direction.y) + abs(direction.z), 1e-6);
    return float4(saturate(color), 1.0);
}