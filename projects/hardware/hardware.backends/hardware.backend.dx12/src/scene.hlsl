cbuffer Scene : register(b0) {
    float4 view_projection[4];
    float4 params; // x = alpha cutoff; negative disables testing
};
Texture2D Albedo : register(t0);
Texture2D Lightmap : register(t1);
SamplerState AlbedoSampler : register(s0);

struct SceneVertex {
    float3 position : POSITION;
    float2 uv : TEXCOORD0;
    float2 lightmap_uv : TEXCOORD1;
    float4 vertex_color : COLOR0;
    float4 instance0 : INSTANCE0;
    float4 instance1 : INSTANCE1;
    float4 instance2 : INSTANCE2;
    float4 instance3 : INSTANCE3;
    float4 instance_color : COLOR1;
    uint object : OBJECT;
};

struct SceneFragment {
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
    float2 lightmap_uv : TEXCOORD1;
    float4 color : COLOR;
    // 对象编号必须是整数原样直通，禁止插值，也不得经过任何 float 转换。
    nointerpolation uint id : ID;
};

SceneFragment vs_main(SceneVertex vertex) {
    float4 local = float4(vertex.position, 1.0);
    float4 world = float4(
        dot(local, vertex.instance0),
        dot(local, vertex.instance1),
        dot(local, vertex.instance2),
        dot(local, vertex.instance3));
    SceneFragment fragment;
    fragment.position = float4(
        dot(world, view_projection[0]),
        dot(world, view_projection[1]),
        dot(world, view_projection[2]),
        dot(world, view_projection[3]));
    fragment.uv = vertex.uv;
    fragment.lightmap_uv = vertex.lightmap_uv;
    fragment.color = vertex.vertex_color * vertex.instance_color;
    fragment.id = vertex.object;
    return fragment;
}

struct ScenePixel {
    float4 color : SV_Target0;
    uint id : SV_Target1;
};

ScenePixel ps_main(SceneFragment fragment) {
    float4 texel = Albedo.Sample(AlbedoSampler, fragment.uv);
    float4 lightmap = Lightmap.Sample(AlbedoSampler, fragment.lightmap_uv);
    float4 color = fragment.color * texel * float4(lightmap.rgb, 1.0);
    if (params.x >= 0.0 && color.a < params.x) discard;
    ScenePixel pixel;
    pixel.color = color;
    pixel.id = fragment.id;
    return pixel;
}