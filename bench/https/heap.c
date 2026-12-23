// For holes.py only, never a part of Pitu. When the file $HEAP.ask appears, it
// writes what glibc holds, trims the heap, and writes it again.
#define _GNU_SOURCE
#include <malloc.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
static long pss(void) {
    char line[256]; long value = 0; FILE *file = fopen("/proc/self/smaps_rollup", "r");
    while (file && fgets(line, sizeof line, file)) if (sscanf(line, "Pss: %ld", &value) == 1) break;
    if (file) fclose(file);
    return value;
}
static void show(FILE *out, const char *when) {
    struct mallinfo2 m = mallinfo2();
    fprintf(out, "%s pss %.1f MiB, heap %.1f, live %.1f, free %.1f (at the top %.1f), mapped apart %.1f\n", when,
            pss() / 1024.0, m.arena / 1048576.0, m.uordblks / 1048576.0, m.fordblks / 1048576.0, m.keepcost / 1048576.0, m.hblkhd / 1048576.0);
}
static void *wait_for(void *base) {
    char ask[256], name[256];
    snprintf(ask, sizeof ask, "%s.ask", (char *)base); snprintf(name, sizeof name, "%s.txt", (char *)base);
    for (;;) {
        usleep(200000);
        if (access(ask, F_OK)) continue;
        unlink(ask);
        FILE *out = fopen(name, "a");
        if (!out) continue;
        show(out, "before the trim:"); malloc_trim(0); show(out, "after the trim: ");
        fclose(out);
    }
}
__attribute__((constructor)) static void start(void) {
    pthread_t thread; char *base = getenv("HEAP");
    if (base) pthread_create(&thread, 0, wait_for, base);
}
