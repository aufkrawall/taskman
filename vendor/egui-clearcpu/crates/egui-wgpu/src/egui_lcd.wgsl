// CLEARCPU: sub-pixel (LCD) glyph coverage for the managed font atlas only.
//
// Both blend implementations append this source to `egui.wgsl`. A
// sub-pixel atlas texel stores one coverage per color channel and alpha zero as an
// explicit tag. Neutral, tinted and full LCD coverage all carry that tag. Zero coverage
// is (0,0,0,0), while premultiplied color/emoji glyphs retain non-zero alpha.
//
// The fixed-function blend uses `ONE / ONE_MINUS_SRC1`. Fragment output 0 is the
// premultiplied source color; fragment output 1 is the per-channel coverage. That yields
//
//   dst = text_color * coverage + dst * (1 - coverage)
//
// independently for R, G and B.
//
// * `corrected_text_alpha` (egui.wgsl) turns coverage into blend alpha. It depends on the text
//   colour only, so fixed-function blending reproduces it on every background.
// * sRGB framebuffers blend in linear space, where the same alpha would look different.
//   `alpha_for_linear_blending` converts it. That does depend on the background, which the shader
//   cannot read, so it assumes a typical dark page behind light text and a typical light page
//   behind dark text.
// * LCD text is not dithered. Noise on its edges would show as sparkle.

// Zero means the destination is proven opaque. An opaque pass binds one zero texel.
@group(2) @binding(0) var transmission: texture_2d<f32>;

fn is_lcd_texel(tex: vec4<f32>) -> bool {
    return tex.a <= 0.5 / 255.0
        && max(tex.r, max(tex.g, tex.b)) > 0.5 / 255.0;
}

/// The alpha that blends to the same colour in linear space as `alpha` does in gamma space.
fn alpha_for_linear_blending(alpha: vec3<f32>, text: vec3<f32>) -> vec3<f32> {
    let light_text = dot(text, vec3<f32>(0.299, 0.587, 0.114)) >= 0.5;
    let background = vec3<f32>(select(0.96, 0.13, light_text));
    let background_linear = linear_from_gamma_rgb(background);
    let text_linear = linear_from_gamma_rgb(text);
    let wanted = linear_from_gamma_rgb(mix(background, text, alpha));
    // As the text nears the background, the quotient nears `alpha`.
    let range = text_linear - background_linear;
    return select(
        alpha,
        clamp((wanted - background_linear) / range, vec3<f32>(0.0), vec3<f32>(1.0)),
        abs(range) > vec3<f32>(1e-4),
    );
}

// Only a one-texel-per-pixel, center-aligned mapping preserves the panel's horizontal
// stripe order. A rotated, scaled or fractionally translated glyph would smear the three
// coverages together, so it takes the grayscale fallback instead.
fn lcd_texels_on_pixels(in: VertexOutput) -> bool {
    let size = vec2<f32>(textureDimensions(r_tex_color, 0));
    let dx = dpdx(in.tex_coord) * size;
    let dy = dpdy(in.tex_coord) * size;
    let expected = abs(dx - vec2<f32>(1.0, 0.0)) + abs(dy - vec2<f32>(0.0, 1.0));
    let texel_center = abs(fract(in.tex_coord * size) - vec2<f32>(0.5));
    return expected.x + expected.y < 0.01
        && texel_center.x < 0.02
        && texel_center.y < 0.02;
}

struct LcdOutput {
    color: vec4<f32>,
    coverage: vec4<f32>,
};

fn lcd_output(in: VertexOutput, linear_framebuffer: bool) -> LcdOutput {
    let sampled = sample_texture(in);
    // Derivatives are evaluated before the branch so control flow stays uniform.
    let aligned = lcd_texels_on_pixels(in);
    let subpixel_texel = is_lcd_texel(sampled);

    let text = straight_text_color(in.color);

    var color: vec4<f32>;
    var coverage: vec4<f32>;
    if subpixel_texel {
        var rgb = sampled.rgb;
        if aligned {
            if r_locals.subpixel_order == 2u {
                rgb = rgb.bgr;
            }
        } else {
            // LCD texels sampled off the pixel grid collapse to their mean coverage so
            // rotated/scaled/fractional text cannot smear colored fringes.
            let gray = (rgb.r + rgb.g + rgb.b) / 3.0;
            rgb = vec3<f32>(gray);
        }

        let k = text_contrast_for(r_locals.text_contrast, text);
        var alpha = corrected_text_alpha(rgb, k, text) * in.color.a;
        var framebuffer_text = text;
        if linear_framebuffer {
            alpha = alpha_for_linear_blending(alpha, text);
            framebuffer_text = linear_from_gamma_rgb(text);
        }
        let pixel = min(vec2<u32>(in.position.xy), textureDimensions(transmission) - vec2<u32>(1u));
        let translucent = textureLoad(transmission, pixel, 0).r > 0.0;
        if translucent {
            let contrast = r_locals.text_grayscale_contrast;
            let k_gray = text_contrast_for(select(-1.0 - contrast, contrast, contrast >= 0.0), text);
            let f = dot(text, vec3<f32>(0.25, 0.5, 0.25));
            let c = dot(sampled.rgb, vec3<f32>(1.0 / 3.0));
            alpha = vec3<f32>(corrected_text_alpha(vec3<f32>(c), k_gray, vec3<f32>(f)).x * in.color.a);
            if linear_framebuffer {
                // Use the same byte for linearization and the compositor's alpha.
                alpha = round(alpha * 255.0) / 255.0;
            }
        }
        let mean_alpha = (alpha.r + alpha.g + alpha.b) / 3.0;
        color = vec4<f32>(framebuffer_text * alpha, mean_alpha);
        if translucent && linear_framebuffer {
            // Match gray_text_texel: the compositor expects premultiplied gamma bytes
            // after the target's sRGB conversion, including on a transparent clear.
            color = vec4<f32>(linear_from_gamma_rgb(text * alpha), mean_alpha);
        }
        coverage = vec4<f32>(alpha, mean_alpha);
    } else {
        // Color glyphs, grayscale glyphs, and WHITE_UV untextured geometry merged into
        // the same mesh use the ordinary premultiplied blend, exactly as `fs_main_*` does.
        color = in.color * gray_text_texel(sampled, in.color);
        coverage = vec4<f32>(color.a);
        if r_locals.dithering == 1 && color.a > 0.0 {
            color = vec4<f32>(
                dither_interleaved(color.rgb, 256.0, in.position),
                color.a,
            );
        }
        if linear_framebuffer {
            color = vec4<f32>(linear_from_gamma_rgb(color.rgb), color.a);
        }
    }

    var out: LcdOutput;
    out.color = color;
    out.coverage = coverage;
    return out;
}
