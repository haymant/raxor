// Playwright evidence: RAXOR UI (served by the container)
// connects to the dockerized raxor ACP service.
// Env: RAXOR_URL (default http://127.0.0.1:8787),
//      RAXOR_TEST_KEY (bootstrap key), SCREENSHOT path.
import { chromium } from '@playwright/test';

const url = process.env.RAXOR_URL || 'http://127.0.0.1:8787';
const key = process.env.RAXOR_TEST_KEY || 'rx_docker_smoke_key';
const shot = process.env.SCREENSHOT || 'docker-ui-connect.png';
const browser = await chromium.launch({
  executablePath: process.env.RAXOR_CHROMIUM_PATH || undefined,
});
const page = await browser.newPage({ viewport: { width: 1400, height: 900 } });
const api = [];
page.on('response', (r) => {
  if (r.url().includes('/api/')) api.push(`${r.status()} ${r.url()}`);
});
await page.goto(url + '/', { waitUntil: 'domcontentloaded', timeout: 60000 });
await page.getByLabel('Server URL').fill(url);
await page.getByLabel('API key').fill(key);
await page.getByRole('button', { name: /^connect$/i }).click();
// Connected state: profile select appears in connection dialog
// and header shows Connected; fake ACP exists in container so
// acp-session should succeed too.
await page.waitForFunction(
  () => document.body.innerText.includes('Connected'),
  null,
  { timeout: 60000 },
);
await page.waitForTimeout(3000);
const text = await page.locator('body').innerText();
console.log(text.slice(0, 1500));
console.log('--- API calls ---');
console.log([...new Set(api)].join('\n'));
await page.screenshot({ path: shot });
await browser.close();
if (!text.includes('Connected')) process.exit(1);
console.log('UI CONNECT OK');
