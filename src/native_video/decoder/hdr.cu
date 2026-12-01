// Viewer-side HDR handling for NVDEC P016 surfaces (10-bit BT.2020 PQ,
// limited range, 4:2:0). Loaded at runtime from the checked-in PTX next to
// this file; regenerate it after any edit with:
//
//   nvcc --ptx -arch=compute_75 -O3 -o hdr.ptx hdr.cu
//
// The tone curve and colour constants mirror `hdr.rs` (`tone_curve`,
// `pq_to_nits`), which carries the unit tests. Keep both in step.
//
// Surface layout (cuvidMapVideoFrame64 with OutputFormat = P016 and the target
// size equal to the coded size): `height` rows of 16-bit luma at `pitch`
// bytes, followed directly by `height / 2` rows of interleaved 16-bit Cb,Cr.
// 10-bit samples are MSB-aligned (6 LSBs zero).

#define PQ_M1 0.1593017578125f
#define PQ_M2 78.84375f
#define PQ_C1 0.8359375f
#define PQ_C2 18.8515625f
#define PQ_C3 18.6875f

// HDR reference (graphics) white, BT.2408.
#define REFERENCE_WHITE_NITS 203.0f
// Linear SDR level per unit of reference white below the knee.
#define TONE_GAIN 0.8f
// SDR linear level where the shoulder starts.
#define TONE_KNEE 0.5f
// BT.1886 display with zero black level: V = L^(1/2.4).
#define DISPLAY_GAMMA 2.4f

// SMPTE ST 2084 EOTF: non-linear signal in [0,1] -> absolute cd/m^2.
__device__ float pq_to_nits(float e)
{
    e = fminf(fmaxf(e, 0.0f), 1.0f);
    float p = powf(e, 1.0f / PQ_M2);
    float num = fmaxf(p - PQ_C1, 0.0f);
    float den = PQ_C2 - PQ_C3 * p;
    return 10000.0f * powf(num / den, 1.0f / PQ_M1);
}

// Monotonic tone curve on luminance relative to reference white.
//   s = x * TONE_GAIN
//   y = s                                   for s <= TONE_KNEE
//   y = k + (1 - k) * t / (1 + t),
//       t = (s - k) / (1 - k)               for s >  TONE_KNEE
// Continuous with slope 1 at the knee, strictly increasing, and approaching
// 1.0 only asymptotically, so 400 and 1000 cd/m^2 stay distinct instead of
// clipping together at SDR white.
__device__ float tone_curve(float x)
{
    float s = fmaxf(x, 0.0f) * TONE_GAIN;
    if (s <= TONE_KNEE) {
        return s;
    }
    float t = (s - TONE_KNEE) / (1.0f - TONE_KNEE);
    return TONE_KNEE + (1.0f - TONE_KNEE) * t / (1.0f + t);
}

__device__ unsigned int encode8(float linear)
{
    float v = powf(fminf(fmaxf(linear, 0.0f), 1.0f), 1.0f / DISPLAY_GAMMA);
    return __float2uint_rn(v * 255.0f);
}

