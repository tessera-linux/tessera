// Experiment: the title's pool is about 10 GiB (about 168,000 pages of 64 KiB). Does it hold?
// Allocate driver memory of one class (D or E) at scale, export as dma-buf, map every 64 KiB page in a
// shuffled order with mmap, and time the primitives the title uses.
// Build: ./build.sh     Run: pool_scale <D|E> <total MiB>
#define _GNU_SOURCE
#include <errno.h>
#include <glob.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <time.h>
#include <unistd.h>
#include <vulkan/vulkan.h>

#define STEP (64u << 10)
#define CHECK(x) do { VkResult r_ = (x); if (r_ != VK_SUCCESS) { fprintf(stderr, "%s:%d %s = %d\n", __FILE__, __LINE__, #x, (int)r_); exit(1);} } while (0)

static VkInstance inst; static VkPhysicalDevice phys; static VkDevice dev; static VkQueue queue; static uint32_t qfam;
static VkCommandPool cpool; static VkCommandBuffer cmd; static VkFence fence;
static VkPhysicalDeviceMemoryProperties mprops;
static PFN_vkGetMemoryFdKHR pGetFd;
static int have_budget;

static double now_s(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec * 1e-9; }
static double kernel_s(void) { struct rusage u; getrusage(RUSAGE_SELF, &u); return u.ru_stime.tv_sec + u.ru_stime.tv_usec * 1e-6; }
static uint32_t pick_type(uint32_t bits, VkMemoryPropertyFlags want, VkMemoryPropertyFlags not) {
    for (uint32_t i = 0; i < mprops.memoryTypeCount; i++) {
        VkMemoryPropertyFlags f = mprops.memoryTypes[i].propertyFlags;
        if ((bits & (1u << i)) && (f & want) == want && !(f & not)) return i;
    }
    return UINT32_MAX;
}
static long long readll(const char *path) {
    glob_t g; long long v = -1;
    if (glob(path, 0, NULL, &g) == 0) { FILE *f = fopen(g.gl_pathv[0], "r"); if (f) { if (fscanf(f, "%lld", &v) != 1) v = -1; fclose(f); } }
    globfree(&g); return v;
}
static long long meminfo_kb(const char *key) {
    FILE *f = fopen("/proc/meminfo", "r"); char line[256]; long long v = -1; size_t kl = strlen(key);
    while (f && fgets(line, sizeof line, f)) if (!strncmp(line, key, kl)) { sscanf(line + kl, " %lld", &v); break; }
    if (f) fclose(f); return v;
}
static long long status_kb(const char *key) {
    FILE *f = fopen("/proc/self/status", "r"); char line[256]; long long v = -1; size_t kl = strlen(key);
    while (f && fgets(line, sizeof line, f)) if (!strncmp(line, key, kl)) { sscanf(line + kl, " %lld", &v); break; }
    if (f) fclose(f); return v;
}
static long maps_count(void) { FILE *f = fopen("/proc/self/maps", "r"); long n = 0; int c; while (f && (c = fgetc(f)) != EOF) n += c == '\n'; if (f) fclose(f); return n; }
static void sys_state(const char *tag) {
    printf("  [%s] MemAvailable %lld MiB, MemFree %lld MiB, vram_used %lld MiB | process: VmRSS %lld MiB, RssShmem %lld MiB, VmPTE %lld KiB, VmSize %lld MiB, maps lines %ld\n", tag,
           meminfo_kb("MemAvailable:") >> 10, meminfo_kb("MemFree:") >> 10, readll("/sys/class/drm/card*/device/mem_info_vram_used") >> 20,
           status_kb("VmRSS:") >> 10, status_kb("RssShmem:") >> 10, status_kb("VmPTE:"), status_kb("VmSize:") >> 10, maps_count());
}

