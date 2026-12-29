use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;
struct Count;
static NOW: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Count {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        NOW.fetch_add(l.size(), Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        NOW.fetch_add(l.size(), Relaxed);
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        NOW.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static A: Count = Count;
use flate2::{Compress, Compression, FlushCompress, Status};
use zstd_safe::{CCtx, CParameter, InBuffer, OutBuffer, ResetDirective, zstd_sys::ZSTD_EndDirective as End};
const CHUNK: usize = 16 * 1024;
fn gzip(c: &mut Compress, data: &[u8], out: &mut [u8]) -> usize {
    c.reset();
    let mut total = 0;
    for part in data.chunks(CHUNK) {
        let mut at = 0;
        while at < part.len() {
            let (i, o) = (c.total_in(), c.total_out());
            c.compress(&part[at..], out, FlushCompress::None).unwrap();
            at += (c.total_in() - i) as usize;
            total += (c.total_out() - o) as usize;
        }
    }
    loop {
        let o = c.total_out();
        let s = c.compress(&[], out, FlushCompress::Finish).unwrap();
        total += (c.total_out() - o) as usize;
        if s == Status::StreamEnd {
            return total;
        }
    }
}
fn zstd(c: &mut CCtx, data: &[u8], out: &mut [u8]) -> usize {
    c.reset(ResetDirective::SessionOnly).unwrap();
    let mut total = 0;
    for part in data.chunks(CHUNK) {
        let mut i = InBuffer::around(part);
        while i.pos < part.len() {
            let mut o = OutBuffer::around(&mut *out);
            c.compress_stream2(&mut o, &mut i, End::ZSTD_e_continue).unwrap();
            total += o.pos();
        }
    }
    loop {
        let mut o = OutBuffer::around(&mut *out);
        let left = c
            .compress_stream2(&mut o, &mut InBuffer::around(&[]), End::ZSTD_e_end)
            .unwrap();
        total += o.pos();
        if left == 0 {
            return total;
        }
    }
}
fn time(mut f: impl FnMut() -> usize) -> (usize, f64) {
    let size = f();
    let mut best = f64::MAX;
    for _ in 0..7 {
        let t = Instant::now();
        let mut n = 0;
        while t.elapsed().as_millis() < 25 {
            f();
            n += 1;
        }
        best = best.min(t.elapsed().as_secs_f64() * 1e6 / n as f64);
    }
    (size, best)
}
fn main() {
    let files: Vec<_> = ["small.json", "small.js", "page.html", "app.css", "large.js"]
        .map(|n| (n, std::fs::read(format!("data/{n}")).unwrap()))
        .into();
    let mut out = vec![0; 32 * 1024];
    println!(
        "{:<22}{:>9} | {}",
        "",
        "KiB each",
        files
            .iter()
            .map(|(n, d)| format!("{:>10} {:<9}", n, d.len()))
            .collect::<String>()
    );
    let row = |name: String, mem: usize, cells: Vec<(usize, f64)>| {
        println!(
            "{name:<22}{:>9} | {}",
            mem / 1024,
            cells
                .iter()
                .map(|(s, us)| format!("{s:>8} {us:>8.0}us "))
                .collect::<String>()
        )
    };
    for (level, bits) in [(1, 15), (2, 15), (4, 15), (6, 15), (1, 13), (4, 13), (6, 13), (6, 12)] {
        let was = NOW.load(Relaxed);
        let mut c = Compress::new_gzip(Compression::new(level), bits);
        gzip(&mut c, &files[4].1, &mut out);
        let mem = NOW.load(Relaxed) - was;
        row(
            format!("gzip {level} window {}K", (1 << bits) / 1024),
            mem,
            files.iter().map(|(_, d)| time(|| gzip(&mut c, d, &mut out))).collect(),
        );
    }
    for (level, log) in [(1, 0), (3, 0), (1, 17), (3, 17), (1, 15), (3, 15), (5, 15)] {
        let mut c = CCtx::create();
        c.set_parameter(CParameter::CompressionLevel(level)).unwrap();
        if log > 0 {
            c.set_parameter(CParameter::WindowLog(log)).unwrap();
        }
        zstd(&mut c, &files[4].1, &mut out);
        let mem = c.sizeof();
        row(
            format!(
                "zstd {level} window {}",
                if log == 0 {
                    "default".into()
                } else {
                    format!("{}K", (1 << log) / 1024)
                }
            ),
            mem,
            files.iter().map(|(_, d)| time(|| zstd(&mut c, d, &mut out))).collect(),
        );
    }
}
