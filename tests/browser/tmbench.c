// tmbench: the basic operations every use of a machine is made of, each timed in the guest (CLOCK_MONOTONIC).
// One line per operation: "TMB <name> <value> <unit>". The browser test `basic_operations` runs it (TM_BENCH); the
// same program under another emulator gives the numbers to compare with. Built static, for the x86-64 baseline (the
// guest's processor model; no SSE4 or AVX), e.g. with musl:
//   x86_64-unknown-linux-musl-gcc -O2 -march=x86-64 -static -s -o tmbench tests/browser/tmbench.c -lm
#define _GNU_SOURCE
#include <fcntl.h>
#include <immintrin.h>
#include <math.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec * 1e-9;
}
static void out(const char *name, double v, const char *unit) {
  printf("TMB %s %.3f %s\n", name, v, unit);
  fflush(stdout);
}
static volatile uint64_t sink;

static int run(char *const argv[]) {
  pid_t p = fork();
  if (p == 0) {
    int null = open("/dev/null", O_RDWR);
    dup2(null, 0), dup2(null, 1), dup2(null, 2);
    execv(argv[0], argv);
    _exit(127);
  }
  int st;
  waitpid(p, &st, 0);
  return st;
}

// programs of the image, each run once with --version (different code each)
static const char *progs[] = {
    "/usr/bin/ls", "/usr/bin/cat", "/usr/bin/cp", "/usr/bin/mv", "/usr/bin/date", "/usr/bin/df",
    "/usr/bin/du", "/usr/bin/id", "/usr/bin/uname", "/usr/bin/sort", "/usr/bin/uniq", "/usr/bin/wc",
    "/usr/bin/head", "/usr/bin/tail", "/usr/bin/cut", "/usr/bin/tr", "/usr/bin/sed", "/usr/bin/grep",
    "/usr/bin/find", "/usr/bin/xargs", "/usr/bin/stat", "/usr/bin/touch", "/usr/bin/mkdir", "/usr/bin/ln",
    "/usr/bin/readlink", "/usr/bin/env", "/usr/bin/seq", "/usr/bin/tee", "/usr/bin/md5sum",
    "/usr/bin/sha256sum", "/usr/bin/base64", "/usr/bin/gzip", "/usr/bin/tar", "/usr/bin/ps", "/usr/bin/free",
    "/usr/bin/hostname", "/usr/bin/journalctl", "/usr/bin/systemctl", "/usr/bin/ip", "/usr/bin/ss",
    "/usr/bin/python3", "/usr/bin/perl", "/usr/bin/apt-get", "/usr/bin/dpkg", "/usr/bin/gpgv",
    "/usr/bin/openssl", "/usr/bin/curl", "/usr/bin/bash", "/usr/bin/sudo", "/usr/bin/less", 0};

static double programs_once(int *n) {
  double t = now();
  *n = 0;
  for (int i = 0; progs[i]; i++) {
    if (access(progs[i], X_OK) != 0) continue;
    char *argv[] = {(char *)progs[i], "--version", 0};
    run(argv);
    (*n)++;
  }
  return now() - t;
}

