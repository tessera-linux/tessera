// PE side of the Wine end-to-end test of tessera-native (see README.md in this folder).
// Loads tessera_native.so (next to the exe) as a Wine unix library, then:
//   A  init, pool_create (320 MiB of class S in chunks of 64 MiB, sparse mirror over area B), 256 shuffled
//      pages plus one alias over a VirtualAlloc area, coherence, VirtualQuery, a batch of records.
//   B  4,096 shuffled pages plus an alias in the mirrored area B; the GPU reads and writes them through the
//      sparse buffer (entry pool_selftest) and the checksums are compared.
//   C  VirtualProtect, VirtualQuery, VirtualFree(MEM_DECOMMIT) and VirtualFree(MEM_RELEASE) over ranges
//      with live pieces, with /proc/self/maps and the GPU as witnesses.
//   D  cost of mprotect from the Linux side (entry pool_protect), with and without a second thread
//      doing VirtualAlloc/VirtualFree.
//   E  unmap, free, shutdown.
// Build: see build.sh. The argument blocks mirror tessera_proto::native (all fields fixed width).
// Compile with -DOLD_READ=1 for the alias read the way run 1 most likely had it (volatile store, plain
// read) and -DOLD_READ=2 for a plain store and a plain read (see README.md, "Run 1").
#include <windows.h>
#include <winternl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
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
struct pool_free_args { uint32_t class_, first_page, count, reserved; };
struct pool_map_args { uint64_t address, pages; uint32_t class_, count, first_page, reserved; };
struct pool_unmap_args { uint64_t address; uint32_t count, flags; };
struct submit_args { uint64_t records, words, records_read; };
struct shutdown_args { uint64_t reserved; };
struct selftest_args { uint64_t address, len, seed; uint32_t mode, flags; uint64_t checksum, flush_us, gpu_us; uint32_t binds, reserved; };
struct protect_args { uint64_t address, len; uint32_t iterations, mode; uint64_t total_ns; uint32_t failures, last_errno; };
#define UNMAP_RESTORE_READ_WRITE 1
#define UNMAP_FORGET 2
#define PROTECT_ALTERNATE 0
#define PROTECT_READ_WRITE 1
#define PROTECT_NONE 2

#define PAGE 65536u
#define NSLOTS 256u
#define BPAGES 4096u
static int failures;
#define CHECK(cond, ...) do { if (!(cond)) { failures++; printf("FAIL: "); printf(__VA_ARGS__); printf("\n"); } } while (0)

static LONG call(unsigned code, void *args) { return (*dispatcher)(unixlib, code, args); }

static uint64_t qpf;
static double now_us(void) { LARGE_INTEGER c; QueryPerformanceCounter(&c); return (double)c.QuadPart * 1e6 / (double)qpf; }

static uint64_t fnv(const void *p, size_t len) {
    const uint64_t *w = p; uint64_t h = 0xcbf29ce484222325ull;
    for (size_t i = 0; i < len / 8; i++) h = (h ^ w[i]) * 0x100000001b3ull;
    return h;
}

static uint64_t xs = 0x9e3779b97f4a7c15ull;
static uint32_t rnd(void) { xs ^= xs << 13; xs ^= xs >> 7; xs ^= xs << 17; return (uint32_t)(xs >> 11); }
static void shuffle(uint32_t *v, uint32_t n) { for (uint32_t i = n - 1; i > 0; i--) { uint32_t j = rnd() % (i + 1); uint32_t t = v[i]; v[i] = v[j]; v[j] = t; } }

