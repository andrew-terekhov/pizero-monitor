// Waits for the Pi, then sends one Wayland output to it: damage from ext-image-copy-capture, only the tiles whose
// pixels really changed, LZ4, TCP.
// Usage: pizero-monitor-send ADDR PORT auto|16|32 WAIT_SECONDS OUTPUT HOOK
//   auto sends large areas of photos and video with 16 bits per pixel and repaints them with 32 once they rest.
//   HOOK is run as "HOOK output-on WIDTH HEIGHT" once the Pi has connected and must create OUTPUT in that size.
//   WAIT_SECONDS 0 waits forever. Exit status 3: nobody connected. PIZERO_MONITOR_STATS=1 prints statistics.
//   PIZERO_MONITOR_CURSOR=0 paints the pointer into the picture.
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <lz4.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include <wayland-client.h>
#include "cursor.h"
#include "ext-image-copy-capture.h"
#include "ext-image-capture-source.h"

#define NBUF 2
#define MAXR 64
#define MAXS 512
#define THREADS 4
#define TILE_W 64
#define TILE_H 16
#define MAX_SIDE 4096
#define COLS (MAX_SIDE / TILE_W)
#define BANDS (MAX_SIDE / TILE_H) // must not exceed MAXS, see make_strips
#define MAX_STRIP (MAX_SIDE * TILE_H * 4) // one band across the widest picture can exceed STRIP
#define STRIP (128 * 1024) // of 32-bit pixels: the unpacked strips have to fit into the Pi's 512 KiB cache together
#define INFLIGHT 2
#define SMALL (256 * 1024)  // auto: this much of photo-like tiles, as 32-bit pixels, still goes in full colour
#define HEAVY 900e3         // auto: bytes of a frame above which more tiles are treated like photos
#define REFINE (512 * 1024) // auto: size of one repaint, small so that a new picture does not wait long
#define REST 0.2            // auto: seconds without a change before the repaint
#define HELLO 0x31484e50u  // "PNH1": the pointer belongs into the picture
#define HELLO2 0x32484e50u // "PNH2": a second connection for the pointer follows
#define CURSOR 0x31434e50u // "PNC1": that connection
#define FRAME 0x32534e50u // "PNS2"
#define SHORT 0x8000      // in a strip's width: its pixels have 16 bits

struct rect { int x, y, w, h; };
struct strip { struct rect r; int bpp, raw, wire; char *out; };
struct hdr { uint32_t magic, id, reserved, count; };
struct shdr { uint16_t x, y, w, h; uint32_t wire; };

static struct wl_shm *shm;
static struct wl_output *output, *outs[8];
static char names[8][64];
static int nouts;
static struct ext_image_copy_capture_manager_v1 *mgr;
static struct ext_output_image_capture_source_manager_v1 *srcmgr;
static int W, H;
static int depth; // bytes per pixel, 0: choose for each tile
static uint32_t format = ~0u;
static bool sess_done, stopped, swap_rb;

struct buf { struct wl_buffer *wl; uint8_t *map; struct rect dmg[MAXR]; int nd; bool full; bool busy; double t0, t1; };
static struct buf bufs[NBUF];
static struct buf *cur;      // being captured
static struct buf *cur_send; // being sent
static int frame_state; // 0 waiting, 1 ready, 2 failed

static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cv = PTHREAD_COND_INITIALIZER;
static struct buf *full_q; // one frame waiting for the send thread
static bool quit;
static int sock = -1;
static uint32_t sent_id, acked_id;
static double sent_at[256];

static struct { double cap, comp, send, lat, latmax, wait; long frames, acks, strips; double raw, wire, damage; long same, refined; } st;

static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec / 1e9; }
static void die(const char *m) { perror(m); exit(1); }

/* --- worker pool --- */
static void (*job)(int, uint8_t *);
static int njobs, next_job, done_jobs;
static pthread_mutex_t pm = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t pc = PTHREAD_COND_INITIALIZER, pd = PTHREAD_COND_INITIALIZER;

