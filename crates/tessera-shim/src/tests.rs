use std::ffi::c_void;
use std::ptr::null;
use std::sync::{Arc, Mutex};

use tessera_proto::any::AnyCall;
use tessera_proto::calls::*;
use tessera_proto::create::*;
use tessera_proto::object::{ObjectId, ObjectKind};
use tessera_proto::pack::{Items, Words32};
use tessera_proto::queue::{Execute, PlaneParams, Present, PresentPlanes, Signal, Wait};
use tessera_proto::record::{Opcode, Record, RecordReader};

use crate::backend::{Backend, BackendError, Batch, NullBackend, UnixLibrary};
use crate::device::{CHECKED_VERSION, DEVICE11_IID, IID};
use crate::object::*;

macro_rules! method {
    ($object:expr, $offset:expr, fn($($arg:ty),* $(,)?) $(-> $ret:ty)?) => {{
        type Method = extern "system" fn($($arg),*) $(-> $ret)?;
        // SAFETY: the test uses a live object and its documented byte offset and ABI signature.
        unsafe {
            let table = *$object.cast::<*const *const ()>();
            std::mem::transmute::<*const (), Method>(*table.add($offset / 8))
        }
    }};
}

fn drop_ref(object: This) -> u32 {
    method!(object, 0x10, fn(This) -> u32)(object)
}

#[derive(Default)]
struct Collected {
    definitions: Vec<u64>,
    lists: Vec<(u32, Vec<u64>)>,
    queue: Vec<u64>,
}

#[derive(Clone, Default)]
struct Observer(Arc<Mutex<Collected>>);

impl Backend for Observer {
    fn submit(&self, batch: Batch<'_>) -> Result<(), BackendError> {
        let mut c = self.0.lock().unwrap();
        c.definitions.extend_from_slice(batch.definitions);
        c.lists
            .extend(batch.recordings.iter().map(|r| (r.tag, r.words.to_vec())));
        c.queue.extend_from_slice(batch.queue);
        Ok(())
    }

    fn completes_immediately(&self) -> bool {
        true
    }
}

fn device(newer: bool, backend: Box<dyn Backend>) -> This {
    let mut dev = null();
    // SAFETY: all pointers refer to live values and the test releases the object after use.
    let hr = unsafe {
        crate::device::create_with_backend(
            &CHECKED_VERSION,
            if newer { &DEVICE11_IID } else { &IID },
            &mut dev,
            backend,
        )
    };
    assert_eq!(hr, S_OK);
    assert!(!dev.is_null());
    dev
}

fn check<'a>(record: &Record<'a>, object: ObjectId, call: AnyCall<'a>) {
    assert_eq!(record.object(), object);
    assert_eq!(AnyCall::decode(record.opcode, record.args), Some(call));
}

fn records(words: &[u64]) -> Vec<Record<'_>> {
    RecordReader::new(words).collect::<Result<_, _>>().unwrap()
}

