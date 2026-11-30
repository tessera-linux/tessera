// Standalone benchmark for the shim's 4- and 8-byte same-process writes.
#ifndef _WIN32
#define _GNU_SOURCE
#endif
#include <stdint.h>

struct store_args {
    void *address;
    uint64_t value;
    uint32_t width;
    int32_t written;
};
_Static_assert(sizeof(struct store_args) == 24, "store benchmark requires a 64-bit Wine ABI");

#ifndef _WIN32
#include <errno.h>
#include <sys/uio.h>
#include <unistd.h>

static int store(void *data) {
    struct store_args *args = data;
    struct iovec local = {&args->value, args->width};
    struct iovec remote = {args->address, args->width};
    ssize_t count = process_vm_writev(getpid(), &local, 1, &remote, 1, 0);
    args->written = count < 0 ? -errno : (int32_t)count;
    return 0;
}

__attribute__((visibility("default")))
int (*const __wine_unix_call_funcs[])(void *) = {store};

#else
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>
#include <windows.h>
#include <winternl.h>

enum { WRITES = 88, BATCHES = 240, POLLS = 200 };

typedef LONG (WINAPI *query_fn)(HANDLE, PVOID, int, PVOID, SIZE_T, SIZE_T *);
typedef LONG (WINAPI *dispatcher_fn)(UINT64, unsigned, void *);
typedef int (*store_fn)(void *, uint64_t, uint32_t);
static dispatcher_fn dispatcher;
static UINT64 unixlib;
static double tick_ns;

static BOOL load_native(void) {
    HMODULE ntdll = GetModuleHandleW(L"ntdll.dll");
    dispatcher_fn *entry = (dispatcher_fn *)(uintptr_t)GetProcAddress(ntdll, "__wine_unix_call_dispatcher");
    query_fn query = (query_fn)(uintptr_t)GetProcAddress(ntdll, "NtQueryVirtualMemory");
    WCHAR path[MAX_PATH], nt_path[MAX_PATH + 8];
    DWORD length = GetModuleFileNameW(NULL, path, MAX_PATH);
    if (!entry || !query || !length || length == MAX_PATH) return FALSE;
    WCHAR *tail = wcsrchr(path, L'\\');
    const WCHAR name[] = L"\\store_bench.so";
    if (!tail || (size_t)(tail - path) + _countof(name) > MAX_PATH) return FALSE;
    wcscpy(tail, name);
    int chars = swprintf(nt_path, _countof(nt_path), L"\\??\\%ls", path);
    if (chars < 0) return FALSE;
    USHORT bytes = (USHORT)(chars * sizeof(WCHAR));
    UNICODE_STRING library = {bytes, (USHORT)(bytes + sizeof(WCHAR)), nt_path};
    UINT64 result[2] = {0, 0};
    LONG status = query(GetCurrentProcess(), &library, 1002, result, sizeof(result), NULL);
    if (status) fprintf(stderr, "load store_bench.so: %#lx\n", (unsigned long)status);
    unixlib = result[1];
    dispatcher = *entry;
    return status == 0;
}

static int wine_store(void *address, uint64_t value, uint32_t width) {
    SIZE_T written = 0;
    BOOL ok = WriteProcessMemory(GetCurrentProcess(), address, &value, width, &written);
    return (ok || written) ? (int)written : -1;
}

static int linux_store(void *address, uint64_t value, uint32_t width) {
    struct store_args args = {address, value, width, 0};
    return dispatcher(unixlib, 0, &args) ? -1 : args.written;
}

static int guarded_store(void *address, uint64_t value, uint32_t width) {
    if ((uintptr_t)address % width) return -1;
    __try {
        if (width == 4) __atomic_store_n((uint32_t *)address, (uint32_t)value, __ATOMIC_RELEASE);
        else __atomic_store_n((uint64_t *)address, value, __ATOMIC_RELEASE);
    } __except (GetExceptionCode() == EXCEPTION_ACCESS_VIOLATION ?
                EXCEPTION_EXECUTE_HANDLER : EXCEPTION_CONTINUE_SEARCH) {
        return -1;
    }
    return (int)width;
}

