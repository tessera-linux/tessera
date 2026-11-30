//! Draws through the sparse mirror: indexed triangles whose vertex and index buffers live in pool pages
//! mapped at scattered positions, read back and compared; then 5,000 small draws timed through the
//! sparse buffer and through a plain chunk buffer. The shaders are `tests/shaders/draw.{vert,frag}`,
//! compiled with `glslc` into the cargo target directory (the test is skipped when `glslc` is missing).

mod common;
use common::*;
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;
use tessera_pool::*;

const W: u32 = 64;
const CELL: u32 = 4;
const CELLS: usize = 256; // 16 x 16
const FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;

fn compile(name: &str) -> Option<Vec<u32>> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/shaders");
    let out = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.spv"));
    let r = Command::new("glslc").arg("-O").arg(dir.join(name)).arg("-o").arg(&out).output();
    match r {
        Ok(o) if o.status.success() => {
            let bytes = std::fs::read(&out).ok()?;
            Some(bytes.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect())
        }
        Ok(o) => panic!("glslc failed on {name}: {}", String::from_utf8_lossy(&o.stderr)),
        Err(e) => {
            eprintln!("SKIP draw: glslc not usable: {e}");
            None
        }
    }
}

/// Everything a draw needs besides memory: pipeline, target image and the readback buffer.
struct Rig {
    gpu: Arc<Gpu>,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    image: vk::Image,
    view: vk::ImageView,
    memory: vk::DeviceMemory,
    queries: vk::QueryPool,
    width: u32,
}

