import sys, struct, hashlib, subprocess, tempfile, os
for p in sys.argv[1:]:
    d = open(p, 'rb').read()
    pe = struct.unpack_from('<I', d, 0x3c)[0]
    magic = struct.unpack_from('<H', d, pe + 24)[0]
    opt = pe + 24
    cksum = opt + 64
    ddir = opt + (112 if magic == 0x20b else 96)
    sec = ddir + 4 * 8
    va, size = struct.unpack_from('<II', d, sec)
    for algo in ('sha256', 'sha1'):
        h = hashlib.new(algo)
        h.update(d[:cksum]); h.update(d[cksum + 4:sec]); h.update(d[sec + 8:va]); h.update(d[va + size:])
        dig = h.digest()
        if dig in d[va:va + size]: break
    else: algo = None
    blob = d[va + 8:va + size]
    with tempfile.NamedTemporaryFile(delete=False) as t: t.write(blob)
    out = subprocess.run(['openssl', 'pkcs7', '-inform', 'DER', '-in', t.name, '-print_certs', '-noout'], capture_output=True, text=True).stdout
    os.unlink(t.name)
    subs = [l.split('CN=')[-1].strip() for l in out.split('\n') if l.startswith('subject=')]
    print(f"{os.path.basename(p):22s} file hash in signature: {algo or 'NO MATCH'}; certs: {subs}")