static uint32_t linux_pid;
// The line of /proc/<pid>/maps that holds `addr`, trimmed to what matters.
static void maps_line(const char *label, const void *addr) {
    static char *buf; if (!buf) buf = malloc(16 << 20);
    // Wine opens files through its server, so /proc/self would be the server's: use the Linux pid that
    // `init` reported.
    char mp[64]; snprintf(mp, sizeof mp, "Z:\\proc\\%u\\maps", linux_pid);
    FILE *f = fopen(mp, "rb");
    if (!f) { printf("  maps(%s): cannot open %s\n", label, mp); return; }
    size_t n = fread(buf, 1, (16 << 20) - 1, f); buf[n] = 0; fclose(f);
    uintptr_t a = (uintptr_t)addr; char *line = buf;
    while (line && *line) {
        char *nl = strchr(line, '\n'); if (nl) *nl = 0;
        unsigned long long lo = 0, hi = 0; char perms[8] = "";
        if (sscanf(line, "%llx-%llx %7s", &lo, &hi, perms) == 3 && a >= lo && a < hi) {
            char *name = strrchr(line, ' ');
            printf("  maps(%s): %llx-%llx %s %s\n", label, lo, hi, perms, name && name[1] ? name + 1 : "(anonymous)");
            return;
        }
        line = nl ? nl + 1 : NULL;
    }
    printf("  maps(%s): no mapping at %p\n", label, addr);
}

static uint64_t gpu_sum(const void *addr, size_t len, double *flush_us, double *gpu_us, uint32_t *binds) {
    struct selftest_args t = {(uint64_t)(uintptr_t)addr, len, 0, 0, 0, 0, 0, 0, 0, 0};
    LONG st = call(POOL_SELFTEST, &t);
    if (st) { printf("  pool_selftest(read %p, %zu): status %ld\n", addr, len, (long)st); return 0; }
    if (flush_us) *flush_us = (double)t.flush_us;
    if (gpu_us) *gpu_us = (double)t.gpu_us;
    if (binds) *binds = t.binds;
    return t.checksum;
}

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

