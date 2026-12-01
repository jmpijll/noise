#include <stdint.h>

// A warp samples each of a superblock's sixteen 16x16 regions. The point
// pattern includes odd/even rows and columns so periodic textures are less
// likely to alias than they would with a regularly spaced sampling grid.
extern "C" __global__ void flat_blocks(
    const uint8_t *surface, uint32_t pitch, uint32_t width, uint32_t height, int8_t *map, uint32_t texture_offset
) {
    const uint32_t x = blockIdx.x * 64 + (threadIdx.x & 3) * 16;
    const uint32_t y = blockIdx.y * 64 + (threadIdx.x >> 2) * 16;
    const uint32_t dx[] = {0, 14, 3, 15, 9, 5, 7, 1};
    const uint32_t dy[] = {0, 1, 12, 15, 5, 8, 10, 3};
    int low[3] = {1023, 1023, 1023};
    int high[3] = {0, 0, 0};

    const bool complete = x + 15 < width && y + 15 < height;
    if (complete) {
        for (int i = 0; i < 8; ++i) {
            const uint32_t sx = x + dx[i];
            const uint32_t sy = y + dy[i];
            const auto *luma = reinterpret_cast<const uint16_t *>(surface + pitch * sy);
            const auto *chroma = reinterpret_cast<const uint16_t *>(surface + pitch * (height + sy / 2));
            const int samples[3] = {luma[sx] >> 6, chroma[sx & ~1u] >> 6, chroma[sx | 1u] >> 6};
            for (int channel = 0; channel < 3; ++channel) {
                low[channel] = min(low[channel], samples[channel]);
                high[channel] = max(high[channel], samples[channel]);
            }
        }
    }

    const bool flat = high[0] - low[0] <= 2 && high[1] - low[1] <= 2 && high[2] - low[2] <= 2;
    constexpr unsigned mask = 0xffff;
    const unsigned valid_regions = __ballot_sync(mask, complete);
    const unsigned flat_regions = __ballot_sync(mask, complete && flat);
    if (threadIdx.x == 0) {
        // Mixed blocks retain ordinary CBR. The opt-in source-fidelity
        // profile shifts precision from wholly textured to wholly flat blocks.
        int offset = 0;
        if (valid_regions) {
            if (valid_regions == flat_regions) offset = -127;
            else if (!flat_regions) offset = static_cast<int>(texture_offset);
        }
        map[blockIdx.y * gridDim.x + blockIdx.x] = static_cast<int8_t>(offset);
    }
}
