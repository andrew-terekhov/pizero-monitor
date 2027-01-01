// Test of the sender's change detection: random edits go through diff, make_strips and pack; the unpacked strips must
// rebuild the picture and never overlap. Build like sender.c in build.sh, with this file in place of sender.c; exit status 0 is success.
#define main sender_main
#include "sender.c"
#undef main
#include <assert.h>

static int rnd(int n) { return rand() % n; }

int main(void) {
	pthread_t th;
	for (int i = 0; i < THREADS; i++) pthread_create(&th, NULL, pool, NULL);
	for (int i = 0; i < MAXS; i++) strips[i].out = malloc(MAX_STRIP + 65536);
	int sizes[][2] = { { 1920, 1200 }, { 1366, 770 }, { 100, 37 }, { 4096, 4096 } }, fallback = 0, none = 0;
	int mixed = 0, single = 0;
	for (int k = 0; k < 12; k++) {
		W = sizes[k / 3][0]; H = sizes[k / 3][1]; depth = k % 3 * 2; // auto, 16, 32
		size_t px = (size_t)W * H;
		uint32_t *map = calloc(px, 4), *raw = malloc(MAX_STRIP + 65536);
		uint8_t *seen = malloc(px), *have = calloc(px, 1);
		uint32_t *remote = calloc(px, 4);
		memset(coarse, 0, sizeof coarse);
		shown = calloc(px, 4);
		struct buf b = { .map = (uint8_t *)map };
		cur_send = &b;
		for (int round = 0; round < 60; round++) {
			b.nd = 0;
			int mode = rnd(4); // 0 nothing changes, 1 small edits, 2 scattered pixels, 3 noise in large areas
			int edits = mode == 2 ? 20000 : 1 + rnd(6);
			for (int e = 0; mode && e < edits; e++) {
				int w = mode == 2 ? 1 : 1 + rnd(mode == 1 ? 40 : W), h = mode == 2 ? 1 : 1 + rnd(mode == 1 ? 40 : H);
				if (w > W) w = W;
				if (h > H) h = H;
				int x = rnd(W - w + 1), y = rnd(H - h + 1);
				uint32_t c = rand();
				for (int j = y; j < y + h; j++) for (int i = x; i < x + w; i++) map[(size_t)j * W + i] = mode == 3 ? (uint32_t)rand() : c;
				if (mode != 2) b.dmg[b.nd++] = (struct rect){ x, y, w, h };
			}
			if (mode == 0 || mode == 2) b.dmg[b.nd++] = (struct rect){ 0, 0, W, H };
			damage = b.dmg; ndamage = b.nd;
			run(diff, (H + TILE_H - 1) / TILE_H);
			assert(!memcmp(shown, map, px * 4));
			choose_depth();
			bool fine = true;
			for (int j = 0; j * TILE_H < H; j++) for (int i = 0; i * TILE_W < W; i++) fine &= dirty[j][i] != 2 || depth == 2 || busy[j][i] > 512;
			assert(fine);
			fallback += make_strips(1) < 0;
			int n = make_any_strips(), shorts = 0;
			for (int i = 0; i < n; i++) shorts += strips[i].bpp == 2;
			mixed += shorts && shorts < n; single += n && !shorts && !depth;
			assert(depth != 4 || !shorts); assert(depth != 2 || shorts == n);
			assert(n >= 0 && n <= MAXS);
			if (mode == 0) { assert(n == 0); none++; }
			note_depth(n, round);
			run(pack, n);
			memset(seen, 0, px);
			for (int i = 0; i < n; i++) {
				struct rect r = strips[i].r;
				int bpp = strips[i].bpp;
				assert(r.x >= 0 && r.y >= 0 && r.w > 0 && r.h > 0 && r.x + r.w <= W && r.y + r.h <= H);
				assert(strips[i].raw == r.w * r.h * bpp && strips[i].raw <= MAX_STRIP);
				const char *src = strips[i].out;
				if (strips[i].wire != strips[i].raw) {
					assert(LZ4_decompress_safe(src, (char *)raw, strips[i].wire, MAX_STRIP) == strips[i].raw);
					src = (char *)raw;
				}
				for (int y = 0; y < r.h; y++) {
					size_t o = (size_t)(r.y + y) * W + r.x;
					for (int x = 0; x < r.w; x++) assert(!seen[o + x]++);
					for (int x = 0; x < r.w; x++) {
						remote[o + x] = bpp == 4 ? ((uint32_t *)src)[(size_t)y * r.w + x] : ((uint16_t *)src)[(size_t)y * r.w + x];
						have[o + x] = bpp;
					}
				}
			}
			for (size_t i = 0; i < px; i++) {
				uint32_t p = map[i], q = remote[i];
				if (have[i] == 0) assert(p == 0);
				else if (have[i] == 4) assert(q == p);
				else {
					// Unpacked as the receiver does it, every channel is within half a step.
					int r = q >> 11, g = q >> 5 & 63, b = q & 31;
					r = r << 3 | r >> 2; g = g << 2 | g >> 4; b = b << 3 | b >> 2;
					assert(abs(r - (int)(p >> 16 & 255)) <= 4 && abs(g - (int)(p >> 8 & 255)) <= 2 && abs(b - (int)(p & 255)) <= 4);
				}
				if (!depth) assert(coarse[i / W / TILE_H][i % W / TILE_W] == (have[i] == 2));
			}
		}
		// Repainting must reach every coarse tile once, in bounded steps, and nothing else.
		int want = 0, got = 0, tiles = 0, n;
		for (int j = 0; j * TILE_H < H; j++) for (int i = 0; i * TILE_W < W; i++) want += coarse[j][i];
		if (want) assert(find_rested(0) == -1);
		while ((n = find_rested(1e9)) > 0) {
			assert(n * TILE_W * TILE_H * 4 <= REFINE);
			tiles += n;
			for (int j = 0; j * TILE_H < H; j++) for (int i = 0; i * TILE_W < W; i++) if (dirty[j][i]) { assert(coarse[j][i]); got++; }
			int s = make_any_strips();
			assert(s > 0);
			note_depth(s, 1e9);
		}
		assert(n == 0 && got == tiles && got <= want);
		for (int j = 0; j * TILE_H < H; j++) for (int i = 0; i * TILE_W < W; i++) assert(!coarse[j][i]);
		free(map); free(raw); free(seen); free(remote); free(have); free(shown);
	}
	assert(fallback && none && mixed && single);
	printf("ok, %d frames needed the fallback, %d had both depths\n", fallback, mixed);
	return 0;
}
