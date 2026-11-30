#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <windows.h>

typedef void *Object;
typedef HRESULT(WINAPI *CreateDevice)(const void *, const uint32_t *, const GUID *, Object *);
typedef HRESULT(WINAPI *DumpTrace)(Object, const char *);
typedef HRESULT(WINAPI *CreateQueue)(Object, const uint32_t *, const GUID *, Object *);
typedef HRESULT(WINAPI *CreateAllocator)(Object, uint32_t, const GUID *, Object *);
typedef HRESULT(WINAPI *CreateList)(Object, uint32_t, uint32_t, Object, Object, const GUID *, Object *);
typedef HRESULT(WINAPI *CreateFence)(Object, uint64_t, uint32_t, const GUID *, Object *);
typedef HRESULT(WINAPI *Query)(Object, const GUID *, Object *);
typedef ULONG(WINAPI *Ref)(Object);
typedef HRESULT(WINAPI *Hr0)(Object);
typedef void(WINAPI *Topology)(Object, uint32_t);
typedef void(WINAPI *Viewports)(Object, uint32_t, const float (*)[6]);
typedef void(WINAPI *Constants)(Object, uint32_t, uint32_t, const uint32_t *, uint32_t);

struct BufferView {
    uint64_t address;
    uint32_t size;
    uint32_t format_or_stride;
};
typedef void(WINAPI *IndexBuffer)(Object, const struct BufferView *);
typedef void(WINAPI *VertexBuffers)(Object, uint32_t, uint32_t, const struct BufferView *);
typedef void(WINAPI *DispatchX)(Object, uint32_t, uint32_t, uint32_t, uint32_t);
typedef void(WINAPI *DrawIndexed)(Object, uint32_t, uint32_t, uint32_t, int32_t, uint32_t);
typedef void(WINAPI *Execute)(Object, uint32_t, const Object *);
typedef void(WINAPI *ExecuteX)(Object, uint32_t, const Object *, uint64_t, uint32_t);
typedef HRESULT(WINAPI *FenceOperation)(Object, Object, uint64_t);
typedef uint64_t(WINAPI *Value)(Object);
struct Plane {
    uint64_t token;
    uint32_t count;
    const Object *resources;
};
typedef HRESULT(WINAPI *Present)(Object, uint32_t, const struct Plane *, const void *);
typedef HRESULT(WINAPI *Missing)(void);

#define METHOD(obj, offset, type) ((type)(*(void ***)(obj))[(offset) / sizeof(void *)])
#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "line %d: %s failed\n", __LINE__, #expr); exit(1); } } while (0)

static const GUID device11_iid = {0x5405c344, 0xd457, 0x444e, {0xb4, 0xdd, 0x23, 0x66, 0xe4, 0x5a, 0xee, 0x39}};
static const GUID queue_iid = {0x0ec870a6, 0x5d7e, 0x4c22, {0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed}};
static const GUID allocator_iid = {0x6102dee4, 0xaf59, 0x4b09, {0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24}};
static const GUID list_iid = {0x5b160d0f, 0xac1b, 0x4185, {0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55}};
static const GUID fence_iid = {0x0a753dcf, 0xc4d8, 0x4b91, {0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76}};
static const GUID unknown_iid = {0, 0, 0, {0xc0, 0, 0, 0, 0, 0, 0, 0x46}};

static void trace_path(char *out, size_t room, const char *name) {
    char module[MAX_PATH];
    DWORD n = GetModuleFileNameA(NULL, module, MAX_PATH);
    CHECK(n != 0 && n < MAX_PATH);
    for (int i = 0; i < 4; ++i) {
        char *slash = strrchr(module, '\\');
        CHECK(slash != NULL);
        *slash = '\0';
    }
    int written = snprintf(out, room, "%s\\tessera-traces\\shim-selftest\\%s.tfr", module, name);
    CHECK(written > 0 && (size_t)written < room);
}

