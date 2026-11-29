// The traced estimate's screen-space passes (`crate::ambient::traced`),
// after `traced_common.hlsl`; one entry a `#define`. Our own code.

#ifdef KEEP
// The title's radiance cache, as it just wrote it.
RWTexture2D<float3> source : register(u0);
// The light the visible surfaces send out, at the estimate's size: four
// samples a texel, lamps and glints bounded as the stand-in's cells are.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void keep_radiance(uint3 at : SV_DispatchThreadID) {
    if (at.x >= gw || at.y >= gh) return;
    uint w, h;
    source.GetDimensions(w, h);
    float3 sum = 0;
    [unroll] for (uint k = 0; k < 4; k++) {
        float2 o = float2(k & 1u, k >> 1) * 0.5 + 0.25;
        uint2 p = min(uint2((float2(at.xy) + o) / gi_size() * float2(w, h)), uint2(w, h) - 1);
        float3 c = max(source[p], 0.0);
        c = any(isnan(c)) || any(isinf(c)) ? 0.0 : c;
        sum += c / max(1.0, dot(c, LUMA) / 20.0);
    }
    rad[at.xy] = float4(sum * 0.25, 1.0);
}
#endif

#ifdef FIT
groupshared float sums[64][10];

// The fit of the G-buffer's normals to the depth's (as `crate::dlss::rr`
// fits them), over every second texel each way.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void fit_gather(uint3 at : SV_DispatchThreadID, uint i : SV_GroupIndex) {
    float v[10] = { 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0 };
    int2 p = int2(at.xy) * 2;
    if (p.x < int(width) && p.y < int(height)) {
        float d = depth.Load(int3(p, 0));
        if (d > 0.0) {
            float3 c = seen_full(p);
            bool planar;
            float3 n = depth_normal(p, c, planar);
            if (planar && -dot(n, normalize(c)) > 0.2) {
                float3 g = title_normal(gnormals.Load(int3(p, 0)));
                [unroll] for (uint e = 0; e < 9; e++) v[e] = n[e / 3] * g[e % 3];
                v[9] = 1.0;
            }
        }
    }
    [unroll] for (uint f = 0; f < 10; f++) sums[i][f] = v[f];
    GroupMemoryBarrierWithGroupSync();
    for (uint s = 32; s > 0; s >>= 1) {
        if (i < s) {
            [unroll] for (uint h = 0; h < 10; h++) sums[i][h] += sums[i + s][h];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (i == 0) {
        [unroll] for (uint j = 0; j < 9; j++) {
            InterlockedAdd(fit[j], asuint(int(round(sums[0][j] * FIT_SCALE))));
        }
        InterlockedAdd(fit[FIT_COUNT], uint(sums[0][9]));
    }
}

float3x3 inverse_transpose(float3x3 m) {
    float3x3 c;
    c[0] = cross(m[1], m[2]);
    c[1] = cross(m[2], m[0]);
    c[2] = cross(m[0], m[1]);
    return c / dot(m[0], c[0]);
}

// The rotation: the orthogonal matrix nearest the sums (their polar
// factor), with a tenth of the last one's weight when it held.
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void fit_solve() {
    float3x3 sum = (float3x3)0;
    [unroll] for (uint a = 0; a < 9; a++) sum[a / 3][a % 3] = float(asint(fit[a])) / FIT_SCALE;
    uint n = fit[FIT_COUNT];
    [unroll] for (uint b = 0; b < 10; b++) fit[b] = 0;
    float size = sqrt(dot(sum[0], sum[0]) + dot(sum[1], sum[1]) + dot(sum[2], sum[2]));
    if (n < FIT_MIN_PIXELS || size <= 0.0) return;
    float3x3 m = sum / size;
    if (fit[FIT_VALID] != 0) m += 0.1 * fit_rotation();
    if (abs(determinant(m)) < 0.01) return;
    [loop] for (uint c = 0; c < 16; c++) m = 0.5 * (m + inverse_transpose(m));
    float agreement = (dot(m[0], sum[0]) + dot(m[1], sum[1]) + dot(m[2], sum[2])) / float(n);
    [unroll] for (uint o = 0; o < 9; o++) fit[FIT_Q + o] = asuint(m[o / 3][o % 3]);
    fit[FIT_VALID] = agreement > FIT_MIN_AGREEMENT ? 1u : 0u;
    fit[FIT_AGREEMENT] = asuint(agreement);
    fit[FIT_SOLVES] = fit[FIT_SOLVES] + 1;
}
#endif

#ifdef PREPARE
// Normal and distance at the estimate's size: the G-buffer's normal turned
// to the view where the fit holds and it faces the eye, else the depth's.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void prepare(uint3 at : SV_DispatchThreadID) {
    if (at.x >= gw || at.y >= gh) return;
    int2 p = full_of(at.xy);
    float d = depth.Load(int3(p, 0));
    if (d <= 0.0) {
        geo[at.xy] = float4(0.0, 0.0, -1.0, 0.0);
        return;
    }
    float3 c = seen_full(p);
    bool planar;
    float3 n = depth_normal(p, c, planar);
    if ((flags & HAS_GNORMALS) != 0 && fit_holds()) {
        float3 t = normalize(mul(fit_rotation(), title_normal(gnormals.Load(int3(p, 0)))));
        if (dot(t, -normalize(c)) > 0.05) n = t;
    }
    geo[at.xy] = float4(n, c.z);
}
#endif

