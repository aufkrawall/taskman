//! CLEARCPU (#16): what is needed to fill a new renderer with the textures of a dropped one.

use std::{collections::HashMap, sync::Arc};

use egui::Context;

use crate::RenderState;

#[derive(Clone)]
struct TextureSnapshot {
    image: epaint::ImageData,
    options: epaint::textures::TextureOptions,
}

impl TextureSnapshot {
    fn new(delta: &epaint::ImageDelta) -> Self {
        Self {
            image: delta.image.clone(),
            options: delta.options,
        }
    }

    /// Apply a texture delta to the CPU-side image that will rebuild the renderer.
    fn update(&mut self, delta: &epaint::ImageDelta) -> bool {
        let Some([x, y]) = delta.pos else {
            *self = Self::new(delta);
            return true;
        };

        let (epaint::ImageData::Color(dst), epaint::ImageData::Color(src)) =
            (&mut self.image, &delta.image);
        let dst = Arc::make_mut(dst);
        let src = src.as_ref();

        let [src_width, src_height] = src.resolution();
        let [dst_width, dst_height] = dst.resolution();
        if x + src_width > dst_width || y + src_height > dst_height {
            log::error!(
                "Ignoring out-of-bounds texture update at ({x}, {y}) with size \
                 {src_width}x{src_height} for {dst_width}x{dst_height}"
            );
            return false;
        }

        for row in 0..src_height {
            let src_start = row * src_width;
            let dst_start = (y + row) * dst_width + x;
            dst.pixels_mut()[dst_start..dst_start + src_width]
                .copy_from_slice(&src.pixels()[src_start..src_start + src_width]);
        }
        self.options = delta.options;
        true
    }

    fn full_delta(&self) -> epaint::ImageDelta {
        epaint::ImageDelta::full(self.image.clone(), self.options)
    }
}

/// CPU-side copies of managed user textures uploaded to the renderer, plus the sampler
/// options for egui's built-in font atlas.
///
/// `epaint::TextureManager` keeps metadata only, and egui emits texture data just once.
/// Keeping the latest full image lets a suspended painter recreate its renderer without
/// losing any user images that are still in use. The font atlas (`TextureId::default()`)
/// already lives in `egui::Context`'s `FontsImpl`, so we only record its sampler options
/// and pull the live atlas image on replay instead of keeping a permanent second copy in RAM.
#[derive(Default)]
pub(crate) struct TextureSnapshots {
    font_atlas_options: Option<epaint::textures::TextureOptions>,
    textures: HashMap<epaint::TextureId, TextureSnapshot>,
}

