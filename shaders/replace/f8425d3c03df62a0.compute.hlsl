// dxc: -enable-16bit-types
//
// f8425d3c03df62a0, compute: native SM 6.2/6.6 FP16 64x64x64 tiled split-K GEMM
// (face neural network C += A * B, 16x16 threads per group, 4x4 FP16 outputs per thread, 16 KB LDS).
//
// Hand-written from the console's 555-instruction RDNA2 disassembly (offsets 0x0000-0x0d7c):
//   - Group size: [numthreads(16, 16, 1)]. Zero cross-lane ops (wave-size independent; native Wave32 on NVIDIA).
//   - Bindings (table at user-data dword 4 = ud[1].x via t252 space1):
//       +0x00 (dword  0, u8):  RWBuffer<uint16_t4> B (K x N, row-major, 4 f16 bits per R16G16B16A16_UINT element)
//       +0x20 (dword  8, u12): RWBuffer<uint16_t4> C (M x N, row-major, read-modify-write C += acc)
//       +0x40 (dword 16, u7):  RWBuffer<uint16_t4> A (M x K, row-major)
//       +0x60 (dword 24, b9):  CBV (32 bytes):
//           +0x00: c_off (in units of 8 halfs; c_base = c_off << 3)
//           +0x04: a_off (in units of 8 halfs; a_base = a_off << 3)
//           +0x08: b_off (in units of 8 halfs; b_base = b_off << 3)
//           +0x10: M (rows of A and C)
//           +0x14: K (inner dimension: cols of A, rows of B)
//           +0x18: N (cols of B and C)
//           +0x1c: k_block_idx (processes K slice [k_block_idx * 256, min(k_block_idx * 256 + 256, K)) in steps of 64)
//   - Coordinates:
//       row0 = group.x * 64 + tid.y * 4  (4 rows per thread: row0 + 0..3)
//       col0 = group.y * 64 + tid.x * 4  (4 cols per thread: col0 + 0..3, packed in one R16G16B16A16_UINT element)
//   - LDS (16 KB total, matching original 0x0000..0x3fff, 32-bit packed half2 pairs for 64-bit LDS/STS throughput):
//       lds_b[2048] (8 KB): 64 rows x 16 uint2 (64 x 64 halfs of B tile)
//       lds_a[2048] (8 KB): 64 rows x 16 uint2 (64 x 64 halfs of A tile)
//   - Inner dot4 reduction matches the console's exact FP16 instruction sequence and rounding per 4-element K-chunk:
//       t = half2(a1, a3) * half2(b1, b3)         // v_pk_mul_f16
//       p = fma(half2(a0, a2), half2(b0, b2), t)  // v_pk_fma_f16
//       s = p.x + p.y                             // v_add_f16
//       acc = s + acc                             // v_add_f16
//   - Epilogue: for each r in 0..3 where (row0 + r) < M && col0 < N, loads C[idx], adds acc[r] in FP16, stores back.
//   - Views: the title keeps the face network's tensors in R16G16B16A16_UINT buffers (crates/larp-shader/src/emit/halves.rs),
//     so RWBuffer<uint16_t4> with asfloat16/asuint16 reads and writes the title's views directly without unsigned twins.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };

ByteAddressBuffer table_lists : register(t252, space1);

static const uint MAX_BYTE = 2147483584u;
static const uint MAX_ELEMENT = 134217727u;

// 8 KB each = 16 KB total; each vec4 of 4 halfs occupies 2 consecutive uints (32-bit aligned).
groupshared uint lds_b[2048];
groupshared uint lds_a[2048];

uint pack_h2(uint16_t lo, uint16_t hi)
{
    return uint(lo) | (uint(hi) << 16u);
}

half2 unpack_h2(uint packed)
{
    return half2(asfloat16(uint16_t(packed)), asfloat16(uint16_t(packed >> 16u)));
}

uint table_entry(uint b)
{
    return WaveReadLaneFirst(table_lists.Load(min(((ud[1].x + b) >> 5u) << 2u, MAX_BYTE)));
}

ByteAddressBuffer cbv_view(uint e)
{
    return ResourceDescriptorHeap[min((e >> 31u) != 0u ? HEAP_VIEW_SLOT : e, NULL_SLOT)];
}

uint cbv_base(uint e)
{
    return (e >> 31u) != 0u ? (e << 4u) : 0u;
}

