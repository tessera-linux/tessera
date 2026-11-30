// Standalone test, the other direction from udmabuf_test.c: memory the GPU DRIVER allocates, exported
// as a dma-buf and mapped into the process in 64 KiB pieces wherever we like (the console's "physical
// pages" mapped at title addresses, some of them twice).
//
// Two kinds of driver memory:
//   D  device-local and host-visible (video memory the CPU can map, write-combined)
//   E  host-visible and cached, not device-local (system memory the GPU reads over the bus)
// For each, one buffer of BIG bytes:
//   1) export: vkGetMemoryFdKHR(dma-buf), then mmap of the fd;
//   2) pieces: PIECES mappings of 64 KiB each at fixed addresses, in a shuffled order of file offsets,
//      plus a second mapping of piece 0's pages; time per mmap and per first touch;
//   3) coherency: CPU writes through the pieces -> GPU copies the buffer -> bytes arrive in buffer
//      order; GPU writes the buffer -> the CPU sees it through the second mapping;
//   4) CPU bandwidth through the mapping: sequential write, sequential read, small scattered writes;
//   5) GPU bandwidth: buffer -> device-local buffer and back;
//   6) per-submission cost of a 64 KiB copy out of the buffer (as udmabuf_test's column).
// Build: gcc -O2 -o dmabuf_export_test dmabuf_export_test.c -lvulkan
// Run:   ./dmabuf_export_test [BIG in MiB, default 1024]
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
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
#define SUBMITS 2000

#define CHECK(x)                                                                 \
    do {                                                                         \
        VkResult r_ = (x);                                                       \
        if (r_ != VK_SUCCESS) {                                                  \
            fprintf(stderr, "%s:%d %s = %d\n", __FILE__, __LINE__, #x, (int)r_); \
            exit(1);                                                             \
        }                                                                        \
    } while (0)

static VkInstance inst;
static VkPhysicalDevice phys;
static VkDevice dev;
static VkQueue queue;
static uint32_t qfam;
static VkCommandPool pool;
static VkCommandBuffer cmd;
static VkFence fence;
static VkPhysicalDeviceMemoryProperties mprops;

static double now_s(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec * 1e-9;
}

static double kernel_s(void) {
    struct rusage u;
    getrusage(RUSAGE_SELF, &u);
    return u.ru_stime.tv_sec + u.ru_stime.tv_usec * 1e-6;
}

// The first memory type in `bits` that has all of `want` and none of `not`.
static uint32_t pick_type(uint32_t bits, VkMemoryPropertyFlags want, VkMemoryPropertyFlags not) {
    for (uint32_t i = 0; i < mprops.memoryTypeCount; i++) {
        VkMemoryPropertyFlags f = mprops.memoryTypes[i].propertyFlags;
        if ((bits & (1u << i)) && (f & want) == want && !(f & not)) return i;
    }
    return UINT32_MAX;
}

static void init(void) {
    VkApplicationInfo app = {VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion = VK_API_VERSION_1_2};
    VkInstanceCreateInfo ici = {VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app};
    CHECK(vkCreateInstance(&ici, NULL, &inst));
    uint32_t n = 1;
    vkEnumeratePhysicalDevices(inst, &n, &phys);
    VkPhysicalDeviceProperties p;
    vkGetPhysicalDeviceProperties(phys, &p);
    printf("device: %s\n", p.deviceName);
    vkGetPhysicalDeviceMemoryProperties(phys, &mprops);
    for (uint32_t i = 0; i < mprops.memoryTypeCount; i++)
        printf("  memory type %u: flags %#x, heap %u (%llu MiB)\n", i, mprops.memoryTypes[i].propertyFlags,
               mprops.memoryTypes[i].heapIndex,
               (unsigned long long)(mprops.memoryHeaps[mprops.memoryTypes[i].heapIndex].size >> 20));
    VkQueueFamilyProperties q[16];
    uint32_t qn = 16;
    vkGetPhysicalDeviceQueueFamilyProperties(phys, &qn, q);
    for (qfam = 0; qfam < qn && !(q[qfam].queueFlags & VK_QUEUE_GRAPHICS_BIT); qfam++) {}
    const char *ext[] = {VK_KHR_EXTERNAL_MEMORY_FD_EXTENSION_NAME, VK_EXT_EXTERNAL_MEMORY_DMA_BUF_EXTENSION_NAME};
    float prio = 1;
    VkDeviceQueueCreateInfo qci = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueFamilyIndex = qfam,
                                   .queueCount = 1, .pQueuePriorities = &prio};
    VkDeviceCreateInfo dci = {VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .queueCreateInfoCount = 1,
                              .pQueueCreateInfos = &qci, .enabledExtensionCount = 2,
                              .ppEnabledExtensionNames = ext};
    CHECK(vkCreateDevice(phys, &dci, NULL, &dev));
    vkGetDeviceQueue(dev, qfam, 0, &queue);
    VkCommandPoolCreateInfo pci = {VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
                                   .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT, .queueFamilyIndex = qfam};
    CHECK(vkCreateCommandPool(dev, &pci, NULL, &pool));
    VkCommandBufferAllocateInfo cai = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, .commandPool = pool,
                                       .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1};
    CHECK(vkAllocateCommandBuffers(dev, &cai, &cmd));
    VkFenceCreateInfo fci = {VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    CHECK(vkCreateFence(dev, &fci, NULL, &fence));
}

