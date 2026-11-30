// Experiment: can a SPARSE Vulkan buffer present the title's contiguous address range, with each 64 KiB
// page bound (vkQueueBindSparse) to a driver allocation at the page's pool offset, while the CPU maps the
// same pool offsets with mmap of the exported dma-buf?
// Build: ./build.sh     Run: sparse_mirror [D|E|both]
#define _GNU_SOURCE
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
#include <vulkan/vulkan.h>

static const uint32_t probe_spv[] =
#include SPV_INC
;

#define STEP (64u << 10)
#define PAGES 16384u            // 1 GiB pool
#define POOL ((size_t)PAGES * STEP)
#define CHECK(x) do { VkResult r_ = (x); if (r_ != VK_SUCCESS) { fprintf(stderr, "%s:%d %s = %d\n", __FILE__, __LINE__, #x, (int)r_); exit(1);} } while (0)

static VkInstance inst; static VkPhysicalDevice phys; static VkDevice dev; static VkQueue queue; static uint32_t qfam;
static VkCommandPool cpool; static VkCommandBuffer cmd; static VkFence fence;
static VkPhysicalDeviceMemoryProperties mprops;
static PFN_vkGetMemoryFdKHR pGetFd;

static double now_s(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec * 1e-9; }
static uint32_t pick_type(uint32_t bits, VkMemoryPropertyFlags want, VkMemoryPropertyFlags not) {
    for (uint32_t i = 0; i < mprops.memoryTypeCount; i++) {
        VkMemoryPropertyFlags f = mprops.memoryTypes[i].propertyFlags;
        if ((bits & (1u << i)) && (f & want) == want && !(f & not)) return i;
    }
    return UINT32_MAX;
}

static int validation = 0;
static void init(void) {
    VkApplicationInfo app = {VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion = VK_API_VERSION_1_3};
    VkInstanceCreateInfo ici = {VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app};
    CHECK(vkCreateInstance(&ici, NULL, &inst));
    uint32_t n = 1;
    vkEnumeratePhysicalDevices(inst, &n, &phys);
    VkPhysicalDeviceVulkan11Properties p11 = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_PROPERTIES};
    VkPhysicalDeviceMaintenance4Properties m4 = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MAINTENANCE_4_PROPERTIES, .pNext = &p11};
    VkPhysicalDeviceProperties2 p2 = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &m4};
    vkGetPhysicalDeviceProperties2(phys, &p2);
    printf("device: %s\n", p2.properties.deviceName);
    printf("sparseAddressSpaceSize = %#llx, maxBufferSize = %#llx, maxMemoryAllocationSize = %#llx\n",
           (unsigned long long)p2.properties.limits.sparseAddressSpaceSize, (unsigned long long)m4.maxBufferSize,
           (unsigned long long)p11.maxMemoryAllocationSize);
    VkPhysicalDeviceFeatures f; vkGetPhysicalDeviceFeatures(phys, &f);
    printf("sparseBinding %d, sparseResidencyBuffer %d, sparseResidencyAliased %d\n", f.sparseBinding, f.sparseResidencyBuffer, f.sparseResidencyAliased);
    printf("residencyNonResidentStrict = %d, residencyStandard2DBlockShape = %d\n",
           p2.properties.sparseProperties.residencyNonResidentStrict, p2.properties.sparseProperties.residencyStandard2DBlockShape);
    vkGetPhysicalDeviceMemoryProperties(phys, &mprops);
    for (uint32_t i = 0; i < mprops.memoryTypeCount; i++)
        printf("  memory type %u: flags %#x, heap %u (%llu MiB)\n", i, mprops.memoryTypes[i].propertyFlags, mprops.memoryTypes[i].heapIndex,
               (unsigned long long)(mprops.memoryHeaps[mprops.memoryTypes[i].heapIndex].size >> 20));
    VkQueueFamilyProperties q[16]; uint32_t qn = 16;
    vkGetPhysicalDeviceQueueFamilyProperties(phys, &qn, q);
    for (qfam = 0; qfam < qn && !((q[qfam].queueFlags & VK_QUEUE_GRAPHICS_BIT) && (q[qfam].queueFlags & VK_QUEUE_SPARSE_BINDING_BIT)); qfam++) {}
    printf("queue family %u (graphics+compute+sparse)\n", qfam);
    const char *ext[] = {VK_KHR_EXTERNAL_MEMORY_FD_EXTENSION_NAME, VK_EXT_EXTERNAL_MEMORY_DMA_BUF_EXTENSION_NAME};
    float prio = 1;
    VkDeviceQueueCreateInfo qci = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueFamilyIndex = qfam, .queueCount = 1, .pQueuePriorities = &prio};
    VkPhysicalDeviceFeatures en = {.sparseBinding = 1, .sparseResidencyBuffer = 1, .sparseResidencyAliased = 1};
    VkDeviceCreateInfo dci = {VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .queueCreateInfoCount = 1, .pQueueCreateInfos = &qci,
                              .enabledExtensionCount = 2, .ppEnabledExtensionNames = ext, .pEnabledFeatures = &en};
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

