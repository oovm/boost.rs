ByteAddressBuffer Atlas : register(t0);
Texture2D<float4> ResolvedColor : register(t3);
Texture2D<float> KeyDepth : register(t4);
#ifdef MSAA
Texture2DMS<float> PreviousDepth : register(t1);
Texture2DMS<float4> LayerColor : register(t2);
#define SAMPLE_PARAM , uint sampleIndex : SV_SampleIndex
#define LOAD(tex, p) tex.Load(p, sampleIndex)
#else
Texture2D<float> PreviousDepth : register(t1);
Texture2D<float4> LayerColor : register(t2);
#define SAMPLE_PARAM
#define LOAD(tex, p) tex.Load(int3(p, 0))
#endif
cbuffer Draw : register(b0) {
    float4 baseFactor;
    uint3 baseImage; // byte offset, width, height
    uint flags;      // 0 = opaque, 1 = mask, 2 = coverage, bit 2 = two sided
    float4 lightAmbient;
    uint materialOffset;
    float2 reservedDraw;
    float alphaCutoff;
    uint3 maskImage;
    uint maskChannel;
    float4 patchColor; // linear RGB and enable
    float4 lobes;
    float4 surface;
    uint4 roughnessImage;
    float4 view;
    float4 studio;
    float4 toon;
    float4 accents;
    uint look;
    uint regionOffset;
    uint regionCount;
    uint shadowOffset;
};

struct Vertex {
    float4 position : POSITION;
    float3 normal : NORMAL;
    float2 uv : TEXCOORD0;
    float3 world : WORLD;
};
struct Fragment {
    float4 position : SV_Position;
    float3 normal : NORMAL;
    float2 uv : TEXCOORD0;
    float3 world : TEXCOORD1;
};
Fragment vs_main(Vertex v) {
    Fragment result;
    result.position = v.position;
    result.normal = v.normal;
    result.uv = v.uv;
    result.world = v.world;
    return result;
}
float3 linear_rgb(float3 x) {
    return lerp(x / 12.92, pow((x + 0.055) / 1.055, 2.4), step(0.04045, x));
}
float4 fetch(uint3 image, int2 p, bool color) {
    int2 extent = int2(image.yz);
    p = (p % extent + extent) % extent;
    uint raw = Atlas.Load(image.x + 4 * (p.y * extent.x + p.x));
    float4 value = float4(raw & 255, (raw >> 8) & 255, (raw >> 16) & 255, raw >> 24) / 255.0;
    if (color) value.rgb = linear_rgb(value.rgb);
    return value;
}
float4 atlas(uint3 image, float2 uv, bool color) {
    if (image.y == 0) return 1;
    float2 texel = frac(float2(uv.x, 1.0 - uv.y)) * float2(image.yz) - 0.5;
    int2 p = (int2)floor(texel);
    float2 w = frac(texel);
    return lerp(lerp(fetch(image, p, color), fetch(image, p + int2(1,0), color), w.x),
                lerp(fetch(image, p + int2(0,1), color), fetch(image, p + int2(1,1), color), w.x), w.y);
}
float3 unit_vector(float3 v) {
    return v * rsqrt(max(dot(v, v), 1e-12));
}

