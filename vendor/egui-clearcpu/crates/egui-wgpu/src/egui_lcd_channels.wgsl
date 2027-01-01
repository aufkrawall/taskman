// CLEARCPU: on devices without dual-source blending, write one color channel at
// a time. Each gets the same premultiplied source and transmittance as in the
// dual-source shader. Only green writes alpha. On transparent pixels all three
// coverages are equal, and over opaque pixels the destination alpha stays one.
override linear_target: bool;

@fragment
fn fs_red(in: VertexOutput) -> @location(0) vec4<f32> {
    let out = lcd_output(in, linear_target);
    return vec4<f32>(out.color.rgb, out.coverage.r);
}

@fragment
fn fs_green(in: VertexOutput) -> @location(0) vec4<f32> {
    let out = lcd_output(in, linear_target);
    return vec4<f32>(out.color.rgb, out.coverage.g);
}

@fragment
fn fs_blue(in: VertexOutput) -> @location(0) vec4<f32> {
    let out = lcd_output(in, linear_target);
    return vec4<f32>(out.color.rgb, out.coverage.b);
}
