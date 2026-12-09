// dxc: -enable-16bit-types
// 6318f669e4f17d65, pixel: full-screen post-process tonemap, bilateral local exposure,
// 3D LUT color grading, vignette, scotopic rod-vision tint, screen overlay, and blue-noise dither
// (paired with vs 7affbd5bbaa830f3 VS_PassthroughComposite_97148495_Wrapped).
//
// Hand-decompiled bit-exact native SM 6.6 + FP16 HLSL from the 5,952 B Xbox Series X RDNA2
// program (1,038 native instructions, offsets 0x0000-0x1688, FNV-1a 0xd615446948ff59d1):
// - Interface matches HostShader exactly:
//   * b0 space0: UserData (12 dwords: ud[2].x = Table 0, ud[2].y = Table 1)
//   * t252 space1: view table slot lists (SLOT_TABLES)
//   * t253 space1: raw buffer view byte shifts (SLOT_SHIFTS)
//   * s0..s2 space0: immediate SamplerState (s0 = point clamp, s1 = linear clamp, s2 = linear border/clamp)
//   * ResourceDescriptorHeap (TITLE_LIMIT = 606782u, HEAP_VIEW_SLOT = 606783u, NULL_SLOT = 999999u)
//   * ISG1: SV_Position (xyzw, noperspective, used xy), TEXCOORD0 (xyzw, linear, used xyz),
//     TEXCOORD1 (x, linear, used x)
//   * OSG1: SV_Target0 (xyzw, float4)
// - Optimizations (0 discard / Early-Z preserved, 0 WaveReadLaneFirst, 0 wave-sensitive gradients):
//   * Collapsed all CONSTANTS_CBV (0xC0000000) and BYTES_IN_HEAP / t253 diamonds into branchless
//     open_cbv() / open_raw() helpers with coalesced Load<float2/3/4> and Load2/4.
//   * Sunk depth SampleLevel + rcp into the uniform (use_lut_tonemap && lut_count >= 1) branch
//     where linear_depth is actually read.
//   * Gated the auto-exposure block (T1+0x000 Buffer<float4>, T1+0x100 Texture2D, 2x T1+0x1c0
//     Texture1D, 2x log2, exp2) on (!use_lut_tonemap), since ev_scale is dead on the LUT path.
//   * Deduplicated vignette falloff evaluation when both blur-blend and color-tint vignette are on,
//     deduplicated blue-noise (ix, iy, frame_slice) + frame_buf load across jittered bloom and final
//     dither, coalesced dual Buffer<float4>.Load(0) into one Load(0).xy, and hoisted 1D shaper slope
//     loads out of the 3-channel loop.
//   * Applied native FP16 (half / half3 / half4) strictly to lossless 8-bit/10-bit/f16-packed LDR
//     samples and final [0, 1] display-space blends (blue noise, LUT mask, overlay, final dither/luma),
//     keeping all HDR, depth, UV, ellipse, bilateral grid, log2/exp2, LUT coordinate, rational tonemap,
//     and sRGB OETF math in FP32.

cbuffer UserData : register(b0, space0)
{
    uint4 ud[3];
};

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer raw_shifts  : register(t253, space1);

SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);
SamplerState s2 : register(s2, space0);

#include "view_heap_layout.hlsli"
static const uint SHIFT_MASK_MAX = 2097151u;
static const uint MAX_BYTE_OFF   = 2147483584u;

uint table_word(uint tableBase, uint byteOff)
{
    return table_lists.Load(((tableBase + byteOff) >> 5u) << 2u);
}

uint table_slot(uint tableBase, uint byteOff)
{
    return min(table_word(tableBase, byteOff), NULL_SLOT);
}

ByteAddressBuffer open_raw(uint tableBase, uint byteOff, out uint baseOff)
{
    uint w = table_word(tableBase, byteOff);
    baseOff = raw_shifts.Load(min(w, SHIFT_MASK_MAX) << 2u);
    ByteAddressBuffer b = ResourceDescriptorHeap[min(w, NULL_SLOT)];
    return b;
}

ByteAddressBuffer open_cbv(uint tableBase, uint byteOff, out uint baseOff)
{
    uint w = table_word(tableBase, byteOff);
    bool inHeap = (w >> 31u) != 0u;
    baseOff = inHeap ? (w << 4u) : 0u;
    ByteAddressBuffer b = ResourceDescriptorHeap[min(inHeap ? HEAP_VIEW_SLOT : w, NULL_SLOT)];
    return b;
}