static void *pool(void *arg) {
	(void)arg;
	uint8_t *tmp = malloc(MAX_STRIP + 65536);
	pthread_mutex_lock(&pm);
	for (;;) {
		while (next_job >= njobs) pthread_cond_wait(&pc, &pm);
		int i = next_job++;
		pthread_mutex_unlock(&pm);
		job(i, tmp);
		pthread_mutex_lock(&pm);
		if (++done_jobs == njobs) pthread_cond_signal(&pd);
	}
	return NULL;
}

// Calls fn(0..n-1) on the pool and waits for all of them.
static void run(void (*fn)(int, uint8_t *), int n) {
	if (!n) return;
	pthread_mutex_lock(&pm);
	job = fn; njobs = n; next_job = 0; done_jobs = 0;
	pthread_cond_broadcast(&pc);
	while (done_jobs < n) pthread_cond_wait(&pd, &pm);
	pthread_mutex_unlock(&pm);
}

/* --- finding what changed --- */
// Clients often report far more damage than they changed: a menu in a full-screen surface damages all of it.
static uint8_t *shown;               // the picture the receiver has, as captured
static uint8_t dirty[BANDS][COLS];   // 0 unchanged, otherwise bytes per pixel to send
static uint16_t busy[BANDS][COLS];   // pixels that differ from their left neighbour
static const struct rect *damage;
static int ndamage;

// Compares one band of tiles inside the damage with the shown picture, and brings that up to date.
static void diff(int band, uint8_t *tmp) {
	(void)tmp;
	const uint8_t *map = cur_send->map;
	int top = band * TILE_H, bottom = top + TILE_H < H ? top + TILE_H : H;
	memset(dirty[band], 0, sizeof dirty[band]);
	for (int i = 0; i < ndamage; i++) {
		struct rect r = damage[i];
		int y0 = r.y > top ? r.y : top, y1 = r.y + r.h < bottom ? r.y + r.h : bottom;
		if (y0 >= y1) continue;
		for (int c = r.x / TILE_W; c * TILE_W < r.x + r.w; c++) {
			int x0 = c * TILE_W > r.x ? c * TILE_W : r.x;
			int x1 = (c + 1) * TILE_W < r.x + r.w ? (c + 1) * TILE_W : r.x + r.w;
			for (int y = y0; y < y1; y++) {
				size_t o = ((size_t)y * W + x0) * 4, n = (size_t)(x1 - x0) * 4;
				if (!memcmp(shown + o, map + o, n)) continue;
				memcpy(shown + o, map + o, n);
				dirty[band][c] = 4;
			}
		}
	}
	for (int c = 0; !depth && c * TILE_W < W; c++) {
		if (!dirty[band][c]) continue;
		int x0 = c * TILE_W, n = W - x0 < TILE_W ? W - x0 : TILE_W, sum = 0;
		for (int y = top; y < bottom; y++) {
			const uint32_t *p = (const uint32_t *)shown + (size_t)y * W + x0;
			for (int x = 1; x < n; x++) sum += p[x] != p[x - 1];
		}
		busy[band][c] = sum;
	}
}

static int busy_limit = TILE_W * TILE_H / 2; // tiles above this are photo-like

// Colourful pages can be heavy without looking like photos. Completely flat tiles stay exact in any case.
static void adapt(double wire) {
	if (wire > HEAVY && busy_limit > 16) busy_limit /= 2;
	else if (wire < HEAVY / 3 && busy_limit < TILE_W * TILE_H / 2) busy_limit *= 2;
}

// Decides how each changed tile is sent. Flat areas, text and gradients keep their exact colours: they compress well,
// and a slightly wrong background is easy to see. Photos and video do not compress; there it is hard to see.
static void choose_depth(void) {
	int photo = 0;
	for (int b = 0; b * TILE_H < H; b++)
		for (int c = 0; c * TILE_W < W; c++) {
			if (!dirty[b][c]) continue;
			if (depth) dirty[b][c] = depth;
			else if (busy[b][c] > busy_limit) { dirty[b][c] = 2; photo++; }
		}
	if (depth || photo * TILE_W * TILE_H * 4 > SMALL) return;
	for (int b = 0; b * TILE_H < H; b++) for (int c = 0; c < COLS; c++) if (dirty[b][c]) dirty[b][c] = 4;
}

