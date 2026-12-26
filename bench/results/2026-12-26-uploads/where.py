"""Where a server spends its processor time: where.py <servers> <cells>, beside the scripts of bench/https

Needs perf, and builds of Pitu with symbols. Every number is a share of the samples in the server's own
processes. Network work that the kernel does at that moment for somebody else is in it too.
"""
import collections, ctypes, json, os, re, subprocess, sys

import run

DATA = f"{run.HERE}/perf.data"
CALLS = ("recvfrom", "read", "readv", "sendto", "write", "writev", "epoll_wait")


def copies():
    """Where memcpy and memmove are in the C library, which has no symbols for the version that this processor uses."""
    libc = ctypes.CDLL("libc.so.6")
    start = min(int(line.split("-")[0], 16) for line in open("/proc/self/maps") if "libc.so.6" in line)
    at = [ctypes.cast(getattr(libc, name), ctypes.c_void_p).value - start for name in ("memcpy", "memmove")]
    # The function is shorter than this, and what follows is of the same kind.
    return min(at) - 64, max(at) + 2048


COPIES = copies()


def kind(library, side, symbol):
    if side == "k":
        return "kernel: copies" if re.search(r"rep_movs|copy_(from|to)_iter|copy_user", symbol) else "kernel: the rest"
    if "libcrypto" in library or re.search(r"aesni|ghash|gcm|vaes|chacha|4ring|3aes", symbol):
        return "encryption"
    if library.startswith("libc.so"):
        if symbol.startswith("0x"):
            return "copies" if COPIES[0] <= int(symbol, 16) <= COPIES[1] else "C library: the rest"
        return "memory" if re.search(r"alloc|free", symbol) else "C library: the rest"
    if re.search(r"_rjem|jemalloc|tcache|arena_|sdallocx|ngx_p?(alloc|calloc|free)|ngx_create_pool", symbol):
        return "memory"
    if "libssl" in library:
        return "TLS without encryption"
    # The crate that a Rust function belongs to is the first one in its name.
    crate = re.search(r"Cs[0-9A-Za-z]+_(\d+)(\w+)", symbol)
    if crate:
        name = crate[2][:int(crate[1])]
        return {"rustls": "TLS without encryption"}.get(name, f"program: {name}")
    return "program: the rest"


def report(*options):
    """The lines of a report: share, library, side and symbol."""
    text = run.sh(f"perf report -i {DATA} -g none --percent-limit 0 {' '.join(options)} --sort dso,symbol 2>/dev/null").stdout
    for line in text.splitlines():
        found = re.match(r"\s+([\d.]+)%(?:\s+([\d.]+)%)?\s+(\S+)\s+\[(.)\]\s+(\S+)", line)
        if found:
            yield float(found[1]), found[3], found[4], found[5]


def loaded(cell, seconds, command):
    """Run `command` for the processes of the server while the load runs, and return what the load saw."""
    proto, size, connections, streams = cell.split(":")
    client = subprocess.Popen(
        f"ulimit -n 65536; exec taskset -c 1 {run.HERE}/https-load load to=127.0.0.1:8443 group={run.group(run.WEB)} "
        f"proto={proto} size={size} c={connections} m={streams} warm=2 for={seconds}", shell=True, stdout=subprocess.PIPE, text=True)
    run.sh("sleep 3")
    processes = ",".join(open(f"{run.group(run.WEB)}/cgroup.procs").read().split())
    done = run.sh(command.replace("PROCESSES", processes))
    assert done.returncode == 0, done.stderr[-300:]
    client.wait()
    return json.loads(client.stdout.read()), done.stderr


def look(server, cell):
    run.start(server)
    events = ",".join(f"syscalls:sys_enter_{name}" for name in CALLS)
    calls, counted = loaded(cell, 8, f"perf stat -x, -e {events} -p PROCESSES -- sleep 6")
    load, _ = loaded(cell, 12, f"perf record -q -g -F 1499 -p PROCESSES -o {DATA} -- sleep 10")
    each = calls["web_us"]
    print(f"== {server} {cell}: {calls['rps']}/s, {each:.0f} us of the server for each upload, failed {calls['failed'] + load['failed']}, "
          f"steal {calls['core_steal']}% and {load['core_steal']}%")
    counts = re.findall(r"^(\d+),.*?sys_enter_(\w+)", counted, re.M)
    print("  system calls for each upload: " + ", ".join(f"{name} {int(count) / 6 / calls['rps']:.2f}" for count, name in counts if int(count)))
    rows = list(report("--no-children"))
    total = sum(row[0] for row in rows)
    kinds = collections.Counter()
    for share, *what in rows:
        kinds[kind(*what)] += share * 100 / total
    small = sum(share for share in kinds.values() if share < 1)
    for name, share in kinds.most_common():
        if share >= 1:
            print(f"  {share:5.1f}%  {share * each / 100:5.1f} us  {name}")
    print(f"  {small:5.1f}%  {small * each / 100:5.1f} us  everything below 1%")
    print("  the kernel's part, by what asked for it:")
    for share, _, side, symbol in report("--children"):
        if side == "k" and re.match(r"__x64_sys_|asm_exc_page_fault|asm_sysvec", symbol) and share >= 0.7:
            print(f"  {share * 100 / total:5.1f}%  {share * each / total:5.1f} us  {symbol}")
    sys.stdout.flush()


if __name__ == "__main__":
    run.prepare()
    for cell in sys.argv[2].split(","):
        for server in sys.argv[1].split(","):
            look(server, cell)
    run.stop()
    print("DONE")