static void init(void) {
    VkApplicationInfo app = {VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion = VK_API_VERSION_1_3};
    VkInstanceCreateInfo ici = {VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app};
    CHECK(vkCreateInstance(&ici, NULL, &inst));
    uint32_t n = 1; vkEnumeratePhysicalDevices(inst, &n, &phys);
    VkPhysicalDeviceVulkan11Properties p11 = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_PROPERTIES};
    VkPhysicalDeviceMaintenance4Properties m4 = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MAINTENANCE_4_PROPERTIES, .pNext = &p11};
    VkPhysicalDeviceProperties2 p2 = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &m4};
    vkGetPhysicalDeviceProperties2(phys, &p2);
    printf("device: %s; maxMemoryAllocationSize = %#llx (%llu bytes), maxBufferSize = %#llx, maxMemoryAllocationCount = %u\n", p2.properties.deviceName,
           (unsigned long long)p11.maxMemoryAllocationSize, (unsigned long long)p11.maxMemoryAllocationSize, (unsigned long long)m4.maxBufferSize,
           p2.properties.limits.maxMemoryAllocationCount);
    vkGetPhysicalDeviceMemoryProperties(phys, &mprops);
    uint32_t en = 0; vkEnumerateDeviceExtensionProperties(phys, NULL, &en, NULL);
    VkExtensionProperties *ep = malloc(en * sizeof *ep); vkEnumerateDeviceExtensionProperties(phys, NULL, &en, ep);
    for (uint32_t i = 0; i < en; i++) if (!strcmp(ep[i].extensionName, VK_EXT_MEMORY_BUDGET_EXTENSION_NAME)) have_budget = 1;
    VkQueueFamilyProperties q[16]; uint32_t qn = 16; vkGetPhysicalDeviceQueueFamilyProperties(phys, &qn, q);
    for (qfam = 0; qfam < qn && !(q[qfam].queueFlags & VK_QUEUE_GRAPHICS_BIT); qfam++) {}
    const char *ext[3] = {VK_KHR_EXTERNAL_MEMORY_FD_EXTENSION_NAME, VK_EXT_EXTERNAL_MEMORY_DMA_BUF_EXTENSION_NAME, VK_EXT_MEMORY_BUDGET_EXTENSION_NAME};
    float prio = 1;
    VkDeviceQueueCreateInfo qci = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueFamilyIndex = qfam, .queueCount = 1, .pQueuePriorities = &prio};
    VkDeviceCreateInfo dci = {VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .queueCreateInfoCount = 1, .pQueueCreateInfos = &qci,
                              .enabledExtensionCount = have_budget ? 3 : 2, .ppEnabledExtensionNames = ext};
    CHECK(vkCreateDevice(phys, &dci, NULL, &dev));
    vkGetDeviceQueue(dev, qfam, 0, &queue);
    VkCommandPoolCreateInfo pci = {VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT, .queueFamilyIndex = qfam};
    CHECK(vkCreateCommandPool(dev, &pci, NULL, &cpool));
    VkCommandBufferAllocateInfo cai = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, .commandPool = cpool, .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1};
    CHECK(vkAllocateCommandBuffers(dev, &cai, &cmd));
    VkFenceCreateInfo fci = {VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    CHECK(vkCreateFence(dev, &fci, NULL, &fence));
    pGetFd = (PFN_vkGetMemoryFdKHR)vkGetDeviceProcAddr(dev, "vkGetMemoryFdKHR");
}

static void budget(const char *tag) {
    if (!have_budget) { printf("  [%s] VK_EXT_memory_budget: not available\n", tag); return; }
    VkPhysicalDeviceMemoryBudgetPropertiesEXT b = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT};
    VkPhysicalDeviceMemoryProperties2 m = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2, .pNext = &b};
    vkGetPhysicalDeviceMemoryProperties2(phys, &m);
    for (uint32_t i = 0; i < m.memoryProperties.memoryHeapCount; i++)
        printf("  [%s] heap %u (%s): size %llu MiB, budget %llu MiB, usage %llu MiB\n", tag, i, (m.memoryProperties.memoryHeaps[i].flags & VK_MEMORY_HEAP_DEVICE_LOCAL_BIT) ? "device-local" : "system",
               (unsigned long long)(m.memoryProperties.memoryHeaps[i].size >> 20), (unsigned long long)(b.heapBudget[i] >> 20), (unsigned long long)(b.heapUsage[i] >> 20));
}

