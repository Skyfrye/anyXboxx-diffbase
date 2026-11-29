// The traced estimate of the indirect light (`crate::ambient::traced`):
// what all its passes share. Compiled by FXC (cs_5_1) for the screen-space
// passes, and by DXC (cs_6_5) for the hardware traces (`traced_hw.hlsl`).
// Our own code.

#define RS "RootConstants(num32BitConstants=32, b0), DescriptorTable(SRV(t0, numDescriptors=3)), DescriptorTable(UAV(u0, numDescriptors=15))"
#define RS_HW "RootConstants(num32BitConstants=32, b0), DescriptorTable(SRV(t0, numDescriptors=3)), DescriptorTable(UAV(u0, numDescriptors=15)), SRV(t3)"

cbuffer Set : register(b0) {
    uint width; uint height; uint gw; uint gh;
    float tan_y; float near; float far_plane; float aspect;
    float strength; uint rays; uint frame; uint flags;
    float mv_x; float mv_y; float max_dist; float thickness;
    float bounce; float keep; uint show; uint steps;
    float eye_x; float eye_y; float eye_z; float hw_max;
    float max_len; float mean_share; uint spare0; uint spare1;
    uint spare2; uint spare3; uint spare4; uint spare5;
};

// Flags (`traced.rs` keeps the same numbers).
#define HAS_GNORMALS 1u
#define HAS_MOTION 2u
#define HW_TRACE 4u
#define HW_APPLY 8u
#define HISTORY 16u
#define EYE_CHECK 32u

// Debug views (`VICTORY_AMBIENT_TRACED_SHOW`).
#define SHOW_GI 1u
#define SHOW_AO 2u
#define SHOW_HISTORY 3u
#define SHOW_HW 4u

// The title's: depth (inverted), the G-buffer's normals target, motion.
Texture2D<float> depth : register(t0);
Texture2D<float4> gnormals : register(t1);
Texture2D<float2> motion : register(t2);

// Ours, at the estimate's size (gw x gh) unless said otherwise.
// Normal (view space) and distance from the eye (0: sky).
RWTexture2D<float4> geo : register(u1);
RWTexture2D<float4> geo_prev : register(u2);
// The light visible surfaces sent out, the frame before.
RWTexture2D<float4> rad : register(u3);
// This frame's rays: light, share of rays nothing stopped.
RWTexture2D<float4> noisy : register(u4);
// Accumulated light and history length.
RWTexture2D<float4> hist : register(u5);
RWTexture2D<float4> hist_prev : register(u6);
// After the spatial filter: light, openness.
RWTexture2D<float4> filtered : register(u7);
// Hardware traces: a bit a ray, set where it hit something.
RWTexture2D<uint> hwmask : register(u8);
// The stand-in's estimate (`ambient.rs`): its points and cells.
RWStructuredBuffer<float4> points : register(u9);
RWStructuredBuffer<float4> cells : register(u10);
// The fit of the G-buffer's normals to the view.
RWBuffer<uint> fit : register(u11);
// Counters for the log.
RWByteAddressBuffer stats : register(u12);
// Accumulated openness.
RWTexture2D<float2> vish : register(u13);
RWTexture2D<float2> vish_prev : register(u14);

#define PX 160
#define PY 90
#define CELLS (64 * 36)

#define FIT_COUNT 9
#define FIT_Q 16
#define FIT_VALID 25
#define FIT_AGREEMENT 26
#define FIT_SOLVES 27
#define FIT_SCALE 256.0
#define FIT_MIN_PIXELS 2048u
#define FIT_MIN_AGREEMENT 0.6

// Counter words.
#define ST_RAYS 0
#define ST_SCREEN_HITS 4
#define ST_LEFT 8
#define ST_HW_HITS 12
#define ST_HW_RAYS 16
#define ST_EYE_RAYS 20
#define ST_EYE_HITS 24
#define ST_EYE_AGREE 28
#define ST_RESETS 32
#define ST_PIXELS 36
#define ST_FRAMES 40
#define ST_RESETS_FLIP 44
#define ST_RESETS_STILL 48

static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);
static const float PI = 3.14159265;

float2 render_size() { return float2(width, height); }
float2 gi_size() { return float2(gw, gh); }

// The distance from the eye at inverted depth d (far 0: infinitely far).
float view_z(float d) {
    d = max(d, 1e-7);
    return far_plane > 0.0 ? near * far_plane / ((far_plane - near) * d + near) : min(near / d, 10000.0);
}

// The point at uv at distance z (x right, y up, z away from the eye).
float3 at_uv(float2 uv, float z) {
    float2 ndc = uv * 2.0 - 1.0;
    return float3(ndc.x * tan_y * aspect * z, -ndc.y * tan_y * z, z);
}

// Where a point of the view is on screen (0..1).
float2 to_uv(float3 v) {
    float2 ndc = float2(v.x / (v.z * tan_y * aspect), -v.y / (v.z * tan_y));
    return ndc * 0.5 + 0.5;
}

// The point seen at a full-size texel.
float3 seen_full(int2 p) {
    int2 q = clamp(p, int2(0, 0), int2(width, height) - 1);
    float d = depth.Load(int3(q, 0));
    return at_uv((float2(q) + 0.5) / render_size(), view_z(d));
}

