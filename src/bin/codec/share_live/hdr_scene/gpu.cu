// GPU twin of `HdrScene::render`: composes one P010 frame straight into a
// pitched surface (`height` luma rows, then `height / 2` interleaved UV rows,
// both at `pitch` bytes). Every sample is chosen in the CPU stamp order
// (background, sprites in order, patches, marker), so output is bit-exact.
// Regenerate the PTX after any edit with:
//
//   nvcc --ptx -arch=compute_75 -O3 -o gpu.ptx gpu.cu
//
// The descriptor layout must match `Desc` in gpu.rs exactly.

#define MAX_SPRITES 4
#define PATCHES 6
#define MARKER_CELLS 32
#define NEUTRAL_UV (512u << 6)

struct Sprite {
    unsigned long long y;   // sprite luma, w * h samples
    unsigned long long uv;  // sprite UV, w * (h / 2) samples
    unsigned int w, h, x, y0;
};

struct Patch {
    unsigned long long row;  // x1 - x0 luma samples
    unsigned int x0, x1, y0, y1;
    unsigned int uv_x0, uv_x1, uv_y0, uv_y1;  // in u16 samples / UV rows
};

struct Desc {
    unsigned long long bg_y;
    unsigned long long bg_uv;
    unsigned long long marker_zero;
    unsigned long long marker_one;
    unsigned int width, height, scroll_x, scroll_y;
    unsigned int sprite_count, marker_height, uv_marker_width, uv_marker_height;
    unsigned int word, marker_width, reserved0, reserved1;
    unsigned int marker_x[MARKER_CELLS + 1];
    unsigned int reserved2;
    Sprite sprites[MAX_SPRITES];
    Patch patches[PATCHES];
};

extern "C" __global__ void compose_p010(
    unsigned long long desc_ptr,
    unsigned long long surface,
    unsigned long long pitch)
{
    const Desc* d = (const Desc*)desc_ptr;
    unsigned int x = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned int row = blockIdx.y * blockDim.y + threadIdx.y;
    unsigned int w = d->width, h = d->height;
    if (x >= w || row >= h + h / 2) {
        return;
    }
    unsigned short v;
    if (row < h) {
        unsigned int sy = (row + d->scroll_y) % h;
        unsigned int sx = (x + d->scroll_x) % w;
        v = ((const unsigned short*)d->bg_y)[(size_t)sy * w + sx];
        for (unsigned int i = 0; i < d->sprite_count; ++i) {
            const Sprite* s = &d->sprites[i];
            if (x >= s->x && x < s->x + s->w && row >= s->y0 && row < s->y0 + s->h) {
                v = ((const unsigned short*)s->y)[(size_t)(row - s->y0) * s->w + (x - s->x)];
            }
        }
        for (unsigned int i = 0; i < PATCHES; ++i) {
            const Patch* p = &d->patches[i];
            if (x >= p->x0 && x < p->x1 && row >= p->y0 && row < p->y1) {
                v = ((const unsigned short*)p->row)[x - p->x0];
            }
        }
        if (row < d->marker_height && x < d->marker_width) {
            for (unsigned int c = 0; c < MARKER_CELLS; ++c) {
                if (x >= d->marker_x[c] && x < d->marker_x[c + 1]) {
                    unsigned long long cell =
                        (d->word >> (31 - c)) & 1u ? d->marker_one : d->marker_zero;
                    v = ((const unsigned short*)cell)[x - d->marker_x[c]];
                }
            }
        }
    } else {
        unsigned int r = row - h;
        unsigned int uv_h = h / 2;
        unsigned int sr = (r + d->scroll_y / 2) % uv_h;
        unsigned int sx = (x + d->scroll_x) % w;
        v = ((const unsigned short*)d->bg_uv)[(size_t)sr * w + sx];
        for (unsigned int i = 0; i < d->sprite_count; ++i) {
            const Sprite* s = &d->sprites[i];
            unsigned int r0 = s->y0 / 2;
            if (x >= s->x && x < s->x + s->w && r >= r0 && r < r0 + s->h / 2) {
                v = ((const unsigned short*)s->uv)[(size_t)(r - r0) * s->w + (x - s->x)];
            }
        }
        for (unsigned int i = 0; i < PATCHES; ++i) {
            const Patch* p = &d->patches[i];
            if (x >= p->uv_x0 && x < p->uv_x1 && r >= p->uv_y0 && r < p->uv_y1) {
                v = NEUTRAL_UV;
            }
        }
        if (r < d->uv_marker_height && x < d->uv_marker_width) {
            v = NEUTRAL_UV;
        }
    }
    *(unsigned short*)((unsigned char*)surface + (size_t)row * pitch + (size_t)x * 2) = v;
}
