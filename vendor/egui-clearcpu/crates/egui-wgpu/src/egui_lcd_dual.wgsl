// CLEARCPU: both sources of a dual-source blend share the same color attachment.
struct DualOutput {
    @location(0) @blend_src(0) color: vec4<f32>,
    @location(0) @blend_src(1) coverage: vec4<f32>,
};

@fragment
fn fs_lcd_linear_framebuffer(in: VertexOutput) -> DualOutput {
    let out = lcd_output(in, true);
    return DualOutput(out.color, out.coverage);
}

@fragment
fn fs_lcd_gamma_framebuffer(in: VertexOutput) -> DualOutput {
    let out = lcd_output(in, false);
    return DualOutput(out.color, out.coverage);
}
