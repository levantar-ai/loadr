import { browser } from 'loadr/browser';
import { check } from 'loadr';

export const options = {
  iterations: 1,
  thresholds: { checks: ['rate==1'], browser_web_vital_fcp: ['count>=1'] },
};
const site = 'http://shop.test';
const PAGES = {
  '/': `<title>Shop</title><h1>Welcome</h1><a href="/two">Second page</a>
    <button onclick="window.open('about:blank').document.title = 'New'">Popup</button>
    <form onsubmit="event.preventDefault(); const form = new FormData(this);
      out.textContent = ['user', 'size', 'ok'].map((name) => form.get(name)).join()">
      <label>User name <input name=user placeholder="Your name"></label>
      <select id=size name=size><option value=s>Small</option><option value=l>Large</option></select>
      <label><input type=checkbox name=ok value=yes> I agree</label>
      <input type=file id=file><button>Send <b>now</b></button><button disabled>Never</button>
    </form><p id=out></p><ul><li>one</li><li>two <span>deep</span></li><li>three</li></ul>
    <button id=ask onclick="out.textContent = confirm('sure?')">Ask</button>
    <button id=later onclick="setTimeout(() => ul.hidden = false, 200)">Later</button>
    <b id=ul hidden>Here</b><div id=host></div>
    <script>host.attachShadow({ mode: 'open' }).innerHTML =
      '<button id=inner onclick="this.textContent = 1">Shadow</button>'; console.log('hello', 42)</script>
    <div style="position:relative"><button id=under>Under</button>
      <div style="position:absolute;inset:0"></div></div>
    <iframe src="/frame"></iframe>`,
  '/two': '<title>Two</title><h1>Second</h1>',
  '/frame': '<button onclick="this.textContent = 2">Framed</button>',
};

const failure = (promise) => promise.then(() => 'no error', String);
const equal = (name, got, wanted) => {
  const [a, b] = [got, wanted].map((value) => JSON.stringify(value));
  if (!check(null, { [name]: () => a === b })) console.error(`${name}: ${a}, not ${b}`);
};

export default async function () {
  const context = await browser.newContext({ locale: 'de-DE', viewport: { width: 640, height: 480 } });
  await context.route('**/*', (route) => {
    const path = new URL(route.request().url()).pathname;
    const body = PAGES[path];
    return route.fulfill({ status: body ? 200 : 404, contentType: 'text/html', body: body ?? '' });
  });
  const page = await context.newPage();
  page.setDefaultTimeout(5000);
  const logs = [];
  page.on('console', (message) => logs.push(message.text()));
  const response = await page.goto(`${site}/`);
  equal('page', [response.status(), await page.title(), logs], [200, 'Shop', ['hello 42']]);

  await page.getByLabel('User name').fill('ada');
  await page.locator('#size').selectOption({ label: 'Large' });
  await page.getByRole('checkbox', { name: /agree/i }).check();
  await page.getByRole('button', { name: 'Send now' }).click();
  equal('form', await page.locator('#out').textContent(), 'ada,l,yes');
  equal('disabled', await page.getByRole('button', { name: 'Never' }).isDisabled(), true);
  equal('list', await page.locator('li').allTextContents(), ['one', 'two deep', 'three']);
  equal('filter', await page.locator('li').filter({ hasText: 'deep' }).count(), 1);
  equal('strict', /3 elements/.test(await failure(page.locator('li').click())), true);
  await page.locator('#later').click();
  await page.locator('#ul').waitFor({ state: 'visible' });

  page.on('dialog', (dialog) => dialog.accept());
  await page.locator('#ask').click();
  equal('dialog', await page.locator('#out').textContent(), 'true');
  await page.locator('#inner').click();
  equal('shadow', await page.locator('#inner').textContent(), '1');
  const frame = page.frameLocator('iframe');
  await frame.getByRole('button').click();
  equal('frame', await frame.locator('button').textContent(), '2');
  const covered = page.locator('#under').click({ timeout: 300 });
  equal('covered', /in the way/.test(await failure(covered)), true);
  const file = { name: 'a.txt', mimeType: 'text/plain', buffer: 'hello' };
  await page.locator('#file').setInputFiles(file);
  equal('file', await page.locator('#file').evaluate((input) => input.files[0].text()), 'hello');

  await page.locator('input[name=user]').press('ControlOrMeta+A');
  await page.keyboard.type('Ünï!');
  equal('typed', await page.locator('input[name=user]').inputValue(), 'Ünï!');
  equal('evaluate', await page.evaluate((a) => [a + 1, (1.5).toLocaleString()], 1), [2, '1,5']);
  equal('page error', /boom/.test(await failure(page.evaluate('boom()'))), true);
  await context.addCookies([{ name: 'x', value: '1', url: site }]);
  equal('cookies', (await context.cookies()).map(({ name }) => name), ['x']);

  const shot = new Uint8Array(await page.screenshot({ path: 'shots/shop.png' }));
  equal('screenshot', String.fromCharCode(...shot.slice(1, 4)), 'PNG');
  const outside = page.screenshot({ path: '../shop.png' });
  equal('stays in the folder', /cannot save/.test(await failure(outside)), true);

  const popup = page.waitForEvent('popup');
  await page.getByRole('button', { name: 'Popup' }).click();
  equal('popup', await (await popup).title(), 'New');
  await Promise.all([page.waitForNavigation(), page.getByText('Second page').click()]);
  equal('second page', [page.url(), await page.title()], [`${site}/two`, 'Two']);
  await page.goBack();
  equal('back', page.url(), `${site}/`);
  await page.close();
  equal('closed', /closed/.test(await failure(page.title())), true);

  const other = await context.newPage();
  const local = await failure(other.goto('file:///etc/passwd'));
  equal('no local files', /cannot be opened/.test(local), true);
  // The login and the token must not show up in the metrics.
  await other.goto('http://ada:t0ken@shop.test/two?key=t0ken');
  equal('login in the address', await other.title(), 'Two');
  await context.close();
}