typedef struct {
    VkBuffer buf;
    VkDeviceMemory mem;
    uint32_t type;
} Mem;

// A buffer of `size` bytes on memory with `want` and without `not`; exported as a dma-buf if `fd`.
static int make(VkDeviceSize size, VkMemoryPropertyFlags want, VkMemoryPropertyFlags not, int *fd, Mem *m) {
    VkExternalMemoryBufferCreateInfo ext = {VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_BUFFER_CREATE_INFO,
                                            .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
    VkBufferCreateInfo bci = {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .pNext = fd ? &ext : NULL, .size = size,
                              .usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT |
                                       VK_BUFFER_USAGE_VERTEX_BUFFER_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT};
    CHECK(vkCreateBuffer(dev, &bci, NULL, &m->buf));
    VkMemoryRequirements req;
    vkGetBufferMemoryRequirements(dev, m->buf, &req);
    m->type = pick_type(req.memoryTypeBits, want, not);
    if (m->type == UINT32_MAX) return -1;
    VkExportMemoryAllocateInfo exp = {VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO,
                                      .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
    VkMemoryAllocateInfo mai = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .pNext = fd ? &exp : NULL,
                                .allocationSize = req.size, .memoryTypeIndex = m->type};
    VkResult r = vkAllocateMemory(dev, &mai, NULL, &m->mem);
    if (r != VK_SUCCESS) {
        fprintf(stderr, "  vkAllocateMemory(type %u, %llu MiB) = %d\n", m->type, (unsigned long long)(size >> 20), (int)r);
        return -1;
    }
    CHECK(vkBindBufferMemory(dev, m->buf, m->mem, 0));
    if (fd) {
        VkMemoryGetFdInfoKHR gi = {VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR, .memory = m->mem,
                                   .handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
        PFN_vkGetMemoryFdKHR get = (PFN_vkGetMemoryFdKHR)vkGetDeviceProcAddr(dev, "vkGetMemoryFdKHR");
        r = get(dev, &gi, fd);
        if (r != VK_SUCCESS) {
            fprintf(stderr, "  vkGetMemoryFdKHR = %d\n", (int)r);
            return -1;
        }
    }
    return 0;
}

static void copy_and_wait(VkBuffer from, VkBuffer to, VkDeviceSize src, VkDeviceSize dst, VkDeviceSize n) {
    VkCommandBufferBeginInfo bi = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    CHECK(vkBeginCommandBuffer(cmd, &bi));
    VkBufferCopy c = {src, dst, n};
    vkCmdCopyBuffer(cmd, from, to, 1, &c);
    CHECK(vkEndCommandBuffer(cmd));
    VkSubmitInfo si = {VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cmd};
    CHECK(vkQueueSubmit(queue, 1, &si, fence));
    CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, UINT64_MAX));
    CHECK(vkResetFences(dev, 1, &fence));
}