uint raw_addr(uint baseOff, uint off)
{
    uint s = off + baseOff;
    return min((s < baseOff) ? off : s, MAX_BYTE_OFF);
}

uint cbv_addr(uint baseOff, uint off)
{
    return min(baseOff + off, MAX_BYTE_OFF);
}

float med3_f(float a, float b, float c)
{
    return max(min(a, b), min(max(a, b), c));
}

float3 med3_f3(float3 a, float3 b, float3 c)
{
    return max(min(a, b), min(max(a, b), c));
}

float rec709_luma(float3 c)
{
    return mad(asfloat(0x3d93a92au), c.b, mad(asfloat(0x3e59999au), c.r, asfloat(0x3f372474u) * c.g));
}

float eval_vignette(float2 uv, ByteAddressBuffer cb6, uint cb6_base, float strength)
{
    float4 v250 = cb6.Load<float4>(cbv_addr(cb6_base, 0x250u));
    float4 v270 = cb6.Load<float4>(cbv_addr(cb6_base, 0x270u));
    float4 v280 = cb6.Load<float4>(cbv_addr(cb6_base, 0x280u));

    float2 d  = uv - v250.xy;
    float  rx = v250.z * mad(v270.y, d.y, v270.x * d.x);
    float  ry = v250.w * mad(v270.w, d.y, v270.z * d.x);
    float  t  = max(0.0f, v280.w * mad(rx, rx, mad(ry, ry, -v280.x)));

    float w;
    if (t < 1.0f)
    {
        w = 1.0f - exp2(-10.0f * t);
    }
    else
    {
        float tail = ((t - 1.0f) > 0.0f) ? exp2(10.0f * (t - 2.0f)) : 0.0f;
        w = asfloat(0x3f7f8034u) + tail;
    }
    return strength * w;
}

float eval_auto_ev(
    float L,
    bool use_auto_exp_buf,
    ByteAddressBuffer cb6,
    uint cb6_base,
    uint t1_base,
    float4 cb6_420)
{
    float ev;
    if (use_auto_exp_buf)
    {
        float  cb6_400 = cb6.Load<float>(cbv_addr(cb6_base, 0x400u));
        float4 cb6_3f0 = cb6.Load<float4>(cbv_addr(cb6_base, 0x3f0u));
        uint   cb6_40c = cb6.Load(cbv_addr(cb6_base, 0x40cu));
        float  cb6_404 = cb6.Load<float>(cbv_addr(cb6_base, 0x404u));

        ev = log2(cb6_400 * rcp(max(asfloat(0x358637bdu), L)));

        float curve_val;
        if (cb6_40c != 0u)
        {
            curve_val = cb6.Load<float>(cbv_addr(cb6_base, 0x408u));
        }
        else
        {
            float t = (med3_f(ev, cb6_3f0.x, cb6_3f0.y) - cb6_3f0.x) * rcp(cb6_3f0.y - cb6_3f0.x);
            Texture1D<float4> tex_exp_curve = ResourceDescriptorHeap[table_slot(t1_base, 0x1c0u)];
            curve_val = med3_f(tex_exp_curve.SampleLevel(s1, t, 0.0f).r, cb6_3f0.z, cb6_3f0.w);
        }
        ev = mad(cb6_404, curve_val, ev);
    }
    else
    {
        float4 p = cb6.Load<float4>(cbv_addr(cb6_base, 0x384u));
        ev = mad(p.x, asfloat(0x3f317218u) * log2(p.z + L), p.y + mad(p.w, L, -10.0f));
    }

    ev = med3_f(ev, cb6_420.x, cb6_420.y);
    float sgn = (ev != 0.0f) ? ((ev < 0.0f) ? -1.0f : 1.0f) : 0.0f;
    ev = med3_f(cb6_420.z + mad(cb6_420.w * abs(ev), sgn, ev), cb6_420.x, cb6_420.y);
    return ev;
}

