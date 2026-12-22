#!/usr/bin/env python3
"""Group a `perf report --sort dso,symbol` listing by layer. Uses the function's own path, not its type parameters."""
import collections, re, sys
def path(sym):
    s = sym.strip()
    m = re.match(r"^<+(?:dyn )?(.*)$", s)
    s = m[1] if m else s
    return re.split(r"[<(]", s)[0].lower() or s.lower()
def group(dso, kind, sym):
    if kind == "k": return "kernel"
    p = path(sym)
    if re.search(r"libcrypto|libssl", dso): return "TLS"
    if re.search(r"^(_?mi_|mimalloc|malloc|cfree|free|realloc|calloc|_int_|unlink_chunk|sysmalloc|tcache|__rust_|__rdl_|__rustc)", p): return "allocator"
    if re.search(r"libc|libm|vdso", dso): return "C library (copies, clock)"
    if "nginx" in dso: return "nginx itself"
    if re.search(r"^(ring|rustls|tokio_rustls|_?aesni|_?gcm|x25519|bn_|webpki)", p): return "TLS"
    if re.search(r"^(pitu_bench|pitu|pitu_config)\b", p): return "our code"
    if re.search(r"^(tokio|mio|futures|parking_lot)", p): return "tokio"
    if re.search(r"^(hyper|http|httparse|bytes|httpdate|smallvec|h2)", p): return "hyper, h2, http, bytes"
    if re.search(r"^(memcpy|memmove|memset|memcmp|bcmp)", p): return "C library (copies, clock)"
    return "other"
total = collections.Counter(); names = collections.defaultdict(list)
for line in open(sys.argv[1]):
    m = re.match(r"\s*([\d.]+)%\s+(\S+)\s+\[(.)\] (.*?)\s*(?:-\s+-)?\s*$", line)
    if not m: continue
    p, g = float(m[1]), group(m[2], m[3], m[4]); total[g] += p; names[g].append((p, m[4][:110]))
cpu = float(sys.argv[2]) if len(sys.argv) > 2 else 0
scale = 100 / sum(total.values())
for g, p in total.most_common():
    print(f"{g}\t{p*scale:.1f}%" + (f"\t{p*scale*cpu/100:.1f} us" if cpu else ""))
    if len(sys.argv) > 3:
        for q, n in names[g][:int(sys.argv[3])]: print(f"\t\t{q:.2f}% {n}")
