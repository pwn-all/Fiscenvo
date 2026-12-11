// ESC/POS bytes for thermal receipt printers (docs/POS.md, "Printing"): a bitmap becomes 1-bit raster images
// (`GS v 0`), plus init, feed and cut, and the cash drawer kick. Pure: no DOM, so `npm test` runs it under node.

/** Dots per line at 203 dpi for each paper width (mm). */
export const DOTS = { 58: 384, 80: 576 } as const;

/** Greyscale (1 byte per pixel) or RGBA (4) pixels, as in `ImageData`. */
export type Bitmap = { width: number; height: number; data: ArrayLike<number> };
/** 1-bit image: `ceil(width / 8)` bytes per row, leftmost dot in the high bit, 1 = printed (black). */
export type Bits = { width: number; height: number; data: Uint8Array };

/** ESC @: resets the printer (character mode, line spacing, alignment). */
export const INIT = Uint8Array.of(0x1b, 0x40);

/** ESC d n (feed n lines, so the last line clears the cutter or tear bar), then GS V 1 (partial cut). */
export const feedCut = (lines = 4) => Uint8Array.of(0x1b, 0x64, lines, 0x1d, 0x56, 0x01);

/**
 * ESC p m t1 t2: pulses the drawer connector. Pin 2 is m = 0, pin 5 is m = 1. t1 = 25 and t2 = 250 (on 50 ms, off
 * 500 ms in units of 2 ms), the values most drawers expect.
 */
export const drawerKick = (pin: 2 | 5 = 2) => Uint8Array.of(0x1b, 0x70, pin === 5 ? 1 : 0, 25, 250);

/** GS v 0 m=0 header: width in bytes, height in dots (little endian). */
export const rasterHeader = (bytesPerRow: number, rows: number) =>
	Uint8Array.of(0x1d, 0x76, 0x30, 0x00, bytesPerRow & 0xff, bytesPerRow >> 8, rows & 0xff, rows >> 8);

export function concat(...parts: Uint8Array[]): Uint8Array {
	const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
	let at = 0;
	for (const p of parts) {
		out.set(p, at);
		at += p.length;
	}
	return out;
}

/**
 * 1-bit image from greyscale or RGBA (transparent counts as white paper). A pixel darker than `level` is printed;
 * with `dither` the error is spread Floyd–Steinberg (7/16 right, 3/16 below left, 5/16 below, 1/16 below right),
 * for photos and logos. Text prints sharper without.
 */
export function toBits(img: Bitmap, dither = false, level = 128): Bits {
	const { width: w, height: h, data } = img;
	const ch = data.length / (w * h);
	const lum = new Float32Array(w * h);
	for (let i = 0; i < w * h; i++) {
		if (ch === 1) lum[i] = data[i];
		else {
			const p = i * ch;
			const a = ch === 4 ? data[p + 3] / 255 : 1;
			lum[i] = 255 - a * (255 - (0.299 * data[p] + 0.587 * data[p + 1] + 0.114 * data[p + 2]));
		}
	}
	const row = (w + 7) >> 3;
	const out = new Uint8Array(row * h);
	for (let y = 0; y < h; y++)
		for (let x = 0; x < w; x++) {
			const i = y * w + x;
			const dark = lum[i] < level;
			if (dark) out[y * row + (x >> 3)] |= 0x80 >> (x & 7);
			if (!dither) continue;
			const e = lum[i] - (dark ? 0 : 255);
			if (x + 1 < w) lum[i + 1] += (e * 7) / 16;
			if (y + 1 < h) {
				if (x > 0) lum[i + w - 1] += (e * 3) / 16;
				lum[i + w] += (e * 5) / 16;
				if (x + 1 < w) lum[i + w + 1] += e / 16;
			}
		}
	return { width: w, height: h, data: out };
}

/** The image as `GS v 0` blocks of at most `band` rows: many printers cannot take a taller block at once. */
export function raster(bits: Bits, band = 255): Uint8Array {
	const row = (bits.width + 7) >> 3;
	const parts: Uint8Array[] = [];
	for (let y = 0; y < bits.height; y += band) {
		const rows = Math.min(band, bits.height - y);
		parts.push(rasterHeader(row, rows), bits.data.subarray(y * row, (y + rows) * row));
	}
	return concat(...parts);
}
