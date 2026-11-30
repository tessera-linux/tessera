// Runs under Wine (a Windows program). dmabuf_export_test.c's question, asked inside a Wine process:
// can memory the GPU driver allocates be mapped at addresses of our choice, in 64 KiB pieces, one of
// them twice, and stay the same bytes the GPU reads and writes?
//
// Steps, each printed with its result:
//   1. Vulkan through Wine: a buffer on exportable memory (VK_KHR_external_memory_win32), its Windows
//      handle (vkGetMemoryWin32HandleKHR), and the Linux file descriptor behind that handle
//      (wine_server_handle_to_fd);
//   2. address space set aside with VirtualAlloc, then PIECES mappings of 64 KiB of that descriptor
//      over it, shuffled, plus a second mapping of piece 0's pages (Linux mmap in the helper);
//   3. coherency: CPU writes through the pieces -> the GPU copies the buffer -> bytes arrive in buffer
//      order; the GPU writes piece 0's pages -> the CPU sees it through both mappings;
//   4. Windows calls on such memory: ReadFile straight into a piece (then the GPU reads it),
//      VirtualQuery, VirtualProtect to read-only and a write (must fault) and back.
// Two kinds: D video memory the CPU can map, E the driver's system memory (as in the native test).
// Build: x86_64-w64-mingw32-gcc -O2 -Ivkinc -o wine_export_test.exe wine_export_test.c   (vkinc: a copy of /usr/include/vulkan and vk_video)
// Run:   wine wine_export_test.exe [MiB per kind, default 256]   (victory_export_helper.so beside it)
#define VK_NO_PROTOTYPES
#define VK_USE_PLATFORM_WIN32_KHR
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <windows.h>
#include <winternl.h>
#include <vulkan/vulkan.h>

#define STEP (64u << 10)

typedef LONG NTSTATUS_;
typedef NTSTATUS_(__cdecl *handle_to_fd_fn)(HANDLE handle, unsigned int access, int *fd, unsigned int *options);
typedef NTSTATUS_(WINAPI *query_fn)(HANDLE, PVOID, int, PVOID, SIZE_T, SIZE_T *);
typedef NTSTATUS_(WINAPI *dispatcher_fn)(UINT64 handle, unsigned int code, void *args);
static handle_to_fd_fn handle_to_fd;
static dispatcher_fn *dispatcher;
static UINT64 unixlib;
#define MemoryWineLoadUnixLibByName 1002
static NTSTATUS_ call(unsigned int code, void *args) { return (*dispatcher)(unixlib, code, args); }

struct map_args { INT32 fd, error; UINT64 base, piece, count, offsets, failed, total_ns; };
struct info_args { INT32 fd, error; char link[96]; };
struct unmap_args { UINT64 base, size; INT32 error, pad; };
struct open_args { UINT64 handle; INT32 fd; UINT32 status, inner; INT32 step; };

