// 53bf43a0abccda0e, compute: postfx:CS_DepthUpscale, the furthest of each 2x2 of depth texels to one texel of
// a smaller target (numthreads 8, 8, 1; one thread a texel).
//
// After NoneNameDev/SomeRandomGame bb956c5 ("Nikz", GPL-3.0-or-later; CREDITS.md), checked against and brought
// back to this translator's output for the program (`larp translate --only 53bf43a0abccda0e`). The translation
// already takes the maximum with native FMax; what this file leaves out of it is the console's legacy-multiply
// test for a zero operand on the two texture coordinates, which cannot be taken (x + 0.5 >= 0.5, and 1 / w for
// a width w of at most 2^32 is above 0).
//
// Per thread: x = 8 group + tid; the target's size (w, h) the first two dwords of table +0x40's constants; a
// thread past it stores nothing. uv = (x + 0.5) * (1 / size), as the console computes it; the four depths
// GatherRed gives at uv from table +0x0's texture with immediate sampler s0, and their maximum (taken in the
// console's order) stored to all four channels of table +0x20's target at x.
//
// The interface is the translation's: user data b0 space0, 8 dwords (5: the table); t252 space1; s0 space0;
// table +0x0 Texture2D<float4>, +0x20 RWTexture2D<float4>, +0x40 a constant view read as raw bytes.
#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };

ByteAddressBuffer table_lists : register(t252, space1);
SamplerState s0 : register(s0, space0);

static const uint MAX_BYTE = 2147483584u;

// The heap slot of the descriptor at byte `b` of the table (README "Descriptors"), unclamped.
uint table_entry(uint b) { return table_lists.Load(min(((ud[1].y + b) >> 5u) << 2u, MAX_BYTE)); }

[numthreads(8, 8, 1)]
void main(uint3 group : SV_GroupID, uint3 tid : SV_GroupThreadID)
{
    uint2 px = (group.xy << 3u) + tid.xy;

    // The constant view (README "Descriptors": the heap view at e << 4 with the top bit set, else byte 0 of
    // the raw view at slot e; the translation adds no shift here).
    uint e = table_entry(64u);
    bool in_heap = (e >> 31u) != 0u;
    ByteAddressBuffer constants = ResourceDescriptorHeap[in_heap ? HEAP_VIEW_SLOT : min(e, NULL_SLOT)];
    uint2 size = constants.Load2(min(in_heap ? (e << 4u) : 0u, MAX_BYTE));
    if (px.x >= size.x || px.y >= size.y)
        return;

    float2 uv = (float2(px) + 0.5f) * (1.0f / float2(size));
    Texture2D<float4> depth = ResourceDescriptorHeap[min(table_entry(0u), NULL_SLOT)];
    float4 g = depth.GatherRed(s0, uv);
    float m = max(max(max(g.x, g.y), g.z), g.w);

    RWTexture2D<float4> target = ResourceDescriptorHeap[min(table_entry(32u), NULL_SLOT)];
    target[px] = float4(m, m, m, m);
}
