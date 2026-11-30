//! Address-space helpers: reserving no-access memory that a caller owns and maps pool pages into.

use std::io;
use tessera_proto::PAGE_SIZE;

/// Reserves `len` bytes of address space with no access, aligned to 64 KiB, and returns its start.
/// The caller owns the range and gives it back with [`release`]. Pool pages are mapped over it with
/// [`crate::Pool::map_pages`].
pub fn reserve(len: usize) -> io::Result<*mut u8> {
    let page = PAGE_SIZE as usize;
    let len = len.next_multiple_of(page);
    let total = len + page;
    // SAFETY: an anonymous mapping at an address chosen by the kernel cannot overlap anything.
    let raw = unsafe {
        libc::mmap(std::ptr::null_mut(), total, libc::PROT_NONE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE, -1, 0)
    };
    if raw == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    let start = raw as usize;
    let aligned = start.next_multiple_of(page);
    // SAFETY: both ranges lie inside the mapping made above and nobody else holds them.
    unsafe {
        if aligned > start {
            libc::munmap(start as *mut _, aligned - start);
        }
        let end = start + total;
        if end > aligned + len {
            libc::munmap((aligned + len) as *mut _, end - (aligned + len));
        }
    }
    Ok(aligned as *mut u8)
}

/// Gives back a range from [`reserve`], whatever is mapped in it now.
///
/// # Safety
/// `ptr` and `len` must be a range returned by [`reserve`] (rounded up to 64 KiB), and nothing may
/// use the range afterwards. Pool mappings inside it must have been unmapped or the pool dropped.
pub unsafe fn release(ptr: *mut u8, len: usize) -> io::Result<()> {
    let len = len.next_multiple_of(PAGE_SIZE as usize);
    // SAFETY: the caller guarantees the range.
    if unsafe { libc::munmap(ptr.cast(), len) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