static struct strip strips[MAXS];

// Joins changed tiles of the same depth into strips that do not overlap. Runs of tiles in a band are joined across up to
// "gap" unchanged ones, but these are not degraded to 16 bits unless "gap" is COLS. Returns -1 if there are too many.
static int make_strips(int gap) {
	int n = 0, open[COLS], nopen = 0; // strips that end at the previous band
	for (int band = 0; band * TILE_H < H; band++) {
		int now_open[COLS], nnow = 0;
		int y = band * TILE_H, h = H - y < TILE_H ? H - y : TILE_H;
		for (int c = 0; c < COLS; c++) {
			if (!dirty[band][c]) continue;
			int last = c;
			int bytes = dirty[band][c], jump = bytes == 4 || gap == COLS ? gap : 0;
			for (int k = c + 1; k < COLS && k <= last + jump + 1; k++) {
				if (dirty[band][k] == bytes) last = k;
				else if (dirty[band][k]) break;
			}
			int x = c * TILE_W, w = (last + 1) * TILE_W < W ? (last + 1) * TILE_W - x : W - x;
			int s = -1;
			for (int i = 0; i < nopen; i++) {
				struct rect *r = &strips[open[i]].r;
				if (strips[open[i]].bpp == bytes && r->x == x && r->w == w && w * (r->h + h) * 4 <= STRIP) { s = open[i]; r->h += h; break; }
			}
			if (s < 0) {
				if (n == MAXS) return -1;
				s = n++;
				strips[s].r = (struct rect){ x, y, w, h };
				strips[s].bpp = bytes;
			}
			now_open[nnow++] = s;
			c = last;
		}
		memcpy(open, now_open, sizeof open);
		nopen = nnow;
	}
	return n;
}

static int make_any_strips(void) {
	int n = make_strips(1);
	if (n < 0) n = make_strips(COLS);
	if (n >= 0) return n;
	// Still too many: one depth for all gives at most one strip per band.
	for (int b = 0; b < BANDS; b++) for (int c = 0; c < COLS; c++) if (dirty[b][c]) dirty[b][c] = 2;
	return make_strips(COLS);
}

/* --- full colour for what rests --- */
static bool coarse[BANDS][COLS];         // the receiver has these tiles with 16 bits only
static double coarse_since[BANDS][COLS];

// Notes how the tiles under the first n strips were sent.
static void note_depth(int n, double t) {
	for (int i = 0; i < n; i++) {
		struct rect r = strips[i].r;
		for (int b = r.y / TILE_H; b * TILE_H < r.y + r.h; b++)
			for (int c = r.x / TILE_W; c * TILE_W < r.x + r.w; c++) { coarse[b][c] = strips[i].bpp == 2; coarse_since[b][c] = t; }
	}
}

// Puts coarse tiles that have rested into "dirty", up to REFINE bytes. Returns their number, or -1 if some are still too young.
static int find_rested(double t) {
	int n = 0;
	bool young = false;
	memset(dirty, 0, sizeof dirty);
	for (int b = 0; b * TILE_H < H; b++)
		for (int c = 0; c * TILE_W < W; c++) {
			if (!coarse[b][c]) continue;
			if (t - coarse_since[b][c] < REST) { young = true; continue; }
			dirty[b][c] = 4;
			if (++n * TILE_W * TILE_H * 4 >= REFINE) return n;
		}
	return n ? n : young ? -1 : 0;
}

