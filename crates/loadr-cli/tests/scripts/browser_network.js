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

  // The test blocks the other address, by which nothing may get there.
  if (__ENV.BLOCKS) {
    const stopped = async (action) => /ERR_SOCKS/.test(await failure(action));
    equal('blocked host', await stopped(page.goto('http://ads.test/')), true);
    equal('blocked address', await stopped(page.goto(OTHER)), true);
    equal('blocked redirect', await stopped(page.goto(`${SITE}/away`)), true);
    await page.goto(`${SITE}/page`);
    await context.route('**/moved', (route) => route.continue({ url: `${OTHER}/moved` }));
    const reached = await page.evaluate(async ([site, other]) => {
      const seen = async (url) => fetch(url, { mode: 'no-cors' }).then(() => url, () => 'stopped');
      const socket = new WebSocket(other.replace('http', 'ws'));
      window.open(`${other}/popup`);
      await new Promise((resolve) => (socket.onerror = resolve));
      return [await seen(`${other}/fetch`), await seen(`${site}/moved`), await seen(`${site}/page`)];
    }, [SITE, OTHER]);
    equal('blocked requests', reached, ['stopped', 'stopped', `${SITE}/page`]);
  }
  if (!__ENV.BLOCKS) equal('not blocked', (await page.goto(OTHER)).status(), 200);
  // This one it sends elsewhere.
  await page.goto(`http://shop.test:${new URL(SITE).port}/page`);
  equal('other host', await page.locator('body').textContent(), 'direct');
  await context.close();

  const proxy = { server: SITE };
  if (__ENV.BLOCKS) {
    equal('no way around', /a proxy would not/.test(await failure(browser.newContext({ proxy }))), true);
    const running = await failure(chromium.connectOverCDP(SITE.replace('http', 'ws')));
    equal('no other browser', /would not follow/.test(running), true);
    return;
  }
  const proxied = await browser.newContext({ ...devices['iPhone 13'], proxy });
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
