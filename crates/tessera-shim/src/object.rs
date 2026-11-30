use crate::diag::invalid;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use tessera_proto::calls::Call;
use tessera_proto::create::ReleaseObject;
use tessera_proto::object::{ObjectId, ObjectKind};

use crate::backend::Context;

#[path = "ids.rs"]
pub(crate) mod ids;

pub type Iid = [u8; 16];
pub type HRESULT = i32;
pub type Object = ObjectHeader;
pub(crate) type This = *const Object;
pub(crate) type Out = *mut This;

pub(crate) const S_OK: HRESULT = 0;
pub(crate) const S_FALSE: HRESULT = 1;
pub const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
pub(crate) const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
pub(crate) const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
pub(crate) const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
pub(crate) const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
pub(crate) const E_OUTOFMEMORY: HRESULT = 0x8007_000e_u32 as i32;
pub(crate) const NOT_FOUND: HRESULT = 0x887a_0002_u32 as i32;
pub(crate) const MORE_DATA: HRESULT = 0x887a_0003_u32 as i32;

pub const TABLE_SLOTS: usize = 160;
pub(crate) const DEVICE: usize = 0;
pub(crate) const LIST: usize = 1;
pub(crate) const QUEUE: usize = 2;
pub(crate) const RESOURCE: usize = 3;
pub(crate) const HEAP: usize = 4;
pub(crate) const FENCE: usize = 5;
pub(crate) const DESCRIPTOR_HEAP: usize = 6;
pub(crate) const PIPELINE: usize = 7;
pub(crate) const ALLOCATOR: usize = 8;
pub(crate) const ROOT: usize = 9;
pub(crate) const SIGNATURE: usize = 10;
pub(crate) const QUERY: usize = 11;
pub(crate) const DXGI_DEVICE: usize = 12;
pub(crate) const DXGI_ADAPTER: usize = 13;
pub(crate) const DXGI_FACTORY: usize = 14;
pub(crate) const DXGI_OUTPUT: usize = 15;

#[repr(C)]
pub struct ObjectHeader {
    pub functions: *const *const (),
    pub bits: u32,
    pub refcount: AtomicU32,
}

impl ObjectHeader {
    pub(crate) fn new(table: &'static Table) -> Self {
        Self {
            functions: table.0.as_ptr(),
            bits: 0,
            refcount: AtomicU32::new(1),
        }
    }
}

const _: () = {
    assert!(size_of::<ObjectHeader>() == 16);
    assert!(std::mem::offset_of!(ObjectHeader, bits) == 8);
    assert!(std::mem::offset_of!(ObjectHeader, refcount) == 12);
};

#[repr(C, align(16))]
struct Metadata {
    id: ObjectId,
    interface: usize,
    parent: This,
    drop: fn(This),
    private: Mutex<HashMap<Iid, PrivateData>>,
}

enum PrivateData {
    Bytes(Vec<u8>),
    Interface(ComReference),
}

#[repr(C)]
struct Allocation<T> {
    meta: Metadata,
    abi: T,
}

fn meta(this: This) -> &'static Metadata {
    // SAFETY: all tables belong to allocations with metadata immediately before the ABI object.
    unsafe { &*this.cast::<Metadata>().sub(1) }
}

pub(crate) fn abi<T>(this: This) -> &'static T {
    // SAFETY: each table calls this with its concrete ABI type and a live object.
    unsafe { &*this.cast::<T>() }
}

pub(crate) fn id(this: This) -> ObjectId {
    if this.is_null() {
        ObjectId::NULL
    } else {
        meta(this).id
    }
}

pub(crate) fn context(this: This) -> &'static Context {
    let parent = meta(this).parent;
    crate::device::context(if parent.is_null() { this } else { parent })
}

pub(crate) struct Retained(pub(crate) This);

impl Retained {
    pub(crate) fn new(this: This) -> Self {
        if !this.is_null() {
            add_ref(this);
        }
        Self(this)
    }
}