int main(int argc, char **argv) {
  const char *only = argc > 1 ? argv[1] : "";
#define WANT(x) (!*only || strstr(only, x))
  double t;
  int n;

  // programs started for the first time (cold), then again (their code met before)
  if (WANT("programs")) {
    double cold = programs_once(&n);
    out("programs_first", cold * 1e3 / n, "ms/program");
    double warm = programs_once(&n);
    out("programs_again", warm * 1e3 / n, "ms/program");
  }
  if (WANT("syscall")) {
    t = now();
    for (int i = 0; i < 200000; i++) sink += syscall(SYS_getppid);
    out("syscall_getppid", (now() - t) * 1e9 / 200000, "ns");
  }
  if (WANT("fault")) {
    size_t sz = 64 << 20;
    t = now();
    for (int r = 0; r < 8; r++) {
      char *p = mmap(0, sz, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
      madvise(p, sz, MADV_NOHUGEPAGE);
      for (size_t o = 0; o < sz; o += 4096) p[o] = 1;
      munmap(p, sz);
    }
    out("page_fault", (now() - t) * 1e6 / (8 * (sz >> 12)), "us");
  }
  if (WANT("fork")) {
    t = now();
    for (int i = 0; i < 500; i++) {
      pid_t p = fork();
      if (p == 0) _exit(0);
      waitpid(p, 0, 0);
    }
    out("fork_exit_wait", (now() - t) * 1e6 / 500, "us");
  }
  if (WANT("exec")) {
    char *a[] = {"/usr/bin/true", 0};
    run(a);
    t = now();
    for (int i = 0; i < 300; i++) run(a);
    out("fork_exec_true", (now() - t) * 1e6 / 300, "us");
  }
  if (WANT("pipe")) {
    int ab[2], ba[2];
    pipe(ab), pipe(ba);
    char c = 0;
    pid_t p = fork();
    if (p == 0) {
      for (int i = 0; i < 20000; i++) read(ab[0], &c, 1), write(ba[1], &c, 1);
      _exit(0);
    }
    t = now();
    for (int i = 0; i < 20000; i++) write(ab[1], &c, 1), read(ba[0], &c, 1);
    out("pipe_round_trip", (now() - t) * 1e6 / 20000, "us");
    waitpid(p, 0, 0);
  }
  if (WANT("sleep")) {
    struct timespec ms = {0, 1000000};
    t = now();
    for (int i = 0; i < 200; i++) nanosleep(&ms, 0);
    out("sleep_1ms", (now() - t) * 1e6 / 200, "us");
  }
  if (WANT("int")) {
    // integer work: a hash over a small array (translated code at its steadiest)
    uint64_t h = 1469598103934665603ull, a[256];
    for (int i = 0; i < 256; i++) a[i] = i * 2654435761u;
    t = now();
    for (int r = 0; r < 400000; r++)
      for (int i = 0; i < 256; i += 4) h = (h ^ a[i] ^ (a[i + 1] << 3) ^ (a[i + 2] >> 5) ^ a[i + 3]) * 1099511628211ull;
    sink += h;
    out("integer", (now() - t) * 1e9 / (400000.0 * 64), "ns/step");
  }
  if (WANT("fp")) {
    double x = 1.0, y = 0.0;
    t = now();
    for (int i = 0; i < 20000000; i++) {
      y += sqrt(x) * 0.5;
      x = x * 1.0000001 + 0.25;
    }
    sink += (uint64_t)y;
    out("float_scalar", (now() - t) * 1e9 / 20000000, "ns/step");
  }
  if (WANT("simd")) {
    // SSE: single-precision a*x+y and byte sums, over 16 MiB
    size_t m = 4 << 20;
    float *fx = aligned_alloc(16, m * 4), *fy = aligned_alloc(16, m * 4);
    for (size_t i = 0; i < m; i++) fx[i] = i * 0.5f, fy[i] = 1.0f;
    t = now();
    for (int r = 0; r < 20; r++) {
      __m128 a = _mm_set1_ps(1.0001f);
      for (size_t i = 0; i < m; i += 4)
        _mm_store_ps(fy + i, _mm_add_ps(_mm_mul_ps(a, _mm_load_ps(fx + i)), _mm_load_ps(fy + i)));
    }
    out("simd_float", (now() - t) * 1e9 / (20.0 * m), "ns/float");
    uint8_t *b = (uint8_t *)fx;
    __m128i s = _mm_setzero_si128(), z = _mm_setzero_si128();
    t = now();
    for (int r = 0; r < 20; r++)
      for (size_t i = 0; i < m * 4; i += 16) s = _mm_add_epi64(s, _mm_sad_epu8(_mm_loadu_si128((__m128i *)(b + i)), z));
    sink += _mm_cvtsi128_si64(s);
    out("simd_bytes", (now() - t) * 1e9 / (20.0 * m * 4), "ns/byte");
  }
  if (WANT("disk")) {
    size_t sz = 256 << 20, chunk = 1 << 20;
    char *buf = malloc(chunk);
    memset(buf, 7, chunk);
    int fd = open("/root/tmbench.dat", O_CREAT | O_TRUNC | O_WRONLY, 0644);
    t = now();
    for (size_t o = 0; o < sz; o += chunk) write(fd, buf, chunk);
    fsync(fd);
    out("disk_write", (sz >> 20) / (now() - t), "MiB/s");
    close(fd);
    int dc = open("/proc/sys/vm/drop_caches", O_WRONLY);
    if (dc >= 0) write(dc, "3\n", 2), close(dc);
    fd = open("/root/tmbench.dat", O_RDONLY);
    t = now();
    while (read(fd, buf, chunk) > 0) {
    }
    out("disk_read", (sz >> 20) / (now() - t), "MiB/s");
    close(fd);
    unlink("/root/tmbench.dat");
  }
  printf("TMB done\n");
  return 0;
}