// Full-frame PQ BT.2020 -> SDR BT.709 conversion, one thread per pixel.
// Output is tightly packed RGBA8 (A = 255), `width * height` pixels.
extern "C" __global__ void pq_to_sdr(
    unsigned long long surface,
    unsigned int pitch,
    unsigned int width,
    unsigned int height,
    unsigned long long rgba)
{
    unsigned int x = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned int y = blockIdx.y * blockDim.y + threadIdx.y;
    if (x >= width || y >= height) {
        return;
    }
    const unsigned char* base = (const unsigned char*)surface;
    const unsigned short* luma = (const unsigned short*)(base + (size_t)y * pitch);
    const unsigned short* chroma =
        (const unsigned short*)(base + (size_t)(height + y / 2) * pitch) + (x & ~1u);

    // Limited-range 10-bit codes to normalised Y' in [0,1], Cb/Cr in [-0.5,0.5].
    float yp = ((float)(luma[x] >> 6) - 64.0f) / 876.0f;
    float cb = ((float)(chroma[0] >> 6) - 512.0f) / 896.0f;
    float cr = ((float)(chroma[1] >> 6) - 512.0f) / 896.0f;
    yp = fminf(fmaxf(yp, 0.0f), 1.0f);

    // BT.2020 non-constant-luminance Y'CbCr -> R'G'B' (Kr 0.2627, Kb 0.0593).
    float rp = yp + 1.4746f * cr;
    float gp = yp - 0.16455313f * cb - 0.57135313f * cr;
    float bp = yp + 1.8814f * cb;

    // PQ EOTF per component, then relative to reference white.
    float r = pq_to_nits(rp) / REFERENCE_WHITE_NITS;
    float g = pq_to_nits(gp) / REFERENCE_WHITE_NITS;
    float b = pq_to_nits(bp) / REFERENCE_WHITE_NITS;

    // Linear BT.2020 -> linear BT.709 primaries (D65); clip out-of-gamut negatives.
    float r7 = fmaxf( 1.6604910f * r - 0.5876411f * g - 0.0728499f * b, 0.0f);
    float g7 = fmaxf(-0.1245505f * r + 1.1328999f * g - 0.0083494f * b, 0.0f);
    float b7 = fmaxf(-0.0181508f * r - 0.1005789f * g + 1.1187297f * b, 0.0f);

    // Tone map BT.709 luminance and scale RGB by the same ratio (hue kept).
    float lum = 0.2126f * r7 + 0.7152f * g7 + 0.0722f * b7;
    float scale = lum > 0.0f ? tone_curve(lum) / lum : 0.0f;
    r7 *= scale;
    g7 *= scale;
    b7 *= scale;
    // Saturated highlights can exceed 1 in one channel: scale back uniformly.
    float peak = fmaxf(r7, fmaxf(g7, b7));
    if (peak > 1.0f) {
        r7 /= peak;
        g7 /= peak;
        b7 /= peak;
    }

    unsigned int packed = encode8(r7) | (encode8(g7) << 8) | (encode8(b7) << 16) | (255u << 24);
    ((unsigned int*)rgba)[(size_t)y * width + x] = packed;
}

// Tiny readback of 10-bit luma codes. `points` holds `count` (x, y) pairs.
extern "C" __global__ void gather_luma10(
    unsigned long long surface,
    unsigned int pitch,
    unsigned long long points,
    unsigned int count,
    unsigned long long out)
{
    unsigned int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i >= count) {
        return;
    }
    const unsigned int* p = (const unsigned int*)points;
    unsigned int x = p[2 * i];
    unsigned int y = p[2 * i + 1];
    const unsigned short* row =
        (const unsigned short*)((const unsigned char*)surface + (size_t)y * pitch);
    ((unsigned short*)out)[i] = row[x] >> 6;
}

// Tiny readback of converted RGBA8 pixels at the same points.
extern "C" __global__ void gather_rgba(
    unsigned long long rgba,
    unsigned int width,
    unsigned long long points,
    unsigned int count,
    unsigned long long out)
{
    unsigned int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i >= count) {
        return;
    }
    const unsigned int* p = (const unsigned int*)points;
    unsigned int x = p[2 * i];
    unsigned int y = p[2 * i + 1];
    ((unsigned int*)out)[i] = ((const unsigned int*)rgba)[(size_t)y * width + x];
}

// Tiny readback of the 10-bit Cb,Cr pair covering each luma point (4:2:0,
// co-sited with the even luma column and row pair). Packs Cb | Cr << 16.
extern "C" __global__ void gather_chroma10(
    unsigned long long surface,
    unsigned int pitch,
    unsigned int height,
    unsigned long long points,
    unsigned int count,
    unsigned long long out)
{
    unsigned int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i >= count) {
        return;
    }
    const unsigned int* p = (const unsigned int*)points;
    unsigned int x = p[2 * i];
    unsigned int y = p[2 * i + 1];
    const unsigned short* chroma =
        (const unsigned short*)((const unsigned char*)surface + (size_t)(height + y / 2) * pitch)
        + (x & ~1u);
    ((unsigned int*)out)[i] = (unsigned int)(chroma[0] >> 6) | ((unsigned int)(chroma[1] >> 6) << 16);
}