float3 key_clip(float3 p) {
    float4 worldPoint = float4(p,1.0);
    return float3(dot(worldPoint,asfloat(Atlas.Load4(shadowOffset))),
                  dot(worldPoint,asfloat(Atlas.Load4(shadowOffset+16))),
                  dot(worldPoint,asfloat(Atlas.Load4(shadowOffset+32))));
}
Fragment vs_shadow(Vertex v) {
    Fragment f = vs_main(v);
    f.position = float4(key_clip(v.world),1.0);
    return f;
}
void ps_shadow(Fragment f) {
    uint mode = flags & 3;
    // Blended materials use a conservative coverage threshold for this first
    // shadow path; tinted transmission requires an independent light buffer.
    if (mode != 0 && atlas(baseImage,f.uv,false).a * baseFactor.a < (mode == 1 ? alphaCutoff : 0.60)) discard;
}
float key_visibility(float3 position, float3 normal, float3 dpX, float3 dpY) {
    if (shadowOffset == 0) return 1.0;
    uint width,height;
    KeyDepth.GetDimensions(width,height);
    float3 p = key_clip(position);
    // Evaluate the receiver plane at each PCF tap. Comparing every tap to
    // center depth falsely shadows even a flat surface seen at a shallow angle.
    float3 xStep = key_clip(position+dpX)-p;
    float3 yStep = key_clip(position+dpY)-p;
    float det = xStep.x*yStep.y-xStep.y*yStep.x;
    float2 slope = abs(det) > 1e-9 ? float2(xStep.z*yStep.y-yStep.z*xStep.y,xStep.x*yStep.z-yStep.x*xStep.z)/det : 0;
    float2 pixel = (p.xy * float2(0.5,-0.5) + 0.5) * float2(width,height);
    if (any(pixel < 0.0) || any(pixel >= float2(width,height))) return 1.0;
    int2 maxp = int2(width,height)-1;
    // Imported shell meshes can have separate, almost coincident front and
    // reverse faces; allow a small world depth tolerance in addition to the
    // receiver-plane slope correction. Bias is relative to the fitted range.
    float bias = lerp(0.00120,0.00035,saturate(dot(normal, lightAmbient.xyz)));
    // A small angular-size dependent kernel. One center shadow map is an
    // approximation, so it does not model blocker-dependent penumbra growth.
    float radius = 1.0 + 7.0*max(studio.x,studio.y);
    float visible = 0;
    [unroll] for (int y=-1;y<=1;++y) {
        [unroll] for (int x=-1;x<=1;++x) {
            int2 tap = clamp(int2(pixel + radius*float2(x,y)),0,maxp);
            float2 delta = (float2(tap)+0.5-pixel)*float2(2.0/width,-2.0/height);
            float receiver = p.z + clamp(dot(slope,delta),-0.0015,0.0015);
            visible += receiver - bias <= KeyDepth.Load(int3(tap,0)) ? 1.0 : 0.0;
        }
    }
    return visible/9.0;
}

float pow5(float t) { float t2 = t*t; return t2*t2*t; }

float3 rect_sample(float3 key, float3 u, float3 w, int i) {
    float sx = (i&1) ? 0.57735027 : -0.57735027;
    float sy = (i&2) ? 0.57735027 : -0.57735027;
    return unit_vector(key + sx*studio.x*u + sy*studio.y*w);
}

// GPU form of the height-correlated Smith / GGX equations in
// media.viewport/microfacet.rs. Input is perceptual roughness.
float ggx_smith(float nv, float nl, float nh, float r) {
    float a = r*r;
    float a2 = a*a;
    float nh2 = nh*nh;
    float q = (1.0 - nh2) + a2*nh2;
    float d = a2 / (3.14159265*q*q);
    float lv = nl * sqrt(a2 + (1.0-a2)*nv*nv);
    float ll = nv * sqrt(a2 + (1.0-a2)*nl*nl);
    return 0.5 * d / max(lv + ll, 1e-7);
}

// Anisotropic GGX with the same shared Fresnel and height-correlated
// Smith term as the isotropic lobes, with the two slopes in the strand frame.
float hair_ggx(float3 n, float3 t, float3 v, float3 l, float3 h, float r) {
    float3 b = cross(n,t);
    float at = max(r*r*1.72,0.004), ab = max(r*r*0.54,0.004);
    float nv = saturate(dot(n,v)), nl = saturate(dot(n,l));
    float3 hv = float3(dot(h,t)/at,dot(h,b)/ab,saturate(dot(n,h)));
    float q = max(dot(hv,hv),1e-5);
    float d = 1.0/(3.14159265 * at * ab * q*q);
    float lv = nl * length(float3(at*dot(v,t),ab*dot(v,b),nv));
    float ll = nv * length(float3(at*dot(l,t),ab*dot(l,b),nl));
    return 0.5*d/max(lv+ll,1e-7);
}

float3 reflect_lobes(float3 n, float3 v, float3 l, float r, float2 narrow, float3 strand, float3 f0, out float3 fresnel, out float3 broadPart, out float3 narrowPart) {
    float3 h = unit_vector(v+l);
    float nl = saturate(dot(n,l)), nv = saturate(dot(n,v)), nh = saturate(dot(n,h));
    fresnel = f0 + (1.0-f0) * pow5(1.0-saturate(dot(v,h)));
    broadPart = 0; narrowPart = 0;
    if (nl <= 0.0 || nv <= 0.0) return 0.0;
    // Both peaks share the same Fresnel term and their weights sum to one.
    float broad = narrow.y < 1.0 ? ggx_smith(nv,nl,nh,r) : 0;
    float tight = narrow.y > 0.0 ? ggx_smith(nv,nl,nh,narrow.x) : 0;
    if (dot(strand,strand) > 0.25) {
        if (narrow.y < 1.0) broad = hair_ggx(n,strand,v,l,h,r);
        if (narrow.y > 0.0) tight = hair_ggx(n,strand,v,l,h,narrow.x);
    }
    broadPart = fresnel * (broad*(1.0-narrow.y)) * nl;
    narrowPart = fresnel * (tight*narrow.y) * nl;
    return fresnel * lerp(broad,tight,narrow.y) * nl;
}

