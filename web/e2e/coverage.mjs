// Line coverage of web/src from V8's own counters. A line counts when the source map leads to it from code (types, comments,
// plain markup and styles hold none), and is covered when any code on it ran in any suite.
import { existsSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { TraceMap, decodedMappings } from '@jridgewell/trace-mapping';

const SRC = resolve('src');
const covered = new Map(); // source file -> Set of lines
const scripts = new Map(); // url path -> { text, map, hits }
const own = (path) => path.startsWith(SRC + sep) && !path.endsWith('.css');

function script(url, source) {
	const path = new URL(url).pathname;
	if (!scripts.has(path)) {
		const file = join('build', path);
		const text = source ?? (existsSync(file) ? readFileSync(file, 'utf8') : null);
		const inline = source && /\/\/# sourceMappingURL=data:application\/json;[^,]*base64,([\w+/=]+)\s*$/.exec(source)?.[1];
		const map = inline ? Buffer.from(inline, 'base64').toString() : text && existsSync(file + '.map') ? readFileSync(file + '.map', 'utf8') : null;
		// A dev server names the sources of a module by their file name, a build relative to the chunk.
		scripts.set(path, text && map && !path.endsWith('.map') ? { text, map: JSON.parse(map), base: inline ? join('.', dirname(path)) : dirname(file), hits: new Uint8Array(text.length) } : null);
	}
	return scripts.get(path);
}

/** Adds what one page ran: the result of CDP `Profiler.takePreciseCoverage` (`source`: text of scripts not in build/). */
export function add(result, source = () => undefined) {
	for (const { url, functions } of result) {
		if (!/^http/.test(url)) continue;
		const s = script(url, source(url));
		if (!s) continue;
		// Outer functions and blocks come before the ones inside them: the innermost count wins.
		const ran = new Uint8Array(s.text.length);
		for (const f of functions) for (const r of f.ranges) ran.fill(r.count ? 1 : 0, r.startOffset, r.endOffset);
		for (let i = 0; i < ran.length; i++) s.hits[i] |= ran[i];
	}
}

/** Every mapped position of a script: calls `each(file, line, offset)`. */
function walk({ text, map, base }, each) {
	const trace = new TraceMap(map);
	const files = map.sources.map((s) => resolve(base, map.sourceRoot ?? '', s));
	let start = 0;
	for (const segments of decodedMappings(trace)) {
		for (const [column, source, line] of segments) if (source !== undefined && own(files[source])) each(files[source], line + 1, start + column);
		start = text.indexOf('\n', start) + 1 || text.length;
	}
}

/** Writes the lines this process covered. */
export function save(dir) {
	for (const s of scripts.values())
		if (s) walk(s, (file, line, at) => s.hits[at] && (covered.get(file) ?? covered.set(file, new Set()).get(file)).add(line));
	writeFileSync(join(dir, `${process.pid}.json`), JSON.stringify([...covered].map(([f, l]) => [f, [...l]])));
}

const percent = (hit, all) => `${((100 * hit) / (all || 1)).toFixed(1)}%`.padStart(6);

/** Prints covered and total lines per folder, and writes build/coverage.json: every file with its uncovered lines. */
export function report(dir) {
	const total = new Map();
	for (const f of readdirSync('build/_app', { recursive: true })) {
		const file = join('build/_app', f);
		if (!f.endsWith('.js') || !existsSync(file + '.map')) continue;
		const s = { text: readFileSync(file, 'utf8'), map: JSON.parse(readFileSync(file + '.map', 'utf8')), base: dirname(file) };
		walk(s, (src, line) => (total.get(src) ?? total.set(src, new Set()).get(src)).add(line));
	}
	const hit = new Map();
	for (const f of readdirSync(dir)) for (const [src, l] of JSON.parse(readFileSync(join(dir, f), 'utf8'))) for (const n of l) (hit.get(src) ?? hit.set(src, new Set()).get(src)).add(n);
	const files = [...total].map(([src, lines]) => {
		const missed = [...lines].filter((n) => !hit.get(src)?.has(n)).sort((a, b) => a - b);
		return { file: relative('.', src), lines: lines.size, covered: lines.size - missed.length, missed };
	});
	const table = (title, group, of) => {
		const sums = new Map();
		for (const f of of) {
			const s = sums.get(group(f)) ?? sums.set(group(f), [0, 0]).get(group(f));
			s[0] += f.covered;
			s[1] += f.lines;
		}
		console.log(`\n${title}`);
		for (const [k, [a, b]] of [...sums].sort()) console.log(`${percent(a, b)} ${String(a).padStart(6)}/${String(b).padEnd(6)} ${k}`);
	};
	const code = files.filter((f) => !/[/\\]i18n[/\\]/.test(f.file));
	table('Lines covered per folder', (f) => dirname(f.file), code);
	table('In total', (f) => (f.file.endsWith('.svelte') ? 'src/**/*.svelte' : 'src/**/*.ts (without the texts of src/lib/i18n)'), code);
	writeFileSync('build/coverage.json', JSON.stringify(files.sort((a, b) => b.missed.length - a.missed.length)));
}
