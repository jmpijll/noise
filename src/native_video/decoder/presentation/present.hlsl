cbuffer PresentParams : register(b0) {
    uint u_tile_width;
    uint u_tile_height;
    uint u_left_ready;
    uint u_right_ready;
    uint u_marker_width;
    uint u_marker_height;
    uint u_idle_marker_word;
    uint u_color_mode;
    uint4 u_image_rect[2];
};

Texture2D<float> t_left_y : register(t0);
Texture2D<float2> t_left_uv : register(t1);
Texture2D<float> t_right_y : register(t2);
Texture2D<float2> t_right_uv : register(t3);
SamplerState s_linear : register(s0);

float4 vs_main(uint vid : SV_VertexID) : SV_Position {
    // Fullscreen triangle covering [-1, 1] x [-1, 1] with CW screen-space winding.
    float2 pos = float2(
        (vid == 1u) ? 3.0 : -1.0,
        (vid == 2u) ? -3.0 : 1.0
    );
    return float4(pos, 0.0, 1.0);
}

// Convert limited-range ITU-R BT.709 NV12 (Y in [16..235]/255, Cb/Cr in [16..240]/255)
// to full-range display-encoded RGB in [0, 1].
float3 bt709_limited_nv12_to_rgb(float y_norm, float2 cbcr_norm) {
    float y = (y_norm * 255.0 - 16.0) / 219.0;
    float cb = (cbcr_norm.x * 255.0 - 128.0) / 224.0;
    float cr = (cbcr_norm.y * 255.0 - 128.0) / 224.0;
    float r = y + 1.5748 * cr;
    float g = y - 0.187324 * cb - 0.468124 * cr;
    float b = y + 1.8556 * cb;
    return saturate(float3(r, g, b));
}

// Mapped P016 stores each 10-bit code in the ten most significant bits.
float3 picture_rgb(uint mode, float y, float2 uv) {
    if (mode == 0u || mode == 3u) {
        float3 rgb709 = bt709_limited_nv12_to_rgb(y, uv);
        if (mode == 0u) return rgb709;
        // SDR source on an HDR10 output, at the standard Windows 80-nit reference.
        float3 linear709 = pow(rgb709, 2.4);
        float3 wide = float3(dot(linear709,float3(.627404,.329282,.043314)),
                             dot(linear709,float3(.069097,.919540,.011363)),
                             dot(linear709,float3(.016392,.088013,.895595)));
        float3 p = pow(saturate(wide * .008), 0.1593017578125);
        return pow((0.8359375 + 18.8515625*p) / (1.0 + 18.6875*p),78.84375);
    }
    float yp = saturate((y * (65535.0/64.0) - 64.0) / 876.0);
    float2 c = (uv * (65535.0/64.0) - 512.0) / 896.0;
    float3 pq = saturate(yp.xxx + float3(1.4746*c.y, -0.16455313*c.x - 0.57135313*c.y, 1.8814*c.x));
    if (mode == 1u) return pq;
    // Inverse ST 2084, linear BT.2020 -> BT.709 and the same 203-nit
    // reference-white shoulder used in the independent CUDA readback.
    float3 p = pow(pq, 1.0/78.84375);
    float3 n = (10000.0/203.0) * pow(max(p-0.8359375, 0) / (18.8515625-18.6875*p), 1.0/0.1593017578125);
    float3 rgb = max(float3(dot(n,float3(1.6604910,-0.5876411,-0.0728499)),
                            dot(n,float3(-0.1245505,1.1328999,-0.0083494)),
                            dot(n,float3(-0.0181508,-0.1005789,1.1187297))), 0);
    float lum = dot(rgb,float3(0.2126,0.7152,0.0722));
    float v = 0.8*lum;
    float t = max(0,2.0*v-1.0);
    float mapped = v <= 0.5 ? v : 0.5+0.5*t/(1.0+t);
    rgb *= mapped/max(lum,1e-10);
    return pow(saturate(rgb/max(1.0,max(rgb.r,max(rgb.g,rgb.b)))),1.0/2.4);
}

float4 sample_idle_tile(uint lx, uint ly) {
    if (u_marker_width == 0u) return float4(0.0, 0.0, 0.0, 1.0);
    if (lx < u_marker_width && ly < u_marker_height) {
        uint cell = ((lx + 1u) * 40u - 1u) / u_tile_width;
        cell = min(cell, 31u);
        uint bit = (u_idle_marker_word >> (31u - cell)) & 1u;
        float v = (bit != 0u) ? 1.0 : 0.0;
        return float4(v, v, v, 1.0);
    }
    uint tile = ((lx >> 5) ^ (ly >> 5)) & 1u;
    float base = (tile != 0u) ? 0.12 : 0.09;
    return float4(base, base + 0.02, base + 0.04, 1.0);
}

float4 sample_picture(Texture2D<float> luma, Texture2D<float2> chroma,
                      uint2 tile_pixel, uint4 rect, uint mode) {
    if (any(tile_pixel < rect.xy) || any(tile_pixel >= rect.xy + rect.zw))
        return float4(0, 0, 0, 1);
    uint2 pixel = tile_pixel - rect.xy;
    if (mode == 1u || mode == 2u) {
        // NVDEC's P016 planes are co-sited 4:2:0. Use the same integer
        // source location for luma, chroma and the independent reference.
        uint w, h;
        luma.GetDimensions(w,h);
        uint2 source_pixel = pixel * uint2(w,h) / rect.zw;
        float y = luma.Load(int3(source_pixel,0));
        float2 c = chroma.Load(int3(source_pixel / 2u,0));
        return float4(picture_rgb(mode,y,c),1.0);
    }
    float2 uv = (float2(pixel) + 0.5) / float2(rect.zw);
    float y = luma.SampleLevel(s_linear,uv,0.0);
    float2 c = chroma.SampleLevel(s_linear,uv,0.0);
    return float4(picture_rgb(mode,y,c),1.0);
}

float4 ps_main(float4 pos : SV_Position) : SV_Target {
    uint px = (uint)pos.x;
    uint py = (uint)pos.y;
    bool is_right = (px >= u_tile_width);
    uint lx = is_right ? (px - u_tile_width) : px;
    uint ly = py;

    if (!is_right) {
        if (u_left_ready == 0u) {
            return sample_idle_tile(lx, ly);
        }
        return sample_picture(t_left_y,t_left_uv,uint2(lx,ly),u_image_rect[0],u_color_mode & 15u);
    } else {
        if (u_right_ready == 0u) {
            return sample_idle_tile(lx, ly);
        }
        return sample_picture(t_right_y,t_right_uv,uint2(lx,ly),u_image_rect[1],u_color_mode >> 4);
    }
}
