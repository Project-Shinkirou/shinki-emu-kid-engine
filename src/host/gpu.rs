// SPDX-License-Identifier: MIT OR Apache-2.0

//! Keep KID's logical CPU surface for save snapshots, transitions and hit tests.
//! The hosted surface draws immutable layers at the requested raster extent.
//! Later writes (text, masks, menus, etc.) use an unfiltered overlay, never
//! the resource upscaler. A movie or other raster-only path has no layers.
use super::image::Image;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Layers {
    clear: [u8; 3],
    sprites: Vec<Sprite>,
    base: Option<Vec<u8>>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct Sprite {
    image: Arc<Image>,
    x: i32,
    y: i32,
    opacity: u8,
    alpha: bool,
}

impl Layers {
    pub(super) fn clear(&mut self, rgb: [u8; 3]) {
        if self.base.is_none() {
            self.sprites.clear();
            self.clear = rgb;
        }
    }

    pub(super) fn push(
        &mut self,
        image: &Arc<Image>,
        (x, y): (i32, i32),
        opacity: u8,
        alpha: bool,
    ) {
        if self.base.is_none() && opacity != 0 {
            self.sprites.push(Sprite {
                image: Arc::clone(image),
                x,
                y,
                opacity,
                alpha,
            });
        }
    }

    // Freeze the contiguous prefix before any operation not expressible as a
    // sprite. A script can interleave background and system tasks arbitrarily.
    pub(super) fn seal(&mut self, pixels: &[u8]) {
        if self.base.is_none() {
            self.base = Some(if self.sprites.is_empty() {
                Vec::new()
            } else {
                pixels.to_vec()
            });
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) use native::{Host, Renderer, logical_point};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;
    use roukaku_byte_source::OwnedByteBuffer;
    use roukaku_media_core::{
        BlendMode, Extent2D, OwnedPixelBuffer, RectI, SceneCommand, TextureFrame,
    };
    use roukaku_platform::SceneFrame;
    use shinki_emu_abi as abi;
    use shinki_emu_sdk::{
        SceneTextureResidency, StageCanvas,
        gpu_scene::{SceneOutput, SceneRequirements},
    };
    use std::io;
    pub(in crate::host) type Host = shinki_emu_sdk::gpu_scene::GpuSceneHost;

    pub(in crate::host) struct Renderer {
        output: SceneOutput,
        textures: SceneTextureResidency,
        transient: Option<String>,
        pub(in crate::host) canvas: StageCanvas,
    }

    pub(in crate::host) fn logical_point(
        canvas: StageCanvas,
        point: [f32; 2],
    ) -> Option<(i32, i32)> {
        if !canvas.contains_raster_point(point) {
            return None;
        }
        let [x, y] = canvas.raster_to_logical_point(point).ok()?;
        Some((x.floor() as i32, y.floor() as i32))
    }

    impl Renderer {
        pub(in crate::host) fn open(
            host: Option<Host>,
            surface: &mut abi::SurfaceInfo,
            requested: abi::Extent,
        ) -> io::Result<Option<Self>> {
            let Some(output) = SceneOutput::try_hosted(host, SceneRequirements::Sprites)
                .map_err(io::Error::other)?
            else {
                return Ok(None);
            };
            let logical = surface.logical;
            let raster = if requested == abi::Extent::default() {
                logical
            } else {
                requested
            };
            output.validate_raster(raster).map_err(io::Error::other)?;
            let canvas = StageCanvas::new(
                Extent2D::new(logical.width, logical.height),
                Extent2D::new(raster.width, raster.height),
            )
            .map_err(io::Error::other)?;
            surface.raster = raster;
            surface.stride = u64::from(raster.width) * 4;
            Ok(Some(Self {
                output,
                textures: SceneTextureResidency::default(),
                transient: None,
                canvas,
            }))
        }

        pub(in crate::host) fn submit(
            &mut self,
            sequence: u64,
            layers: Layers,
            pixels: Arc<Vec<u8>>,
        ) -> io::Result<()> {
            let logical = self.canvas.logical();
            let raster = self.canvas.raster();
            let mut commands = vec![
                SceneCommand::PushClip {
                    rect: self.canvas.viewport_rect().map_err(io::Error::other)?,
                },
                SceneCommand::PushTransform {
                    transform: self.canvas.logical_to_raster_transform(),
                },
            ];
            let [r, g, b] = layers.clear;
            if layers.clear != [0; 3] {
                commands.push(SceneCommand::Rect {
                    id: "kid-clear".into(),
                    x: 0,
                    y: 0,
                    width: logical.width,
                    height: logical.height,
                    rgba: [r, g, b, 255],
                });
            }
            for (index, sprite) in layers.sprites.iter().enumerate() {
                let (width, height) = (sprite.image.w as u32, sprite.image.h as u32);
                commands.push(SceneCommand::Texture {
                    id: format!("kid-layer-{index}"),
                    frame: TextureFrame {
                        width,
                        height,
                        rgba8: OwnedPixelBuffer::from_owned(OwnedByteBuffer::from_owner(
                            Arc::clone(&sprite.image),
                            |image| &image.rgba,
                        )),
                    },
                    destination: RectI::new(sprite.x, sprite.y, width, height),
                    opacity: f32::from(sprite.opacity) / 255.,
                    blend: if sprite.alpha {
                        BlendMode::Alpha
                    } else {
                        BlendMode::Opaque
                    },
                });
            }
            if !layers.sprites.is_empty() {
                self.output
                    .prepare_sprites(&mut self.textures, self.canvas, &mut commands, &[])
                    .map_err(io::Error::other)?;
            }
            if let Some(resource_id) = self.transient.take() {
                commands.insert(0, SceneCommand::ReleaseResource { resource_id });
            }
            // Prepared immutable sprites only. This transient texture must not
            // enter texture residency, filter caches or the asset CNN.
            if let Some((rgba8, blend)) = overlay(layers.base, pixels) {
                let id = format!("kid:overlay:{sequence}");
                commands.push(SceneCommand::UploadTexture {
                    resource_id: id.clone(),
                    frame: TextureFrame {
                        width: logical.width,
                        height: logical.height,
                        rgba8,
                    },
                });
                commands.push(SceneCommand::Sprite {
                    id: "kid:overlay".into(),
                    texture_id: id.clone(),
                    source: None,
                    destination: RectI::new(0, 0, logical.width, logical.height),
                    opacity: 1.,
                    blend,
                });
                self.transient = Some(id);
            }
            commands.extend([SceneCommand::PopTransform, SceneCommand::PopClip]);
            self.output
                .submit(
                    &SceneFrame {
                        sequence,
                        width: raster.width,
                        height: raster.height,
                        clear_rgba: [0, 0, 0, 255],
                        commands,
                        semantics: None,
                    },
                    abi::Extent {
                        width: logical.width,
                        height: logical.height,
                    },
                )
                .map_err(io::Error::other)?;
            Ok(())
        }
    }

    fn overlay(
        base: Option<Vec<u8>>,
        pixels: Arc<Vec<u8>>,
    ) -> Option<(OwnedPixelBuffer, BlendMode)> {
        let Some(mut mask) = base.filter(|b| b.len() == pixels.len()) else {
            return Some((
                OwnedPixelBuffer::from_owned(OwnedByteBuffer::from_owner(pixels, |v| v.as_slice())),
                BlendMode::Opaque,
            ));
        };
        if mask == *pixels {
            return None;
        }
        for (dest, src) in mask
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(pixels.as_chunks::<4>().0)
        {
            // Compare RGB lanes together so the loop can vectorize. Source
            // and base alpha do not participate in this binary coverage mask.
            let rgb = u32::from_le_bytes(*src) & 0x00ff_ffff;
            let base_rgb = u32::from_le_bytes(*dest) & 0x00ff_ffff;
            let alpha = if base_rgb == rgb { 0 } else { 0xff00_0000 };
            *dest = (rgb | alpha).to_le_bytes();
        }
        Some((mask.into(), BlendMode::Alpha))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn unavailable_host_preserves_psp_surface() {
            let logical = abi::Extent {
                width: 480,
                height: 272,
            };
            let mut surface = abi::SurfaceInfo {
                kind: abi::SURFACE_CPU,
                pixel_format: abi::PIXEL_RGBA8,
                color: abi::COLOR_SRGB,
                alpha: abi::ALPHA_OPAQUE,
                rows: abi::ROWS_TOP_DOWN,
                logical,
                raster: logical,
                stride: 1920,
            };
            let request = abi::Extent {
                width: 3840,
                height: 2160,
            };
            assert!(
                Renderer::open(None, &mut surface, request)
                    .unwrap()
                    .is_none()
            );
            assert_eq!(surface.logical, logical);
            assert_eq!(surface.raster, logical);
            assert_eq!(surface.stride, 1920);
        }

        #[test]
        fn snapshot_stops_at_the_first_unsupported_task() {
            let original = Arc::new(Image {
                w: 2,
                h: 1,
                rgba: vec![7, 42, 100, 255, 0, 0, 0, 0],
            });
            let mut layers = Layers::default();
            layers.clear([10, 20, 30]);
            layers.push(&original, (-1, 5), 255, true);
            let pixels = vec![10, 20, 30, 255];
            layers.seal(&pixels);
            layers.clear([0; 3]);
            layers.push(&original, (20, 8), 255, true);
            layers.seal(&[0, 0, 0, 255]);
            assert_eq!(layers.clear, [10, 20, 30]);
            assert_eq!(layers.base.unwrap(), pixels);
            assert_eq!(layers.sprites.len(), 1);
            let sprite = &layers.sprites[0];
            assert!(Arc::ptr_eq(&sprite.image, &original));
            assert_eq!(
                (sprite.x, sprite.y, sprite.opacity, sprite.alpha),
                (-1, 5, 255, true)
            );
        }
        #[test]
        fn letterboxed_4k_points_use_the_same_viewport_as_rendering() {
            for (w, h) in [(800, 600), (480, 272)] {
                let canvas =
                    StageCanvas::new(Extent2D::new(w, h), Extent2D::new(3840, 2160)).unwrap();
                let point = canvas.logical_to_raster_point([123.5, 67.5]).unwrap();
                assert_eq!(logical_point(canvas, point), Some((123, 67)));
                assert_eq!(logical_point(canvas, [0., 1080.]), None);
                assert_eq!(logical_point(canvas, [3840., 1080.]), None);
            }
        }

        #[test]
        fn overlay_matches_rgb_reference_across_vector_boundaries() {
            for count in [1, 3, 4, 7, 8, 15, 16, 17, 480 * 272] {
                let base: Vec<u8> = (0..4 * count).map(|i| (i * 31) as u8).collect();
                let mut source = base.clone();
                for (i, pixel) in source.chunks_exact_mut(4).enumerate() {
                    pixel[i % 4] ^= 0x80;
                }
                let (mask, blend) = overlay(Some(base.clone()), Arc::new(source.clone())).unwrap();
                assert!(matches!(blend, BlendMode::Alpha));
                for ((before, after), out) in base
                    .chunks_exact(4)
                    .zip(source.chunks_exact(4))
                    .zip(mask.as_ref().chunks_exact(4))
                {
                    assert_eq!(out[..3], after[..3]);
                    assert_eq!(out[3], if before[..3] == after[..3] { 0 } else { 255 });
                }
            }
        }

        #[test]
        fn transient_pixels_do_not_replace_the_entire_scene() {
            let pixels = Arc::new(vec![10, 20, 30, 255, 50, 60, 70, 255]);
            assert!(overlay(Some((*pixels).clone()), pixels.clone()).is_none());
            let (mask, blend) =
                overlay(Some(vec![10, 20, 30, 255, 40, 60, 70, 255]), pixels.clone()).unwrap();
            assert!(matches!(blend, BlendMode::Alpha));
            assert_eq!(mask.as_ref(), &[10, 20, 30, 0, 50, 60, 70, 255]);
            assert!(matches!(
                overlay(None, pixels),
                Some((_, BlendMode::Opaque))
            ));
        }
    }
}