typedef struct { VkBuffer buf; VkDeviceMemory mem; void *map; } Plain;
#define USAGE_ALL (VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT | VK_BUFFER_USAGE_VERTEX_BUFFER_BIT | \
                   VK_BUFFER_USAGE_INDEX_BUFFER_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT)

static void plain(VkDeviceSize size, VkMemoryPropertyFlags want, VkMemoryPropertyFlags not, Plain *p) {
    VkBufferCreateInfo b = {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = size, .usage = USAGE_ALL};
    CHECK(vkCreateBuffer(dev, &b, NULL, &p->buf));
    VkMemoryRequirements r; vkGetBufferMemoryRequirements(dev, p->buf, &r);
    uint32_t t = pick_type(r.memoryTypeBits, want, not);
    if (t == UINT32_MAX) { fprintf(stderr, "no type\n"); exit(1); }
    VkMemoryAllocateInfo a = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .allocationSize = r.size, .memoryTypeIndex = t};
    CHECK(vkAllocateMemory(dev, &a, NULL, &p->mem));
    CHECK(vkBindBufferMemory(dev, p->buf, p->mem, 0));
    p->map = NULL;
    if (mprops.memoryTypes[t].propertyFlags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT) CHECK(vkMapMemory(dev, p->mem, 0, VK_WHOLE_SIZE, 0, &p->map));
}

static VkResult sparse_create(VkDeviceSize size, VkBufferCreateFlags fl, VkBuffer *b) {
    VkBufferCreateInfo bi = {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .flags = fl, .size = size, .usage = USAGE_ALL};
    return vkCreateBuffer(dev, &bi, NULL, b);
}
#define SP_BIND VK_BUFFER_CREATE_SPARSE_BINDING_BIT
#define SP_RES (VK_BUFFER_CREATE_SPARSE_BINDING_BIT | VK_BUFFER_CREATE_SPARSE_RESIDENCY_BIT)
#define SP_ALIAS (SP_RES | VK_BUFFER_CREATE_SPARSE_ALIASED_BIT)