impl Rig {
    fn new(gpu: &Arc<Gpu>, vs: &[u32], fs: &[u32], width: u32) -> Rig {
        let dev = &gpu.device;
        // SAFETY: plain creation calls on a live device; the objects are destroyed in `Drop`.
        unsafe {
            let vm = dev.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(vs), None).unwrap();
            let fm = dev.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(fs), None).unwrap();
            let layout = dev.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default(), None).unwrap();
            let stages = [
                vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(vm).name(c"main"),
                vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(fm).name(c"main"),
            ];
            let bindings = [vk::VertexInputBindingDescription::default().binding(0).stride(16).input_rate(vk::VertexInputRate::VERTEX)];
            let attrs = [
                vk::VertexInputAttributeDescription::default().location(0).binding(0).format(vk::Format::R32G32_SFLOAT).offset(0),
                vk::VertexInputAttributeDescription::default().location(1).binding(0).format(FORMAT).offset(8),
            ];
            let vi = vk::PipelineVertexInputStateCreateInfo::default().vertex_binding_descriptions(&bindings).vertex_attribute_descriptions(&attrs);
            let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
            let vp = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
            let rs = vk::PipelineRasterizationStateCreateInfo::default().polygon_mode(vk::PolygonMode::FILL).cull_mode(vk::CullModeFlags::NONE).line_width(1.0);
            let ms = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
            let att = [vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA)];
            let cb = vk::PipelineColorBlendStateCreateInfo::default().attachments(&att);
            let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
            let ds = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
            let formats = [FORMAT];
            let mut rendering = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
            let info = [vk::GraphicsPipelineCreateInfo::default()
                .stages(&stages)
                .vertex_input_state(&vi)
                .input_assembly_state(&ia)
                .viewport_state(&vp)
                .rasterization_state(&rs)
                .multisample_state(&ms)
                .color_blend_state(&cb)
                .dynamic_state(&ds)
                .layout(layout)
                .push_next(&mut rendering)];
            let pipeline = dev.create_graphics_pipelines(vk::PipelineCache::null(), &info, None).map_err(|e| e.1).unwrap()[0];
            dev.destroy_shader_module(vm, None);
            dev.destroy_shader_module(fm, None);

            let ici = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(FORMAT)
                .extent(vk::Extent3D { width, height: width, depth: 1 })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC)
                .initial_layout(vk::ImageLayout::UNDEFINED);
            let image = dev.create_image(&ici, None).unwrap();
            let req = dev.get_image_memory_requirements(image);
            let ty = gpu.find_memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL, vk::MemoryPropertyFlags::empty()).unwrap();
            let memory = dev.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty), None).unwrap();
            dev.bind_image_memory(image, memory, 0).unwrap();
            let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
            let view = dev.create_image_view(&vk::ImageViewCreateInfo::default().image(image).view_type(vk::ImageViewType::TYPE_2D).format(FORMAT).subresource_range(range), None).unwrap();
            let queries = dev.create_query_pool(&vk::QueryPoolCreateInfo::default().query_type(vk::QueryType::TIMESTAMP).query_count(2), None).unwrap();
            Rig { gpu: gpu.clone(), layout, pipeline, image, view, memory, queries, width }
        }
    }

    /// Records the frame: clear, `draws`, copy the image into `readback`.
    fn record(&self, dev: &ash::Device, cb: vk::CommandBuffer, readback: vk::Buffer, draws: impl FnOnce(&ash::Device, vk::CommandBuffer)) {
        let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
        let w = self.width;
        // SAFETY: the command buffer is recording and every handle is live.
        unsafe {
            dev.cmd_reset_query_pool(cb, self.queries, 0, 2);
            let to_color = [vk::ImageMemoryBarrier::default()
                .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                .image(self.image)
                .subresource_range(range)];
            dev.cmd_pipeline_barrier(cb, vk::PipelineStageFlags::TOP_OF_PIPE, vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT, vk::DependencyFlags::empty(), &[], &[], &to_color);
            dev.cmd_write_timestamp(cb, vk::PipelineStageFlags::TOP_OF_PIPE, self.queries, 0);
            let att = [vk::RenderingAttachmentInfo::default()
                .image_view(self.view)
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::STORE)
                .clear_value(vk::ClearValue { color: vk::ClearColorValue { float32: [0.0, 0.0, 0.0, 1.0] } })];
            let area = vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width: w, height: w } };
            dev.cmd_begin_rendering(cb, &vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&att));
            dev.cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
            dev.cmd_set_viewport(cb, 0, &[vk::Viewport { x: 0.0, y: 0.0, width: w as f32, height: w as f32, min_depth: 0.0, max_depth: 1.0 }]);
            dev.cmd_set_scissor(cb, 0, &[area]);
            draws(dev, cb);
            dev.cmd_end_rendering(cb);
            dev.cmd_write_timestamp(cb, vk::PipelineStageFlags::BOTTOM_OF_PIPE, self.queries, 1);
            let to_src = [vk::ImageMemoryBarrier::default()
                .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                .image(self.image)
                .subresource_range(range)];
            dev.cmd_pipeline_barrier(cb, vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT, vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[], &to_src);
            let copy = [vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
                .image_extent(vk::Extent3D { width: w, height: w, depth: 1 })];
            dev.cmd_copy_image_to_buffer(cb, self.image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, readback, &copy);
        }
    }

    /// GPU time between the two timestamps, in milliseconds.
    fn gpu_ms(&self) -> f64 {
        let mut t = [0u64; 2];
        // SAFETY: the queries were written by the submission that has finished.
        unsafe {
            self.gpu.device.get_query_pool_results(self.queries, 0, &mut t, vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT).unwrap();
        }
        let mask = if self.gpu.timestamp_bits >= 64 { u64::MAX } else { (1u64 << self.gpu.timestamp_bits) - 1 };
        (t[1].wrapping_sub(t[0]) & mask) as f64 * self.gpu.timestamp_period as f64 / 1e6
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let dev = &self.gpu.device;
        // SAFETY: every submission using these objects has been waited for.
        unsafe {
            dev.destroy_query_pool(self.queries, None);
            dev.destroy_image_view(self.view, None);
            dev.destroy_image(self.image, None);
            dev.free_memory(self.memory, None);
            dev.destroy_pipeline(self.pipeline, None);
            dev.destroy_pipeline_layout(self.layout, None);
        }
    }
}

