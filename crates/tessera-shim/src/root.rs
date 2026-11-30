//! Root signature serialization entry points.

use crate::diag::invalid;
use std::ffi::{CStr, c_void};
use std::sync::OnceLock;

use crate::object::{E_NOTIMPL, HRESULT, Iid, read, write};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Desc {
    parameter_count: u32,
    parameters: *const c_void,
    sampler_count: u32,
    samplers: *const c_void,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VersionedDesc {
    version: u32,
    desc: Desc,
}

type BlobOut = *mut *mut c_void;
type Serialize = unsafe extern "system" fn(*const Desc, u32, BlobOut, BlobOut) -> HRESULT;
type SerializeVersioned =
    unsafe extern "system" fn(*const VersionedDesc, BlobOut, BlobOut) -> HRESULT;
type Deserialize = unsafe extern "system" fn(*const u8, usize, *const Iid, BlobOut) -> HRESULT;

fn host_export(name: &CStr) -> Option<usize> {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
            fn GetProcAddress(
                module: *mut c_void,
                name: *const std::ffi::c_char,
            ) -> Option<unsafe extern "system" fn()>;
        }
        static MODULE: OnceLock<usize> = OnceLock::new();
        let module = *MODULE.get_or_init(|| {
            let name: Vec<u16> = "d3d12.dll".encode_utf16().chain([0]).collect();
            // SAFETY: this is a terminated system DLL name and a null file handle.
            unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), 0x800) as usize }
        });
        if module == 0 {
            return None;
        }
        // SAFETY: the module stays loaded and the requested export name is terminated.
        unsafe { GetProcAddress(module as *mut c_void, name.as_ptr()) }.map(|f| f as usize)
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        None
    }
}

fn host_flags(desc: &mut Desc) {
    // shortcut: VIctory strips the console-only flags for the host serializer. Signatures that depend on them lose those flags.
    desc.flags &= !0xff00_0000;
}

/// Serializes a root signature with the Windows D3D12 serializer.
///
/// # Safety
/// The description and output pointers must satisfy the D3D12 serializer's ABI.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn D3D12SerializeRootSignature(
    desc: *const Desc,
    version: u32,
    blob: BlobOut,
    error: BlobOut,
) -> HRESULT {
    write(blob, std::ptr::null_mut());
    write(error, std::ptr::null_mut());
    let Some(mut desc) = read(desc) else {
        return invalid!();
    };
    if blob.is_null() {
        return invalid!();
    }
    static FUNCTION: OnceLock<Option<usize>> = OnceLock::new();
    let Some(address) = *FUNCTION.get_or_init(|| host_export(c"D3D12SerializeRootSignature"))
    else {
        return E_NOTIMPL;
    };
    host_flags(&mut desc);
    // SAFETY: the linked system export has this signature and the caller supplied the pointer arguments.
    unsafe { std::mem::transmute::<usize, Serialize>(address)(&desc, version, blob, error) }
}
pub use D3D12SerializeRootSignature as serialize;

/// Serializes a versioned root signature with the Windows D3D12 serializer.
///
/// # Safety
/// The description and output pointers must satisfy the D3D12 serializer's ABI.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn D3D12SerializeVersionedRootSignature(
    desc: *const VersionedDesc,
    blob: BlobOut,
    error: BlobOut,
) -> HRESULT {
    write(blob, std::ptr::null_mut());
    write(error, std::ptr::null_mut());
    let Some(mut desc) = read(desc) else {
        return invalid!();
    };
    if blob.is_null() {
        return invalid!();
    }
    static FUNCTION: OnceLock<Option<usize>> = OnceLock::new();
    let Some(address) =
        *FUNCTION.get_or_init(|| host_export(c"D3D12SerializeVersionedRootSignature"))
    else {
        return E_NOTIMPL;
    };
    host_flags(&mut desc.desc);
    // SAFETY: the linked system export has this signature and the caller supplied the pointer arguments.
    unsafe { std::mem::transmute::<usize, SerializeVersioned>(address)(&desc, blob, error) }
}
pub use D3D12SerializeVersionedRootSignature as serialize_versioned;

/// Opens a root signature blob produced by the Windows serializer.
///
/// # Safety
/// The input must be readable for `size` bytes and `iid` and `out` must be valid for their ABI types.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn D3D12CreateRootSignatureDeserializer(
    blob: *const u8,
    size: usize,
    iid: *const Iid,
    out: BlobOut,
) -> HRESULT {
    write(out, std::ptr::null_mut());
    if blob.is_null() || size == 0 || iid.is_null() || out.is_null() {
        return invalid!();
    }
    static FUNCTION: OnceLock<Option<usize>> = OnceLock::new();
    let Some(address) =
        *FUNCTION.get_or_init(|| host_export(c"D3D12CreateRootSignatureDeserializer"))
    else {
        return E_NOTIMPL;
    };
    // SAFETY: the linked system export has this signature and the caller supplied the pointer arguments.
    unsafe { std::mem::transmute::<usize, Deserialize>(address)(blob, size, iid, out) }
}
pub use D3D12CreateRootSignatureDeserializer as create_deserializer;
