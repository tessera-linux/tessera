// Native (no Wine) run of the same test: reserves address space with mmap and calls run().
fn main() {
    let span: usize = 1280 << 20;
    let base = unsafe {
        libc::mmap(std::ptr::null_mut(), span, libc::PROT_READ | libc::PROT_WRITE,
                   libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0)
    };
    assert!(base != libc::MAP_FAILED);
    vk_placed_map::run(base as usize, span);
}