#[repr(C)]
struct BufferView {
    address: u64,
    size: u32,
    format_or_stride: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PlanePrefix {
    token: u64,
    count: u32,
    resources: *const This,
}

fn frame(newer: bool) {
    let observer = Observer::default();
    let dev = device(newer, Box::new(observer.clone()));
    let mut same = null();
    let query = method!(dev, 0x00, fn(This, *const Iid, Out) -> HRESULT);
    assert_eq!(query(dev, &ids::UNKNOWN, &mut same), S_OK);
    assert_eq!(same, dev);
    assert_eq!(drop_ref(same), 1);
    let mut queue = null();
    let mut allocator = null();
    let mut list = null();
    let mut fence = null();
    let create_queue = method!(
        dev,
        0x40,
        fn(This, *const [u32; 4], *const Iid, Out) -> HRESULT
    );
    let create_allocator = method!(dev, 0x48, fn(This, u32, *const Iid, Out) -> HRESULT);
    let create_list = method!(
        dev,
        0x60,
        fn(This, u32, u32, This, This, *const Iid, Out) -> HRESULT
    );
    let create_fence = method!(dev, 0x120, fn(This, u64, u32, *const Iid, Out) -> HRESULT);
    assert_eq!(
        create_queue(dev, &[0, 0, 0, 1], &ids::QUEUE[0], &mut queue),
        S_OK
    );
    assert_eq!(
        create_allocator(dev, 0, &ids::ALLOCATOR[0], &mut allocator),
        S_OK
    );
    assert_eq!(
        create_list(dev, 0, 0, allocator, null(), &ids::LIST[1], &mut list),
        S_OK
    );
    assert_eq!(create_fence(dev, 3, 0, &ids::FENCE[0], &mut fence), S_OK);

    // SAFETY: the tested device, queue and list layouts all expose these byte offsets.
    unsafe {
        assert_eq!(dev.cast::<u8>().add(0x18).read(), 1);
        assert_eq!(queue.cast::<u8>().add(0x10).cast::<u32>().read(), 0);
        for at in (0x18..0x40).step_by(8) {
            assert_eq!(list.cast::<u8>().add(at).cast::<u64>().read(), 0);
        }
    }
    let vp = [[1.0, 2.0, 320.0, 240.0, 0.0, 1.0]];
    let constants = [0x11223344, 0x55667788, 9];
    let vb = BufferView {
        address: 0x100020000,
        size: 96,
        format_or_stride: 16,
    };
    let ib = BufferView {
        address: 0x100030000,
        size: 12,
        format_or_stride: 57,
    };
    let shift = if newer { 0 } else { 16 };

    method!(list, 0xa0, fn(This, u32))(list, 4);
    method!(list, 0xa8, fn(This, u32, *const [f32; 6]))(list, 1, vp.as_ptr());
    method!(list, 0x140, fn(This, u32, u32, *const u32, u32))(list, 2, 3, constants.as_ptr(), 5);
    method!(list, 0x178, fn(This, *const BufferView))(list, &ib);
    method!(list, 0x180, fn(This, u32, u32, *const BufferView))(list, 1, 1, &vb);
    method!(list, 0x68, fn(This, u32, u32, u32, i32, u32))(list, 3, 2, 1, -2, 7);
    method!(list, 0x280 - shift, fn(This, u32, u32, u32, u32))(list, 5, 6, 7, 8);
    assert_eq!(method!(list, 0x48, fn(This) -> HRESULT)(list), S_OK);

    if newer {
        method!(queue, 0x118, fn(This, u32, *const This, u64, u32))(queue, 1, &list, 42, 9);
    } else {
        method!(queue, 0x50, fn(This, u32, *const This))(queue, 1, &list);
    }
    let signal = method!(queue, 0x80 - shift, fn(This, This, u64) -> HRESULT);
    let wait = method!(queue, 0x88 - shift, fn(This, This, u64) -> HRESULT);
    assert_eq!(signal(queue, fence, 21), S_OK);
    assert_eq!(wait(queue, fence, 21), S_OK);
    assert_eq!(method!(fence, 0x40, fn(This) -> u64)(fence), 21);
    let fence_address = fence as u64 + 0x10;
    assert_eq!(method!(fence, 0x60, fn(This) -> u64)(fence), fence_address);
    let plane = PlanePrefix {
        token: 73,
        count: 0,
        resources: null(),
    };
    // The retail layout: the prefix plus the parameter tail the newer ABI reads.
    #[repr(C)]
    struct RetailPlane {
        prefix: PlanePrefix,
        src_rects: *const [i32; 4],
        dest: *const [f32; 4],
        color_space: u32,
        scale_filter: u32,
        extended_count: u32,
        padding: u32,
        extended: *const c_void,
        flags: u32,
    }
    const _: () = assert!(std::mem::size_of::<RetailPlane>() == 72);
    let retail = RetailPlane {
        prefix: plane,
        src_rects: null(),
        dest: null(),
        color_space: 3,
        scale_filter: 1,
        extended_count: 0,
        padding: 0,
        extended: null(),
        flags: 0,
    };
    let present = method!(
        queue,
        0x100 - shift,
        fn(This, u32, *const PlanePrefix, *const c_void) -> HRESULT
    );
    let plane_ptr = if newer {
        // The retail plane is 72 bytes and the method reads it at the 72-byte stride.
        (&raw const retail).cast::<PlanePrefix>()
    } else {
        &plane
    };
    assert_eq!(present(queue, 1, plane_ptr, null()), S_OK);

    let queue_id = id(queue);
    let list_id = id(list);
    let allocator_id = id(allocator);
    let fence_id = id(fence);
    assert_eq!(drop_ref(list), 0);
    assert_eq!(drop_ref(allocator), 0);
    assert_eq!(drop_ref(queue), 0);
    assert_eq!(drop_ref(fence), 0);
    context(dev).submit(&[], &[]).unwrap();
    assert_eq!(drop_ref(dev), 0);

    let batch = observer.0.lock().unwrap();
    let defs = records(&batch.definitions);
    assert_eq!(defs.len(), 8);
    assert_eq!(queue_id.kind(), Some(ObjectKind::Queue));
    check(
        &defs[0],
        queue_id,
        AnyCall::CreateQueue(CreateQueue {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 1,
            pipe: 0,
            queue: 0,
            extended: 0,
        }),
    );
    check(
        &defs[1],
        allocator_id,
        AnyCall::CreateAllocator(CreateAllocator { kind: 0 }),
    );
    check(
        &defs[2],
        list_id,
        AnyCall::CreateList(CreateList {
            kind: 0,
            allocator: allocator_id,
            pipeline: ObjectId::NULL,
        }),
    );
    check(
        &defs[3],
        fence_id,
        AnyCall::CreateFence(CreateFence {
            initial: 3,
            flags: 0,
            address: fence_address,
        }),
    );
    for (r, object) in defs[4..]
        .iter()
        .zip([list_id, allocator_id, queue_id, fence_id])
    {
        check(r, object, AnyCall::ReleaseObject(ReleaseObject {}));
    }

    let [(tag, words)] = batch.lists.as_slice() else {
        panic!("one submitted list expected");
    };
    let list = records(words);
    let viewports = [Viewport {
        x: 1.0,
        y: 2.0,
        width: 320.0,
        height: 240.0,
        min_depth: 0.0,
        max_depth: 1.0,
    }];
    let mut views = [VertexBufferView {
        address: 0,
        size: 0,
        stride: 0,
    }; MAX_VERTEX_BUFFERS];
    views[0] = VertexBufferView {
        address: vb.address,
        size: vb.size,
        stride: vb.format_or_stride,
    };
    let expected = [
        AnyCall::Reset(Reset {
            allocator: allocator_id,
            pipeline: ObjectId::NULL,
        }),
        AnyCall::IASetPrimitiveTopology(IASetPrimitiveTopology { topology: 4 }),
        AnyCall::RSSetViewports(RSSetViewports {
            viewports: Items::Typed(&viewports),
        }),
        AnyCall::SetGraphicsRoot32BitConstants(SetGraphicsRoot32BitConstants {
            slot: 2,
            offset: 5,
            values: Words32::Typed(&constants),
        }),
        AnyCall::IASetIndexBuffer(IASetIndexBuffer {
            present: 1,
            address: ib.address,
            size: ib.size,
            format: ib.format_or_stride,
        }),
        AnyCall::IASetVertexBuffers(IASetVertexBuffers {
            start_slot: 1,
            count: 1,
            views,
        }),
        AnyCall::DrawIndexedInstanced(DrawIndexedInstanced {
            index_count_per_instance: 3,
            instance_count: 2,
            start_index: 1,
            base_vertex: -2,
            start_instance: 7,
        }),
        AnyCall::DispatchX(DispatchX {
            x: 5,
            y: 6,
            z: 7,
            flags: 8,
        }),
        AnyCall::Close(Close {}),
    ];
    assert_eq!(list.len(), expected.len());
    for (r, call) in list.iter().zip(expected) {
        check(r, list_id, call);
    }
    let work = records(&batch.queue);
    let [execute, signal, wait, present] = work.as_slice() else {
        panic!("four queue calls expected");
    };
    let time = |r: &Record<'_>| r.args[0];
    assert!(work.windows(2).all(|pair| time(&pair[0]) <= time(&pair[1])));
    check(
        execute,
        queue_id,
        AnyCall::Execute(Execute {
            timestamp: time(execute),
            token: if newer { 42 } else { 0 },
            flags: if newer { 9 } else { 0 },
            recordings: Words32::Typed(&[*tag]),
        }),
    );
    check(
        signal,
        queue_id,
        AnyCall::Signal(Signal {
            timestamp: time(signal),
            fence: fence_id,
            value: 21,
        }),
    );
    check(
        wait,
        queue_id,
        AnyCall::Wait(Wait {
            timestamp: time(wait),
            fence: fence_id,
            value: 21,
        }),
    );
    check(
        present,
        queue_id,
        AnyCall::PresentPlanes(PresentPlanes {
            timestamp: time(present),
            planes: Items::Typed(&[PlaneParams {
                token: 73,
                resource: ObjectId::NULL,
                resource_count: 0,
                src: [0, 0, 0, 0],
                src_full: 1,
                dest: [0.0, 0.0, 0.0, 0.0],
                dest_full: 1,
                // The retail tail exists only in the newer ABI.
                color_space: if newer { 3 } else { 0 },
                scale_filter: if newer { 1 } else { 0 },
                flags: 0,
            }]),
        }),
    );
}

#[test]
fn frame_through_older_table() {
    frame(false);
}

#[test]
fn frame_through_newer_table() {
    frame(true);
}

#[test]
fn unwritten_slot_reports_its_name_once() {
    let dev = device(true, Box::<NullBackend>::default());
    let power_state = method!(dev, 0x140, fn(usize, usize) -> HRESULT);
    assert_eq!(power_state(dev as usize, 0), E_NOTIMPL);
    assert_eq!(power_state(dev as usize, 1), E_NOTIMPL);
    assert_eq!(drop_ref(dev), 0);
    let messages = missing_messages().lock().unwrap();
    assert_eq!(
        messages
            .iter()
            .filter(|s| s.as_str()
                == "ID3D12Device11::SetStablePowerState at offset 0x140 is not written")
            .count(),
        1
    );
}

#[test]
fn unwritten_list_slot_reports_the_name_for_its_layout() {
    static OLDER: Table = table(LIST, true);
    static NEWER: Table = table(LIST, false);
    for layout in [&OLDER, &NEWER] {
        let list = ObjectHeader::new(layout);
        let call = method!(&raw const list, 0x1f8, fn() -> HRESULT);
        assert_eq!(call(), E_NOTIMPL);
    }

    let messages = missing_messages().lock().unwrap();
    for slot in [63, 65] {
        let expected = format!("ID3D12GraphicsCommandList8::slot_{slot} at offset 0x1f8 is not written");
        assert!(messages.contains(&expected));
    }
}

#[test]
fn references_and_private_data_use_the_same_identity() {
    let dev = device(false, Box::<NullBackend>::default());
    assert_eq!(method!(dev, 8, fn(This) -> u32)(dev), 2);
    let mut other = dev;
    let query = method!(dev, 0, fn(This, *const Iid, Out) -> HRESULT);
    assert_eq!(query(dev, &[0xff; 16], &mut other), E_NOINTERFACE);
    assert!(other.is_null());
    let key = [1; 16];
    let value = [1u8, 2, 3];
    let set = method!(dev, 0x20, fn(This, *const Iid, u32, *const u8) -> HRESULT);
    assert_eq!(set(dev, &key, value.len() as u32, value.as_ptr()), S_OK);
    let get = method!(
        dev,
        0x18,
        fn(This, *const Iid, *mut u32, *mut c_void) -> HRESULT
    );
    let mut room = 2;
    let mut readback = [0u8; 3];
    assert_eq!(
        get(dev, &key, &mut room, readback.as_mut_ptr().cast()),
        MORE_DATA
    );
    assert_eq!(room, 3);
    assert_eq!(
        get(dev, &key, &mut room, readback.as_mut_ptr().cast()),
        S_OK
    );
    assert_eq!(readback, value);
    assert_eq!(drop_ref(dev), 1);
    assert_eq!(drop_ref(dev), 0);
}

#[test]
fn backend_counts_and_disconnected_result() {
    let null = NullBackend::default();
    let mut words = crate::backend::Records::default();
    words
        .push(
            ObjectId::NULL,
            &Present {
                timestamp: 1,
                planes: Items::Typed(&[]),
            },
        )
        .unwrap();
    let batch = || Batch {
        definitions: &[],
        recordings: &[],
        queue: words.as_slice(),
    };
    null.submit(batch()).unwrap();
    assert_eq!(null.count(Opcode::Present), 1);
    assert_eq!(UnixLibrary::disconnected().submit(batch()), Err(BackendError::NotConnected));
}

#[test]
fn placed_memory_and_copied_descriptors_are_recorded() {
    let observer = Observer::default();
    let dev = device(false, Box::new(observer.clone()));
    let mut heap = null();
    let mut resource = null();
    let mut descriptor_heap = null();
    #[repr(C)]
    struct HeapDesc {
        size: u64,
        properties: [u32; 5],
        alignment: u64,
        flags: u32,
    }
    #[repr(C)]
    struct ResourceDesc {
        dimension: u32,
        alignment: u64,
        width: u64,
        height: u32,
        depth: u16,
        mips: u16,
        format: u32,
        samples: u32,
        quality: u32,
        layout: u32,
        flags: u32,
    }
    let heap_desc = HeapDesc {
        size: 131072,
        properties: [2, 3, 1, 1, 1],
        alignment: 65536,
        flags: 0,
    };
    assert_eq!(
        method!(
            dev,
            0xe0,
            fn(This, *const HeapDesc, *const Iid, Out) -> HRESULT
        )(dev, &heap_desc, &ids::HEAP[0], &mut heap),
        S_OK
    );
    let heap_address = method!(heap, 0x50, fn(This) -> u64)(heap);
    let resource_desc = ResourceDesc {
        dimension: 1,
        alignment: 0,
        width: 1024,
        height: 1,
        depth: 1,
        mips: 1,
        format: 0,
        samples: 1,
        quality: 0,
        layout: 1,
        flags: 0,
    };
    assert_eq!(
        method!(
            dev,
            0xe8,
            fn(
                This,
                This,
                u64,
                *const ResourceDesc,
                u32,
                *const [u32; 5],
                *const Iid,
                Out,
            ) -> HRESULT
        )(
            dev,
            heap,
            65536,
            &resource_desc,
            0,
            null(),
            &ids::RESOURCE[0],
            &mut resource
        ),
        S_OK
    );
    let resource_address = method!(resource, 0x58, fn(This) -> u64)(resource);
    assert_eq!(resource_address, heap_address + 65536);
    assert_eq!(drop_ref(heap), 1);
    let mut data = std::ptr::null_mut();
    assert_eq!(
        method!(
            resource,
            0x40,
            fn(This, u32, *const c_void, *mut *mut u8) -> HRESULT
        )(resource, 0, null(), &mut data),
        S_OK
    );
    assert_eq!(data as u64, resource_address);
    // SAFETY: the placed resource keeps its heap alive and exposes at least one byte of writable memory.
    unsafe { data.write(0x40) };

    assert_eq!(
        method!(
            dev,
            0x70,
            fn(This, *const [u32; 4], *const Iid, Out) -> HRESULT
        )(
            dev,
            &[0, 2, 1, 0],
            &ids::DESCRIPTOR_HEAP[0],
            &mut descriptor_heap
        ),
        S_OK
    );
    let start = method!(descriptor_heap, 0x48, fn(This) -> u64)(descriptor_heap);
    assert_eq!(
        start,
        method!(descriptor_heap, 0x50, fn(This) -> u64)(descriptor_heap)
    );
    let stride = method!(dev, 0x78, fn(This, u32) -> u32)(dev, 0);
    assert_eq!(stride, 32);
    let payload = [7, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    method!(dev, 0x90, fn(This, This, *const [u32; 10], u64))(dev, resource, &payload, start);
    method!(dev, 0xc0, fn(This, u32, u64, u64, u32))(dev, 1, start + u64::from(stride), start, 0);
    // SAFETY: the heap owns both 32-byte slots and the calls initialized their token words.
    let [first, copied] = unsafe {
        [
            (start as *const [u32; 3]).read_unaligned(),
            ((start + u64::from(stride)) as *const [u32; 3]).read_unaligned(),
        ]
    };
    use tessera_proto::views::{DefineView, ViewRecord, view_kind};
    assert_eq!(
        ViewRecord::decode(first),
        Some(ViewRecord::Entry {
            index: 0,
            generation: 1
        })
    );
    assert_eq!(first, copied);
    let (heap_id, resource_id, descriptor_id) = (id(heap), id(resource), id(descriptor_heap));
    assert_eq!(drop_ref(resource), 0);
    assert_eq!(drop_ref(descriptor_heap), 0);
    context(dev).submit(&[], &[]).unwrap();
    assert_eq!(drop_ref(dev), 0);

    let batch = observer.0.lock().unwrap();
    let defs = records(&batch.definitions);
    assert_eq!(defs.len(), 7);
    let Some(AnyCall::CreateHeap(h)) = AnyCall::decode(defs[0].opcode, defs[0].args) else {
        panic!("heap")
    };
    assert_eq!((h.size, h.address), (131072, heap_address));
    let Some(AnyCall::CreateResource(r)) = AnyCall::decode(defs[1].opcode, defs[1].args) else {
        panic!("resource")
    };
    assert_eq!(
        (r.how, r.heap, r.heap_offset, r.address),
        (how::PLACED, heap_id, 65536, resource_address)
    );
    let Some(AnyCall::CreateDescriptorHeap(h)) = AnyCall::decode(defs[2].opcode, defs[2].args)
    else {
        panic!("descriptor heap")
    };
    assert_eq!((h.count, h.slot_bytes, h.start), (2, 32, start));
    check(
        &defs[3],
        ObjectId::NULL,
        AnyCall::DefineView(DefineView {
            index: 0,
            generation: 1,
            kind: view_kind::SHADER,
            resource: resource_id,
            counter: ObjectId::NULL,
            has_desc: 1,
            payload: Words32::Typed(&payload),
        }),
    );
    for (r, object) in defs[4..].iter().zip([resource_id, heap_id, descriptor_id]) {
        check(r, object, AnyCall::ReleaseObject(ReleaseObject {}));
    }
}

#[test]
fn reset_and_growth_keep_the_submitted_recordings_distinct() {
    let observer = Observer::default();
    let dev = device(true, Box::new(observer.clone()));
    let (mut queue, mut allocator, mut list) = (null(), null(), null());
    assert_eq!(
        method!(
            dev,
            0x40,
            fn(This, *const [u32; 4], *const Iid, Out) -> HRESULT
        )(dev, &[0, 0, 0, 1], &ids::QUEUE[0], &mut queue),
        S_OK
    );
    assert_eq!(
        method!(dev, 0x48, fn(This, u32, *const Iid, Out) -> HRESULT)(
            dev,
            0,
            &ids::ALLOCATOR[0],
            &mut allocator
        ),
        S_OK
    );
    assert_eq!(
        method!(
            dev,
            0x60,
            fn(This, u32, u32, This, This, *const Iid, Out) -> HRESULT
        )(dev, 0, 0, allocator, null(), &ids::LIST[1], &mut list),
        S_OK
    );
    let close = method!(list, 0x48, fn(This) -> HRESULT);
    let execute = method!(queue, 0x50, fn(This, u32, *const This));
    let constants = method!(list, 0x140, fn(This, u32, u32, *const u32, u32));
    let mut values = vec![42; 16_000];
    constants(list, 4, values.len() as u32, values.as_ptr(), 2);
    values[0] = 99;
    assert_eq!(close(list), S_OK);
    execute(queue, 1, &list);
    assert_eq!(
        method!(list, 0x458, fn(This, This, This, u32) -> HRESULT)(list, allocator, null(), 9),
        S_OK
    );
    assert_eq!(close(list), S_OK);
    execute(queue, 1, &list);
    assert_eq!(drop_ref(list), 0);
    assert_eq!(drop_ref(allocator), 0);
    assert_eq!(drop_ref(queue), 0);
    assert_eq!(drop_ref(dev), 0);

    let batch = observer.0.lock().unwrap();
    let [(first_tag, first), (second_tag, second)] = batch.lists.as_slice() else {
        panic!("two submitted lists expected")
    };
    assert_ne!(first_tag, second_tag);
    let first = records(first);
    assert_eq!(first.len(), 3);
    let call = SetGraphicsRoot32BitConstants::decode(first[1].args).unwrap();
    assert_eq!((call.slot, call.offset, call.values.len()), (4, 2, 16_000));
    assert!(call.values.iter().all(|value| value == 42));
    let second = records(second);
    assert_eq!(
        (second[0].opcode, second[1].opcode),
        (Opcode::ResetX, Opcode::Close)
    );
    assert_eq!(ResetX::decode(second[0].args).unwrap().flags, 9);
}

#[test]
fn queue_records_page_mapping_runs_at_resolved_destinations() {
    use tessera_proto::queue::{CopyPageMappings, PageRangeEntry};
    #[repr(C)]
    struct PageBatch {
        destination: u64,
        count: u32,
        ranges: *const [u32; 3],
    }
    let observer = Observer::default();
    let dev = device(true, Box::new(observer.clone()));
    let mut queue = null();
    assert_eq!(
        method!(
            dev,
            0x40,
            fn(This, *const [u32; 4], *const Iid, Out) -> HRESULT
        )(dev, &[0, 0, 0, 1], &ids::QUEUE[0], &mut queue),
        S_OK
    );
    let ranges = [[0, 5, 2], [2, 0, 1], [1, 9, 3]];
    let batch = PageBatch {
        destination: 0x100000000,
        count: 3,
        ranges: ranges.as_ptr(),
    };
    assert_eq!(
        method!(
            queue,
            0xf8,
            fn(This, u32, *const PageBatch, u64, u32, u32) -> HRESULT
        )(queue, 1, &batch, 0x200000000, 10, 3),
        S_OK
    );
    let queue_id = id(queue);
    assert_eq!(drop_ref(queue), 0);
    assert_eq!(drop_ref(dev), 0);
    let batch = observer.0.lock().unwrap();
    let work = records(&batch.queue);
    let [mapping] = work.as_slice() else {
        panic!("one queue call expected")
    };
    check(
        mapping,
        queue_id,
        AnyCall::CopyPageMappings(CopyPageMappings {
            timestamp: mapping.args[0],
            pool: 0x200000000,
            pool_pages: 10,
            flags: 3,
            ranges: Items::Typed(&[
                PageRangeEntry {
                    address: 0x100000000,
                    kind: 0,
                    start: 5,
                    count: 2,
                },
                PageRangeEntry {
                    address: 0x100020000,
                    kind: 2,
                    start: 0,
                    count: 1,
                },
                PageRangeEntry {
                    address: 0x100030000,
                    kind: 1,
                    start: 9,
                    count: 3,
                },
            ]),
        }),
    );
}

fn queue_and_fence(dev: This, newer: bool) -> (This, This) {
    let mut queue = null();
    let mut fence = null();
    let create_queue = method!(dev, 0x40, fn(This, *const [u32; 4], *const Iid, Out) -> HRESULT);
    let create_fence = method!(dev, 0x120, fn(This, u64, u32, *const Iid, Out) -> HRESULT);
    assert_eq!(create_queue(dev, &[0, 0, 0, 1], &ids::QUEUE[0], &mut queue), S_OK);
    assert_eq!(create_fence(dev, 3, 0, &ids::FENCE[0], &mut fence), S_OK);
    let _ = newer;
    (queue, fence)
}

#[test]
fn a_queue_signal_makes_the_fence_value_visible_and_a_wait_does_not_hold() {
    for newer in [false, true] {
        let dev = device(newer, Box::<NullBackend>::default());
        let (queue, fence) = queue_and_fence(dev, newer);
        let (signal_at, wait_at) = if newer { (0x80, 0x88) } else { (0x70, 0x78) };
        let completed = method!(fence, 0x40, fn(This) -> u64);
        assert_eq!(completed(fence), 3);
        // Wait for a value nobody signalled: returns at once.
        assert_eq!(method!(queue, wait_at, fn(This, This, u64) -> HRESULT)(queue, fence, 99), S_OK);
        assert_eq!(method!(queue, signal_at, fn(This, This, u64) -> HRESULT)(queue, fence, 8), S_OK);
        assert_eq!(completed(fence), 8);
        // The title also reads the value from memory at the fence's GPU address.
        let address = method!(fence, 0x60, fn(This) -> u64)(fence);
        // SAFETY: the fence's value word.
        assert_eq!(unsafe { (address as *const u64).read() }, 8);
        assert_eq!(address, fence as u64 + 0x10);
        // A blocking SetEventOnCompletion for a reached value returns at once.
        assert_eq!(
            method!(fence, 0x48, fn(This, u64, *mut c_void) -> HRESULT)(fence, 8, std::ptr::null_mut()),
            S_OK
        );
    }
}

#[test]
fn a_backend_that_does_not_complete_leaves_the_fence_alone() {
    struct Slow;
    impl Backend for Slow {
        fn submit(&self, _: Batch<'_>) -> Result<(), BackendError> {
            Ok(())
        }
    }
    let dev = device(true, Box::new(Slow));
    let (queue, fence) = queue_and_fence(dev, true);
    assert_eq!(method!(queue, 0x80, fn(This, This, u64) -> HRESULT)(queue, fence, 8), S_OK);
    assert_eq!(method!(fence, 0x40, fn(This) -> u64)(fence), 3);
}

#[test]
fn present_succeeds_and_every_sixtieth_writes_a_counter_line() {
    let dev = device(true, Box::<NullBackend>::default());
    let (queue, _) = queue_and_fence(dev, true);
    let present = method!(queue, 0x100, fn(This, u32, *const PlanePrefix, *const c_void) -> HRESULT);
    for _ in 0..60 {
        assert_eq!(present(queue, 0, std::ptr::null(), std::ptr::null()), S_OK);
    }
    let lines = crate::log::captured().lock().unwrap();
    assert!(lines.iter().any(|l| l.starts_with("tessera-shim: presents=")));
    assert!(lines.iter().any(|l| l.starts_with("tessera-shim: first Present after")));
}

#[test]
fn device_creation_writes_one_line() {
    let _ = device(true, Box::<NullBackend>::default());
    let lines = crate::log::captured().lock().unwrap();
    assert!(lines.iter().any(|l| l.starts_with("tessera-shim: device created: version=0x20004 layout=newer backend=null completes_immediately=true")));
}

#[test]
fn frame_events_pace_and_hand_out_tokens() {
    let dev = device(true, Box::<NullBackend>::default());
    let set_interval = method!(dev, 0x270, fn(This, This, u32, u32, u32) -> HRESULT);
    let schedule = method!(dev, 0x278, fn(This, u32, u32, *const u8, u32) -> HRESULT);
    let wait = method!(dev, 0x280, fn(This, u32, u32, *const u8, u32, *mut u64) -> HRESULT);
    let statistics = method!(dev, 0x288, fn(This, u64, u32, *mut u32, *mut u8) -> HRESULT);
    assert_eq!(set_interval(dev, null(), 2_000, 1, 0), S_OK);
    assert_eq!(schedule(dev, 0, 0, std::ptr::null(), 0), S_OK);
    let (mut first, mut second) = (0, 0);
    assert_eq!(wait(dev, 0, 1_000, std::ptr::null(), 0, &mut first), S_OK);
    assert_eq!(wait(dev, 0, 1_000, std::ptr::null(), 0, &mut second), S_OK);
    assert_eq!((first, second), (1, 2));
    // A poll with no time: times out (S_FALSE) and, asked to, still hands out a token.
    let mut early = 0;
    assert_eq!(wait(dev, 0, 0, std::ptr::null(), 2, &mut early), 1);
    assert_eq!(early, 3);
    let mut count = 9;
    assert_eq!(statistics(dev, 1, 1, &mut count, std::ptr::null_mut()), S_OK);
    assert_eq!(count, 0);
    // None of these is an unfilled slot.
    let lines = crate::log::captured().lock().unwrap();
    assert!(!lines.iter().any(|l| l.contains("FrameEventX") && l.contains("not written")));
}

#[test]
fn an_unfilled_slot_is_logged_once_and_enters_the_ring() {
    let dev = device(true, Box::<NullBackend>::default());
    let before = crate::diag::UNFILLED_CALLS.load(std::sync::atomic::Ordering::Relaxed);
    let call = method!(dev, 0x198, fn() -> HRESULT);
    assert_eq!(call(), E_NOTIMPL);
    assert_eq!(call(), E_NOTIMPL);
    assert!(crate::diag::UNFILLED_CALLS.load(std::sync::atomic::Ordering::Relaxed) >= before + 2);
    let lines = crate::log::captured().lock().unwrap();
    let wanted = "ID3D12Device11::slot_51 at offset 0x198 is not written";
    assert_eq!(lines.iter().filter(|l| l.as_str() == wanted).count(), 1);
    // The per-slot count sees both calls (other tests may add more).
    let counted = crate::diag::unfilled_top(usize::MAX)
        .into_iter()
        .find(|&(i, slot, _)| i == crate::object::DEVICE && slot == 0x198 / 8)
        .map_or(0, |e| e.2);
    assert!(counted >= 2);
}

#[test]
fn set_logger_receives_the_lines() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEEN: AtomicUsize = AtomicUsize::new(0);
    fn sink(line: &str) {
        if line.contains("logger probe") {
            SEEN.fetch_add(1, Ordering::Relaxed);
        }
    }
    crate::set_logger(sink);
    crate::log::emit("tessera-shim: logger probe");
    assert_eq!(SEEN.load(Ordering::Relaxed), 1);
}

#[test]
fn committed_memory_comes_from_the_titles_allocator_with_attributes() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static ALLOC: AtomicU64 = AtomicU64::new(0);
    static FREED: AtomicU64 = AtomicU64::new(0);
    extern "system" fn alloc(size: usize, attributes: u64) -> *mut c_void {
        ALLOC.store(attributes, Ordering::Relaxed);
        let layout = std::alloc::Layout::from_size_align(size, 65536).unwrap();
        // SAFETY: a non-zero size.
        unsafe { std::alloc::alloc(layout).cast() }
    }
    extern "system" fn free(memory: *mut c_void, attributes: u64) {
        FREED.store(attributes, Ordering::Relaxed);
        // SAFETY: made by `alloc` above with this layout (the test uses 128 KiB).
        unsafe { std::alloc::dealloc(memory.cast(), std::alloc::Layout::from_size_align(131072, 65536).unwrap()) };
    }
    let memory = crate::definitions::Memory::from_allocator(alloc, free, 131072, 65536, 1).unwrap();
    let attributes = ALLOC.load(Ordering::Relaxed);
    // Allocator 128, 64 KiB pages, alignment 2^16, GPU-only memory type.
    assert_eq!(attributes, (128 << 16) | (1 << 14) | (16 << 24) | (1 << 29));
    // SAFETY: the memory is 128 KiB and zeroed.
    assert!(unsafe { std::slice::from_raw_parts(memory.address() as *const u8, 131072) }.iter().all(|&b| b == 0));
    drop(memory);
    assert_eq!(FREED.load(Ordering::Relaxed), attributes);
}