struct method {
    const char *name;
    store_fn write;
};

static const struct method methods[] = {
    {"WriteProcessMemory", wine_store},
    {"process_vm_writev", linux_store},
    {"guarded store", guarded_store},
};

static LONGLONG ticks(void) {
    LARGE_INTEGER counter;
    QueryPerformanceCounter(&counter);
    return counter.QuadPart;
}

static int compare(const void *a, const void *b) {
    double left = *(const double *)a;
    double right = *(const double *)b;
    return (left > right) - (left < right);
}

static BOOL bench(const struct method *method, uint32_t width, const char *load, uint8_t *slots) {
    double samples[BATCHES];
    unsigned errors = 0;
    for (unsigned batch = 0; batch < BATCHES; ++batch) {
        LONGLONG start = ticks();
        for (unsigned i = 0; i < WRITES; ++i) {
            void *destination = slots + i * 64;
            errors += method->write(destination, batch + i, width) != (int)width;
        }
        samples[batch] = ((double)(ticks() - start) * tick_ns) / WRITES;
    }
    qsort(samples, BATCHES, sizeof(*samples), compare);
    printf("%-19s %uB %-6s  p50=%8.1f p95=%8.1f p99=%8.1f ns/store  errors=%u\n",
           method->name, (unsigned)width, load, samples[BATCHES / 2 - 1],
           samples[(BATCHES * 95) / 100 - 1], samples[(BATCHES * 99) / 100 - 1], errors);
    return errors == 0;
}

struct churn {
    HANDLE section;
    volatile LONG stop;
    LONG maps;
};

static DWORD WINAPI mapping_thread(void *data) {
    struct churn *churn = data;
    while (!InterlockedCompareExchange(&churn->stop, 0, 0)) {
        void *p = MapViewOfFile(churn->section, FILE_MAP_WRITE, 0, 0, 65536);
        if (!p || !UnmapViewOfFile(p)) return 1;
        ++churn->maps;
    }
    return 0;
}

union poll_value {
    uint32_t narrow;
    uint64_t wide;
};

struct polling {
    union poll_value value;
    uint32_t width;
    volatile LONG seen;
    volatile LONG stop;
    BOOL unexpected;
};

static uint64_t pattern(unsigned i, uint32_t width) {
    return (width == 4 ? UINT64_C(0x01010101) : UINT64_C(0x0101010101010101)) * i;
}

static DWORD WINAPI polling_reader(void *data) {
    struct polling *test = data;
    unsigned expected = 1;
    while (expected <= POLLS && !InterlockedCompareExchange(&test->stop, 0, 0)) {
        uint64_t value = test->width == 4
            ? __atomic_load_n(&test->value.narrow, __ATOMIC_ACQUIRE)
            : __atomic_load_n(&test->value.wide, __ATOMIC_ACQUIRE);
        if (value == pattern(expected, test->width)) {
            InterlockedExchange(&test->seen, (LONG)expected++);
        } else {
            if (value != pattern(expected - 1, test->width)) test->unexpected = TRUE;
            YieldProcessor();
        }
    }
    return 0;
}

static BOOL check_polling(const struct method *method, uint32_t width) {
    struct polling test = {.width = width};
    HANDLE reader = CreateThread(NULL, 0, polling_reader, &test, 0, NULL);
    if (!reader) return FALSE;
    BOOL ok = TRUE;
    for (unsigned i = 1; i <= POLLS && ok; ++i) {
        const uint64_t value = pattern(i, width);
        ok = method->write(&test.value, value, width) == (int)width;
        ULONGLONG deadline = GetTickCount64() + 1000;
        while (ok && InterlockedCompareExchange(&test.seen, 0, 0) != (LONG)i) {
            ok = GetTickCount64() < deadline;
            SwitchToThread();
        }
    }
    InterlockedExchange(&test.stop, 1);
    WaitForSingleObject(reader, INFINITE);
    CloseHandle(reader);
    printf("%-19s %uB polling observed %ld/%d values, unexpected=%s\n",
           method->name, (unsigned)width, test.seen, POLLS, test.unexpected ? "yes" : "no");
    return ok && !test.unexpected;
}

