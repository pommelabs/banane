// Unsuffixed floating literals: Metal has no double, so 8.0 and 0.5 are
// floats and these calls pick the float overloads.
#include <metal_stdlib>
using namespace metal;

fragment float4 stripes(float4 pos [[position]]) {
    float s = 0.85 + 0.15 * step(0.5, fract(pos.x * 8.0));
    return float4(s, sqrt(pos.y * 0.25), clamp(pos.z, 0.0, 1.0), 1.0);
}