static void frame(CreateDevice create, DumpTrace dump, const GUID *iid, int newer) {
    const char *name = newer ? "newer" : "older";
    unsigned shift = newer ? 0 : 16;
    uint32_t version = 0x00020004;
    Object dev = NULL, queue = NULL, allocator = NULL, list = NULL, fence = NULL, same = NULL;
    const uint32_t queue_desc[4] = {0, 0, 0, 1};
    const float vp[1][6] = {{1, 2, 320, 240, 0, 1}};
    const uint32_t constants[] = {0x11223344, 0x55667788, 9};
    const struct BufferView vb = {0x100020000, 96, 16};
    const struct BufferView ib = {0x100030000, 12, 57};

    CHECK(create(NULL, &version, iid, &dev) == S_OK && dev);
    CHECK(((unsigned char *)dev)[0x18] == 1);
    CHECK(METHOD(dev, 0x00, Query)(dev, &unknown_iid, &same) == S_OK && same == dev);
    CHECK(METHOD(dev, 0x10, Ref)(same) == 1);
    CHECK(METHOD(dev, 0x40, CreateQueue)(dev, queue_desc, &queue_iid, &queue) == S_OK);
    CHECK(METHOD(dev, 0x48, CreateAllocator)(dev, 0, &allocator_iid, &allocator) == S_OK);
    CHECK(METHOD(dev, 0x60, CreateList)(dev, 0, 0, allocator, NULL, &list_iid, &list) == S_OK);
    CHECK(METHOD(dev, 0x120, CreateFence)(dev, 3, 0, &fence_iid, &fence) == S_OK);
    CHECK(*(uint32_t *)((char *)queue + 0x10) == 0);
    for (unsigned at = 0x18; at < 0x40; at += 8)
        CHECK(*(uint64_t *)((char *)list + at) == 0);

    METHOD(list, 0xa0, Topology)(list, 4);
    METHOD(list, 0xa8, Viewports)(list, 1, vp);
    METHOD(list, 0x140, Constants)(list, 2, 3, constants, 5);
    METHOD(list, 0x178, IndexBuffer)(list, &ib);
    METHOD(list, 0x180, VertexBuffers)(list, 1, 1, &vb);
    METHOD(list, 0x68, DrawIndexed)(list, 3, 2, 1, -2, 7);
    METHOD(list, 0x280 - shift, DispatchX)(list, 5, 6, 7, 8);
    CHECK(METHOD(list, 0x48, Hr0)(list) == S_OK);

    if (newer)
        METHOD(queue, 0x118, ExecuteX)(queue, 1, &list, 42, 9);
    else
        METHOD(queue, 0x50, Execute)(queue, 1, &list);
    CHECK(METHOD(queue, 0x80 - shift, FenceOperation)(queue, fence, 21) == S_OK);
    CHECK(METHOD(queue, 0x88 - shift, FenceOperation)(queue, fence, 21) == S_OK);
    CHECK(METHOD(fence, 0x40, Value)(fence) == 21);
    CHECK(*(uint64_t *)((char *)fence + 0x10) == 21);
    CHECK(METHOD(fence, 0x60, Value)(fence) == (uint64_t)((char *)fence + 0x10));
    const struct Plane plane = {73, 0, NULL};
    CHECK(METHOD(queue, 0x100 - shift, Present)(queue, 1, &plane, NULL) == S_OK);

    CHECK(METHOD(dev, 0x140, Missing)() == E_NOTIMPL);
    CHECK(METHOD(dev, 0x140, Missing)() == E_NOTIMPL);
    CHECK(METHOD(list, 0x10, Ref)(list) == 0);
    CHECK(METHOD(allocator, 0x10, Ref)(allocator) == 0);
    CHECK(METHOD(queue, 0x10, Ref)(queue) == 0);
    CHECK(METHOD(fence, 0x10, Ref)(fence) == 0);
    char path[MAX_PATH];
    trace_path(path, sizeof(path), name);
    CHECK(dump(dev, path) == S_OK);
    CHECK(METHOD(dev, 0x10, Ref)(dev) == 0);
    printf("%s layout: frame recorded and released, trace %s.tfr\n", name, name);
    fflush(stdout);
}

int main(void) {
    HMODULE dll = LoadLibraryA("tessera_shim.dll");
    CHECK(dll != NULL);
    CreateDevice create = (CreateDevice)(void *)GetProcAddress(dll, "D3D12XboxCreateDevice");
    DumpTrace dump = (DumpTrace)(void *)GetProcAddress(dll, "tessera_shim_dump_trace");
    const GUID *iid = (const GUID *)(void *)GetProcAddress(dll, "IID_ID3D12Device");
    CHECK(create && dump && iid);
    frame(create, dump, iid, 0);
    frame(create, dump, &device11_iid, 1);
    CHECK(FreeLibrary(dll));
    puts("shim-selftest: OK");
    return 0;
}