// Bind `n` pages: sparse page sp[i] -> pool page pp[i] (pool_page == UINT32_MAX: unbind). Returns wall seconds until the fence.
static VkSparseMemoryBind *binds_buf; static size_t binds_cap;
static double bind_pages(VkBuffer sb, VkDeviceMemory mem, size_t n, const uint32_t *sp, const uint32_t *pp, VkResult *res) {
    if (n > binds_cap) { binds_cap = n; binds_buf = realloc(binds_buf, n * sizeof *binds_buf); }
    for (size_t i = 0; i < n; i++)
        binds_buf[i] = (VkSparseMemoryBind){.resourceOffset = (VkDeviceSize)sp[i] * STEP, .size = STEP,
                                           .memory = pp[i] == UINT32_MAX ? VK_NULL_HANDLE : mem, .memoryOffset = pp[i] == UINT32_MAX ? 0 : (VkDeviceSize)pp[i] * STEP};
    VkSparseBufferMemoryBindInfo bb = {.buffer = sb, .bindCount = (uint32_t)n, .pBinds = binds_buf};
    VkBindSparseInfo bs = {VK_STRUCTURE_TYPE_BIND_SPARSE_INFO, .bufferBindCount = 1, .pBufferBinds = &bb};
    double t0 = now_s();
    VkResult r = vkQueueBindSparse(queue, 1, &bs, fence);
    if (res) *res = r;
    if (r != VK_SUCCESS) return -1;
    CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, UINT64_MAX));
    double t = now_s() - t0;
    CHECK(vkResetFences(dev, 1, &fence));
    return t;
}

static void begin(void) { VkCommandBufferBeginInfo bi = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}; CHECK(vkBeginCommandBuffer(cmd, &bi)); }
static void end_wait(void) {
    CHECK(vkEndCommandBuffer(cmd));
    VkSubmitInfo si = {VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cmd};
    CHECK(vkQueueSubmit(queue, 1, &si, fence));
    CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, UINT64_MAX));
    CHECK(vkResetFences(dev, 1, &fence));
}
static void copy_wait(VkBuffer from, VkBuffer to, VkDeviceSize s, VkDeviceSize d, VkDeviceSize n) {
    begin(); VkBufferCopy c = {s, d, n}; vkCmdCopyBuffer(cmd, from, to, 1, &c); end_wait();
}

// compute probe: out[i] = in[i * 16384 words] (first word of 64 KiB page i)
static VkDescriptorSetLayout dsl; static VkPipelineLayout pl; static VkPipeline cpipe; static VkDescriptorPool dpool;
static void init_compute(void) {
    VkShaderModuleCreateInfo smi = {VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, .codeSize = sizeof probe_spv, .pCode = probe_spv};
    VkShaderModule sm; CHECK(vkCreateShaderModule(dev, &smi, NULL, &sm));
    VkDescriptorSetLayoutBinding lb[2] = {{0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT}, {1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT}};
    VkDescriptorSetLayoutCreateInfo dli = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, .bindingCount = 2, .pBindings = lb};
    CHECK(vkCreateDescriptorSetLayout(dev, &dli, NULL, &dsl));
    VkPipelineLayoutCreateInfo pli = {VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO, .setLayoutCount = 1, .pSetLayouts = &dsl};
    CHECK(vkCreatePipelineLayout(dev, &pli, NULL, &pl));
    VkComputePipelineCreateInfo cpi = {VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, .layout = pl,
        .stage = {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_COMPUTE_BIT, .module = sm, .pName = "main"}};
    CHECK(vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &cpipe));
    VkDescriptorPoolSize ps = {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 16};
    VkDescriptorPoolCreateInfo dpi = {VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, .maxSets = 8, .poolSizeCount = 1, .pPoolSizes = &ps};
    CHECK(vkCreateDescriptorPool(dev, &dpi, NULL, &dpool));
}
static void probe(VkBuffer in, VkDeviceSize in_range, VkBuffer out, uint32_t threads) {
    VkDescriptorSet ds; VkDescriptorSetAllocateInfo ai = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, .descriptorPool = dpool, .descriptorSetCount = 1, .pSetLayouts = &dsl};
    CHECK(vkAllocateDescriptorSets(dev, &ai, &ds));
    VkDescriptorBufferInfo bi[2] = {{in, 0, in_range}, {out, 0, VK_WHOLE_SIZE}};
    VkWriteDescriptorSet w[2] = {{VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = ds, .dstBinding = 0, .descriptorCount = 1, .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo = &bi[0]},
                                 {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = ds, .dstBinding = 1, .descriptorCount = 1, .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo = &bi[1]}};
    vkUpdateDescriptorSets(dev, 2, w, 0, NULL);
    begin();
    vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, cpipe);
    vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pl, 0, 1, &ds, 0, NULL);
    vkCmdDispatch(cmd, threads / 64, 1, 1);
    VkMemoryBarrier mb = {VK_STRUCTURE_TYPE_MEMORY_BARRIER, .srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT, .dstAccessMask = VK_ACCESS_HOST_READ_BIT};
    vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &mb, 0, NULL, 0, NULL);
    end_wait();
    vkResetDescriptorPool(dev, dpool, 0);
}

