// Sends the pointer apart from the picture, so that it never waits behind a large frame and moving it does not make the
// compositor copy the screen. Runs in its own thread with its own Wayland connection and TCP connection.
#define _GNU_SOURCE
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <unistd.h>
#include <wayland-client.h>
#include "cursor.h"
#include "ext-image-copy-capture.h"
#include "ext-image-capture-source.h"

#define MAX_IMAGE 256

enum { HIDE, MOVE, IMAGE };
struct msg { uint16_t kind; int16_t x, y; uint16_t w, h; }; // x, y: top left corner; an image follows as premultiplied ARGB

struct out { struct wl_output *wl; char name[64]; };
static struct out outs[8];
static int nouts, sock;
static const char *want;
static struct wl_display *dpy;
static struct wl_shm *shm;
static struct wl_seat *seat;
static struct ext_image_copy_capture_manager_v1 *mgr;
static struct ext_output_image_capture_source_manager_v1 *srcmgr;
static struct ext_image_copy_capture_cursor_session_v1 *cursor;
static struct ext_image_copy_capture_session_v1 *session;
static struct ext_image_copy_capture_frame_v1 *frame;
static struct wl_buffer *buffer;
static uint32_t *map;
static uint32_t format = ~0u;
static int W, H, bufw, bufh;             // announced size, size of the buffer
static int x, y, hotx, hoty;             // as the compositor says
static int shown_hotx, shown_hoty;       // of the image the Pi has: a new hotspot arrives before its image
static bool inside, have_image, moved;
unsigned long cursor_moves;              // for measurements

static void fail(const char *m) { fprintf(stderr, "pointer: %s\n", m); exit(1); } // the service starts it again

static void put(const void *p, size_t n) {
	while (n) {
		ssize_t r = send(sock, p, n, MSG_NOSIGNAL);
		if (r <= 0) fail("receiver gone");
		p = (const char *)p + r; n -= r;
	}
}
static void put_msg(int kind, int w, int h) {
	struct msg m = { kind, x - shown_hotx, y - shown_hoty, w, h };
	put(&m, sizeof m);
}

static void capture(void);

static void f_tr(void *d, struct ext_image_copy_capture_frame_v1 *f, uint32_t t) {}
static void f_dmg(void *d, struct ext_image_copy_capture_frame_v1 *f, int32_t a, int32_t b, int32_t w, int32_t h) {}
static void f_time(void *d, struct ext_image_copy_capture_frame_v1 *f, uint32_t a, uint32_t b, uint32_t c) {}
static void f_ready(void *d, struct ext_image_copy_capture_frame_v1 *f) {
	static uint32_t out[MAX_IMAGE * MAX_IMAGE];
	bool swap = format == WL_SHM_FORMAT_ABGR8888;
	for (int i = 0; i < bufw * bufh; i++) {
		uint32_t p = map[i];
		out[i] = swap ? (p & 0xff00ff00) | (p & 0xff) << 16 | (p >> 16 & 0xff) : p;
	}
	shown_hotx = hotx; shown_hoty = hoty; have_image = true;
	put_msg(IMAGE, bufw, bufh);
	put(out, (size_t)bufw * bufh * 4);
	if (!inside) put_msg(HIDE, 0, 0);
	moved = false;
	ext_image_copy_capture_frame_v1_destroy(f); frame = NULL;
	capture(); // completes when the image changes
}
static void f_fail(void *d, struct ext_image_copy_capture_frame_v1 *f, uint32_t reason) {
	// No image yet, or a new size. The next enter or constraints event starts again.
	ext_image_copy_capture_frame_v1_destroy(f); frame = NULL;
}
static const struct ext_image_copy_capture_frame_v1_listener frame_l = { f_tr, f_dmg, f_time, f_ready, f_fail };

