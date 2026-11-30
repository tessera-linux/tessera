// PE caller for tessera_probe.so (Rust Wine unix library). Build: x86_64-w64-mingw32-gcc -O2 -o probe.exe probe.c
// Usage: probe.exe [leak]   (leak: leave the native worker thread running and exit the process)
#include <windows.h>
#include <winternl.h>
#include <stdint.h>
#include <stdio.h>
#include <stddef.h>

typedef LONG NTSTATUS_;
typedef NTSTATUS_(WINAPI *query_fn)(HANDLE, PVOID, int, PVOID, SIZE_T, SIZE_T *);
typedef NTSTATUS_(WINAPI *dispatcher_fn)(UINT64 handle, unsigned int code, void *args);
static dispatcher_fn *dispatcher;
static UINT64 unixlib;
#define MemoryWineLoadUnixLibByName 1002
static inline NTSTATUS_ call(unsigned code, void *args) { return (*dispatcher)(unixlib, code, args); }
enum { ADD, TID, NOOP, WORKER_START, WORKER_JOIN, RING_START, RING_WAKE, RING_JOIN };

static double now_ns(void) {
    static LARGE_INTEGER f;
    LARGE_INTEGER c;
    if (!f.QuadPart) QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&c);
    return (double)c.QuadPart * 1e9 / (double)f.QuadPart;
}

struct worker { volatile uint64_t counter; volatile uint32_t stop; volatile int32_t tid, pid; volatile uint32_t started; volatile uint64_t result; };
struct wargs { void *shm; };

#define RING_N 4096
struct rec { uint64_t w[8]; };
struct ring {
    volatile uint64_t head; uint8_t p0[56];
    volatile uint64_t tail; uint8_t p1[56];
    volatile uint32_t sleeping, stop;
    volatile uint64_t ack, checksum, consumed;
    volatile uint32_t spin_limit; volatile int32_t tid;
    volatile uint64_t sleeps;
    uint8_t p2[64];
    struct rec recs[RING_N];
};
static struct ring ring;

