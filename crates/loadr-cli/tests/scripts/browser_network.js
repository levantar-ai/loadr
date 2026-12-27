import { browser, chromium, devices } from 'loadr/browser';
import { check } from 'loadr';

export const options = { iterations: 1, thresholds: { checks: ['rate==1'] } };
const { SITE, OTHER } = __ENV;
const failure = (promise) => promise.then(() => 'no error', String);
const equal = (name, got, wanted) => {
  const [a, b] = [got, wanted].map((value) => JSON.stringify(value));
  if (!check(null, { [name]: () => a === b })) console.error(`${name}: ${a}, not ${b}`);
};

export default async function () {
  const context = await browser.newContext();
  const page = await context.newPage();
  const requests = [];
  page.on('request', (request) => requests.push(request));
  const response = await page.goto(`${SITE}/`, { waitUntil: 'networkidle' });
  const request = response.request();

  const cookies = await response.headerValues('Set-Cookie');
  equal('repeated headers', cookies, ['a=1', 'b=2']);
  const names = (await response.headersArray()).map(({ name }) => name.toLowerCase());
  equal('all headers', names.filter((name) => name === 'set-cookie').length, 2);
  equal('response size', (await response.size()).body, Number(await response.headerValue('content-length')));
  const post = requests.find((one) => one.method() === 'POST');
  equal('post', [post.postData(), post.postDataBuffer().byteLength], ['héllo', 6]);
  equal('request size', [(await request.size()).body, (await post.size()).body], [0, 6]);
  const { startTime, responseEnd, secureConnectionStart } = request.timing();
  equal('timing', [startTime > 0, responseEnd > 0, secureConnectionStart], [true, true, -1]);
  equal('workers', page.workers().map((worker) => worker.url()), [`${SITE}/worker.js`]);

  const near = page.locator('#near');
  equal('in view', [await near.isInViewport(), await page.locator('#far').isInViewport()], [true, false]);
  await page.evaluate(() => scrollTo(0, 60));
  equal('partly', [await near.isInViewport({ ratio: 0.3 }), await near.isInViewport({ ratio: 0.5 })], [true, false]);
  await page.mouse.dblClick(10, 10);
  equal('double click', await page.title(), 'double');
  const frame = await page.frames()[1].frameElement();
  equal('frame element', await frame.getAttribute('id'), 'framed');
  await page.emulateVisionDeficiency('achromatopsia');
  equal('vision', /none of/.test(await failure(page.emulateVisionDeficiency('nope'))), true);

  equal('no login', /INVALID_AUTH/.test(await failure(page.goto(`${SITE}/login`))), true);
  await context.setHTTPCredentials({ username: 'ada', password: 'pw' });
  equal('login', await (await page.goto(`${SITE}/login`)).text(), 'Basic YWRhOnB3');

  // The test blocks these two.
  equal('blocked host', /NAME_NOT_RESOLVED|BLOCKED/.test(await failure(page.goto('http://ads.test/'))), true);
  equal('blocked address', /BLOCKED/.test(await failure(page.goto(OTHER))), true);
  // And this one it sends elsewhere.
  await page.goto(`http://shop.test:${new URL(SITE).port}/page`);
  equal('other host', await page.locator('body').textContent(), 'direct');
  await context.close();

  const proxied = await browser.newContext({ ...devices['iPhone 13'], proxy: { server: SITE } });
  const mobile = await proxied.newPage();
  await mobile.goto('http://shop.test/page');
  equal('proxy', await mobile.locator('body').textContent(), 'by proxy');
  equal('device', await mobile.evaluate(() => /iPhone/.test(navigator.userAgent)), true);
  await proxied.close();
  equal('no server', /server/.test(await failure(browser.newContext({ proxy: {} }))), true);
  equal('not a socket', /ws:/.test(await failure(chromium.connectOverCDP(SITE))), true);
  const refused = await failure(chromium.connectOverCDP('ws://127.0.0.2:1/s3cret'));
  equal('refused', [/127\.0\.0\.2/.test(refused), /s3cret/.test(refused)], [true, false]);
}
