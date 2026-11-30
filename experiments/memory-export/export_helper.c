// Linux side of wine_export_test.c: a Wine "unix library" (see section_helper.c for how it is loaded).
// Maps pieces of a file descriptor (the GPU driver's exported memory) at fixed addresses inside the
// Wine process, over address space the Windows side has set aside.
// Build: gcc -O2 -shared -fPIC -o victory_export_helper.so export_helper.c -ldl
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdint.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

typedef unsigned int NTSTATUS;

struct map_args {
    int32_t fd;
    int32_t error;      // out: errno of the first mapping that failed, 0 if none
    uint64_t base;      // where piece 0 goes; piece i goes at base + i * piece
    uint64_t piece;     // bytes per piece
    uint64_t count;
    uint64_t offsets;   // pointer to `count` file offsets (uint64_t each)
    uint64_t failed;    // out
    uint64_t total_ns;  // out: time for all the mappings
};

static NTSTATUS map_pieces(void *p) {
    struct map_args *a = p;
    const uint64_t *off = (const uint64_t *)(uintptr_t)a->offsets;
    struct timespec t0, t1;
    a->error = 0;
    a->failed = 0;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    for (uint64_t i = 0; i < a->count; i++) {
        void *at = (void *)(uintptr_t)(a->base + i * a->piece);
        if (mmap(at, a->piece, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, a->fd, (off_t)off[i]) == MAP_FAILED) {
            if (!a->error) a->error = errno;
            a->failed++;
        }
    }
    clock_gettime(CLOCK_MONOTONIC, &t1);
    a->total_ns = (uint64_t)(t1.tv_sec - t0.tv_sec) * 1000000000ull + (uint64_t)(t1.tv_nsec - t0.tv_nsec);
    return 0;
}

struct info_args {
    int32_t fd;
    int32_t error;  // out
    char link[96];  // out: what /proc/self/fd/<fd> points at
};

static NTSTATUS fd_info(void *p) {
    struct info_args *a = p;
    char path[40];
    int n = 0;
    // No snprintf here on purpose: only calls that are safe on Wine's Linux side.
    const char *pre = "/proc/self/fd/";
    while (pre[n]) { path[n] = pre[n]; n++; }
    char digits[12];
    int d = 0, v = a->fd;
    do { digits[d++] = (char)('0' + v % 10); v /= 10; } while (v);
    while (d) path[n++] = digits[--d];
    path[n] = 0;
    ssize_t len = readlink(path, a->link, sizeof a->link - 1);
    a->error = len < 0 ? errno : 0;
    a->link[len < 0 ? 0 : len] = 0;
    return 0;
}

struct unmap_args {
    uint64_t base;
    uint64_t size;
    int32_t error;  // out
    int32_t pad;
};

// Puts plain private memory back over the range, so that Wine's later calls on it find ordinary pages.
static NTSTATUS restore(void *p) {
    struct unmap_args *a = p;
    void *r = mmap((void *)(uintptr_t)a->base, a->size, PROT_READ | PROT_WRITE,
                   MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
    a->error = r == MAP_FAILED ? errno : 0;
    return 0;
}


struct open_args {
    uint64_t handle;    // the Windows handle vkGetMemoryWin32HandleKHR gave
    int32_t fd;         // out
    uint32_t status;    // out: of the server request, or of the descriptor call after it
    uint32_t inner;     // out: the server's own handle of the object
    int32_t step;       // out: 0 symbols missing, 1 the request failed, 2 the descriptor call failed, 3 fine
};

// What win32u does for an imported resource (Wine 11.20, protocol 964): the server request
// d3dkmt_object_open (number 303) with type D3DKMT_RESOURCE (6) gives the server's own handle of the
// object, and wine_server_handle_to_fd on THAT handle gives the descriptor.
// shortcut: the request number and layout are Wine 11.20's; another Wine version needs them checked.
static NTSTATUS open_resource(void *p) {
    struct open_args *a = p;
    void *nt = dlopen("ntdll.so", RTLD_NOW | RTLD_NOLOAD);
    unsigned int (*server_call)(void *) = (unsigned int (*)(void *))dlsym(nt ? nt : RTLD_DEFAULT, "wine_server_call");
    int (*to_fd)(void *, unsigned int, int *, unsigned int *) =
        (int (*)(void *, unsigned int, int *, unsigned int *))dlsym(nt ? nt : RTLD_DEFAULT, "wine_server_handle_to_fd");
    a->fd = -1;
    a->step = 0;
    if (!server_call || !to_fd) return 1;
    struct {
        union {
            struct { int req; unsigned int request_size, reply_size, type, global, handle; } req;
            struct { unsigned int error, reply_size, global, handle, runtime_size; } reply;
            int pad[16];
        } u;
        unsigned int data_count;
        void *reply_data;
        struct { const void *ptr; unsigned int size; } data[5];
    } info;
    memset(&info, 0, sizeof info);
    info.u.req.req = 303;
    // No runtime data asked for: for a resource the server wants the exact size or none.
    info.u.req.type = 6;
    info.u.req.handle = (unsigned int)a->handle;
    a->status = server_call(&info);
    a->step = 1;
    if (a->status) return 1;
    a->inner = info.u.reply.handle;
    a->status = (uint32_t)to_fd((void *)(uintptr_t)a->inner, 0x10000000 /* GENERIC_ALL */, &a->fd, NULL);
    a->step = a->status ? 2 : 3;
    return a->status != 0;
}

typedef NTSTATUS (*unixlib_entry_t)(void *);
__attribute__((visibility("default"))) const unixlib_entry_t __wine_unix_call_funcs[] = {map_pieces, fd_info, restore, open_resource};