#define CHECK(x)                                                                 \
    do {                                                                         \
        VkResult r_ = (x);                                                       \
        if (r_ != VK_SUCCESS) {                                                  \
            printf("%s:%d %s = %d\n", __FILE__, __LINE__, #x, (int)r_);          \
            fflush(stdout);                                                      \
            ExitProcess(1);                                                      \
        }                                                                        \
    } while (0)

static PFN_vkGetInstanceProcAddr gipa;
static PFN_vkGetDeviceProcAddr gdpa;
static VkInstance inst;
static VkPhysicalDevice phys;
static VkDevice dev;
static VkQueue queue;
static VkCommandBuffer cmd;
static VkFence fence;
static VkPhysicalDeviceMemoryProperties mprops;
#define I(name) ((PFN_##name)gipa(inst, #name))
#define D(name) ((PFN_##name)gdpa(dev, #name))

static uint32_t pick_type(uint32_t bits, VkMemoryPropertyFlags want, VkMemoryPropertyFlags not) {
    for (uint32_t i = 0; i < mprops.memoryTypeCount; i++) {
        VkMemoryPropertyFlags f = mprops.memoryTypes[i].propertyFlags;
        if ((bits & (1u << i)) && (f & want) == want && !(f & not)) return i;
    }
    return UINT32_MAX;
}

static void init(void) {
    HMODULE vk = LoadLibraryW(L"vulkan-1.dll");
    gipa = (PFN_vkGetInstanceProcAddr)(void *)GetProcAddress(vk, "vkGetInstanceProcAddr");
    VkApplicationInfo app = {VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion = VK_API_VERSION_1_2};
    VkInstanceCreateInfo ici = {VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app};
    CHECK(((PFN_vkCreateInstance)gipa(NULL, "vkCreateInstance"))(&ici, NULL, &inst));
    uint32_t n = 1;
    I(vkEnumeratePhysicalDevices)(inst, &n, &phys);
    VkPhysicalDeviceProperties p;
    I(vkGetPhysicalDeviceProperties)(phys, &p);
    printf("device: %s\n", p.deviceName);
    I(vkGetPhysicalDeviceMemoryProperties)(phys, &mprops);
    VkQueueFamilyProperties q[16];
    uint32_t qn = 16, qfam;
    I(vkGetPhysicalDeviceQueueFamilyProperties)(phys, &qn, q);
    for (qfam = 0; qfam < qn && !(q[qfam].queueFlags & VK_QUEUE_GRAPHICS_BIT); qfam++) {}
    const char *ext[] = {VK_KHR_EXTERNAL_MEMORY_WIN32_EXTENSION_NAME};
    float prio = 1;
    VkDeviceQueueCreateInfo qci = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueFamilyIndex = qfam,
                                   .queueCount = 1, .pQueuePriorities = &prio};
    VkDeviceCreateInfo dci = {VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .queueCreateInfoCount = 1,
                              .pQueueCreateInfos = &qci, .enabledExtensionCount = 1, .ppEnabledExtensionNames = ext};
    CHECK(I(vkCreateDevice)(phys, &dci, NULL, &dev));
    gdpa = I(vkGetDeviceProcAddr);
    D(vkGetDeviceQueue)(dev, qfam, 0, &queue);
    VkCommandPool pool;
    VkCommandPoolCreateInfo pci = {VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
                                   .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT, .queueFamilyIndex = qfam};
    CHECK(D(vkCreateCommandPool)(dev, &pci, NULL, &pool));
    VkCommandBufferAllocateInfo cai = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, .commandPool = pool,
                                       .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1};
    CHECK(D(vkAllocateCommandBuffers)(dev, &cai, &cmd));
    VkFenceCreateInfo fci = {VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    CHECK(D(vkCreateFence)(dev, &fci, NULL, &fence));
}

typedef struct {
    VkBuffer buf;
    VkDeviceMemory mem;
    uint32_t type;
} Mem;

static int make(VkDeviceSize size, VkMemoryPropertyFlags want, VkMemoryPropertyFlags not, HANDLE *handle, Mem *m) {
    VkExternalMemoryBufferCreateInfo ext = {VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_BUFFER_CREATE_INFO,
                                            .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_WIN32_BIT};
    VkBufferCreateInfo bci = {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .pNext = handle ? &ext : NULL, .size = size,
                              .usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT |
                                       VK_BUFFER_USAGE_VERTEX_BUFFER_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT};
    CHECK(D(vkCreateBuffer)(dev, &bci, NULL, &m->buf));
    VkMemoryRequirements req;
    D(vkGetBufferMemoryRequirements)(dev, m->buf, &req);
    m->type = pick_type(req.memoryTypeBits, want, not);
    if (m->type == UINT32_MAX) return -1;
    VkExportMemoryAllocateInfo exp = {VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO,
                                      .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_WIN32_BIT};
    VkMemoryAllocateInfo mai = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .pNext = handle ? &exp : NULL,
                                .allocationSize = req.size, .memoryTypeIndex = m->type};
    VkResult r = D(vkAllocateMemory)(dev, &mai, NULL, &m->mem);
    if (r != VK_SUCCESS) {
        printf("  vkAllocateMemory(type %u) = %d\n", m->type, (int)r);
        return -1;
    }
    CHECK(D(vkBindBufferMemory)(dev, m->buf, m->mem, 0));
    if (handle) {
        VkMemoryGetWin32HandleInfoKHR gi = {VK_STRUCTURE_TYPE_MEMORY_GET_WIN32_HANDLE_INFO_KHR, .memory = m->mem,
                                            .handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_WIN32_BIT};
        PFN_vkGetMemoryWin32HandleKHR get = D(vkGetMemoryWin32HandleKHR);
        if (!get) {
            printf("  vkGetMemoryWin32HandleKHR is not available\n");
            return -1;
        }
        r = get(dev, &gi, handle);
        if (r != VK_SUCCESS) {
            printf("  vkGetMemoryWin32HandleKHR = %d\n", (int)r);
            return -1;
        }
    }
    return 0;
}