static volatile LONG pe_stop;
static volatile LONG64 pe_iters[3];
static DWORD WINAPI pe_thread(LPVOID arg) {
    int id = (int)(intptr_t)arg;
    while (!pe_stop) {
        void *p = VirtualAlloc(NULL, 1 << 20, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        if (p) { *(volatile char *)p = 1; VirtualFree(p, 0, MEM_RELEASE); }
        Sleep(1);
        pe_iters[id]++;
    }
    return 0;
}

static void push(uint64_t seq) {
    uint64_t h = ring.head;
    while (h - ring.tail >= RING_N) YieldProcessor();
    struct rec *r = &ring.recs[h % RING_N];
    r->w[0] = seq; r->w[7] = seq * 3;
    __atomic_store_n(&ring.head, h + 1, __ATOMIC_RELEASE);
}
// Same, but the producer re-reads the consumer's tail only when its cached copy says the ring is full.
static uint64_t cached_tail;
static void push_cached(uint64_t seq) {
    uint64_t h = ring.head;
    while (h - cached_tail >= RING_N) { cached_tail = __atomic_load_n(&ring.tail, __ATOMIC_ACQUIRE); YieldProcessor(); }
    struct rec *r = &ring.recs[h % RING_N];
    r->w[0] = seq; r->w[7] = seq * 3;
    __atomic_store_n(&ring.head, h + 1, __ATOMIC_RELEASE);
}
static void maybe_wake(void) {
    __atomic_thread_fence(__ATOMIC_SEQ_CST);
    if (__atomic_load_n(&ring.sleeping, __ATOMIC_SEQ_CST)) {
        __atomic_store_n(&ring.sleeping, 0, __ATOMIC_SEQ_CST);
        struct wargs w = {&ring};
        call(RING_WAKE, &w);
    }
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    int leak = argc > 1 && !strcmp(argv[1], "leak");
    HMODULE ntdll = GetModuleHandleW(L"ntdll.dll");
    dispatcher = (dispatcher_fn *)(void *)GetProcAddress(ntdll, "__wine_unix_call_dispatcher");
    query_fn query = (query_fn)(void *)GetProcAddress(ntdll, "NtQueryVirtualMemory");
    if (!dispatcher || !query) { printf("not Wine\n"); return 1; }
    WCHAR path[MAX_PATH], nt[MAX_PATH + 8];
    GetModuleFileNameW(NULL, path, MAX_PATH);
    wcscpy(wcsrchr(path, L'\\') + 1, L"tessera_probe.so");
    swprintf(nt, MAX_PATH + 8, L"\\??\\%ls", path);
    UNICODE_STRING name = {(USHORT)(wcslen(nt) * 2), (USHORT)(wcslen(nt) * 2 + 2), nt};
    UINT64 res[2] = {0, 0};
    NTSTATUS_ st = query(GetCurrentProcess(), &name, MemoryWineLoadUnixLibByName, res, sizeof res, NULL);
    printf("load unix library: status %#lx\n", (unsigned long)st);
    if (st) return 1;
    unixlib = res[1];

    // Q1: add and tid
    struct { int64_t a, b, out; } add = {40, 2, 0};
    st = call(ADD, &add);
    printf("Q1 add(40,2): status %#lx out %lld\n", (unsigned long)st, (long long)add.out);
    struct { int32_t tid, pid; } t = {0, 0};
    st = call(TID, &t);
    printf("Q1 tid: status %#lx linux tid %d pid %d; Windows GetCurrentThreadId %lu GetCurrentProcessId %lu\n",
           (unsigned long)st, t.tid, t.pid, GetCurrentThreadId(), GetCurrentProcessId());
    DWORD pe_tid_id[3];
    for (int i = 0; i < 3; i++) {
        struct { int32_t tid, pid; } tt;
        call(TID, &tt);
        (void)pe_tid_id; (void)tt;
    }

    // Q2a: native worker thread alongside PE threads
    static struct worker w;
    struct wargs wa = {&w};
    st = call(WORKER_START, &wa);
    printf("Q2a worker_start: status %#lx\n", (unsigned long)st);
    while (!w.started) Sleep(1);
    printf("Q2a worker: linux tid %d pid %d (caller tid %d)\n", w.tid, w.pid, t.tid);
    if (leak) { printf("leaving the worker running and exiting\n"); fflush(stdout); return 0; }
    HANDLE th[3];
    for (int i = 0; i < 3; i++) th[i] = CreateThread(NULL, 0, pe_thread, (LPVOID)(intptr_t)i, 0, NULL);
    for (int s = 0; s < 5; s++) {
        Sleep(400);
        printf("Q2a t=%.1fs worker counter %llu, PE threads iters %lld %lld %lld\n", (s + 1) * 0.4,
               (unsigned long long)w.counter, (long long)pe_iters[0], (long long)pe_iters[1], (long long)pe_iters[2]);
    }
    pe_stop = 1;
    WaitForMultipleObjects(3, th, TRUE, 5000);
    w.stop = 1;
    call(WORKER_JOIN, &wa);
    uint64_t x = 0x9e3779b97f4a7c15ull, sum = 0;
    // The worker's checksum can only be compared if we know how many rounds it did.
    for (uint64_t n = 0; n < w.counter; n++)
        for (int i = 0; i < (1 << 16); i++) { x ^= x << 13; x ^= x >> 7; x ^= x << 17; sum += x; }
    printf("Q2a worker joined, rounds %llu, result matches PE recomputation: %s\n", (unsigned long long)w.counter,
           sum == w.result ? "yes" : "NO");

    // Q2b: one unix call round trip, 1M calls
    for (int rep = 0; rep < 3; rep++) {
        double t0 = now_ns();
        for (int i = 0; i < 1000000; i++) call(NOOP, NULL);
        double t1 = now_ns();
        printf("Q2b noop unix call, 1,000,000 calls (rep %d): %.1f ns per call\n", rep, (t1 - t0) / 1e6);
    }
    {
        double t0 = now_ns();
        for (int i = 0; i < 1000000; i++) { add.a = i; call(ADD, &add); }
        printf("Q2b add unix call, 1,000,000 calls: %.1f ns per call\n", (now_ns() - t0) / 1e6);
    }
    // for scale: a trivial Windows call
    {
        double t0 = now_ns();
        for (int i = 0; i < 1000000; i++) GetCurrentThreadId();
        printf("Q2b (scale) GetCurrentThreadId, 1,000,000 calls: %.1f ns per call\n", (now_ns() - t0) / 1e6);
    }

    // Q2c: ring hand-off, consumer spinning
    struct wargs ra = {&ring};
    ring.spin_limit = 0x7fffffff;
    call(RING_START, &ra);
    while (!ring.tid) Sleep(1);
    printf("Q2c ring consumer thread: linux tid %d\n", ring.tid);
    for (int rep = 0; rep < 3; rep++) {
        uint64_t c0 = ring.consumed;
        double t0 = now_ns();
        for (uint64_t i = 1; i <= 1000000; i++) push(i);
        double t1 = now_ns();
        while (ring.consumed - c0 < 1000000) YieldProcessor();
        double t2 = now_ns();
        printf("Q2c ring push (consumer spinning), 1,000,000 records of 64 B (rep %d): producer %.1f ns/record, "
               "until all consumed %.1f ns/record\n", rep, (t1 - t0) / 1e6, (t2 - t0) / 1e6);
    }
    for (int rep = 0; rep < 3; rep++) {
        uint64_t c0 = ring.consumed;
        double t0 = now_ns();
        for (uint64_t i = 1; i <= 1000000; i++) push_cached(i);
        double t1 = now_ns();
        while (ring.consumed - c0 < 1000000) YieldProcessor();
        double t2 = now_ns();
        printf("Q2c ring push with cached tail (rep %d): producer %.1f ns/record, until all consumed %.1f ns/record\n",
               rep, (t1 - t0) / 1e6, (t2 - t0) / 1e6);
    }
    // ping-pong latency, consumer spinning
    {
        const int N = 200000;
        double t0 = now_ns();
        for (uint64_t i = 1; i <= N; i++) { push(1000000000ull + i); while (ring.ack != 1000000000ull + i) YieldProcessor(); }
        printf("Q2c ping-pong (spinning consumer), %d round trips: %.1f ns per round trip\n", N, (now_ns() - t0) / N);
    }
    // Q2d: consumer that sleeps; wake through a unix call
    ring.spin_limit = 2000;
    Sleep(50);
    printf("Q2d consumer slept %llu times so far\n", (unsigned long long)ring.sleeps);
    {
        const int N = 2000;
        double total = 0, wake_total = 0, max = 0;
        for (uint64_t i = 1; i <= N; i++) {
            Sleep(2); // let the consumer fall asleep
            double t0 = now_ns();
            push(2000000000ull + i);
            double tw = now_ns();
            maybe_wake();
            wake_total += now_ns() - tw;
            while (ring.ack != 2000000000ull + i) YieldProcessor();
            double d = now_ns() - t0;
            total += d; if (d > max) max = d;
        }
        printf("Q2d sleeping consumer, %d pushes after 2 ms idle: push->ack %.0f ns mean, %.0f ns max; "
               "wake path (fence+check+unix futex wake) %.0f ns mean; consumer sleeps total %llu\n",
               N, total / N, max, wake_total / N, (unsigned long long)ring.sleeps);
    }
    call(RING_JOIN, &ra);
    printf("ring: consumed %llu, checksum nonzero %d\ndone\n", (unsigned long long)ring.consumed, ring.checksum != 0);
    return 0;
}