static void pack(int i, uint8_t *tmp) {
	struct strip *s = &strips[i];
	int w = s->r.w, bpp = s->bpp;
	const uint8_t *src;
	s->raw = w * s->r.h * bpp;
	if (bpp == 4 && !swap_rb && w == W) {
		src = shown + (size_t)s->r.y * W * 4;
	} else {
		for (int y = 0; y < s->r.h; y++) {
			const uint32_t *restrict in = (const uint32_t *)(shown + ((size_t)(s->r.y + y) * W + s->r.x) * 4);
			if (bpp == 2) {
				uint16_t *restrict o = (uint16_t *)tmp + (size_t)y * w;
				int hi = swap_rb ? 0 : 16, lo = 16 - hi;
				for (int x = 0; x < w; x++) {
					uint32_t p = in[x], r = p >> hi & 0xff, g = p >> 8 & 0xff, l = p >> lo & 0xff;
					// The nearest value, not the next lower one: that would darken greys and tint them.
					o[x] = (r * 249 + 1014) >> 11 << 11 | (g * 253 + 505) >> 10 << 5 | (l * 249 + 1014) >> 11;
				}
			} else {
				uint32_t *restrict o = (uint32_t *)tmp + (size_t)y * w;
				if (swap_rb) for (int x = 0; x < w; x++) { uint32_t p = in[x]; o[x] = (p & 0xff) << 16 | (p & 0xff00) | (p >> 16 & 0xff); }
				else memcpy(o, in, w * 4);
			}
		}
		src = tmp;
	}
	int n = LZ4_compress_fast((const char *)src, s->out, s->raw, s->raw - 1, 2);
	if (n <= 0) { memcpy(s->out, src, s->raw); n = s->raw; } // wire == raw means uncompressed
	s->wire = n;
}

static void send_all(struct iovec *v, int n) {
	while (n) {
		ssize_t r = writev(sock, v, n > 512 ? 512 : n);
		if (r < 0) { if (errno == EINTR) continue; die("send"); }
		while (n && (size_t)r >= v->iov_len) { r -= v->iov_len; v++; n--; }
		if (n) { v->iov_base = (char *)v->iov_base + r; v->iov_len -= r; }
	}
}

static void *send_thread(void *arg) {
	(void)arg;
	static struct shdr sh[MAXS];
	static struct iovec iov[MAXS + 2];
	bool first = true;
	for (;;) {
		pthread_mutex_lock(&mu);
		int rested = 0;
		while (!quit && !full_q) {
			if (depth || sent_id != acked_id) { pthread_cond_wait(&cv, &mu); continue; }
			rested = find_rested(now());
			if (rested > 0) break;
			if (!rested) { pthread_cond_wait(&cv, &mu); continue; }
			struct timespec until;
			clock_gettime(CLOCK_MONOTONIC, &until);
			until.tv_nsec += 50000000;
			if (until.tv_nsec >= 1000000000) { until.tv_nsec -= 1000000000; until.tv_sec++; }
			pthread_cond_clockwait(&cv, &mu, CLOCK_MONOTONIC, &until);
		}
		if (quit) { pthread_mutex_unlock(&mu); return NULL; }
		struct buf *b = full_q;
		pthread_mutex_unlock(&mu);

		double t = now(), area = 0;
		struct rect all = { 0, 0, W, H };
		if (b) {
			cur_send = b;
			damage = b->full ? &all : b->dmg; ndamage = b->full ? 1 : b->nd;
			run(diff, (H + TILE_H - 1) / TILE_H);
			if (first) memset(dirty, 4, sizeof dirty); // the receiver has nothing yet
			first = false;
			choose_depth();
		}
		int n = make_any_strips();
		if (!depth) note_depth(n, t);
		for (int i = 0; b && i < ndamage; i++) area += (double)damage[i].w * damage[i].h * 4;
		if (!n) { // damage without a change
			pthread_mutex_lock(&mu);
			st.same++; st.damage += area;
			full_q = NULL;
			b->busy = false;
			pthread_cond_broadcast(&cv);
			pthread_mutex_unlock(&mu);
			continue;
		}
		run(pack, n);
		double t2 = now();
		struct hdr h = { FRAME, sent_id + 1, 0, n };
		double raw = 0, wire = 0;
		iov[0] = (struct iovec){ &h, sizeof h };
		iov[1] = (struct iovec){ sh, n * sizeof sh[0] };
		for (int i = 0; i < n; i++) {
			struct strip *s = &strips[i];
			sh[i] = (struct shdr){ s->r.x, s->r.y, s->r.w | (s->bpp == 2 ? SHORT : 0), s->r.h, s->wire };
			iov[i + 2] = (struct iovec){ s->out, s->wire };
			raw += s->raw; wire += s->wire;
		}
		if (b && raw > SMALL) adapt(wire);
		pthread_mutex_lock(&mu);
		while (!quit && sent_id - acked_id >= INFLIGHT) pthread_cond_wait(&cv, &mu);
		double t3 = now();
		sent_id++;
		sent_at[sent_id & 255] = b ? b->t1 : t; // capture finished
		pthread_mutex_unlock(&mu);
		send_all(iov, n + 2);
		double t4 = now();
		pthread_mutex_lock(&mu);
		st.frames++; st.strips += n; st.raw += raw; st.wire += wire; st.damage += area;
		if (b) st.cap += b->t1 - b->t0; else st.refined++;
		st.comp += t2 - t; st.wait += t3 - t2; st.send += t4 - t3;
		if (b) { full_q = NULL; b->busy = false; } // otherwise a frame that came meanwhile stays queued
		pthread_cond_broadcast(&cv);
		pthread_mutex_unlock(&mu);
	}
}