float eval_shaper_1d(
    float c,
    float4 bounds,
    float2 scale,
    float2 slope,
    Texture1D<float4> tex_shaper)
{
    if (c < bounds.x)
    {
        return mad(slope.x, c - bounds.x, bounds.z);
    }
    if (c > bounds.y)
    {
        return mad(slope.y, c - bounds.y, bounds.w);
    }
    return tex_shaper.SampleLevel(s1, mad(scale.x, c, scale.y), 0.0f).r;
}

struct PSInput
{
    noperspective float4 pos : SV_Position;
    float4 tc0               : TEXCOORD0;
    float  tc1               : TEXCOORD1;
};

float4 main(PSInput input) : SV_Target0
{
    uint t0_base = ud[2].x;
    uint t1_base = ud[2].y;
    float2 uv    = input.tc0.xy;

    // Open primary post-process CBVs once (branchless legacy bit-31 decoding).
    uint cb6_base;
    ByteAddressBuffer cb6 = open_cbv(t1_base, 0x540u, cb6_base);

    uint cb9_base;
    ByteAddressBuffer cb9 = open_cbv(t1_base, 0x500u, cb9_base);

    // Uniform mode flags (0x00a4..0x013c).
    bool use_lut_tonemap  = (cb6.Load(cbv_addr(cb6_base, 0x514u)) != 0u);
    bool use_shaper_1d    = use_lut_tonemap && (cb6.Load(cbv_addr(cb6_base, 0x500u)) != 0u);
    bool use_auto_exp_buf = (cb6.Load(cbv_addr(cb6_base, 0x410u)) != 0u);

    // 1. Sample HDR scene + bloom overlay and composite (0x0154..0x01ac).
    Texture2D<float4> tex_scene = ResourceDescriptorHeap[table_slot(t1_base, 0x4c0u)];
    Texture2D<float4> tex_bloom = ResourceDescriptorHeap[table_slot(t1_base, 0x140u)];
    float3 scene = tex_scene.Sample(s1, uv).rgb;
    float4 bloom = tex_bloom.SampleLevel(s2, uv, 0.0f);
    float3 col   = mad(1.0f - bloom.a, scene, bloom.rgb);

    // 2. Vertical + horizontal 3-band screen-space color grading (0x0178..0x0450).
    float4 cb6_310   = cb6.Load<float4>(cbv_addr(cb6_base, 0x310u));
    float  min_clamp = cb6.Load<float>(cbv_addr(cb6_base, 0x320u));
    float4 g0        = cb6.Load<float4>(cbv_addr(cb6_base, 0x290u));
    float4 g1        = cb6.Load<float4>(cbv_addr(cb6_base, 0x2a0u));
    float4 g2        = cb6.Load<float4>(cbv_addr(cb6_base, 0x2b0u));
    float4 g3        = cb6.Load<float4>(cbv_addr(cb6_base, 0x2c0u));
    float4 h0        = cb6.Load<float4>(cbv_addr(cb6_base, 0x2d0u));
    float4 h1        = cb6.Load<float4>(cbv_addr(cb6_base, 0x2e0u));
    float4 h2        = cb6.Load<float4>(cbv_addr(cb6_base, 0x2f0u));
    float4 h3        = cb6.Load<float4>(cbv_addr(cb6_base, 0x300u));

    Texture2D<float4> tex_lut2d = ResourceDescriptorHeap[table_slot(t1_base, 0x080u)];

    // Vertical band (texel 2,0).
    float3 t2    = tex_lut2d.Load(int3(2, 0, 0)).rgb;
    float  ty_lo = saturate(g0.w + saturate(g3.y * uv.y));
    float  ty_hi = saturate(saturate(g3.x * saturate(uv.y - g1.w)) - g2.w);
    float3 yc0   = max(min_clamp, mad(g3.z, t2.r, g0.xyz));
    float3 yc1   = max(min_clamp, mad(g3.w, t2.g, g1.xyz));
    float3 yc2   = max(min_clamp, mad(h0.x, t2.b, g2.xyz));
    yc1          = mad(cb6_310.z, mad(yc2 + yc0, 0.5f, -yc1), yc1);
    float3 ya    = mad(yc1 - yc0, ty_lo, yc0);
    float3 yb    = mad(yc2 - yc1, ty_hi, yc1);
    float3 grade_y = mad(yb - ya, uv.y, ya);

    // Horizontal band (texel 3,0).
    float3 t3    = tex_lut2d.Load(int3(3, 0, 0)).rgb;
    float  tx_lo = saturate(h1.x + saturate(h3.z * uv.x));
    float  tx_hi = saturate(saturate(h3.y * saturate(uv.x - h2.x)) - h3.x);
    float3 xc0   = max(min_clamp, mad(h3.w,      t3.r, h0.yzw));
    float3 xc1   = max(min_clamp, mad(cb6_310.x, t3.g, h1.yzw));
    float3 xc2   = max(min_clamp, mad(cb6_310.y, t3.b, h2.yzw));
    xc1          = mad(cb6_310.w, mad(xc2 + xc0, 0.5f, -xc1), xc1);
    float3 xa    = mad(xc1 - xc0, tx_lo, xc0);
    float3 xb    = mad(xc2 - xc1, tx_hi, xc1);
    float3 grade_x = mad(xb - xa, uv.x, xa);

    col = (grade_y * col) * grade_x;

    // 3. Optional blur/DOF blend with vignette mask (0x039c, 0x0454..0x0554).
    float2 cb6_050 = cb6.Load<float2>(cbv_addr(cb6_base, 0x050u));
    bool   have_vig = false;
    float  cached_vig = 0.0f;

    if (asuint(cb6_050.x) != 0u)
    {
        float cb6_26c = cb6.Load<float>(cbv_addr(cb6_base, 0x26cu));
        float vig = 0.0f;
        if (asuint(cb6_26c) != 0u)
        {
            vig = eval_vignette(uv, cb6, cb6_base, cb6_26c);
            cached_vig = vig;
            have_vig = true;
        }
        float blend = saturate(mad(saturate(vig), cb6_050.y, cb6_050.x));
        Texture2D<float4> tex_blur = ResourceDescriptorHeap[table_slot(t1_base, 0x480u)];
        float3 blur = tex_blur.Sample(s1, uv).rgb;
        col = mad(blur - col, blend, col);
    }

    // 4. Exposure multiply + luma + inv_luma_factor (0x0558..0x0598).
    uint exp_shift;
    ByteAddressBuffer exp_buf = open_raw(t0_base, 0x080u, exp_shift);
    float exposure = asfloat(exp_buf.Load(raw_addr(exp_shift, 0u)));

    col *= exposure;
    float luma = rec709_luma(col);
    float inv_luma_factor = asfloat(0x3d23d70au) * rcp(asfloat(0x3d23d70au) + luma);

    // Auto-exposure (0x05a0..0x091c): ev_scale is only consumed when !use_lut_tonemap.
    float ev_scale = input.tc0.z;
    if (!use_lut_tonemap)
    {
        float2 raw_w;
        if (use_auto_exp_buf)
        {
            Buffer<float4> ae_buf = ResourceDescriptorHeap[table_slot(t1_base, 0x000u)];
            raw_w = ae_buf.Load(0).xy;
        }
        else
        {
            raw_w = cb6.Load<float2>(cbv_addr(cb6_base, 0x3e8u));
        }
        float w0 = saturate(raw_w.x);
        float w1 = saturate(raw_w.y);

        if (w0 != 0.0f || w1 != 0.0f)
        {
            Texture2D<float4> tex_local = ResourceDescriptorHeap[table_slot(t1_base, 0x100u)];
            float3 local_rgb  = tex_local.Sample(s1, uv).rgb * exposure;
            float  local_luma = rec709_luma(local_rgb);
            float2 cb6_434    = cb6.Load<float2>(cbv_addr(cb6_base, 0x434u));
            local_luma        = med3_f(local_luma, cb6_434.x, cb6_434.y);

            float4 cb6_420 = cb6.Load<float4>(cbv_addr(cb6_base, 0x420u));
            float ev0 = eval_auto_ev(local_luma, use_auto_exp_buf, cb6, cb6_base, t1_base, cb6_420);
            float ev_acc = mad(w0, ev0 - input.tc1, input.tc1);

            float ev1 = eval_auto_ev(luma, use_auto_exp_buf, cb6, cb6_base, t1_base, cb6_420);
            ev_acc = mad(w1, ev1 - ev_acc, ev_acc);
            ev_scale = exp2(ev_acc);
        }
    }

    // 5. Optional color-tint vignette (0x0920..0x09fc).
    float3 col_pre_tint = col;
    float3 col_tinted   = col;
    float4 cb6_260      = cb6.Load<float4>(cbv_addr(cb6_base, 0x260u));
    if (asuint(cb6_260.w) != 0u)
    {
        float vig = have_vig ? cached_vig : eval_vignette(uv, cb6, cb6_base, cb6_260.w);
        col_tinted = mad(mad(cb6_260.xyz, col, -col), vig, col);
    }

    // Shared blue-noise handle & cached sample (deduplicated across bloom jitter and final dither).
    Texture2DArray<half4> tex_bn = ResourceDescriptorHeap[table_slot(t0_base, 0x2a0u)];
    half  bn_dither = (half)0.0h;
    bool  have_bn   = false;

    float3 color;
    if (use_lut_tonemap)
    {
        // 6A.1 Local tone-mapping bilateral grid exposure (0x0a08..0x0b3c).
        float local_gain = 1.0f;
        if (cb6.Load(cbv_addr(cb6_base, 0x3c0u)) != 0u)
        {
            float  luma_pre = rec709_luma(col_pre_tint);
            float2 t4_gb    = tex_lut2d.Load(int3(4, 0, 0)).gb;
            float4 cb6_3c4  = cb6.Load<float4>(cbv_addr(cb6_base, 0x3c4u));

            float log_tc0z = log2(input.tc0.z);
            float log_luma = log2(luma_pre + asfloat(0x322bcc77u));
            float log_min  = log2(t4_gb.x + asfloat(0x322bcc77u));
            float log_max  = log2(t4_gb.y + asfloat(0x322bcc77u));

            float denom    = max(asfloat(0x322bcc77u), log_max - log_min);
            float z_coord  = mad(asfloat(0x3f780000u) * (log_luma - log_min), rcp(denom), asfloat(0x3c800000u));
            float log_ev   = log_tc0z + log_luma;

            Texture3D<float4> tex_bilateral = ResourceDescriptorHeap[table_slot(t1_base, 0x4a0u)];
            Texture2D<float4> tex_local2d   = ResourceDescriptorHeap[table_slot(t1_base, 0x3a0u)];
            float2 grid     = tex_bilateral.Sample(s1, float3(uv, z_coord)).rg;
            float  base2d   = tex_local2d.Sample(s1, uv).r;
            float  base_log = (grid.y < asfloat(0x3a83126fu)) ? base2d : (grid.x * rcp(grid.y));

            float detail_log = mad(cb6_3c4.w, base2d - base_log, base_log + log_tc0z);
            float shifted    = detail_log + asfloat(0x401e54e3u);
            float slope      = (shifted > 0.0f) ? cb6_3c4.y : cb6_3c4.x;
            float target_log = mad(slope, shifted, mad(cb6_3c4.z, log_ev - detail_log, asfloat(0xc01e54e3u) - log_ev));
            local_gain       = exp2(target_log);
        }

        // 6A.2 Blue-noise jittered bloom composite (0x0b40..0x0c3c).
        uint cb5_base;
        ByteAddressBuffer cb5 = open_cbv(t1_base, 0x520u, cb5_base);
        float2 inv_res = cb5.Load<float2>(cbv_addr(cb5_base, 0x040u));
        float2 cb6_040 = cb6.Load<float2>(cbv_addr(cb6_base, 0x040u));
        uint2  cb6_524 = cb6.Load2(cbv_addr(cb6_base, 0x524u));

        uint frame_shift;
        ByteAddressBuffer frame_buf = open_raw(t0_base, 0x0c0u, frame_shift);
        uint frame_slice = frame_buf.Load(raw_addr(frame_shift, 0x5f0u)) & 31u;

        int ix = int(input.pos.x) & 63;
        int iy = int(input.pos.y) & 63;
        half bn_xy = tex_bn.Load(int4(ix, iy, int(frame_slice), 0)).r;
        half bn_yx = tex_bn.Load(int4(iy, ix, int(frame_slice), 0)).r;
        bn_dither = bn_xy;
        have_bn = true;

        float2 jit_uv = mad(inv_res * cb6_040.y, mad(float2(bn_xy, bn_yx), 2.0f, -1.0f), uv);
        Texture2D<float4> tex_jit_bloom = ResourceDescriptorHeap[table_slot(t1_base, 0x4e0u)];
        float3 jit_bloom = tex_jit_bloom.Sample(s2, jit_uv).rgb * exposure;

        float3 hdr = max(0.0f, mad(cb6_040.x, jit_bloom, local_gain * col_tinted) * input.tc0.z);

        // 6A.3 Optional power/pivot curve (0x0c40..0x0c8c).
        if (cb6_524.x != 0u)
        {
            float2 cb6_51c = cb6.Load<float2>(cbv_addr(cb6_base, 0x51cu));
            float  inv_piv = rcp(cb6_51c.y);
            hdr = cb6_51c.y * exp2(cb6_51c.x * log2(hdr * inv_piv));
        }

        // 6A.4 Optional 1D shaper LUT per channel (0x0c90..0x0e78).
        if (use_shaper_1d)
        {
            float4 sh_bounds = cb6.Load<float4>(cbv_addr(cb6_base, 0x530u));
            float2 sh_scale  = cb6.Load<float2>(cbv_addr(cb6_base, 0x504u));
            float2 sh_slope  = cb6.Load<float2>(cbv_addr(cb6_base, 0x540u));
            Texture1D<float4> tex_shaper = ResourceDescriptorHeap[table_slot(t1_base, 0x2c0u)];

            hdr.r = eval_shaper_1d(hdr.r, sh_bounds, sh_scale, sh_slope, tex_shaper);
            hdr.g = eval_shaper_1d(hdr.g, sh_bounds, sh_scale, sh_slope, tex_shaper);
            hdr.b = eval_shaper_1d(hdr.b, sh_bounds, sh_scale, sh_slope, tex_shaper);
        }

        // 6A.5 Primary log-encoded 3D LUT (0x0e7c..0x0f04).
        float3 lut_uvw = mad(asfloat(0x3d8dda53u), log2(hdr + asfloat(0x3b4b7e21u)), asfloat(0x3f179ac4u));
        Texture3D<float4> tex_lut1 = ResourceDescriptorHeap[table_slot(t1_base, 0x240u)];
        float3 graded = tex_lut1.SampleLevel(s1, lut_uvw, 0.0f).rgb;

        // 6A.6 Optional depth-blended 2nd & 3rd 3D LUTs (0x0f08..0x1070).
        uint lut_shift;
        ByteAddressBuffer lut_buf = open_raw(t1_base, 0x060u, lut_shift);
        int lut_count = asint(lut_buf.Load(raw_addr(lut_shift, 0u)));

        if (lut_count >= 1)
        {
            // Sunk depth fetch + linearization (0x00f4..0x014c), only needed here.
            float2 cb6_008 = cb6.Load<float2>(cbv_addr(cb6_base, 0x008u));
            Texture2D<float4> tex_depth = ResourceDescriptorHeap[table_slot(t1_base, 0x400u)];
            float depth_raw    = tex_depth.SampleLevel(s0, uv, 0.0f).r;
            float linear_depth = cb6_008.x * rcp((cb6_008.y + 1.0f) - depth_raw);

            float3 uvw2 = mad(asfloat(0x3f783e10u), graded, asfloat(0x3c783e10u));
            Texture3D<float4> tex_lut2     = ResourceDescriptorHeap[table_slot(t1_base, 0x300u)];
            Texture2D<half4>  tex_lut_mask = ResourceDescriptorHeap[table_slot(t1_base, 0x460u)];
            float3 lut2     = tex_lut2.SampleLevel(s1, uvw2, 0.0f).rgb;
            half3  mask_rgb = tex_lut_mask.Sample(s1, uv).rgb;

            float4 d0 = asfloat(lut_buf.Load4(raw_addr(lut_shift, 0x10u)));
            float4 d1 = asfloat(lut_buf.Load4(raw_addr(lut_shift, 0x20u)));
            float2 d2 = asfloat(lut_buf.Load2(raw_addr(lut_shift, 0x30u)));

            float w_lut2_raw = (linear_depth < d0.z)
                ? saturate((linear_depth - d0.x) * d0.y)
                : saturate(mad(-d0.w, linear_depth - d0.z, 1.0f));
            float w_lut2 = saturate(w_lut2_raw + d1.x);
            graded = mad(lut2 - graded, w_lut2, graded);

            float3 uvw3 = mad(asfloat(0x3f783e10u), graded, asfloat(0x3c783e10u));
            Texture3D<float4> tex_lut3 = ResourceDescriptorHeap[table_slot(t1_base, 0x0c0u)];
            float3 lut3 = tex_lut3.SampleLevel(s1, uvw3, 0.0f).rgb;

            float w_lut3_raw = (linear_depth < d1.w)
                ? saturate((linear_depth - d1.y) * d1.z)
                : saturate(mad(-d2.x, linear_depth - d1.w, 1.0f));
            float w_lut3    = saturate(w_lut3_raw + d2.y);
            float mask_luma = mad(asfloat(0x3d93dd98u), float(mask_rgb.b),
                              mad(asfloat(0x3e59b3d0u), float(mask_rgb.r), asfloat(0x3f371759u) * float(mask_rgb.g)));
            graded = mad((lut3 - graded) * w_lut3, mask_luma, graded);
        }

        // 6A.7 Output 3D LUT (0x1070..0x1170).
        float lut_dim   = asfloat(cb6_524.y);
        float inv_dim   = rcp(lut_dim);
        float lut_scale = (lut_dim - 1.0f) * inv_dim;
        float lut_bias  = 0.5f * inv_dim;

        float3 lin = mad(asfloat(0x3e3851ecu), exp2(asfloat(0x41600000u) * (graded + asfloat(0xbed6358du))), asfloat(0x33d6bf95u));
        float3 uvw_out = mad(lut_scale, mad(asfloat(0x3d924925u), log2(lin), asfloat(0x3f18579au)), lut_bias);

        Texture3D<float4> tex_lut_out = ResourceDescriptorHeap[table_slot(t1_base, 0x3e0u)];
        color = tex_lut_out.SampleLevel(s1, uvw_out, 0.0f).rgb;
    }
    else
    {
        // 6B. Alternate rational filmic tonemapper (0x1174..0x1238).
        Buffer<float4> tm_buf = ResourceDescriptorHeap[table_slot(t1_base, 0x020u)];
        float3 p0 = tm_buf.Load(0).xyz;
        float4 p1 = tm_buf.Load(1);

        float3 x   = max(0.0f, col_tinted * ev_scale);
        float3 num = mad(mad(x, p0.x, p1.x), x, p1.y);
        float3 den = mad(mad(x, p0.x, p0.y), x, p1.z);
        color      = saturate(mad(num, rcp(den), -p1.w) * p0.z);
    }

    // 7. Optional 1D-LUT radial vignette color blend (0x1240..0x13a0).
    float4 cb6_220 = cb6.Load<float4>(cbv_addr(cb6_base, 0x220u));
    if (asuint(cb6_220.w) != 0u)
    {
        float4 cb6_210 = cb6.Load<float4>(cbv_addr(cb6_base, 0x210u));
        float4 cb6_230 = cb6.Load<float4>(cbv_addr(cb6_base, 0x230u));
        float4 cb6_240 = cb6.Load<float4>(cbv_addr(cb6_base, 0x240u));

        float2 d  = uv - cb6_210.xy;
        float  rx = cb6_210.z * mad(cb6_230.y, d.y, cb6_230.x * d.x);
        float  ry = cb6_210.w * mad(cb6_230.w, d.y, cb6_230.z * d.x);
        float  t  = saturate(mad(rx, rx, mad(ry, ry, -cb6_240.x)) * cb6_240.w);

        Texture1D<float4> tex_vig1d = ResourceDescriptorHeap[table_slot(t1_base, 0x0a0u)];
        float w = cb6_220.w * tex_vig1d.Sample(s1, t).a;
        float k = cb6_240.z;

        if (k > 1.0f)
        {
            color = color * rcp(k + color);
            float3 target = med3_f3(cb6_220.xyz, float3(0.0f, 0.0f, 0.0f), float3(0.5f, 0.5f, 0.5f));
            color = mad(target - color, w, color);
            color = (k * color) * rcp(max(asfloat(0x358637bdu), 1.0f - color));
        }
        else
        {
            color = mad(cb6_220.xyz - color, w, color);
        }
    }

    // 8. sRGB / OETF encoding when !use_lut_tonemap (0x13a0..0x1428).
    if (!use_lut_tonemap)
    {
        float  lin_slope = cb9.Load<float>(cbv_addr(cb9_base, 0x02cu));
        float4 oetf      = cb9.Load<float4>(cbv_addr(cb9_base, 0x030u));
        float3 lin_out   = lin_slope * color;
        float3 pow_out   = mad(exp2(oetf.x * log2(color)), oetf.y, -oetf.z);
        color = select(color < asfloat(0x3b4d2e1cu), lin_out, pow_out);
    }

    // 9. Scotopic / rod-vision night tint blend (0x1428..0x14f8).
    float4 cb6_450 = cb6.Load<float4>(cbv_addr(cb6_base, 0x450u));
    float2 cb6_460 = cb6.Load<float2>(cbv_addr(cb6_base, 0x460u));
    float4 cb6_480 = cb6.Load<float4>(cbv_addr(cb6_base, 0x480u));

    float X = mad(asfloat(0x3e248e8au), color.b, mad(asfloat(0x3ea617c2u), color.g, asfloat(0x3f03d07du) * color.r));
    float Y = mad(asfloat(0x3d837b4au), color.b, mad(asfloat(0x3f2b9f56u), color.g, asfloat(0x3e87e282u) * color.r));
    float Z = mad(asfloat(0x3f59b3d0u), color.b, mad(asfloat(0x3dff9724u), color.g, asfloat(0x3ccb295fu) * color.r));

    float Xc  = max(asfloat(0x3c23d70au), X);
    float Yc  = max(0.0f, Y);
    float Zc  = max(0.0f, Z);
    float rod = cb6_450.w * (mad(mad(Zc + Yc, rcp(Xc), 1.0f), asfloat(0x3faa3d71u), asfloat(0xbfd70a3du)) * Yc);
    float sc_blend = saturate(mad(inv_luma_factor, cb6_460.x, cb6_460.y));
    color = mad(mad(rod, cb6_450.xyz, -color), sc_blend, color);

    // 10. Optional screen overlay texture blend (0x14f8..0x159c).
    if (asuint(cb6_480.w) != 0u)
    {
        float4 cb6_490 = cb6.Load<float4>(cbv_addr(cb6_base, 0x490u));
        float2 d = (uv - 0.5f) * cb6_480.z;
        float2 uv_ov;
        uv_ov.x = mad(d.x, rcp(mad(cb6_490.z - cb6_490.w, uv.y, cb6_490.w)), 0.5f - cb6_480.x);
        uv_ov.y = mad(d.y, rcp(mad(cb6_490.y - cb6_490.x, uv.x, cb6_490.x)), 0.5f - cb6_480.y);

        Texture2D<half4> tex_overlay = ResourceDescriptorHeap[table_slot(t1_base, 0x420u)];
        half3 ov = tex_overlay.Sample(s1, uv_ov).rgb;
        color = float3(mad(half(cb6_480.w), ov - half3(color), half3(color)));
    }

    // 11. Final luma, blue-noise dithering, optional saturate, and output (0x159c..0x1680).
    float out_luma = rec709_luma(color);

    if (!have_bn)
    {
        uint frame_shift;
        ByteAddressBuffer frame_buf = open_raw(t0_base, 0x0c0u, frame_shift);
        uint frame_slice = frame_buf.Load(raw_addr(frame_shift, 0x5f0u)) & 31u;
        uint ux = uint(input.pos.x) & 63u;
        uint uy = uint(input.pos.y) & 63u;
        bn_dither = tex_bn.Load(int4(int(ux), int(uy), int(frame_slice), 0)).r;
    }

    float dither      = mad(float(bn_dither), 2.0f, -1.0f);
    uint  dither_mode = cb9.Load(cbv_addr(cb9_base, 0x00cu));
    float3 dither_amp = cb6.Load<float3>(cbv_addr(cb6_base, 0x180u));

    if (dither_mode != 0u)
    {
        float sgn = (dither != 0.0f) ? ((dither < 0.0f) ? -1.0f : 1.0f) : 0.0f;
        dither = (1.0f - sqrt(1.0f - abs(dither))) * sgn;
    }

    color = mad(dither_amp, dither, color);
    float4 out_val = float4(color, out_luma);
    if (dither_mode == 0u)
    {
        out_val = saturate(out_val);
    }
    return out_val;
}
