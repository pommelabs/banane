// A textured quad in the style of an app's blit shaders: vertices from a
// buffer indexed by vertex_id, a matrix by reference, an unattributed
// varying struct, a sampled half texture and a constant bool.
#include <metal_stdlib>
#include <simd/simd.h>
using namespace metal;

typedef struct {
    vector_float2 position;
    vector_float2 uv;
} QuadVertex;

struct Varyings {
    float4 position [[position]];
    float2 uv;
    bool opaque;
};

vertex Varyings quad_vertex(uint vid [[vertex_id]],
                            constant QuadVertex *vertices [[buffer(0)]],
                            constant vector_uint2 *viewport [[buffer(1)]],
                            constant matrix_float4x4 &transform [[buffer(2)]],
                            constant bool *opaque [[buffer(3)]]) {
    Varyings out;
    float4 p = transform * float4(vertices[vid].position, 0, 1);
    out.position.xy = p.xy / (float2(*viewport) / 2.0);
    out.position.z = 0.0;
    out.position.w = 1.0;
    out.uv = vertices[vid].uv;
    out.opaque = *opaque;
    return out;
}

fragment float4 quad_fragment(Varyings in [[stage_in]],
                              texture2d<half> image [[texture(0)]],
                              sampler smp [[sampler(0)]],
                              constant bool *swap [[buffer(0)]]) {
    half4 c = image.sample(smp, in.uv);
    if (in.opaque) {
        c.a = 1.0h;
    }
    return float4(*swap ? c.bgra : c);
}