#ifdef MARCH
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

// A few cosine-weighted rays a texel, marched through the depth at the
// estimate's size. A ray that meets a surface takes the light that surface
// sent out the frame before; one that leaves the screen, goes behind the
// eye or meets nothing takes the light around from its direction, or, where
// the hardware traces hit something there, a share of it.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void march(uint3 at : SV_DispatchThreadID) {
    if (at.x >= gw || at.y >= gh) return;
    uint2 g = at.xy;
    if (all(g == 0u)) count(ST_FRAMES, 1);
    float4 c = geo[g];
    if (c.w <= 0.0) {
        noisy[g] = float4(0.0, 0.0, 0.0, 1.0);
        return;
    }
    float2 gs = gi_size();
    float2 uv = (float2(g) + 0.5) / gs;
    float3 P = at_uv(uv, c.w);
    float3 n = c.xyz;
    float4 sr, sg, sb;
    around(full_of(g), c.w, sr, sg, sb);
    uint mask = (flags & HW_APPLY) != 0 ? hwmask[g] : 0u;
    float3 o = ray_origin(P, n);
    float3 sum = 0;
    float open = 0;
    uint hits = 0, left = 0;
    uint n_rays = max(rays, 1u);
    for (uint k = 0; k < n_rays; k++) {
        float3 d = cosine_dir(n, sample2(k, float2(g)));
        float L = max_dist;
        // Not past the near plane: what is behind the eye is not on screen.
        if (d.z < 0.0) L = min(L, 0.999 * (1.5 * near - o.z) / d.z);
        bool hit = false, gone = L <= 0.0;
        float3 got = 0;
        float jitter = ign(float2(g) + float2(k * 13u, k * 7u));
        for (uint i = 0; i < steps && !hit && !gone; i++) {
            float s = (float(i) + jitter) / float(steps);
            float t = L * s * s + 0.01;
            float3 q = o + d * t;
            float2 quv = to_uv(q);
            if (q.z <= near || any(quv < 0.0) || any(quv >= 1.0)) {
                gone = true;
                break;
            }
            uint2 qg = min(uint2(quv * gs), uint2(gw, gh) - 1);
            if (all(qg == g)) continue;
            float4 h = geo[qg];
            if (h.w <= 0.0) continue;
            float dz = q.z - h.w;
            if (dz > 0.0 && dz < thickness + 0.02 * h.w) {
                hit = true;
                // Its back seen: no light from it.
                float face = saturate((0.25 - dot(h.xyz, d)) * 2.0);
                float2 puv = quv;
                if ((flags & HAS_MOTION) != 0) {
                    int2 fp = min(int2(quv * render_size()), int2(width, height) - 1);
                    puv += motion.Load(int3(fp, 0)) * float2(mv_x, mv_y);
                    if (any(puv < 0.0) || any(puv >= 1.0)) puv = quv;
                }
                got = rad[min(uint2(puv * gs), uint2(gw, gh) - 1)].rgb * face;
            }
        }
        if (hit) {
            hits++;
        } else {
            float3 e = from_around(sr, sg, sb, d);
            if (((mask >> k) & 1u) != 0) {
                got = e * bounce;
            } else {
                got = e;
                open += 1.0;
            }
            if (gone) left++;
        }
        sum += got;
    }
    noisy[g] = float4(sum / float(n_rays), open / float(n_rays));
    if (counted(g)) {
        count(ST_RAYS, n_rays);
        count(ST_SCREEN_HITS, hits);
        count(ST_LEFT, left);
        count(ST_PIXELS, 1);
    }
}
#endif