static void copy_and_wait(VkBuffer from, VkBuffer to, VkDeviceSize src, VkDeviceSize dst, VkDeviceSize n) {
    VkCommandBufferBeginInfo bi = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    CHECK(D(vkBeginCommandBuffer)(cmd, &bi));
    VkBufferCopy c = {src, dst, n};
    D(vkCmdCopyBuffer)(cmd, from, to, 1, &c);
    CHECK(D(vkEndCommandBuffer)(cmd));
    VkSubmitInfo si = {VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cmd};
    CHECK(D(vkQueueSubmit)(queue, 1, &si, fence));
    CHECK(D(vkWaitForFences)(dev, 1, &fence, VK_TRUE, UINT64_MAX));
    CHECK(D(vkResetFences)(dev, 1, &fence));
}

static volatile LONG faulted;
static LONG CALLBACK on_fault(EXCEPTION_POINTERS *e) {
    if (e->ExceptionRecord->ExceptionCode != EXCEPTION_ACCESS_VIOLATION) return EXCEPTION_CONTINUE_SEARCH;
    faulted = 1;
    DWORD old;
    VirtualProtect((void *)e->ExceptionRecord->ExceptionInformation[1], 1, PAGE_READWRITE, &old);
    return EXCEPTION_CONTINUE_EXECUTION;
}

