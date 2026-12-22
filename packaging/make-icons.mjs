// Make every brand asset from the logo's geometry below:
//
//   docs/assets/logo/{logo,mark}-{light,dark}.svg, icon.svg
//   packaging/lumipane.ico, lumipane-256.png         the app icon (16-256 px)
//   packaging/wizard*.bmp                            the installer's pictures
//   packaging/linux/Lumipane.png, linux/icons/...    the Linux icons
//   crates/app/assets/{logo,mark}-{light,dark}.png   for Lumipane's own window
//   crates/display/src/apple-touch-icon.png          the iPad's Home Screen icon
//   docs/assets/social-preview.png                   GitHub's link preview
//
// A browser does the drawing:  node packaging/make-icons.mjs
// then open the address it prints. It stops by itself when all is written.

import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const at = p => path.join(root, p);

const NIGHT = '#17151F', EDGE = '#3A3648', SKY = '#FFF0DF', SUN = '#FFC23D', SEA = '#A3274B';

// The phone with a sunrise on it, in a 128 box.
const phone = `<path d="M37 76V32Q37 16 53 16H75Q91 16 91 32V76Z" fill="${SKY}"/><path d="M43 76A21 21 0 0 1 85 76Z" fill="${SUN}"/><path d="M37 76H91V96Q91 112 75 112H53Q37 112 37 96Z" fill="${SEA}"/>`;
// Small icons drop the edge line and draw the phone bigger.
const icon = small => `<rect x="${small ? 0 : 1}" y="${small ? 0 : 1}" width="${small ? 128 : 126}" height="${small ? 128 : 126}" rx="28" fill="${NIGHT}"${small ? '' : ` stroke="${EDGE}" stroke-width="2"`}/><g${small ? ' transform="translate(64 64) scale(1.14) translate(-64 -64)"' : ''}>${phone}</g>`;

// "Lumipane", drawn: strokes on a baseline at y=0, x-height 56. The i's dot
// is the sun.
const letters = [
  [0, 'M0 -84V0H42'],
  [64, 'M0 -56V-25A24 24 0 0 0 48 -25V-56M48 -25V0'],
  [138, 'M0 0V-56M0 -35A20.500 21 0 0 1 41 -35V0M41 -35A20.500 21 0 0 1 82 -35V0'],
  [246, 'M0 -56V0'],
  [272, 'M0 -56V26M0 -28A28 28 0 1 1 56 -28A28 28 0 1 1 0 -28'],
  [352, 'M56 -56V0M0 -28A28 28 0 1 1 56 -28A28 28 0 1 1 0 -28'],
  [434, 'M0 0V-56M0 -32A24 24 0 0 1 48 -32V0'],
  [506, 'M0 -28H56A28 28 0 1 0 46 -6.500'],
];
const word = (ink, sun) => `<g fill="none" stroke="${ink}" stroke-width="14" stroke-linecap="round" stroke-linejoin="round">${letters.map(([x, d]) => `<path transform="translate(${x} 0)" d="${d}"/>`).join('')}</g><path d="M234 -72A12 12 0 0 1 258 -72Z" fill="${sun}"/>`;

const svg = (w, h, body, extra = '') => `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}" role="img" aria-label="Lumipane"${extra}>${body}</svg>`;
// The window draws these in boxes of 2003 x 493 and 628 x 493.
const mark = `<g transform="translate(67.500 0) scale(3.8516)">${icon(false)}</g>`;
const logo = (ink, sun) => `<g transform="scale(3.8516)">${icon(false)}</g><g transform="translate(610 338) scale(2.42)">${word(ink, sun)}</g>`;

const vectors = {
  'docs/assets/logo/logo-light.svg': svg(2003, 493, logo('#221C2B', SEA)),
  'docs/assets/logo/logo-dark.svg': svg(2003, 493, logo('#F6EEE8', SUN)),
  'docs/assets/logo/mark-light.svg': svg(628, 493, mark),
  'docs/assets/logo/mark-dark.svg': svg(628, 493, mark),
  'docs/assets/logo/icon.svg': svg(128, 128, icon(false)),
};

// The link preview: the name, and the logo's phone in a window on the PC's screen.
// Few and large shapes, so that it still reads at a phone's width.
const banner = (w, h, radius = 0) => {
  const k = w / 1280, ty = (h / k - 400) / 2;
  const frame = radius ? `<rect x="1" y="1" width="${w - 2}" height="${h - 2}" rx="${radius}" fill="${NIGHT}" stroke="${EDGE}" stroke-width="2"/>` : `<rect width="${w}" height="${h}" fill="${NIGHT}"/>`;
  const pc = `<g fill="#211D2C" stroke="${EDGE}" stroke-width="3"><path d="M944 324H1012L1022 356H934Z"/><rect x="766" y="44" width="424" height="282" rx="22"/></g><rect x="898" y="354" width="160" height="7" rx="3.500" fill="${EDGE}"/>`;
  return svg(w, h, `<title>Lumipane: your iPhone, live on your PC</title>${frame}<g transform="scale(${k}) translate(0 ${ty})">${pc}<g transform="translate(978 185) scale(2.45) translate(-64 -64)">${phone}</g><g transform="translate(80 204) scale(1.12)">${word('#F6EEE8', SUN)}</g><text x="74" y="302" font-family="Segoe UI, -apple-system, BlinkMacSystemFont, Helvetica, Arial, sans-serif" font-size="42" font-weight="600" fill="${SKY}">Your iPhone, live on your PC</text></g>`);
};