#[test]
fn a_plain_descriptor_description_followed_by_stack_garbage_is_not_a_placement() {
    // The title passes 16 bytes; what follows is its stack (measured in its code, not guessed).
    let dev = device(true, Box::new(NullBackend::default()));
    let desc: [u64; 4] = [0xc38_0000_0000, 1 << 32, 0x1234_5000, 7];
    let mut heap = null();
    let call = method!(
        dev,
        0x70,
        fn(This, *const [u64; 4], *const Iid, Out) -> HRESULT
    );
    assert_eq!(call(dev, &desc, &ids::DESCRIPTOR_HEAP[0], &mut heap), S_OK);
    let start = method!(heap, 0x48, fn(This) -> u64)(heap);
    assert_ne!(start, 0x1234_5000);
    assert_eq!(drop_ref(heap), 0);
    assert_eq!(drop_ref(dev), 0);
}

#[test]
fn a_rejected_call_is_logged_with_its_method_and_the_first_twenty_only() {
    let dev = device(false, Box::new(NullBackend::default()));
    let before = crate::diag::REJECTED.load(std::sync::atomic::Ordering::Relaxed);
    let mut heap = null();
    for _ in 0..25 {
        let hr = method!(dev, 0x70, fn(This, *const [u32; 4], *const Iid, Out) -> HRESULT)(
            dev,
            &[9, 1, 0, 1],
            &ids::DESCRIPTOR_HEAP[0],
            &mut heap,
        );
        assert_eq!(hr, E_INVALIDARG);
    }
    assert!(crate::diag::REJECTED.load(std::sync::atomic::Ordering::Relaxed) >= before + 25);
    let lines = crate::log::captured().lock().unwrap();
    let ours = lines
        .iter()
        .filter(|l| l.contains("descriptor_heap") && l.contains("kind 9 count 1"))
        .count();
    assert_eq!(ours, crate::diag::REJECTIONS_LOGGED as usize);
    drop(lines);
    assert_eq!(drop_ref(dev), 0);
}