static BOOL check_faults(const struct method *method, uint32_t width, DWORD page) {
    uint8_t *area = VirtualAlloc(NULL, 2 * (SIZE_T)page, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    if (!area) return FALSE;
    const uint64_t value = UINT64_C(0x0102030405060708);
    DWORD previous;
    if (!VirtualProtect(area + page, page, PAGE_READONLY, &previous)) {
        VirtualFree(area, 0, MEM_RELEASE);
        return FALSE;
    }
    int readonly = method->write(area + page, value, width);
    uint8_t *edge = area + page - width / 2;
    int crossing = method->write(edge, value, width);
    unsigned changed = 0;
    for (unsigned i = 0; i < width / 2; ++i) changed += edge[i] != 0;

    BOOL freed = VirtualFree(area + page, page, MEM_DECOMMIT);
    int decommitted = freed ? method->write(area + page, value, width) : (int)width;
    BOOL remapped = VirtualAlloc(area + page, page, MEM_COMMIT, PAGE_READWRITE) == area + page;
    int after_remap = remapped ? method->write(area + page, value, width) : -1;
    BOOL correct = remapped && memcmp(area + page, &value, width) == 0;
    VirtualFree(area, 0, MEM_RELEASE);
    printf("%-19s %uB read-only=%d cross-boundary=%d (%u bytes changed) decommit=%d recommit=%d\n",
           method->name, (unsigned)width, readonly, crossing, changed, decommitted, after_remap);
    return readonly != (int)width && crossing != (int)width && decommitted != (int)width
        && after_remap == (int)width && correct;
}


// ---- VirtualQuery latency benchmark (run: store_bench.exe query) ----
enum { QSAMPLES = 4000 };

struct qchurn {
    volatile LONG stop;
    int mode; // 0 map/unmap a section, 1 toggle protection of an unrelated allocation
    HANDLE section;
    LONG ops;
};

static DWORD WINAPI qchurn_thread(void *data) {
    struct qchurn *c = data;
    uint8_t *area = c->mode == 1 ? VirtualAlloc(NULL, 16 * 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) : NULL;
    unsigned flip = 0;
    while (!InterlockedCompareExchange(&c->stop, 0, 0)) {
        if (c->mode == 0) {
            void *p = MapViewOfFile(c->section, FILE_MAP_WRITE, 0, 0, 65536);
            if (!p || !UnmapViewOfFile(p)) return 1;
        } else {
            DWORD old;
            if (!VirtualProtect(area, 4 * 4096, (flip++ & 1) ? PAGE_READWRITE : PAGE_READONLY, &old)) return 1;
        }
        ++c->ops;
    }
    if (area) VirtualFree(area, 0, MEM_RELEASE);
    return 0;
}

static void query_one(const char *label, const char *where, void *addr, const char *load, unsigned samples) {
    static double v[QSAMPLES];
    MEMORY_BASIC_INFORMATION mbi;
    SIZE_T region = 0;
    for (unsigned i = 0; i < samples; ++i) {
        LONGLONG t0 = ticks();
        SIZE_T r = VirtualQuery(addr, &mbi, sizeof(mbi));
        LONGLONG t1 = ticks();
        if (!r) { printf("%s %s: VirtualQuery failed\n", label, where); return; }
        region = mbi.RegionSize;
        v[i] = (double)(t1 - t0) * tick_ns / 1000.0;
    }
    qsort(v, samples, sizeof(*v), compare);
    printf("%-34s %-6s %-8s p50=%9.2f p95=%9.2f p99=%9.2f max=%9.2f us  region=%llu KiB\n", label, where, load,
           v[samples / 2], v[(samples * 95) / 100], v[(samples * 99) / 100], v[samples - 1],
           (unsigned long long)(region / 1024));
}

static void query_phase(const char *label, uint8_t *base, SIZE_T size, SIZE_T piece, const char *load, unsigned samples) {
    // piece: granularity to align to (4 KiB aligned addresses, not on the first byte of a region)
    query_one(label, "start", base + 4096, load, samples);
    query_one(label, "middle", base + (size / 2 & ~(SIZE_T)4095) + 4096, load, samples);
    query_one(label, "end", base + size - 4096 - (piece > 4096 ? 0 : 0), load, samples);
}

struct target {
    const char *label;
    uint8_t *base;
    SIZE_T size;
    unsigned samples;
};

static void run_all(struct target *t, size_t n, const char *load) {
    for (size_t i = 0; i < n; ++i) query_phase(t[i].label, t[i].base, t[i].size, 4096, load, t[i].samples);
}

static int query_main(void) {
    struct target t[16];
    size_t n = 0;
    const SIZE_T GiB = (SIZE_T)1 << 30;
    uint8_t *p;

    p = VirtualAlloc(NULL, 65536, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    if (p) t[n++] = (struct target){"private 64KiB", p, 65536, QSAMPLES};
    static const SIZE_T sizes[] = {1, 4, 10};
    static const char *names[] = {"private 1GiB RW", "private 4GiB RW", "private 10GiB RW"};
    for (int i = 0; i < 3; ++i) {
        p = VirtualAlloc(NULL, sizes[i] * GiB, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        if (!p) { printf("%s: reserve+commit failed, error %lu\n", names[i], GetLastError()); continue; }
        t[n++] = (struct target){names[i], p, sizes[i] * GiB, QSAMPLES};
    }
    // 10 GiB: reserve only then commit in one call, to see whether the two-step path differs
    {
        SIZE_T size = 4 * GiB;
        p = VirtualAlloc(NULL, size, MEM_RESERVE, PAGE_NOACCESS);
        if (p && VirtualAlloc(p, size, MEM_COMMIT, PAGE_READWRITE)) t[n++] = (struct target){"4GiB reserve then commit", p, size, QSAMPLES};
        else printf("4GiB two-step failed, error %lu\n", GetLastError());
    }
    // fragmented: 4096 pieces of 64 KiB alternating RW / RO in a 256 MiB reservation
    {
        SIZE_T piece = 65536, count = 4096, size = piece * count;
        p = VirtualAlloc(NULL, size, MEM_RESERVE, PAGE_NOACCESS);
        BOOL ok = p != NULL;
        for (size_t i = 0; ok && i < count; ++i)
            ok = VirtualAlloc(p + i * piece, piece, MEM_COMMIT, (i & 1) ? PAGE_READONLY : PAGE_READWRITE) != NULL;
        if (ok) t[n++] = (struct target){"fragmented 256MiB 64K RW/RO", p, size, QSAMPLES};
        else printf("fragmented setup failed, error %lu\n", GetLastError());
    }
    // sections
    HANDLE small_sec = CreateFileMappingW(INVALID_HANDLE_VALUE, NULL, PAGE_READWRITE, 0, 65536, NULL);
    HANDLE big_sec = CreateFileMappingW(INVALID_HANDLE_VALUE, NULL, PAGE_READWRITE, 1, 0, NULL); // 4 GiB
    HANDLE huge_sec = CreateFileMappingW(INVALID_HANDLE_VALUE, NULL, PAGE_READWRITE, 2, 0x80000000u, NULL); // 10 GiB
    if (small_sec && (p = MapViewOfFile(small_sec, FILE_MAP_WRITE, 0, 0, 0))) t[n++] = (struct target){"section view 64KiB", p, 65536, QSAMPLES};
    else printf("small section failed %lu\n", GetLastError());
    if (big_sec && (p = MapViewOfFile(big_sec, FILE_MAP_WRITE, 0, 0, 0))) t[n++] = (struct target){"section view 4GiB", p, 4 * GiB, QSAMPLES};
    else printf("4GiB section failed %lu\n", GetLastError());
    if (huge_sec && (p = MapViewOfFile(huge_sec, FILE_MAP_WRITE, 0, 0, 0))) t[n++] = (struct target){"section view 10GiB", p, 10 * GiB, QSAMPLES};
    else printf("10GiB section failed %lu\n", GetLastError());

    run_all(t, n, "idle");

    HANDLE churn_section = CreateFileMappingW(INVALID_HANDLE_VALUE, NULL, PAGE_READWRITE, 0, 65536, NULL);
    for (int mode = 0; mode < 2; ++mode) {
        for (int threads = 1; threads <= 3; threads += 2) {
            struct qchurn c[3] = {0};
            HANDLE h[3];
            for (int i = 0; i < threads; ++i) {
                c[i].mode = mode;
                c[i].section = churn_section;
                h[i] = CreateThread(NULL, 0, qchurn_thread, &c[i], 0, NULL);
            }
            Sleep(50);
            char load[24];
            snprintf(load, sizeof(load), "%s%d", mode ? "prot" : "map", threads);
            run_all(t, n, load);
            LONG ops = 0;
            for (int i = 0; i < threads; ++i) InterlockedExchange(&c[i].stop, 1);
            WaitForMultipleObjects(threads, h, TRUE, INFINITE);
            for (int i = 0; i < threads; ++i) { ops += c[i].ops; CloseHandle(h[i]); }
            printf("-- %s: %ld churn operations during the phase\n", load, (long)ops);
        }
    }
    printf("QUERY DONE\n");
    return 0;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    LARGE_INTEGER frequency;
    QueryPerformanceFrequency(&frequency);
    tick_ns = 1e9 / (double)frequency.QuadPart;
    if (argc > 1 && !strcmp(argv[1], "query")) return query_main();
    if (!load_native()) return 1;
    SYSTEM_INFO info;
    GetSystemInfo(&info);
    uint8_t *slots = VirtualAlloc(NULL, WRITES * 64, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    if (!slots) return 1;
    BOOL ok = TRUE;

    for (size_t m = 0; m < _countof(methods); ++m) {
        for (uint32_t width = 4; width <= 8; width *= 2) {
            ok &= check_faults(&methods[m], width, info.dwPageSize);
            ok &= check_polling(&methods[m], width);
            ok &= bench(&methods[m], width, "idle", slots);
        }
    }
    struct churn churn = {.section = CreateFileMappingW(INVALID_HANDLE_VALUE, NULL, PAGE_READWRITE, 0, 65536, NULL)};
    if (!churn.section) return 1;
    HANDLE mapper = CreateThread(NULL, 0, mapping_thread, &churn, 0, NULL);
    if (!mapper) return 1;
    for (size_t m = 0; m < _countof(methods); ++m) {
        for (uint32_t width = 4; width <= 8; width *= 2) {
            ok &= bench(&methods[m], width, "churn", slots);
        }
    }
    InterlockedExchange(&churn.stop, 1);
    WaitForSingleObject(mapper, INFINITE);
    DWORD mapper_exit;
    ok &= GetExitCodeThread(mapper, &mapper_exit) && mapper_exit == 0 && churn.maps > 0;
    printf("mapping churn: %ld maps\nRESULT: %s\n", churn.maps, ok ? "PASS" : "FAIL");
    CloseHandle(mapper);
    CloseHandle(churn.section);
    VirtualFree(slots, 0, MEM_RELEASE);
    return ok ? 0 : 1;
}
#endif
