// PE caller for wine_window.so. Build: see ../build.sh
// Usage: window_test.exe smoke            open window, 120 clear-colour frames, tear down, return
//        window_test.exe live [seconds]   window + generated 2560x1440 test image at vsync (default 10 s, max 15)
#include <windows.h>
#include <winternl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <stdlib.h>

typedef LONG NTSTATUS_;
typedef NTSTATUS_(WINAPI *query_fn)(HANDLE, PVOID, int, PVOID, SIZE_T, SIZE_T *);
typedef NTSTATUS_(WINAPI *dispatcher_fn)(UINT64 handle, unsigned int code, void *args);
static dispatcher_fn *dispatcher;
static UINT64 unixlib;
#define MemoryWineLoadUnixLibByName 1002
static NTSTATUS_ call(unsigned code, void *args) { return (*dispatcher)(unixlib, code, args); }
enum { SMOKE, CREATE, PRESENT, STATE, DESTROY, XWIN };
struct xwin_args { uint64_t x_window; uint32_t frames, status; uint64_t msg_buf; uint32_t msg_cap, pad; uint64_t frames_out; double mean, max; uint32_t w, h, resizes, pad2; };
static struct xwin_args xa;
static DWORD WINAPI xwin_thread(LPVOID p) { (void)p; NTSTATUS_ st = call(XWIN, &xa); return (DWORD)st; }
static LRESULT CALLBACK wndproc(HWND h, UINT m, WPARAM w, LPARAM l) {
    if (m == WM_CLOSE) { DestroyWindow(h); return 0; }
    return DefWindowProcA(h, m, w, l);
}
// X11DRV_ESCAPE (winex11 internal escape, sourced: dlls/winex11.drv/x11drv.h), code 1 = X11DRV_GET_DRAWABLE
struct x11_get_drawable { int code; uint64_t drawable; RECT dc_rect; };
static void pump(int ms) {
    double t = GetTickCount();
    MSG m;
    while (GetTickCount() - t < ms) { while (PeekMessageA(&m, NULL, 0, 0, PM_REMOVE)) { TranslateMessage(&m); DispatchMessageA(&m); } Sleep(5); }
}

struct smoke_args { uint32_t frames, status, width, height; uint64_t title, msg_buf; uint32_t msg_cap, pad;
  uint64_t out_frames; double mean, max, min, total; };
struct create_args { uint32_t width, height, src_w, src_h; uint64_t title, msg_buf; uint32_t msg_cap, status; uint64_t handle; };
struct present_args { uint64_t handle, rgba; uint32_t width, height, stride, status; };
struct state_args { uint64_t handle; uint32_t status, closed, cur_w, cur_h; uint64_t presented, uploads, dropped; uint32_t resizes, pad; };
struct destroy_args { uint64_t handle; uint32_t status, pad; uint64_t frames; double mean, max, min; };

static double now_ms(void) {
    static LARGE_INTEGER f; LARGE_INTEGER c;
    if (!f.QuadPart) QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&c);
    return (double)c.QuadPart * 1e3 / (double)f.QuadPart;
}

