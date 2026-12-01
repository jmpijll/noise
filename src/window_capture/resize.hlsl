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