fn put(base: *mut u8, offset: usize, data: &[u8]) {
    // SAFETY: the caller maps `offset + data.len()` bytes at `base` read-write.
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), base.add(offset), data.len()) };
}

fn cell_color(k: usize) -> [u8; 4] {
    [(k * 37 + 11) as u8, (k * 91 + 5) as u8, (k * 13 + 200) as u8, 255]
}

fn vertex_bytes(x: f32, y: f32, color: [u8; 4]) -> [u8; 16] {
    let mut v = [0u8; 16];
    v[0..4].copy_from_slice(&x.to_le_bytes());
    v[4..8].copy_from_slice(&y.to_le_bytes());
    v[8..12].copy_from_slice(&color);
    v
}

/// Expected pixels of the 16 x 16 grid picture.
fn expected_picture() -> Vec<u8> {
    let mut px = vec![0u8; (W * W * 4) as usize];
    for y in 0..W {
        for x in 0..W {
            let k = ((y / CELL) * 16 + x / CELL) as usize;
            let i = ((y * W + x) * 4) as usize;
            px[i..i + 4].copy_from_slice(&cell_color(k));
        }
    }
    px
}

/// Where the cells' pages are mapped: the first slot of the vertex range and of the index range.
struct Scene {
    vertices: *mut u8,
    indices: *mut u8,
}

/// Cell `k` keeps its four vertices at the start of page `k` of the vertex range (vertex numbers
/// `k * 4096 ..`) and its indices at the start of page `k` of the index range, followed by degenerate
/// padding up to the end of the page.
fn write_cells(scene: &Scene, pad_indices: bool) {
    for k in 0..CELLS {
        let (cx, cy) = ((k % 16) as f32, (k / 16) as f32);
        let (x0, y0) = (-1.0 + cx * 0.125, -1.0 + cy * 0.125);
        let (x1, y1) = (x0 + 0.125, y0 + 0.125);
        let col = cell_color(k);
        let verts = [vertex_bytes(x0, y0, col), vertex_bytes(x1, y0, col), vertex_bytes(x0, y1, col), vertex_bytes(x1, y1, col)];
        for (i, v) in verts.iter().enumerate() {
            put(scene.vertices, k * PAGE_U + i * 16, v);
        }
        let base = (k * 4096) as u32;
        // A page holds 16,384 indices, which is not a multiple of 3, so in one long draw the triangles of
        // page k start `k % 3` indices late. The six real indices sit at the first offset that is the
        // start of a triangle; the per-cell draws bind at the page start and use that offset as firstIndex.
        let first = (3 - k % 3) % 3;
        let n = if pad_indices { PAGE_U / 4 } else { first + 6 };
        let mut idx = vec![base; n];
        idx[first..first + 6].copy_from_slice(&[base, base + 1, base + 2, base + 2, base + 1, base + 3]);
        let bytes: Vec<u8> = idx.iter().flat_map(|i| i.to_le_bytes()).collect();
        put(scene.indices, k * PAGE_U, &bytes);
    }
}

fn check_picture(name: &str, got: &[u8]) {
    let want = expected_picture();
    let bad_cells: Vec<usize> = (0..CELLS).filter(|&k| { let (x, y) = ((k % 16) as u32 * CELL, (k / 16) as u32 * CELL); let i = ((y * W + x) * 4) as usize; got[i..i + 4] != want[i..i + 4] }).collect();
    if !bad_cells.is_empty() { eprintln!("{name}: wrong cells {} first {:?}", bad_cells.len(), &bad_cells[..bad_cells.len().min(40)]); }
    let wrong = got.as_chunks::<4>().0.iter().zip(want.as_chunks::<4>().0.iter()).filter(|(a, b)| a != b).count();
    assert_eq!(wrong, 0, "{name}: {wrong} of {} pixels differ", W * W);
}