static void capture(void) {
	if (frame || !session || format == ~0u || W < 1 || H < 1) return;
	if (W > MAX_IMAGE || H > MAX_IMAGE) fail("image too large");
	if (!buffer || W != bufw || H != bufh) {
		if (buffer) { wl_buffer_destroy(buffer); munmap(map, (size_t)bufw * bufh * 4); }
		bufw = W; bufh = H;
		size_t n = (size_t)W * H * 4;
		int fd = memfd_create("cursor", 0);
		if (fd < 0 || ftruncate(fd, n)) fail("memfd");
		map = mmap(NULL, n, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
		if (map == MAP_FAILED) fail("mmap");
		struct wl_shm_pool *pool = wl_shm_create_pool(shm, fd, n);
		buffer = wl_shm_pool_create_buffer(pool, 0, W, H, W * 4, format);
		wl_shm_pool_destroy(pool);
		close(fd);
	}
	frame = ext_image_copy_capture_session_v1_create_frame(session);
	ext_image_copy_capture_frame_v1_add_listener(frame, &frame_l, NULL);
	ext_image_copy_capture_frame_v1_attach_buffer(frame, buffer);
	ext_image_copy_capture_frame_v1_damage_buffer(frame, 0, 0, W, H);
	ext_image_copy_capture_frame_v1_capture(frame);
}

static void s_size(void *d, struct ext_image_copy_capture_session_v1 *s, uint32_t w, uint32_t h) { W = w; H = h; }
static void s_fmt(void *d, struct ext_image_copy_capture_session_v1 *s, uint32_t f) {
	if (f == WL_SHM_FORMAT_ARGB8888 || (f == WL_SHM_FORMAT_ABGR8888 && format == ~0u)) format = f;
}
static void s_dev(void *d, struct ext_image_copy_capture_session_v1 *s, struct wl_array *a) {}
static void s_dfmt(void *d, struct ext_image_copy_capture_session_v1 *s, uint32_t f, struct wl_array *a) {}
static void s_done(void *d, struct ext_image_copy_capture_session_v1 *s) { capture(); }
static void s_stop(void *d, struct ext_image_copy_capture_session_v1 *s) { fail("capture stopped"); }
static const struct ext_image_copy_capture_session_v1_listener session_l = { s_size, s_fmt, s_dev, s_dfmt, s_done, s_stop };

static void c_enter(void *d, struct ext_image_copy_capture_cursor_session_v1 *c) { inside = moved = true; capture(); }
static void c_leave(void *d, struct ext_image_copy_capture_cursor_session_v1 *c) { inside = false; moved = true; }
static void c_pos(void *d, struct ext_image_copy_capture_cursor_session_v1 *c, int32_t a, int32_t b) { x = a; y = b; moved = true; }
static void c_hot(void *d, struct ext_image_copy_capture_cursor_session_v1 *c, int32_t a, int32_t b) { hotx = a; hoty = b; }
static const struct ext_image_copy_capture_cursor_session_v1_listener cursor_l = { c_enter, c_leave, c_pos, c_hot };

static bool ready, has_pointer; // outputs are known; there is a mouse

static void follow(void) {
	if (cursor || !ready || !has_pointer) return;
	struct wl_output *o = NULL;
	for (int i = 0; i < nouts; i++) if (!strcmp(outs[i].name, want)) o = outs[i].wl;
	if (!o) fail("no such output");
	cursor = ext_image_copy_capture_manager_v1_create_pointer_cursor_session(mgr,
		ext_output_image_capture_source_manager_v1_create_source(srcmgr, o), wl_seat_get_pointer(seat));
	ext_image_copy_capture_cursor_session_v1_add_listener(cursor, &cursor_l, NULL);
	session = ext_image_copy_capture_cursor_session_v1_get_capture_session(cursor);
	ext_image_copy_capture_session_v1_add_listener(session, &session_l, NULL);
}
static void seat_caps(void *d, struct wl_seat *s, uint32_t caps) {
	// Sent right after binding, and again when a Bluetooth mouse connects later.
	if (caps & WL_SEAT_CAPABILITY_POINTER) has_pointer = true;
	follow();
}
static void seat_name(void *d, struct wl_seat *s, const char *n) {}
static const struct wl_seat_listener seat_l = { seat_caps, seat_name };

static void o_geo(void *d, struct wl_output *o, int32_t a, int32_t b, int32_t c, int32_t e, int32_t f, const char *g, const char *h, int32_t i) {}
static void o_mode(void *d, struct wl_output *o, uint32_t f, int32_t w, int32_t h, int32_t r) {}
static void o_done(void *d, struct wl_output *o) {}
static void o_scale(void *d, struct wl_output *o, int32_t s) {}
static void o_name(void *d, struct wl_output *o, const char *n) { snprintf(((struct out *)d)->name, 64, "%s", n); }
static void o_desc(void *d, struct wl_output *o, const char *n) {}
static const struct wl_output_listener out_l = { o_geo, o_mode, o_done, o_scale, o_name, o_desc };

static void global(void *d, struct wl_registry *r, uint32_t name, const char *i, uint32_t v) {
	if (!strcmp(i, "wl_shm")) shm = wl_registry_bind(r, name, &wl_shm_interface, 1);
	else if (!strcmp(i, "wl_seat") && !seat) {
		seat = wl_registry_bind(r, name, &wl_seat_interface, v < 5 ? v : 5);
		wl_seat_add_listener(seat, &seat_l, NULL);
	}
	else if (!strcmp(i, "wl_output") && nouts < 8 && v >= 4) {
		struct out *o = &outs[nouts++];
		o->wl = wl_registry_bind(r, name, &wl_output_interface, 4);
		wl_output_add_listener(o->wl, &out_l, o);
	}
	else if (!strcmp(i, "ext_image_copy_capture_manager_v1")) mgr = wl_registry_bind(r, name, &ext_image_copy_capture_manager_v1_interface, 1);
	else if (!strcmp(i, "ext_output_image_capture_source_manager_v1")) srcmgr = wl_registry_bind(r, name, &ext_output_image_capture_source_manager_v1_interface, 1);
}
static void gone(void *d, struct wl_registry *r, uint32_t n) {}
static const struct wl_registry_listener reg_l = { global, gone };

static void *loop(void *arg) {
	// One message for everything that arrived together.
	while (wl_display_dispatch(dpy) >= 0) {
		if (!moved || !have_image) continue;
		moved = false;
		put_msg(inside ? MOVE : HIDE, 0, 0);
		cursor_moves++;
	}
	fail("compositor gone");
	return NULL;
}

bool cursor_start(int fd, const char *output) {
	sock = fd; want = output;
	if (!(dpy = wl_display_connect(NULL))) return false;
	struct wl_registry *reg = wl_display_get_registry(dpy);
	wl_registry_add_listener(reg, &reg_l, NULL);
	wl_display_roundtrip(dpy);
	wl_display_roundtrip(dpy); // the outputs' names
	if (!shm || !seat || !mgr || !srcmgr) return false;
	ready = true;
	follow();
	pthread_t th;
	return !pthread_create(&th, NULL, loop, NULL);
}