static int cmp_dbl(const void *a, const void *b) { double x = *(double *)a, y = *(double *)b; return (x > y) - (x < y); }
static void sparse_reqs(VkDeviceSize size, VkBufferCreateFlags fl, const char *name, VkMemoryRequirements *out) {
    VkBuffer b; VkResult r = sparse_create(size, fl, &b);
    if (r != VK_SUCCESS) { printf("    %-34s size %llu GiB: vkCreateBuffer = %d\n", name, (unsigned long long)(size >> 30), (int)r); if (out) out->size = 0; return; }
    VkMemoryRequirements q; vkGetBufferMemoryRequirements(dev, b, &q);
    printf("    %-34s size %llu GiB: ok, req.size %llu, alignment %llu, memoryTypeBits %#x\n", name, (unsigned long long)(size >> 30),
           (unsigned long long)q.size, (unsigned long long)q.alignment, q.memoryTypeBits);
    if (out) *out = q;
    vkDestroyBuffer(dev, b, NULL);
}

static void part_a(void) {
    printf("\n== a) sparse buffer creation\n");
    const VkDeviceSize G = 1ull << 30;
    VkDeviceSize sizes[] = {1 * G, 16 * G, 64 * G, 256 * G, 1024 * G, 4096 * G, 16384 * G, 65536 * G, 131071 * G, 131072 * G};
    for (size_t i = 0; i < sizeof sizes / sizeof *sizes; i++) {
        sparse_reqs(sizes[i], SP_BIND, "SPARSE_BINDING", NULL);
        sparse_reqs(sizes[i], SP_RES, "SPARSE_BINDING|RESIDENCY", NULL);
    }
    sparse_reqs(1 * G, SP_ALIAS, "BINDING|RESIDENCY|ALIASED", NULL);
}

typedef struct { const char *name; VkMemoryPropertyFlags want, not; } Kind;

