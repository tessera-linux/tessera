"""Static helpers for a PE: function bounds from .pdata, callers of an address, pointers to it."""
import sys, struct, mmap, bisect
class PE:
    def __init__(s, path):
        f = open(path, 'rb'); s.d = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
        pe = struct.unpack_from('<I', s.d, 0x3c)[0]
        nsec = struct.unpack_from('<H', s.d, pe + 6)[0]; optsz = struct.unpack_from('<H', s.d, pe + 20)[0]
        opt = pe + 24; s.base = struct.unpack_from('<Q', s.d, opt + 24)[0]
        s.dirs = [struct.unpack_from('<II', s.d, opt + 112 + 8 * i) for i in range(16)]
        s.secs = []
        for i in range(nsec):
            o = opt + optsz + 40 * i
            name = s.d[o:o + 8].rstrip(b'\0').decode()
            vsz, va, rsz, raw = struct.unpack_from('<IIII', s.d, o + 8)
            s.secs.append((name, va, vsz, raw, rsz))
        va, sz = s.dirs[3]; o = s.off(va)
        s.funcs = [struct.unpack_from('<III', s.d, o + 12 * i) for i in range(sz // 12)]
        s.starts = [f[0] for f in s.funcs]
    def off(s, rva):
        for n, va, vsz, raw, rsz in s.secs:
            if va <= rva < va + max(vsz, rsz): return raw + rva - va
        raise KeyError(hex(rva))
    def func(s, rva):
        i = bisect.bisect_right(s.starts, rva) - 1
        b, e, u = s.funcs[i]
        return (b, e) if b <= rva < e else None
    def callers(s, target):
        """rel32 call/jmp sites in executable sections whose target is `target` (rva)"""
        out = []
        for n, va, vsz, raw, rsz in s.secs:
            if n not in ('.text',) and not n.startswith('.text'): continue
            blob = s.d[raw:raw + rsz]
            for op in (b'\xe8', b'\xe9'):
                p = blob.find(op)
                while p != -1:
                    if p + 5 <= len(blob):
                        rel = struct.unpack_from('<i', blob, p + 1)[0]
                        if va + p + 5 + rel == target: out.append((va + p, op[0]))
                    p = blob.find(op, p + 1)
        return out
    def qptrs(s, target):
        needle = struct.pack('<Q', s.base + target); out = []
        for n, va, vsz, raw, rsz in s.secs:
            blob = s.d[raw:raw + rsz]; p = blob.find(needle)
            while p != -1: out.append((n, va + p)); p = blob.find(needle, p + 1)
        return out
    def riprefs(s, target, lo=None, hi=None):
        """any instruction ending in a rip-relative disp32 that resolves to target (lea/mov), .text only"""
        out = []
        for n, va, vsz, raw, rsz in s.secs:
            if n != '.text': continue
            blob = s.d[raw:raw + rsz]
            for p in range(len(blob) - 4) if False else []: pass
            import numpy as np
            a = np.frombuffer(blob, dtype=np.uint8)
            n4 = len(a) - 3
            v = (a[:n4].astype(np.int64) | (a[1:n4+1].astype(np.int64) << 8) | (a[2:n4+2].astype(np.int64) << 16) | (a[3:n4+3].astype(np.int64) << 24))
            v = np.where(v >= 2**31, v - 2**32, v)
            pos = np.arange(n4, dtype=np.int64) + va + 4
            hit = np.nonzero(pos + v == target)[0]
            out += [int(va + h) for h in hit]
        return out
if __name__ == '__main__':
    pe = PE(sys.argv[1])
    for a in sys.argv[2:]:
        rva = int(a, 16); f = pe.func(rva)
        print(f"rva {rva:#x}: function {f[0]:#x}-{f[1]:#x} ({f[1]-f[0]} bytes)" if f else f"rva {rva:#x}: no function")
        if f:
            c = pe.callers(f[0]); print("  rel32 callers:", [(hex(x), 'call' if o == 0xe8 else 'jmp', [hex(v) for v in (pe.func(x) or ())]) for x, o in c][:20])
            print("  pointers to it:", [(n, hex(v)) for n, v in pe.qptrs(f[0])][:10])
