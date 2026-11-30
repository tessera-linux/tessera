// Wine self-test of the live link: the standalone shim DLL with the NATIVE backend (TESSERA_BACKEND=native).
// It makes a device, a queue, a list and a fence, then N times: close the list, ExecuteCommandListsX, Signal the fence with
// the next value, Present (no resource). It waits for each fence value through the fence's completed value, which the shim's
// pump thread moves when the unix library says the batch has finished, and prints how long that took. It draws NOTHING: the
// presented plane has no resource, so the window (if the library opens one) stays empty. What it shows:
//   - tessera_native.so loads and INIT/LIVE_INIT succeed under Wine (device name in the shim's log line),
//   - batches cross (LIVE_SUBMIT) and complete (LIVE_WAIT, the pump), fences reach their values,
//   - the window comes up and stays up (look at the screen while it runs: title "tessera").
// The synthetic triangle is drawn by the Linux test `live_path_draws_the_triangle_scene` (TESSERA_TEST_WINDOW=1).
//
// One-window mode (`docs/research/27-one-window.md`, option "window"): with a third argument "window" the exe makes a real Win32
// window on a thread of its own (class background brush white, as a title's would be, plain DefWindowProc), then presents
// `frames` times with the shim's window mode (TESSERA_WINDOW=title|own|off). The native renderer's test pattern
// (TESSERA_WINDOW_TEST_PATTERN=1: a Present with no resource shows cycling colours) is what appears in the window. Half way
// the exe resizes the window with SetWindowPos from its main thread; after the last frame it closes the window (WM_CLOSE) and
// presents 60 more times, shuts the native renderer down through the shim's export and returns 0. It prints MARK lines that the
// runner waits for before it asks the compositor about the window.
// Usage: live_selftest.exe [frames] [seconds-to-keep-window-after] [window [minimize]]   (defaults 120, 5, no window)
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <windows.h>

typedef void *Object;
typedef HRESULT(WINAPI *CreateDevice)(const void *, const uint32_t *, const GUID *, Object *);
typedef HRESULT(WINAPI *CreateQueue)(Object, const uint32_t *, const GUID *, Object *);
typedef HRESULT(WINAPI *CreateAllocator)(Object, uint32_t, const GUID *, Object *);
typedef HRESULT(WINAPI *CreateList)(Object, uint32_t, uint32_t, Object, Object, const GUID *, Object *);
typedef HRESULT(WINAPI *CreateFence)(Object, uint64_t, uint32_t, const GUID *, Object *);
typedef HRESULT(WINAPI *Hr0)(Object);
typedef HRESULT(WINAPI *Reset)(Object, Object, Object);
typedef void(WINAPI *ExecuteX)(Object, uint32_t, const Object *, uint64_t, uint32_t);
typedef HRESULT(WINAPI *FenceOperation)(Object, Object, uint64_t);
typedef uint64_t(WINAPI *Value)(Object);
struct Plane { uint64_t token; uint32_t count; const Object *resources; };
typedef HRESULT(WINAPI *Present)(Object, uint32_t, const struct Plane *, const void *);

#define METHOD(obj, offset, type) ((type)(*(void ***)(obj))[(offset) / sizeof(void *)])
#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "line %d: %s failed\n", __LINE__, #expr); exit(1); } } while (0)

static const GUID device11_iid = {0x5405c344, 0xd457, 0x444e, {0xb4, 0xdd, 0x23, 0x66, 0xe4, 0x5a, 0xee, 0x39}};
static const GUID queue_iid = {0x0ec870a6, 0x5d7e, 0x4c22, {0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed}};
static const GUID allocator_iid = {0x6102dee4, 0xaf59, 0x4b09, {0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24}};
static const GUID list_iid = {0x5b160d0f, 0xac1b, 0x4185, {0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55}};
static const GUID fence_iid = {0x0a753dcf, 0xc4d8, 0x4b91, {0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76}};

static double now_ms(void) {
    static LARGE_INTEGER f; LARGE_INTEGER c;
    if (!f.QuadPart) QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&c);
    return (double)c.QuadPart * 1e3 / (double)f.QuadPart;
}