static int cmp_double(const void *a, const void *b) { double x = *(const double *)a, y = *(const double *)b; return (x > y) - (x < y); }

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    QueryPerformanceFrequency((LARGE_INTEGER *)&(LARGE_INTEGER){0}); // warm
    { LARGE_INTEGER f; QueryPerformanceFrequency(&f); qpf = (uint64_t)f.QuadPart; }
    HMODULE ntdll = GetModuleHandleW(L"ntdll.dll");
    dispatcher = (dispatcher_fn *)(void *)GetProcAddress(ntdll, "__wine_unix_call_dispatcher");
    query_fn query = (query_fn)(void *)GetProcAddress(ntdll, "NtQueryVirtualMemory");
    if (!dispatcher || !query) { printf("not Wine\n"); return 1; }
    WCHAR path[MAX_PATH], nt[MAX_PATH + 8];
    GetModuleFileNameW(NULL, path, MAX_PATH);
    wcscpy(wcsrchr(path, L'\\') + 1, L"tessera_native.so");
    swprintf(nt, MAX_PATH + 8, L"\\??\\%ls", path);
    UNICODE_STRING name = {(USHORT)(wcslen(nt) * 2), (USHORT)(wcslen(nt) * 2 + 2), nt};
    UINT64 res[2] = {0, 0};
    LONG st = query(GetCurrentProcess(), &name, MemoryWineLoadUnixLibByName, res, sizeof res, NULL);
    printf("load unix library: status %#lx\n", (unsigned long)st);
    if (st) return 1;
    unixlib = res[1];

    struct init_args ia = {4, 0, 0, 0};
    st = call(INIT, &ia);
    printf("init: status %ld, library abi %u, linux pid %u (windows pid %lu)\n", (long)st, ia.library_abi_version, ia.pid, GetCurrentProcessId());
    if (st) return 1;
    linux_pid = ia.pid;

    // Area B first: it is the range the sparse mirror covers.
    const uint32_t b_slots = BPAGES + 16 + 64;
    uint8_t *areab = VirtualAlloc(NULL, (SIZE_T)b_slots * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    printf("VirtualAlloc area B (mirror): %p, %u slots (64 KiB aligned: %s)\n", areab, b_slots, ((uintptr_t)areab % PAGE) == 0 ? "yes" : "no");
    if (!areab) return 1;
    // A second allocation right behind it, for the MEM_RELEASE test (MEM_RELEASE frees a whole
    // allocation); the mirror covers both.
    uint8_t *r2 = VirtualAlloc(areab + (size_t)b_slots * PAGE, 16 * (SIZE_T)PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    printf("VirtualAlloc range C2 right behind area B: %p\n", r2);
    if (r2 != areab + (size_t)b_slots * PAGE) { printf("cannot place C2 behind B\n"); return 1; }
    struct pool_create_args pc = {320ull << 20, 0, 0, 0, 64ull << 20, (uint64_t)(uintptr_t)areab, (uint64_t)(b_slots + 16) * PAGE, 0, 0};
    st = call(POOL_CREATE, &pc);
    printf("pool_create 320 MiB class S, chunks of 64 MiB, mirror over area B: status %ld, s_pages %u, v_pages %u\n", (long)st, pc.s_pages, pc.v_pages);
    if (st) return 1;

    // ---------------------------------------------------------------- A
    printf("== A: 256 shuffled pages and an alias outside the mirror\n");
    struct pool_alloc_args pa = {0, NSLOTS, 0, 0};
    st = call(POOL_ALLOC, &pa);
    printf("pool_alloc 256 pages: status %ld, first page %u\n", (long)st, pa.first_page);
    if (st) return 1;
    uint8_t *area = VirtualAlloc(NULL, (SIZE_T)(NSLOTS + 1) * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    printf("VirtualAlloc area A: %p (64 KiB aligned: %s)\n", area, ((uintptr_t)area % PAGE) == 0 ? "yes" : "no");
    if (!area) return 1;
    static uint32_t order[NSLOTS];
    for (uint32_t i = 0; i < NSLOTS; i++) order[i] = pa.first_page + i;
    shuffle(order, NSLOTS);
    struct pool_map_args pm = {(uint64_t)(uintptr_t)area, (uint64_t)(uintptr_t)order, 0, NSLOTS, 0, 0};
    st = call(POOL_MAP, &pm);
    printf("pool_map 256 shuffled pages: status %ld\n", (long)st);
    struct pool_map_args al = {(uint64_t)(uintptr_t)(area + (size_t)NSLOTS * PAGE), 0, 0, 1, order[0], 0};
    LONG st2 = call(POOL_MAP, &al);
    printf("pool_map alias of the page in slot 0 at slot 256: status %ld\n", (long)st2);
    if (st || st2) return 1;
    for (uint32_t i = 0; i < NSLOTS; i++) {
        uint64_t *w = (uint64_t *)(area + (size_t)i * PAGE);
        w[0] = 0x1000 + i;
        w[PAGE / 8 - 1] = 0x2000 + i;
    }
    int bad = 0;
    for (uint32_t i = 0; i < NSLOTS; i++) {
        uint64_t *w = (uint64_t *)(area + (size_t)i * PAGE);
        if (w[0] != 0x1000 + i || w[PAGE / 8 - 1] != 0x2000 + i) bad++;
    }
    printf("write then read back through the same 256 slots: %d wrong\n", bad);
    CHECK(bad == 0, "readback");
#if defined(OLD_READ) && OLD_READ == 2
    uint64_t *alias = (uint64_t *)(area + (size_t)NSLOTS * PAGE);
#else
    volatile uint64_t *alias = (uint64_t *)(area + (size_t)NSLOTS * PAGE);
#endif
    printf("read through the alias (slot 256): first word %#llx (expected %#x), last word %#llx (expected %#x)\n",
           (unsigned long long)alias[0], 0x1000, (unsigned long long)alias[PAGE / 8 - 1], 0x2000);
    CHECK(alias[0] == 0x1000 && alias[PAGE / 8 - 1] == 0x2000, "alias read");
    alias[7] = 0xfeedbeef;
#ifdef OLD_READ
    uint64_t seen = ((uint64_t *)area)[7];
#else
    uint64_t seen = ((volatile uint64_t *)area)[7];
#endif
    printf("write 0xfeedbeef through the alias, read slot 0: %#llx\n", (unsigned long long)seen);
    CHECK(seen == 0xfeedbeef, "alias write");

    MEMORY_BASIC_INFORMATION mbi;
    VirtualQuery(area, &mbi, sizeof mbi);
    printf("VirtualQuery(area A) while mapped: state %#lx protect %#lx type %#lx region %llu KiB\n", mbi.State, mbi.Protect, mbi.Type, (unsigned long long)(mbi.RegionSize >> 10));

    uint64_t recs[3] = {0x0010ull | (1ull << 16), 0x0101ull | (2ull << 16), 0};
    struct submit_args sa = {(uint64_t)(uintptr_t)recs, 3, 99};
    st = call(SUBMIT_BATCH, &sa);
    printf("submit_batch (Close, Present): status %ld, records read %llu\n", (long)st, (unsigned long long)sa.records_read);
    CHECK(st == 0 && sa.records_read == 2, "submit_batch");
    struct pool_free_args pf = {0, pa.first_page, NSLOTS, 0};
    st = call(POOL_FREE, &pf);
    printf("pool_free while mapped (must be refused): status %ld\n", (long)st);
    CHECK(st != 0, "free while mapped should fail");
    struct pool_unmap_args pu = {(uint64_t)(uintptr_t)area, NSLOTS + 1, UNMAP_RESTORE_READ_WRITE};
    st = call(POOL_UNMAP, &pu);
    printf("pool_unmap 257 slots (restore read-write): status %ld\n", (long)st);
    CHECK(st == 0, "unmap");
    ((volatile uint64_t *)area)[0] = 1;
    printf("write to slot 0 after unmap: ok, now %llu\n", (unsigned long long)((volatile uint64_t *)area)[0]);
    st = call(POOL_FREE, &pf);
    printf("pool_free: status %ld\n", (long)st);
    CHECK(st == 0, "free");

    // ---------------------------------------------------------------- B
    printf("== B: 4,096 shuffled pages and an alias in the mirrored area, GPU round trip through the sparse buffer\n");
    static uint32_t bpages[BPAGES];
    for (uint32_t r = 0; r < 4; r++) {
        struct pool_alloc_args a = {0, 1024, 0, 0};
        st = call(POOL_ALLOC, &a);
        if (st) { printf("pool_alloc run %u: status %ld\n", r, (long)st); return 1; }
        for (uint32_t i = 0; i < 1024; i++) bpages[r * 1024 + i] = a.first_page + i;
    }
    uint32_t chunks_seen = 0, last_chunk = ~0u;
    { uint32_t seen_c[8] = {0}; for (uint32_t i = 0; i < BPAGES; i++) { uint32_t c = bpages[i] / 1024; if (c < 8 && !seen_c[c]) { seen_c[c] = 1; chunks_seen++; last_chunk = c; } } (void)last_chunk; }
    printf("pool_alloc 4 x 1024 pages: pages come from %u chunks\n", chunks_seen);
    shuffle(bpages, BPAGES);
    double t0 = now_us();
    struct pool_map_args bm = {(uint64_t)(uintptr_t)areab, (uint64_t)(uintptr_t)bpages, 0, BPAGES, 0, 0};
    st = call(POOL_MAP, &bm);
    double t1 = now_us();
    printf("pool_map 4096 shuffled pages in the mirrored area: status %ld, %.1f ms (%.2f us a page)\n", (long)st, (t1 - t0) / 1e3, (t1 - t0) / BPAGES);
    CHECK(st == 0, "map 4096");
    struct pool_map_args bal = {(uint64_t)(uintptr_t)(areab + (size_t)BPAGES * PAGE), 0, 0, 1, bpages[0], 0};
    st = call(POOL_MAP, &bal);
    printf("pool_map alias of slot 0 at slot 4096: status %ld\n", (long)st);
    CHECK(st == 0, "map alias");
    for (uint32_t i = 0; i < BPAGES; i++) {
        uint64_t *w = (uint64_t *)(areab + (size_t)i * PAGE);
        for (uint32_t k = 0; k < PAGE / 8; k++) w[k] = ((uint64_t)i << 32) ^ (k * 0x9e3779b1u) ^ 0x5555;
    }
    int ok = 1; double fl = 0, gp = 0; uint32_t binds = 0, bsum = 0;
    for (uint32_t part = 0; part < 4; part++) {
        const uint8_t *p = areab + (size_t)part * 1024 * PAGE;
        uint64_t want = fnv(p, (size_t)1024 * PAGE);
        double f, g; uint32_t b;
        uint64_t got = gpu_sum(p, (size_t)1024 * PAGE, &f, &g, &b);
        if (part == 0) { fl = f; bsum = b; }
        gp += g;
        if (got != want) { ok = 0; printf("  part %u: GPU checksum %#llx, CPU %#llx\n", part, (unsigned long long)got, (unsigned long long)want); }
    }
    binds = bsum;
    printf("GPU read of all 4096 pages through the sparse buffer (4 copies of 64 MiB): %s; first flush sent %u binds in %.1f ms; GPU copies %.1f ms in all\n", ok ? "checksums match" : "MISMATCH", binds, fl / 1e3, gp / 1e3);
    CHECK(ok, "GPU read through sparse buffer");
    // The alias slot shows the page of slot 0.
    { uint64_t want = fnv(areab + (size_t)BPAGES * PAGE, PAGE), got = gpu_sum(areab + (size_t)BPAGES * PAGE, PAGE, NULL, NULL, NULL), w0 = fnv(areab, PAGE);
      printf("alias slot 4096: GPU checksum %s the checksum of slot 0 (CPU view of alias %s)\n", got == w0 ? "equals" : "DIFFERS from", want == w0 ? "equals" : "differs from");
      CHECK(got == w0 && want == w0, "alias via GPU"); }
    // The GPU writes 256 pages; the CPU reads them back through its mappings.
    {
        struct selftest_args t = {(uint64_t)(uintptr_t)(areab + (size_t)1024 * PAGE), (uint64_t)256 * PAGE, 12345, 1, 0, 0, 0, 0, 0, 0};
        st = call(POOL_SELFTEST, &t);
        uint64_t cpu = fnv(areab + (size_t)1024 * PAGE, (size_t)256 * PAGE);
        printf("GPU write of 256 pages through the sparse buffer: status %ld, CPU checksum %s the GPU's pattern\n", (long)st, cpu == t.checksum ? "equals" : "DIFFERS from");
        CHECK(st == 0 && cpu == t.checksum, "GPU write through sparse buffer");
    }

    // ---------------------------------------------------------------- C
    printf("== C: Windows memory calls over ranges with live pieces\n");
    const uint32_t c1 = 2048, cn = 16;
    uint8_t *r1 = areab + (size_t)c1 * PAGE;
    size_t rlen = (size_t)cn * PAGE;
    for (uint32_t i = 0; i < cn; i++) for (uint32_t k = 0; k < PAGE / 8; k++) ((uint64_t *)(r1 + (size_t)i * PAGE))[k] = 0xc0de0000ull + i * 7 + k;
    uint64_t want = fnv(r1, rlen);
    printf("range C1: %p, 16 slots of area B, each showing a pool page\n", r1);
    maps_line("C1 before", r1);
    maps_line("C1 slot 1 before", r1 + PAGE);
    VirtualQuery(r1, &mbi, sizeof mbi);
    printf("VirtualQuery(C1): state %#lx protect %#lx type %#lx allocation base %p region %llu KiB\n", mbi.State, mbi.Protect, mbi.Type, mbi.AllocationBase, (unsigned long long)(mbi.RegionSize >> 10));
    DWORD old = 0;
    BOOL okp = VirtualProtect(r1, rlen, PAGE_READONLY, &old);
    printf("VirtualProtect(C1, PAGE_READONLY): %s (old protect %#lx)\n", okp ? "ok" : "FAILED", old);
    maps_line("C1 after READONLY", r1);
    VirtualQuery(r1, &mbi, sizeof mbi);
    printf("  VirtualQuery now: protect %#lx, region %llu KiB\n", mbi.Protect, (unsigned long long)(mbi.RegionSize >> 10));
    printf("  GPU still reads the same bytes: %s\n", gpu_sum(r1, rlen, NULL, NULL, NULL) == want ? "yes" : "NO");
    okp = VirtualProtect(r1, rlen, PAGE_NOACCESS, &old);
    printf("VirtualProtect(C1, PAGE_NOACCESS): %s (old protect %#lx)\n", okp ? "ok" : "FAILED", old);
    maps_line("C1 after NOACCESS", r1);
    okp = VirtualProtect(r1, rlen, PAGE_READWRITE, &old);
    printf("VirtualProtect(C1, PAGE_READWRITE): %s (old protect %#lx)\n", okp ? "ok" : "FAILED", old);
    maps_line("C1 after READWRITE again", r1);
    {
        int same = fnv(r1, rlen) == want;
        printf("  CPU reads the same bytes after protect round trip: %s\n", same ? "yes" : "NO");
        CHECK(same, "pieces survive VirtualProtect");
        ((uint64_t *)r1)[5] = 0xabcdef;
        want = fnv(r1, rlen);
        int g = gpu_sum(r1, rlen, NULL, NULL, NULL) == want;
        printf("  CPU write after the round trip reaches the GPU: %s\n", g ? "yes" : "NO");
        CHECK(g, "CPU write reaches the GPU after VirtualProtect");
    }
    // Decommit.
    {
        BOOL fr = VirtualFree(r1, rlen, MEM_DECOMMIT);
        printf("VirtualFree(C1, 1 MiB, MEM_DECOMMIT): %s (error %lu)\n", fr ? "ok" : "FAILED", fr ? 0 : GetLastError());
        maps_line("C1 after DECOMMIT", r1);
        VirtualQuery(r1, &mbi, sizeof mbi);
        printf("  VirtualQuery: state %#lx protect %#lx type %#lx region %llu KiB\n", mbi.State, mbi.Protect, mbi.Type, (unsigned long long)(mbi.RegionSize >> 10));
        printf("  GPU still reads the old bytes (the pool pages and the sparse binds are independent of Wine): %s\n", gpu_sum(r1, rlen, NULL, NULL, NULL) == want ? "yes" : "NO");
        void *rc = VirtualAlloc(r1, rlen, MEM_COMMIT, PAGE_READWRITE);
        printf("VirtualAlloc(C1, MEM_COMMIT, READWRITE): %s\n", rc ? "ok" : "FAILED");
        maps_line("C1 after recommit", r1);
        uint64_t w0 = ((volatile uint64_t *)r1)[0], w5 = ((volatile uint64_t *)r1)[5];
        printf("  CPU reads word 0 = %#llx, word 5 = %#llx (the pool page held %#llx and 0xabcdef)\n", (unsigned long long)w0, (unsigned long long)w5, 0xc0de0000ull);
        int survived = w0 == 0xc0de0000ull && w5 == 0xabcdef;
        printf("  pieces survive decommit and recommit on the CPU side: %s\n", survived ? "YES" : "NO (Wine put anonymous memory over them)");
        // A GPU write; does the CPU see it?
        struct selftest_args t = {(uint64_t)(uintptr_t)r1, (uint64_t)PAGE, 999, 1, 0, 0, 0, 0, 0, 0};
        call(POOL_SELFTEST, &t);
        uint64_t cpu = fnv(r1, PAGE);
        printf("  after a GPU write into slot 0 of C1 the CPU %s the pattern\n", cpu == t.checksum ? "sees" : "does NOT see");
        // Put the pieces back: the pool still has the slots in its table.
        struct pool_map_args rm = {(uint64_t)(uintptr_t)r1, 0, 0, 0, 0, 0};
        (void)rm;
        // Re-map the same pages: need their numbers.
        struct pool_map_args back = {(uint64_t)(uintptr_t)r1, (uint64_t)(uintptr_t)(bpages + c1), 0, cn, 0, 0};
        st = call(POOL_MAP, &back);
        printf("  pool_map of the same 16 pages over the recommitted range: status %ld\n", (long)st);
        maps_line("C1 after pool_map again", r1);
        t.mode = 1; t.seed = 31337; call(POOL_SELFTEST, &t);
        printf("  after remapping, a GPU write is seen by the CPU: %s\n", fnv(r1, PAGE) == t.checksum ? "yes" : "NO");
        CHECK(fnv(r1, PAGE) == t.checksum, "remap after decommit restores the pieces");
    }
    // Release: a separate VirtualAlloc region, because MEM_RELEASE needs a whole allocation.
    {
        static uint32_t two[16];
        struct pool_alloc_args a = {0, 16, 0, 0};
        st = call(POOL_ALLOC, &a);
        for (uint32_t i = 0; i < 16; i++) two[i] = a.first_page + (15 - i);
        struct pool_map_args m2 = {(uint64_t)(uintptr_t)r2, (uint64_t)(uintptr_t)two, 0, 16, 0, 0};
        LONG sm = call(POOL_MAP, &m2);
        printf("range C2: %p, its own allocation inside the mirrored range, pool_alloc status %ld, pool_map status %ld\n", r2, (long)st, (long)sm);
        for (uint32_t i = 0; i < 16; i++) ((uint64_t *)(r2 + (size_t)i * PAGE))[0] = 0x7000 + i;
        // The GPU checksum of the page of slot 0 (a 64 KiB read).
        uint64_t before = gpu_sum(r2, PAGE, NULL, NULL, NULL);
        maps_line("C2 before release", r2);
        BOOL fr = VirtualFree(r2, 0, MEM_RELEASE);
        printf("VirtualFree(C2, 0, MEM_RELEASE): %s (error %lu)\n", fr ? "ok" : "FAILED", fr ? 0 : GetLastError());
        maps_line("C2 after release", r2);
        VirtualQuery(r2, &mbi, sizeof mbi);
        printf("  VirtualQuery: state %#lx (MEM_FREE is 0x10000) region %llu KiB\n", mbi.State, (unsigned long long)(mbi.RegionSize >> 10));
        uint64_t after = gpu_sum(r2, PAGE, NULL, NULL, NULL);
        printf("  the pool still believes the 16 slots are mapped (pool_free of their pages): ");
        struct pool_free_args f2 = {0, a.first_page, 16, 0};
        st = call(POOL_FREE, &f2);
        printf("status %ld (5 = refused, still mapped)\n", (long)st);
        printf("  the GPU still reads the page through the sparse bind: %s\n", before == after ? "yes, same bytes" : "no, bytes changed");
        // Take the address again: does Wine hand it out, and what is there?
        void *again = VirtualAlloc(r2, 16 * (SIZE_T)PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        printf("  VirtualAlloc at the same address again: %s\n", again ? "got it" : "refused");
        if (again) {
            maps_line("C2 after re-alloc", r2);
            printf("  CPU reads word 0 = %#llx (the pool page held 0x7000): pieces %s\n", (unsigned long long)((volatile uint64_t *)r2)[0], ((volatile uint64_t *)r2)[0] == 0x7000 ? "survived" : "are gone");
        }
        // The pool must forget the slots without touching the address space.
        struct pool_unmap_args fg = {(uint64_t)(uintptr_t)r2, 16, UNMAP_FORGET};
        st = call(POOL_UNMAP, &fg);
        printf("  pool_unmap(UNMAP_FORGET) of the released range: status %ld\n", (long)st);
        if (again) {
            maps_line("C2 after FORGET (must still be Wine's anonymous memory)", r2);
            VirtualFree(r2, 0, MEM_RELEASE);
        }
        st = call(POOL_FREE, &f2);
        printf("  pool_free of those pages after FORGET: status %ld\n", (long)st);
        CHECK(st == 0, "free after forget");
    }

    // ---------------------------------------------------------------- D
    printf("== D: mprotect from the Linux side on pool pages inside Wine (10,000 calls each, three runs, microseconds a call)\n");
    uint8_t *pr = areab + (size_t)3000 * PAGE;
    for (int churn_on = 0; churn_on < 2; churn_on++) {
        HANDLE th = NULL; churn_stop = 0; churn_ops = 0;
        if (churn_on) th = CreateThread(NULL, 0, churn, NULL, 0, NULL);
        Sleep(50);
        for (int npages = 1; npages <= 16; npages *= 16) {
            double inside[3], crossing[3];
            for (int run = 0; run < 3; run++) {
                struct protect_args pl = {(uint64_t)(uintptr_t)pr, (uint64_t)npages * PAGE, 10000, PROTECT_ALTERNATE, 0, 0, 0};
                st = call(POOL_PROTECT, &pl);
                inside[run] = (double)pl.total_ns / 10000.0 / 1e3;
                CHECK(st == 0 && pl.failures == 0, "protect loop failed (errno %u)", pl.last_errno);
                double s = now_us();
                for (int i = 0; i < 10000; i++) {
                    struct protect_args one = {(uint64_t)(uintptr_t)pr, (uint64_t)npages * PAGE, 1, (i & 1) ? PROTECT_READ_WRITE : PROTECT_NONE, 0, 0, 0};
                    if (call(POOL_PROTECT, &one)) { failures++; break; }
                }
                crossing[run] = (now_us() - s) / 10000.0;
                struct protect_args rw = {(uint64_t)(uintptr_t)pr, (uint64_t)npages * PAGE, 1, PROTECT_READ_WRITE, 0, 0, 0};
                call(POOL_PROTECT, &rw);
            }
            printf("  %2d page%s, %s second thread: loop inside the entry %.2f / %.2f / %.2f ; one entry call per change %.2f / %.2f / %.2f\n", npages, npages == 1 ? " " : "s", churn_on ? "with   " : "without", inside[0], inside[1], inside[2], crossing[0], crossing[1], crossing[2]);
        }
        if (churn_on) { churn_stop = 1; WaitForSingleObject(th, INFINITE); CloseHandle(th); printf("  the second thread did %lld VirtualAlloc+VirtualFree pairs meanwhile\n", (long long)churn_ops); }
    }
    (void)cmp_double;
    CHECK(fnv(pr, PAGE) == fnv(pr, PAGE), "pool pages readable after the protect runs");

    // ---------------------------------------------------------------- E
    printf("== E: cleanup\n");
    pu.address = (uint64_t)(uintptr_t)areab; pu.count = b_slots; pu.flags = UNMAP_RESTORE_READ_WRITE;
    st = call(POOL_UNMAP, &pu);
    printf("pool_unmap area B (restore read-write): status %ld\n", (long)st);
    CHECK(st == 0, "unmap B");
    ((volatile uint64_t *)areab)[0] = 1;
    struct shutdown_args sd = {0};
    st = call(SHUTDOWN, &sd);
    printf("shutdown: status %ld\n", (long)st);
    VirtualFree(area, 0, MEM_RELEASE);
    VirtualFree(areab, 0, MEM_RELEASE);
    printf(failures ? "RESULT: %d FAILURES\n" : "RESULT: PASS\n", failures);
    return failures ? 1 : 0;
}
