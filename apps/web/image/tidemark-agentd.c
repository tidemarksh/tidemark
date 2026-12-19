/*
 * tidemark-agentd.c — Ultra-lightweight (< 1 MiB RSS), zero-dependency desktop helper daemon
 * for Tidemark Web OS (x86_64, aarch64, riscv64).
 *
 * Listens on 0.0.0.0:7681 inside the Linux guest (only reachable from the browser page via
 * Tidemark's in-browser virtual network).
 *
 * Build: gcc -O2 -Wall -Wextra -pthread -o tidemark-agentd tidemark-agentd.c -lutil
 */

#define _GNU_SOURCE
#include <arpa/inet.h>
#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <limits.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <pty.h>
#include <pwd.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

#define AGENT_PORT 7681
#define DEFAULT_USER "dev"
#define MAX_BODY_BYTES (16 * 1024 * 1024)
#define MAX_HEAD_BYTES 16384
#define WS_GUID "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"

/* ---------- Dynamic string buffer ---------- */

typedef struct {
    char *data;
    size_t len;
    size_t cap;
} StrBuf;

static void sb_init(StrBuf *b, size_t cap) {
    b->cap = cap < 256 ? 256 : cap;
    b->data = malloc(b->cap);
    b->len = 0;
    if (b->data) b->data[0] = '\0';
}

static void sb_free(StrBuf *b) {
    free(b->data);
    b->data = NULL;
    b->len = b->cap = 0;
}

static void sb_reserve(StrBuf *b, size_t extra) {
    if (!b->data) return;
    if (b->len + extra + 1 <= b->cap) return;
    size_t ncap = b->cap * 2;
    while (ncap < b->len + extra + 1) ncap *= 2;
    char *p = realloc(b->data, ncap);
    if (!p) return;
    b->data = p;
    b->cap = ncap;
}

static void sb_append_n(StrBuf *b, const char *s, size_t n) {
    sb_reserve(b, n);
    if (!b->data) return;
    memcpy(b->data + b->len, s, n);
    b->len += n;
    b->data[b->len] = '\0';
}

static void sb_append(StrBuf *b, const char *s) {
    sb_append_n(b, s, strlen(s));
}

static void sb_append_json_str(StrBuf *b, const char *s) {
    sb_append_n(b, "\"", 1);
    for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
        char esc[8];
        switch (*p) {
            case '"':  sb_append_n(b, "\\\"", 2); break;
            case '\\': sb_append_n(b, "\\\\", 2); break;
            case '\b': sb_append_n(b, "\\b", 2); break;
            case '\f': sb_append_n(b, "\\f", 2); break;
            case '\n': sb_append_n(b, "\\n", 2); break;
            case '\r': sb_append_n(b, "\\r", 2); break;
            case '\t': sb_append_n(b, "\\t", 2); break;
            default:
                if (*p < 0x20) {
                    int n = snprintf(esc, sizeof(esc), "\\u%04x", *p);
                    sb_append_n(b, esc, (size_t)n);
                } else {
                    sb_append_n(b, (const char *)p, 1);
                }
        }
    }
    sb_append_n(b, "\"", 1);
}

/* ---------- SHA-1 & Base64 (RFC 6455 handshake) ---------- */

static uint32_t rol32(uint32_t v, int bits) {
    return (v << bits) | (v >> (32 - bits));
}

static void sha1_digest(const uint8_t *msg, size_t len, uint8_t out[20]) {
    uint32_t h[5] = {0x67452301u, 0xEFCDAB89u, 0x98BADCFEu, 0x10325476u, 0xC3D2E1F0u};
    size_t padded = ((len + 9 + 63) / 64) * 64;
    uint8_t *buf = calloc(1, padded);
    if (!buf) return;
    memcpy(buf, msg, len);
    buf[len] = 0x80;
    uint64_t bitlen = (uint64_t)len * 8;
    for (int i = 0; i < 8; i++) buf[padded - 1 - i] = (uint8_t)(bitlen >> (i * 8));

    for (size_t off = 0; off < padded; off += 64) {
        uint32_t w[80];
        for (int i = 0; i < 16; i++) {
            w[i] = ((uint32_t)buf[off + i * 4] << 24) |
                   ((uint32_t)buf[off + i * 4 + 1] << 16) |
                   ((uint32_t)buf[off + i * 4 + 2] << 8) |
                   ((uint32_t)buf[off + i * 4 + 3]);
        }
        for (int i = 16; i < 80; i++) w[i] = rol32(w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16], 1);
        uint32_t a = h[0], b = h[1], c = h[2], d = h[3], e = h[4];
        for (int i = 0; i < 80; i++) {
            uint32_t f, k;
            if (i < 20)      { f = (b & c) | ((~b) & d); k = 0x5A827999u; }
            else if (i < 40) { f = b ^ c ^ d;            k = 0x6ED9EBA1u; }
            else if (i < 60) { f = (b & c) | (b & d) | (c & d); k = 0x8F1BBCDCu; }
            else             { f = b ^ c ^ d;            k = 0xCA62C1D6u; }
            uint32_t temp = rol32(a, 5) + f + e + k + w[i];
            e = d; d = c; c = rol32(b, 30); b = a; a = temp;
        }
        h[0] += a; h[1] += b; h[2] += c; h[3] += d; h[4] += e;
    }
    free(buf);
    for (int i = 0; i < 5; i++) {
        out[i * 4]     = (uint8_t)(h[i] >> 24);
        out[i * 4 + 1] = (uint8_t)(h[i] >> 16);
        out[i * 4 + 2] = (uint8_t)(h[i] >> 8);
        out[i * 4 + 3] = (uint8_t)(h[i]);
    }
}