[WaveSize(32)]
[numthreads(16, 16, 1)]
void main(uint3 group : SV_GroupID, uint3 tid : SV_GroupThreadID)
{
    // 0x0024-0x0038: load CBV (+0x60), dimensions (+0x10..+0x1f), and C descriptor (+0x20).
    uint cb_entry = table_entry(0x60u);
    ByteAddressBuffer cbv = cbv_view(cb_entry);
    uint cb = cbv_base(cb_entry);

    uint4 dims = cbv.Load4(min(cb + 16u, MAX_BYTE));
    uint M = dims.x;           // s20
    uint K = dims.y;           // s21
    uint N = dims.z;           // s22
    uint k_block_idx = dims.w; // s23

    // 0x0044-0x0058: K-slice [k_start, k_end) in steps of 64.
    uint k_start = k_block_idx << 8u;
    uint k_end   = min(k_start + 256u, K);

    // 0x007c-0x00a0, 0x0b4c-0x0b60: thread output tile origin (4x4 FP16 block per thread).
    uint row0 = (group.x << 6u) + (tid.y << 2u);
    uint col0 = (group.y << 6u) + (tid.x << 2u);

    // 16 FP16 accumulators: 4 rows x 2 half2 pairs (lo = cols 0..1, hi = cols 2..3).
    half2 acc_lo[4] = { half2(0.0h, 0.0h), half2(0.0h, 0.0h), half2(0.0h, 0.0h), half2(0.0h, 0.0h) };
    half2 acc_hi[4] = { half2(0.0h, 0.0h), half2(0.0h, 0.0h), half2(0.0h, 0.0h), half2(0.0h, 0.0h) };

    [branch] if (k_start < k_end)
    {
        // 0x0060-0x0074, 0x0174-0x0178: A/B offsets and descriptors (+0x40, +0x00).
        uint2 ab_off = cbv.Load2(min(cb + 4u, MAX_BYTE));
        uint a_base = ab_off.x << 3u;
        uint b_base = ab_off.y << 3u;

        RWBuffer<uint16_t4> buf_b = ResourceDescriptorHeap[min(table_entry(0x00u), NULL_SLOT)];
        RWBuffer<uint16_t4> buf_a = ResourceDescriptorHeap[min(table_entry(0x40u), NULL_SLOT)];

        // Base dword index in LDS for row (tid.y * 4): (tid.y * 4) * 32 = tid.y << 7.
        // R-356: zero-byte-overhead XOR swizzle `col ^ ((row >> 2) & 1)` eliminates 2-way SM 12.0
        // LDS bank conflicts between half-warps (even vs odd tid.y) on A/B tile stores and A loads.
        uint lds_row_dw = tid.y << 7u;
        uint tid_x_dw = tid.x << 1u;
        uint swz_y = tid.y & 1u;
        uint store_lo_col = tid_x_dw ^ swz_y;
        uint store_hi_col = (tid_x_dw + 1u) ^ swz_y;

        // 0x0180-0x0b44: outer loop over 64-element K tiles.
        for (uint k_tile = k_start; k_tile < k_end; k_tile += 64u)
        {
            uint a_k  = k_tile + (tid.x << 2u);
            uint b_k0 = k_tile + (tid.y << 2u);

            // 0x0180-0x0320: load 64x64 tile of A into lds_a (4 rows x 4 halfs per thread).
            [unroll]
            for (uint r = 0u; r < 4u; ++r)
            {
                uint row = row0 + r;
                uint lo = 0u;
                uint hi = 0u;
                if (row < M && a_k < K)
                {
                    uint idx = min((a_k + row * K + a_base) >> 2u, MAX_ELEMENT);
                    uint16_t4 raw = buf_a[idx];
                    lo = pack_h2(raw.x, raw.y);
                    hi = pack_h2(raw.z, raw.w);
                }
                uint dst_row = lds_row_dw + (r << 5u);
                lds_a[dst_row + store_lo_col] = lo;
                lds_a[dst_row + store_hi_col] = hi;
            }

            // 0x02f8-0x04c8: load 64x64 tile of B into lds_b (4 rows x 4 halfs per thread).
            [unroll]
            for (uint r = 0u; r < 4u; ++r)
            {
                uint bk = b_k0 + r;
                uint lo = 0u;
                uint hi = 0u;
                if (bk < K && col0 < N)
                {
                    uint idx = min((bk * N + col0 + b_base) >> 2u, MAX_ELEMENT);
                    uint16_t4 raw = buf_b[idx];
                    lo = pack_h2(raw.x, raw.y);
                    hi = pack_h2(raw.z, raw.w);
                }
                uint dst_row = lds_row_dw + (r << 5u);
                lds_b[dst_row + store_lo_col] = lo;
                lds_b[dst_row + store_hi_col] = hi;
            }

            // 0x04d0-0x04d4
            GroupMemoryBarrierWithGroupSync();

            // 0x04d8-0x0b2c: accumulate 64 K-steps in 16 groups of 4 halfs.
            for (uint k_grp = 0u; k_grp < 16u; ++k_grp)
            {
                uint swz_k = k_grp & 1u;
                uint b_base_row = k_grp << 7u;
                uint b_lo_col = tid_x_dw ^ swz_k;
                uint b_hi_col = (tid_x_dw + 1u) ^ swz_k;
                half2 b0_lo = unpack_h2(lds_b[b_base_row +  0u + b_lo_col]);
                half2 b0_hi = unpack_h2(lds_b[b_base_row +  0u + b_hi_col]);
                half2 b1_lo = unpack_h2(lds_b[b_base_row + 32u + b_lo_col]);
                half2 b1_hi = unpack_h2(lds_b[b_base_row + 32u + b_hi_col]);
                half2 b2_lo = unpack_h2(lds_b[b_base_row + 64u + b_lo_col]);
                half2 b2_hi = unpack_h2(lds_b[b_base_row + 64u + b_hi_col]);
                half2 b3_lo = unpack_h2(lds_b[b_base_row + 96u + b_lo_col]);
                half2 b3_hi = unpack_h2(lds_b[b_base_row + 96u + b_hi_col]);

                half2 bc0_e = half2(b0_lo.x, b2_lo.x);
                half2 bc0_o = half2(b1_lo.x, b3_lo.x);
                half2 bc1_e = half2(b0_lo.y, b2_lo.y);
                half2 bc1_o = half2(b1_lo.y, b3_lo.y);
                half2 bc2_e = half2(b0_hi.x, b2_hi.x);
                half2 bc2_o = half2(b1_hi.x, b3_hi.x);
                half2 bc3_e = half2(b0_hi.y, b2_hi.y);
                half2 bc3_o = half2(b1_hi.y, b3_hi.y);

                uint k_dw = k_grp << 1u;
                uint a_lo_col = k_dw ^ swz_y;
                uint a_hi_col = (k_dw + 1u) ^ swz_y;

                [unroll]
                for (uint r = 0u; r < 4u; ++r)
                {
                    uint a_row = lds_row_dw + (r << 5u);
                    half2 a_lo = unpack_h2(lds_a[a_row + a_lo_col]);
                    half2 a_hi = unpack_h2(lds_a[a_row + a_hi_col]);
                    half2 ae = half2(a_lo.x, a_hi.x);
                    half2 ao = half2(a_lo.y, a_hi.y);

                    half2 p0 = mad(ae, bc0_e, ao * bc0_o);
                    half2 p1 = mad(ae, bc1_e, ao * bc1_o);
                    half2 p2 = mad(ae, bc2_e, ao * bc2_o);
                    half2 p3 = mad(ae, bc3_e, ao * bc3_o);

                    half2 s01 = half2(p0.x, p1.x) + half2(p0.y, p1.y);
                    half2 s23 = half2(p2.x, p3.x) + half2(p2.y, p3.y);

                    acc_lo[r] = s01 + acc_lo[r];
                    acc_hi[r] = s23 + acc_hi[r];
                }
            }

            // 0x0b30-0x0b34
            GroupMemoryBarrierWithGroupSync();
        }
    }

    // 0x0ba0-0x0d7c: read-modify-write C += acc.
    if (col0 < N)
    {
        uint c_base = cbv.Load(min(cb, MAX_BYTE)) << 3u;
        RWBuffer<uint16_t4> buf_c = ResourceDescriptorHeap[min(table_entry(0x20u), NULL_SLOT)];

        [unroll]
        for (uint r = 0u; r < 4u; ++r)
        {
            uint row = row0 + r;
            if (row < M)
            {
                uint idx = min((row * N + col0 + c_base) >> 2u, MAX_ELEMENT);
                half4 c_old = asfloat16(buf_c[idx]);
                half4 c_new = half4(c_old.xy + acc_lo[r], c_old.zw + acc_hi[r]);
                buf_c[idx] = asuint16(c_new);
            }
        }
    }
}