// ---- the window, on its own thread with its own message loop (the title's present thread is not its window thread)
static HWND g_hwnd;
static volatile LONG g_ready;
static LRESULT CALLBACK wnd_proc(HWND h, UINT m, WPARAM w, LPARAM l) {
    if (m == WM_CLOSE) { DestroyWindow(h); return 0; }
    if (m == WM_DESTROY) { PostQuitMessage(0); return 0; }
    return DefWindowProcA(h, m, w, l);   // WM_ERASEBKGND paints the class brush (white); WM_PAINT validates
}
static DWORD WINAPI window_thread(LPVOID unused) {
    (void)unused;
    WNDCLASSA wc;
    memset(&wc, 0, sizeof wc);
    wc.lpfnWndProc = wnd_proc;
    wc.hInstance = GetModuleHandleA(NULL);
    wc.lpszClassName = "tessera_selftest_window";
    wc.hbrBackground = (HBRUSH)(COLOR_WINDOW + 1);
    wc.hCursor = LoadCursorA(NULL, IDC_ARROW);
    RegisterClassA(&wc);
    g_hwnd = CreateWindowExA(0, wc.lpszClassName, "tessera selftest window", WS_OVERLAPPEDWINDOW | WS_VISIBLE, 200, 150, 1100, 700, NULL, NULL, wc.hInstance, NULL);
    InterlockedExchange(&g_ready, 1);
    MSG m;
    while (GetMessageA(&m, NULL, 0, 0) > 0) { TranslateMessage(&m); DispatchMessageA(&m); }
    InterlockedExchange(&g_ready, 2);
    return 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    int frames = argc > 1 ? atoi(argv[1]) : 120;
    int keep = argc > 2 ? atoi(argv[2]) : 5;
    int with_window = argc > 3 && strcmp(argv[3], "window") == 0;
    int minimize = with_window && argc > 4 && strcmp(argv[4], "minimize") == 0;   // also minimise and restore the window at frame 200
    const char *backend = getenv("TESSERA_BACKEND");
    printf("live_selftest: TESSERA_BACKEND=%s TESSERA_NATIVE_SO=%s TESSERA_WINDOW=%s\n", backend ? backend : "(unset: null backend)", getenv("TESSERA_NATIVE_SO") ? getenv("TESSERA_NATIVE_SO") : "(unset: beside the exe)", getenv("TESSERA_WINDOW") ? getenv("TESSERA_WINDOW") : "(unset: title)");
    HANDLE wt = NULL;
    if (with_window) {
        wt = CreateThread(NULL, 0, window_thread, NULL, 0, NULL);
        CHECK(wt != NULL);
        while (!g_ready) Sleep(5);
        CHECK(g_hwnd != NULL);
        printf("live_selftest: MARK window created hwnd=%p\n", (void *)g_hwnd);
    }
    HMODULE dll = LoadLibraryA("tessera_shim.dll");
    CHECK(dll != NULL);
    CreateDevice create = (CreateDevice)(void *)GetProcAddress(dll, "D3D12XboxCreateDevice");
    CHECK(create);
    void (WINAPI *shim_shutdown)(void) = (void (WINAPI *)(void))(void *)GetProcAddress(dll, "tessera_shim_shutdown");
    uint32_t version = 0x00020004;
    Object dev = NULL, queue = NULL, allocator = NULL, list = NULL, fence = NULL;
    const uint32_t queue_desc[4] = {0, 0, 0, 1};
    CHECK(create(NULL, &version, &device11_iid, &dev) == S_OK && dev);
    CHECK(METHOD(dev, 0x40, CreateQueue)(dev, queue_desc, &queue_iid, &queue) == S_OK);
    CHECK(METHOD(dev, 0x48, CreateAllocator)(dev, 0, &allocator_iid, &allocator) == S_OK);
    CHECK(METHOD(dev, 0x60, CreateList)(dev, 0, 0, allocator, NULL, &list_iid, &list) == S_OK);
    CHECK(METHOD(dev, 0x120, CreateFence)(dev, 0, 0, &fence_iid, &fence) == S_OK);
    const struct Plane plane = {1, 0, NULL};
    double worst = 0, total = 0;
    int stuck = 0;
    const int pace_ms = with_window ? 16 : 0;
    const int extra_after = with_window ? 60 : 0;   // presents after the window is closed
    int total_frames = frames + extra_after;
    for (int i = 1; i <= total_frames; i++) {
        CHECK(METHOD(list, 0x48, Hr0)(list) == S_OK);                                  // Close
        METHOD(queue, 0x118, ExecuteX)(queue, 1, &list, (uint64_t)i, 0);                // ExecuteCommandListsX
        CHECK(METHOD(queue, 0x80, FenceOperation)(queue, fence, (uint64_t)i) == S_OK);  // Signal
        CHECK(METHOD(queue, 0x100, Present)(queue, 1, &plane, NULL) == S_OK);           // Present
        double t0 = now_ms();
        while (METHOD(fence, 0x40, Value)(fence) < (uint64_t)i) {
            if (now_ms() - t0 > 20000) { stuck = i; break; }
            Sleep(1);
        }
        if (stuck) break;
        double dt = now_ms() - t0;
        total += dt;
        if (dt > worst) worst = dt;
        CHECK(METHOD(list, 0x50, Reset)(list, allocator, NULL) == S_OK);                // Reset for the next frame
        if (pace_ms) Sleep(pace_ms);
        if (with_window && i == 100) printf("live_selftest: MARK presenting (frame %d)\n", i);
        if (with_window && i == frames / 2) {
            // The resize, made by this (the present) thread: it blocks until the window's own thread has handled it.
            BOOL ok = SetWindowPos(g_hwnd, NULL, 0, 0, 800, 450, SWP_NOMOVE | SWP_NOZORDER);
            RECT r; GetClientRect(g_hwnd, &r);
            printf("live_selftest: resized: SetWindowPos %d, client %ldx%ld\n", ok, r.right - r.left, r.bottom - r.top);
            Sleep(300);
            printf("live_selftest: MARK resized (frame %d)\n", i);
            Sleep(1500);   // time for the runner to look at it
        }
        if (minimize && i == 200) {
            ShowWindow(g_hwnd, SW_MINIMIZE);
            printf("live_selftest: minimised: IsIconic %d\n", IsIconic(g_hwnd));
            Sleep(800);
            printf("live_selftest: MARK minimised (frame %d)\n", i);
            Sleep(1000);
            ShowWindow(g_hwnd, SW_RESTORE);
            printf("live_selftest: restored: IsIconic %d\n", IsIconic(g_hwnd));
            Sleep(800);
            printf("live_selftest: MARK restored (frame %d)\n", i);
            Sleep(1000);
        }
        if (with_window && i == frames) {
            printf("live_selftest: MARK closing (frame %d)\n", i);
            PostMessageA(g_hwnd, WM_CLOSE, 0, 0);
            Sleep(300);
            printf("live_selftest: window closed: IsWindow %d\n", IsWindow(g_hwnd));
        }
    }
    if (stuck) {
        printf("live_selftest: FAIL: the fence did not reach %d within 20 s (the pump or the renderer did not complete the batch)\n", stuck);
        return 1;
    }
    printf("live_selftest: %d frames; fence wait mean %.3f ms, worst %.3f ms; fence value %" PRIu64 "\n", total_frames, total / total_frames, worst, METHOD(fence, 0x40, Value)(fence));
    if (!with_window) {
        printf("live_selftest: keeping the process (and the window, if any) for %d s\n", keep);
        Sleep(keep * 1000);
    }
    // Orderly end: the native renderer is stopped and its threads joined before the process exits (Wine kills the other
    // threads first, and a thread killed inside a call of the unix library is unwound through Rust frames).
    if (shim_shutdown && !getenv("TESSERA_SELFTEST_NO_SHUTDOWN")) shim_shutdown();   // the variable: the control run that ends like the old test
    puts("live_selftest: OK");
    return 0;
}
