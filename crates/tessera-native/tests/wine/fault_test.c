// What a fault costs inside Wine on a pool page whose protection was changed from the Linux side
// (entry pool_protect, a direct mprotect that Wine does not know about), against a control: the same
// loop with VirtualProtect (Wine's own bookkeeping). See README.md. Run it with `timeout`: if Wine
// treated a fault on a page it thinks is accessible as spurious and retried it forever, the loop would
// never end.
#include <windows.h>
#include <winternl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

typedef LONG (WINAPI *query_fn)(HANDLE, PVOID, int, PVOID, SIZE_T, SIZE_T *);
typedef LONG (WINAPI *dispatcher_fn)(UINT64 handle, unsigned int code, void *args);
static dispatcher_fn *dispatcher;
static UINT64 unixlib;
#define MemoryWineLoadUnixLibByName 1002
enum { INIT, POOL_CREATE, POOL_MAP, POOL_UNMAP, SUBMIT_BATCH, SHUTDOWN, POOL_ALLOC, POOL_FREE, POOL_SELFTEST, POOL_PROTECT };
struct init_args { uint32_t abi_version, flags, library_abi_version, pid; };
struct pool_create_args { uint64_t s_bytes, v_bytes; uint32_t s_pages, v_pages; uint64_t chunk_bytes, mirror_base, mirror_span; uint32_t flags, reserved; };
struct pool_alloc_args { uint32_t class_, count, first_page, reserved; };
struct pool_map_args { uint64_t address, pages; uint32_t class_, count, first_page, reserved; };
struct pool_unmap_args { uint64_t address; uint32_t count, flags; };
struct shutdown_args { uint64_t reserved; };
struct protect_args { uint64_t address, len; uint32_t iterations, mode; uint64_t total_ns; uint32_t failures, last_errno; };
#define PROTECT_READ_WRITE 1
#define PROTECT_NONE 2
#define PAGE 65536u

static LONG call(unsigned code, void *args) { return (*dispatcher)(unixlib, code, args); }
static uint64_t qpf;
static double now_us(void) { LARGE_INTEGER c; QueryPerformanceCounter(&c); return (double)c.QuadPart * 1e6 / (double)qpf; }

static volatile LONG churn_stop;
static volatile LONG64 churn_ops;
static DWORD WINAPI churn(LPVOID unused) {
    (void)unused;
    while (!churn_stop) {
        void *p = VirtualAlloc(NULL, 1 << 20, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        if (p) { *(volatile char *)p = 1; VirtualFree(p, 0, MEM_RELEASE); churn_ops++; }
    }
    return 0;
}

static uint8_t *page;
static int mode_native; // 1: restore with pool_protect, 0: restore with VirtualProtect
static volatile LONG faults;
static LONG CALLBACK handler(PEXCEPTION_POINTERS p) {
    if (p->ExceptionRecord->ExceptionCode != EXCEPTION_ACCESS_VIOLATION) return EXCEPTION_CONTINUE_SEARCH;
    uintptr_t a = (uintptr_t)p->ExceptionRecord->ExceptionInformation[1];
    if (a < (uintptr_t)page || a >= (uintptr_t)page + PAGE) return EXCEPTION_CONTINUE_SEARCH;
    faults++;
    if (mode_native) { struct protect_args rw = {(uint64_t)(uintptr_t)page, PAGE, 1, PROTECT_READ_WRITE, 0, 0, 0}; call(POOL_PROTECT, &rw); }
    else { DWORD old; VirtualProtect(page, PAGE, PAGE_READWRITE, &old); }
    return EXCEPTION_CONTINUE_EXECUTION;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    { LARGE_INTEGER f; QueryPerformanceFrequency(&f); qpf = (uint64_t)f.QuadPart; }
    HMODULE ntdll = GetModuleHandleW(L"ntdll.dll");
    dispatcher = (dispatcher_fn *)(void *)GetProcAddress(ntdll, "__wine_unix_call_dispatcher");
    query_fn query = (query_fn)(void *)GetProcAddress(ntdll, "NtQueryVirtualMemory");
    WCHAR path[MAX_PATH], nt[MAX_PATH + 8];
    GetModuleFileNameW(NULL, path, MAX_PATH);
    wcscpy(wcsrchr(path, L'\\') + 1, L"tessera_native.so");
    swprintf(nt, MAX_PATH + 8, L"\\??\\%ls", path);
    UNICODE_STRING name = {(USHORT)(wcslen(nt) * 2), (USHORT)(wcslen(nt) * 2 + 2), nt};
    UINT64 res[2] = {0, 0};
    if (query(GetCurrentProcess(), &name, MemoryWineLoadUnixLibByName, res, sizeof res, NULL)) return 1;
    unixlib = res[1];
    struct init_args ia = {4, 0, 0, 0};
    if (call(INIT, &ia)) return 1;
    struct pool_create_args pc = {8ull << 20, 0, 0, 0, 0, 0, 0, 0, 0};
    if (call(POOL_CREATE, &pc)) return 1;
    struct pool_alloc_args pa = {0, 4, 0, 0};
    if (call(POOL_ALLOC, &pa)) return 1;
    uint8_t *area = VirtualAlloc(NULL, 4 * (SIZE_T)PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    struct pool_map_args pm = {(uint64_t)(uintptr_t)area, 0, 0, 4, pa.first_page, 0};
    if (call(POOL_MAP, &pm)) return 1;
    page = area + PAGE;
    AddVectoredExceptionHandler(1, handler);
    printf("fault test: page %p of a pool mapping (Wine view: committed read-write)\n", page);
    const int N = 1000;
    for (int churn_on = 0; churn_on < 2; churn_on++) {
    HANDLE th = NULL; churn_stop = 0; churn_ops = 0;
    if (churn_on) th = CreateThread(NULL, 0, churn, NULL, 0, NULL);
    Sleep(50);
    for (int m = 1; m >= 0; m--) {
        mode_native = m;
        double per[3];
        for (int run = 0; run < 3; run++) {
            faults = 0;
            double s = now_us();
            for (int i = 0; i < N; i++) {
                if (m) { struct protect_args none = {(uint64_t)(uintptr_t)page, PAGE, 1, PROTECT_NONE, 0, 0, 0}; call(POOL_PROTECT, &none); }
                else { DWORD old; VirtualProtect(page, PAGE, PAGE_NOACCESS, &old); }
                *(volatile uint8_t *)page = (uint8_t)i;
            }
            per[run] = (now_us() - s) / N;
            if (faults != N) printf("  (faults seen: %ld of %d)\n", (long)faults, N);
        }
        printf("%s: %s protection change + fault + handler restoring it, microseconds each loop: %.1f / %.1f / %.1f\n", m ? "direct mprotect from the unix library (Wine unaware)" : "VirtualProtect (Wine's own)", churn_on ? "with a second thread doing VirtualAlloc/VirtualFree," : "no second thread,", per[0], per[1], per[2]);
    }
    if (churn_on) { churn_stop = 1; WaitForSingleObject(th, INFINITE); CloseHandle(th); printf("  (the second thread did %lld VirtualAlloc+VirtualFree pairs)\n", (long long)churn_ops); }
    }
    struct pool_unmap_args pu = {(uint64_t)(uintptr_t)area, 4, 1};
    call(POOL_UNMAP, &pu);
    struct shutdown_args sd = {0};
    call(SHUTDOWN, &sd);
    printf("done\n");
    return 0;
}