#[test]
fn indexed_draws_read_scattered_pages_through_the_sparse_mirror() {
    let Some(gpu) = gpu_or_skip("draw") else { return };
    if !gpu.dynamic_rendering {
        eprintln!("SKIP draw: no dynamic rendering");
        return;
    }
    let (Some(vs), Some(fs)) = (compile("draw.vert"), compile("draw.frag")) else { return };
    let rig = Rig::new(&gpu, &vs, &fs, W);
    for class in PageClass::ALL {
        // Vertex range: slots 0..256; index range: slots 300..556. 640 pool pages in chunks of 64.
        let area = Area::new(560);
        let mut cfg = PoolConfig { chunk_bytes: 4 * MIB, mirror_base: area.addr(0), mirror_span: area.len as u64, ..Default::default() };
        match class {
            PageClass::S => cfg.s_bytes = 40 * MIB,
            PageClass::V => cfg.v_bytes = 40 * MIB,
        }
        let Some(pool) = pool_or_skip("draw", &gpu, cfg) else { continue };
        let mut pages = alloc_all(&pool, class, 640, 32);
        shuffle(&mut pages, 5);
        let (vpages, ipages) = (&pages[..CELLS], &pages[CELLS..2 * CELLS]);
        let chunk_of = |p: &PageIndex| p.0 / pool.pages_per_chunk(class);
        let distinct = |v: &[PageIndex]| v.iter().map(chunk_of).collect::<std::collections::BTreeSet<_>>().len();
        let adjacent = |v: &[PageIndex]| v.windows(2).filter(|w| w[1].0 == w[0].0 + 1).count();
        assert!(distinct(vpages) >= 2 && distinct(ipages) >= 2);
        eprintln!("draw {class:?}: vertex range {} pages in {} chunks ({} adjacent pairs), index range {} pages in {} chunks ({} adjacent pairs)", CELLS, distinct(vpages), adjacent(vpages), CELLS, distinct(ipages), adjacent(ipages));
        assert!(adjacent(vpages) < CELLS / 4 && adjacent(ipages) < CELLS / 4);
        // SAFETY: the area belongs to this test.
        unsafe {
            pool.map_pages(class, vpages, area.slot(0)).unwrap();
            pool.map_pages(class, ipages, area.slot(300)).unwrap();
        }
        write_cells(&Scene { vertices: area.slot(0), indices: area.slot(300) }, true);
        let mut host = HostBuffer::new(&gpu, (W * W * 4) as usize).unwrap();

        let (vbuf, voff) = pool.gpu_view(area.addr(0), 256 * PAGE_SIZE).unwrap();
        let (ibuf, ioff) = pool.gpu_view(area.addr(300), 256 * PAGE_SIZE).unwrap();
        // 1. One draw per cell: buffers bound at the page of the cell; the indices are absolute vertex
        // numbers, so the vertex offset takes the binding's offset out again.
        host.bytes_mut().fill(0);
        pool.submit_synced(|dev, cb| {
            rig.record(dev, cb, host.buffer, |dev, cb| {
                for k in 0..CELLS as u64 {
                    // SAFETY: recording; the buffers are live and the offsets lie inside them.
                    unsafe {
                        dev.cmd_bind_vertex_buffers(cb, 0, &[vbuf], &[voff + k * PAGE_SIZE]);
                        dev.cmd_bind_index_buffer(cb, ibuf, ioff + k * PAGE_SIZE, vk::IndexType::UINT32);
                        dev.cmd_draw_indexed(cb, 6, 1, ((3 - k % 3) % 3) as u32, -((k * 4096) as i32), 0);
                    }
                }
            });
        })
        .unwrap();
        check_picture(&format!("{class:?} per-cell draws"), host.bytes());
        // 2. One draw: one index range of 256 pages (degenerate padding) over one vertex range of 256 pages.
        host.bytes_mut().fill(0);
        pool.submit_synced(|dev, cb| {
            rig.record(dev, cb, host.buffer, |dev, cb| {
                // SAFETY: as above.
                unsafe {
                    dev.cmd_bind_vertex_buffers(cb, 0, &[vbuf], &[voff]);
                    dev.cmd_bind_index_buffer(cb, ibuf, ioff, vk::IndexType::UINT32);
                    dev.cmd_draw_indexed(cb, (CELLS * PAGE_U / 4 / 3 * 3) as u32, 1, 0, 0, 0);
                }
            });
        })
        .unwrap();
        check_picture(&format!("{class:?} one draw over 256+256 pages"), host.bytes());
        eprintln!("draw {class:?}: both pictures match the expected pixels");
        // 3. After unmapping vertex page 3 and flushing, its cell is no longer drawn (the page reads as zeros).
        // SAFETY: as above.
        unsafe { pool.unmap(area.slot(3), 1, Restore::NoAccess).unwrap() };
        host.bytes_mut().fill(0);
        pool.submit_synced(|dev, cb| {
            rig.record(dev, cb, host.buffer, |dev, cb| {
                // SAFETY: as above.
                unsafe {
                    dev.cmd_bind_vertex_buffers(cb, 0, &[vbuf], &[voff]);
                    dev.cmd_bind_index_buffer(cb, ibuf, ioff, vk::IndexType::UINT32);
                    dev.cmd_draw_indexed(cb, (CELLS * PAGE_U / 4 / 3 * 3) as u32, 1, 0, 0, 0);
                }
            });
        })
        .unwrap();
        let px = host.bytes();
        let cell3 = &px[(3 * CELL * 4) as usize..(3 * CELL * 4 + 4) as usize];
        assert_eq!(cell3, [0, 0, 0, 255], "{class:?}: unbound vertex page draws nothing (cleared colour stays)");
        // SAFETY: as above.
        unsafe { pool.unmap(area.slot(0), 560, Restore::NoAccess).unwrap() };
    }
}

