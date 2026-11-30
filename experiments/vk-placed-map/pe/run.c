// PE side: reserves + commits address space, loads vk_placed_map.so as a unix library, calls entry 0.
// Build: x86_64-w64-mingw32-gcc -O2 -o run.exe run.c
#include <windows.h>
#include <winternl.h>
#include <stdint.h>
#include <stdio.h>
typedef LONG (WINAPI *query_fn)(HANDLE, PVOID, int, PVOID, SIZE_T, SIZE_T *);
typedef LONG (WINAPI *dispatcher_fn)(UINT64, unsigned, void *);
int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    HMODULE ntdll = GetModuleHandleW(L"ntdll.dll");
    dispatcher_fn *disp = (dispatcher_fn *)(void *)GetProcAddress(ntdll, "__wine_unix_call_dispatcher");
    query_fn query = (query_fn)(void *)GetProcAddress(ntdll, "NtQueryVirtualMemory");
    WCHAR path[MAX_PATH], nt[MAX_PATH + 8];
    GetModuleFileNameW(NULL, path, MAX_PATH);
    wcscpy(wcsrchr(path, L'\\') + 1, L"vk_placed_map.so");
    swprintf(nt, MAX_PATH + 8, L"\\??\\%ls", path);
    UNICODE_STRING name = {(USHORT)(wcslen(nt) * 2), (USHORT)(wcslen(nt) * 2 + 2), nt};
    UINT64 res[2] = {0, 0};
    LONG st = query(GetCurrentProcess(), &name, 1002, res, sizeof res, NULL);
    printf("load unix library: status %#lx\n", (unsigned long)st);
    if (st) return 1;
    SIZE_T span = (SIZE_T)1280 << 20;
    void *area = VirtualAlloc(NULL, span, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    struct { UINT64 base, span; } a = {(UINT64)(uintptr_t)area, span};
    st = (*disp)(res[1], 0, &a);
    printf("entry returned %#lx\n", (unsigned long)st);
    // Windows still sees the area as its own?
    MEMORY_BASIC_INFORMATION mbi;
    VirtualQuery(area, &mbi, sizeof mbi);
    printf("VirtualQuery(area) after the tests: state %#lx protect %#lx type %#lx\n", mbi.State, mbi.Protect, mbi.Type);
    VirtualFree(area, 0, MEM_RELEASE);
    return 0;
}
