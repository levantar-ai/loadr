import { browser } from 'loadr/browser';
import { check } from 'loadr';

export const options = {
  scenarios: {
    ui: {
      executor: 'shared-iterations',
      vus: 1,
      iterations: 1,
      options: { browser: { type: 'chromium' } },
    },
  },
  thresholds: { checks: ['rate==1'], browser_web_vital_lcp: ['p(75)<2500'] },
};

export default async function () {
  const page = await browser.newPage();
  try {
    await page.goto(__ENV.BASE_URL || 'http://localhost:8080/');
    const heading = await page.locator('h1').textContent();
    check(heading, { 'has a heading': (text) => text.trim().length > 0 });
    await page.screenshot({ path: 'page.png' });
  } finally {
    await page.close();
  }
}