static void base64_encode(const uint8_t *in, size_t len, char *out) {
    static const char tbl[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    size_t j = 0;
    for (size_t i = 0; i < len; i += 3) {
        uint32_t v = (uint32_t)in[i] << 16;
        if (i + 1 < len) v |= (uint32_t)in[i + 1] << 8;
        if (i + 2 < len) v |= (uint32_t)in[i + 2];
        out[j++] = tbl[(v >> 18) & 63];
        out[j++] = tbl[(v >> 12) & 63];
        out[j++] = (i + 1 < len) ? tbl[(v >> 6) & 63] : '=';
        out[j++] = (i + 2 < len) ? tbl[v & 63] : '=';
    }
    out[j] = '\0';
}

/* ---------- I/O helpers ---------- */

static int write_all(int fd, const void *buf, size_t len) {
    const uint8_t *p = (const uint8_t *)buf;
    while (len > 0) {
        ssize_t n = send(fd, p, len, MSG_NOSIGNAL);
        if (n < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (n == 0) return -1;
        p += n;
        len -= (size_t)n;
    }
    return 0;
}

static int read_exact(int fd, void *buf, size_t len) {
    uint8_t *p = (uint8_t *)buf;
    while (len > 0) {
        ssize_t n = recv(fd, p, len, 0);
        if (n < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (n == 0) return -1;
        p += n;
        len -= (size_t)n;
    }
    return 0;
}

static void send_http(int fd, int status, const char *ct, const void *body, size_t len) {
    const char *reason = (status == 200) ? "OK" :
                         (status == 400) ? "Bad Request" :
                         (status == 404) ? "Not Found" : "Internal Server Error";
    char head[512];
    int hlen = snprintf(
        head, sizeof(head),
        "HTTP/1.1 %d %s\r\nContent-Type: %s\r\nContent-Length: %zu\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        status, reason, ct, len);
    if (write_all(fd, head, (size_t)hlen) == 0 && len > 0) {
        (void)write_all(fd, body, len);
    }
}

static void send_json_error(int fd, int status, const char *msg) {
    StrBuf sb;
    sb_init(&sb, 128);
    sb_append(&sb, "{\"error\":");
    sb_append_json_str(&sb, msg);
    sb_append(&sb, "}");
    send_http(fd, status, "application/json; charset=utf-8", sb.data, sb.len);
    sb_free(&sb);
}

/* ---------- URL & minimal JSON field helpers ---------- */

static int hex_val(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

static void url_decode(const char *src, size_t slen, char *dst, size_t dcap) {
    size_t j = 0;
    for (size_t i = 0; i < slen && j + 1 < dcap; i++) {
        if (src[i] == '%' && i + 2 < slen) {
            int hi = hex_val(src[i + 1]), lo = hex_val(src[i + 2]);
            if (hi >= 0 && lo >= 0) {
                dst[j++] = (char)((hi << 4) | lo);
                i += 2;
                continue;
            }
        } else if (src[i] == '+') {
            dst[j++] = ' ';
            continue;
        }
        dst[j++] = src[i];
    }
    dst[j] = '\0';
}

static bool query_param(const char *query, const char *key, char *out, size_t cap) {
    if (!query || !*query) return false;
    size_t klen = strlen(key);
    const char *p = query;
    while (*p) {
        const char *amp = strchr(p, '&');
        size_t part_len = amp ? (size_t)(amp - p) : strlen(p);
        if (part_len > klen && strncmp(p, key, klen) == 0 && p[klen] == '=') {
            url_decode(p + klen + 1, part_len - klen - 1, out, cap);
            return true;
        }
        if (!amp) break;
        p = amp + 1;
    }
    return false;
}

/* Extract a string value for `"key":"..."` from flat JSON objects. */
static bool json_get_string(const char *json, const char *key, char *out, size_t cap) {
    char pat[128];
    snprintf(pat, sizeof(pat), "\"%s\"", key);
    const char *p = strstr(json, pat);
    if (!p) return false;
    p += strlen(pat);
    while (*p == ' ' || *p == '\t' || *p == '\n' || *p == '\r') p++;
    if (*p != ':') return false;
    p++;
    while (*p == ' ' || *p == '\t' || *p == '\n' || *p == '\r') p++;
    if (*p != '"') return false;
    p++;
    size_t j = 0;
    while (*p && *p != '"' && j + 1 < cap) {
        if (*p == '\\' && p[1]) {
            p++;
            switch (*p) {
                case 'n': out[j++] = '\n'; break;
                case 'r': out[j++] = '\r'; break;
                case 't': out[j++] = '\t'; break;
                default:  out[j++] = *p; break;
            }
        } else {
            out[j++] = *p;
        }
        p++;
    }
    out[j] = '\0';
    return true;
}

static bool json_get_int(const char *json, const char *key, int *out) {
    char pat[128];
    snprintf(pat, sizeof(pat), "\"%s\"", key);
    const char *p = strstr(json, pat);
    if (!p) return false;
    p += strlen(pat);
    while (*p == ' ' || *p == '\t' || *p == ':') p++;
    char *end = NULL;
    long v = strtol(p, &end, 10);
    if (end == p) return false;
    *out = (int)v;
    return true;
}

/* ---------- System & Service helpers ---------- */

static char g_os_name[128] = "Linux";
static pthread_mutex_t g_cpu_mu = PTHREAD_MUTEX_INITIALIZER;
static uint64_t g_prev_idle = 0, g_prev_total = 0;
static bool g_has_prev_cpu = false;

static void init_os_name(void) {
    FILE *f = fopen("/etc/os-release", "r");
    if (!f) return;
    char line[256];
    while (fgets(line, sizeof(line), f)) {
        if (strncmp(line, "PRETTY_NAME=", 12) == 0) {
            char *s = line + 12;
            size_t n = strlen(s);
            while (n > 0 && (s[n - 1] == '\n' || s[n - 1] == '\r' || s[n - 1] == '"')) s[--n] = '\0';
            if (*s == '"') s++;
            snprintf(g_os_name, sizeof(g_os_name), "%.127s", s);
            break;
        }
    }
    fclose(f);
}

static bool run_quiet(const char *path, char *const argv[]) {
    pid_t pid = fork();
    if (pid < 0) return false;
    if (pid == 0) {
        int devnull = open("/dev/null", O_RDWR);
        if (devnull >= 0) {
            dup2(devnull, 0);
            dup2(devnull, 1);
            dup2(devnull, 2);
            if (devnull > 2) close(devnull);
        }
        execv(path, argv);
        _exit(127);
    }
    int status = 0;
    while (waitpid(pid, &status, 0) < 0) {
        if (errno != EINTR) return false;
    }
    return WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

static bool service_active(const char *unit) {
    char *const argv[] = {"systemctl", "is-active", "--quiet", (char *)unit, NULL};
    return run_quiet("/bin/systemctl", argv);
}

static void append_services_json(StrBuf *sb) {
    bool code_inst = access("/opt/code-oss/bin/code-server-oss", X_OK) == 0;
    bool code_act = code_inst && service_active("code-oss.service");
    bool dock_inst = access("/usr/bin/docker", X_OK) == 0 || access("/usr/local/bin/docker", X_OK) == 0;
    bool dock_act = dock_inst && service_active("docker.service");
    bool dock_sock = dock_inst && service_active("docker.socket");
    char tmp[256];
    snprintf(
        tmp, sizeof(tmp),
        "{\"codeOssInstalled\":%s,\"codeOssActive\":%s,\"dockerInstalled\":%s,\"dockerActive\":%s,\"dockerSocketActive\":%s}",
        code_inst ? "true" : "false",
        code_act ? "true" : "false",
        dock_inst ? "true" : "false",
        dock_act ? "true" : "false",
        dock_sock ? "true" : "false");
    sb_append(sb, tmp);
}

static double read_cpu_percent(void) {
    FILE *f = fopen("/proc/stat", "r");
    if (!f) return 0.0;
    uint64_t v[8] = {0};
    int n = fscanf(f, "cpu %lu %lu %lu %lu %lu %lu %lu %lu",
                   &v[0], &v[1], &v[2], &v[3], &v[4], &v[5], &v[6], &v[7]);
    fclose(f);
    if (n < 4) return 0.0;
    uint64_t idle = v[3] + v[4];
    uint64_t total = 0;
    for (int i = 0; i < n; i++) total += v[i];

    double pct = 0.0;
    pthread_mutex_lock(&g_cpu_mu);
    if (g_has_prev_cpu && total > g_prev_total) {
        uint64_t dt = total - g_prev_total;
        uint64_t di = idle >= g_prev_idle ? (idle - g_prev_idle) : 0;
        pct = (1.0 - (double)di / (double)dt) * 100.0;
        if (pct < 0.0) pct = 0.0;
        if (pct > 100.0) pct = 100.0;
    }
    g_prev_idle = idle;
    g_prev_total = total;
    g_has_prev_cpu = true;
    pthread_mutex_unlock(&g_cpu_mu);
    return ((int)(pct * 10.0 + 0.5)) / 10.0;
}

typedef struct {
    int pid;
    char name[64];
    char user[32];
    char state[4];
    long rss_kb;
    char cmdline[164];
} ProcInfo;

typedef struct {
    int port;
    char addr[48];
    unsigned long inode;
    int pid;
    char process[64];
    bool internal;
} PortInfo;

static int cmp_proc_desc(const void *a, const void *b) {
    const ProcInfo *pa = (const ProcInfo *)a;
    const ProcInfo *pb = (const ProcInfo *)b;
    if (pb->rss_kb != pa->rss_kb) return (pb->rss_kb > pa->rss_kb) ? 1 : -1;
    return pa->pid - pb->pid;
}

static int cmp_port_asc(const void *a, const void *b) {
    return ((const PortInfo *)a)->port - ((const PortInfo *)b)->port;
}

static void parse_proc_tcp(const char *path, bool v6, PortInfo *ports, int *count, int max_ports) {
    FILE *f = fopen(path, "r");
    if (!f) return;
    char line[512];
    if (!fgets(line, sizeof(line), f)) { fclose(f); return; }
    while (fgets(line, sizeof(line), f) && *count < max_ports) {
        char local[80], state[8];
        unsigned long inode = 0;
        if (sscanf(line, "%*d: %79s %*s %7s %*s %*s %*s %*s %*s %lu", local, state, &inode) != 3) continue;
        if (strcmp(state, "0A") != 0) continue;
        char *colon = strchr(local, ':');
        if (!colon) continue;
        *colon = '\0';
        int port = (int)strtol(colon + 1, NULL, 16);
        char addr_str[48] = "0.0.0.0";
        if (!v6 && strlen(local) == 8) {
            uint32_t ip = (uint32_t)strtoul(local, NULL, 16);
            struct in_addr ia = { .s_addr = ip };
            inet_ntop(AF_INET, &ia, addr_str, sizeof(addr_str));
        } else if (v6 && strlen(local) == 32) {
            struct in6_addr ia6;
            for (int w = 0; w < 4; w++) {
                char seg[9];
                memcpy(seg, local + w * 8, 8);
                seg[8] = '\0';
                uint32_t word = (uint32_t)strtoul(seg, NULL, 16);
                memcpy(ia6.s6_addr + w * 4, &word, 4);
            }
            inet_ntop(AF_INET6, &ia6, addr_str, sizeof(addr_str));
        }
        bool exists = false;
        for (int i = 0; i < *count; i++) {
            if (ports[i].port == port) { exists = true; break; }
        }
        if (exists) continue;
        PortInfo *pi = &ports[(*count)++];
        pi->port = port;
        snprintf(pi->addr, sizeof(pi->addr), "%s", addr_str);
        pi->inode = inode;
        pi->pid = 0;
        snprintf(pi->process, sizeof(pi->process), "unknown");
        pi->internal = (port == AGENT_PORT || port == 53);
    }
    fclose(f);
}

static void handle_ping(int fd) {
    struct utsname u;
    memset(&u, 0, sizeof(u));
    (void)uname(&u);
    char host[128] = "tidemark";
    (void)gethostname(host, sizeof(host) - 1);
    long cpus = sysconf(_SC_NPROCESSORS_ONLN);
    if (cpus < 1) cpus = 1;

    StrBuf sb;
    sb_init(&sb, 512);
    sb_append(&sb, "{\"ok\":true,\"arch\":");
    sb_append_json_str(&sb, u.machine);
    sb_append(&sb, ",\"kernel\":");
    sb_append_json_str(&sb, u.release);
    sb_append(&sb, ",\"hostname\":");
    sb_append_json_str(&sb, host);
    sb_append(&sb, ",\"os\":");
    sb_append_json_str(&sb, g_os_name);
    sb_append(&sb, ",\"user\":\"" DEFAULT_USER "\",\"home\":\"/home/" DEFAULT_USER "\",\"cpus\":");
    char num[64];
    snprintf(num, sizeof(num), "%ld,\"services\":", cpus);
    sb_append(&sb, num);
    append_services_json(&sb);
    sb_append(&sb, "}");
    send_http(fd, 200, "application/json; charset=utf-8", sb.data, sb.len);
    sb_free(&sb);
}

static void handle_stats(int fd) {
    double cpu_pct = read_cpu_percent();
    long cpus = sysconf(_SC_NPROCESSORS_ONLN);
    if (cpus < 1) cpus = 1;

    long mem_total = 0, mem_avail = -1, mem_free = 0, mem_cached = 0, mem_buffers = 0;
    FILE *fm = fopen("/proc/meminfo", "r");
    if (fm) {
        char k[64];
        long v = 0;
        while (fscanf(fm, "%63s %ld %*[^\n]\n", k, &v) == 2) {
            if (strcmp(k, "MemTotal:") == 0) mem_total = v;
            else if (strcmp(k, "MemAvailable:") == 0) mem_avail = v;
            else if (strcmp(k, "MemFree:") == 0) mem_free = v;
            else if (strcmp(k, "Cached:") == 0) mem_cached = v;
            else if (strcmp(k, "Buffers:") == 0) mem_buffers = v;
        }
        fclose(fm);
    }
    if (mem_avail < 0) mem_avail = mem_free;
    long mem_used = mem_total > mem_avail ? (mem_total - mem_avail) : 0;

    double uptime = 0.0, l1 = 0.0, l5 = 0.0, l15 = 0.0;
    FILE *fu = fopen("/proc/uptime", "r");
    if (fu) { (void)fscanf(fu, "%lf", &uptime); fclose(fu); }
    FILE *fl = fopen("/proc/loadavg", "r");
    if (fl) { (void)fscanf(fl, "%lf %lf %lf", &l1, &l5, &l15); fclose(fl); }

    PortInfo ports[128];
    int port_count = 0;
    parse_proc_tcp("/proc/net/tcp", false, ports, &port_count, 128);
    parse_proc_tcp("/proc/net/tcp6", true, ports, &port_count, 128);

    ProcInfo procs[256];
    int proc_count = 0;
    DIR *proc_dir = opendir("/proc");
    if (proc_dir) {
        struct dirent *de;
        while ((de = readdir(proc_dir)) != NULL) {
            if (!isdigit((unsigned char)de->d_name[0])) continue;
            int pid = atoi(de->d_name);
            char pbuf[128];
            char comm[64] = "";
            snprintf(pbuf, sizeof(pbuf), "/proc/%d/comm", pid);
            FILE *fc = fopen(pbuf, "r");
            if (!fc) continue;
            if (fgets(comm, sizeof(comm), fc)) {
                comm[strcspn(comm, "\r\n")] = '\0';
            }
            fclose(fc);

            if (proc_count < 256) {
                ProcInfo *pr = &procs[proc_count];
                memset(pr, 0, sizeof(*pr));
                pr->pid = pid;
                snprintf(pr->name, sizeof(pr->name), "%s", comm);
                snprintf(pr->state, sizeof(pr->state), "?");
                uid_t uid = 0;

                snprintf(pbuf, sizeof(pbuf), "/proc/%d/status", pid);
                FILE *fs = fopen(pbuf, "r");
                if (fs) {
                    char line[256];
                    while (fgets(line, sizeof(line), fs)) {
                        if (strncmp(line, "State:", 6) == 0) {
                            (void)sscanf(line + 6, " %3s", pr->state);
                        } else if (strncmp(line, "VmRSS:", 6) == 0) {
                            (void)sscanf(line + 6, " %ld", &pr->rss_kb);
                        } else if (strncmp(line, "Uid:", 4) == 0) {
                            unsigned int u = 0;
                            if (sscanf(line + 4, " %u", &u) == 1) uid = (uid_t)u;
                        }
                    }
                    fclose(fs);
                }
                if (uid == 0) snprintf(pr->user, sizeof(pr->user), "root");
                else if (uid == 1000) snprintf(pr->user, sizeof(pr->user), DEFAULT_USER);
                else {
                    struct passwd pw, *res = NULL;
                    char pwbuf[512];
                    if (getpwuid_r(uid, &pw, pwbuf, sizeof(pwbuf), &res) == 0 && res)
                        snprintf(pr->user, sizeof(pr->user), "%s", pw.pw_name);
                    else
                        snprintf(pr->user, sizeof(pr->user), "%u", (unsigned)uid);
                }

                snprintf(pbuf, sizeof(pbuf), "/proc/%d/cmdline", pid);
                int cfd = open(pbuf, O_RDONLY);
                if (cfd >= 0) {
                    ssize_t r = read(cfd, pr->cmdline, sizeof(pr->cmdline) - 1);
                    close(cfd);
                    if (r > 0) {
                        for (ssize_t i = 0; i < r - 1; i++) {
                            if (pr->cmdline[i] == '\0') pr->cmdline[i] = ' ';
                        }
                        pr->cmdline[r] = '\0';
                    } else {
                        snprintf(pr->cmdline, sizeof(pr->cmdline), "%s", comm);
                    }
                } else {
                    snprintf(pr->cmdline, sizeof(pr->cmdline), "%s", comm);
                }
                proc_count++;
            }

            if (port_count > 0) {
                snprintf(pbuf, sizeof(pbuf), "/proc/%d/fd", pid);
                DIR *fdd = opendir(pbuf);
                if (fdd) {
                    struct dirent *fe;
                    while ((fe = readdir(fdd)) != NULL) {
                        if (fe->d_name[0] == '.') continue;
                        char lp[320], target[128];
                        snprintf(lp, sizeof(lp), "/proc/%d/fd/%.255s", pid, fe->d_name);
                        ssize_t rl = readlink(lp, target, sizeof(target) - 1);
                        if (rl > 9 && strncmp(target, "socket:[", 8) == 0) {
                            target[rl] = '\0';
                            unsigned long ino = strtoul(target + 8, NULL, 10);
                            for (int i = 0; i < port_count; i++) {
                                if (ports[i].inode == ino && ports[i].pid == 0) {
                                    ports[i].pid = pid;
                                    snprintf(ports[i].process, sizeof(ports[i].process), "%s", comm);
                                }
                            }
                        }
                    }
                    closedir(fdd);
                }
            }
        }
        closedir(proc_dir);
    }

    qsort(procs, (size_t)proc_count, sizeof(ProcInfo), cmp_proc_desc);
    qsort(ports, (size_t)port_count, sizeof(PortInfo), cmp_port_asc);

    struct timeval tv;
    gettimeofday(&tv, NULL);
    long long ts = (long long)tv.tv_sec * 1000LL + tv.tv_usec / 1000LL;

    StrBuf sb;
    sb_init(&sb, 4096);
    char head[384];
    snprintf(
        head, sizeof(head),
        "{\"cpuPercent\":%.1f,\"cpus\":%ld,\"memory\":{\"totalKb\":%ld,\"availableKb\":%ld,\"usedKb\":%ld,\"cachedKb\":%ld},"
        "\"uptimeSec\":%.1f,\"load\":[%.2f,%.2f,%.2f],\"processes\":[",
        cpu_pct, cpus, mem_total, mem_avail, mem_used, mem_cached + mem_buffers,
        uptime, l1, l5, l15);
    sb_append(&sb, head);

    int max_p = proc_count < 45 ? proc_count : 45;
    for (int i = 0; i < max_p; i++) {
        if (i > 0) sb_append_n(&sb, ",", 1);
        char pnum[96];
        snprintf(pnum, sizeof(pnum), "{\"pid\":%d,\"name\":", procs[i].pid);
        sb_append(&sb, pnum);
        sb_append_json_str(&sb, procs[i].name);
        sb_append(&sb, ",\"user\":");
        sb_append_json_str(&sb, procs[i].user);
        sb_append(&sb, ",\"state\":");
        sb_append_json_str(&sb, procs[i].state);
        snprintf(pnum, sizeof(pnum), ",\"rssKb\":%ld,\"cmdline\":", procs[i].rss_kb);
        sb_append(&sb, pnum);
        sb_append_json_str(&sb, procs[i].cmdline);
        sb_append_n(&sb, "}", 1);
    }

    sb_append(&sb, "],\"ports\":[");
    for (int i = 0; i < port_count; i++) {
        if (i > 0) sb_append_n(&sb, ",", 1);
        char pnum[128];
        snprintf(pnum, sizeof(pnum), "{\"port\":%d,\"address\":", ports[i].port);
        sb_append(&sb, pnum);
        sb_append_json_str(&sb, ports[i].addr);
        if (ports[i].pid > 0) {
            snprintf(pnum, sizeof(pnum), ",\"pid\":%d,\"process\":", ports[i].pid);
        } else {
            snprintf(pnum, sizeof(pnum), ",\"pid\":null,\"process\":");
        }
        sb_append(&sb, pnum);
        sb_append_json_str(&sb, ports[i].process);
        snprintf(pnum, sizeof(pnum), ",\"internal\":%s}", ports[i].internal ? "true" : "false");
        sb_append(&sb, pnum);
    }

    sb_append(&sb, "],\"services\":");
    append_services_json(&sb);
    snprintf(head, sizeof(head), ",\"ts\":%lld}", ts);
    sb_append(&sb, head);

    send_http(fd, 200, "application/json; charset=utf-8", sb.data, sb.len);
    sb_free(&sb);
}

/* ---------- Filesystem endpoints ---------- */

typedef struct {
    char name[256];
    char path[PATH_MAX];
    char type[12];
    long long size;
    long long mtime;
    char mode[12];
} FsItem;

static void format_mode(mode_t m, char out[12]) {
    out[0] = S_ISDIR(m) ? 'd' : S_ISLNK(m) ? 'l' : S_ISCHR(m) ? 'c' : S_ISBLK(m) ? 'b' : '-';
    out[1] = (m & S_IRUSR) ? 'r' : '-';
    out[2] = (m & S_IWUSR) ? 'w' : '-';
    out[3] = (m & S_IXUSR) ? 'x' : '-';
    out[4] = (m & S_IRGRP) ? 'r' : '-';
    out[5] = (m & S_IWGRP) ? 'w' : '-';
    out[6] = (m & S_IXGRP) ? 'x' : '-';
    out[7] = (m & S_IROTH) ? 'r' : '-';
    out[8] = (m & S_IWOTH) ? 'w' : '-';
    out[9] = (m & S_IXOTH) ? 'x' : '-';
    out[10] = '\0';
}

static int cmp_fs_item(const void *a, const void *b) {
    const FsItem *fa = (const FsItem *)a;
    const FsItem *fb = (const FsItem *)b;
    int da = strcmp(fa->type, "dir") == 0 ? 0 : 1;
    int db = strcmp(fb->type, "dir") == 0 ? 0 : 1;
    if (da != db) return da - db;
    return strcasecmp(fa->name, fb->name);
}

static void safe_chown_dev(const char *path) {
    if (strncmp(path, "/home/" DEFAULT_USER, strlen("/home/" DEFAULT_USER)) != 0) return;
    struct passwd pw, *res = NULL;
    char buf[512];
    if (getpwnam_r(DEFAULT_USER, &pw, buf, sizeof(buf), &res) == 0 && res) {
        (void)chown(path, pw.pw_uid, pw.pw_gid);
    }
}

static int mkdir_p(const char *path) {
    char tmp[PATH_MAX];
    snprintf(tmp, sizeof(tmp), "%s", path);
    size_t len = strlen(tmp);
    if (len == 0) return -1;
    if (tmp[len - 1] == '/' && len > 1) tmp[len - 1] = '\0';
    for (char *p = tmp + 1; *p; p++) {
        if (*p == '/') {
            *p = '\0';
            if (mkdir(tmp, 0755) != 0 && errno != EEXIST) return -1;
            safe_chown_dev(tmp);
            *p = '/';
        }
    }
    if (mkdir(tmp, 0755) != 0 && errno != EEXIST) return -1;
    safe_chown_dev(tmp);
    return 0;
}

static int rm_rf(const char *path) {
    struct stat st;
    if (lstat(path, &st) != 0) return -1;
    if (!S_ISDIR(st.st_mode)) return unlink(path);
    DIR *d = opendir(path);
    if (!d) return -1;
    struct dirent *de;
    while ((de = readdir(d)) != NULL) {
        if (strcmp(de->d_name, ".") == 0 || strcmp(de->d_name, "..") == 0) continue;
        char child[PATH_MAX];
        snprintf(child, sizeof(child), "%s/%s", path, de->d_name);
        (void)rm_rf(child);
    }
    closedir(d);
    return rmdir(path);
}

static void handle_fs_list(int fd, const char *query) {
    char req_path[PATH_MAX] = "/home/" DEFAULT_USER;
    (void)query_param(query, "path", req_path, sizeof(req_path));
    char resolved[PATH_MAX];
    if (!realpath(req_path, resolved)) {
        send_json_error(fd, 404, "directory not found");
        return;
    }
    DIR *d = opendir(resolved);
    if (!d) {
        send_json_error(fd, 404, "cannot open directory");
        return;
    }

    size_t cap = 64, count = 0;
    FsItem *items = malloc(cap * sizeof(FsItem));
    struct dirent *de;
    while ((de = readdir(d)) != NULL) {
        if (strcmp(de->d_name, ".") == 0 || strcmp(de->d_name, "..") == 0) continue;
        if (count == cap) {
            cap *= 2;
            FsItem *np = realloc(items, cap * sizeof(FsItem));
            if (!np) break;
            items = np;
        }
        FsItem *it = &items[count];
        snprintf(it->name, sizeof(it->name), "%s", de->d_name);
        if (strcmp(resolved, "/") == 0)
            snprintf(it->path, sizeof(it->path), "/%.255s", de->d_name);
        else {
            size_t rlen = strlen(resolved);
            if (rlen + 1 + strlen(de->d_name) >= sizeof(it->path)) continue;
            memcpy(it->path, resolved, rlen);
            it->path[rlen] = '/';
            strcpy(it->path + rlen + 1, de->d_name);
        }

        struct stat st;
        if (lstat(it->path, &st) != 0) continue;
        if (S_ISDIR(st.st_mode)) {
            snprintf(it->type, sizeof(it->type), "dir");
        } else if (S_ISLNK(st.st_mode)) {
            struct stat tst;
            snprintf(it->type, sizeof(it->type), (stat(it->path, &tst) == 0 && S_ISDIR(tst.st_mode)) ? "dir" : "symlink");
        } else if (S_ISREG(st.st_mode)) {
            snprintf(it->type, sizeof(it->type), "file");
        } else {
            snprintf(it->type, sizeof(it->type), "other");
        }
        it->size = (long long)st.st_size;
        it->mtime = (long long)st.st_mtime * 1000LL;
        format_mode(st.st_mode, it->mode);
        count++;
    }
    closedir(d);

    qsort(items, count, sizeof(FsItem), cmp_fs_item);

    StrBuf sb;
    sb_init(&sb, 2048);
    sb_append(&sb, "{\"path\":");
    sb_append_json_str(&sb, resolved);
    sb_append(&sb, ",\"entries\":[");
    for (size_t i = 0; i < count; i++) {
        if (i > 0) sb_append_n(&sb, ",", 1);
        sb_append(&sb, "{\"name\":");
        sb_append_json_str(&sb, items[i].name);
        sb_append(&sb, ",\"path\":");
        sb_append_json_str(&sb, items[i].path);
        sb_append(&sb, ",\"type\":");
        sb_append_json_str(&sb, items[i].type);
        char meta[128];
        snprintf(meta, sizeof(meta), ",\"size\":%lld,\"mtime\":%lld,\"mode\":", items[i].size, items[i].mtime);
        sb_append(&sb, meta);
        sb_append_json_str(&sb, items[i].mode);
        sb_append_n(&sb, "}", 1);
    }
    sb_append(&sb, "]}");
    free(items);

    send_http(fd, 200, "application/json; charset=utf-8", sb.data, sb.len);
    sb_free(&sb);
}

static void handle_fs_read(int fd, const char *query) {
    char target[PATH_MAX] = "";
    if (!query_param(query, "path", target, sizeof(target)) || target[0] != '/') {
        send_json_error(fd, 400, "absolute path required");
        return;
    }
    struct stat st;
    if (stat(target, &st) != 0 || !S_ISREG(st.st_mode)) {
        send_json_error(fd, 404, "file not found");
        return;
    }
    if (st.st_size > MAX_BODY_BYTES) {
        send_json_error(fd, 400, "file exceeds 16 MiB limit");
        return;
    }
    FILE *f = fopen(target, "rb");
    if (!f) {
        send_json_error(fd, 404, "cannot open file");
        return;
    }
    size_t sz = (size_t)st.st_size;
    uint8_t *buf = sz > 0 ? malloc(sz) : NULL;
    if (sz > 0 && (!buf || fread(buf, 1, sz, f) != sz)) {
        free(buf);
        fclose(f);
        send_json_error(fd, 500, "read failed");
        return;
    }
    fclose(f);
    send_http(fd, 200, "application/octet-stream", buf, sz);
    free(buf);
}

static void handle_fs_write(int fd, const char *query, const uint8_t *body, size_t body_len) {
    char target[PATH_MAX] = "";
    if (!query_param(query, "path", target, sizeof(target)) || target[0] != '/') {
        send_json_error(fd, 400, "absolute path required");
        return;
    }
    char parent[PATH_MAX];
    snprintf(parent, sizeof(parent), "%s", target);
    char *slash = strrchr(parent, '/');
    if (slash && slash != parent) {
        *slash = '\0';
        (void)mkdir_p(parent);
    }
    FILE *f = fopen(target, "wb");
    if (!f) {
        send_json_error(fd, 500, "cannot write file");
        return;
    }
    if (body_len > 0 && fwrite(body, 1, body_len, f) != body_len) {
        fclose(f);
        send_json_error(fd, 500, "write failed");
        return;
    }
    fclose(f);
    safe_chown_dev(target);

    StrBuf sb;
    sb_init(&sb, 256);
    sb_append(&sb, "{\"ok\":true,\"path\":");
    sb_append_json_str(&sb, target);
    char tail[64];
    snprintf(tail, sizeof(tail), ",\"bytes\":%zu}", body_len);
    sb_append(&sb, tail);
    send_http(fd, 200, "application/json; charset=utf-8", sb.data, sb.len);
    sb_free(&sb);
}

/* ---------- WebSocket PTY bridge ---------- */

static int ws_send_frame(int fd, uint8_t opcode, const void *payload, size_t len) {
    uint8_t head[10];
    size_t hlen = 0;
    head[0] = (uint8_t)(0x80 | (opcode & 0x0F));
    if (len < 126) {
        head[1] = (uint8_t)len;
        hlen = 2;
    } else if (len < 65536) {
        head[1] = 126;
        head[2] = (uint8_t)(len >> 8);
        head[3] = (uint8_t)(len & 0xFF);
        hlen = 4;
    } else {
        head[1] = 127;
        for (int i = 0; i < 8; i++) head[2 + i] = (uint8_t)((uint64_t)len >> ((7 - i) * 8));
        hlen = 10;
    }
    if (write_all(fd, head, hlen) != 0) return -1;
    if (len > 0 && write_all(fd, payload, len) != 0) return -1;
    return 0;
}

static void set_winsize(int master_fd, int rows, int cols) {
    if (rows < 4) rows = 4;
    if (rows > 500) rows = 500;
    if (cols < 10) cols = 10;
    if (cols > 500) cols = 500;
    struct winsize ws = { .ws_row = (unsigned short)rows, .ws_col = (unsigned short)cols };
    (void)ioctl(master_fd, TIOCSWINSZ, &ws);
}

static void handle_pty_ws(int fd, const char *ws_key, const char *query) {
    if (!ws_key || !*ws_key) {
        send_json_error(fd, 400, "missing Sec-WebSocket-Key");
        return;
    }
    char concat[256];
    snprintf(concat, sizeof(concat), "%s%s", ws_key, WS_GUID);
    uint8_t digest[20];
    sha1_digest((const uint8_t *)concat, strlen(concat), digest);
    char accept[64];
    base64_encode(digest, 20, accept);

    char resp[256];
    int rlen = snprintf(
        resp, sizeof(resp),
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: %s\r\n\r\n",
        accept);
    if (write_all(fd, resp, (size_t)rlen) != 0) return;

    char cols_s[16] = "80", rows_s[16] = "24";
    char cwd[PATH_MAX] = "/home/" DEFAULT_USER;
    char cmd[2048] = "";
    (void)query_param(query, "cols", cols_s, sizeof(cols_s));
    (void)query_param(query, "rows", rows_s, sizeof(rows_s));
    (void)query_param(query, "cwd", cwd, sizeof(cwd));
    (void)query_param(query, "cmd", cmd, sizeof(cmd));

    int cols = atoi(cols_s); if (cols <= 0) cols = 80;
    int rows = atoi(rows_s); if (rows <= 0) rows = 24;

    int master_fd = -1, slave_fd = -1;
    struct winsize ws = { .ws_row = (unsigned short)rows, .ws_col = (unsigned short)cols };
    if (openpty(&master_fd, &slave_fd, NULL, NULL, &ws) != 0) return;

    struct passwd pw, *res = NULL;
    char pwbuf[1024];
    bool has_pw = (getpwnam_r(DEFAULT_USER, &pw, pwbuf, sizeof(pwbuf), &res) == 0 && res != NULL);

    gid_t groups[32];
    int ngroups = 32;
    if (has_pw) {
        if (getgrouplist(pw.pw_name, pw.pw_gid, groups, &ngroups) < 0) {
            groups[0] = pw.pw_gid;
            ngroups = 1;
        }
    }

    pid_t pid = fork();
    if (pid < 0) {
        close(master_fd);
        close(slave_fd);
        return;
    }
    if (pid == 0) {
        close(master_fd);
        close(fd);
        setsid();
        (void)ioctl(slave_fd, TIOCSCTTY, 0);
        dup2(slave_fd, 0);
        dup2(slave_fd, 1);
        dup2(slave_fd, 2);
        if (slave_fd > 2) close(slave_fd);

        signal(SIGPIPE, SIG_DFL);
        signal(SIGCHLD, SIG_DFL);

        const char *home = "/root";
        const char *user = "root";
        const char *shell = "/bin/bash";
        if (has_pw) {
            if (geteuid() == 0 && pw.pw_uid != 0) {
                (void)setgroups((size_t)ngroups, groups);
                (void)setgid(pw.pw_gid);
                (void)setuid(pw.pw_uid);
            }
            home = pw.pw_dir;
            user = pw.pw_name;
            if (pw.pw_shell && access(pw.pw_shell, X_OK) == 0) shell = pw.pw_shell;
        }
        if (chdir(cwd) != 0 && chdir(home) != 0) (void)chdir("/");

        setenv("HOME", home, 1);
        setenv("USER", user, 1);
        setenv("LOGNAME", user, 1);
        setenv("SHELL", shell, 1);
        setenv("TERM", "xterm-256color", 1);
        setenv("COLORTERM", "truecolor", 1);
        setenv("LANG", "C.UTF-8", 1);
        setenv("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin", 1);

        if (cmd[0] != '\0') {
            execl(shell, shell, "-lc", cmd, (char *)NULL);
        } else {
            execl(shell, shell, "-l", (char *)NULL);
        }
        _exit(127);
    }

    close(slave_fd);

    uint8_t pty_buf[16384];
    struct pollfd pfds[2] = {
        { .fd = fd, .events = POLLIN },
        { .fd = master_fd, .events = POLLIN },
    };

    for (;;) {
        int pr = poll(pfds, 2, -1);
        if (pr < 0) {
            if (errno == EINTR) continue;
            break;
        }
        if (pfds[1].revents & (POLLIN | POLLHUP | POLLERR)) {
            ssize_t n = read(master_fd, pty_buf, sizeof(pty_buf));
            if (n <= 0) break;
            if (ws_send_frame(fd, 0x2, pty_buf, (size_t)n) != 0) break;
        }
        if (pfds[0].revents & (POLLIN | POLLHUP | POLLERR)) {
            uint8_t h[2];
            if (read_exact(fd, h, 2) != 0) break;
            uint8_t opcode = h[0] & 0x0F;
            bool masked = (h[1] & 0x80) != 0;
            uint64_t plen = h[1] & 0x7F;
            if (plen == 126) {
                uint8_t ext[2];
                if (read_exact(fd, ext, 2) != 0) break;
                plen = ((uint64_t)ext[0] << 8) | ext[1];
            } else if (plen == 127) {
                uint8_t ext[8];
                if (read_exact(fd, ext, 8) != 0) break;
                plen = 0;
                for (int i = 0; i < 8; i++) plen = (plen << 8) | ext[i];
            }
            if (plen > 1024 * 1024) break;
            uint8_t mask[4] = {0};
            if (masked && read_exact(fd, mask, 4) != 0) break;
            uint8_t *payload = plen > 0 ? malloc((size_t)plen + 1) : NULL;
            if (plen > 0 && (!payload || read_exact(fd, payload, (size_t)plen) != 0)) {
                free(payload);
                break;
            }
            if (payload) {
                if (masked) {
                    for (uint64_t i = 0; i < plen; i++) payload[i] ^= mask[i & 3];
                }
                payload[plen] = '\0';
            }
            if (opcode == 0x8) {
                free(payload);
                break;
            } else if (opcode == 0x9) {
                (void)ws_send_frame(fd, 0xA, payload, (size_t)plen);
            } else if (opcode == 0x2 && payload && plen > 0) {
                if (write(master_fd, payload, (size_t)plen) < 0) {
                    free(payload);
                    break;
                }
            } else if (opcode == 0x1 && payload && plen > 0) {
                char typ[32] = "";
                if (json_get_string((const char *)payload, "type", typ, sizeof(typ)) && strcmp(typ, "resize") == 0) {
                    int r = 24, c = 80;
                    (void)json_get_int((const char *)payload, "rows", &r);
                    (void)json_get_int((const char *)payload, "cols", &c);
                    set_winsize(master_fd, r, c);
                } else {
                    if (write(master_fd, payload, (size_t)plen) < 0) {
                        free(payload);
                        break;
                    }
                }
            }
            free(payload);
        }
    }

    close(master_fd);
    (void)kill(-pid, SIGHUP);
    (void)waitpid(pid, NULL, 0);
    uint8_t close_code[2] = {0x03, 0xE8}; /* 1000 */
    (void)ws_send_frame(fd, 0x8, close_code, 2);
}

/* ---------- Client dispatcher ---------- */

static void *client_thread(void *arg) {
    int fd = *(int *)arg;
    free(arg);

    char head[MAX_HEAD_BYTES];
    size_t hlen = 0;
    char *end = NULL;
    while (hlen + 1 < sizeof(head)) {
        ssize_t n = recv(fd, head + hlen, sizeof(head) - 1 - hlen, 0);
        if (n <= 0) { close(fd); return NULL; }
        hlen += (size_t)n;
        head[hlen] = '\0';
        end = strstr(head, "\r\n\r\n");
        if (end) break;
    }
    if (!end) { close(fd); return NULL; }

    size_t header_total = (size_t)(end + 4 - head);
    size_t extra_len = hlen - header_total;

    char method[16] = "", target[4096] = "";
    if (sscanf(head, "%15s %4095s", method, target) != 2) { close(fd); return NULL; }

    size_t content_len = 0;
    char upgrade[64] = "", ws_key[128] = "";
    char *line = strstr(head, "\r\n");
    while (line && line < end) {
        line += 2;
        char *next = strstr(line, "\r\n");
        if (!next || next > end) break;
        if (strncasecmp(line, "Content-Length:", 15) == 0) {
            content_len = strtoull(line + 15, NULL, 10);
        } else if (strncasecmp(line, "Upgrade:", 8) == 0) {
            const char *v = line + 8;
            while (*v == ' ' || *v == '\t') v++;
            size_t vl = (size_t)(next - v);
            if (vl >= sizeof(upgrade)) vl = sizeof(upgrade) - 1;
            memcpy(upgrade, v, vl);
            upgrade[vl] = '\0';
        } else if (strncasecmp(line, "Sec-WebSocket-Key:", 18) == 0) {
            const char *v = line + 18;
            while (*v == ' ' || *v == '\t') v++;
            size_t vl = (size_t)(next - v);
            if (vl >= sizeof(ws_key)) vl = sizeof(ws_key) - 1;
            memcpy(ws_key, v, vl);
            ws_key[vl] = '\0';
        }
        line = next;
    }

    char path[2048], query[2048] = "";
    char *q = strchr(target, '?');
    if (q) {
        size_t plen = (size_t)(q - target);
        if (plen >= sizeof(path)) plen = sizeof(path) - 1;
        memcpy(path, target, plen);
        path[plen] = '\0';
        snprintf(query, sizeof(query), "%s", q + 1);
    } else {
        snprintf(path, sizeof(path), "%s", target);
    }

    if (strcmp(path, "/ws/pty") == 0 && strcasecmp(upgrade, "websocket") == 0) {
        handle_pty_ws(fd, ws_key, query);
        close(fd);
        return NULL;
    }

    if (content_len > MAX_BODY_BYTES) {
        send_json_error(fd, 400, "payload too large");
        close(fd);
        return NULL;
    }
    uint8_t *body = malloc(content_len + 1);
    if (!body) { close(fd); return NULL; }
    size_t have = extra_len < content_len ? extra_len : content_len;
    if (have > 0) memcpy(body, head + header_total, have);
    if (have < content_len && read_exact(fd, body + have, content_len - have) != 0) {
        free(body);
        close(fd);
        return NULL;
    }
    body[content_len] = '\0';

    if (strcmp(method, "GET") == 0 && strcmp(path, "/api/ping") == 0) {
        handle_ping(fd);
    } else if (strcmp(method, "GET") == 0 && strcmp(path, "/api/stats") == 0) {
        handle_stats(fd);
    } else if (strcmp(method, "GET") == 0 && strcmp(path, "/api/fs/list") == 0) {
        handle_fs_list(fd, query);
    } else if (strcmp(method, "GET") == 0 && strcmp(path, "/api/fs/read") == 0) {
        handle_fs_read(fd, query);
    } else if (strcmp(method, "POST") == 0 && strcmp(path, "/api/fs/write") == 0) {
        handle_fs_write(fd, query, body, content_len);
    } else if (strcmp(method, "POST") == 0 && strcmp(path, "/api/fs/mkdir") == 0) {
        char p[PATH_MAX] = "";
        if (!json_get_string((const char *)body, "path", p, sizeof(p)) || p[0] != '/') {
            send_json_error(fd, 400, "absolute path required");
        } else if (mkdir_p(p) != 0) {
            send_json_error(fd, 500, "mkdir failed");
        } else {
            send_http(fd, 200, "application/json; charset=utf-8", "{\"ok\":true}", 11);
        }
    } else if (strcmp(method, "POST") == 0 && strcmp(path, "/api/fs/delete") == 0) {
        char p[PATH_MAX] = "";
        if (!json_get_string((const char *)body, "path", p, sizeof(p)) || p[0] != '/' ||
            strcmp(p, "/") == 0 || strcmp(p, "/home") == 0 || strcmp(p, "/home/" DEFAULT_USER) == 0) {
            send_json_error(fd, 400, "refusing to delete protected path");
        } else if (rm_rf(p) != 0) {
            send_json_error(fd, 500, "delete failed");
        } else {
            send_http(fd, 200, "application/json; charset=utf-8", "{\"ok\":true}", 11);
        }
    } else if (strcmp(method, "POST") == 0 && strcmp(path, "/api/fs/rename") == 0) {
        char src[PATH_MAX] = "", dst[PATH_MAX] = "";
        if (!json_get_string((const char *)body, "from", src, sizeof(src)) ||
            !json_get_string((const char *)body, "to", dst, sizeof(dst))) {
            send_json_error(fd, 400, "from and to required");
        } else if (rename(src, dst) != 0) {
            send_json_error(fd, 500, "rename failed");
        } else {
            safe_chown_dev(dst);
            send_http(fd, 200, "application/json; charset=utf-8", "{\"ok\":true}", 11);
        }
    } else if (strcmp(method, "POST") == 0 && strcmp(path, "/api/services/start") == 0) {
        char svc[64] = "";
        if (!json_get_string((const char *)body, "service", svc, sizeof(svc))) {
            send_json_error(fd, 400, "service required");
        } else {
            const char *unit = strcmp(svc, "code-oss") == 0 ? "code-oss.service" :
                               strcmp(svc, "docker") == 0 ? "docker.service" : NULL;
            if (!unit) {
                send_json_error(fd, 400, "unknown service");
            } else {
                char *const argv[] = {"systemctl", "start", (char *)unit, NULL};
                if (!run_quiet("/bin/systemctl", argv)) {
                    send_json_error(fd, 500, "systemctl start failed");
                } else {
                    StrBuf sb;
                    sb_init(&sb, 256);
                    sb_append(&sb, "{\"ok\":true,\"services\":");
                    append_services_json(&sb);
                    sb_append(&sb, "}");
                    send_http(fd, 200, "application/json; charset=utf-8", sb.data, sb.len);
                    sb_free(&sb);
                }
            }
        }
    } else {
        send_json_error(fd, 404, "not found");
    }

    free(body);
    close(fd);
    return NULL;
}

int main(void) {
    signal(SIGPIPE, SIG_IGN);
    /* Do NOT ignore SIGCHLD: POSIX SIG_IGN auto-reaps children and makes
     * waitpid() in run_quiet() fail with ECHILD! Every fork() is explicitly
     * reaped by run_quiet() or handle_ws_pty(). */
    init_os_name();

    int srv = socket(AF_INET, SOCK_STREAM, 0);
    if (srv < 0) { perror("socket"); return 1; }
    int opt = 1;
    setsockopt(srv, SOL_SOCKET, SO_REUSEADDR, &opt, sizeof(opt));

    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = INADDR_ANY;
    addr.sin_port = htons(AGENT_PORT);

    if (bind(srv, (struct sockaddr *)&addr, sizeof(addr)) != 0) { perror("bind"); return 1; }
    if (listen(srv, 64) != 0) { perror("listen"); return 1; }

    for (;;) {
        int cfd = accept(srv, NULL, NULL);
        if (cfd < 0) {
            if (errno == EINTR) continue;
            continue;
        }
        int *pfd = malloc(sizeof(int));
        if (!pfd) { close(cfd); continue; }
        *pfd = cfd;
        pthread_t th;
        pthread_attr_t attr;
        pthread_attr_init(&attr);
        pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
        if (pthread_create(&th, &attr, client_thread, pfd) != 0) {
            free(pfd);
            close(cfd);
        }
        pthread_attr_destroy(&attr);
    }
}