impl TextureSnapshots {
    pub(crate) fn record_set(&mut self, id: epaint::TextureId, image_delta: &epaint::ImageDelta) {
        if id == epaint::TextureId::default() {
            self.font_atlas_options = Some(image_delta.options);
            return;
        }
        match self.textures.entry(id) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                entry.get_mut().update(image_delta);
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                if image_delta.is_whole() {
                    entry.insert(TextureSnapshot::new(image_delta));
                } else {
                    log::warn!("Cannot replay partial texture update for unallocated {id:?}");
                }
            }
        }
    }

    pub(crate) fn record_free(&mut self, id: epaint::TextureId) {
        if id == epaint::TextureId::default() {
            self.font_atlas_options = None;
        } else {
            self.textures.remove(&id);
        }
    }

    #[cfg(test)]
    #[expect(clippy::iter_over_hash_type)]
    pub(crate) fn record(&mut self, delta: &epaint::textures::TexturesDelta) {
        for (id, image_deltas) in &delta.set {
            for image_delta in image_deltas {
                self.record_set(*id, image_delta);
            }
        }

        for id in &delta.free {
            self.record_free(*id);
        }
    }

    #[expect(clippy::iter_over_hash_type)]
    pub(crate) fn replay_into(&self, context: &Context, render_state: &RenderState) {
        if self.textures.is_empty() && self.font_atlas_options.is_none() {
            return;
        }

        let font_delta = self.font_atlas_options.and_then(|options| {
            let image = context.fonts(|fonts| fonts.image());
            (image.width() > 0 && image.height() > 0)
                .then(|| epaint::ImageDelta::full(image, options))
        });

        let mut renderer = render_state.renderer.write();
        if let Some(font_delta) = font_delta {
            renderer.update_texture(
                &render_state.device,
                &render_state.queue,
                epaint::TextureId::default(),
                &font_delta,
            );
        }
        for (id, texture) in &self.textures {
            renderer.update_texture(
                &render_state.device,
                &render_state.queue,
                *id,
                &texture.full_delta(),
            );
        }
    }

    pub(crate) fn ids(&self) -> impl Iterator<Item = epaint::TextureId> + '_ {
        self.font_atlas_options
            .map(|_| epaint::TextureId::default())
            .into_iter()
            .chain(self.textures.keys().copied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use epaint::{Color32, ColorImage, ImageDelta};

    fn colors(texture: &TextureSnapshot) -> &[Color32] {
        let epaint::ImageData::Color(image) = &texture.image;
        image.pixels()
    }

    #[test]
    fn texture_snapshots_compose_partial_updates_for_replay() {
        let id = epaint::TextureId::Managed(1);
        let full = ColorImage::new(
            [3, 2],
            vec![
                Color32::from_rgb(1, 0, 0),
                Color32::from_rgb(2, 0, 0),
                Color32::from_rgb(3, 0, 0),
                Color32::from_rgb(4, 0, 0),
                Color32::from_rgb(5, 0, 0),
                Color32::from_rgb(6, 0, 0),
            ],
        );
        let patch = ColorImage::new([1, 1], vec![Color32::from_rgb(99, 0, 0)]);

        let mut snapshots = TextureSnapshots::default();
        let mut deltas = epaint::textures::TexturesDelta::default();
        deltas.push(
            id,
            ImageDelta::full(full, epaint::textures::TextureOptions::NEAREST),
        );
        snapshots.record(&deltas);
        deltas.clear();

        deltas.push(
            id,
            ImageDelta::partial([1, 1], patch, epaint::textures::TextureOptions::LINEAR),
        );
        snapshots.record(&deltas);
        deltas.clear();

        let snapshot = &snapshots.textures[&id];
        assert_eq!(snapshot.options, epaint::textures::TextureOptions::LINEAR);
        assert_eq!(
            colors(snapshot),
            &[
                Color32::from_rgb(1, 0, 0),
                Color32::from_rgb(2, 0, 0),
                Color32::from_rgb(3, 0, 0),
                Color32::from_rgb(4, 0, 0),
                Color32::from_rgb(99, 0, 0),
                Color32::from_rgb(6, 0, 0),
            ]
        );
        assert_eq!(snapshot.full_delta().pos, None);
    }

    #[test]
    fn texture_snapshots_forget_freed_textures() {
        let id = epaint::TextureId::Managed(1);
        let mut snapshots = TextureSnapshots::default();
        let mut deltas = epaint::textures::TexturesDelta::default();
        deltas.push(
            id,
            ImageDelta::full(
                ColorImage::filled([2, 2], Color32::WHITE),
                epaint::textures::TextureOptions::NEAREST,
            ),
        );
        snapshots.record(&deltas);
        deltas.clear();
        assert!(snapshots.textures.contains_key(&id));

        deltas.free(id);
        snapshots.record(&deltas);
        deltas.clear();
        assert!(!snapshots.textures.contains_key(&id));
    }

    #[test]
    fn texture_snapshots_skip_duplicating_font_atlas_pixels() {
        let font_id = epaint::TextureId::default();
        let mut snapshots = TextureSnapshots::default();
        let mut deltas = epaint::textures::TexturesDelta::default();
        deltas.push(
            font_id,
            ImageDelta::full(
                ColorImage::filled([4, 4], Color32::WHITE),
                epaint::textures::TextureOptions::NEAREST,
            ),
        );
        snapshots.record(&deltas);
        deltas.clear();

        assert!(
            !snapshots.textures.contains_key(&font_id),
            "font atlas must not be duplicated in CPU snapshot memory"
        );
        assert_eq!(
            snapshots.font_atlas_options,
            Some(epaint::textures::TextureOptions::NEAREST)
        );
        assert!(snapshots.ids().any(|id| id == font_id));

        deltas.push(
            font_id,
            ImageDelta::partial(
                [1, 1],
                ColorImage::filled([1, 1], Color32::WHITE),
                epaint::textures::TextureOptions::LINEAR,
            ),
        );
        snapshots.record(&deltas);
        deltas.clear();
        assert_eq!(
            snapshots.font_atlas_options,
            Some(epaint::textures::TextureOptions::LINEAR)
        );

        deltas.free(font_id);
        snapshots.record(&deltas);
        deltas.clear();
        assert_eq!(snapshots.font_atlas_options, None);
        assert!(!snapshots.ids().any(|id| id == font_id));
    }

    #[test]
    fn texture_snapshots_split_set_and_free_stay_in_sync_across_skipped_frames() {
        let id = epaint::TextureId::Managed(7);
        let mut snapshots = TextureSnapshots::default();
        let full = ImageDelta::full(
            ColorImage::filled([2, 2], Color32::WHITE),
            epaint::textures::TextureOptions::NEAREST,
        );
        // Simulate uploading `set`, returning early before `free` runs (e.g. skipped swapchain
        // frame), and only recording `free` on the next frame when `free` actually drains.
        snapshots.record_set(id, &full);
        assert!(snapshots.textures.contains_key(&id));
        snapshots.record_free(id);
        assert!(!snapshots.textures.contains_key(&id));
    }
}