/// A backend that keeps the definitions it was given, says which batches finish later, and asks for shaders to cross once.
#[derive(Clone, Default)]
struct Later {
    seen: Arc<Mutex<Vec<u64>>>,
    serial: Arc<std::sync::atomic::AtomicU64>,
    fail_next: Arc<std::sync::atomic::AtomicBool>,
}

impl Backend for Later {
    fn submit(&self, batch: Batch<'_>) -> Result<(), BackendError> {
        self.submit_serial(batch).map(|_| ())
    }

    fn submit_serial(&self, batch: Batch<'_>) -> Result<Option<u64>, BackendError> {
        if self.fail_next.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(BackendError::NotConnected);
        }
        self.seen.lock().unwrap().extend_from_slice(batch.definitions);
        Ok(Some(self.serial.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1))
    }

    fn dedupe_shaders(&self) -> bool {
        true
    }
}

fn make_compute(dev: This, code: &[u8]) -> This {
    #[repr(C)]
    struct Head {
        root: This,
        data: *const u8,
        size: usize,
    }
    let head = Head { root: null(), data: code.as_ptr(), size: code.len() };
    let mut pipeline = null();
    let create = method!(dev, 0x58, fn(This, *const Head, *const Iid, Out) -> HRESULT);
    assert_eq!(create(dev, &head, &ids::PIPELINE[0], &mut pipeline), S_OK);
    pipeline
}

