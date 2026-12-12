// SV_Position refers to the output pixel centre even within a tile viewport.
// The input halo supplies both bilinear samples on either side of a tile seam.
Texture2D<float4> source_strip : register(t0);
SamplerState bilinear : register(s0);
cbuffer Params : register(b0) {
    float2 source_size;
    float2 target_size;
    float2 strip_origin;
    float2 strip_size;
}
float4 vs_main(uint i : SV_VertexID) : SV_Position {
    float2 uv = float2((i << 1) & 2, i & 2);
    return float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
}
float4 ps_main(float4 screen : SV_Position) : SV_Target {
    float2 centre = clamp(screen.xy * source_size / target_size, 0.5, source_size - 0.5);
    return source_strip.SampleLevel(bilinear, (centre - strip_origin) / strip_size, 0);
}
float3 linear_to_srgb(float3 c) {
    float3 lo = c * 12.92;
    float3 hi = 1.055 * pow(max(c, 0.0), 1.0 / 2.4) - 0.055;
    return lerp(lo, hi, step(0.0031308, c));
}
float4 ps_hdr_preview(float4 screen : SV_Position) : SV_Target {
    float2 centre = clamp(screen.xy * source_size / target_size, 0.5, source_size - 0.5);
    float4 sample_val = source_strip.SampleLevel(bilinear, (centre - strip_origin) / strip_size, 0);
    // scRGB linear BT.709 uses 1.0 = 80 cd/m^2; normalize to 203-nit SDR white
    // (ITU-R BT.2408) and softly compress HDR highlights into [0, 1] SDR.
    float3 rgb = max(sample_val.rgb, 0.0) * (80.0 / 203.0);
    float luma = dot(rgb, float3(0.2126, 0.7152, 0.0722));
    if (luma > 0.75) {
        float over = luma - 0.75;
        float mapped = 0.75 + 0.25 * (over / (over + 0.25));
        rgb *= mapped / luma;
    }
    return float4(linear_to_srgb(saturate(rgb)), 1.0);
}
