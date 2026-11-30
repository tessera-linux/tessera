# 27. One window: the picture in the title's own Wine window (2026-11-28)

Builds option (b2) of `docs/research/22-wine-window.md` into the live path. Labels: **measured** (command and output shown),
**read-in-code** (file named), **guess**. Machine and session as in research/22 (Hyprland, XWayland scale 1.5, RX 6800 / RADV,
wine 11.20, prefix `<work>/prefix`). No game ran (`pgrep -af 'victory\.ex[e]'` empty before every build and
run).

## Summary

| Question | Answer | Label |
|---|---|---|
| Does the picture appear in the exe's own Win32 window, with exactly one window of the test on screen? | Yes. `hyprctl clients -j` lists 1 window of the test while presenting and after the resize, 0 after the close (runs 3 and 4). | measured |
| Is that window white? | No. `grim` on its geometry: white share 0.000, mean RGB (40,72,167) while presenting; the picture (cycling colour, letterboxed with black bars) and MangoHud are visible in the PNG. | measured |
| Does the swapchain follow a resize? | Yes: swapchain 1650x1140 became 792x416 after `SetWindowPos` (800x450 asked, client 792x416 reported by Wine). | measured |
| Does closing the window crash anything? | No. xcb `GetGeometry` answers "no such window", the presenter releases its swapchain and surface, the renderer goes on, 60 more presents ran, exit status 0. | measured |
| Fallback to a window of our own? | Works. With the drawable forced to fail, the shim logs the fallback after 3 s and a second window (title `tessera`, class `tessera`, `xwayland: False`) shows the pictures. | measured |
| Exit status of the self-test | 0 now. The control without the orderly shutdown prints `FATAL: exception not rethrown` and exits 1, as before. | measured |
| What painted the window white, and did we change it? | Wine/the exe's class brush paints it white when nothing presents (measured: white share 1.000 in the fallback run). Our presents overwrite it. Leaving the white class brush alone (control) was not white either. The shim still sets the class brush to none as a precaution. | measured; the precaution's value for the game's window is unmeasured |
| Is it done for the game? | NOT measured with the game (no game run was allowed). | not measured |

GPU runs: **7** (limit 10), all inside `run_live.sh`, one at a time; after each, `journalctl -k -b --no-pager | grep -cE
'amdgpu.*(page fault|timeout|reset)'` printed `0` (before the first run: `0`).

## What was built

| Piece | Where |
|---|---|
| `LIVE_TARGET` entry 14 (`LiveTargetArgs`), `LIVE_WINDOW_DEFERRED` flag, `WindowMode` (`title`/`own`/`off`, `parse`, `live_flags`); `ABI_VERSION` stays 3 (additive; `COUNT` is 15) | `crates/tessera-proto/src/native.rs` |
| the `live_target` entry; `LIVE_INIT` accepts the deferred flag (only with `LIVE_WINDOW`) | `crates/tessera-native/src/lib.rs` |
| `Live::set_target(TargetRequest)`: the renderer thread releases the old window (its thread is joined) and makes the new one; test pattern for a `Present` with no resource (`TESSERA_WINDOW_TEST_PATTERN=1`); a plane whose resource is `ObjectId::NULL` counts as "no resource" | `crates/tessera-render/src/live.rs` |
| `PresentTarget::WineX11Drawable`: own xcb connection (dlopen of `libxcb.so.1`), `VK_KHR_xcb_surface`, swapchain follows the X window's size, liveness poll, `Presenter::present_clear` | `crates/tessera-render/src/present.rs` |
| `window.rs`: finds the title's window, `ExtEscape` for the X11 drawable, state machine with fallback, `LIVE_TARGET` calls | `crates/tessera-shim/src/window.rs`, `unix.rs`, `backend.rs` (`present_tick`), `queue.rs` (one call in `present`) |
| orderly shutdown: `shutdown_native`, exported `tessera_shim_shutdown`, `hooks::shutdown_native`, facade `atexit` and `save_pipeline_cache` | `crates/tessera-shim/src/unix.rs`, `device.rs`, `hooks.rs`; `vendor/victory-gpu-facade/src/{device,pipeline}.rs` |
| `WINDOW=title|own|off` | `tools/run-tessera-live.sh` |
| self-test | `crates/tessera-shim/tests/wine/{live_selftest.c,run_live.sh,build_live.sh,sample_window.py}` |

