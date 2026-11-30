# wayland-vk-swapchain: option (ii), a native Wayland window + VK_KHR_wayland_surface + swapchain (question 4)

Plain native Rust program (no Wine). Dependencies: ash 0.38.0, wayland-client 0.31.15, wayland-protocols 0.32.13,
wayland-backend 0.3.17 (feature client_system, to get the wl_display pointer for Vulkan). No toolkit.
It opens a 640x360 xdg toplevel on the current compositor for about 30 ms, clears and presents 120 frames.
Not verified: that the window was visibly drawn (no screenshot taken); frame callbacks are not used, so the
frame interval below is not display-paced.

## Build and run

    CARGO_TARGET_DIR=<dir> cargo build --release && <dir>/release/wayland_vk_swapchain

## Output from one run under Hyprland on Wayland

```
wayland: connected, xdg toplevel configured after 311.02µs
device: AMD Radeon RX 6800 (RADV NAVI21)
queue family 0 can present to the Wayland surface: true
present modes [MAILBOX, FIFO, IMMEDIATE]; min/max images 3/0; current extent 4294967295x4294967295; first format R16G16B16A16_SFLOAT
swapchain created: 640x360, 4 images, present mode MAILBOX
presented 120 frames: mean frame interval 0.11 ms, max 1.71 ms (mode MAILBOX); total run 31.84353ms
closed by compositor during the run: false
```