const center = (w, h, size, bg, small) => svg(w, h, `<rect width="${w}" height="${h}" fill="${bg}"/><g transform="translate(${(w - size) / 2} ${(h - size) / 2}) scale(${size / 128})">${small ? icon(false) : phone}</g>`);
const ico = [16, 20, 24, 32, 40, 48, 64, 128, 256];
const jobs = [
  ...ico.map(s => ({ to: `ico:${s}`, w: s, h: s, svg: svg(128, 128, icon(s < 48)) })),
  { to: 'packaging/lumipane-256.png', w: 256, h: 256, svg: svg(128, 128, icon(false)) },
  { to: 'packaging/linux/Lumipane.png', w: 256, h: 256, svg: svg(128, 128, icon(false)) },
  ...[48, 64, 128, 256].map(s => ({ to: `packaging/linux/icons/${s}x${s}/apps/Lumipane.png`, w: s, h: s, svg: svg(128, 128, icon(false)) })),
  ...['light', 'dark'].flatMap(t => [
    { to: `crates/app/assets/logo-${t}.png`, w: 720, h: 177, svg: vectors[`docs/assets/logo/logo-${t}.svg`] },
    { to: `crates/app/assets/mark-${t}.png`, w: 320, h: 251, svg: vectors[`docs/assets/logo/mark-${t}.svg`] },
  ]),
  // iOS wants it opaque, and rounds the corners itself.
  { to: 'crates/display/src/apple-touch-icon.png', w: 180, h: 180, svg: center(180, 180, 172, NIGHT) },
  // Inno Setup: 100 % and 200 % scale.
  ...[['', 1], ['@2x', 2]].flatMap(([x, k]) => [
    { to: `packaging/wizard${x}.bmp`, w: 164 * k, h: 314 * k, svg: center(164, 314, 236, NIGHT) },
    { to: `packaging/wizard-small${x}.bmp`, w: 55 * k, h: 58 * k, svg: center(55, 58, 50, '#FFFFFF', true) },
  ]),
  { to: 'docs/assets/social-preview.png', w: 1280, h: 640, svg: banner(1280, 640) },
];

const bmp = (w, h, rgba) => {
  const row = (w * 3 + 3) & ~3, b = Buffer.alloc(54 + row * h);
  b.write('BM'); b.writeUInt32LE(b.length, 2); b.writeUInt32LE(54, 10); b.writeUInt32LE(40, 14);
  b.writeInt32LE(w, 18); b.writeInt32LE(h, 22); b.writeUInt16LE(1, 26); b.writeUInt16LE(24, 28); b.writeUInt32LE(row * h, 34);
  for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) {
    const s = ((h - 1 - y) * w + x) * 4, d = 54 + y * row + x * 3;
    b[d] = rgba[s + 2]; b[d + 1] = rgba[s + 1]; b[d + 2] = rgba[s];
  }
  return b;
};
const icoFile = frames => {
  const head = Buffer.alloc(6 + 16 * frames.length);
  head.writeUInt16LE(1, 2); head.writeUInt16LE(frames.length, 4);
  let offset = head.length;
  frames.forEach(([s, png], i) => {
    const o = 6 + 16 * i;
    head[o] = head[o + 1] = s & 255; head.writeUInt16LE(1, o + 4); head.writeUInt16LE(32, o + 6);
    head.writeUInt32LE(png.length, o + 8); head.writeUInt32LE(offset, o + 12); offset += png.length;
  });
  return Buffer.concat([head, ...frames.map(f => f[1])]);
};
const write = (to, data) => { fs.mkdirSync(path.dirname(at(to)), { recursive: true }); fs.writeFileSync(at(to), data); };

for (const [to, data] of Object.entries(vectors)) write(to, data + '\n');
const page = `<!doctype html><meta charset="utf-8"><title>Lumipane icons</title><pre id="o">drawing...</pre><script type="module">
const jobs = await (await fetch('/jobs')).json();
for (const [i, j] of jobs.entries()) {
  const img = new Image();
  // Its own size in the SVG makes the browser draw it sharp at once.
  img.src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(j.svg.replace(/width="[^"]*" height="[^"]*"/, 'width="' + j.w + '" height="' + j.h + '"'));
  await img.decode();
  const c = document.createElement('canvas'); c.width = j.w; c.height = j.h;
  const g = c.getContext('2d'); g.drawImage(img, 0, 0, j.w, j.h);
  const body = j.to.endsWith('.bmp') ? g.getImageData(0, 0, j.w, j.h).data : await new Promise(r => c.toBlob(r, 'image/png'));
  await fetch('/done/' + i, { method: 'POST', body });
}
document.getElementById('o').textContent = 'done: ' + jobs.length;
</script>`;
const frames = new Map();
let left = jobs.length;
const server = http.createServer(async (q, r) => {
  if (q.method === 'POST' && q.url.startsWith('/done/')) {
    const chunks = []; for await (const c of q) chunks.push(c);
    const data = Buffer.concat(chunks), j = jobs[+q.url.slice(6)];
    if (!j) { r.writeHead(404).end(); return; }
    if (j.to.startsWith('ico:')) frames.set(j.w, data);
    else write(j.to, j.to.endsWith('.bmp') ? bmp(j.w, j.h, data) : data);
    r.end('ok');
    if (--left === 0) { write('packaging/lumipane.ico', icoFile(ico.map(s => [s, frames.get(s)]))); console.log('wrote', jobs.length, 'pictures'); setTimeout(() => process.exit(), 300); }
  } else if (q.url === '/jobs') { r.setHeader('content-type', 'application/json'); r.end(JSON.stringify(jobs)); }
  else { r.setHeader('content-type', 'text/html; charset=utf-8'); r.end(page); }
});
server.listen(47812, '127.0.0.1', () => console.log('open http://127.0.0.1:47812/'));
setTimeout(() => { console.error('no browser came'); process.exit(1); }, 300_000).unref();
