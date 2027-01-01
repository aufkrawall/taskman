#ifdef GL_ES
    // To avoid weird distortion issues when rendering text etc, we want highp if possible.
    // But apparently some devices don't support it, so we have to check first.
    #if defined(GL_FRAGMENT_PRECISION_HIGH) && GL_FRAGMENT_PRECISION_HIGH == 1
        precision highp float;
    #else
        precision mediump float;
    #endif
#endif

uniform sampler2D u_sampler;

// CLEARCPU (#21): alpha for grayscale glyph coverage, corrected for the text colour like
// DirectWrite does. `epaint::text::GlyphBlend` explains the formula and names its source.
uniform vec4 u_text_gamma_ratios;
// Less than 0 for other textures, and if the atlas already holds final alpha.
uniform float u_text_grayscale_contrast;

#if NEW_SHADER_INTERFACE
    in vec4 v_rgba_in_gamma;
    in vec2 v_tc;
    out vec4 f_color;
    // a dirty hack applied to support webGL2
    #define gl_FragColor f_color
    #define texture2D texture
#else
    varying vec4 v_rgba_in_gamma;
    varying vec2 v_tc;
#endif

// -----------------------------------------------
// Adapted from
// https://www.shadertoy.com/view/llVGzG
// Originally presented in:
// Jimenez 2014, "Next Generation Post-Processing in Call of Duty"
//
// A good overview can be found in
// https://blog.demofox.org/2022/01/01/interleaved-gradient-noise-a-different-kind-of-low-discrepancy-sequence/
// via https://github.com/rerun-io/rerun/
float interleaved_gradient_noise(vec2 n) {
    float f = 0.06711056 * n.x + 0.00583715 * n.y;
    return fract(52.9829189 * fract(f));
}

vec3 dither_interleaved(vec3 rgb, float levels) {
    float noise = interleaved_gradient_noise(gl_FragCoord.xy);
    // scale down the noise slightly to ensure flat colors aren't getting dithered
    noise = (noise - 0.5) * 0.95;
    return rgb + noise / (levels - 1.0);
}

vec4 gray_text_texel(vec4 tex, vec4 color) {
    if (u_text_grayscale_contrast < 0.0) {
        return tex;
    }
    float c = tex.a;
    float tolerance = 0.5 / 255.0;
    if (c <= 0.0 || c >= 1.0
        || abs(tex.r - c) > tolerance || abs(tex.g - c) > tolerance || abs(tex.b - c) > tolerance) {
        return tex;
    }
    vec3 text = vec3(0.0);
    if (color.a > 0.0) {
        text = clamp(color.rgb / color.a, 0.0, 1.0);
    }
    float k = u_text_grayscale_contrast * clamp(3.0 - 4.0 * dot(text, vec3(0.30, 0.59, 0.11)), 0.0, 1.0);
    float f = dot(text, vec3(0.25, 0.5, 0.25));
    float a = c * (k + 1.0) / (c * k + 1.0);
    vec4 g = u_text_gamma_ratios;
    float alpha = a + a * (1.0 - a) * ((g.x * f + g.y) * a + (g.z * f + g.w));
    return vec4(clamp(alpha, 0.0, 1.0));
}

void main() {
    vec4 texture_in_gamma = gray_text_texel(texture2D(u_sampler, v_tc), v_rgba_in_gamma);

    // We multiply the colors in gamma space, because that's the only way to get text to look right.
    vec4 frag_color_gamma = v_rgba_in_gamma * texture_in_gamma;

    // Dither the float color down to eight bits to reduce banding.
    // This step is optional for egui backends.
#if DITHERING
    frag_color_gamma.rgb = dither_interleaved(frag_color_gamma.rgb, 256.);
#endif
    gl_FragColor = frag_color_gamma;
}
