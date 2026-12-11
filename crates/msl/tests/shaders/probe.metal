#include <metal_stdlib>
using namespace metal;
struct VOut { float4 pos [[position]]; float2 uv; bool flag; int idx [[flat]]; half4 col [[user(mycol)]]; float pt [[point_size]]; };
struct VIn { float2 p [[attribute(0)]]; float4 c [[attribute(1)]]; };
vertex VOut probe_vs(VIn in [[stage_in]], uint vid [[vertex_id]], uint iid [[instance_id]], constant float4x4 &m [[buffer(1)]], device const float2 *extra [[buffer(2)]]) {
  VOut o; o.pos = m * float4(in.p + extra[vid], 0, 1); o.uv = in.p; o.flag = vid > 2; o.idx = int(iid); o.col = half4(in.c); o.pt = 1; return o; }
struct FOut { float4 c0 [[color(0)]]; half4 c1 [[color(1)]]; float d [[depth(any)]]; };
fragment FOut probe_fs(VOut in [[stage_in]], bool front [[front_facing]], texture2d<float> t [[texture(0)]], texture2d<half, access::read> r [[texture(1)]], sampler s [[sampler(0)]], constant uint &k [[buffer(0)]]) {
  FOut o; o.c0 = t.sample(s, in.uv) + t.sample(s, in.uv, bias(0.5)) + t.sample(s, in.uv, level(1)); o.c1 = r.read(uint2(in.pos.xy)) + half4(in.col); if (!in.flag || front) o.c0.x += float(in.idx + int(k)); o.d = in.pos.z; return o; }
kernel void probe_k(texture2d<float, access::read> a [[texture(0)]], texture2d<float, access::write> b [[texture(1)]], device atomic_uint *cnt [[buffer(0)]], threadgroup float *tg [[threadgroup(0)]], uint2 gid [[thread_position_in_grid]], uint li [[thread_index_in_threadgroup]]) {
  tg[li] = a.read(gid).x; threadgroup_barrier(mem_flags::mem_threadgroup); b.write(float4(tg[li ^ 1]), gid); atomic_fetch_add_explicit(cnt, 1, memory_order_relaxed); }
