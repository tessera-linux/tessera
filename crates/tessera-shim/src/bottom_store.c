#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdint.h>

static int is_store_fault(DWORD code) {
    /* A guard page raises its own code before the store happens; contain it too. */
    return code == EXCEPTION_ACCESS_VIOLATION || code == EXCEPTION_IN_PAGE_ERROR
        || code == EXCEPTION_GUARD_PAGE
        ? EXCEPTION_EXECUTE_HANDLER : EXCEPTION_CONTINUE_SEARCH;
}

/* Also called by the fault test. The caller has checked width and alignment. */
__declspec(noinline)
int tessera_guarded_exchange(void *address, uint64_t value, size_t width) {
    __try {
        if (width == sizeof(LONG)) {
            InterlockedExchange((volatile LONG *)address, (LONG)value);
        } else {
            InterlockedExchange64((volatile LONG64 *)address, (LONG64)value);
        }
        return 1;
    } __except (is_store_fault(GetExceptionCode())) {
        return 0;
    }
}

/* Fresh protection and range check. Executable, guard, and other unusual
   destinations keep the compatibility path in Rust. On success the verified
   region [*lo, *hi) holds the address. */
int tessera_store_writable_region(void *address, size_t width, uintptr_t *lo, uintptr_t *hi) {
    MEMORY_BASIC_INFORMATION info;
    if (!VirtualQuery(address, &info, sizeof(info)) || info.State != MEM_COMMIT
        || info.Protect != PAGE_READWRITE
        || (info.Type != MEM_PRIVATE && info.Type != MEM_MAPPED)) return 0;

    uintptr_t offset = (uintptr_t)address - (uintptr_t)info.BaseAddress;
    if (!(offset < info.RegionSize && width <= info.RegionSize - offset)) return 0;
    *lo = (uintptr_t)info.BaseAddress;
    *hi = (uintptr_t)info.BaseAddress + info.RegionSize;
    return 1;
}

int tessera_store_is_writable_data(void *address, size_t width) {
    uintptr_t lo, hi;
    return tessera_store_writable_region(address, width, &lo, &hi);
}