impl Drop for Retained {
    fn drop(&mut self) {
        if !self.0.is_null() {
            release(self.0);
        }
    }
}

// Private data may carry an IUnknown implemented outside this shim.
struct ComReference(This);

impl ComReference {
    fn new(this: This) -> Self {
        com_ref(this, 1);
        Self(this)
    }
}

impl Drop for ComReference {
    fn drop(&mut self) {
        com_ref(self.0, 2);
    }
}

fn com_ref(this: This, slot: usize) {
    type Method = unsafe extern "system" fn(This) -> u32;
    // SAFETY: the caller supplied an IUnknown pointer. AddRef and Release have the same ABI.
    unsafe {
        let table = *this.cast::<*const *const ()>();
        let method = std::mem::transmute::<*const (), Method>(*table.add(slot));
        method(this);
    }
}

fn drop_object<T>(this: This) {
    // SAFETY: allocation used this T, and the last reference is being released.
    unsafe {
        drop(Box::from_raw(
            this.cast::<Metadata>()
                .sub(1)
                .cast_mut()
                .cast::<Allocation<T>>(),
        ))
    };
}

pub(crate) fn allocate<T>(parent: This, interface: usize, id: ObjectId, abi: T) -> This {
    assert!(std::mem::offset_of!(Allocation<T>, abi) == size_of::<Metadata>());
    if !parent.is_null() {
        add_ref(parent);
    }
    let p = Box::into_raw(Box::new(Allocation {
        meta: Metadata {
            id,
            interface,
            parent,
            drop: drop_object::<T>,
            private: Mutex::default(),
        },
        abi,
    }));
    // SAFETY: this is the address of the ABI object inside the live allocation.
    unsafe { (&raw const (*p).abi).cast() }
}

pub(crate) fn supports(interface: usize, iid: &Iid) -> bool {
    if iid == &ids::UNKNOWN || ids::INTERFACES[interface].contains(iid) {
        return true;
    }
    match interface {
        DEVICE => iid == &ids::PAGEABLE[2],
        LIST | ROOT => ids::PAGEABLE[1..].contains(iid),
        QUEUE | RESOURCE | HEAP | FENCE | DESCRIPTOR_HEAP | PIPELINE | ALLOCATOR | SIGNATURE
        | QUERY => ids::PAGEABLE.contains(iid),
        _ => false,
    }
}

pub(crate) fn validate(interface: usize, iid: *const Iid, out: Out) -> Result<(), HRESULT> {
    write(out, ptr::null());
    match read(iid) {
        None => Err(invalid!()),
        Some(iid) if !supports(interface, &iid) => Err(crate::diag::failed!(
            E_NOINTERFACE,
            "interface index {interface} does not support iid {iid:02x?}"
        )),
        Some(_) if out.is_null() => Err(S_FALSE),
        Some(_) => Ok(()),
    }
}

pub(crate) fn define_record<'a>(
    context: &Context,
    id: ObjectId,
    call: &impl Call<'a>,
) -> Result<(), HRESULT> {
    context
        .state
        .lock()
        .pending
        .push(id, call)
        .map_err(|_| invalid!())
}

pub(crate) fn next_id(kind: ObjectKind) -> Option<ObjectId> {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let index = NEXT.fetch_add(1, Ordering::Relaxed);
    ObjectId::new(kind, index)
}

/// As [`publish`], where the creation record is written by `write_record` with the definitions locked (for a record whose
/// content depends on what earlier definitions held, so that the check and the write cannot be separated by another thread).
pub(crate) fn publish_with(
    this: This,
    out: Out,
    write_record: impl FnOnce(&mut crate::backend::Definitions) -> Result<(), ()>,
) -> HRESULT {
    let done = {
        let mut state = context(this).state.lock();
        write_record(&mut state)
    };
    match done {
        Ok(()) => {
            write(out, this);
            S_OK
        }
        Err(()) => {
            discard(this);
            invalid!()
        }
    }
}

