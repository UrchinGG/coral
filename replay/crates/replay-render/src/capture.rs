use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use wgpu::util::DeviceExt;

use crate::{Attachments, Error};

const PACKED_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const WIDTH_STEP: u32 = 8;
const HEIGHT_STEP: u32 = 4;
const WAITING: u8 = 0;
const MAPPED: u8 = 1;
const FAILED: u8 = 2;

/// An image stamped onto every captured picture, as RGBA with straight alpha.
pub struct Mark<'a> {
    pub rgba: &'a [u8],
    pub size: [u32; 2],
    pub origin: [i32; 2],
}

/// Turns pictures into I420 on the GPU and reads them back without waiting for them.
pub(crate) struct Capture {
    pub(crate) size: [u32; 2],
    pub(crate) attachments: Attachments,
    pub(crate) picture: wgpu::TextureView,
    packed: wgpu::Texture,
    packed_view: wgpu::TextureView,
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    row_bytes: u32,
    free: Vec<wgpu::Buffer>,
    reading: VecDeque<(wgpu::Buffer, Arc<AtomicU8>)>,
}

impl Capture {
    pub(crate) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        [width, height]: [u32; 2],
        format: wgpu::TextureFormat,
        samples: u32,
        mark: &Mark,
    ) -> Result<Capture, Error> {
        let limit = device.limits().max_texture_dimension_2d;
        let [mark_width, mark_height] = mark.size;
        if width == 0
            || height == 0
            || !width.is_multiple_of(WIDTH_STEP)
            || !height.is_multiple_of(HEIGHT_STEP)
            || width.max(height + height / 2) > limit
            || mark_width == 0
            || mark_height == 0
            || mark.rgba.len() != mark_width as usize * mark_height as usize * 4
        {
            return Err(Error::Textures);
        }
        let texture = |width, height, format, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let drawn = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let picture = texture(
            width,
            height,
            format,
            drawn | wgpu::TextureUsages::TEXTURE_BINDING,
        )
        .create_view(&Default::default());
        let packed = texture(
            width / 4,
            height + height / 2,
            PACKED_FORMAT,
            drawn | wgpu::TextureUsages::COPY_SRC,
        );
        let mark_view = device
            .create_texture_with_data(
                queue,
                &wgpu::TextureDescriptor {
                    label: None,
                    size: wgpu::Extent3d {
                        width: mark_width,
                        height: mark_height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: PACKED_FORMAT,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                Default::default(),
                mark.rgba,
            )
            .create_view(&Default::default());
        let [x, y] = mark.origin;
        let placed = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&[x, y, mark_width as i32, mark_height as i32]),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("capture.wgsl"));
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("capture"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("cover"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("pack"),
                compilation_options: Default::default(),
                targets: &[Some(PACKED_FORMAT.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&picture),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&mark_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: placed.as_entire_binding(),
                },
            ],
        });
        Ok(Capture {
            size: [width, height],
            attachments: Attachments::new(device, [width, height], format, samples),
            picture,
            packed_view: packed.create_view(&Default::default()),
            packed,
            pipeline,
            bind_group,
            row_bytes: width.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT),
            free: Vec::new(),
            reading: VecDeque::new(),
        })
    }

    /// Records packing the picture and copying it out, into the buffer it returns.
    pub(crate) fn pack(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
    ) -> wgpu::Buffer {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.packed_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);

        let size = self.packed.size();
        let buffer = self.free.pop().unwrap_or_else(|| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: u64::from(self.row_bytes) * u64::from(size.height),
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        encoder.copy_texture_to_buffer(
            self.packed.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.row_bytes),
                    rows_per_image: None,
                },
            },
            size,
        );
        buffer
    }

    /// Starts reading a buffer back, once the commands that fill it are submitted.
    pub(crate) fn read(&mut self, buffer: wgpu::Buffer) {
        let state = Arc::new(AtomicU8::new(WAITING));
        let done = state.clone();
        buffer.map_async(wgpu::MapMode::Read, .., move |result| {
            let state = if result.is_ok() { MAPPED } else { FAILED };
            done.store(state, Ordering::Relaxed);
        });
        self.reading.push_back((buffer, state));
    }

    /// Hands over the oldest picture still being read as I420 without padding, if it has arrived.
    pub(crate) fn take(&mut self) -> Result<Option<Vec<u8>>, Error> {
        match self
            .reading
            .front()
            .map(|(_, state)| state.load(Ordering::Relaxed))
        {
            Some(MAPPED) => {}
            Some(FAILED) => return Err(Error::Readback),
            _ => return Ok(None),
        }
        let Some((buffer, _)) = self.reading.pop_front() else {
            return Ok(None);
        };
        let width = self.size[0] as usize;
        let mapped = buffer.get_mapped_range(..).map_err(|_| Error::Readback)?;
        let mut i420 = Vec::with_capacity(mapped.len());
        for row in mapped.chunks_exact(self.row_bytes as usize) {
            i420.extend_from_slice(&row[..width]);
        }
        drop(mapped);
        buffer.unmap();
        self.free.push(buffer);
        Ok(Some(i420))
    }
}