static void *ack_thread(void *arg) {
	(void)arg;
	uint32_t id;
	while (recv(sock, &id, 4, MSG_WAITALL) == 4) {
		pthread_mutex_lock(&mu);
		double l = now() - sent_at[id & 255];
		st.lat += l; if (l > st.latmax) st.latmax = l; st.acks++;
		acked_id = id;
		pthread_cond_broadcast(&cv);
		pthread_mutex_unlock(&mu);
	}
	fprintf(stderr, "receiver gone\n");
	pthread_mutex_lock(&mu); quit = true; pthread_cond_broadcast(&cv); pthread_mutex_unlock(&mu);
	return NULL;
}

/* --- wayland --- */
static void s_size(void *d, struct ext_image_copy_capture_session_v1 *s, uint32_t w, uint32_t h) { W = w; H = h; }
static void s_fmt(void *d, struct ext_image_copy_capture_session_v1 *s, uint32_t f) {
	if (f == WL_SHM_FORMAT_XRGB8888 || f == WL_SHM_FORMAT_ARGB8888) { format = f; swap_rb = false; }
	else if (format == ~0u && (f == WL_SHM_FORMAT_XBGR8888 || f == WL_SHM_FORMAT_ABGR8888)) { format = f; swap_rb = true; }
}
static void s_dev(void *d, struct ext_image_copy_capture_session_v1 *s, struct wl_array *a) {}
static void s_dfmt(void *d, struct ext_image_copy_capture_session_v1 *s, uint32_t f, struct wl_array *a) {}
static void s_done(void *d, struct ext_image_copy_capture_session_v1 *s) { sess_done = true; }
static void s_stop(void *d, struct ext_image_copy_capture_session_v1 *s) { stopped = true; }
static const struct ext_image_copy_capture_session_v1_listener sess_l = { s_size, s_fmt, s_dev, s_dfmt, s_done, s_stop };

static void f_tr(void *d, struct ext_image_copy_capture_frame_v1 *f, uint32_t t) {}
static void f_dmg(void *d, struct ext_image_copy_capture_frame_v1 *f, int32_t x, int32_t y, int32_t w, int32_t h) {
	if (x < 0) { w += x; x = 0; }
	if (y < 0) { h += y; y = 0; }
	if (x + w > W) w = W - x;
	if (y + h > H) h = H - y;
	if (w <= 0 || h <= 0) return;
	if (cur->nd == MAXR) { cur->full = true; return; }
	cur->dmg[cur->nd++] = (struct rect){ x, y, w, h };
}
static void f_time(void *d, struct ext_image_copy_capture_frame_v1 *f, uint32_t a, uint32_t b, uint32_t c) {}
static void f_ready(void *d, struct ext_image_copy_capture_frame_v1 *f) { frame_state = 1; }
static void f_fail(void *d, struct ext_image_copy_capture_frame_v1 *f, uint32_t r) { fprintf(stderr, "capture failed %u\n", r); frame_state = 2; }
static const struct ext_image_copy_capture_frame_v1_listener frame_l = { f_tr, f_dmg, f_time, f_ready, f_fail };