/// Writes a new object and its creation record, publishing the pointer only on success.
pub(crate) fn publish<'a>(this: This, out: Out, call: &impl Call<'a>) -> HRESULT {
    match define_record(context(this), id(this), call) {
        Ok(()) => {
            write(out, this);
            S_OK
        }
        Err(hr) => {
            discard(this);
            hr
        }
    }
}

pub(crate) extern "system" fn query(this: This, iid: *const Iid, out: Out) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let interface = meta(this).interface;
    if interface == DEVICE
        && read(iid).is_some_and(|iid| supports(DXGI_DEVICE, &iid) && iid != ids::UNKNOWN)
    {
        return crate::dxgi::create_device_view(this, iid, out);
    }
    match validate(interface, iid, out) {
        Ok(()) => {
            add_ref(this);
            write(out, this);
            S_OK
        }
        Err(hr) => hr,
    }
}

extern "system" fn add_ref(this: This) -> u32 {
    abi::<Object>(this).refcount.fetch_add(1, Ordering::Relaxed) + 1
}

fn discard(this: This) {
    let metadata = meta(this);
    let parent = metadata.parent;
    (metadata.drop)(this);
    if !parent.is_null() {
        release(parent);
    }
}

extern "system" fn release(this: This) -> u32 {
    let count = abi::<Object>(this).refcount.fetch_sub(1, Ordering::Release) - 1;
    if count == 0 {
        std::sync::atomic::fence(Ordering::Acquire);
        let id = id(this);
        if !id.is_null() {
            let _ = define_record(context(this), id, &ReleaseObject {});
            if id.kind() == Some(ObjectKind::Resource) {
                context(this).state.lock().views.forget(id);
            }
        }
        discard(this);
    }
    count
}

pub(crate) fn parent(this: This) -> This {
    meta(this).parent
}

extern "system" fn get_device(this: This, iid: *const Iid, out: Out) {
    query(parent(this), iid, out);
}

extern "system" fn get_private(
    this: This,
    key: *const Iid,
    bytes: *mut u32,
    out: *mut c_void,
) -> HRESULT {
    let (Some(key), Some(room)) = (read(key), read(bytes)) else {
        return invalid!();
    };
    let private = meta(this).private.lock().unwrap();
    let Some(entry) = private.get(&key) else {
        write(bytes, 0);
        return NOT_FOUND;
    };
    let size = match entry {
        PrivateData::Bytes(data) => data.len(),
        PrivateData::Interface(_) => size_of::<This>(),
    };
    write(bytes, size as u32);
    if out.is_null() {
        return S_OK;
    }
    if (room as usize) < size {
        return MORE_DATA;
    }
    match entry {
        PrivateData::Bytes(data) => {
            // SAFETY: the caller gave room for the stored data.
            unsafe { ptr::copy_nonoverlapping(data.as_ptr(), out.cast(), size) };
        }
        PrivateData::Interface(data) => {
            com_ref(data.0, 1);
            write(out.cast(), data.0);
        }
    }
    S_OK
}

fn replace_private(this: This, key: Iid, data: Option<PrivateData>) {
    let old = {
        let mut private = meta(this).private.lock().unwrap();
        match data {
            Some(data) => private.insert(key, data),
            None => private.remove(&key),
        }
    };
    drop(old);
}

extern "system" fn set_private(this: This, key: *const Iid, size: u32, data: *const u8) -> HRESULT {
    let Some(key) = read(key) else {
        return invalid!();
    };
    if size != 0 && data.is_null() {
        return invalid!();
    }
    replace_private(
        this,
        key,
        (size != 0).then(|| PrivateData::Bytes(slice(data, size as usize).to_vec())),
    );
    S_OK
}

extern "system" fn set_private_interface(this: This, key: *const Iid, other: This) -> HRESULT {
    let Some(key) = read(key) else {
        return invalid!();
    };
    replace_private(
        this,
        key,
        (!other.is_null()).then(|| PrivateData::Interface(ComReference::new(other))),
    );
    S_OK
}

