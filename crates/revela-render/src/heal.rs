//! The healing on the card: the photo with its corrections applied, made once for each list of
//! corrections and kept, so the develop reads it as it reads the photo itself (see `heal.wgsl`).

use revela_ajustes::{Correction, HealMode, MAX_CORRECTIONS};
use wgpu::util::DeviceExt;

use crate::{Renderer, Source};

/// One photo with one list of corrections applied. It is kept, and changed in place when the list
/// changes, so only what a changed correction touched is made again.
pub(crate) struct Healed {
    source: u64,
    pub(crate) key: u64,
    /// How many times the copy was made or made again (the proofs count them).
    pub(crate) builds: u32,
    /// For each correction that changes a pixel, in order: what names it and the box it covers
    /// (left, top, right, bottom, in pixels of the upright photo).
    parts: Vec<Part>,
    texture: wgpu::Texture,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Part {
    key: u64,
    area: [u32; 4],
}

/// The part of the photo, as a fraction of its pixels, that a change may cover and still be made
/// again in place (our own design: past it, a whole new pass is about as cheap and simpler to trust).
const IN_PLACE: u64 = 4;

/// What `heal.wgsl` reads for one correction (the shader's `Corr`).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Corr {
    area: [u32; 4],
    tile: [u32; 4],
    shape: [f32; 4],
    shift: [f32; 4],
    orient: [u32; 4],
}

