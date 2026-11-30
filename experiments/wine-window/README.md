# wine-window: a native Wayland window and a Vulkan swapchain inside a Wine process

Rust cdylib `wine_window.so` (Wine unix library, entries in `__wine_unix_call_funcs`) plus `pe/window_test.c`.
Results and analysis: `docs/research/22-wine-window.md`.

    OUT=<dir outside the tree> ./build.sh        # builds $OUT/wine_window.so and $OUT/window_test.exe
    ./run.sh $OUT smoke                          # 120 clear-colour frames, window closes itself
    ACTIONS=1 ./run.sh $OUT live 10              # generated 2560x1440 image, resize and close from the compositor
    ./run.sh $OUT xwin 3                         # option (b): present onto a window Wine owns (X11 drawable)
    ./run.sh $OUT both 2                         # option (a): Wine window and native window side by side

`run.sh` refuses to start while `victory.exe` runs, polls `hyprctl clients -j` for the window and (ACTIONS=1)
resizes and closes it through Hyprland dispatches that run only if the active window is ours. Do not run
these without checking the kernel log afterwards: `journalctl -k -b --no-pager | grep -cE 'amdgpu.*(page fault|timeout|reset)'`.