extern "system" fn set_name(this: This, name: *const u16) -> HRESULT {
    const NAME: Iid = ids::iid(0x4cca5fd8921f42c88566150b0a9b6d4c);
    if name.is_null() {
        replace_private(this, NAME, None);
        return S_OK;
    }
    let mut value = Vec::new();
    let mut p = name;
    loop {
        // SAFETY: the caller supplies a null-terminated UTF-16 string.
        let ch = unsafe { p.read() };
        value.extend_from_slice(&ch.to_le_bytes());
        if ch == 0 {
            break;
        }
        // SAFETY: the terminator has not been reached.
        p = unsafe { p.add(1) };
    }
    replace_private(this, NAME, Some(PrivateData::Bytes(value)));
    S_OK
}

pub(crate) fn read<T: Copy>(p: *const T) -> Option<T> {
    // SAFETY: callers pass a readable ABI value or null. Unaligned ABI fields are accepted.
    (!p.is_null()).then(|| unsafe { p.read_unaligned() })
}

pub(crate) fn write<T>(p: *mut T, value: T) {
    if !p.is_null() {
        // SAFETY: the caller supplied a writable output of the ABI type.
        unsafe { p.write_unaligned(value) };
    }
}

pub(crate) fn slice<'a, T>(p: *const T, n: usize) -> &'a [T] {
    if p.is_null() || n == 0 {
        return &[];
    }
    // SAFETY: callers supply a valid array of n elements with the ABI type's alignment.
    unsafe { std::slice::from_raw_parts(p, n) }
}

pub(crate) struct Table(pub(crate) [*const (); TABLE_SLOTS]);
// SAFETY: tables contain immutable code addresses with static lifetimes.
unsafe impl Sync for Table {}

#[derive(Clone, Copy, Debug)]
pub struct SlotInfo {
    pub name: &'static str,
    /// Public method parameters, including `this` and excluding hidden return pointers.
    /// Zero also covers slots with no public implementation.
    pub arguments: u8,
    pub victory: bool,
}

pub fn interfaces() -> &'static [(&'static str, &'static [SlotInfo])] {
    slots::INTERFACES
}

pub(crate) const fn table(interface: usize, old: bool) -> Table {
    let mut t = match (interface, old) {
        (DEVICE, _) => missing_table::<DEVICE, false>(),
        (LIST, true) => missing_table::<LIST, true>(),
        (LIST, false) => missing_table::<LIST, false>(),
        (QUEUE, true) => missing_table::<QUEUE, true>(),
        (QUEUE, false) => missing_table::<QUEUE, false>(),
        (RESOURCE, _) => missing_table::<RESOURCE, false>(),
        (HEAP, _) => missing_table::<HEAP, false>(),
        (FENCE, _) => missing_table::<FENCE, false>(),
        (DESCRIPTOR_HEAP, _) => missing_table::<DESCRIPTOR_HEAP, false>(),
        (PIPELINE, _) => missing_table::<PIPELINE, false>(),
        (ALLOCATOR, _) => missing_table::<ALLOCATOR, false>(),
        (ROOT, _) => missing_table::<ROOT, false>(),
        (SIGNATURE, _) => missing_table::<SIGNATURE, false>(),
        (QUERY, _) => missing_table::<QUERY, false>(),
        (DXGI_DEVICE, _) => missing_table::<DXGI_DEVICE, false>(),
        (DXGI_ADAPTER, _) => missing_table::<DXGI_ADAPTER, false>(),
        (DXGI_FACTORY, _) => missing_table::<DXGI_FACTORY, false>(),
        (DXGI_OUTPUT, _) => missing_table::<DXGI_OUTPUT, false>(),
        _ => panic!("unknown interface"),
    };
    t.0[0] = query as *const ();
    t.0[1] = add_ref as *const ();
    t.0[2] = release as *const ();
    if interface <= QUERY {
        t.0[3] = get_private as *const ();
        t.0[4] = set_private as *const ();
        t.0[5] = set_private_interface as *const ();
        t.0[6] = set_name as *const ();
        if interface != DEVICE {
            t.0[7] = get_device as *const ();
        }
    } else {
        t.0[3] = set_private as *const ();
        t.0[4] = set_private_interface as *const ();
        t.0[5] = get_private as *const ();
    }
    t
}

