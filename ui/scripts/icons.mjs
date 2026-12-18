// Renders the install icons in public/ from public/favicon.svg with
// Playwright's Chromium (a dev dependency already). Run it by hand after the
// logo changes and commit the PNGs, so the build does not need a browser:
//
//   node scripts/icons.mjs
//
// The "any" icons are the logo as it is (transparent corners). The maskable
// icon and the Apple touch icon have the logo at 80 % of the width on the
// light --bg colour (the maskable safe zone; iOS wants no transparency).
import { readFileSync, statSync } from 'node:fs';
import { chromium } from '@playwright/test';

const PUBLIC = new URL('../public/', import.meta.url);
const BG = '#f3f5f4'; // --bg (light) in src/tokens/tokens.css; manifest.json uses it too
const svg = readFileSync(new URL('favicon.svg', PUBLIC), 'utf8');

const icons = [
  { file: 'icon-192.png', size: 192, logo: 1, bg: null },
  { file: 'icon-512.png', size: 512, logo: 1, bg: null },
  { file: 'icon-maskable-512.png', size: 512, logo: 0.8, bg: BG },
  { file: 'apple-touch-icon.png', size: 180, logo: 0.8, bg: BG },
];

const browser = await chromium.launch();
try {
  for (const { file, size, logo, bg } of icons) {
    const page = await browser.newPage({ viewport: { width: size, height: size }, deviceScaleFactor: 1 });
    const side = Math.round(size * logo);
    const html =
      `<!doctype html><html><body style="margin:0;width:${size}px;height:${size}px;display:grid;place-items:center;` +
      `background:${bg ?? 'transparent'}"><div style="width:${side}px;height:${side}px">` +
      svg.replace('<svg ', `<svg width="${side}" height="${side}" `) +
      '</div></body></html>';
    await page.setContent(html);
    const path = new URL(file, PUBLIC);
    await page.screenshot({ path: path.pathname.replace(/^\/([A-Za-z]:)/, '$1'), omitBackground: bg === null });
    await page.close();
    console.log(`${file.padEnd(24)} ${size} px  ${statSync(path).size} bytes`);
  }
} finally {
  await browser.close();
}
