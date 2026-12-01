// Convert two adjacent rows of full-range B'G'R'A samples into limited-range
// BT.709 NV12. One thread owns every output sample for a 2x2 source block.
extern "C" __global__ void captured_bgra_to_nv12(
    const unsigned char* src, unsigned long long src_pitch,
    unsigned char* dst, unsigned long long dst_pitch,
    unsigned int width, unsigned int height) {
    const unsigned int x = 2 * (blockIdx.x * blockDim.x + threadIdx.x);
    const unsigned int y = 2 * (blockIdx.y * blockDim.y + threadIdx.y);
    if (x >= width || y >= height) return;
    float sum_b = 0.f, sum_r = 0.f, sum_y = 0.f;
    for (unsigned int row = 0; row < 2; row++) {
        const uchar4* pixels = (const uchar4*)(src + (y + row) * src_pitch) + x;
        unsigned char* luma = dst + (y + row) * dst_pitch + x;
        for (unsigned int col = 0; col < 2; col++) {
            const uchar4 rgb = pixels[col];
            const float value = 0.2126f * rgb.z + 0.7152f * rgb.y + 0.0722f * rgb.x;
            luma[col] = (unsigned char)__float2int_rn(16.f + (219.f / 255.f) * value);
            sum_r += rgb.z; sum_b += rgb.x; sum_y += value;
        }
    }
    unsigned char* uv = dst + ((unsigned long long)height + y / 2) * dst_pitch + x;
    uv[0] = (unsigned char)__float2int_rn(128.f + (sum_b - sum_y) * (224.f / (4.f * 255.f * 1.8556f)));
    uv[1] = (unsigned char)__float2int_rn(128.f + (sum_r - sum_y) * (224.f / (4.f * 255.f * 1.5748f)));
}

#include <cuda_fp16.h>

// scRGB uses linear BT.709 primaries with 1.0 equal to 80 cd/m². Convert
// primaries before clipping so negative scRGB components can encode wide gamut.
__device__ static float encode_pq(float scrgb2020) {
    const float l = fminf(fmaxf(scrgb2020 * (80.f / 10000.f), 0.f), 1.f);
    const float p = powf(l, 2610.f / 16384.f);
    return powf((3424.f / 4096.f + (2413.f / 128.f) * p)
                / (1.f + (2392.f / 128.f) * p), 2523.f / 32.f);
}

__device__ static unsigned short p010_code(float code) {
    return (unsigned short)(__float2int_rn(code) << 6);
}

extern "C" __global__ void captured_scrgb_to_p010(
    const unsigned char* src, unsigned long long src_pitch,
    unsigned char* dst, unsigned long long dst_pitch,
    unsigned int width, unsigned int height) {
    const unsigned int x = 2 * (blockIdx.x * blockDim.x + threadIdx.x);
    const unsigned int y = 2 * (blockIdx.y * blockDim.y + threadIdx.y);
    if (x >= width || y >= height) return;
    float cb = 0.f, cr = 0.f;
    for (unsigned int row = 0; row < 2; row++) {
        const __half* rgba = (const __half*)(src + (y + row) * src_pitch) + 4 * x;
        unsigned short* luma = (unsigned short*)(dst + (y + row) * dst_pitch) + x;
        for (unsigned int col = 0; col < 2; col++, rgba += 4) {
            const float r = __half2float(rgba[0]);
            const float g = __half2float(rgba[1]);
            const float b = __half2float(rgba[2]);
            const float rp = encode_pq(.6274040f*r + .3292820f*g + .0433140f*b);
            const float gp = encode_pq(.0690970f*r + .9195400f*g + .0113630f*b);
            const float bp = encode_pq(.0163916f*r + .0880132f*g + .8955952f*b);
            const float yp = .2627f*rp + .6780f*gp + .0593f*bp;
            luma[col] = p010_code(64.f + 876.f * yp);
            cb += (bp - yp) / 1.8814f;
            cr += (rp - yp) / 1.4746f;
        }
    }
    unsigned short* uv = (unsigned short*)(dst + (height + y / 2) * dst_pitch) + x;
    uv[0] = p010_code(512.f + 224.f * cb);
    uv[1] = p010_code(512.f + 224.f * cr);
}