// The full-size texel a texel of the estimate stands for.
int2 full_of(uint2 g) {
    return int2((float2(g) + 0.5) * render_size() / gi_size());
}

// The normal from the depth's slopes, facing the eye; whether the texel's
// neighbours lie on one plane with it.
float3 depth_normal(int2 p, float3 c, out bool planar) {
    float3 l = seen_full(p + int2(-1, 0)), r = seen_full(p + int2(1, 0));
    float3 u = seen_full(p + int2(0, -1)), w = seen_full(p + int2(0, 1));
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(w.z - c.z) ? c - u : w - c;
    float bend = 0.01 * c.z;
    planar = abs((c.z - l.z) - (r.z - c.z)) < bend && abs((c.z - u.z) - (w.z - c.z)) < bend;
    float3 n = normalize(cross(dy, dx) + float3(0.0, 0.0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    return n;
}

// The deferred programs' normal (green, blue, alpha: a 24-bit word of two
// 12-bit octahedral halves, the first axis high), in their space (world).
// The same decoding as `crate::dlss::rr`'s.
float3 title_normal(float4 t) {
    uint3 b = uint3(round(saturate(t.gba) * 255.0));
    uint w = b.x | (b.y << 8) | (b.z << 16);
    float2 e = (float2(uint2(w >> 12, w & 0xfffu)) + 0.5) / 2047.5 - 1.0;
    float3 v = float3(e, 1.0 - abs(e.x) - abs(e.y));
    if (v.z < 0.0) {
        float2 s = float2(e.x >= 0.0 ? 1.0 : -1.0, e.y >= 0.0 ? 1.0 : -1.0);
        v.xy = (1.0 - abs(e.yx)) * s;
    }
    return normalize(v);
}

// The rotation from the G-buffer's space to the view: view = mul(Q, g).
float3x3 fit_rotation() {
    float3x3 q = (float3x3)0;
    [unroll] for (uint e = 0; e < 9; e++) q[e / 3][e % 3] = asfloat(fit[FIT_Q + e]);
    return q;
}

bool fit_holds() { return fit[FIT_VALID] != 0; }

// An orthonormal basis around n (Duff et al., "Building an Orthonormal
// Basis, Revisited", 2017).
void basis(float3 n, out float3 t, out float3 b) {
    float s = n.z >= 0.0 ? 1.0 : -1.0;
    float a = -1.0 / (s + n.z);
    float c = n.x * n.y * a;
    t = float3(1.0 + s * n.x * n.x * a, s * c, -s * n.x);
    b = float3(c, s + n.y * n.y * a, -n.y);
}

// Interleaved gradient noise (Jimenez 2014), moved on each frame.
float ign(float2 p) {
    p += 5.588238 * float(frame % 64u);
    return frac(52.9829189 * frac(dot(p, float2(0.06711056, 0.00583715))));
}

// Ray k's two numbers at texel g: the R2 sequence (Roberts 2018) from a
// per-texel, per-frame start.
float2 sample2(uint k, float2 g) {
    float2 start = float2(ign(g), ign(g.yx + float2(17.0, 59.0)));
    return frac(start + float2(0.7548776662, 0.5698402910) * float(k + 1u));
}

// A cosine-weighted direction around n from two numbers in [0, 1).
float3 cosine_dir(float3 n, float2 u) {
    float r = sqrt(u.x);
    float phi = 2.0 * PI * u.y;
    float3 t, b;
    basis(n, t, b);
    return normalize(t * (r * cos(phi)) + b * (r * sin(phi)) + n * sqrt(max(0.0, 1.0 - u.x)));
}

// Where rays start: off the surface by a little more far away.
float3 ray_origin(float3 p, float3 n) {
    return p + n * (0.03 + 0.003 * p.z);
}

void count(uint at, uint n) {
    if (n != 0) {
        uint ignored;
        stats.InterlockedAdd(at, n, ignored);
    }
}

// Whether texel g is one of those the counters sample.
bool counted(uint2 g) { return (g.x & 7u) == 0 && (g.y & 7u) == 0; }

// The light around as the stand-in found it at full-size texel p (`ambient.rs`
// GATHER): per channel a mean (w) and a direction (xyz), between the four
// points around, those at its own depth first.
void around(int2 p, float z, out float4 sr, out float4 sg, out float4 sb) {
    float2 g = (float2(p) + 0.5) / render_size() * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    sr = 0; sg = 0; sb = 0;
    float sum = 0;
    [unroll] for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float qz = seen_full(int2((float2(q) + 0.5) * render_size() / float2(PX, PY))).z;
        float2 b = float2((k & 1) != 0 ? f.x : 1 - f.x, (k >> 1) != 0 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(qz - z) / z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    sr /= sum; sg /= sum; sb /= sum;
}

// That light coming from direction d (view space), as the stand-in's raise
// takes it, with a share of the slow mean.
float3 from_around(float4 sr, float4 sg, float4 sb, float3 d) {
    float3 mean = float3(sr.w, sg.w, sb.w);
    float3 l = mean + 1.2 * float3(dot(sr.xyz, d), dot(sg.xyz, d), dot(sb.xyz, d));
    l = clamp(l, 0.2 * mean, 2.5 * mean);
    return lerp(l, cells[CELLS].rgb, mean_share);
}