static void o_geo(void *d, struct wl_output *o, int32_t a, int32_t b, int32_t c, int32_t e, int32_t f, const char *g, const char *h, int32_t i) {}
static void o_mode(void *d, struct wl_output *o, uint32_t f, int32_t w, int32_t h, int32_t r) {}
static void o_done(void *d, struct wl_output *o) {}
static void o_scale(void *d, struct wl_output *o, int32_t s) {}
static void o_name(void *d, struct wl_output *o, const char *n) { snprintf(d, 64, "%s", n); }
static void o_desc(void *d, struct wl_output *o, const char *n) {}
static const struct wl_output_listener out_l = { o_geo, o_mode, o_done, o_scale, o_name, o_desc };

static void watch_link(int s) {
	int one = 1, idle = 2, cnt = 3, ms = 4000;
	setsockopt(s, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
	// A pulled cable sends no goodbye.
	setsockopt(s, SOL_SOCKET, SO_KEEPALIVE, &one, sizeof one);
	setsockopt(s, IPPROTO_TCP, TCP_KEEPIDLE, &idle, sizeof idle);
	setsockopt(s, IPPROTO_TCP, TCP_KEEPINTVL, &one, sizeof one);
	setsockopt(s, IPPROTO_TCP, TCP_KEEPCNT, &cnt, sizeof cnt);
	setsockopt(s, IPPROTO_TCP, TCP_USER_TIMEOUT, &ms, sizeof ms);
}

static void global(void *d, struct wl_registry *r, uint32_t name, const char *i, uint32_t v) {
	if (!strcmp(i, "wl_shm")) shm = wl_registry_bind(r, name, &wl_shm_interface, 1);
	else if (!strcmp(i, "wl_output") && nouts < 8 && v >= 4) {
		outs[nouts] = wl_registry_bind(r, name, &wl_output_interface, 4);
		wl_output_add_listener(outs[nouts], &out_l, names[nouts]);
		nouts++;
	}
	else if (!strcmp(i, "ext_image_copy_capture_manager_v1")) mgr = wl_registry_bind(r, name, &ext_image_copy_capture_manager_v1_interface, 1);
	else if (!strcmp(i, "ext_output_image_capture_source_manager_v1")) srcmgr = wl_registry_bind(r, name, &ext_output_image_capture_source_manager_v1_interface, 1);
}
static void gone(void *d, struct wl_registry *r, uint32_t n) {}
static const struct wl_registry_listener reg_l = { global, gone };

int main(int argc, char **argv) {
	if (argc != 7) { fprintf(stderr, "usage: pizero-monitor-send ADDR PORT auto|16|32 WAIT_SECONDS OUTPUT HOOK\n"); return 2; }
	depth = !strcmp(argv[3], "auto") ? 0 : atoi(argv[3]) == 32 ? 4 : 2;
	int wait_ms = atoi(argv[4]) * 1000;
	const char *want = argv[5];
	bool stats = getenv("PIZERO_MONITOR_STATS") && atoi(getenv("PIZERO_MONITOR_STATS"));

	int ls = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0), one = 1;
	setsockopt(ls, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
	// The USB address may not exist before a cable is connected.
	setsockopt(ls, IPPROTO_IP, IP_FREEBIND, &one, sizeof one);
	struct sockaddr_in a = { .sin_family = AF_INET, .sin_port = htons(atoi(argv[2])) };
	if (inet_pton(AF_INET, argv[1], &a.sin_addr) != 1) { fprintf(stderr, "bad address\n"); return 2; }
	if (bind(ls, (void *)&a, sizeof a) || listen(ls, 1)) die("bind");
	struct pollfd lp = { ls, POLLIN, 0 };
	if (poll(&lp, 1, wait_ms ? wait_ms : -1) != 1) return 3;
	sock = accept4(ls, NULL, NULL, SOCK_CLOEXEC);
	if (sock < 0) die("accept");
	watch_link(sock);
	struct timeval tv = { 5, 0 }, forever = { 0, 0 };
	setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
	uint32_t hello[3];
	if (recv(sock, hello, sizeof hello, MSG_WAITALL) != sizeof hello || (hello[0] != HELLO && hello[0] != HELLO2) ||
	    hello[1] - 1 >= MAX_SIDE || hello[2] - 1 >= MAX_SIDE) { fprintf(stderr, "not a pizero-monitor receiver\n"); return 1; }
	setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO, &forever, sizeof forever);
	int cursor_sock = -1;
	if (hello[0] == HELLO2) {
		uint32_t magic;
		if (poll(&lp, 1, 5000) != 1 || (cursor_sock = accept4(ls, NULL, NULL, SOCK_CLOEXEC)) < 0) { fprintf(stderr, "no pointer connection\n"); return 1; }
		watch_link(cursor_sock);
		setsockopt(cursor_sock, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
		if (recv(cursor_sock, &magic, 4, MSG_WAITALL) != 4 || magic != CURSOR) { fprintf(stderr, "bad pointer connection\n"); return 1; }
	}
	close(ls);
	char ws[12], hs[12];
	snprintf(ws, sizeof ws, "%u", hello[1]);
	snprintf(hs, sizeof hs, "%u", hello[2]);
	pid_t pid = fork();
	if (!pid) { execl(argv[6], argv[6], "output-on", ws, hs, NULL); _exit(127); }
	int status;
	if (pid < 0 || waitpid(pid, &status, 0) != pid || status) { fprintf(stderr, "hook failed\n"); return 1; }

	struct wl_display *dpy = wl_display_connect(NULL);
	if (!dpy) die("wayland");
	struct wl_registry *reg = wl_display_get_registry(dpy);
	wl_registry_add_listener(reg, &reg_l, NULL);
	wl_display_roundtrip(dpy);
	wl_display_roundtrip(dpy);
	for (int i = 0; i < nouts; i++)
		if (!strcmp(names[i], want)) output = outs[i];
	if (!output) { fprintf(stderr, "no such output\n"); return 1; }
	if (!shm || !output || !mgr || !srcmgr) { fprintf(stderr, "compositor lacks a protocol\n"); return 1; }
	const char *cenv = getenv("PIZERO_MONITOR_CURSOR");
	bool apart = cursor_sock >= 0 && !(cenv && !strcmp(cenv, "0")) && cursor_start(cursor_sock, want);
	struct ext_image_copy_capture_session_v1 *sess = ext_image_copy_capture_manager_v1_create_session(
		mgr, ext_output_image_capture_source_manager_v1_create_source(srcmgr, output),
		apart ? 0 : EXT_IMAGE_COPY_CAPTURE_MANAGER_V1_OPTIONS_PAINT_CURSORS);
	ext_image_copy_capture_session_v1_add_listener(sess, &sess_l, NULL);
	while (!sess_done && wl_display_dispatch(dpy) >= 0) {}
	if (format == ~0u) { fprintf(stderr, "no usable shm format\n"); return 1; }
	fprintf(stderr, "sending %s, %dx%d, %s bits per pixel, pointer %s\n", want, W, H, argv[3], apart ? "apart" : "in the picture");

	size_t sz = (size_t)W * H * 4;
	int fd = memfd_create("cap", 0);
	if (ftruncate(fd, sz * NBUF)) die("ftruncate");
	uint8_t *map = mmap(NULL, sz * NBUF, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
	struct wl_shm_pool *pl = wl_shm_create_pool(shm, fd, sz * NBUF);
	for (int i = 0; i < NBUF; i++)
		bufs[i] = (struct buf){ .wl = wl_shm_pool_create_buffer(pl, sz * i, W, H, W * 4, format), .map = map + sz * i };
	for (int i = 0; i < MAXS; i++) strips[i].out = malloc(MAX_STRIP + 65536);
	shown = calloc(1, sz);

	if ((uint32_t)W != hello[1] || (uint32_t)H != hello[2]) { fprintf(stderr, "output has the wrong size\n"); return 1; }

	pthread_t th;
	for (int i = 0; i < THREADS; i++) pthread_create(&th, NULL, pool, NULL);
	pthread_create(&th, NULL, send_thread, NULL);
	pthread_create(&th, NULL, ack_thread, NULL);

	double rep = now();
	struct rect prev[MAXR]; int nprev = 0; bool prev_full = true, first = true;
	int bi = 0;
	while (!quit && !stopped) {
		struct buf *b = &bufs[bi];
		pthread_mutex_lock(&mu);
		while (b->busy && !quit) pthread_cond_wait(&cv, &mu);
		pthread_mutex_unlock(&mu);
		if (quit) break;
		b->nd = 0; b->full = false; cur = b; frame_state = 0;
		struct ext_image_copy_capture_frame_v1 *f = ext_image_copy_capture_session_v1_create_frame(sess);
		ext_image_copy_capture_frame_v1_add_listener(f, &frame_l, NULL);
		ext_image_copy_capture_frame_v1_attach_buffer(f, b->wl);
		// What changed in the previous frame is stale in this buffer.
		if (prev_full || first) ext_image_copy_capture_frame_v1_damage_buffer(f, 0, 0, W, H);
		else for (int i = 0; i < nprev; i++) ext_image_copy_capture_frame_v1_damage_buffer(f, prev[i].x, prev[i].y, prev[i].w, prev[i].h);
		b->t0 = now();
		ext_image_copy_capture_frame_v1_capture(f);
		wl_display_flush(dpy);
		while (!frame_state && !quit) {
			while (wl_display_prepare_read(dpy)) wl_display_dispatch_pending(dpy);
			if (frame_state) { wl_display_cancel_read(dpy); break; }
			wl_display_flush(dpy);
			struct pollfd p = { wl_display_get_fd(dpy), POLLIN, 0 };
			if (poll(&p, 1, 200) > 0) { if (wl_display_read_events(dpy)) die("wayland read"); } else wl_display_cancel_read(dpy);
			wl_display_dispatch_pending(dpy);
			double t = now();
			if (stats && t - rep >= 1) {
				pthread_mutex_lock(&mu);
				double n = st.frames ? st.frames : 1, dt = t - rep, k = st.acks ? st.acks : 1;
				printf("fps %.1f  refining %.1f  unchanged %.1f  damage %.1f MB/s  raw %.1f MB/s  wire %.1f MB/s  per frame: capture-wait %.1f  queue %.1f  pack %.1f  send %.1f ms  strips %.0f  | captured-to-flip avg %.1f max %.1f ms\n",
					st.frames / dt, st.refined / dt, st.same / dt, st.damage / dt / 1e6, st.raw / dt / 1e6, st.wire / dt / 1e6, st.cap / n * 1e3, st.wait / n * 1e3, st.comp / n * 1e3, st.send / n * 1e3, st.strips / n, st.lat / k * 1e3, st.latmax * 1e3);
				fflush(stdout);
				memset(&st, 0, sizeof st);
				pthread_mutex_unlock(&mu);
				rep = t;
			}
		}
		ext_image_copy_capture_frame_v1_destroy(f);
		if (frame_state != 1) { if (frame_state == 2) usleep(20000); continue; }
		b->t1 = now();
		if (first) b->full = true;
		prev_full = b->full; nprev = b->nd; memcpy(prev, b->dmg, sizeof prev);
		pthread_mutex_lock(&mu);
		while (full_q && !quit) pthread_cond_wait(&cv, &mu);
		b->busy = true; full_q = b;
		pthread_cond_broadcast(&cv);
		pthread_mutex_unlock(&mu);
		first = false;
		bi = (bi + 1) % NBUF;
	}
	return 0;
}