float4 ps_main(Fragment f, bool front : SV_IsFrontFace SAMPLE_PARAM, out float selectedDepth : SV_Depth) : SV_Target {
    // Store exactly the same interpolant that the next peel compares. The
    // hardware depth interpolant can otherwise differ at an MSAA sample.
    selectedDepth = f.position.z;
    float3 dpX = ddx(f.world), dpY = ddy(f.world);
    float2 duX = ddx(f.uv), duY = ddy(f.uv);
    if (!front && (flags & 4) == 0) discard;
    if ((flags & 8) != 0) {
        int2 pixel = int2(f.position.xy);
        float prior = LOAD(PreviousDepth, pixel);
        if (f.position.z <= prior || prior >= 1.0 || LOAD(LayerColor, pixel).a >= 1.0) discard;
    }
    float4 base = atlas(baseImage, f.uv, true) * baseFactor;
    uint mode = flags & 3;
    if (mode == 1 && base.a < alphaCutoff) discard;
    if (mode == 2 && base.a < 0.5 / 65535.0) discard;
    float mask = maskImage.y > 0 ? atlas(maskImage, f.uv, false)[maskChannel] : 0;
    if (patchColor.a > 0) base.rgb = lerp(base.rgb, patchColor.rgb, mask);
    float3 n = normalize(f.normal) * (front ? 1 : -1);
    float diffuse = saturate(dot(n, lightAmbient.xyz));
    float band = 0.71 + 0.14 * smoothstep(0.22, 0.28, diffuse)
                      + 0.15 * smoothstep(0.56, 0.64, diffuse);
    float shade = lerp(band, 1, lightAmbient.w * 0.55);
    float alpha = mode == 2 ? base.a : 1;
    uint appearance = look & 255;
    uint diagnostic = look >> 8;
    if (appearance == 0) return float4(base.rgb * shade, alpha);
    float r = roughnessImage.y > 0 ? atlas(roughnessImage.xyz, f.uv, false)[roughnessImage.w] : lobes.x;
    float scale = lobes.y;
    float2 narrow = lobes.zw;
    float protection = surface.w;
    float regionWeight = 0;
    float normalBlend = 0;
    float3 diffuseTint = 1;
    float3 sourceColor = base.rgb;
    [loop] for (uint j=0; j<regionCount; ++j) {
        uint address = regionOffset + 72*j;
        uint4 source = Atlas.Load4(address);
        float weight = atlas(source.xyz,f.uv,false)[source.w];
        if (weight <= 0.0) continue;
        float4 color = asfloat(Atlas.Load4(address+16));
        float2 response = asfloat(Atlas.Load2(address+32));
        if (color.w > 0) base.rgb = lerp(base.rgb,color.rgb,weight);
        if (response.x >= 0) r = lerp(r,response.x,weight);
        if (response.y >= 0) scale *= lerp(1.0,response.y,weight);
        float4 shape = asfloat(Atlas.Load4(address+40));
        float4 tint = asfloat(Atlas.Load4(address+56));
        if (shape.x >= 0) narrow.x = lerp(narrow.x,shape.x,weight);
        if (shape.y >= 0) narrow.y = lerp(narrow.y,shape.y,weight);
        if (shape.w >= 0) normalBlend = lerp(normalBlend,shape.w,weight);
        if (shape.z >= 0) protection = lerp(protection,shape.z,weight);
        if (tint.w > 0) diffuseTint = lerp(diffuseTint,tint.rgb,weight);
        regionWeight = max(regionWeight,weight);
    }
    float3 v = unit_vector(view.xyz - f.world * view.w);
    float nv = saturate(dot(n,v));
    float3 key = lightAmbient.xyz;
    float3 u = unit_vector(cross(abs(key.y)<0.98 ? float3(0,1,0) : float3(1,0,0), key));
    float3 w = cross(key,u);
    bool area = any(studio.xy > 0.0);
    uint role = 0;
    float3 dn = n, strand = 0;
    if (materialOffset != 0) {
        uint4 material = Atlas.Load4(materialOffset);
        role = material.w;
        float3 forward = asfloat(Atlas.Load3(materialOffset+32)) * (front ? 1.0 : -1.0);
        float det = duX.x*duY.y-duX.y*duY.x;
        if (abs(det) > 1e-12 && (material.y > 0 || role == 2)) {
            float3 u = (dpX*duY.y - dpY*duX.y)*sign(det);
            float3 v = (dpY*duX.x - dpX*duY.x)*sign(det);
            float3 tangent = unit_vector(u - n*dot(n,u));
            float3 bitangent = cross(n,tangent) * (dot(cross(n,tangent),v) < 0 ? -1.0 : 1.0);
            if (material.y > 0 && dot(tangent,tangent) > 0.25) {
                float3 painted = 2.0*atlas(material.xyz,f.uv,false).rgb-1.0;
                if (dot(painted,painted) > 1e-6)
                    n = unit_vector(tangent*painted.x+bitangent*painted.y+n*painted.z);
            }
            if (role == 2) {
                uint3 directionImage = Atlas.Load3(materialOffset+16);
                float2 direction = directionImage.y > 0 ? atlas(directionImage,f.uv,false).rg * 2.0 - 1.0 : float2(0,1);
                float3 axis = direction.x*tangent + direction.y*bitangent;
                if (dot(direction,direction) < 0.001) axis = bitangent;
                strand = unit_vector(axis-n*dot(n,axis));
            }
        }
        // Preserve side gradients and avoid folding normals through the surface.
        dn = unit_vector(lerp(n,forward,normalBlend*saturate(dot(n,forward))));
        diffuse = saturate(dot(dn,lightAmbient.xyz));
    }
    if (diagnostic == 1) return float4(sourceColor,alpha);
    if (diagnostic == 2) return float4(base.rgb,alpha);
    if (diagnostic == 3) return float4(0.5*n+0.5,alpha);
    if (diagnostic == 12) return float4(0.5*dn+0.5,alpha);
    if (diagnostic == 10) return float4(regionWeight.xxx,alpha);
    float visibility = key_visibility(f.world,n,dpX,dpY);
    if (diagnostic == 9) return float4(visibility.xxx,alpha);
    if (appearance == 1) {
        float level = 0;
        [loop] for (int i=0; i<(area ? 4 : 1); ++i) {
            float nl = area ? saturate(dot(dn,rect_sample(key,u,w,i))) : diffuse;
            nl *= visibility;
            [unroll] for (int j=1; j<=4; ++j) {
                if (j < accents.x) {
                    float threshold = j/accents.x;
                    level += smoothstep(threshold-0.032, threshold+0.032, nl);
                }
            }
        }
        level /= (accents.x-1) * (area ? 4.0 : 1.0);
        float3 tint = lerp(toon.xyz, 1.0, level);
        float gain = lerp(0.58+0.32*level, 1.0, lightAmbient.w*0.55);
        gain = lerp(gain, gain*0.42+0.55, protection);
        float lightGain = lerp(lightAmbient.w*0.55, studio.z/2.2, 1.0-lightAmbient.w*0.55);
        return float4(base.rgb * tint * gain * lightGain + toon.w * pow5(1.0-nv) * lerp(0.25,1.0,diffuse), alpha);
    }

    r = clamp(r, 0.04, 1.0);
    // Eye material slots own the live highlights. Retain the authored iris
    // texture; constrain the optical addition so that the pupil doesn't wash out.
    if (role == 3) {
        narrow.x = max(narrow.x*0.78,0.17);
        narrow.y = min(narrow.y+0.24,0.55);
    }
    float3 f0 = lerp(0.04 * min(scale,4.0), saturate(base.rgb), surface.z);
    float3 diffuseColor = base.rgb * (1.0-surface.z) * diffuseTint;
    // Four-point quadrature of a rectangular angular light at fixed nominal
    // irradiance. With zero extent only one directional sample is needed.
    float3 direct = 0, directDiffuse = 0, broadSum = 0, narrowSum = 0;
    [loop] for (int i=0; i<(area ? 4 : 1); ++i) {
        float3 l = area ? rect_sample(key,u,w,i) : key;
        float nl = saturate(dot(dn,l));
        float3 fresnel, broadPart, narrowPart;
        float3 energy = reflect_lobes(n,v,l,r,narrow,strand,f0,fresnel,broadPart,narrowPart);
        float diffuseGain = appearance == 2
            ? lerp(0.22,0.82,smoothstep(0.18,0.53,nl)) + 0.18*smoothstep(0.63,0.82,nl)
            : nl;
        if (appearance == 2) diffuseGain = lerp(diffuseGain, 0.40+0.60*nl, protection);
        float3 lambert = diffuseColor * (1.0-fresnel) * (diffuseGain/3.14159265);
        direct += visibility * (lambert + accents.yzw * energy);
        if (diagnostic != 0) {
            directDiffuse += visibility * lambert;
            broadSum += visibility * accents.yzw * broadPart;
            narrowSum += visibility * accents.yzw * narrowPart;
        }
    }
    float irradiance = studio.z / (area ? 4.0 : 1.0);
    direct *= irradiance;
    float3 reflection = reflect(-v,n);
    float environmentPanel = 0.15 + 0.85 * pow(saturate(dot(reflection, unit_vector(key+float3(-0.65,0.3,0.15)))), lerp(28.0,2.0,r));
    float3 envF = f0 + (1.0-f0) * pow5(1.0-nv);
    float3 fill = diffuseColor * (1.0-envF) * lightAmbient.w * lerp(0.50,0.84,saturate(n.y*0.5+0.5));
    if (diagnostic == 4) return float4(directDiffuse*irradiance,alpha);
    if (diagnostic == 5) return float4(fill,alpha);
    if (diagnostic == 6) return float4(broadSum*irradiance,alpha);
    if (diagnostic == 7) return float4(narrowSum*irradiance,alpha);
    if (diagnostic == 8) return float4(studio.w * environmentPanel * envF,alpha);
    return float4(direct + fill + studio.w * environmentPanel * envF, alpha);
}