typedef struct { VkDeviceMemory mem; VkDeviceSize size; int fd; size_t pages; } Chunk;
static VkResult alloc_export(VkDeviceSize size, uint32_t type, Chunk *c) {
    VkExportMemoryAllocateInfo exp = {VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO, .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
    VkMemoryAllocateInfo mai = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .pNext = &exp, .allocationSize = size, .memoryTypeIndex = type};
    c->size = size; c->pages = size / STEP; c->fd = -1;
    return vkAllocateMemory(dev, &mai, NULL, &c->mem);
}
static VkResult export_fd(Chunk *c) {
    VkMemoryGetFdInfoKHR gi = {VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR, .memory = c->mem, .handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
    return pGetFd(dev, &gi, &c->fd);
}

static void begin(void) { VkCommandBufferBeginInfo bi = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}; CHECK(vkBeginCommandBuffer(cmd, &bi)); }
static void end_wait(void) {
    CHECK(vkEndCommandBuffer(cmd));
    VkSubmitInfo si = {VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cmd};
    CHECK(vkQueueSubmit(queue, 1, &si, fence));
    CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, UINT64_MAX));
    CHECK(vkResetFences(dev, 1, &fence));
}
static void copy_wait(VkBuffer from, VkBuffer to, VkDeviceSize s, VkDeviceSize d, VkDeviceSize n) { begin(); VkBufferCopy c = {s, d, n}; vkCmdCopyBuffer(cmd, from, to, 1, &c); end_wait(); }

static int cmpd(const void *a, const void *b) { double x = *(double *)a, y = *(double *)b; return (x > y) - (x < y); }
static void stats(const char *what, double *v, size_t n) { // v in seconds; prints us
    double sum = 0; for (size_t i = 0; i < n; i++) sum += v[i];
    qsort(v, n, sizeof *v, cmpd);
    printf("%s mean %.2f p50 %.2f p99 %.2f max %.1f us (n=%zu)", what, sum / n * 1e6, v[n / 2] * 1e6, v[n * 99 / 100] * 1e6, v[n - 1] * 1e6, n);
}

static uint8_t *area; static size_t N; static int *page_fd; static off_t *page_off; static uint32_t *perm; // area page i -> fd/offset
static uint64_t rng = 0x9e3779b97f4a7c15ull;
static uint64_t rnd(void) { rng = rng * 6364136223846793005ull + 1442695040888963407ull; return rng >> 17; }
static inline void *map_page(size_t slot, size_t g) { return mmap(area + slot * STEP, STEP, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, page_fd[g], page_off[g]); }

static atomic_int churn_stop; static atomic_long churn_ops; static size_t churn_lo, churn_hi;
static void *churn(void *arg) {
    (void)arg; uint64_t s = 12345;
    while (!atomic_load(&churn_stop)) {
        s = s * 6364136223846793005ull + 1442695040888963407ull;
        size_t i = churn_lo + (s >> 17) % (churn_hi - churn_lo);
        munmap(area + i * STEP, STEP);
        if (map_page(i, perm[i]) == MAP_FAILED) { fprintf(stderr, "churn mmap failed\n"); break; }
        atomic_fetch_add(&churn_ops, 1);
    }
    return NULL;
}

