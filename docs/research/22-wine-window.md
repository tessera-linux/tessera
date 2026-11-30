# 22. A native window from inside a Wine process (2026-11-28)

Step 4 and step 8 of `docs/research/15-m4-plan.md` ("swapchain from the `.so`", "present with a clear
colour"). Experiment code: `experiments/wine-window/` (Rust cdylib `wine_window.so`, C PE program
`pe/window_test.c`, `run.sh`). Machine: Hyprland 0.56.2 (Wayland), RX 6800 (RADV), wine 11.20-1 from
`/usr` (the `target-remap/bin/wine` wrapper starts its own wineserver and then execs `/usr/bin/wine`),
prefix `<work>/prefix`. Game not running for any run
(`pgrep -af 'victory\.ex[e]'` empty before each). Labels: **measured** (command and output shown),
**read-in-code** (file named), **sourced** (URL), **guess**.

## Summary

| Question | Answer | Label |
|---|---|---|
| Can a Wine unix library connect to the Wayland display from inside a Wine process? | Yes. `WAYLAND_DISPLAY=<display>`, `XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR` are visible to the unix side (the PE side's own environment block shows both unset). | measured |
| Window appears, swapchain presents? | Yes: `hyprctl clients -j` lists it with title, size, `xwayland: False`; `grim` crop shows the generated image; 1,295 frames presented in one run. | measured |
| Which Wine graphics driver is active? | winex11 through XWayland: a Wine window shows `xwayland: True`, class `window_test.exe`. | measured |
| Resize and close without ending the Wine process? | Yes (resize 1100x760 to 800x450 followed; close request released the window, the process ran on and exited 0). | measured |
| Native presenting onto the Wine-owned window (option b)? | Yes via the window's X11 drawable (from `ExtEscape`) and `VK_KHR_xlib_surface`; clear colours visible by `grim`; the swapchain followed a resize. | measured |
| Recommended for first live picture | (a) separate native Wayland window (code exists and is complete). | judgement |
| Recommended for the proper solution | (b2) native swapchain on the Wine window's X11 drawable, (a) as the fallback when the Wine driver is not X11. | judgement |

GPU runs: **6** (limit 10), one at a time, each checked: `journalctl -k -b --no-pager | grep -cE
'amdgpu.*(page fault|timeout|reset)'` printed `0` after every one.

## 1. The smallest experiment: smoke

Build (output outside the tree) and run:

```
$ OUT="<scratch>/ww" experiments/wine-window/build.sh      # cargo build --release --offline; mingw gcc
built in <scratch>/ww
$ experiments/wine-window/run.sh "<scratch>/ww" smoke
--- hyprctl poll 11 (seen 1)
{'address': '0x55b3d8a1d490', 'title': 'tessera wine-window smoke', 'class': 'tessera-wine-window', 'at': [1514, 388], 'size': [1100, 760], 'floating': True, 'xwayland': False, 'pid': 342702, 'focusHistoryID': 0, 'fullscreen': 0}
wine exit status 0
compositor polls that saw the window: 16
load unix library: status 0
PE side: GetCurrentProcessId 32; env WAYLAND_DISPLAY=(unset) XDG_RUNTIME_DIR=(unset) DISPLAY=:0
[wine_window] window up: device AMD Radeon RX 6800 (RADV NAVI21); ... (chose B8G8R8A8_UNORM); present modes [MAILBOX, FIFO, IMMEDIATE] (chose FIFO); xdg configured after 354.862µs; WAYLAND_DISPLAY=Some("<display>") XDG_RUNTIME_DIR=Some("$XDG_RUNTIME_DIR"); swapchain 640x360 x3 images
smoke: ntstatus 0 status 0 frames 120 mean 7.497 ms max 23.292 ms min 0.074 ms; call took 911.9 ms (unix side 911.9 ms)
PE process still alive after the window is gone: yes
$ journalctl -k -b --no-pager | grep -cE 'amdgpu.*(page fault|timeout|reset)'
0
```

Measured facts from it:

- The unix library (a Rust cdylib, std plus `ash`, `wayland-client` with `client_system`) loads the system
  `libvulkan.so` and `libwayland-client.so` inside the Wine process with no trouble. The window, the Wayland
  connection, the Vulkan instance, device and swapchain all live on one plain `std::thread` of the library;
  the PE thread waited in the entry (911.9 ms for 120 frames).
- The Wayland window is `xwayland: False`: a native Wayland client, not an XWayland window. The window opens at
  Hyprland's floating default 1100x760 (the first swapchain 640x360 was recreated at the configured size).
- No conflict with Wine's own driver connection: Wine's winex11 talks X to XWayland, our connection is a second,
  independent Wayland client. winewayland is not loaded (see section 2).
- The compositor lists the window while it is up (16 polls of about 55 ms saw it); presents succeeded (120).
- Surface formats: 99 entries reported, 9 distinct (the list repeats; cause not looked at). The library picks
  `B8G8R8A8_UNORM` (keeps bytes; the sRGB formats would re-encode) and `FIFO` (vsync).
- Env: the PE side's `getenv` saw `WAYLAND_DISPLAY` unset and `DISPLAY=:0`; the Rust side's `std::env::var` saw
  `WAYLAND_DISPLAY=<display>`. So the unix library has the host environment (measured); do not read it from the PE side.

## 2. Which Wine driver, and the title's window

**Measured**: a Wine window (class `tessera_wine_title_standin`, created by the PE program) is listed by the
compositor as

```
{'title': 'tessera wine-window wine-owned', 'class': 'window_test.exe', 'at': [1466, 340], 'size': [1100, 760], 'floating': True, 'xwayland': True, ...}
```

(command: `run.sh <out> xwin 2`). So the driver is winex11 on XWayland (`DISPLAY=:0` is set in this session; Wine
11.20 loads `winex11.so` first; `winewayland.so` is installed but unused here). Under this setup the title's
window is an XWayland window and the native window of option (a) is a Wayland window: two windows of two kinds.
Whether the Windows registry `Drivers\Graphics` value is set: not set (`grep Graphics` in `user.reg` shows nothing
for it); the default applies.

**What Wine exposes (read-in-code, sourced from the wine-11.20 tree on the GitHub mirror,
`https://raw.githubusercontent.com/wine-mirror/wine/wine-11.20/dlls/winex11.drv/{init.c,vulkan.c,x11drv.h}`,
`include/wine/vulkan_driver.h`, `dlls/winevulkan/vulkan_private.h`; gitlab.winehq.org refused the fetch):**

- winex11 answers `ExtEscape(hdc, X11DRV_ESCAPE = 6789, {code = X11DRV_GET_DRAWABLE = 1})` with the DC's X
  drawable (a `Window` id) and the DC rectangle. This is how Windows-side code gets the X id of an HWND.
- winevulkan creates the Windows-visible `VkSurfaceKHR` as a client-side wrapper whose `host_handle` is the real
  host surface; X11DRV creates that host surface with `vkCreateXlibSurfaceKHR(gdi_display, client window)`.
  Instance, device, and surface objects carry `unix_handle`/`host` pointers to private structs.

### Option (a): separate native top-level window beside the title's

- Works (section 1 and 3). Effort: done in the experiment (about 1 session to adopt in tessera-native).
- Input: **read-in-code** `vendor/victory-hle/src/modules/gameinput.rs`: pads come from `XInputGetState(slot)` with no
  focus test (lines about 1183 to 1190); only the keyboard path is gated by `focused()` (line 1291, "foreground
  window belongs to our process"). So controller input does not depend on which window has focus; keyboard does.
- **Measured** (`run.sh <out> both 2`, one run): with the Wine window up, then the native window created and
  presenting for 2.4 s, Wine's `GetForegroundWindow()` stayed the Wine window (process 32, ours) in all 8 samples
  (`both: t=300 ms foreground 000000000003004E, process 32 (ours 32), GetFocus 000000000003004E ...`), so
  `focused()` stays true. Not measured: whether key events still reach Wine when the compositor's focus sits on the
  native window (the earlier runs show the native window gets compositor focus: `focusHistoryID: 0`). Guess: XWayland
  sends no key events to the Wine window while a Wayland window holds the keyboard focus, so the keyboard would not
  reach the title until the user focuses the Wine window; to be measured with a key injection, which was not done
  (it would act on the user's session).
- Risks: two windows (Wine's stays empty); focus and Alt-Tab behaviour; Wine-side fullscreen requests do not reach
  our window. Works regardless of Wine's graphics driver (X11 or Wayland).

### Option (b): present onto the title's own window

Two variants.

**(b1) Windows side creates a `VkSurfaceKHR` through winevulkan and the native side uses it.** A surface belongs
to one `VkInstance` (Vulkan spec: surface objects are created from an instance and used with devices of it). So the
native library would have to use the *winevulkan instance's host `VkInstance`*, taken out of Wine's private
wrapper structs (`unix_handle` then `host.instance`; read-in-code, layout private and changed between Wine
versions), or hand the native side's instance to winevulkan, which has no API for it. Not tested. Effort: high;
risk: high (ABI of private Wine structs; Wine owns the swapchain's client window and resizes it itself). Not recommended.

**(b2) The native side makes its own instance and a `VK_KHR_xlib_surface` on the X drawable of the Wine window.**
Tested (`run.sh <out> xwin 3`): the PE program creates a Wine window, pumps messages, calls
`ExtEscape(dc, 6789, GET_DRAWABLE)`, hands the id to the unix library, which opens its own Xlib connection
(`XOpenDisplay(NULL)`), calls `vkCreateXlibSurfaceKHR`, makes a swapchain and presents clear colours for 800
frames while the PE main thread keeps pumping messages:

```
xwin: HWND 000000000003004E
xwin: ExtEscape(X11DRV_ESCAPE, GET_DRAWABLE) -> 1, drawable 0x3200003, dc_rect (0,0,1650,1140)
xwin: status 0 frames 800 mean 6.230 ms max 34.008 ms final swapchain 1200x675 resizes 1
xwin: info device AMD Radeon RX 6800 (RADV NAVI21); 2 surface formats reported, 2 distinct [B8G8R8A8_SRGB, B8G8R8A8_UNORM] (chose B8G8R8A8_UNORM); present modes [IMMEDIATE, MAILBOX, FIFO, FIFO_RELAXED] (chose FIFO)
xwin: window still valid after native presenting: 0      (the run's close dispatch had ended it by then; see below)
```

- Visible: `grim -g "1490,364 1100x760"` of the compositor output while presenting shows one uniform
  purple-grey clear colour filling the window (viewed, not numerically sampled).
- Resize: Hyprland resized it to 800x450 (`hyprctl dispatch 'hl.dsp.window.resize({ x = 800, y = 450 })'`; window
  `[800, 450]`), the swapchain followed to 1200x675 (XWayland physical pixels at scale 1.5), one recreate.
- Frame interval 6.23 mean, in line with the 160 Hz output the window sits on (6.25 ms); the first xwin run
  (240 frames) gave 6.16 ms mean, max 6.55 ms. The Wayland live path's 7.7 ms mean includes a 14.7 MB upload and a
  blit per frame; the reason for it being above 6.25 ms is not measured.
- Close: when the compositor closed the Wine window (WM_CLOSE, our test wndproc called `DestroyWindow`), this run's
  native thread had already finished, so what the native side does when the X window vanishes under it was not
  measured here. Guess: `vkAcquire/Present` returns `ERROR_SURFACE_LOST_KHR`; the library code maps any frame error
  to "closed". That the title keeps running is Wine's own business (the window belongs to the title).
- What the title does to the window meanwhile is unmeasured: here the PE program never drew into it. In the real
  run the shim owns the title's presents (the host never gets a swapchain on that HWND from the title), so nothing
  should draw on it; **guess**, not checked in the shim code.
- Effort: low (the experiment shows the whole path; the shim needs a call that returns the drawable of the title's
  HWND, 10 lines). Risks: depends on winex11 (XWayland); `ExtEscape` is a private but old Wine interface (present in
  wine-11.20, read-in-code); under a future winewayland driver it does not exist, then fall back to (a).

### Option (c): Windows side owns the swapchain (winevulkan), native side renders into shared images

- Read in `docs/architecture.md` 6.6 as the first choice, untested. This needs: a Windows-side VkInstance, device
  and swapchain through winevulkan (which creates the client X window and an xlib surface itself, as read in
  `vulkan.c` above), shared images between two different Vulkan devices (the native renderer's and winevulkan's):
  external memory import in winevulkan's device (`VK_KHR_external_memory_win32` is mapped to the fd extension by
  winex11, read-in-code in `X11DRV_map_device_extensions`), synchronisation between the two devices (external
  semaphores) and a copy on the winevulkan side. Effort: high (several sessions); risk: medium to high (two devices,
  cross-device sync, one more copy per frame, `experiments/memory-export` proved only buffers). Benefit over (b2):
  Wine fully owns the window and swapchain, so any Wine driver works. Not tested here.

### Ranking

| | Effort | Risk | Works today (measured) | One window | Keyboard goes to title | Needs winex11 |
|---|---|---|---|---|---|---|
| (a) separate Wayland window | lowest | low | yes, with resize/close | no (two) | unmeasured (see above) | no |
| (b2) xlib surface on Wine's drawable | low | low to medium | yes, clear colour + resize | yes | yes (Wine's own window) | yes |
| (b1) winevulkan surface unwrapped | high | high | no | yes | yes | no |
| (c) shared images, Windows swapchain | high | medium to high | no | yes | yes | no |

**Recommendation.** First live picture: (a). It is the most complete proven path (the full blit, resize, close
and counters exist and are tested, and nothing about the title or Wine's window is touched). Proper solution:
(b2), keeping (a) as a fallback for a non-X11 Wine driver; it gives one window with the title's own focus and
input, for about the same effort, and it is already shown to present and follow resizes. (c) only if (b2) fails
in the live path for a reason found there. This is a judgement; what would prove (b2) wrong: a live run where
presents onto the title's X window fail, flicker against Wine's repaint, or the keyboard stops reaching the title.

## 3. The live-path shape: `present(RGBA, w, h)` at vsync, resize and close

The experiment's entry set and what it proved (one run with ACTIONS=1, 10 s, second run to see the screenshots):

```
$ ACTIONS=1 experiments/wine-window/run.sh <out> live 10
--- hyprctl poll 29 (seen 20)  {... 'size': [1100, 760], 'xwayland': False, ...}
--- grim crop 1442,316 1100x760
--- resize to 800x450: ok
--- window now: [1592, 471] [800, 450] 1
--- close: ok
--- active window is not ours (0x55b3d84b9d60), close skipped      (guard: only act on our own window)
wine exit status 0
t=1.0s state: closed 0 size 1100x760 presented 136 uploads 109 dropped 16 resizes 1; PE frames handed over 126 (mean copy 0.82 ms, worst 2.51 ms)
[wine_window] compositor asked the window to close; releasing it, the thread stays
present says: window closed (status 4); PE loop continues, process alive
t=9.0s state: closed 1 size 800x450 presented 1124 uploads 921 dropped 179 resizes 2; PE frames handed over 1101 (mean copy 0.77 ms, worst 3.72 ms)
destroy: ntstatus 0 status 0 frames 1124 mean interval 7.664 ms max 38.068 ms min 0.068 ms; rejected presents 195
PE process still alive after the window is gone: yes
```

- The generated image is 2560x1440 (diagonal colour ramp, 160 px grid lines, red 8 px border, a white bar that
  moves 16 px a frame). `grim` of the 1100x760 window (viewed): the image letterboxed 16:9 with black bars; after the
  resize to 800x450 the image fills the window; the border, ramp and moving bar are there. (The thin grid lines
  alias away in the downscaled picture: the blit filter is `LINEAR`, a 3.2x reduction. A better filter is a
  decision for later.)
- Vsync: `FIFO`; 1,295 frames in 10 s in the first run (about 130 a second), 1,124 in 9 s in the second; the monitor
  the window sits on is the 160 Hz DP-3 (`hyprctl monitors -j`: DP-3 3840x2160 160 Hz scale 1.5, DP-1 1920x1080
  75 Hz). That the rate is below 160 is measured; why is not.
- Producer pacing: the PE loop ran freely (sleep 6 ms) and the library kept the newest frame (two staging
  buffers; an unshown older frame is counted `dropped`: 179 of 1,101). A real producer hands over one frame per
  game frame.
- The PE-side copy into the staging buffer: mean 0.8 ms for 14.7 MB (2560x1440x4), worst 7.8 ms.
- Close does not end the process: the thread releases the swapchain, the surface and the toplevel, sets `closed`,
  `present` returns status 4; the Wine process exited 0 by itself.
- Resize: `xdg_toplevel.configure` size changes the swapchain (`resizes` counter 1 then 2); out-of-date and
  suboptimal results also trigger a recreate.

GPU runs so far: smoke (1), live (2), live with actions (3), xwin (4), xwin with actions (5), both (6).

## 4. Proposed API for `crates/tessera-native`

The native library is the engine's own process, so the presenter should be a Rust type inside the library on the
engine's `VkInstance`/`VkDevice`, not only a PE-visible entry. The experiment's code is the starting point
(`experiments/wine-window/src/lib.rs`: `Gfx`, `window_thread`, `xwin_run`).

```rust
/// Where the picture goes.
pub enum PresentTarget {
    /// Option (a): own xdg toplevel on the host's Wayland display (from the unix side's environment).
    OwnWaylandWindow { title: String, initial_size: (u32, u32) },
    /// Option (b2): the X11 drawable of the title's HWND (from ExtEscape X11DRV_GET_DRAWABLE on the PE side).
    WineX11Drawable { drawable: u64 },
}

pub struct PresenterConfig {
    pub target: PresentTarget,
    /// Size of the pictures handed over (2560x1440 for the title).
    pub source_size: (u32, u32),
}

pub enum PresentResult { Shown, Dropped /* replaced a newer frame */, Closed, SizeMismatch }

pub struct WindowState { pub closed: bool, pub size: (u32, u32), pub presented: u64, pub uploads: u64,
                         pub dropped: u64, pub resizes: u32 }

impl Presenter {
    /// Needs instance extensions VK_KHR_surface + VK_KHR_wayland_surface (or VK_KHR_xlib_surface) and device
    /// extension VK_KHR_swapchain, and a queue family that can present (the experiment used family 0 of the RX 6800,
    /// checked with vkGetPhysicalDeviceSurfaceSupportKHR). Spawns the window thread; returns when the first
    /// swapchain exists or with an error string.
    pub fn new(vk: &VulkanHandles /* entry, instance, phys, device, present queue + its mutex */, cfg: PresenterConfig) -> Result<Presenter, String>;

    /// Proven in the experiment: copies `width*height*4` RGBA8 bytes (row stride in bytes, 0 = tight) into one of
    /// two host-visible staging buffers; the window thread uploads the newest one and blits it, letterboxed and
    /// linearly filtered, to the swapchain image at vsync (FIFO). Never blocks on the display. Cost measured: 0.8 ms
    /// mean for 2560x1440.
    pub fn present_rgba(&self, rgba: &[u8], width: u32, height: u32, stride: usize) -> PresentResult;

    /// The live path: the engine's final image (VkImage on the same device, TRANSFER_SRC usable, layout given), the
    /// optional semaphore to wait for. The window thread records the same letterboxed blit from it. NOT proven in
    /// the experiment (it only blits its own uploaded image); needs the shared queue to be externally synchronised.
    pub fn present_image(&self, image: vk::Image, layout: vk::ImageLayout, size: (u32, u32), wait: Option<vk::Semaphore>) -> PresentResult;

    pub fn state(&self) -> WindowState;      // closed, current window size, counters
    pub fn close(self);                       // stops the thread, destroys swapchain/surface/toplevel/device objects it made
}
```

Rules the experiment found (all measured unless marked):

1. The window, the Wayland connection, event reading and every swapchain call stay on the presenter's own thread;
   the PE side and the engine never touch them.
2. Read Wayland events every loop with `prepare_read()` + `read()` + `dispatch_pending()` (libwayland reads
   non-blocking); `dispatch_pending` alone never receives a configure or close event (the earlier
   `wayland-vk-swapchain` experiment never reads, so it never saw a close).
3. Closing the window releases swapchain, surface and toplevel but not the thread or the Vulkan device; the engine
   gets `Closed` from `present_*` and decides (the task asked that closing must not end the Wine process; it did not).
4. Swapchain extent on Wayland is the compositor's configure size (`current_extent` is 0xFFFFFFFF there); on X11
   it is the window's size and a resize arrives as `ERROR_OUT_OF_DATE_KHR`/suboptimal.
5. Choose `B8G8R8A8_UNORM` (bytes unchanged), not `SRGB` formats; the source image is `R8G8B8A8_UNORM`, so the
   blit converts byte order. Colour management and HDR: not looked at.
6. PE-visible entries for testing only (the experiment's argument structs, `repr(C)`): `smoke`, `create`,
   `present`, `state`, `destroy`, `xwin`, as in `lib.rs`. The shim does not need them in the live path if the
   engine calls the presenter directly; the shim only has to pass the title's drawable id once, if (b2) is used:
   `ExtEscape(GetDC(hwnd), 6789, {1}, ...)` as in `window_test.c`.
7. The experiment's Vulkan device is its own; the real one is the engine's, so the instance must enable the
   surface extensions at creation. This changes `tessera-render`'s instance creation (replay has no window): make
   it opt-in so replay keeps working without a display.

## 5. Not measured or not done

- Keyboard delivery to the title with the native window focused (needs key injection).
- What the native thread does when Wine destroys the X window under it (option b2), and Wine repainting the
  drawable (nothing in the test draws into it).
- `present_image` from the engine's own device and the swapchain-less sharing (c).
- HDR, fractional-scale quality, `wp_presentation` timing; frame rate below the 160 Hz refresh (cause unknown).
- Frame counts are one sample per run; no repeat of the timing numbers.

A build run without `CARGO_TARGET_DIR` left 206 MB in `experiments/wine-window/target`.