#ifdef TEMPORAL
// This frame's rays added to the history where it is the same surface
// (reprojected by the title's motion; refused where depth or normal
// disagree), the history kept within a wide band of the neighbourhood.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void temporal(uint3 at : SV_DispatchThreadID) {
    if (at.x >= gw || at.y >= gh) return;
    uint2 g = at.xy;
    float4 c = geo[g];
    float4 cur = noisy[g];
    if (c.w <= 0.0) {
        hist[g] = float4(0.0, 0.0, 0.0, 0.0);
        vish[g] = float2(1.0, 0.0);
        return;
    }
    float2 gs = gi_size();
    float2 uv = (float2(g) + 0.5) / gs;
    float2 puv = uv;
    if ((flags & HAS_MOTION) != 0) puv += motion.Load(int3(full_of(g), 0)) * float2(mv_x, mv_y);
    float4 acc = 0;
    float vacc = 0;
    float wsum = 0;
    if ((flags & HISTORY) != 0 && all(puv >= 0.0) && all(puv < 1.0)) {
        float2 pp = puv * gs - 0.5;
        int2 p0 = int2(floor(pp));
        float2 f = pp - float2(p0);
        [unroll] for (int k = 0; k < 4; k++) {
            int2 q = p0 + int2(k & 1, k >> 1);
            if (any(q < 0) || q.x >= int(gw) || q.y >= int(gh)) continue;
            float4 h = geo_prev[q];
            float w = ((k & 1) != 0 ? f.x : 1 - f.x) * ((k >> 1) != 0 ? f.y : 1 - f.y);
            bool same = h.w > 0.0 && abs(h.w - c.w) < 0.08 * c.w + 0.05 && dot(h.xyz, c.xyz) > 0.6;
            w = same ? w : 0.0;
            acc += w * hist_prev[q];
            vacc += w * vish_prev[q].x;
            wsum += w;
        }
    }
    float3 before = 0;
    float len = 0, vis = 0;
    if (wsum > 0.05) {
        before = acc.rgb / wsum;
        len = acc.a / wsum;
        vis = vacc / wsum;
        if (len >= 4.0) {
            // The band: three deviations of the neighbourhood's luminance.
            float m1 = 0, m2 = 0;
            [unroll] for (int y = -1; y <= 1; y++) [unroll] for (int x = -1; x <= 1; x++) {
                uint2 q = uint2(clamp(int2(g) + int2(x, y), int2(0, 0), int2(gw, gh) - 1));
                float l = dot(noisy[q].rgb, LUMA);
                m1 += l;
                m2 += l * l;
            }
            m1 /= 9.0;
            float sigma = sqrt(max(m2 / 9.0 - m1 * m1, 0.0));
            float lb = dot(before, LUMA);
            float hi = m1 + 3.0 * sigma + 0.01;
            float lo = max(m1 - 3.0 * sigma, 0.0);
            if (lb > hi) before *= hi / lb;
            else if (lb < lo && lb > 1e-5) before *= lo / lb;
        }
    } else if (counted(g)) {
        count(ST_RESETS, 1);
    }
    len = min(len + 1.0, max_len);
    float a = 1.0 / len;
    hist[g] = float4(lerp(before, cur.rgb, a), len);
    vish[g] = float2(lerp(vis, cur.a, a), 0.0);
}
#endif

