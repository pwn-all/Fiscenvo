#!/usr/bin/env node
// Renders the user and auditor manual (docs/manual/<lang>.md) to PDF with Playwright's Chromium.
//
//   node scripts/manual-pdf.mjs [docs/manual/en.md ...]   every docs/manual/*.md by default → .cache/manual/<lang>.pdf
//   node scripts/manual-pdf.mjs --check                     self-check of the Markdown converter (no browser)
//
// playwright-core is not a dependency of this repository. Point PLAYWRIGHT_CORE at an installed copy
// (PLAYWRIGHT_CORE=/path/to/node_modules/playwright-core) or install it next to the script; its Chromium
// must be installed (`npx playwright-core install chromium-headless-shell`).
// Right-to-left languages (docs/manual/ar.md, produced from en.md with DeepL) render right to left:
// the layout uses logical CSS properties only, and code stays left to right.
import assert from 'node:assert/strict';
import { mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { basename, dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const REPO = 'https://github.com/pwn-all/Fiscenvo/blob/main/';
const RTL = new Set(['ar', 'fa', 'he', 'ur']);

// --- Markdown → HTML: the subset the manual uses (GitHub flavour). ----------------------------------
// shortcut: no HTML blocks, setext headings or reference links; add them if the manual starts using them.

const esc = (s) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
const text = (html) => html.replace(/<[^>]+>/g, '').replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"').replace(/&amp;/g, '&');
/** GitHub's heading ids, so the table of contents links work in the PDF too. */
export const slug = (s) => s.toLowerCase().trim().replace(/[^\p{L}\p{M}\p{N}\s_-]/gu, '').replace(/\s/g, '-');

const BLOCK = /^\s*(```|#{1,6}\s|>|\|)|^\s*([-*+]|\d+[.)])\s+|^(-{3,}|\*{3,})\s*$/;
const ITEM = /^(\s*)([-*+]|\d+[.)])\s+(.*)$/;
const indentOf = (l) => l.match(/^\s*/)[0].length;

/** Links to other repository files point at GitHub: the PDF travels without the repository. */
function href(url, ctx) {
	if (/^([a-z]+:|#)/i.test(url)) return url;
	const [path, frag] = url.split('#');
	return REPO + relative(root, resolve(dirname(ctx.file), path)).replaceAll('\\', '/') + (frag ? `#${frag}` : '');
}

function inline(s, ctx) {
	const codes = [];
	s = s.replace(/`([^`]+)`/g, (_, c) => `\u0000${codes.push(`<code>${esc(c)}</code>`) - 1}\u0000`);
	s = esc(s)
		.replace(/!\[([^\]]*)\]\(([^)\s]+)\)/g, (_, alt, src) => `<img alt="${alt}" src="${/^[a-z]+:/i.test(src) ? src : pathToFileURL(resolve(dirname(ctx.file), src))}">`)
		.replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, (_, t, url) => `<a href="${href(url, ctx)}">${t}</a>`)
		.replace(/&lt;(https?:\/\/[^\s&]+)&gt;|(?<=^|[\s(])(https?:\/\/[^\s<]*[^\s<.,;:)])/gm, (_, a, b) => `<a href="${a ?? b}">${a ?? b}</a>`)
		.replace(/\*\*([\s\S]+?)\*\*/g, '<strong>$1</strong>')
		.replace(/(^|[^\w*])\*(?!\s)([\s\S]+?)\*(?!\w)/g, '$1<em>$2</em>')
		.replace(/ {2,}$|\\$/gm, '<br>')
		// ISO dates read left to right inside Arabic text too (otherwise bidi shows 2026-03-31 as 31-03-2026).
		.replace(/(?<![\w\/=."-])(\d{4}-\d{2}-\d{2})(?![\w-])/g, '<span dir="ltr">$1</span>');
	return s.replace(/\u0000(\d+)\u0000/g, (_, i) => codes[i]);
}

function table(rows, ctx) {
	const cells = (l) => l.trim().replace(/^\|/, '').replace(/\|$/, '').split(/(?<!\\)\|/).map((c) => c.trim().replace(/\\\|/g, '|'));
	const align = cells(rows[1]).map((c) => (c.endsWith(':') ? (c.startsWith(':') ? 'center' : 'end') : ''));
	const row = (l, tag) => `<tr>${cells(l).map((c, i) => `<${tag}${align[i] ? ` style="text-align:${align[i]}"` : ''}>${inline(c, ctx)}</${tag}>`).join('')}</tr>`;
	return `<table><thead>${row(rows[0], 'th')}</thead><tbody>${rows.slice(2).map((l) => row(l, 'td')).join('')}</tbody></table>\n`;
}

function list(lines, i, ctx) {
	const indent = indentOf(lines[i]);
	const first = lines[i].match(ITEM);
	const ordered = /\d/.test(first[2]);
	let items = '';
	while (i < lines.length) {
		const m = lines[i].match(ITEM);
		if (!m || m[1].length !== indent || /\d/.test(m[2]) !== ordered) break;
		const col = m[1].length + m[2].length + 1;
		const body = [m[3]];
		for (i++; i < lines.length; i++) {
			const l = lines[i];
			if (!l.trim()) {
				// A blank line continues the item only when indented content follows.
				if (lines[i + 1]?.trim() && indentOf(lines[i + 1]) > indent) body.push('');
				else break;
			} else if (indentOf(l) > indent || !BLOCK.test(l)) body.push(l.replace(new RegExp(`^ {0,${col}}`), ''));
			else break;
		}
		const html = render(body.join('\n'), ctx);
		const tight = html.match(/^<p>([\s\S]*?)<\/p>\n?([\s\S]*)$/);
		items += `<li>${tight && !tight[2].includes('<p>') ? tight[1] + tight[2] : html}</li>`;
	}
	const start = ordered && parseInt(first[2]) !== 1 ? ` start="${parseInt(first[2])}"` : '';
	return [ordered ? `<ol${start}>${items}</ol>\n` : `<ul>${items}</ul>\n`, i];
}

export function render(md, ctx) {
	const lines = md.replace(/<!--[\s\S]*?-->/g, '').replace(/\r/g, '').split('\n');
	let out = '';
	for (let i = 0; i < lines.length; ) {
		const l = lines[i];
		let m;
		if (!l.trim()) i++;
		else if (/^\s*```/.test(l)) {
			const start = ++i;
			while (i < lines.length && !/^\s*```/.test(lines[i])) i++;
			out += `<pre><code>${esc(lines.slice(start, i++).join('\n'))}</code></pre>\n`;
		} else if ((m = l.match(/^(#{1,6})\s+(.*?)\s*#*\s*$/))) {
			const html = inline(m[2], ctx);
			const base = slug(text(html));
			const n = ctx.ids.get(base) ?? 0;
			ctx.ids.set(base, n + 1);
			out += `<h${m[1].length} id="${n ? `${base}-${n}` : base}">${html}</h${m[1].length}>\n`;
			i++;
		} else if (/^(-{3,}|\*{3,})\s*$/.test(l)) {
			out += '<hr>\n';
			i++;
		} else if (l.startsWith('>')) {
			const inner = [];
			while (i < lines.length && lines[i].startsWith('>')) inner.push(lines[i++].replace(/^> ?/, ''));
			const alert = inner[0].match(/^\[!(\w+)\]\s*$/);
			const cls = alert ? alert[1].toLowerCase() : /^Screenshot:/i.test(inner[0]) ? 'shot' : '';
			out += `<blockquote${cls ? ` class="${cls}"` : ''}>${render(inner.slice(alert ? 1 : 0).join('\n'), ctx)}</blockquote>\n`;
		} else if (/^\s*\|/.test(l) && /^\s*\|?\s*:?-{2,}/.test(lines[i + 1] ?? '')) {
			const start = i;
			while (i < lines.length && /^\s*\|/.test(lines[i])) i++;
			out += table(lines.slice(start, i), ctx);
		} else if (ITEM.test(l)) {
			const [html, next] = list(lines, i, ctx);
			out += html;
			i = next;
		} else {
			const para = [l];
			while (++i < lines.length && lines[i].trim() && !BLOCK.test(lines[i])) para.push(lines[i]);
			out += `<p>${inline(para.join('\n'), ctx)}</p>\n`;
		}
	}
	return out;
}

const CSS = `
body { font: 10.5pt/1.55 'Noto Sans', 'Noto Sans Arabic', 'DejaVu Sans', sans-serif; color: #1b1f1e; margin: 0; }
:lang(ar) body, body:lang(ar) { font-family: 'Noto Naskh Arabic', 'Noto Sans Arabic', 'Noto Sans', sans-serif; font-size: 11.5pt; }
h1 { font-size: 24pt; color: #0e7c66; margin-block: 30mm 10pt; }
h2 { font-size: 16pt; color: #0e7c66; break-before: page; border-block-end: 1px solid #cfd8d5; padding-block-end: 4pt; margin-block: 0 10pt; }
h3 { font-size: 12.5pt; margin-block: 14pt 6pt; }
h4 { font-size: 11pt; margin-block: 10pt 4pt; }
h2, h3, h4 { break-after: avoid; }
p, li { orphans: 3; widows: 3; }
p { margin-block: 0 7pt; }
ul, ol { padding-inline-start: 18pt; margin-block: 3pt 8pt; }
li { margin-block: 2pt; }
li > p { margin-block: 2pt; }
table { border-collapse: collapse; inline-size: 100%; margin-block: 6pt 10pt; font-size: 9.5pt; }
tr { break-inside: avoid; }
th, td { border: 1px solid #d3dad8; padding: 3pt 5pt; text-align: start; vertical-align: top; overflow-wrap: anywhere; }
th { background: #eef5f3; }
code { font-family: 'DejaVu Sans Mono', monospace; font-size: 0.88em; background: #f1f3f2; padding-inline: 2pt; border-radius: 2pt; direction: ltr; unicode-bidi: isolate; overflow-wrap: anywhere; }
pre { background: #f4f6f5; padding: 6pt 8pt; border-radius: 4pt; white-space: pre-wrap; direction: ltr; text-align: left; font-size: 8.5pt; break-inside: avoid; }
pre code { background: none; padding: 0; }
blockquote { margin: 8pt 0; padding: 4pt 10pt; border-inline-start: 3pt solid #0e7c66; background: #f3f9f7; }
blockquote.warning, blockquote.caution { border-inline-start-color: #b54708; background: #fff7ed; }
blockquote.shot { border: 1px dashed #9aa5a2; background: #fafbfb; color: #5b6461; text-align: center; padding-block: 16pt; }
blockquote > :last-child { margin-block-end: 0; }
img { max-inline-size: 100%; }
a { color: #0b6e5a; text-decoration: none; }
hr { border: 0; border-block-start: 1px solid #cfd8d5; }
`;

export function html(md, file) {
	const lang = basename(file, '.md');
	const body = render(md, { file, ids: new Map() });
	const title = text(body.match(/<h1[^>]*>(.*?)<\/h1>/)?.[1] ?? 'Fiscenvo');
	return {
		lang,
		title,
		html: `<!doctype html><html lang="${lang}" dir="${RTL.has(lang) ? 'rtl' : 'ltr'}"><head><meta charset="utf-8"><title>${esc(title)}</title><style>${CSS}</style></head><body>${body}</body></html>`
	};
}

function selfCheck() {
	const ctx = { file: join(root, 'docs/manual/en.md'), ids: new Map() };
	assert.equal(slug('8. The FTA Audit File (FAF)'), '8-the-fta-audit-file-faf');
	assert.equal(slug('Roles & access'), 'roles--access');
	assert.match(render('## Roles\n\n## Roles', ctx), /id="roles">.*\n.*id="roles-1"/);
	assert.equal(
		render('Use `a<b>` and **bold** with [docs](../RELEASES.md#verify) and [top](#roles).', ctx),
		`<p>Use <code>a&lt;b&gt;</code> and <strong>bold</strong> with <a href="${REPO}docs/RELEASES.md#verify">docs</a> and <a href="#roles">top</a>.</p>\n`
	);
	assert.equal(render('- one\n  - two\n- three', ctx), '<ul><li>one<ul><li>two</li></ul>\n</li><li>three</li></ul>\n');
	assert.equal(render('3. a\n   wrapped\n4. b', ctx), '<ol start="3"><li>a\nwrapped</li><li>b</li></ol>\n');
	const t = render('| Role | Can | N |\n| --- | :---: | ---: |\n| `x\\|y` | yes | 1 |', ctx);
	assert.ok(t.includes('<th style="text-align:center">Can</th>') && t.includes('<td><code>x|y</code></td>') && t.includes('text-align:end'), t);
	assert.equal(render('> [!NOTE]\n> Keep it.', ctx), '<blockquote class="note"><p>Keep it.</p>\n</blockquote>\n');
	assert.ok(render('> Screenshot: the FAF page', ctx).startsWith('<blockquote class="shot">'));
	assert.equal(render('```\n<x> & y\n```', ctx), '<pre><code>&lt;x&gt; &amp; y</code></pre>\n');
	assert.equal(render('<!-- note -->\ntext', ctx), '<p>text</p>\n');
	assert.equal(render('See https://tax.gov.ae/x.pdf. Or <https://mof.gov.ae>', ctx), '<p>See <a href="https://tax.gov.ae/x.pdf">https://tax.gov.ae/x.pdf</a>. Or <a href="https://mof.gov.ae">https://mof.gov.ae</a></p>\n');
	assert.equal(render('من 2026-01-01 `2026-01-02`', ctx), '<p>من <span dir="ltr">2026-01-01</span> <code>2026-01-02</code></p>\n');
	assert.equal(render('a **bold\nline** and *the\nlaw*', ctx), '<p>a <strong>bold\nline</strong> and <em>the\nlaw</em></p>\n');
	assert.match(html('# دليل', join(root, 'docs/manual/ar.md')).html, /<html lang="ar" dir="rtl">/);
	assert.match(html('# Manual', join(root, 'docs/manual/en.md')).html, /dir="ltr"/);
}

if (process.argv[2] === '--check') {
	selfCheck();
	console.log('manual-pdf: self-check passed');
	process.exit(0);
}

const dir = join(root, 'docs/manual');
const files = process.argv.length > 2 ? process.argv.slice(2).map((f) => resolve(f)) : readdirSync(dir).filter((f) => f.endsWith('.md')).map((f) => join(dir, f));
let chromium;
try {
	({ chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_CORE || 'playwright-core'));
} catch {
	console.error('playwright-core not found: set PLAYWRIGHT_CORE=/path/to/node_modules/playwright-core (see the top of this script).');
	process.exit(1);
}
const version = readFileSync(join(root, 'backend/Cargo.toml'), 'utf8').match(/^version = "(.+)"$/m)[1];
const out = join(root, '.cache/manual');
mkdirSync(out, { recursive: true });
const browser = await chromium.launch();
try {
	const page = await browser.newPage();
	for (const file of files) {
		const doc = html(readFileSync(file, 'utf8'), file);
		const dirAttr = RTL.has(doc.lang) ? 'rtl' : 'ltr';
		// A file URL rather than setContent, so local images load; links inside the page stay #anchors.
		const htmlPath = join(out, `${doc.lang}.html`);
		writeFileSync(htmlPath, doc.html);
		await page.goto(pathToFileURL(htmlPath).href, { waitUntil: 'load' });
		const pdf = join(out, `${doc.lang}.pdf`);
		await page.pdf({
			path: pdf,
			format: 'A4',
			printBackground: true,
			outline: true,
			tagged: true,
			margin: { top: '16mm', bottom: '18mm', left: '16mm', right: '16mm' },
			displayHeaderFooter: true,
			headerTemplate: '<span></span>',
			footerTemplate: `<div dir="${dirAttr}" style="font: 8px sans-serif; color: #6b7471; inline-size: 100%; padding-inline: 16mm; display: flex; justify-content: space-between;"><span>${esc(doc.title)} · Fiscenvo ${version}</span><span><span class="pageNumber"></span> / <span class="totalPages"></span></span></div>`
		});
		console.log(relative(root, pdf));
	}
} finally {
	await browser.close();
}
