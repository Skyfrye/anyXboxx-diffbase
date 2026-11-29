// The traced estimate's hardware traces (`crate::ambient::traced`): DXR 1.1
// inline ray queries, "hit or not", against the host's largest top level.
// Compiled by DXC at build time (`build.rs`, cs_6_5). Our own code.

#include "traced_common.hlsl"

RaytracingAccelerationStructure scene : register(t3);

// Whether a ray from `origin` along `dir` (world) meets anything opaque
// before `far`: the first hit found ends the search, as the shadow traces
// do.
bool blocked(float3 origin, float3 dir, float far) {
    RayDesc r;
    r.Origin = origin;
    r.Direction = dir;
    r.TMin = 0.02;
    r.TMax = far;
    RayQuery<RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> q;
    q.TraceRayInline(scene, RAY_FLAG_NONE, 0xFF, r);
    q.Proceed();
    return q.CommittedStatus() == COMMITTED_TRIANGLE_HIT;
}

// The nearest hit along a ray (for the check of the eye), or -1.
float nearest(float3 origin, float3 dir, float far) {
    RayDesc r;
    r.Origin = origin;
    r.Direction = dir;
    r.TMin = 0.0;
    r.TMax = far;
    RayQuery<RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> q;
    q.TraceRayInline(scene, RAY_FLAG_NONE, 0xFF, r);
    while (q.Proceed()) {
    }
    return q.CommittedStatus() == COMMITTED_TRIANGLE_HIT ? q.CommittedRayT() : -1.0;
}

// The same rays as the march's (same directions, same start), in the
// structure's space: view to world by the fitted rotation (world =
// transpose(Q) view), from the eye's place there. Each ray's bit is set
// where it hit. On every 16th texel each way, one more ray from the eye to
// the point seen: whether the structure has a surface where the depth does
// (the check that the eye's place is right).
[RootSignature(RS_HW)]
[numthreads(8, 8, 1)]
void trace(uint3 at : SV_DispatchThreadID) {
    if (at.x >= gw || at.y >= gh) return;
    uint2 g = at.xy;
    float4 c = geo[g];
    if (c.w <= 0.0 || !fit_holds()) {
        hwmask[g] = 0u;
        return;
    }
    float3x3 q = fit_rotation();
    float3 eye = float3(eye_x, eye_y, eye_z);
    float2 uv = (float2(g) + 0.5) / gi_size();
    float3 P = at_uv(uv, c.w);
    float3 n = c.xyz;
    float3 o = mul(ray_origin(P, n), q) + eye;
    uint mask = 0u;
    uint n_rays = min(max(rays, 1u), 8u);
    for (uint k = 0; k < n_rays; k++) {
        float3 d = cosine_dir(n, sample2(k, float2(g)));
        if (blocked(o, normalize(mul(d, q)), hw_max)) mask |= 1u << k;
    }
    hwmask[g] = mask;
    if (counted(g)) {
        count(ST_HW_RAYS, n_rays);
        count(ST_HW_HITS, countbits(mask));
    }
    if ((flags & EYE_CHECK) != 0 && (g.x & 15u) == 0 && (g.y & 15u) == 0) {
        float r = length(P);
        float t = nearest(eye, normalize(mul(P / r, q)), 2.0 * r + 1.0);
        count(ST_EYE_RAYS, 1);
        if (t >= 0.0) {
            count(ST_EYE_HITS, 1);
            if (abs(t - r) < 0.05 * r + 0.25) count(ST_EYE_AGREE, 1);
        }
    }
}