float4 vs_triangle(uint index : SV_VertexID) : SV_Position {
    float2 xy = float2((index << 1) & 2, index & 2);
    return float4(xy * float2(2,-2) + float2(-1,1), 0, 1);
}
float4 ps_composite(float4 pos : SV_Position SAMPLE_PARAM) : SV_Target {
    float4 color = LOAD(LayerColor, int2(pos.xy));
    return float4(color.rgb * color.a, color.a);
}
float4 ps_background(float4 pos : SV_Position) : SV_Target {
    return float4(baseFactor.rgb, 0);
}

float3 bright(float3 c) {
    float value = max(c.r, max(c.g,c.b));
    return c * (max(value-1.0,0.0) / max(value,1e-6));
}

float4 ps_post(float4 pos : SV_Position) : SV_Target {
    uint width, height;
    ResolvedColor.GetDimensions(width,height);
    int2 maxp = int2(width,height)-1;
    int2 p = (int2)pos.xy;
    float4 color = ResolvedColor.Load(int3(p,0));
    float bloom = baseFactor.x, outline = baseFactor.y;
    if (bloom > 0) {
        float3 spread = 0;
        [unroll] for (int j=0; j<8; ++j) {
            int2 d = int2(j<4 ? 1 : -1, j%4<2 ? 1 : -1);
            int2 offset = (j%2 == 0) ? int2(3*d.x,7*d.y) : int2(7*d.x,3*d.y);
            spread += bright(ResolvedColor.Load(int3(clamp(p+offset,0,maxp),0)).rgb);
        }
        color.rgb += spread * (bloom * 0.125);
    }
    if (outline > 0) {
        int s = (int)ceil(outline);
        float border = 1.0;
        border = min(border,ResolvedColor.Load(int3(clamp(p+int2(s,0),0,maxp),0)).a);
        border = min(border,ResolvedColor.Load(int3(clamp(p-int2(s,0),0,maxp),0)).a);
        border = min(border,ResolvedColor.Load(int3(clamp(p+int2(0,s),0,maxp),0)).a);
        border = min(border,ResolvedColor.Load(int3(clamp(p-int2(0,s),0,maxp),0)).a);
        color.rgb = lerp(color.rgb, float3(0.038,0.029,0.055), saturate(color.a-border) * 0.72 * outline/s);
    }
    return color;
}