int main(int argc, char **argv) {
    if (argc < 3) { fprintf(stderr, "usage: pool_scale <D|E> <total MiB>\n"); return 2; }
    int isD = argv[1][0] == 'D';
    size_t total = (size_t)atol(argv[2]) << 20;
    N = total / STEP;
    printf("class %s, total %zu MiB = %zu pages\n", isD ? "D (device-local + host-visible)" : "E (host-visible + cached, not device-local)", total >> 20, N);
    printf("max_map_count: %lld\n", readll("/proc/sys/vm/max_map_count"));
    init();
    sys_state("start"); budget("start");
    // safety limits
    long long avail = meminfo_kb("MemAvailable:") << 10, vram_used = readll("/sys/class/drm/card*/device/mem_info_vram_used");
    long long gib = 1ll << 30;
    if (!isD && (long long)total + 4 * gib > avail) { printf("REFUSED: total + 4 GiB exceeds MemAvailable\n"); return 3; }
    if (isD && (long long)total + vram_used > 12 * gib) { printf("REFUSED: total + vram_used exceeds 12 GiB\n"); return 3; }
    if (isD && (long long)total + 4 * gib > avail) { /* D memory is video memory, but keep the host headroom anyway */ printf("note: MemAvailable is below total + 4 GiB (D uses video memory)\n"); }

    // a) allocation at scale. Find a memory type usable by a buffer.
    VkBufferCreateInfo tb = {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = STEP, .usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT};
    VkBuffer tmp; CHECK(vkCreateBuffer(dev, &tb, NULL, &tmp)); VkMemoryRequirements tr; vkGetBufferMemoryRequirements(dev, tmp, &tr); vkDestroyBuffer(dev, tmp, NULL);
    uint32_t type = isD ? pick_type(tr.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT | VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, 0)
                        : pick_type(tr.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_CACHED_BIT, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    printf("\na) memory type %u\n", type);
    Chunk chunks[8]; int nchunks = 0;
    Chunk one; VkResult r = alloc_export(total, type, &one);
    printf("  one allocation of %zu MiB: vkAllocateMemory = %d\n", total >> 20, (int)r);
    if (r == VK_SUCCESS) { chunks[nchunks++] = one; }
    else {
        VkDeviceSize cand[] = {0xfffffffcull, 0x100000000ull - 0x10000, 0x100000000ull, 2ull << 30, 1ull << 30};
        VkDeviceSize best = 0;
        for (size_t i = 0; i < sizeof cand / sizeof *cand; i++) {
            Chunk t; VkResult rr = alloc_export(cand[i], type, &t);
            printf("  one allocation of %llu bytes (%.4f GiB): vkAllocateMemory = %d\n", (unsigned long long)cand[i], cand[i] / 1073741824.0, (int)rr);
            if (rr == VK_SUCCESS) { vkFreeMemory(dev, t.mem, NULL); if (!best) best = cand[i]; }
        }
        // chunks of the largest 64 KiB multiple that worked
        VkDeviceSize csz = best & ~(VkDeviceSize)(STEP - 1);
        printf("  largest single allocation that worked: %llu bytes; building the pool from chunks of %llu bytes\n", (unsigned long long)best, (unsigned long long)csz);
        size_t left = total;
        while (left) {
            VkDeviceSize s = left < csz ? left : csz;
            r = alloc_export(s, type, &chunks[nchunks]);
            printf("  chunk %d: %llu bytes: vkAllocateMemory = %d\n", nchunks, (unsigned long long)s, (int)r);
            if (r != VK_SUCCESS) { printf("STOP: allocation refused\n"); return 4; }
            nchunks++; left -= s;
        }
    }
    sys_state("allocated"); budget("allocated");
    // export + whole mapping
    for (int c = 0; c < nchunks; c++) {
        r = export_fd(&chunks[c]);
        printf("  chunk %d export as dma-buf: vkGetMemoryFdKHR = %d, fd %d\n", c, (int)r, chunks[c].fd);
        if (r != VK_SUCCESS) return 4;
        void *w = mmap(NULL, chunks[c].size, PROT_READ | PROT_WRITE, MAP_SHARED, chunks[c].fd, 0);
        printf("    mmap of the whole chunk (%llu bytes): %s\n", (unsigned long long)chunks[c].size, w == MAP_FAILED ? strerror(errno) : "ok");
        if (w != MAP_FAILED) { ((volatile uint8_t *)w)[chunks[c].size - 1] = 1; ((volatile uint8_t *)w)[0] = 1; munmap(w, chunks[c].size); }
    }
    // page table of the pool: global page g -> fd, offset
    size_t G = 0; for (int c = 0; c < nchunks; c++) G += chunks[c].pages;
    page_fd = malloc(G * sizeof *page_fd); page_off = malloc(G * sizeof *page_off);
    { size_t g = 0; for (int c = 0; c < nchunks; c++) for (size_t p = 0; p < chunks[c].pages; p++, g++) { page_fd[g] = chunks[c].fd; page_off[g] = (off_t)p * STEP; } }
    perm = malloc(G * sizeof *perm); for (size_t i = 0; i < G; i++) perm[i] = (uint32_t)i;
    for (size_t i = G - 1; i > 0; i--) { size_t j = rnd() % (i + 1); uint32_t t = perm[i]; perm[i] = perm[j]; perm[j] = t; }
    N = G;

    // buffers for the submission test
    VkExternalMemoryBufferCreateInfo xb = {VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_BUFFER_CREATE_INFO, .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
    VkBufferCreateInfo bci = {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .pNext = &xb, .size = chunks[0].size, .usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT};
    VkBuffer pbuf; CHECK(vkCreateBuffer(dev, &bci, NULL, &pbuf)); CHECK(vkBindBufferMemory(dev, pbuf, chunks[0].mem, 0));
    VkBufferCreateInfo dci = {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = 256u << 20, .usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT};
    VkBuffer dbuf; CHECK(vkCreateBuffer(dev, &dci, NULL, &dbuf));
    VkMemoryRequirements dr; vkGetBufferMemoryRequirements(dev, dbuf, &dr);
    VkMemoryAllocateInfo dai = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .allocationSize = dr.size, .memoryTypeIndex = pick_type(dr.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)};
    if (dai.memoryTypeIndex == UINT32_MAX) dai.memoryTypeIndex = pick_type(dr.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, 0);
    VkDeviceMemory dmem; CHECK(vkAllocateMemory(dev, &dai, NULL, &dmem)); CHECK(vkBindBufferMemory(dev, dbuf, dmem, 0));
    printf("  submit test buffers: pool chunk 0 as a %llu-byte transfer buffer, 256 MiB device-local target (type %u)\n", (unsigned long long)chunks[0].size, dai.memoryTypeIndex);

    // c control: submission cost before any piece is mapped
    printf("\nc0) a submission copying 64 KiB out of the pool buffer, NO pieces mapped yet (us each, 3 runs of 2000): ");
    for (int rep = 0; rep < 3; rep++) { double t0 = now_s(); for (int i = 0; i < 2000; i++) copy_wait(pbuf, dbuf, (VkDeviceSize)(i % 64) * STEP, 0, STEP); printf("%.1f ", (now_s() - t0) * 1e6 / 2000); }
    printf("\n");

    // b) map every page, shuffled
    size_t extra = 4096;
    area = mmap(NULL, (N + extra) * (size_t)STEP, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    if (area == MAP_FAILED) { printf("reserve failed\n"); return 4; }
    printf("\nb) map all %zu pages of 64 KiB, shuffled\n", N);
    sys_state("before mapping");
    for (int rep = 0; rep < 3; rep++) {
        if (rep) mmap(area, N * (size_t)STEP, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED | MAP_NORESERVE, -1, 0); // drop all pieces
        size_t failed = 0; double t0 = now_s(), k0 = kernel_s();
        for (size_t i = 0; i < N; i++) if (map_page(i, perm[i]) == MAP_FAILED) { if (!failed) printf("  first failure at piece %zu: %s\n", i, strerror(errno)); failed++; }
        double dt = now_s() - t0, dk = kernel_s() - k0;
        printf("  round %d: %zu mmaps, %zu failed: total %.3f s, %.2f us each, kernel time %.3f s (%.2f us each)\n", rep + 1, N, failed, dt, dt * 1e6 / N, dk, dk * 1e6 / N);
        if (rep == 0) sys_state("after mapping, untouched");
        if (failed) { printf("STOP: mapping failures\n"); return 5; }
    }
    sys_state("after round 3");
    { double t0 = now_s(), k0 = kernel_s(); for (size_t i = 0; i < N; i++) *(volatile uint64_t *)(area + i * STEP) = i; double dt = now_s() - t0;
      printf("  first touch of one word per 64 KiB piece: %.3f s, %.2f us each, kernel %.3f s\n", dt, dt * 1e6 / N, kernel_s() - k0); }
    sys_state("after touching one word per piece");
    { double t0 = now_s(), k0 = kernel_s(); for (size_t i = 0; i < N; i++) for (size_t o = 0; o < STEP; o += 4096) *(volatile uint64_t *)(area + i * STEP + o) = i; double dt = now_s() - t0;
      printf("  then one 8-byte write to every 4 KiB page of every piece (%zu MiB spanned): %.3f s, kernel %.3f s\n", total >> 20, dt, kernel_s() - k0); }
    sys_state("after touching every 4 KiB");

    // c) with everything mapped
    printf("\nc) with all %zu pieces mapped and touched\n", N);
    printf("  a submission copying 64 KiB out of the pool buffer (us each, 3 runs of 2000): ");
    for (int rep = 0; rep < 3; rep++) { double t0 = now_s(); for (int i = 0; i < 2000; i++) copy_wait(pbuf, dbuf, (VkDeviceSize)(i % 64) * STEP, 0, STEP); printf("%.1f ", (now_s() - t0) * 1e6 / 2000); }
    printf("\n");
    static double lat[20000];
    // one more mmap
    for (int rep = 0; rep < 3; rep++) {
        for (int i = 0; i < 1000; i++) { size_t slot = N + rep * 1000 + i, g = rnd() % G; double t0 = now_s(); void *p = map_page(slot, g); lat[i] = now_s() - t0; if (p == MAP_FAILED) { printf("extra mmap failed\n"); return 5; } }
        printf("  one more mmap (extra slot, random piece): "); stats("", lat, 1000); printf("\n");
    }
    // munmap + remap random piece (first touch included), lower half
    size_t half = N / 2;
    for (int rep = 0; rep < 3; rep++) {
        static double lu[10000], lm[10000], lt[10000]; 
        for (int i = 0; i < 10000; i++) {
            size_t p = rnd() % half; double t0 = now_s(); munmap(area + p * STEP, STEP); double t1 = now_s(); map_page(p, perm[p]); double t2 = now_s();
            *(volatile uint64_t *)(area + p * STEP) = 1; double t3 = now_s(); lu[i] = t1 - t0; lm[i] = t2 - t1; lt[i] = t3 - t2;
        }
        printf("  10,000 random pieces, rep %d: ", rep + 1); stats("munmap", lu, 10000); printf("; "); stats("remap mmap", lm, 10000); printf("; "); stats("first touch after remap", lt, 10000); printf("\n");
    }
    // bursts of 4000: unmap 4000 distinct pieces, then remap them
    for (int rep = 0; rep < 3; rep++) {
        size_t start = rnd() % (half - 4000); size_t idx[4000]; for (int i = 0; i < 4000; i++) idx[i] = start + i;
        for (int i = 3999; i > 0; i--) { size_t j = rnd() % (i + 1), t = idx[i]; idx[i] = idx[j]; idx[j] = t; }
        double t0 = now_s(); for (int i = 0; i < 4000; i++) munmap(area + idx[i] * STEP, STEP); double t1 = now_s();
        for (int i = 0; i < 4000; i++) map_page(idx[i], perm[idx[i]]); double t2 = now_s();
        printf("  burst of 4000 (rep %d): munmap %.1f ms total (%.2f us each), remap %.1f ms total (%.2f us each)\n", rep + 1, (t1 - t0) * 1e3, (t1 - t0) * 1e6 / 4000, (t2 - t1) * 1e3, (t2 - t1) * 1e6 / 4000);
    }
    // mprotect, alone and with churn on the other half
    for (int churning = 0; churning < 2; churning++) {
        pthread_t th; churn_lo = half; churn_hi = N; atomic_store(&churn_stop, 0); atomic_store(&churn_ops, 0);
        if (churning) { pthread_create(&th, NULL, churn, NULL); usleep(100000); }
        for (int rep = 0; rep < 3; rep++) {
            long ops0 = atomic_load(&churn_ops); double tt0 = now_s();
            for (int i = 0; i < 10000; i++) {
                size_t p = rnd() % half; double t0 = now_s();
                if (mprotect(area + p * STEP, STEP, PROT_READ)) { perror("mprotect"); return 5; }
                double t1 = now_s();
                if (mprotect(area + p * STEP, STEP, PROT_READ | PROT_WRITE)) { perror("mprotect"); return 5; }
                double t2 = now_s(); lat[i] = t1 - t0; lat[10000 + i] = t2 - t1;
            }
            double span = now_s() - tt0; long ops = atomic_load(&churn_ops) - ops0;
            printf("  mprotect, 10,000 pieces each way, %s, rep %d: ", churning ? "with a thread doing munmap+mmap churn on the other half" : "alone", rep + 1);
            stats("to read-only", lat, 10000); printf("; "); stats("back to rw", lat + 10000, 10000);
            if (churning) printf("; churn thread did %ld munmap+mmap pairs in %.2f s (%.0f pairs/s)", ops, span, ops / span);
            printf("\n");
        }
        if (churning) { atomic_store(&churn_stop, 1); pthread_join(th, NULL); }
    }
    sys_state("end of tests");

    // e) free everything
    printf("\ne) free everything\n");
    munmap(area, (N + extra) * (size_t)STEP);
    for (int c = 0; c < nchunks; c++) close(chunks[c].fd);
    vkDestroyBuffer(dev, pbuf, NULL); vkDestroyBuffer(dev, dbuf, NULL); vkFreeMemory(dev, dmem, NULL);
    for (int c = 0; c < nchunks; c++) vkFreeMemory(dev, chunks[c].mem, NULL);
    usleep(1000000);
    sys_state("after free"); budget("after free");
    return 0;
}
