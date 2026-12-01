cbuffer FrameParams : register(b0) {
    uint u_width;
    uint u_height;
    uint u_marker_width;
    uint u_marker_height;
    uint u_track;
    uint u_frame_id;
    uint u_marker_word;
    uint u_is_idle;
};

float4 vs_main(uint vid : SV_VertexID) : SV_Position {
    // Fullscreen triangle covering [-1, 1] x [-1, 1] with CW screen-space winding.
    float2 pos = float2(
        (vid == 1u) ? 3.0 : -1.0,
        (vid == 2u) ? -3.0 : 1.0
    );
    return float4(pos, 0.0, 1.0);
}

uint hash32(uint x) {
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    x ^= x >> 16;
    return x;
}

uint bounce_pos(uint origin, uint vel, uint neg_dir, uint frame_id, uint span) {
    if (span == 0u) {
        return 0u;
    }
    uint period = span * 2u;
    uint delta = (frame_id * vel) % period;
    uint phase = (neg_dir != 0u)
        ? ((origin + period - delta) % period)
        : ((origin + delta) % period);
    return (phase > span) ? (period - phase) : phase;
}

float3 track1_palette(uint idx) {
    idx &= 7u;
    if (idx == 0u) return float3(24.0, 58.0, 122.0);
    if (idx == 1u) return float3(28.0, 148.0, 142.0);
    if (idx == 2u) return float3(224.0, 152.0, 42.0);
    if (idx == 3u) return float3(196.0, 56.0, 74.0);
    if (idx == 4u) return float3(46.0, 162.0, 92.0);
    if (idx == 5u) return float3(128.0, 72.0, 186.0);
    if (idx == 6u) return float3(68.0, 92.0, 118.0);
    return float3(212.0, 188.0, 64.0);
}

float3 track2_bars(uint idx) {
    idx %= 7u;
    if (idx == 0u) return float3(216.0, 216.0, 216.0);
    if (idx == 1u) return float3(214.0, 206.0, 36.0);
    if (idx == 2u) return float3(36.0, 204.0, 212.0);
    if (idx == 3u) return float3(44.0, 188.0, 64.0);
    if (idx == 4u) return float3(198.0, 52.0, 194.0);
    if (idx == 5u) return float3(208.0, 44.0, 48.0);
    return float3(44.0, 68.0, 214.0);
}

float3 sample_track1_bg(uint x, uint y, uint w, uint h) {
    uint tx = (x * 8u) / w;
    uint ty = (y * 6u) / h;
    float3 pal = track1_palette(tx + ty * 3u);

    float u_grad = (float)((x * 255u) / w);
    float v_grad = (float)((y * 255u) / h);

    float3 rgb = float3(
        (pal.r + u_grad) * 0.5,
        (pal.g + (u_grad + v_grad) * 0.5) * 0.5,
        (pal.b + (255.0 - v_grad)) * 0.5
    );

    if ((x & 63u) < 2u || (y & 63u) < 2u) {
        rgb += float3(44.0, 44.0, 44.0);
    }
    if (((x + y) % 48u) < 6u) {
        rgb += float3(26.0, -18.0, 34.0);
    }
    uint dx = (x & 255u);
    uint dy = (y & 255u);
    uint dist = (dx >= 128u ? dx - 128u : 128u - dx)
              + (dy >= 128u ? dy - 128u : 128u - dy);
    if ((dist & 15u) < 2u) {
        rgb += float3(-36.0, 28.0, -20.0);
    }

    float fine;
    if (((tx ^ ty) & 1u) == 0u) {
        fine = (((x ^ y) & 1u) == 0u) ? 16.0 : -16.0;
    } else if (((x + y * 2u) & 3u) == 0u) {
        fine = 20.0;
    } else {
        fine = -8.0;
    }
    rgb += fine;

    uint hval = hash32((x * 73856093u) ^ (y * 19349663u) ^ 0x93ac15d1u);
    float grain = ((float)(hval & 63u) - 31.5) * 0.75;
    rgb += grain;

    return clamp(rgb, 0.0, 255.0) / 255.0;
}