const DRAWS: usize = 5000;
const STRIDE: u64 = 4096;

#[test]
fn five_thousand_draws_sparse_against_plain() {
    let Some(gpu) = gpu_or_skip("draw timing") else { return };
    if !gpu.dynamic_rendering || gpu.timestamp_bits == 0 {
        eprintln!("SKIP draw timing: no dynamic rendering or timestamps");
        return;
    }
    let (Some(vs), Some(fs)) = (compile("draw.vert"), compile("draw.frag")) else { return };
    let rig = Rig::new(&gpu, &vs, &fs, 256);
    // Each draw: one triangle of 48 bytes at the start of its own 4 KiB of vertices, three indices at the
    // start of its own 4 KiB of indices. 5,000 x 4 KiB = 20 MB = 313 pages per buffer.
    let data_pages = (DRAWS as u64 * STRIDE).div_ceil(PAGE_SIZE) as u32;
    for class in PageClass::ALL {
        let area = Area::new(4 * data_pages as usize + 8);
        let mut cfg = PoolConfig { chunk_bytes: 64 * MIB, mirror_base: area.addr(0), mirror_span: area.len as u64, ..Default::default() };
        match class {
            PageClass::S => cfg.s_bytes = 128 * MIB,
            PageClass::V => cfg.v_bytes = 128 * MIB,
        }
        let Some(pool) = pool_or_skip("draw timing", &gpu, cfg) else { continue };
        // Sparse side: scattered pages of both chunks (runs of 16 shuffled), mapped at slots 0.. and data_pages+4..
        let mut scattered = alloc_all(&pool, class, 2 * data_pages, 16);
        shuffle(&mut scattered, 9);
        // Plain side: two contiguous runs, each inside one chunk, mapped at their own slots.
        let vrun = pool.alloc_pages(class, data_pages).unwrap();
        let irun = pool.alloc_pages(class, data_pages).unwrap();
        let (s_v, s_i) = (0usize, data_pages as usize + 4);
        let (p_v, p_i) = (2 * data_pages as usize + 8, 3 * data_pages as usize + 8);
        // SAFETY: the area belongs to this test.
        unsafe {
            pool.map_pages(class, &scattered[..data_pages as usize], area.slot(s_v)).unwrap();
            pool.map_pages(class, &scattered[data_pages as usize..], area.slot(s_i)).unwrap();
            pool.map_run(vrun, area.slot(p_v)).unwrap();
            pool.map_run(irun, area.slot(p_i)).unwrap();
        }
        // Same triangles in both places.
        for (v_slot, i_slot) in [(s_v, s_i), (p_v, p_i)] {
            for d in 0..DRAWS {
                let (gx, gy) = ((d % 71) as f32, (d / 71) as f32);
                let (x, y) = (-0.98 + gx * 0.027, -0.98 + gy * 0.027);
                let col = cell_color(d);
                let tri = [vertex_bytes(x, y, col), vertex_bytes(x + 0.02, y, col), vertex_bytes(x, y + 0.02, col)];
                let flat: Vec<u8> = tri.iter().flatten().copied().collect();
                put(area.slot(v_slot), d * STRIDE as usize, &flat);
                let idx: Vec<u8> = [0u32, 1, 2].iter().flat_map(|i| i.to_le_bytes()).collect();
                put(area.slot(i_slot), d * STRIDE as usize, &idx);
            }
        }
        pool.flush_binds_blocking().unwrap();
        let mut host = HostBuffer::new(&gpu, 256 * 256 * 4).unwrap();
        let len = data_pages as u64 * PAGE_SIZE;
        let (sv, svo) = pool.gpu_view(area.addr(s_v), len).unwrap();
        let (si, sio) = pool.gpu_view(area.addr(s_i), len).unwrap();
        let plain = |a: usize| match pool.resolve(area.addr(a), len).unwrap() {
            Resolved::Contiguous(s) => (s.buffer, s.offset),
            Resolved::Scattered(_) => panic!("the plain run must be contiguous"),
        };
        let (pv, pvo) = plain(p_v);
        let (pi, pio) = plain(p_i);
        let mut results: Vec<(&str, [f64; 3], [f64; 3])> = vec![("sparse", [0.0; 3], [0.0; 3]), ("plain ", [0.0; 3], [0.0; 3])];
        let mut pictures: Vec<Vec<u8>> = Vec::new();
        for run in 0..4 {
            // Run 0 is a warm-up and is not reported.
            for (m, &(vb, vo, ib, io)) in [(sv, svo, si, sio), (pv, pvo, pi, pio)].iter().enumerate() {
                let t = Instant::now();
                let mut rec = 0.0;
                host.bytes_mut().fill(0);
                pool.submit_synced(|dev, cb| {
                    rig.record(dev, cb, host.buffer, |dev, cb| {
                        let t0 = Instant::now();
                        for d in 0..DRAWS as u64 {
                            // SAFETY: recording; the offsets lie inside the buffers.
                            unsafe {
                                dev.cmd_bind_vertex_buffers(cb, 0, &[vb], &[vo + d * STRIDE]);
                                dev.cmd_bind_index_buffer(cb, ib, io + d * STRIDE, vk::IndexType::UINT32);
                                dev.cmd_draw_indexed(cb, 3, 1, 0, 0, 0);
                            }
                        }
                        rec = t0.elapsed().as_secs_f64() * 1e3;
                    });
                })
                .unwrap();
                let _ = t;
                if run > 0 {
                    results[m].1[run - 1] = rig.gpu_ms();
                    results[m].2[run - 1] = rec;
                } else {
                    pictures.push(host.bytes().to_vec());
                }
            }
        }
        assert_eq!(pictures[0], pictures[1], "{class:?}: sparse and plain draw the same picture");
        assert!(pictures[0].iter().any(|&b| b != 0));
        for (name, g, c) in &results {
            eprintln!("class {class:?} {name} {DRAWS} indexed draws: GPU ms {} ; CPU record ms {}", three(*g), three(*c));
        }
        // SAFETY: as above.
        unsafe { pool.unmap(area.slot(0), area.len as u32 / PAGE_U as u32, Restore::NoAccess).unwrap() };
    }
}