static void test(const char *name, VkMemoryPropertyFlags want, VkMemoryPropertyFlags not, size_t big, Mem *back,
                 uint8_t *back_map) {
    printf("\n%s\n", name);
    HANDLE h = NULL;
    Mem m;
    if (make(big, want, not, &h, &m)) {
        printf("  NOT AVAILABLE (no such memory type, or the allocation or export failed)\n");
        return;
    }
    int fd = -1;
    NTSTATUS_ st = handle_to_fd(h, GENERIC_READ | GENERIC_WRITE, &fd, NULL);
    if (st) {
        // The handle is of a shared-resource object; Wine's own code opens it on the server first.
        struct open_args oa = {.handle = (UINT64)(uintptr_t)h};
        call(3, &oa);
        printf("     plain handle -> descriptor: status %#lx; through the server's open request: step %d of 3, status %#x, "
               "inner handle %#x\n", (unsigned long)st, oa.step, oa.status, oa.inner);
        st = oa.step == 3 ? 0 : 1;
        fd = oa.fd;
    }
    struct info_args info = {.fd = fd};
    if (!st) call(1, &info);
    printf("  1) memory type %u (flags %#x), Windows handle %p, handle -> descriptor: status %#lx, fd %d (%s)\n", m.type,
           (unsigned)mprops.memoryTypes[m.type].propertyFlags, (void *)h, (unsigned long)st, fd, st ? "-" : info.link);
    if (st) return;

    size_t pieces = big / STEP;
    UINT64 *off = malloc((pieces + 1) * sizeof *off);
    for (size_t i = 0; i < pieces; i++) off[i] = (UINT64)i * STEP;
    UINT64 seed = 0x9e3779b97f4a7c15ull;
    for (size_t i = pieces - 1; i > 0; i--) {
        seed = seed * 6364136223846793005ull + 1442695040888963407ull;
        size_t j = (seed >> 33) % (i + 1);
        UINT64 t = off[i];
        off[i] = off[j];
        off[j] = t;
    }
    off[pieces] = off[0]; // the second mapping of piece 0's pages
    size_t span = (pieces + 1) * (size_t)STEP;
    uint8_t *area = VirtualAlloc(NULL, span, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    struct map_args ma = {.fd = fd, .base = (UINT64)(uintptr_t)area, .piece = STEP, .count = pieces + 1,
                          .offsets = (UINT64)(uintptr_t)off};
    call(0, &ma);
    printf("  2) %zu pieces of 64 KiB over VirtualAlloc'ed space at %p: %llu failed (errno %d), %.2f us a mapping\n",
           pieces + 1, (void *)area, (unsigned long long)ma.failed, ma.error, ma.total_ns / 1e3 / (pieces + 1));
    if (ma.failed) return;
    uint8_t *twice = area + pieces * STEP;

    for (size_t i = 0; i < pieces; i++) memcpy(area + i * STEP, &i, sizeof i);
    copy_and_wait(m.buf, back->buf, 0, 0, pieces * (size_t)STEP);
    size_t wrong = 0;
    for (size_t i = 0; i < pieces; i++) {
        size_t got;
        memcpy(&got, back_map + off[i], sizeof got);
        wrong += got != i;
    }
    printf("  3) CPU writes through the pieces, GPU reads the buffer: %zu of %zu pieces wrong\n", wrong, pieces);
    memset(back_map, 0xa5, STEP);
    copy_and_wait(back->buf, m.buf, 0, off[0], STEP);
    printf("     GPU writes piece 0's pages, CPU reads them through both mappings: %s\n",
           twice[0] == 0xa5 && twice[STEP - 1] == 0xa5 && area[0] == 0xa5 ? "yes" : "NO");

    // 4) Windows calls on this memory.
    WCHAR tmp[MAX_PATH], file[MAX_PATH];
    GetTempPathW(MAX_PATH, tmp);
    GetTempFileNameW(tmp, L"vex", 0, file);
    HANDLE f = CreateFileW(file, GENERIC_READ | GENERIC_WRITE, 0, NULL, CREATE_ALWAYS, FILE_FLAG_DELETE_ON_CLOSE, NULL);
    static uint8_t pattern[STEP];
    for (size_t i = 0; i < STEP; i++) pattern[i] = (uint8_t)(i * 7 + 3);
    DWORD done = 0;
    WriteFile(f, pattern, STEP, &done, NULL);
    SetFilePointer(f, 0, NULL, FILE_BEGIN);
    done = 0;
    BOOL ok = ReadFile(f, area + 5 * STEP, STEP, &done, NULL);
    DWORD err = ok ? 0 : GetLastError();
    CloseHandle(f);
    copy_and_wait(m.buf, back->buf, off[5], 0, STEP);
    printf("  4) ReadFile straight into piece 5: %s (%lu bytes, error %lu); the GPU then reads those bytes: %s\n",
           ok ? "ok" : "FAILED", (unsigned long)done, (unsigned long)err,
           ok && !memcmp(back_map, pattern, STEP) ? "yes" : "NO");
    MEMORY_BASIC_INFORMATION mbi;
    VirtualQuery(area + 5 * STEP, &mbi, sizeof mbi);
    printf("     VirtualQuery there: state %#lx, protect %#lx, type %#lx\n", (unsigned long)mbi.State,
           (unsigned long)mbi.Protect, (unsigned long)mbi.Type);
    DWORD old = 0;
    BOOL prot = VirtualProtect(area + 6 * STEP, STEP, PAGE_READONLY, &old);
    faulted = 0;
    void *veh = AddVectoredExceptionHandler(1, on_fault);
    area[6 * STEP + 100] = 0x77;
    RemoveVectoredExceptionHandler(veh);
    copy_and_wait(m.buf, back->buf, off[6], 0, STEP);
    printf("     VirtualProtect(read-only) on piece 6: %s; a write then faults: %s; after the handler the GPU sees the "
           "write: %s\n",
           prot ? "ok" : "FAILED", faulted ? "yes" : "NO", back_map[100] == 0x77 ? "yes" : "NO");

    struct unmap_args ua = {.base = (UINT64)(uintptr_t)area, .size = span};
    call(2, &ua);
    VirtualFree(area, 0, MEM_RELEASE);
    free(off);
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    size_t big = (size_t)(argc > 1 ? atoi(argv[1]) : 256) << 20;
    HMODULE ntdll = GetModuleHandleW(L"ntdll.dll");
    handle_to_fd = (handle_to_fd_fn)(void *)GetProcAddress(ntdll, "wine_server_handle_to_fd");
    dispatcher = (dispatcher_fn *)(void *)GetProcAddress(ntdll, "__wine_unix_call_dispatcher");
    query_fn query = (query_fn)(void *)GetProcAddress(ntdll, "NtQueryVirtualMemory");
    if (!handle_to_fd || !dispatcher || !query) {
        printf("not Wine, or its exports are missing\n");
        return 1;
    }
    WCHAR path[MAX_PATH], nt[MAX_PATH + 8];
    GetModuleFileNameW(NULL, path, MAX_PATH);
    wcscpy(wcsrchr(path, L'\\') + 1, L"victory_export_helper.so");
    swprintf(nt, MAX_PATH + 8, L"\\??\\%ls", path);
    UNICODE_STRING name = {(USHORT)(wcslen(nt) * 2), (USHORT)(wcslen(nt) * 2 + 2), nt};
    UINT64 res[2] = {0, 0};
    NTSTATUS_ st = query(GetCurrentProcess(), &name, MemoryWineLoadUnixLibByName, res, sizeof(res), NULL);
    printf("load unix helper: status %#lx\n", (unsigned long)st);
    if (st) return 1;
    unixlib = res[1];

    init();
    printf("%zu MiB per kind\n", big >> 20);
    Mem back;
    if (make(big, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_CACHED_BIT, 0, NULL, &back)) return 1;
    void *back_map;
    CHECK(D(vkMapMemory)(dev, back.mem, 0, VK_WHOLE_SIZE, 0, &back_map));
    test("D  video memory the CPU can map (device-local + host-visible), exported",
         VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT | VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, 0, big, &back, back_map);
    test("E  system memory of the driver (host-visible + cached, not device-local), exported",
         VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_CACHED_BIT, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
         big, &back, back_map);
    printf("\ndone\n");
    return 0;
}