float3 sample_track2_bg(uint x, uint y, uint w, uint h) {
    float v_grad = (float)((y * 255u) / h);
    float3 rgb;
    if (y * 5u < h * 3u) {
        uint bar = (x * 7u) / w;
        float3 bcol = track2_bars(bar);
        float shift = (v_grad * 0.25) - 32.0;
        rgb = float3(bcol.r + shift, bcol.g - shift * 0.5, bcol.b + shift * 0.5);
    } else {
        uint col = (x * 12u) / w;
        uint row_band = (y * 10u) / h;
        float3 bcol = track2_bars(col * 3u + row_band);
        float inv_u = 255.0 - (float)((x * 255u) / w);
        rgb = float3(
            (bcol.r + inv_u) * 0.5,
            (bcol.g + v_grad) * 0.5,
            (bcol.b + (255.0 - v_grad)) * 0.5
        );
    }

    uint anti_diag = (x + h - y) % 56u;
    if (anti_diag < 7u) {
        rgb += float3(-32.0, 24.0, 38.0);
    }
    float xor_step = (float)((x ^ y) & 63u) - 32.0;
    rgb += float3(xor_step * 0.5, -xor_step * 0.3333, xor_step * 0.5);

    float hatch = ((((x + y) & 3u) == 0u) || (((x + h - y) & 3u) == 0u)) ? 18.0 : -12.0;
    rgb += hatch;

    uint hval = hash32((x * 83492791u) ^ (y * 2971215073u) ^ 0x51e784a2u);
    float grain = ((float)(hval & 63u) - 31.5) * 0.9;
    rgb += grain;

    return clamp(rgb, 0.0, 255.0) / 255.0;
}

bool sample_sprite(
    uint px, uint py,
    uint w, uint h,
    uint base_w, uint base_h,
    uint orig_num_x, uint orig_num_y,
    uint vel_x, uint neg_x,
    uint vel_y, uint neg_y,
    float3 base_rgb, float3 accent_rgb,
    uint seed,
    uint frame_id,
    out float3 out_rgb
) {
    uint max_w = max(4u, (w / 4u) & ~1u);
    uint max_h = max(4u, (h / 4u) & ~1u);
    uint sw = clamp(((base_w * w) / 3840u) & ~1u, 4u, max_w);
    uint sh = clamp(((base_h * h) / 2160u) & ~1u, 4u, max_h);

    uint span_x = (w > sw) ? (w - sw) : 0u;
    uint span_y = (h > sh) ? (h - sh) : 0u;
    uint ox = (orig_num_x * span_x) / 16u;
    uint oy = (orig_num_y * span_y) / 16u;

    uint sx = bounce_pos(ox, vel_x * 2u, neg_x, frame_id, span_x);
    uint sy = bounce_pos(oy, vel_y * 2u, neg_y, frame_id, span_y);

    if (px < sx || px >= sx + sw || py < sy || py >= sy + sh) {
        out_rgb = float3(0.0, 0.0, 0.0);
        return false;
    }

    uint lx = px - sx;
    uint ly = py - sy;
    bool is_border = (lx < 2u || lx + 2u >= sw || ly < 2u || ly + 2u >= sh);
    bool is_cross = (lx == sw / 2u || ly == sh / 2u);

    float3 rgb;
    if (is_border || is_cross) {
        rgb = accent_rgb;
    } else if (((lx + ly) & 7u) < 2u) {
        rgb = (base_rgb + accent_rgb) * 0.5;
    } else {
        rgb = base_rgb;
    }

    uint hval = hash32((lx * 2654435761u) ^ (ly * 2246822519u) ^ seed);
    float grain = ((float)(hval & 31u) - 15.5) * 0.5;
    out_rgb = clamp(rgb + grain, 0.0, 255.0) / 255.0;
    return true;
}