#define SW 2560
#define SH 1440
static uint32_t *bg, *frame;
// Generated image: diagonal colour ramp, 160 px grid lines, a white frame border, and a bar that moves with n.
static void make_bg(void) {
    bg = malloc((size_t)SW * SH * 4); frame = malloc((size_t)SW * SH * 4);
    for (int y = 0; y < SH; y++) for (int x = 0; x < SW; x++) {
        uint32_t r = x * 255 / SW, g = y * 255 / SH, b = 255 - (x + y) * 255 / (SW + SH);
        if (x % 160 == 0 || y % 160 == 0) { r = g = b = 255; }
        if (x < 8 || y < 8 || x >= SW - 8 || y >= SH - 8) { r = 255; g = 0; b = 0; }
        bg[y * SW + x] = 0xff000000u | (b << 16) | (g << 8) | r;   // bytes R,G,B,A in memory
    }
}
static void make_frame(int n) {
    memcpy(frame, bg, (size_t)SW * SH * 4);
    int x0 = (n * 16) % (SW - 64);
    for (int y = 0; y < SH; y++) for (int x = x0; x < x0 + 64; x++) frame[y * SW + x] = 0xffffffffu;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    const char *mode = argc > 1 ? argv[1] : "smoke";
    int secs = argc > 2 ? atoi(argv[2]) : 10;
    if (secs > 15) secs = 15;
    HMODULE ntdll = GetModuleHandleW(L"ntdll.dll");
    dispatcher = (dispatcher_fn *)(void *)GetProcAddress(ntdll, "__wine_unix_call_dispatcher");
    query_fn query = (query_fn)(void *)GetProcAddress(ntdll, "NtQueryVirtualMemory");
    if (!dispatcher || !query) { printf("not Wine\n"); return 1; }
    WCHAR path[MAX_PATH], nt[MAX_PATH + 8];
    GetModuleFileNameW(NULL, path, MAX_PATH);
    wcscpy(wcsrchr(path, L'\\') + 1, L"wine_window.so");
    swprintf(nt, MAX_PATH + 8, L"\\??\\%ls", path);
    UNICODE_STRING name = {(USHORT)(wcslen(nt) * 2), (USHORT)(wcslen(nt) * 2 + 2), nt};
    UINT64 res[2] = {0, 0};
    NTSTATUS_ st = query(GetCurrentProcess(), &name, MemoryWineLoadUnixLibByName, res, sizeof res, NULL);
    printf("load unix library: status %#lx\n", (unsigned long)st);
    if (st) return 1;
    unixlib = res[1];
    static char msg[2048];
    printf("PE side: GetCurrentProcessId %lu; env WAYLAND_DISPLAY=%s XDG_RUNTIME_DIR=%s DISPLAY=%s\n", GetCurrentProcessId(),
        getenv("WAYLAND_DISPLAY") ? getenv("WAYLAND_DISPLAY") : "(unset)", getenv("XDG_RUNTIME_DIR") ? getenv("XDG_RUNTIME_DIR") : "(unset)",
        getenv("DISPLAY") ? getenv("DISPLAY") : "(unset)");

    if (!strcmp(mode, "smoke")) {
        struct smoke_args a = {0};
        a.frames = 120; a.width = 640; a.height = 360; a.title = (uint64_t)(uintptr_t)"tessera wine-window smoke";
        a.msg_buf = (uint64_t)(uintptr_t)msg; a.msg_cap = sizeof msg;
        double t = now_ms();
        st = call(SMOKE, &a);
        printf("smoke: ntstatus %#lx status %u frames %llu mean %.3f ms max %.3f ms min %.3f ms; call took %.1f ms (unix side %.1f ms)\n",
            (unsigned long)st, a.status, (unsigned long long)a.out_frames, a.mean, a.max, a.min, now_ms() - t, a.total);
        printf("smoke info: %s\n", msg);
        printf("PE process still alive after the window is gone: yes\n");
        return a.status ? 1 : 0;
    }

    if (!strcmp(mode, "both")) {
        // Option (a): the Wine window (stand-in for the title's) and the native Wayland window side by side.
        // Prints what Wine says is the foreground window before and after the native window appears.
        WNDCLASSA wc = {0};
        wc.lpfnWndProc = wndproc; wc.hInstance = GetModuleHandleA(NULL); wc.lpszClassName = "tessera_wine_title_standin";
        RegisterClassA(&wc);
        HWND hw = CreateWindowExA(0, wc.lpszClassName, "tessera wine-window wine-owned", WS_OVERLAPPEDWINDOW | WS_VISIBLE, 100, 100, 960, 540, NULL, NULL, wc.hInstance, NULL);
        pump(1000);
        DWORD pid = 0; HWND fg = GetForegroundWindow(); if (fg) GetWindowThreadProcessId(fg, &pid);
        printf("both: before native window: foreground %p (ours %p), its process %lu, our process %lu; GetAsyncKeyState readable\n", (void *)fg, (void *)hw, pid, GetCurrentProcessId());
        make_bg();
        struct create_args c = {0};
        c.width = 640; c.height = 360; c.src_w = SW; c.src_h = SH; c.title = (uint64_t)(uintptr_t)"tessera wine-window live";
        c.msg_buf = (uint64_t)(uintptr_t)msg; c.msg_cap = sizeof msg;
        st = call(CREATE, &c);
        printf("both: create status %u %s\n", c.status, c.status ? msg : "");
        if (c.status) return 1;
        printf("READY\n");
        for (int i = 0; i < 8; i++) {
            make_frame(i * 10);
            struct present_args p = {c.handle, (uint64_t)(uintptr_t)frame, SW, SH, 0, 0};
            call(PRESENT, &p);
            pump(300);
            pid = 0; fg = GetForegroundWindow(); if (fg) GetWindowThreadProcessId(fg, &pid);
            printf("both: t=%d ms foreground %p, process %lu (ours %lu), GetFocus %p, IsWindow(ours) %d\n", (i + 1) * 300, (void *)fg, pid, GetCurrentProcessId(), (void *)GetFocus(), IsWindow(hw));
        }
        struct destroy_args d = {c.handle};
        call(DESTROY, &d);
        return 0;
    }
    if (!strcmp(mode, "xwin")) {
        // Option (b): a Wine window (the stand-in for the title's), its X11 drawable, presented onto by the unix library.
        WNDCLASSA wc = {0};
        wc.lpfnWndProc = wndproc; wc.hInstance = GetModuleHandleA(NULL); wc.lpszClassName = "tessera_wine_title_standin";
        wc.hCursor = LoadCursorA(NULL, IDC_ARROW);
        RegisterClassA(&wc);
        HWND hw = CreateWindowExA(0, wc.lpszClassName, "tessera wine-window wine-owned", WS_OVERLAPPEDWINDOW | WS_VISIBLE, 100, 100, 960, 540, NULL, NULL, wc.hInstance, NULL);
        printf("xwin: HWND %p\n", (void *)hw);
        pump(800);
        HDC dc = GetDC(hw);
        struct x11_get_drawable g = {1, 0, {0}}, in = {1, 0, {0}};
        int r = ExtEscape(dc, 6789, sizeof in, (LPCSTR)&in, sizeof g, (LPSTR)&g);
        printf("xwin: ExtEscape(X11DRV_ESCAPE, GET_DRAWABLE) -> %d, drawable 0x%llx, dc_rect (%ld,%ld,%ld,%ld)\n", r, (unsigned long long)g.drawable,
            g.dc_rect.left, g.dc_rect.top, g.dc_rect.right, g.dc_rect.bottom);
        ReleaseDC(hw, dc);
        if (!g.drawable) return 1;
        xa.x_window = g.drawable; xa.frames = 800; xa.msg_buf = (uint64_t)(uintptr_t)msg; xa.msg_cap = sizeof msg;
        printf("READY\n");
        HANDLE th = CreateThread(NULL, 0, xwin_thread, NULL, 0, NULL);
        while (WaitForSingleObject(th, 20) == WAIT_TIMEOUT) pump(1);   // the Wine window keeps its message loop alive
        printf("xwin: status %u frames %llu mean %.3f ms max %.3f ms final swapchain %ux%u resizes %u\n", xa.status, (unsigned long long)xa.frames_out, xa.mean, xa.max, xa.w, xa.h, xa.resizes);
        printf("xwin: info %s\n", msg);
        pump(secs > 0 && secs < 10 ? secs * 1000 : 1500);
        printf("xwin: window still valid after native presenting: %d\n", IsWindow(hw));
        return xa.status ? 1 : 0;
    }

    make_bg();
    struct create_args c = {0};
    c.width = 1280; c.height = 720; c.src_w = SW; c.src_h = SH; c.title = (uint64_t)(uintptr_t)"tessera wine-window live";
    c.msg_buf = (uint64_t)(uintptr_t)msg; c.msg_cap = sizeof msg;
    st = call(CREATE, &c);
    printf("create: ntstatus %#lx status %u handle %llu %s\n", (unsigned long)st, c.status, (unsigned long long)c.handle, c.status ? msg : "");
    if (st || c.status) return 1;
    printf("READY\n");
    double t0 = now_ms(), last_print = t0, last_present = t0, worst_present = 0, sum_present = 0;
    int n = 0, closed_reported = 0, rejected = 0;
    while (now_ms() - t0 < secs * 1000.0) {
        make_frame(n);
        struct present_args p = {c.handle, (uint64_t)(uintptr_t)frame, SW, SH, 0, 0};
        double a0 = now_ms();
        st = call(PRESENT, &p);
        double dt = now_ms() - a0;
        if (p.status == 0) { sum_present += dt; if (dt > worst_present) worst_present = dt; n++; } else rejected++;
        if (p.status == 4 && !closed_reported) { printf("present says: window closed (status 4); PE loop continues, process alive\n"); closed_reported = 1; }
        Sleep(6);   // the producer is not paced by the window: it hands over frames when it has them
        if (now_ms() - last_print > 1000) {
            struct state_args s = {c.handle};
            call(STATE, &s);
            printf("t=%.1fs state: closed %u size %ux%u presented %llu uploads %llu dropped %llu resizes %u; PE frames handed over %d (mean copy %.2f ms, worst %.2f ms)\n",
                (now_ms() - t0) / 1000, s.closed, s.cur_w, s.cur_h, (unsigned long long)s.presented, (unsigned long long)s.uploads,
                (unsigned long long)s.dropped, s.resizes, n, n ? sum_present / n : 0, worst_present);
            last_print = now_ms();
        }
    }
    struct destroy_args d = {c.handle};
    st = call(DESTROY, &d);
    printf("destroy: ntstatus %#lx status %u frames %llu mean interval %.3f ms max %.3f ms min %.3f ms; rejected presents %d\n",
        (unsigned long)st, d.status, (unsigned long long)d.frames, d.mean, d.max, d.min, rejected);
    printf("PE process still alive after the window is gone: yes\n");
    return 0;
}