#ifdef SPATIAL
// A small filter that keeps to surfaces (depth and normal), wider where
// the history is short.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void spatial(uint3 at : SV_DispatchThreadID) {
    if (at.x >= gw || at.y >= gh) return;
    int2 g = int2(at.xy);
    float4 c = geo[g];
    float4 h0 = hist[g];
    if (c.w <= 0.0) {
        filtered[g] = float4(0.0, 0.0, 0.0, 1.0);
        return;
    }
    int step = h0.a < 8.0 ? 2 : 1;
    float3 sum = 0;
    float vsum = 0, wsum = 0;
    [unroll] for (int y = -2; y <= 2; y++) [unroll] for (int x = -2; x <= 2; x++) {
        int2 q = g + int2(x, y) * step;
        if (any(q < 0) || q.x >= int(gw) || q.y >= int(gh)) continue;
        float4 o = geo[q];
        if (o.w <= 0.0) continue;
        float w = exp(-float(x * x + y * y) / 4.5);
        w *= exp(-abs(o.w - c.w) / (0.03 * c.w + 0.02));
        float nd = saturate(dot(o.xyz, c.xyz));
        nd *= nd; nd *= nd; nd *= nd;
        w *= nd;
        sum += w * hist[q].rgb;
        vsum += w * vish[q].x;
        wsum += w;
    }
    filtered[g] = wsum > 1e-4 ? float4(sum / wsum, vsum / wsum) : float4(h0.rgb, vish[g].x);
}
#endif

#if defined(COMPOSE)
RWTexture2D<uint> light : register(u0);
float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}

// The estimate brought to full size (the four texels around, those of the
// pixel's own depth first) and written where the title's resolve wrote its
// diffuse light, in its units.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void compose(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float d = depth.Load(int3(p, 0));
    if (d <= 0.0) return;
    float z = view_z(d);
    float2 gs = gi_size();
    float2 gp = (float2(p) + 0.5) / render_size() * gs - 0.5;
    int2 g0 = int2(floor(gp));
    float2 f = gp - float2(g0);
    float4 sum = 0;
    float wsum = 0, best = 1e30;
    int2 nearest = clamp(g0, int2(0, 0), int2(gw, gh) - 1);
    [unroll] for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(gw, gh) - 1);
        float qz = geo[q].w;
        float off = abs(qz - z);
        if (off < best) { best = off; nearest = q; }
        float w = ((k & 1) != 0 ? f.x : 1 - f.x) * ((k >> 1) != 0 ? f.y : 1 - f.y);
        w *= exp(-off / (0.02 * z + 0.01));
        sum += w * filtered[q];
        wsum += w;
    }
    float4 gi = wsum > 1e-3 ? sum / wsum : filtered[nearest];
    float3 found = gi.rgb * strength;
    float3 written;
    if (show == SHOW_GI) {
        written = found;
    } else if (show == SHOW_AO) {
        written = gi.aaa;
    } else if (show == SHOW_HISTORY) {
        written = (hist[nearest].a / max(max_len, 1.0)).xxx;
    } else if (show == SHOW_HW) {
        float hit = float(countbits(hwmask[nearest])) / float(max(rays, 1u));
        written = float3(1.0 - hit, 1.0 - hit, 1.0 - hit);
    } else if (keep > 0.0) {
        // What the title's resolve left counts up to `keep` times the
        // estimate (its rays find nothing: the sky's light, unoccluded).
        float3 was = unpack(light[p]);
        float has = dot(was, LUMA);
        float top = max(dot(found, LUMA) * keep, 1e-6);
        was *= min(1.0, top / max(has, 1e-6));
        written = max(was, found);
    } else {
        written = found;
    }
    light[p] = pack(written);
}
#endif