### One change outside my files is needed and is NOT applied in the tree

The Vulkan instance is made in `crates/tessera-render/src/device.rs` (another agent's file) with `VK_KHR_wayland_surface` only. An
xcb surface needs `VK_KHR_xcb_surface` enabled at instance creation. **Without this patch `WINDOW=title` falls back to the own
window with the log line `the Vulkan instance was made without VK_KHR_xcb_surface`** (read-in-code: `xcb_surface_available` in
`present.rs` asks the loader for `vkCreateXcbSurfaceKHR`; the loader hands out WSI entry points only for enabled extensions: a
guess about the loader, the self-test run without it was not made). Patch for `create_shared_gpu_with`, replacing the
`if has(khr::surface::NAME) && has(khr::wayland_surface::NAME) { ... }` block:

```rust
let wayland = has(khr::wayland_surface::NAME);
let xcb = has(khr::xcb_surface::NAME);
if has(khr::surface::NAME) && (wayland || xcb) {
    instance_exts.push(khr::surface::NAME.as_ptr());
    if wayland { instance_exts.push(khr::wayland_surface::NAME.as_ptr()); }
    if xcb { instance_exts.push(khr::xcb_surface::NAME.as_ptr()); }
}
```

The self-test runs below used `libtessera_native.so` built from a COPY of the tree in the session's scratchpad with exactly this
patch applied to `device.rs` (script `<scratch>/sync27.sh`). The file installed at
`<work>/tessera-native/tessera_native.so` is that build (20:50). Building from the real tree
(`sh tools/build-native.sh`, finishes: measured, 17 s and again 28 s into a separate target dir) replaces it with a build
that has no xcb extension; apply the patch first.

## Selection and fallback

`TESSERA_WINDOW=title|own|off`, launcher `WINDOW=...`, default `title` (older `1` is `own`, `0` is `off`; an unknown value is `title`
with a log line). `title` sends `LIVE_WINDOW | LIVE_WINDOW_DEFERRED` at `LIVE_INIT` (instance with surface extensions, no window
yet), `own` sends `LIVE_WINDOW` (the old behaviour, window at start), `off` sends nothing.

The shim looks for the window at the title's presents (at most every 100 ms; every 250 ms once it has a target):

1. the window: visible, top-level, unowned, of this process, largest client area (`EnumWindows`). Read-in-code: the HLE offers no
   accessor (`vendor/victory-hle/src/modules/lifecycle.rs` hooks `CreateWindowExW` and returns the HWND); the old
   `<clones>/<private-tree>/crates/victory-gpu/src/host.rs` `title_window()` used the same rule (first visible window of the process).
2. the X11 id: `ExtEscape(GetDC(hwnd), 6789, {code = 1})`, as in research/22. Measured in the self-test: `X11 drawable 0x3200003`.
3. `LIVE_TARGET{mode = WINE_X11_DRAWABLE, drawable}`. When the native side fails, or no window appears within 20 s, or no drawable
   within 3 s of finding the window (ExtEscape returning 0 means the driver is not winex11): log line `WINDOW=title falls back to
   a window of our own: <why>` and `LIVE_TARGET{OWN_WINDOW}`.
4. a vanished window: `LIVE_TARGET{OFF}` and the search starts again; a changed drawable (Wine replaced the X window): a new target.
   These two are tested on Linux with a fake host (`window::tests`), and the first of them is also measured (close, below).

Tests: `cargo test -p tessera-shim -p tessera-proto --offline`: 65 and 47 passed (measured). `cargo clippy` with `--all-targets`
and the window feature: no warning in the files I touched (the warnings that remain are in `vendor/victory-shader` and
`tessera-render/src/dry_desc.rs`, not mine).

## Coexistence with Wine's painting

- **read-in-code**: nothing in the HLE paints the window. `window_proc` in `lifecycle.rs` handles `SC_CLOSE` and `SC_KEYMENU` and
  forwards every other message to the title's own procedure (`CallWindowProcW`). What the title's own procedure and class do on
  `WM_PAINT` / `WM_ERASEBKGND` / class brush: **unmeasured** (the title is not run).
- **measured** (run 5): a window of the exe's class (brush `COLOR_WINDOW + 1`, plain `DefWindowProc`) that nothing presents into is
  white: `grim` white share 1.000, mean RGB (255,255,255). So Wine does paint it white.
- **measured** (run 3, shim sets the class brush to none; run 4, `TESSERA_WINDOW_QUIET=0`, class brush left white): in both the
  window shows the picture, white share 0.000 and 0.000. So in this test our frames (at 60 a second) end up last either way;
  the precaution is not shown to be needed. One sample each.
- What the shim changes: `SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, 0)` once the drawable is known (log: `class background brush 0x6
  set to none`), affecting the class of the title's window only. `TESSERA_WINDOW_QUIET=0` leaves it alone (the control).
- Presents come at every title `Present` (`window_every` default 1), so our frame is the newest. The presenter re-shows its last
  picture after a swapchain re-creation. It does not redraw when the title stops presenting and Wine repaints the window
  (an expose with nobody presenting): then the window would turn white until the next present. **Unmeasured in the game; guess:
  a loading screen with no presents is where it would show.**
- What the old victory-gpu did: `CreateSwapChainForHwnd` on this HWND (DXGI flip swap chain through DXVK/winevulkan; research/22
  read-in-code that winevulkan makes its own client window for the surface). It never drew into the HWND itself, so nothing
  competed.

## Resize, minimise, close; how X errors are contained

- No Xlib. Xlib has one process-wide error handler, and winex11 in this very process installs its own (read-in-code in research/22
  sources); an error on our connection would reach it (guess about the effect: it could end Wine's process). The presenter uses
  xcb through `dlopen("libxcb.so.1")` on its own connection: xcb has no handler, an error comes back as an error reply that the
  code reads and frees (`Xcb::geometry`). `XSetErrorHandler` is never called.
- Mesa's xcb WSI uses the same connection from the window thread; its errors become `VK_ERROR_SURFACE_LOST_KHR`/`OUT_OF_DATE`,
  which end the window (log `tessera-window: frame error: ...; the window is released`).
- The window thread polls `GetGeometry` every 100 ms: an error reply means the window is gone; a size change recreates the swapchain
  (also on `OUT_OF_DATE`/suboptimal). A window of size 0 shows nothing until it has a size.
- Closing or destroying: the thread releases swapchain and surface, sets `closed`; the renderer drops the presenter
  (`tessera-live: the window is closed; the renderer goes on without it`); the shim sees `IsWindow` false and sends `OFF`.
- **Measured** (run 3, exe's own `WM_CLOSE`): output lines in order:
  ```
  live_selftest: MARK closing (frame 300)
  tessera-window: the window is gone (closed or destroyed); the window is released, the renderer goes on without it
  live_selftest: window closed: IsWindow 0
  tessera-live: the window is closed; the renderer goes on without it
  tessera-shim: the title's window 0x3004e is gone; the pictures are not shown until it comes back
  live_selftest: 360 frames; fence wait mean 0.000 ms, worst 0.001 ms; fence value 360
  ```
  and `hyprctl` lists 0 windows of the test afterwards.
- **Minimise** (run 6, `ShowWindow(SW_MINIMIZE)` from the exe): `IsIconic 1`, but the compositor still listed the window as
  `mapped: True`, same geometry, and `grim` still showed the picture (mean RGB (146,79,76), white share 0.003); presents went on
  and the restore changed nothing visible. **So a real iconified/unmapped X window was not reached by this test: unmeasured.**
- A window destroyed while the swapchain is acquired: only reached through the close above (measured), not through a destroy
  at an unlucky instant.

## Exit status

Before (the user's measurement today): `live_selftest: OK`, then `FATAL: exception not rethrown`, `invalid frame` lines, exit 1.

**Control, run 7** (`TESSERA_SELFTEST_NO_SHUTDOWN=1`, the exe returns from `main` without the shim's shutdown), same window as the
fixed runs:

```
live_selftest: OK
tessera-shim: unfilled calls (process exit): total 0, 0 slots called, top 0:
FATAL: exception not rethrown
011c:err:seh:call_seh_handlers invalid frame 000000010035E580 (0000000001792000-0000000001990000)
011c:err:seh:NtRaiseException Exception frame is not in stack limits => unable to dispatch exception.
wine client error:11c: write: Bad file descriptor
exit status 1
```

**With the shutdown** (runs 2 to 6): no `FATAL`, no `invalid frame` (`grep -c` over runs 2, 3, 4: 0, 0, 0), exit status 0 each
time, and `tessera-shim: the native renderer was shut down (status 0, 322.2847ms; 0 calls still inside)`.

What `shutdown_native` does: sets a closing flag (every later entry call answers at once), calls `SHUTDOWN` (the library stops the
renderer thread, which drops the presenter, which joins the window thread; `Live::shutdown` joins the renderer thread), then waits
until no thread is inside an entry (at most 5 s). Who calls it: the self-test (export `tessera_shim_shutdown`); in the game the
facade's `pipeline::save_pipeline_cache` (the HLE's `end()` calls it just before `TerminateProcess`, read-in-code
`lifecycle.rs`) and a C runtime `atexit` handler registered at device creation. **Not exercised in a game run. A title that calls
`TerminateProcess` itself reaches neither: its exit may still print the FATAL lines.**

Cause: **guess** supported by the control above. Wine's `RtlExitUserProcess` first terminates the other threads (`NtTerminateProcess(0)`),
then runs the DLLs' detach; a thread killed while it is inside a unix call (the shim's pump thread sits in `LIVE_WAIT`) is unwound
by `pthread_exit` through Rust frames. That reading of Wine's code is from memory, not from a source fetched in this session. What
is measured: the same exe with and without the shutdown call gives exit 1 with FATAL, and exit 0 without it.

## What the first game run with `WINDOW=title` should look like

Launcher: `WINDOW=title sh tools/run-tessera-live.sh` (default). Needs `DISPLAY` and the `device.rs` patch above.

Log lines expected (in this order; `tessera-shim:` lines are in the run log through the HLE's logger):

1. `tessera: window mode Title (TESSERA_WINDOW=title|own|off)`
2. `tessera-live: device AMD Radeon RX 6800 ...; window off` (here "off" only means "no window yet": the target is deferred)
3. `tessera-shim: the title's window is 0x...`
4. `tessera-shim: window 0x...: X11 drawable 0x...; class background brush 0x... set to none`
5. `tessera-live: window up (X11 drawable of the title's window): ... swapchain WxH x3 images; ... DISPLAY=Some(":0")`
6. `tessera-shim: the pictures go to the title's window (WxH): ...`

On screen: ONE window (the title’s own window), the picture letterboxed in it, MangoHud on it, no window
titled `tessera`. `hyprctl clients -j` should list one window of the process.

Failure signatures (each is a log line, the run goes on without a picture in the title's window):

| Line | Meaning |
|---|---|
| `WINDOW=title falls back ... no window of the title appeared within 20s` | no visible, unowned top-level window of the process: the title's window is hidden or owned, or the HLE made another one first |
| `... no X11 drawable for window ... after 3s: ExtEscape(X11DRV_ESCAPE) answered 0: the Wine graphics driver is not winex11` | winewayland or another driver |
| `... no X11 drawable ... winex11 gave drawable 0 (the X window is not made yet)` | window never shown |
| `the Vulkan instance was made without VK_KHR_xcb_surface` | the `device.rs` patch is not in the build |
| `the X window 0x... does not exist on the X server of this process` | the id is from another X server (or stale) |
| `vkCreateXcbSurfaceKHR: ...`, `the queue family ... cannot present to this surface` | Vulkan refused the surface |
| `tessera-window: the window is gone ...` in the middle of a run | the window was destroyed, or Wine replaced its X window; the shim then logs `the X11 window of ... changed` and sends a new target (tested with a fake only) |
| `tessera-window: frame error: ...` | surface lost or another swapchain error; the window is released and not remade until a new target |
| the title's window is white with the picture only in a second window | fell back to `own` (see the fallback line) |
| the window is white, no fallback line, `window up` logged | Wine repaints over the picture: look for presents that stop (loading) and at the class brush line; unmeasured |
| the wrong window gets the picture | the "largest visible unowned window of the process" rule chose another window: the first line gives its handle |
| FATAL lines at the end | the title ended through `TerminateProcess` itself (see Exit status) |

## Commands made, outputs

Builds (all finished): `sh tools/build-native.sh` (17.2 s), `sh tools/build-windows.sh shim`, `sh tools/build-windows.sh victory`
(12.8 s), `sh crates/tessera-shim/tests/wine/build_live.sh` (`built .../live_selftest.exe`), `sh tools/policy-check.sh` (`policy: clean`).

Run 3 (the full path; `WINDOW=title OUT=<dir> sh crates/tessera-shim/tests/wine/run_live.sh 300 0 window`):

```
[presenting] windows of the test: 1 (of 7 clients)
[presenting]   title='tessera selftest window' class='live_selftest.exe' at=[1418, 292] size=[1100, 760] xwayland=True mapped=True pid=506839
[presenting] grim 1418,292 1100x760: 1650x1140, white share 0.000, mean RGB (40,72,167), distinct colours in sample 67
[resized] windows of the test: 1 (of 7 clients)
[resized]   title='tessera selftest window' class='live_selftest.exe' at=[1418, 292] size=[528, 277] xwayland=True mapped=True pid=506839
[resized] grim 1418,292 528x277: 792x415, white share 0.002, mean RGB (58,79,166), distinct colours in sample 268
[closed] windows of the test: 0 (of 6 clients)
exit status 0
```

Run 2 (same, before I fixed the sampler's filter, which also matched an editor window): the same exe window lines, `window 299 shown, 299
copies, 0 dropped, 792x416` at present 300; swapchain sizes during the run: 1650x1140, then 792x416.

Run 1 (before the null-resource fix: the pictures were not shown, `window 0 shown`): the path itself already worked (target sent,
window up, close handled, exit 0). Its swapchain sizes were odd for the first second (1920x1080, 960x1054, 1440x1581, 3840x2121,
3840x2160, then 1650x1140); not explained (guess: the compositor placing the new XWayland window).

Run 4 (control, `QUIET=0`): window lines as run 3; white share 0.000 presenting, 0.002 resized; log line `TESSERA_WINDOW_QUIET=0: the
class background brush is left alone`.

Run 5 (`FORCE_FAIL=drawable`):

```
[presenting] grim 1466,340 1100x760: 1650x1140, white share 1.000, mean RGB (255,255,255), distinct colours in sample 1
[resized] grim 1466,340 528x277: 792x415, white share 1.000, mean RGB (255,255,255), distinct colours in sample 1
[closed]   title='tessera' class='tessera' at=[1490, 364] size=[1100, 760] xwayland=False mapped=True pid=509723
[closed] grim 1490,364 1100x760: 1650x1140, white share 0.000, mean RGB (167,71,36), distinct colours in sample 214
tessera-shim: WINDOW=title falls back to a window of our own: no X11 drawable for window 0x3004e after 3s: TESSERA_WINDOW_FORCE_FAIL=drawable
tessera-live: window up (own Wayland window): ... swapchain 1280x720 x3 images; ...
exit status 0
```

Run 6 (`... window minimize`): see Minimise above. Run 7: see Exit status. Screenshots of runs 3 to 6 are in the session's scratchpad
(`shots3` etc.), not in the tree.

## Not measured

- Anything with the game: the title's window class, procedure, size changes, fullscreen, keyboard focus (research/22 left key
  delivery open as well), the HLE's exit paths.
- A really unmapped or iconified X window; Wine replacing the X window of an HWND (fake host only); the title presenting from the
  window's own thread (the self-test presents from a thread that is not the window's, and `GetDC`/`ExtEscape` worked from it).
- Frame pacing and cost of the xcb path against the Wayland path; HDR; fractional scale beyond what the 1.5 monitor gave.
- The unpatched real tree's behaviour at run time (fallback text expected; not run).
- `tessera-render`'s own tests: not run, they make a Vulkan device (GPU work was allowed only in the two self-tests).
