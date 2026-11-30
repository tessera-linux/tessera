use crate::diag::invalid;
use std::ptr;

use tessera_proto::object::ObjectId;

use crate::object::*;

pub(crate) const ADAPTER_LUID: u64 = 1;

fn hand_out(device: This, interface: usize, table: &'static Table, out: Out) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    write(
        out,
        allocate(device, interface, ObjectId::NULL, ObjectHeader::new(table)),
    );
    S_OK
}

fn open(
    device: This,
    interface: usize,
    table: &'static Table,
    iid: *const Iid,
    out: Out,
) -> HRESULT {
    if let Err(hr) = validate(interface, iid, out) {
        return hr;
    }
    hand_out(device, interface, table, out)
}

pub(crate) fn create_device_view(device: This, iid: *const Iid, out: Out) -> HRESULT {
    open(device, DXGI_DEVICE, &DEVICE_TABLE, iid, out)
}

extern "system" fn device_query(this: This, iid: *const Iid, out: Out) -> HRESULT {
    if read(iid).is_some_and(|iid| supports(DEVICE, &iid)) {
        return query(parent(this), iid, out);
    }
    query(this, iid, out)
}

extern "system" fn adapter_parent(this: This, iid: *const Iid, out: Out) -> HRESULT {
    open(parent(this), DXGI_FACTORY, &FACTORY_TABLE, iid, out)
}

extern "system" fn parent_adapter(this: This, iid: *const Iid, out: Out) -> HRESULT {
    open(parent(this), DXGI_ADAPTER, &ADAPTER_TABLE, iid, out)
}

extern "system" fn device_adapter(this: This, out: Out) -> HRESULT {
    hand_out(parent(this), DXGI_ADAPTER, &ADAPTER_TABLE, out)
}

fn enumerate(this: This, interface: usize, table: &'static Table, index: u32, out: Out) -> HRESULT {
    if index != 0 {
        write(out, ptr::null());
        return NOT_FOUND;
    }
    hand_out(parent(this), interface, table, out)
}

extern "system" fn factory_adapters(this: This, index: u32, out: Out) -> HRESULT {
    enumerate(this, DXGI_ADAPTER, &ADAPTER_TABLE, index, out)
}

extern "system" fn adapter_outputs(this: This, index: u32, out: Out) -> HRESULT {
    enumerate(this, DXGI_OUTPUT, &OUTPUT_TABLE, index, out)
}

#[repr(C)]
struct AdapterDesc {
    name: [u16; 128],
    vendor: u32,
    device: u32,
    subsystem: u32,
    revision: u32,
    dedicated_video: usize,
    dedicated_system: usize,
    shared_system: usize,
    luid: u64,
}

const _: () = assert!(size_of::<AdapterDesc>() == 0x130);

extern "system" fn adapter_desc(_: This, out: *mut AdapterDesc) -> HRESULT {
    if out.is_null() {
        return invalid!();
    }
    let mut name = [0; 128];
    for (slot, unit) in name
        .iter_mut()
        .zip("tessera recording adapter".encode_utf16())
    {
        *slot = unit;
    }
    let (video, system) = crate::hooks::title_memory();
    // shortcut: the memory figures are the console model's (`hooks::set_title_memory`), not a renderer budget.
    write(
        out,
        AdapterDesc {
            name,
            vendor: 0x1002,
            device: 0,
            subsystem: 0,
            revision: 0,
            dedicated_video: video,
            dedicated_system: 0,
            shared_system: system,
            luid: ADAPTER_LUID,
        },
    );
    S_OK
}

extern "system" fn is_current(_: This) -> i32 {
    1
}

extern "system" fn stereo_enabled(_: This) -> i32 {
    0
}

#[repr(C)]
struct Mode {
    width: u32,
    height: u32,
    refresh: [u32; 2],
    format: u32,
    scanlines: u32,
    scaling: u32,
    flags: u32,
}

const _: () = assert!(size_of::<Mode>() == 32);

extern "system" fn modes(_: This, _: u32, _: u32, count: *mut u32, out: *mut Mode) -> HRESULT {
    let Some(room) = read(count) else {
        return invalid!();
    };
    write(count, 1);
    if out.is_null() {
        return S_OK;
    }
    if room == 0 {
        return MORE_DATA;
    }
    // shortcut: the mode is synthetic. A display with other capabilities requires querying the connected backend.
    write(
        out,
        Mode {
            width: 3840,
            height: 2160,
            refresh: [60, 1],
            format: 0,
            scanlines: 1,
            scaling: 0,
            flags: 0,
        },
    );
    S_OK
}

static DEVICE_TABLE: Table = {
    let mut t = table(DXGI_DEVICE, false);
    install!(t; 0x00 => device_query, 0x30 => parent_adapter, 0x38 => device_adapter);
    t
};

static ADAPTER_TABLE: Table = {
    let mut t = table(DXGI_ADAPTER, false);
    install!(t; 0x30 => adapter_parent, 0x38 => adapter_outputs, 0x40 => adapter_desc);
    t
};

static FACTORY_TABLE: Table = {
    let mut t = table(DXGI_FACTORY, false);
    install!(t; 0x38 => factory_adapters, 0x60 => factory_adapters, 0x68 => is_current, 0x70 => stereo_enabled);
    t
};

static OUTPUT_TABLE: Table = {
    let mut t = table(DXGI_OUTPUT, false);
    install!(t; 0x30 => parent_adapter, 0xa8 => modes);
    t
};