#[test]
fn a_container_crosses_once_and_later_pipelines_name_it_by_hash() {
    let later = Later::default();
    let dev = device(true, Box::new(later.clone()));
    let (queue, _) = queue_and_fence(dev, true);
    let code_a = [1u8, 2, 3, 4, 5, 6, 7, 8];
    let code_b = [9u8, 8, 7];
    let p1 = make_compute(dev, &code_a);
    let p2 = make_compute(dev, &code_a);
    let p3 = make_compute(dev, &code_b);
    // A queue record carries the definitions.
    assert_eq!(method!(queue, 0x100, fn(This, u32, *const PlanePrefix, *const c_void) -> HRESULT)(queue, 0, null(), null()), S_OK);
    let defs = later.seen.lock().unwrap().clone();
    let mut pipelines = Vec::new();
    for r in RecordReader::new(&defs) {
        let r = r.unwrap();
        if let Some(AnyCall::CreatePipeline(c)) = AnyCall::decode(r.opcode, r.args) {
            let inline: Vec<(u32, usize)> = c.subobjects.iter().flatten().map(|o| (o.kind, o.data.len())).collect();
            pipelines.push((c.shaders.iter().collect::<Vec<_>>(), inline));
        }
    }
    assert_eq!(pipelines.len(), 3);
    assert_eq!(pipelines[0].1, [(subobject::CS, 8)], "the first use carries the bytes");
    assert!(pipelines[0].0.is_empty());
    assert!(pipelines[1].1.is_empty(), "the second does not");
    assert_eq!(pipelines[1].0.len(), 1);
    assert_eq!(pipelines[1].0[0].stage, subobject::CS);
    assert_eq!(pipelines[1].0[0].hash, *blake3::hash(&code_a).as_bytes());
    assert_eq!(pipelines[2].1, [(subobject::CS, 3)], "another container crosses on its own first use");
    for p in [p1, p2, p3] {
        drop_ref(p);
    }
}

