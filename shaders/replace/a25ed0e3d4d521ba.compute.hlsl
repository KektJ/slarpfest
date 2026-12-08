// a25ed0e3d4d521ba, compute: WindNew:CS_ProjectionIteration, one Jacobi pass of the wind's pressure solve on a
// 4x4x4 tile of a 3-D texture (numthreads 64, 1, 1; dispatched about 10 times a frame).
//
// After NoneNameDev/SomeRandomGame bb956c5 ("Nikz", GPL-3.0-or-later; CREDITS.md), checked against and brought
// back to this translator's output for the program (`larp translate --only a25ed0e3d4d521ba`, wave32 and
// wave64). What it saves on the translation:
// - on a host of 32-lane waves the translation splits the console's one 64-lane wave in two and meets them
//   around the group-shared reads with 4 full barriers ("LDS meetings"); here one group barrier, between the
//   last write of the tile and the first read of a neighbour;
// - the 7 NaN tests (centre and six neighbours) the translation makes from the console's v_cmp_class, about
//   22 operations each: isnan().
//
// Per thread (t = (tx, ty, tz), the group's 4x4x4 place, flat index tx + 4 ty + 16 tz): p = 4 group + 1 + t.
// Group-shared memory holds the tile and a one-texel halo, 6x6x6 floats at 36 (x + 1) + 6 (y + 1) + (z + 1):
// each thread writes its own texel's x; with ty < 2 the y halo at (tx, -1 or 4, tz), else the x halo at
// (-1 or 4, tx, tz); with tz < 2 the z halo at (tx, ty, -1 or 4). A thread whose centre is NaN writes nothing
// more. Else each of the six neighbours, the centre where the neighbour is NaN, summed in the console's order
// (x+1 and x-1, then y+1, y-1, z+1, z-1), and p_new = (sum - h^2 centre.y) / 6 with h the float at byte 168
// of table +0x0's constants; a zero product is +0 (the console's legacy multiply). Stored to table +0x20's
// texture at p: (p_new, its own .y kept, p_new, p_new).
//
// The interface is the translation's: user data b0 space0, 8 dwords (5: the table); t252, t253 space1; table
// +0x0 a constant view read as raw bytes, +0x20 and +0x40 RWTexture3D<float4>.
#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

static const uint MAX_BYTE = 2147483584u;

groupshared float lds[216];

// The heap slot of the descriptor at byte `b` of the table (README "Descriptors"), unclamped.
uint table_entry(uint b) { return table_lists.Load(min(((ud[1].y + b) >> 5u) << 2u, MAX_BYTE)); }

uint lds_idx(int x, int y, int z) { return uint((x + 1) * 36 + (y + 1) * 6 + (z + 1)); }

// The float at `byte_off` of the constant view whose list dword is `e` (README "Descriptors": the heap view
// at e << 4 with the top bit set, else the raw view at slot e from its shift).
float table_cbv_f32(uint e, uint byte_off)
{
    bool in_heap = (e >> 31u) != 0u;
    ByteAddressBuffer buf = ResourceDescriptorHeap[in_heap ? HEAP_VIEW_SLOT : min(e, NULL_SLOT)];
    uint shift = in_heap ? (e << 4u) : view_shifts.Load(min(e, 2097151u) << 2u);
    uint at = byte_off + shift;
    return asfloat(buf.Load(min(at < shift ? byte_off : at, MAX_BYTE)));
}

[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint flat : SV_GroupIndex)
{
    int tx = int(flat & 3u);
    int ty = int((flat >> 2u) & 3u);
    int tz = int(flat >> 4u);

    int3 base = int3(group << 2u) + 1;
    int3 p = base + int3(tx, ty, tz);

    RWTexture3D<float4> src = ResourceDescriptorHeap[min(table_entry(64u), NULL_SLOT)];
    float4 centre = src.Load(p);
    lds[lds_idx(tx, ty, tz)] = centre.x;

    // The y halo (ty 0, 1) or the x halo (ty 2, 3): one texel a thread.
    int hx = ty < 2 ? tx : (ty < 3 ? -1 : 4);
    int hy = ty < 2 ? (ty == 0 ? -1 : 4) : tx;
    lds[lds_idx(hx, hy, tz)] = src.Load(base + int3(hx, hy, tz)).x;

    // The z halo: the 32 threads with tz < 2.
    if (tz < 2)
    {
        int hz = tz == 0 ? -1 : 4;
        lds[lds_idx(tx, ty, hz)] = src.Load(base + int3(tx, ty, hz)).x;
    }

    GroupMemoryBarrierWithGroupSync();

    if (isnan(centre.x))
        return;

    float xm = lds[lds_idx(tx - 1, ty, tz)];
    float xp = lds[lds_idx(tx + 1, ty, tz)];
    float ym = lds[lds_idx(tx, ty - 1, tz)];
    float yp = lds[lds_idx(tx, ty + 1, tz)];
    float zm = lds[lds_idx(tx, ty, tz - 1)];
    float zp = lds[lds_idx(tx, ty, tz + 1)];

    float sum = (isnan(xp) ? centre.x : xp) + (isnan(xm) ? centre.x : xm);
    sum += isnan(yp) ? centre.x : yp;
    sum += isnan(ym) ? centre.x : ym;
    sum += isnan(zp) ? centre.x : zp;
    sum += isnan(zm) ? centre.x : zm;

    float h = table_cbv_f32(table_entry(0u), 168u);
    float d = mad(-(h * h), centre.y, sum);
    float p_new = d == 0.0f ? 0.0f : d * (1.0f / 6.0f);

    RWTexture3D<float4> dst = ResourceDescriptorHeap[min(table_entry(32u), NULL_SLOT)];
    float kept_y = dst.Load(p).y;
    dst[p] = float4(p_new, kept_y, p_new, p_new);
}