float4 ps_main(float4 pos : SV_Position) : SV_Target {
    uint px = (uint)pos.x;
    uint py = (uint)pos.y;

    // 1. Top-left 32-cell checked binary marker strip (always unoccluded).
    // Exact cell boundaries match floor(i * 16 * width / 640) = floor(i * width / 40).
    if (px < u_marker_width && py < u_marker_height) {
        uint cell = ((px + 1u) * 40u - 1u) / u_width;
        cell = min(cell, 31u);
        uint bit = (u_marker_word >> (31u - cell)) & 1u;
        float v = (bit != 0u) ? 1.0 : 0.0;
        return float4(v, v, v, 1.0);
    }

    // 2. Initial / idle background before start(): muted static pattern (invalid marker above).
    if (u_is_idle != 0u) {
        uint tile = ((px >> 5) ^ (py >> 5)) & 1u;
        float base = (tile != 0u) ? 0.14 : 0.10;
        return float4(base, base + 0.02, base + 0.05, 1.0);
    }

    uint w = u_width;
    uint h = u_height;
    uint fid = u_frame_id;
    float3 color;

    if (u_track == 1u) {
        // Scrolling high-detail background.
        uint scroll_x = (fid * 8u) % w;
        uint scroll_y = (fid * 6u) % h;
        uint sx = (px + scroll_x) % w;
        uint sy = (py + scroll_y) % h;
        color = sample_track1_bg(sx, sy, w, h);

        // Moving crisp vertical timebar for easy visual motion verification.
        uint bar_x = (fid * 12u) % w;
        if (px >= bar_x && px < bar_x + max(4u, w / 320u)) {
            color = lerp(color, float3(0.95, 0.92, 0.35), 0.75);
        }

        // Four independently bouncing textured foreground sprites.
        float3 sp;
        if (sample_sprite(px, py, w, h, 256u, 144u, 2u, 4u, 3u, 0u, 2u, 1u,
                          float3(228.0, 92.0, 54.0), float3(242.0, 236.0, 210.0), 0x1a2b3c4du, fid, sp)) {
            color = sp;
        }
        if (sample_sprite(px, py, w, h, 192u, 192u, 11u, 3u, 5u, 1u, 3u, 0u,
                          float3(38.0, 196.0, 178.0), float3(24.0, 34.0, 52.0), 0x2b3c4d5eu, fid, sp)) {
            color = sp;
        }
        if (sample_sprite(px, py, w, h, 320u, 96u, 5u, 12u, 7u, 0u, 2u, 0u,
                          float3(232.0, 196.0, 48.0), float3(46.0, 28.0, 86.0), 0x3c4d5e6fu, fid, sp)) {
            color = sp;
        }
        if (sample_sprite(px, py, w, h, 160u, 128u, 13u, 10u, 2u, 1u, 5u, 1u,
                          float3(168.0, 76.0, 224.0), float3(236.0, 240.0, 244.0), 0x4d5e6f70u, fid, sp)) {
            color = sp;
        }
    } else {
        // Track 2: opposite horizontal scroll + distinct mosaic/bar background.
        uint raw_x = (fid * 10u) % w;
        uint scroll_x = (raw_x == 0u) ? 0u : (w - raw_x);
        uint scroll_y = (fid * 8u) % h;
        uint sx = (px + scroll_x) % w;
        uint sy = (py + scroll_y) % h;
        color = sample_track2_bg(sx, sy, w, h);

        // Moving crisp horizontal timebar.
        uint bar_y = (fid * 9u) % h;
        if (py >= bar_y && py < bar_y + max(4u, h / 180u)) {
            color = lerp(color, float3(0.30, 0.92, 0.95), 0.75);
        }

        // Four independently bouncing textured foreground sprites.
        float3 sp;
        if (sample_sprite(px, py, w, h, 224u, 160u, 12u, 5u, 4u, 1u, 3u, 0u,
                          float3(52.0, 168.0, 234.0), float3(244.0, 224.0, 96.0), 0x8192a3b4u, fid, sp)) {
            color = sp;
        }
        if (sample_sprite(px, py, w, h, 288u, 112u, 3u, 11u, 6u, 0u, 2u, 1u,
                          float3(218.0, 62.0, 138.0), float3(28.0, 42.0, 48.0), 0x92a3b4c5u, fid, sp)) {
            color = sp;
        }
        if (sample_sprite(px, py, w, h, 176u, 176u, 9u, 8u, 3u, 1u, 7u, 1u,
                          float3(74.0, 212.0, 102.0), float3(240.0, 240.0, 244.0), 0xa3b4c5d6u, fid, sp)) {
            color = sp;
        }
        if (sample_sprite(px, py, w, h, 208u, 128u, 6u, 2u, 5u, 0u, 4u, 0u,
                          float3(236.0, 134.0, 44.0), float3(32.0, 36.0, 78.0), 0xb4c5d6e7u, fid, sp)) {
            color = sp;
        }
    }

    return float4(color, 1.0);
}