static void test(const char *name, VkMemoryPropertyFlags want, VkMemoryPropertyFlags not, size_t big, Mem *device,
                 Mem *back, uint8_t *back_map) {
    printf("\n%s\n", name);
    int fd = -1;
    Mem m;
    if (make(big, want, not, &fd, &m)) {
        printf("  NOT AVAILABLE (no such memory type, or the allocation or export failed)\n");
        return;
    }
    printf("  1) export: memory type %u (flags %#x), dma-buf fd %d\n", m.type, mprops.memoryTypes[m.type].propertyFlags, fd);
    uint8_t *whole = mmap(NULL, big, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (whole == MAP_FAILED) {
        printf("     mmap of the whole dma-buf FAILED: errno %d (%s)\n", errno, strerror(errno));
        return;
    }
    printf("     mmap of the whole dma-buf: ok\n");

    // 2) pieces at fixed addresses, in a shuffled order of offsets.
    size_t pieces = big / STEP;
    if (pieces > 16384) pieces = 16384;
    uint32_t *perm = malloc(pieces * sizeof *perm);
    for (size_t i = 0; i < pieces; i++) perm[i] = (uint32_t)i;
    uint64_t seed = 0x9e3779b97f4a7c15ull;
    for (size_t i = pieces - 1; i > 0; i--) {
        seed = seed * 6364136223846793005ull + 1442695040888963407ull;
        size_t j = (seed >> 33) % (i + 1);
        uint32_t t = perm[i];
        perm[i] = perm[j];
        perm[j] = t;
    }
    uint8_t *area = mmap(NULL, (pieces + 1) * (size_t)STEP, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    double t0 = now_s(), k0 = kernel_s();
    size_t failed = 0;
    for (size_t i = 0; i < pieces; i++)
        if (mmap(area + i * STEP, STEP, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, (off_t)perm[i] * STEP) ==
            MAP_FAILED)
            failed++;
    double map_us = (now_s() - t0) * 1e6 / pieces, mapk_us = (kernel_s() - k0) * 1e6 / pieces;
    uint8_t *twice = mmap(area + pieces * STEP, STEP, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd,
                          (off_t)perm[0] * STEP);
    printf("  2) %zu pieces of 64 KiB at fixed addresses, shuffled: %zu failed; %.2f us a mapping (kernel %.2f); "
           "second mapping of piece 0: %s\n",
           pieces, failed, map_us, mapk_us, twice == MAP_FAILED ? "FAILED" : "ok");
    if (failed || twice == MAP_FAILED) return;
    t0 = now_s();
    for (size_t i = 0; i < pieces; i++) memcpy(area + i * STEP, &i, sizeof i); // first touch + a tag at the start
    printf("     first touch of each piece: %.2f us\n", (now_s() - t0) * 1e6 / pieces);

    // 3) coherency. Piece i holds tag i at its start; in buffer order, offset perm[i]*STEP holds i.
    size_t span = pieces * (size_t)STEP;
    copy_and_wait(m.buf, back->buf, 0, 0, span);
    size_t wrong = 0;
    for (size_t i = 0; i < pieces; i++) {
        size_t got;
        memcpy(&got, back_map + (size_t)perm[i] * STEP, sizeof got);
        wrong += got != i;
    }
    printf("  3) CPU writes through the pieces, GPU reads the buffer: %zu of %zu pieces wrong\n", wrong, pieces);
    memset(back_map, 0xa5, STEP);
    copy_and_wait(back->buf, m.buf, 0, (VkDeviceSize)perm[0] * STEP, STEP);
    int seen = twice[0] == 0xa5 && twice[STEP - 1] == 0xa5 && area[0] == 0xa5;
    printf("     GPU writes piece 0's pages, CPU reads them through both mappings: %s\n", seen ? "yes" : "NO");

    // 4) CPU bandwidth through the mapping.
    size_t n = big < (256u << 20) ? big : (256u << 20);
    uint8_t *src = malloc(n);
    memset(src, 0x3c, n);
    t0 = now_s();
    memcpy(whole, src, n);
    double w = n / (now_s() - t0) / 1e9;
    t0 = now_s();
    size_t rn = n < (32u << 20) ? n : (32u << 20); // reads of write-combined memory can be very slow: fewer bytes
    memcpy(src, whole, rn);
    double r = rn / (now_s() - t0) / 1e9;
    t0 = now_s();
    uint64_t s = 1;
    const int smalls = 1000000;
    for (int i = 0; i < smalls; i++) {
        s = s * 6364136223846793005ull + 1442695040888963407ull;
        memcpy(whole + ((s >> 20) % (n - 64) & ~(size_t)63), src, 64);
    }
    double small_ns = (now_s() - t0) * 1e9 / smalls;
    printf("  4) CPU: sequential write %.2f GB/s, sequential read %.3f GB/s, a scattered 64-byte write %.0f ns\n", w, r,
           small_ns);

    // 5) GPU bandwidth.
    t0 = now_s();
    copy_and_wait(m.buf, device->buf, 0, 0, n);
    double to_card = n / (now_s() - t0) / 1e9;
    t0 = now_s();
    copy_and_wait(device->buf, m.buf, 0, 0, n);
    double from_card = n / (now_s() - t0) / 1e9;
    printf("  5) GPU: this memory -> device-local %.1f GB/s, device-local -> this memory %.1f GB/s (%zu MiB each)\n",
           to_card, from_card, n >> 20);

    // 6) per-submission cost with all the mappings alive.
    t0 = now_s();
    k0 = kernel_s();
    for (int i = 0; i < SUBMITS; i++) copy_and_wait(m.buf, device->buf, (VkDeviceSize)(i % 64) * STEP, 0, STEP);
    printf("  6) a submission copying 64 KiB out of it: %.1f us (kernel %.1f us)\n", (now_s() - t0) * 1e6 / SUBMITS,
           (kernel_s() - k0) * 1e6 / SUBMITS);
}

int main(int argc, char **argv) {
    size_t big = (size_t)(argc > 1 ? atoi(argv[1]) : 1024) << 20;
    init();
    printf("one buffer of %zu MiB per kind; max_map_count: ", big >> 20);
    fflush(stdout);
    if (system("cat /proc/sys/vm/max_map_count")) {}
    size_t span = big / STEP > 16384 ? 16384 * (size_t)STEP : big;
    Mem device, back;
    if (make(span > (256u << 20) ? span : (256u << 20), VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, 0, NULL, &device)) return 1;
    if (make(span, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_CACHED_BIT, 0, NULL, &back)) return 1;
    void *back_map;
    CHECK(vkMapMemory(dev, back.mem, 0, VK_WHOLE_SIZE, 0, &back_map));
    test("D  video memory the CPU can map (device-local + host-visible), exported",
         VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT | VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, 0, big, &device, &back, back_map);
    test("E  system memory of the driver (host-visible + cached, not device-local), exported",
         VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_CACHED_BIT, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
         big, &device, &back, back_map);
    return 0;
}