impl Renderer {
    /// The mipmaps of `texture`, each level the average of the one above (the first is already filled).
    pub(crate) fn mipmaps(
        &self,
        enc: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
        width: u32,
        height: u32,
    ) {
        let levels = texture.mip_level_count();
        let level = |n: u32| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level: n,
                mip_level_count: Some(1),
                ..Default::default()
            })
        };
        for n in 1..levels {
            let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.mip.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&level(n - 1)),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&level(n)),
                    },
                ],
            });
            let (w, h) = ((width >> n).max(1), (height >> n).max(1));
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.mip);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
        }
    }

    /// The photo with `list` applied, in the order of the list; `None` when nothing in it changes
    /// a pixel (the develop reads the photo itself then). Kept for the photo and the list: a list
    /// that changes is made again only inside the box of what changed (a correction that moved, its
    /// old place and its new one), by the corrections that reach that box, in order.
    ///
    /// shortcut: a correction that overlaps an earlier one replaces it where they meet (both read
    /// the photo as it was), so the earlier one shows through only where the later one fades; stacking
    /// them needs a second copy to read from, which doubles the memory.
    /// shortcut: the box of the change is one rectangle round all that changed, so two corrections
    /// far apart changed together are made again with everything between them that is in reach; keep
    /// a box for each if that ever shows.
    pub(crate) fn healed(&self, src: &Source, list: &[Correction]) -> Option<wgpu::Texture> {
        let (uw, uh) = src.upright();
        let list = &list[..list.len().min(MAX_CORRECTIONS)];
        let mut cache = self.healed.lock().unwrap_or_else(|e| e.into_inner());
        // the copy of another photo is of no use any more
        if cache.as_ref().is_some_and(|h| h.source != src.id) {
            *cache = None;
        }
        let jobs: Vec<_> = list
            .iter()
            .filter(|c| c.opacity > 0.0)
            .filter_map(|c| revela_ajustes::healing_tile(c, (uw, uh)).map(|t| (t, c)))
            .collect();
        if jobs.is_empty() {
            return None;
        }
        let key = revela_ajustes::healing_key(list);
        if let Some(h) = cache.as_ref().filter(|h| h.key == key) {
            return Some(h.texture.clone());
        }
        let parts: Vec<Part> = jobs
            .iter()
            .map(|(t, c)| Part {
                key: revela_ajustes::healing_key(std::slice::from_ref(*c)),
                area: [
                    t.origin[0],
                    t.origin[1],
                    t.origin[0] + t.area[0],
                    t.origin[1] + t.area[1],
                ],
            })
            .collect();
        // what changed since the copy that is kept, as one box; the whole photo when there is none to start from or the box is large
        let whole = [0, 0, uw, uh];
        let size = wgpu::Extent3d {
            width: src.width,
            height: src.height,
            depth_or_array_layers: 1,
        };
        let mut builds = 1;
        let (rect, texture) = match cache.take() {
            Some(old) => {
                builds = old.builds + 1;
                let mut rect: Option<[u32; 4]> = None;
                for i in 0..old.parts.len().max(parts.len()) {
                    let (a, b) = (old.parts.get(i).copied(), parts.get(i).copied());
                    if a != b {
                        for p in [a, b].into_iter().flatten() {
                            rect = Some(rect.map_or(p.area, |r| {
                                [
                                    r[0].min(p.area[0]),
                                    r[1].min(p.area[1]),
                                    r[2].max(p.area[2]),
                                    r[3].max(p.area[3]),
                                ]
                            }));
                        }
                    }
                }
                let rect = rect
                    .filter(|r| {
                        (r[2] - r[0]) as u64 * (r[3] - r[1]) as u64 * IN_PLACE <= uw as u64 * uh as u64
                    })
                    .unwrap_or(whole);
                (rect, old.texture)
            }
            None => {
                let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("healed"),
                    size,
                    mip_level_count: src.texture.mip_level_count(),
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba16Float,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::STORAGE_BINDING
                        | wgpu::TextureUsages::COPY_DST
                        | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
                (whole, texture)
            }
        };
        let mut enc = self.device.create_command_encoder(&Default::default());
        // the box goes back to the photo as it was, then the corrections that reach it are laid over it in order
        let (origin, extent) = stored_box(src, rect);
        enc.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &src.texture,
                mip_level: 0,
                origin,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin,
                aspect: wgpu::TextureAspect::All,
            },
            extent,
        );
        let reach = |p: &Part| {
            p.area[0] < rect[2] && p.area[2] > rect[0] && p.area[1] < rect[3] && p.area[3] > rect[1]
        };
        let again: Vec<_> = jobs
            .iter()
            .zip(&parts)
            .filter(|(_, p)| reach(p))
            .map(|(j, p)| (j, p.area))
            .collect();
        // every tile in one buffer, one after the other
        let mut weights: Vec<f32> = vec![];
        let mut offsets = vec![];
        for ((t, _), _) in &again {
            offsets.push(weights.len() as u32);
            weights.extend_from_slice(&t.weights);
        }
        let tiles = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("healing tiles"),
            contents: bytemuck::cast_slice(if weights.is_empty() { &[0.0] } else { &weights }),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let orig = src.texture.create_view(&Default::default());
        let out = texture.create_view(&wgpu::TextureViewDescriptor {
            base_mip_level: 0,
            mip_level_count: Some(1),
            ..Default::default()
        });
        let long = uw.max(uh) as f32;
        for (((t, c), area), offset) in again.iter().zip(offsets) {
            // only the part of the correction inside the box is laid again
            let (x0, y0, x1, y1) = (
                area[0].max(rect[0]),
                area[1].max(rect[1]),
                area[2].min(rect[2]),
                area[3].min(rect[3]),
            );
            let d = c.offset();
            let corr = Corr {
                area: [x0, y0, x1 - x0, y1 - y0],
                tile: [offset, t.width, t.height, (c.mode == HealMode::Clone) as u32],
                shape: [
                    t.scale,
                    c.opacity.clamp(0.0, 1.0),
                    c.size
                        .clamp(revela_ajustes::HEAL_SIZE_LEAST, revela_ajustes::HEAL_SIZE_MOST)
                        * long
                        / 2.0,
                    0.0,
                ],
                // whole pixels, so a clone is a copy and not a blur of one
                shift: [
                    (d[0] * uw as f32).round(),
                    (d[1] * uh as f32).round(),
                    uw as f32,
                    uh as f32,
                ],
                orient: [src.orientation as u32, t.origin[0], t.origin[1], 0],
            };
            let uniform = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("correction"),
                contents: bytemuck::bytes_of(&corr),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.heal.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&orig),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&out),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: uniform.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: tiles.as_entire_binding(),
                    },
                ],
            });
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.heal);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups((x1 - x0).div_ceil(8), (y1 - y0).div_ceil(8), 1);
        }
        self.mipmaps(&mut enc, &texture, src.width, src.height);
        self.queue.submit([enc.finish()]);
        *cache = Some(Healed {
            source: src.id,
            key,
            builds,
            parts,
            texture: texture.clone(),
        });
        Some(texture)
    }
}

/// A box of the upright photo (left, top, right, bottom, in pixels) as the stored pixels hold it.
fn stored_box(src: &Source, rect: [u32; 4]) -> (wgpu::Origin3d, wgpu::Extent3d) {
    let (uw, uh) = src.upright();
    let at = |x: u32, y: u32| {
        let p = crate::stored_point(src.orientation, [x as f32 / uw as f32, y as f32 / uh as f32]);
        [
            (p[0] * src.width as f32).round() as u32,
            (p[1] * src.height as f32).round() as u32,
        ]
    };
    let (a, b) = (at(rect[0], rect[1]), at(rect[2], rect[3]));
    let (x0, y0) = (a[0].min(b[0]), a[1].min(b[1]));
    (
        wgpu::Origin3d { x: x0, y: y0, z: 0 },
        wgpu::Extent3d {
            width: a[0].max(b[0]) - x0,
            height: a[1].max(b[1]) - y0,
            depth_or_array_layers: 1,
        },
    )
}
