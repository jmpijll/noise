// Generate a release asset from its public copy. Uses only local fonts and vectors.
import assert from 'node:assert/strict';
import { readFile, writeFile } from 'node:fs/promises';
import { launchBrowser } from './browser/cdp.mjs';

const tag = process.argv[2];
assert.match(tag || '', /^v\d+\.\d+\.\d+(-rc\.\d+)?(\+ui\.\d+)?$/);
const base = 'docs/releases/' + tag;
const { headline, label, cards } = JSON.parse(await readFile(base + '.json', 'utf8'));
assert.ok([3, 6].includes(cards.length));
const compact = cards.length === 3;
const height = compact ? 719 : 1040;
const esc = s => s.replaceAll('&','&amp;').replaceAll('<','&lt;').replaceAll('>','&gt;');
const font = (await readFile('assets/fonts/figtree/Figtree-Variable.woff2')).toString('base64');
const logo = await readFile('assets/icon.svg','utf8');
const colors = ['#ffb562','#66ddbb','#bbadff','#88c9ff','#ff9e84','#ecc476'];
const art = [
  '<path d="M7 39V13Q7 7 13 7H55Q61 7 61 13V39Q61 45 55 45H13Q7 45 7 39M24 55H44M34 46V54M15 29L23 22L30 31L40 17L46 23H54"/>',
  '<path d="M9 10H54Q60 10 60 17V39Q60 46 54 46H31L16 56V46H12Q6 46 6 39V17Q6 10 9 10 M20 24H46 M20 33H37"/>',
  '<circle cx="32" cy="32" r="25"/><path d="M22 30V26 M42 30V26 M23 39Q32 50 42 39 M49 5V17 M43 11H55"/>',
  '<path d="M6 29V35M15 21V42M24 11V54M33 24V40M42 16V48M51 25V39M60 28V36"/>',
  '<rect x="6" y="9" width="51" height="46" rx="8"/><path d="M22 10V54 M31 22H47 M31 32H41 M31 42H47"/>',
  '<path d="M6 17H35 M45 17H58 M6 32H19 M29 32H58 M6 47H35 M45 47H58"/><circle cx="40" cy="17" r="5"/><circle cx="24" cy="32" r="5"/><circle cx="40" cy="47" r="5"/>'
];
if (tag === 'v2.0.0-rc.15') {
  art[0] = '<path d="M7 23V9H22 M44 9H59V23 M59 41V55H44 M22 55H7V41"/><path d="M27 21L44 32L27 43Z"/>';
  art[1] = '<circle cx="32" cy="33" r="24"/><path d="M32 17V33L43 39"/>';
  art[2] = '<path d="M7 49L22 34L32 44L57 16 M39 16H57V34"/>';
  art[3] = '<path d="M8 32H20L28 10L38 53L46 32H58"/>';
}
if (tag === 'v2.1.0') {
  art[0] = '<path d="M7 39V30a25 25 0 0 1 50 0v9"/><rect x="7" y="30" width="13" height="24" rx="5"/><rect x="44" y="30" width="13" height="24" rx="5"/>';
  art[1] = '<rect x="23" y="5" width="18" height="34" rx="9"/><path d="M13 30a19 19 0 0 0 38 0M32 49v10M22 59h20"/>';
  art[2] = '<path d="M6 22H17L32 10V54L17 42H6Z M44 24L59 40M59 24L44 40"/>';
  art[3] = '<circle cx="32" cy="32" r="26"/><path d="M32 29v15M32 19v1"/>';
  art[4] = '<rect x="5" y="9" width="54" height="38" rx="6"/><path d="M23 56H41M32 47V56M27 20L40 28L27 36Z"/>';
}
if (tag === 'v2.2.0') {
  const sliders = art[5];
  art[0] = '<rect x="22" y="5" width="20" height="34" rx="10"/><path d="M12 27a20 20 0 0 0 40 0M32 47v12M21 59h22"/>';
  art[1] = art[3];
  art[2] = '<path d="M5 33h12l8-21 12 41 8-20h15M37 9h21M51 3l7 6-7 6"/>';
  art[3] = '<circle cx="23" cy="21" r="11"/><path d="M4 54v-4a19 14 0 0 1 38 0v4M43 11a11 11 0 0 1 0 20M48 37q13 3 13 14v3"/>';
  art[4] = sliders;
  art[5] = '<path d="M6 24h11L32 11v42L17 40H6zM42 22a14 14 0 0 1 0 20M52 13a27 27 0 0 1 0 38"/>';
}
if (tag === 'v2.3.0') {
  art[0] = '<rect x="7" y="9" width="50" height="36" rx="5"/><path d="M4 51h56l-4 5H8zM19 26v4m6-10v15m7-19v23m7-19v15m6-9v4"/>';
  art[1] = '<rect x="5" y="8" width="54" height="40" rx="6"/><path d="M23 56h18M32 48v8M21 29l8 8 15-17"/>';
  art[2] = '<rect x="6" y="10" width="52" height="44" rx="6"/><path d="M6 22h52M15 16h1M23 16h1M25 31v14M39 31v14"/>';
  art[3] = '<path d="M42 43H9l6-9V23a17 17 0 0 1 31-10M26 51a7 7 0 0 0 12 0M6 6l51 51M49 32v-8"/>';
  art[4] = '<rect x="5" y="8" width="54" height="38" rx="6"/><path d="M22 55H42M32 46V55M26 18L41 27L26 36Z"/>';
  art[5] = '<rect x="11" y="27" width="42" height="31" rx="6"/><path d="M20 27V17a12 12 0 0 1 24 0v10M32 39v7"/>';
}
if (tag === 'v2.4.0-rc.1') {
  art[0] = '<path d="M20 8L52 32L36 36L45 54L36 58L28 40L16 50Z"/>';
  art[1] = '<path d="M6 17H35 M45 17H58 M6 32H19 M29 32H58 M6 47H35 M45 47H58"/><circle cx="40" cy="17" r="5"/><circle cx="24" cy="32" r="5"/><circle cx="40" cy="47" r="5"/>';
  art[2] = '<rect x="17" y="5" width="30" height="54" rx="7"/><path d="M28 51h8M26 28a6 6 0 0 1 12 0v6l3 4H23l3-4z"/>';
  art[3] = '<path d="M9 10H54Q60 10 60 17V39Q60 46 54 46H31L16 56V46H12Q6 46 6 39V17Q6 10 9 10M22 28l7 7 14-14"/>';
  art[4] = '<rect x="4" y="12" width="40" height="28" rx="5"/><path d="M15 51H33M24 40V51"/><rect x="38" y="28" width="22" height="28" rx="5"/>';
  art[5] = '<rect x="8" y="8" width="48" height="20" rx="5"/><rect x="8" y="36" width="48" height="20" rx="5"/><path d="M18 18h1M18 46h1M30 18h16M30 46h16"/>';
}
if (tag === 'v2.2.1') {
  art[0] = '<rect x="5" y="8" width="54" height="38" rx="6"/><path d="M22 55H42M32 46V55M26 18L41 27L26 36Z"/>';
  art[1] = '<circle cx="32" cy="33" r="24"/><path d="M32 17V33L43 39"/>';
  art[2] = '<path d="M55 25A24 24 0 1 0 55 40M55 10V25H40M21 32L29 40L44 24"/>';
} else if (compact) {
  art[0] = '<rect x="4" y="8" width="56" height="46" rx="8"/><rect x="17" y="19" width="30" height="24" rx="4"/><path d="M25 35H39"/>';
  art[1] = '<path d="M32 6V40M18 27L32 41L46 27M8 40V50Q8 56 14 56H50Q56 56 56 50V40"/>';
  art[2] = '<rect x="5" y="12" width="54" height="40" rx="8"/><path d="M43 32H20M29 22L19 32L29 42"/>';
}
const html = `<!doctype html><meta charset="utf-8"><style>
@font-face{font-family:Figtree;src:url(data:font/woff2;base64,${font});font-weight:300 900}
*{box-sizing:border-box}body{margin:0;background:#0d0f12;color:#f8f6f1;padding:58px 68px;font-family:Figtree}
header,footer,.top{display:flex;align-items:center}header{font-weight:780;font-size:43px;letter-spacing:-1.6px;gap:16px}
header svg{width:55px}header b{margin-left:auto;font-size:23px;color:#ffb562;letter-spacing:1px;border:1px solid #66503a;padding:11px 22px;border-radius:32px;background:#241e19}
h1{font-size:82px;letter-spacing:-3.7px;margin:32px 0 42px;line-height:1.04;font-weight:720}
main{display:grid;grid-template-columns:repeat(12,1fr);gap:18px}
section{height:303px;padding:31px 32px;border-radius:30px;background:radial-gradient(ellipse at 92% -26%,color-mix(in srgb,var(--color) 19%,transparent),transparent 66%),#181b21;border:1px solid #ffffff14;grid-column:span 4}
section:first-child{grid-column:span 5}section:nth-child(3){grid-column:span 3}
section:nth-child(4){grid-column:span 3}section:nth-child(5){grid-column:span 5}
.top{justify-content:space-between;color:var(--color);font-size:18px;font-weight:740;letter-spacing:2.2px}
.top svg{width:54px;height:54px}
h2{font-size:39px;font-weight:700;letter-spacing:-1.3px;margin:24px 0 12px;line-height:1.08}
p{margin:0;font-size:26px;line-height:1.31;letter-spacing:-.3px;color:#c7cbd4}
footer{justify-content:space-between;font-size:23px;color:#a6acb8;margin-top:36px;font-weight:500}
footer strong{color:#f1eee8}
</style><header>${logo}Noise<b>${esc(label)}</b></header>
<h1>${esc(headline)}</h1>
<main>${cards.map(([category,title,body],i)=>`<section style="--color:${colors[i]}">
<div class="top">${esc(category)}<svg viewBox="0 0 66 64" stroke="currentColor" fill="none" stroke-width="3.8" stroke-linecap="round" stroke-linejoin="round">${art[i]}</svg></div>
<h2>${esc(title)}</h2><p>${esc(body)}</p></section>`).join('')}</main>
<footer><strong>github.com/jmpijll/noise</strong>${['v2.3.0', 'v2.4.0-rc.1'].includes(tag) ? 'Mac &nbsp; / &nbsp; ' : ''}Windows &nbsp; / &nbsp; Web &nbsp; / &nbsp; Self-hosted &nbsp; · &nbsp; ${esc(tag)}</footer>`;
const page = await launchBrowser({ label:'release-card', headless:true, disableGpu:true });
try {
  await page.send('Emulation.setDeviceMetricsOverride',{width:1800,height,deviceScaleFactor:1,mobile:false});
  await page.evaluate('document.open();document.write(' + JSON.stringify(html) + ');document.close();');
  await page.evaluate('document.fonts.ready.then(()=>true)');
  assert.ok(await page.evaluate(`document.fonts.check("700 39px Figtree") && document.documentElement.scrollWidth <= 1800 && document.documentElement.scrollHeight <= ${height} && [...document.querySelectorAll("section")].every(e=>e.lastChild.getBoundingClientRect().bottom<=e.getBoundingClientRect().bottom-14)`), 'Shorten the copy to fit');
  const {data} = await page.send('Page.captureScreenshot',{format:'png'});
  await writeFile(base + '.png',Buffer.from(data,'base64'));
} finally { await page.close(); }