static void part_b_to_e(Kind k, Plain *back, Plain *dlocal) {
    printf("\n######## class %s\n", k.name);
    // sparse buffer requirements and type availability
    VkBuffer probeb; CHECK(sparse_create(POOL + STEP, SP_BIND, &probeb));
    VkMemoryRequirements sr; vkGetBufferMemoryRequirements(dev, probeb, &sr);
    vkDestroyBuffer(dev, probeb, NULL);
    VkBuffer plainb; { VkBufferCreateInfo b = {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = POOL, .usage = USAGE_ALL}; CHECK(vkCreateBuffer(dev, &b, NULL, &plainb)); }
    VkMemoryRequirements pr; vkGetBufferMemoryRequirements(dev, plainb, &pr);
    uint32_t t = pick_type(sr.memoryTypeBits & pr.memoryTypeBits, k.want, k.not);
    uint32_t t_sparse_only = pick_type(sr.memoryTypeBits, k.want, k.not), t_plain_only = pick_type(pr.memoryTypeBits, k.want, k.not);
    printf("sparse reqs: alignment %llu, memoryTypeBits %#x; plain buffer reqs: alignment %llu, bits %#x\n", (unsigned long long)sr.alignment, sr.memoryTypeBits,
           (unsigned long long)pr.alignment, pr.memoryTypeBits);
    printf("class %s: type in sparse bits: %s (%d), in plain bits: %s (%d); using type %d\n", k.name, t_sparse_only == UINT32_MAX ? "NO" : "yes", (int)t_sparse_only,
           t_plain_only == UINT32_MAX ? "NO" : "yes", (int)t_plain_only, (int)t);
    if (t == UINT32_MAX) return;
    printf("64 KiB binding granularity: alignment %llu %s 65536\n", (unsigned long long)sr.alignment, sr.alignment <= STEP ? "<=" : ">");

    VkExportMemoryAllocateInfo exp = {VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO, .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
    VkMemoryAllocateInfo mai = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .pNext = &exp, .allocationSize = POOL, .memoryTypeIndex = t};
    VkDeviceMemory pool; CHECK(vkAllocateMemory(dev, &mai, NULL, &pool));
    int fd; VkMemoryGetFdInfoKHR gi = {VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR, .memory = pool, .handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
    CHECK(pGetFd(dev, &gi, &fd));
    CHECK(vkBindBufferMemory(dev, plainb, pool, 0)); // control: the non-sparse view of the same allocation
    printf("pool: %zu MiB exported dma-buf, fd %d\n", POOL >> 20, fd);

    // permutation
    uint32_t *perm = malloc(PAGES * sizeof *perm);
    for (uint32_t i = 0; i < PAGES; i++) perm[i] = i;
    uint64_t seed = 0x9e3779b97f4a7c15ull;
    for (size_t i = PAGES - 1; i > 0; i--) { seed = seed * 6364136223846793005ull + 1442695040888963407ull; size_t j = (seed >> 33) % (i + 1); uint32_t x = perm[i]; perm[i] = perm[j]; perm[j] = x; }

    // CPU side: area page i -> pool page perm[i]; page PAGES (the alias) -> pool page perm[0].
    uint8_t *area = mmap(NULL, ((size_t)PAGES + 1) * STEP, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    for (size_t i = 0; i <= PAGES; i++)
        if (mmap(area + i * STEP, STEP, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, fd, (off_t)perm[i == PAGES ? 0 : i] * STEP) == MAP_FAILED) { printf("mmap failed at %zu\n", i); exit(1); }

    // sparse buffers (with and without residency), bound in one call
    uint32_t *sp = malloc((PAGES + 1) * sizeof *sp), *pp = malloc((PAGES + 1) * sizeof *pp);
    for (uint32_t i = 0; i <= PAGES; i++) { sp[i] = i; pp[i] = perm[i == PAGES ? 0 : i]; }
    VkBuffer sbuf[2]; VkBufferCreateFlags fl[2] = {SP_BIND, SP_ALIAS};
    const char *fname[2] = {"SPARSE_BINDING", "BINDING|RESIDENCY|ALIASED"};
    for (int v = 0; v < 2; v++) {
        printf("\n-- b) with sparse buffer flags %s\n", fname[v]);
        CHECK(sparse_create(POOL + STEP, fl[v], &sbuf[v]));
        VkResult r; double t0 = bind_pages(sbuf[v], pool, PAGES + 1, sp, pp, &r);
        printf("   vkQueueBindSparse of %u binds (exported memory type %u): result %d, %.3f ms\n", PAGES + 1, t, (int)r, t0 * 1e3);
        if (r != VK_SUCCESS) { printf("   BIND FAILED; skipping this variant\n"); continue; }
        // CPU tags: page i (title order) gets tag i at start and ~i at the last word.
        for (uint32_t i = 0; i < PAGES; i++) { uint32_t *w = (uint32_t *)(area + (size_t)i * STEP); w[0] = i; w[STEP / 4 - 1] = ~i; }
        memset(back->map, 0xee, POOL + STEP);
        copy_wait(sbuf[v], back->buf, 0, 0, POOL);
        size_t wrong = 0;
        for (uint32_t i = 0; i < PAGES; i++) { uint32_t *w = (uint32_t *)((uint8_t *)back->map + (size_t)i * STEP); wrong += w[0] != i || w[STEP / 4 - 1] != ~i; }
        printf("   CPU writes tags through mapped pages; GPU copies SPARSE range 0..1GiB: %zu of %u pages wrong (title order)\n", wrong, PAGES);
        // alias page: sparse page PAGES -> same pool page as sparse page 0
        copy_wait(sbuf[v], back->buf, (VkDeviceSize)PAGES * STEP, 0, STEP);
        printf("   alias: sparse page %u reads tag %u (expect 0): %s\n", PAGES, ((uint32_t *)back->map)[0], ((uint32_t *)back->map)[0] == 0 ? "ok" : "WRONG");
        // GPU writes through the sparse buffer
        begin(); vkCmdFillBuffer(cmd, sbuf[v], (VkDeviceSize)7 * STEP, STEP, 0xa5a5a5a5u); vkCmdFillBuffer(cmd, sbuf[v], (VkDeviceSize)PAGES * STEP, STEP, 0x5a5a5a5au); end_wait();
        uint32_t *c7 = (uint32_t *)(area + 7 * STEP);
        printf("   GPU fill of sparse page 7: CPU sees %#x/%#x via mapping; ", c7[0], c7[STEP / 4 - 1]);
        // sparse page PAGES was filled after (aliases sparse 0 -> pool perm[0])
        uint32_t *c0 = (uint32_t *)area, *ca = (uint32_t *)(area + (size_t)PAGES * STEP);
        printf("GPU fill of alias page: CPU sees %#x via page 0, %#x via alias mapping\n", c0[0], ca[0]);
        // d) compute dispatch reading the sparse buffer as storage
        if (v == 0) {
            for (uint32_t i = 0; i < PAGES; i++) *(uint32_t *)(area + (size_t)i * STEP) = i;
            Plain out; plain(PAGES * 4, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, 0, &out);
            memset(out.map, 0xee, PAGES * 4);
            probe(sbuf[v], POOL, out.buf, PAGES);
            size_t bad = 0; for (uint32_t i = 0; i < PAGES; i++) bad += ((uint32_t *)out.map)[i] != i;
            printf("   d) compute shader reads the sparse buffer as a storage buffer (1 GiB range, 1 word per page): %zu of %u wrong\n", bad, PAGES);
            printf("   d) buffer created with TRANSFER_SRC|DST, VERTEX, INDEX, STORAGE, UNIFORM usage: yes (creation above succeeded). Draws not tested.\n");
        }
    }

    // c) costs on the SPARSE_BINDING buffer
    printf("\n-- c) costs (sparse buffer flags SPARSE_BINDING)\n");
    {
        size_t batches[] = {1, 16, 256, 4096};
        for (size_t bi = 0; bi < 4; bi++) {
            size_t n = batches[bi];
            VkBuffer tb; CHECK(sparse_create(POOL, SP_BIND, &tb));
            double fresh[3], rebind[3];
            uint32_t *a = malloc(n * 4), *b = malloc(n * 4), *c = malloc(n * 4);
            for (int rep = 0; rep < 3; rep++) {
                uint32_t base = rep * 4096;
                for (size_t i = 0; i < n; i++) { a[i] = base + i; b[i] = perm[(base + i) % PAGES]; c[i] = perm[(base + i + 1) % PAGES]; }
                fresh[rep] = bind_pages(tb, pool, n, a, b, NULL) * 1e6;
                rebind[rep] = bind_pages(tb, pool, n, a, c, NULL) * 1e6;
            }
            printf("   %5zu binds in one call: first bind %.0f / %.0f / %.0f us (per page %.2f / %.2f / %.2f us); rebind %.0f / %.0f / %.0f us (per page %.2f / %.2f / %.2f)\n", n,
                   fresh[0], fresh[1], fresh[2], fresh[0] / n, fresh[1] / n, fresh[2] / n, rebind[0], rebind[1], rebind[2], rebind[0] / n, rebind[1] / n, rebind[2] / n);
            vkDestroyBuffer(dev, tb, NULL); free(a); free(b); free(c);
        }
        // unbind one page and the cost of that
        { uint32_t s0 = 5, none = UINT32_MAX; double u[3]; for (int i = 0; i < 3; i++) { u[i] = bind_pages(sbuf[0], pool, 1, &s0, &none, NULL) * 1e6; uint32_t pg = perm[5]; bind_pages(sbuf[0], pool, 1, &s0, &pg, NULL); }
          printf("   1 unbind (memory = NULL): %.0f / %.0f / %.0f us\n", u[0], u[1], u[2]); }
    }
    // submission cost, 16385 binds alive; same window, control = plain buffer on the same allocation
    printf("   a submission copying 64 KiB out of the buffer (2000 submits, 16385 binds alive), us each, three runs:\n");
    for (int which = 0; which < 2; which++) {
        VkBuffer src = which ? plainb : sbuf[0];
        double v[3];
        for (int rep = 0; rep < 3; rep++) { double t0 = now_s(); for (int i = 0; i < 2000; i++) copy_wait(src, dlocal->buf, (VkDeviceSize)(i % 64) * STEP, 0, STEP); v[rep] = (now_s() - t0) * 1e6 / 2000; }
        printf("     %-34s %.1f / %.1f / %.1f\n", which ? "non-sparse buffer, same allocation" : "sparse buffer", v[0], v[1], v[2]);
    }
    printf("   copy 256 MiB -> device-local, GB/s, three runs:\n");
    for (int which = 0; which < 2; which++) {
        VkBuffer src = which ? plainb : sbuf[0];
        double v[3];
        for (int rep = 0; rep < 3; rep++) { double t0 = now_s(); copy_wait(src, dlocal->buf, 0, 0, 256u << 20); v[rep] = (256u << 20) / (now_s() - t0) / 1e9; }
        printf("     %-34s %.1f / %.1f / %.1f\n", which ? "non-sparse buffer, same allocation" : "sparse buffer", v[0], v[1], v[2]);
    }
    // random pages out of the sparse buffer: scattered 64 KiB pages, 4096 regions in one copy
    {
        VkBufferCopy *rg = malloc(4096 * sizeof *rg);
        for (int i = 0; i < 4096; i++) rg[i] = (VkBufferCopy){(VkDeviceSize)((i * 7919u) % PAGES) * STEP, (VkDeviceSize)i * STEP, STEP};
        for (int which = 0; which < 2; which++) {
            double v[3];
            for (int rep = 0; rep < 3; rep++) { double t0 = now_s(); begin(); vkCmdCopyBuffer(cmd, which ? plainb : sbuf[0], dlocal->buf, 4096, rg); end_wait(); v[rep] = 4096.0 * STEP / (now_s() - t0) / 1e9; }
            printf("   4096 scattered 64 KiB pages as 4096 copy regions (256 MiB): %s %.1f / %.1f / %.1f GB/s\n", which ? "non-sparse" : "sparse    ", v[0], v[1], v[2]);
        }
        free(rg);
    }

    // e) unbound ranges
    printf("\n-- e) unbound ranges (buffer BINDING|RESIDENCY, 64 pages; pages 0..31 bound at pool pages, 32..63 never bound)\n");
    {
        VkBuffer rb; CHECK(sparse_create(64 * STEP, SP_RES, &rb));
        uint32_t s2[32], p2[32]; for (int i = 0; i < 32; i++) { s2[i] = i; p2[i] = perm[100 + i]; }
        bind_pages(rb, pool, 32, s2, p2, NULL);
        // fill the 32 bound pages with 0x11111111 through the sparse buffer, then read 64 pages.
        begin(); vkCmdFillBuffer(cmd, rb, 0, 32 * STEP, 0x11111111u); end_wait();
        memset(back->map, 0xee, 64 * STEP);
        copy_wait(rb, back->buf, 0, 0, 64 * STEP);
        uint32_t *w = back->map;
        printf("   transfer copy of all 64 pages: page 0 first word %#x, page 31 %#x, page 32 (unbound) first/last word %#x/%#x, page 63 %#x\n",
               w[0], w[31 * STEP / 4], w[32 * STEP / 4], w[33 * STEP / 4 - 1], w[63 * STEP / 4]);
        size_t zero = 0, ee = 0, other = 0; for (size_t i = 32 * STEP / 4; i < 64 * STEP / 4; i++) { if (w[i] == 0) zero++; else if (w[i] == 0xeeeeeeeeu) ee++; else other++; }
        printf("   unbound half read by transfer: %zu words zero, %zu words left untouched (0xee), %zu other\n", zero, ee, other);
        Plain out; plain(64 * 4, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, 0, &out); memset(out.map, 0xee, 64 * 4);
        probe(rb, 64 * STEP, out.buf, 64);
        uint32_t *o = out.map;
        printf("   compute read: page 0 -> %#x, page 31 -> %#x, page 32 (unbound) -> %#x, page 63 -> %#x\n", o[0], o[31], o[32], o[63]);
        vkDestroyBuffer(dev, rb, NULL);
    }

    // fallback: CPU gather versus GPU one-region-per-page, scattered range of N pages
    printf("\n-- fallback) scattered range of N pages (title order = area order) into a contiguous scratch\n");
    {
        size_t counts[] = {1, 4, 16, 64};
        uint8_t *scratch = malloc(4u << 20);
        VkBufferCopy rg[64];
        for (size_t ci = 0; ci < 4; ci++) {
            size_t n = counts[ci]; double cpu[3], gpu[3];
            for (int rep = 0; rep < 3; rep++) {
                size_t first = 1000 + rep * 200;
                double t0 = now_s();
                for (size_t i = 0; i < n; i++) memcpy(scratch + i * STEP, area + (first + i) * STEP, STEP);
                cpu[rep] = (now_s() - t0) * 1e6;
                for (size_t i = 0; i < n; i++) rg[i] = (VkBufferCopy){(VkDeviceSize)perm[first + i] * STEP, i * STEP, STEP};
                t0 = now_s(); begin(); vkCmdCopyBuffer(cmd, plainb, dlocal->buf, (uint32_t)n, rg); end_wait(); gpu[rep] = (now_s() - t0) * 1e6;
            }
            printf("   %2zu pages (%4zu KiB): CPU memcpy from the mapped pool %.0f / %.0f / %.0f us; GPU copy with %zu regions (submit+wait) %.0f / %.0f / %.0f us\n",
                   n, n * 64, cpu[0], cpu[1], cpu[2], n, gpu[0], gpu[1], gpu[2]);
        }
        free(scratch);
    }
    // teardown
    for (int v = 0; v < 2; v++) vkDestroyBuffer(dev, sbuf[v], NULL);
    vkDestroyBuffer(dev, plainb, NULL);
    munmap(area, ((size_t)PAGES + 1) * STEP);
    close(fd);
    vkFreeMemory(dev, pool, NULL);
}

int main(int argc, char **argv) {
    const char *which = argc > 1 ? argv[1] : "both";
    init();
    init_compute();
    part_a();
    Plain back, dlocal;
    plain(POOL + STEP, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_CACHED_BIT, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, &back);
    plain(256u << 20, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, &dlocal);
    Kind D = {"D (device-local + host-visible)", VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT | VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, 0};
    Kind E = {"E (host-visible + cached, not device-local)", VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_CACHED_BIT, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT};
    if (strcmp(which, "E")) part_b_to_e(D, &back, &dlocal);
    if (strcmp(which, "D")) part_b_to_e(E, &back, &dlocal);
    return 0;
}
