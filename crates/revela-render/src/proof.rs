//! The paper proof's table on the card: a cube of colours, trilinearly sampled in the develop pass.

/// A table of what the screen shows for each colour of the screen's sRGB when the picture is proofed on
/// paper: `size` samples along each side, red running fastest, then green, then blue (each 0 to 1, evenly
/// spaced, the screen's sRGB encoding). The alpha is 1 for a colour the paper cannot reach and 0 for one it can.
pub struct ProofLut {
    pub size: u32,
    pub texels: Vec<[f32; 4]>,
}

/// The table as the card holds it.
#[derive(Clone)]
pub(crate) struct ProofGpu {
    pub view: wgpu::TextureView,
    pub size: u32,
}

/// The one-texel table the shader is given when no proof is on (it is never read then).
pub(crate) fn blank(device: &wgpu::Device) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("no proof"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&Default::default())
}

pub(crate) fn upload(device: &wgpu::Device, queue: &wgpu::Queue, lut: &ProofLut) -> ProofGpu {
    let n = lut.size;
    assert_eq!(
        lut.texels.len(),
        (n * n * n) as usize,
        "a table of size^3 colours"
    );
    let size = wgpu::Extent3d {
        width: n,
        height: n,
        depth_or_array_layers: n,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("proof"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let halves: Vec<half::f16> = lut
        .texels
        .iter()
        .flatten()
        .map(|&v| half::f16::from_f32(v))
        .collect();
    queue.write_texture(
        texture.as_image_copy(),
        bytemuck::cast_slice(&halves),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(n * 8),
            rows_per_image: Some(n),
        },
        size,
    );
    ProofGpu {
        view: texture.create_view(&Default::default()),
        size: n,
    }
}