#[test]
fn the_null_backend_keeps_the_bytes_in_every_pipeline() {
    let observer = Observer::default();
    let dev = device(true, Box::new(observer.clone()));
    let (queue, _) = queue_and_fence(dev, true);
    let code = [5u8; 16];
    let (p1, p2) = (make_compute(dev, &code), make_compute(dev, &code));
    method!(queue, 0x100, fn(This, u32, *const PlanePrefix, *const c_void) -> HRESULT)(queue, 0, null(), null());
    let defs = observer.0.lock().unwrap().definitions.clone();
    let inline = RecordReader::new(&defs)
        .filter_map(|r| {
            let r = r.ok()?;
            match AnyCall::decode(r.opcode, r.args)? {
                AnyCall::CreatePipeline(c) => Some(c.subobjects.iter().flatten().count()),
                _ => None,
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(inline, [1, 1]);
    drop_ref(p1);
    drop_ref(p2);
}

#[test]
fn a_fence_waits_for_its_batch_and_definitions_survive_a_refused_batch() {
    let later = Later::default();
    let dev = device(true, Box::new(later.clone()));
    let (queue, fence) = queue_and_fence(dev, true);
    let completed = method!(fence, 0x40, fn(This) -> u64);
    let p = make_compute(dev, &[1, 2, 3]);
    // The backend refuses the first batch: the Signal answers with an error and the definition is kept for the next batch.
    later.fail_next.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_ne!(method!(queue, 0x80, fn(This, This, u64) -> HRESULT)(queue, fence, 8), S_OK);
    assert!(later.seen.lock().unwrap().is_empty());
    assert_eq!(method!(queue, 0x80, fn(This, This, u64) -> HRESULT)(queue, fence, 9), S_OK);
    assert!(!later.seen.lock().unwrap().is_empty(), "the definition arrived with the next batch");
    // Batch 1 is the Signal of 9 (the refused one took no serial). The fence moves when the serial completes.
    assert_eq!(completed(fence), 3);
    context(dev).complete(1);
    assert_eq!(completed(fence), 9);
    drop_ref(p);
}

#[test]
fn the_plain_graphics_state_is_read_at_the_pc_offsets_and_a_bad_description_is_refused() {
    use crate::pipelines::{GraphicsDesc, plain_state};
    // SAFETY: an all-zero description is a valid value of every field (null pointers, zero counts).
    let mut d: GraphicsDesc = unsafe { std::mem::zeroed() };
    let raw = &raw mut d as *mut u32;
    // SAFETY: the offsets are inside the 656-byte structure (see the offset asserts in pipelines.rs).
    unsafe {
        raw.add(448 / 4).write(0xffff_ffff); // SampleMask
        raw.add(452 / 4 + 1).write(3); // CullMode
        raw.add(496 / 4).write(1); // DepthEnable
        raw.add(576 / 4).write(2); // NumRenderTargets
        raw.add(580 / 4).write(28);
        raw.add(580 / 4 + 1).write(87);
        raw.add(612 / 4).write(45);
        raw.add(616 / 4).write(1); // SampleDesc.Count
        raw.add(572 / 4).write(3); // topology type: triangle
        raw.add(120 / 4 + 2 + 2).write(5); // render target 0: SrcBlend (+8 bytes into its 40)
    }
    let state = plain_state(&d).unwrap();
    let get = |k: u32| state.iter().find(|s| s.0 == k).unwrap_or_else(|| panic!("no subobject {k}")).1.clone();
    let word = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    let targets = get(subobject::RENDER_TARGETS);
    // `D3D12_RT_FORMAT_ARRAY`: the eight formats, then the count.
    assert_eq!((targets.len(), word(&targets, 0), word(&targets, 4), word(&targets, 32)), (36, 28, 87, 2));
    assert_eq!(get(subobject::BLEND).len(), 332);
    assert_eq!(word(&get(subobject::BLEND), 8 + 8), 5);
    assert_eq!(word(&get(subobject::RASTERIZER), 4), 3);
    assert_eq!(get(subobject::RASTERIZER).len(), 44);
    assert_eq!(word(&get(subobject::DEPTH_STENCIL), 0), 1);
    assert_eq!(get(subobject::DEPTH_STENCIL).len(), 52);
    assert_eq!(word(&get(subobject::DEPTH_FORMAT), 0), 45);
    assert_eq!(word(&get(subobject::TOPOLOGY), 0), 3);
    assert_eq!(word(&get(subobject::SAMPLE_MASK), 0), 0xffff_ffff);
    assert_eq!(get(subobject::SAMPLE_DESC).len(), 8);
    assert_eq!(get(subobject::INPUT_LAYOUT), 0u32.to_le_bytes());
    d.render_targets = 9;
    assert!(plain_state(&d).unwrap_err().contains("NumRenderTargets"));
    d.render_targets = 1;
    d.sample[0] = 0;
    assert!(plain_state(&d).unwrap_err().contains("SampleDesc"));
}

/// A backend that takes everything and keeps nothing.
struct Discard;

impl Backend for Discard {
    fn submit(&self, _: Batch<'_>) -> Result<(), BackendError> {
        Ok(())
    }

    fn completes_immediately(&self) -> bool {
        true
    }
}

fn thread_words() -> i64 {
    crate::backend::THREAD_WORDS.with(std::cell::Cell::get)
}

/// The measured cause of the 13.8 GiB: every descriptor view definition kept a record buffer of its own in a vector that only
/// counted them (`Definitions::views`), about 10 MiB a frame in the world (docs/research/28-frame-brake.md section 1).
#[test]
fn view_definitions_leave_no_record_memory_behind() {
    let dev = device(true, Box::new(Discard));
    // This test is about one record per definition, so the identical definitions it makes must not share an index:
    // the deduplication is off here (`view_dedup_*` tests cover it on).
    context(dev).state.lock().views = crate::view_dedup::ViewDedup::new(false, 0);
    let mut slot = [0u32; 3];
    let handle = slot.as_mut_ptr() as u64;
    let payload = [7u32, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    let make = |n: usize| {
        for _ in 0..n {
            crate::definitions::srv(dev, null(), &payload, handle);
        }
        context(dev).submit(&[], &[]).unwrap();
    };
    // The pending and the spare buffer swap at each submission, so both have grown to the size of a batch after two rounds.
    make(20_000);
    make(20_000);
    let first = thread_words();
    make(20_000);
    let second = thread_words();
    assert_eq!(context(dev).state.lock().views_made, 60_000, "the table index still counts every definition");
    assert_eq!(
        tessera_proto::views::ViewRecord::decode(slot),
        Some(tessera_proto::views::ViewRecord::Entry { index: 59_999, generation: 1 })
    );
    // Kept per view before the fix: at least 64 words. Allowed to grow now: a few buffers' worth.
    assert!(second - first < 16 * 1024, "retained {} words more for 20,000 more views", second - first);
    assert_eq!(drop_ref(dev), 0);
}

#[test]
fn a_list_gives_back_what_a_big_recording_took_when_it_is_reset() {
    let dev = device(true, Box::new(Discard));
    let (mut allocator, mut list) = (null(), null());
    method!(dev, 0x48, fn(This, u32, *const Iid, Out) -> HRESULT)(dev, 0, &ids::ALLOCATOR[0], &mut allocator);
    method!(dev, 0x60, fn(This, u32, u32, This, This, *const Iid, Out) -> HRESULT)(dev, 0, 0, allocator, null(), &ids::LIST[1], &mut list);
    let base = thread_words();
    let before = crate::ledger::thread_totals();
    for _ in 0..200_000 {
        method!(list, 0x70, fn(This, u32, u32, u32))(list, 1, 1, 1);
    }
    let grown = thread_words() - base;
    assert!(grown > 500_000, "a recording of 200,000 dispatches takes words, took {grown}");
    let recorded = crate::ledger::thread_totals().since(&before);
    assert!(recorded.bytes >= 200_000 * 8 * 2, "bytes recorded are counted: {}", recorded.bytes);
    assert_eq!(recorded.calls[crate::ledger::Cat::Recording as usize], 200_000);
    method!(list, 0x48, fn(This) -> HRESULT)(list);
    method!(list, 0x50, fn(This, This, This) -> HRESULT)(list, allocator, null());
    let kept = thread_words() - base;
    assert!(kept <= crate::list::KEEP_AFTER_RESET_WORDS as i64 + 4096, "a reset list keeps {kept} words");
    assert_eq!(drop_ref(list), 0);
    assert_eq!(thread_words(), base - 4096, "a list's own words go back when it is released");
    assert_eq!(drop_ref(allocator), 0);
    assert_eq!(drop_ref(dev), 0);
}

fn define_views(observer: &Observer) -> usize {
    let c = observer.0.lock().unwrap();
    records(&c.definitions).iter().filter(|r| r.opcode == Opcode::DefineView).count()
}

fn entry(token: Option<[u32; 3]>) -> u32 {
    match tessera_proto::views::ViewRecord::decode(token.unwrap()) {
        Some(tessera_proto::views::ViewRecord::Entry { index, .. }) => index,
        other => panic!("not a table entry: {other:?}"),
    }
}

fn rid(n: u32) -> ObjectId {
    ObjectId::new(ObjectKind::Resource, n).unwrap()
}

#[test]
fn view_dedup_gives_identical_definitions_one_index_and_one_record() {
    use crate::definitions::emit_view;
    use tessera_proto::views::view_kind::{SHADER, UNORDERED};
    let observer = Observer::default();
    let dev = device(true, Box::new(observer.clone()));
    let words = [7u32, 1, 2, 3];
    let a = entry(emit_view(dev, 1, SHADER, rid(1), ObjectId::NULL, Some(&words)));
    let b = entry(emit_view(dev, 1, SHADER, rid(1), ObjectId::NULL, Some(&words)));
    assert_eq!(a, b);
    // Each of these differs from the first in one field.
    let other = [
        entry(emit_view(dev, 1, SHADER, rid(1), ObjectId::NULL, Some(&[7, 1, 2, 4]))),
        entry(emit_view(dev, 1, SHADER, rid(1), ObjectId::NULL, Some(&[7, 1, 2]))),
        entry(emit_view(dev, 1, UNORDERED, rid(1), ObjectId::NULL, Some(&words))),
        entry(emit_view(dev, 1, SHADER, rid(2), ObjectId::NULL, Some(&words))),
        entry(emit_view(dev, 1, SHADER, rid(1), rid(3), Some(&words))),
        entry(emit_view(dev, 1, SHADER, rid(1), ObjectId::NULL, None)),
        entry(emit_view(dev, 1, SHADER, rid(1), ObjectId::NULL, Some(&[]))),
    ];
    let mut all = vec![a];
    all.extend(other);
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), 8, "every differing definition has an index of its own");
    // The description-less and empty-description definitions differ by has_desc alone.
    context(dev).submit(&[], &[]).unwrap();
    assert_eq!(define_views(&observer), 8);
    {
        let st = context(dev).state.lock();
        assert_eq!((st.views_made, st.views.seen, st.views.hits, st.views.entries(), st.views.fallbacks), (8, 9, 1, 8, 0));
    }
    assert_eq!(drop_ref(dev), 0);
}

#[test]
fn view_dedup_off_gives_a_new_index_every_time() {
    use crate::definitions::emit_view;
    let observer = Observer::default();
    let dev = device(true, Box::new(observer.clone()));
    context(dev).state.lock().views = crate::view_dedup::ViewDedup::new(false, 1 << 10);
    let first = entry(emit_view(dev, 1, 1, rid(1), ObjectId::NULL, Some(&[1, 2])));
    let second = entry(emit_view(dev, 1, 1, rid(1), ObjectId::NULL, Some(&[1, 2])));
    assert_eq!((first, second), (0, 1));
    context(dev).submit(&[], &[]).unwrap();
    assert_eq!(define_views(&observer), 2);
    assert_eq!(context(dev).state.lock().views.entries(), 0);
    assert_eq!(drop_ref(dev), 0);
}

#[test]
fn view_dedup_past_the_cap_gives_fresh_indices_and_keeps_known_ones() {
    use crate::definitions::emit_view;
    let dev = device(true, Box::new(Discard));
    context(dev).state.lock().views = crate::view_dedup::ViewDedup::new(true, 2);
    let make = |w: u32| entry(emit_view(dev, 1, 1, rid(1), ObjectId::NULL, Some(&[w])));
    assert_eq!((make(10), make(11)), (0, 1));
    // The map is full: 12 is new and not remembered, so asking again gives another index.
    assert_eq!((make(12), make(12)), (2, 3));
    // What was remembered still matches.
    assert_eq!((make(10), make(11)), (0, 1));
    let st = context(dev).state.lock();
    assert_eq!((st.views.entries(), st.views.fallbacks, st.views.hits, st.views_made), (2, 2, 2, 4));
    drop(st);
    assert_eq!(drop_ref(dev), 0);
}

#[test]
fn view_dedup_forgets_a_released_resource_and_its_id_is_not_given_again() {
    use crate::definitions::emit_view;
    #[repr(C)]
    struct HeapDesc {
        size: u64,
        properties: [u32; 5],
        alignment: u64,
        flags: u32,
    }
    #[repr(C)]
    struct ResourceDesc {
        dimension: u32,
        alignment: u64,
        width: u64,
        height: u32,
        depth: u16,
        mips: u16,
        format: u32,
        samples: u32,
        quality: u32,
        layout: u32,
        flags: u32,
    }
    let dev = device(false, Box::new(Discard));
    let heap_desc = HeapDesc { size: 131072, properties: [2, 3, 1, 1, 1], alignment: 65536, flags: 0 };
    let desc = ResourceDesc { dimension: 1, alignment: 0, width: 1024, height: 1, depth: 1, mips: 1, format: 0, samples: 1, quality: 0, layout: 1, flags: 0 };
    let mut heap = null();
    assert_eq!(method!(dev, 0xe0, fn(This, *const HeapDesc, *const Iid, Out) -> HRESULT)(dev, &heap_desc, &ids::HEAP[0], &mut heap), S_OK);
    let make = || {
        let mut r = null();
        let hr = method!(dev, 0xe8, fn(This, This, u64, *const ResourceDesc, u32, *const [u32; 5], *const Iid, Out) -> HRESULT)(
            dev, heap, 0, &desc, 0, null(), &ids::RESOURCE[0], &mut r,
        );
        assert_eq!(hr, S_OK);
        r
    };
    let words = [5u32, 6];
    let r1 = make();
    let id1 = id(r1);
    let first = entry(emit_view(dev, 1, 1, id1, ObjectId::NULL, Some(&words)));
    assert_eq!(entry(emit_view(dev, 1, 1, id1, ObjectId::NULL, Some(&words))), first);
    assert_eq!(context(dev).state.lock().views.entries(), 1);
    assert_eq!(drop_ref(r1), 0);
    assert_eq!(context(dev).state.lock().views.entries(), 0, "releasing the resource drops its entries");
    // A new resource gets a new id, so the same words for it do not match the old entry.
    let r2 = make();
    assert_ne!(id(r2), id1);
    let second = entry(emit_view(dev, 1, 1, id(r2), ObjectId::NULL, Some(&words)));
    assert_ne!(second, first);
    assert_eq!(drop_ref(r2), 0);
    assert_eq!(drop_ref(heap), 0);
    assert_eq!(drop_ref(dev), 0);
}

fn define_shapes(observer: &Observer) -> usize {
    let c = observer.0.lock().unwrap();
    records(&c.definitions).iter().filter(|r| r.opcode == Opcode::DefineShape).count()
}

fn record(token: Option<[u32; 3]>) -> tessera_proto::views::ViewRecord {
    tessera_proto::views::ViewRecord::decode(token.unwrap()).unwrap()
}

fn set_inline(dev: This, constant: bool, placed: bool, padding: bool, cap: usize) {
    context(dev).state.lock().inline = crate::view_inline::ViewInline::new(constant, placed, padding, cap);
}

/// A placed view payload: a 2D texture shader view (dimension 4) with the given address and filler words.
fn placed_words(address: u64, resource_filler: u32, view_filler: u32) -> [u32; 31] {
    let mut resource = [0u32; 14];
    resource[0] = 3;
    resource[4] = 64;
    resource[6] = 64;
    resource[7] = 1 | 1 << 16;
    resource[8] = 28;
    resource[9] = 1;
    resource[12] = 1;
    (resource[1], resource[13]) = (resource_filler, resource_filler);
    let mut desc = [0u32; 16];
    desc[0] = 28;
    desc[1] = 4;
    desc[2] = 0x1688;
    desc[3] = view_filler;
    desc[5] = 1;
    // Words 8 and 9 lie past the end of the 2D member (words 4 to 7).
    desc[8] = view_filler;
    desc[9] = view_filler;
    desc[10] = address as u32;
    desc[11] = (address >> 32) as u32;
    tessera_proto::views::PlacedView { unordered: false, resource, desc }.encode()
}

#[test]
fn constant_buffer_view_is_written_whole_and_sends_nothing() {
    use crate::definitions::emit_view;
    use tessera_proto::views::{ViewRecord, view_kind::CONSTANT};
    let observer = Observer::default();
    let dev = device(true, Box::new(observer.clone()));
    set_inline(dev, true, true, true, 16);
    let token = emit_view(dev, 1, CONSTANT, ObjectId::NULL, ObjectId::NULL, Some(&[0x2000, 0x7f, 256]));
    assert_eq!(record(token), ViewRecord::Constant { address: 0x7f_0000_2000, size: 256 });
    // Another address in the same frame is another record, and still no definition.
    let token = emit_view(dev, 1, CONSTANT, ObjectId::NULL, ObjectId::NULL, Some(&[0x3000, 0x7f, 16640]));
    assert_eq!(record(token), ViewRecord::Constant { address: 0x7f_0000_3000, size: 16640 });
    context(dev).submit(&[], &[]).unwrap();
    assert_eq!(define_views(&observer), 0);
    {
        let st = context(dev).state.lock();
        let s = st.inline.stats[0];
        assert_eq!((s.seen, s.inline, s.entries, s.unfit, st.views_made), (2, 2, 0, 0, 0));
    }
    assert_eq!(drop_ref(dev), 0);
}

#[test]
fn constant_buffer_view_that_does_not_fit_is_a_table_entry() {
    use crate::definitions::emit_view;
    use tessera_proto::views::view_kind::CONSTANT;
    let observer = Observer::default();
    let dev = device(true, Box::new(observer.clone()));
    set_inline(dev, true, true, true, 16);
    // 16385 bytes is past 16 KiB and not a multiple of 256; the second address needs 48 bits.
    let a = entry(emit_view(dev, 1, CONSTANT, ObjectId::NULL, ObjectId::NULL, Some(&[0x2000, 0, 16385])));
    let b = entry(emit_view(dev, 1, CONSTANT, ObjectId::NULL, ObjectId::NULL, Some(&[0, 0x8000, 16])));
    assert_ne!(a, b);
    // The same definition again is found in the dedup map, as before.
    assert_eq!(entry(emit_view(dev, 1, CONSTANT, ObjectId::NULL, ObjectId::NULL, Some(&[0x2000, 0, 16385]))), a);
    context(dev).submit(&[], &[]).unwrap();
    assert_eq!(define_views(&observer), 2);
    let st = context(dev).state.lock();
    let s = st.inline.stats[0];
    assert_eq!((s.seen, s.inline, s.entries, s.unfit, s.hits), (3, 0, 2, 3, 1));
    drop(st);
    assert_eq!(drop_ref(dev), 0);
}

#[test]
fn placed_views_with_one_description_share_a_shape() {
    use crate::definitions::emit_view;
    use tessera_proto::views::{ViewRecord, view_kind::PLACED};
    let observer = Observer::default();
    let dev = device(true, Box::new(observer.clone()));
    set_inline(dev, true, true, true, 16);
    let go = |words: &[u32]| record(emit_view(dev, 1, PLACED, ObjectId::NULL, ObjectId::NULL, Some(words)));
    let a = go(&placed_words(0x1_0000_1000, 0, 0));
    let b = go(&placed_words(0x2_0000_5000, 0, 0));
    let (ViewRecord::Placed { shape: sa, address: aa }, ViewRecord::Placed { shape: sb, address: ab }) = (a, b) else { panic!("{a:?} {b:?}") };
    assert_eq!((sa, sb, aa, ab), (0, 0, 0x1_0000_1000, 0x2_0000_5000));
    // Descriptions that differ only in padding words share the shape; a real field starts another.
    let ViewRecord::Placed { shape: padded, .. } = go(&placed_words(0x3000, 0xdead_beef, 0x1234_5678)) else { panic!() };
    assert_eq!(padded, 0);
    let mut other = placed_words(0x3000, 0, 0);
    other[1 + 4] += 64; // resource width, a field
    let ViewRecord::Placed { shape: wider, .. } = go(&other) else { panic!() };
    assert_eq!(wider, 1);
    let mut other = placed_words(0x3000, 0, 0);
    other[15 + 5] = 3; // mip levels of the 2D member, a field
    let ViewRecord::Placed { shape: levels, .. } = go(&other) else { panic!() };
    assert_eq!(levels, 2);
    context(dev).submit(&[], &[]).unwrap();
    assert_eq!(define_shapes(&observer), 3);
    assert_eq!(define_views(&observer), 0);
    {
        let st = context(dev).state.lock();
        assert_eq!((st.inline.shapes(), st.inline.shape_hits, st.inline.padding_set), (3, 2, 1));
        assert_eq!(st.inline.stats[5].inline, 5);
    }
    assert_eq!(drop_ref(dev), 0);
}

#[test]
fn placed_views_keep_padding_words_when_the_padding_switch_is_off() {
    use crate::definitions::emit_view;
    use tessera_proto::views::{ViewRecord, view_kind::PLACED};
    let dev = device(true, Box::new(Discard));
    set_inline(dev, true, true, false, 16);
    let go = |words: &[u32]| record(emit_view(dev, 1, PLACED, ObjectId::NULL, ObjectId::NULL, Some(words)));
    let ViewRecord::Placed { shape: a, .. } = go(&placed_words(0x1000, 0, 0)) else { panic!() };
    let ViewRecord::Placed { shape: b, .. } = go(&placed_words(0x1000, 7, 7)) else { panic!() };
    assert_ne!(a, b);
    assert_eq!(drop_ref(dev), 0);
}

#[test]
fn placed_views_past_the_shape_cap_are_table_entries() {
    use crate::definitions::emit_view;
    use tessera_proto::views::{ViewRecord, view_kind::PLACED};
    let observer = Observer::default();
    let dev = device(true, Box::new(observer.clone()));
    set_inline(dev, true, true, true, 1);
    let go = |words: &[u32]| emit_view(dev, 1, PLACED, ObjectId::NULL, ObjectId::NULL, Some(words));
    assert_eq!(record(go(&placed_words(0x1000, 0, 0))), ViewRecord::Placed { shape: 0, address: 0x1000 });
    let mut other = placed_words(0x2000, 0, 0);
    other[1 + 4] += 64;
    let first = entry(go(&other));
    // Known shapes still go inline; the unknown one is deduplicated like any table entry.
    assert_eq!(record(go(&placed_words(0x5000, 0, 0))), ViewRecord::Placed { shape: 0, address: 0x5000 });
    assert_eq!(entry(go(&other)), first);
    // An address past 40 bits does not fit either.
    let high = entry(go(&placed_words(1 << 41, 0, 0)));
    assert_ne!(high, first);
    context(dev).submit(&[], &[]).unwrap();
    assert_eq!((define_shapes(&observer), define_views(&observer)), (1, 2));
    assert_eq!(context(dev).state.lock().inline.shape_full, 2);
    assert_eq!(drop_ref(dev), 0);
}

#[test]
fn view_inline_off_gives_table_entries_for_everything() {
    use crate::definitions::emit_view;
    use tessera_proto::views::view_kind::{CONSTANT, PLACED};
    let observer = Observer::default();
    let dev = device(true, Box::new(observer.clone()));
    set_inline(dev, false, false, true, 16);
    let c = entry(emit_view(dev, 1, CONSTANT, ObjectId::NULL, ObjectId::NULL, Some(&[0x2000, 0, 256])));
    let p = entry(emit_view(dev, 1, PLACED, ObjectId::NULL, ObjectId::NULL, Some(&placed_words(0x1000, 0, 0))));
    assert_ne!(c, p);
    context(dev).submit(&[], &[]).unwrap();
    assert_eq!((define_views(&observer), define_shapes(&observer)), (2, 0));
    assert_eq!(drop_ref(dev), 0);
}

#[test]
fn view_inline_values_pick_the_kinds() {
    use crate::view_inline::mode;
    assert_eq!(mode(None), (true, true));
    assert_eq!(mode(Some("1")), (true, true));
    assert_eq!(mode(Some("0")), (false, false));
    assert_eq!(mode(Some("constant")), (true, false));
    assert_eq!(mode(Some("placed")), (false, true));
}

#[test]
fn view_inline_masks_follow_the_struct_layouts() {
    use crate::view_inline::{SRV_UNION_USED, UAV_UNION_USED, view_fields};
    // A word the dimension's member holds stays; the words after it go; an SRV's word 3 goes.
    for (dim, used) in SRV_UNION_USED.iter().enumerate().skip(1) {
        let kept = view_fields(false, [9; 16]);
        let mut d = [9u32; 16];
        d[1] = dim as u32;
        let out = view_fields(false, d);
        assert_eq!(out[3], 0);
        assert!(out[4..4 + used].iter().all(|&w| w == 9), "srv {dim}");
        assert!(out[4 + used..10].iter().all(|&w| w == 0), "srv {dim}");
        assert_eq!(out[10..], kept[10..]);
    }
    for (dim, used) in UAV_UNION_USED.iter().enumerate().skip(1) {
        let mut d = [9u32; 16];
        d[1] = dim as u32;
        let out = view_fields(true, d);
        assert_eq!(out[2], if *used >= 1 { 9 } else { 0 });
        assert!(out[2 + used..10].iter().all(|&w| w == 0), "uav {dim}");
    }
    // Unknown dimension keeps everything.
    let mut d = [9u32; 16];
    d[1] = 0;
    assert_eq!(view_fields(false, d), d);
    d[1] = 99;
    assert_eq!(view_fields(true, d), d);
}