macro_rules! install {
    ($t:ident; $($offset:literal => $method:path),+ $(,)?) => {
        $($t.0[$offset / 8] = $method as *const ();)+
    };
}
pub(crate) use install;

fn slot_info(interface: usize, slot: usize, old: bool) -> Option<&'static SlotInfo> {
    let index = match (interface, old, slot) {
        (LIST, true, 140..) | (QUEUE, true, 36..) => return None,
        (LIST, true, 59..) | (QUEUE, true, 14..) => slot + 2,
        _ => slot,
    };
    interfaces()[interface].1.get(index)
}

/// The slot's index in the newer layout (the numbering of the slot census).
fn census_slot(interface: usize, slot: usize, old: bool) -> usize {
    if old && matches!((interface, slot), (LIST, 59..) | (QUEUE, 14..)) {
        slot + 2
    } else {
        slot
    }
}

// shortcut: like VIctory's object::missing_table, unwritten methods use one logging
// entry point. Callers that expect an output value or struct need an explicit method.
pub(crate) extern "system" fn missing<const I: usize, const N: usize, const OLD: bool>() -> HRESULT {
    crate::diag::note(I, census_slot(I, N, OLD));
    crate::diag::count_unfilled(I, census_slot(I, N, OLD));
    crate::diag::UNFILLED_CALLS.fetch_add(1, Ordering::Relaxed);
    static LOGGED: [[[AtomicBool; TABLE_SLOTS]; 16]; 2] =
        [const { [const { [const { AtomicBool::new(false) }; TABLE_SLOTS] }; 16] }; 2];
    let shifted = OLD && matches!((I, N), (LIST, 59..) | (QUEUE, 14..));
    if !LOGGED[usize::from(shifted)][I][N].swap(true, Ordering::Relaxed) {
        emit_missing(I, N, OLD);
    }
    E_NOTIMPL
}

#[cold]
fn emit_missing(i: usize, n: usize, old: bool) {
    let interface = interfaces()[i].0;
    let method = slot_info(i, n, old).map_or("unknown slot", |s| s.name);
    crate::log::emit(&format!(
        "{interface}::{method} at offset 0x{:02x} is not written",
        n * 8
    ));
    #[cfg(test)]
    missing_messages().lock().unwrap().push(format!(
        "{interface}::{method} at offset 0x{:02x} is not written",
        n * 8
    ));
}

#[cfg(test)]
pub(crate) fn missing_messages() -> &'static Mutex<Vec<String>> {
    static MESSAGES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    &MESSAGES
}

const fn missing_table<const I: usize, const OLD: bool>() -> Table {
    macro_rules! entries {
        ($($slot:literal)*) => {
            Table([$(missing::<I, $slot, OLD> as *const ()),*])
        };
    }

    entries!(
          0   1   2   3   4   5   6   7   8   9  10  11  12  13  14  15
         16  17  18  19  20  21  22  23  24  25  26  27  28  29  30  31
         32  33  34  35  36  37  38  39  40  41  42  43  44  45  46  47
         48  49  50  51  52  53  54  55  56  57  58  59  60  61  62  63
         64  65  66  67  68  69  70  71  72  73  74  75  76  77  78  79
         80  81  82  83  84  85  86  87  88  89  90  91  92  93  94  95
         96  97  98  99 100 101 102 103 104 105 106 107 108 109 110 111
        112 113 114 115 116 117 118 119 120 121 122 123 124 125 126 127
        128 129 130 131 132 133 134 135 136 137 138 139 140 141 142 143
        144 145 146 147 148 149 150 151 152 153 154 155 156 157 158 159
    )
}

mod slots {
    include!("slots_generated.rs");
}
