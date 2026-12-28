// Plays the person whose steps `loadr record --browser` writes down: real mouse and
// keyboard events, on the pages that `script_protocols.rs` serves.
import { browser, recorder } from 'loadr/browser';

// People wait for a page before they go on, and so for the recorder.
const until = async (holds) => {
  for (let i = 0; !holds(); i++) {
    if (i > 200) throw new Error(`not recorded: ${holds}\n${all()}`);
    await sleep(50);
  }
};
let all;
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

export default async function () {
  const context = await browser.newContext({ viewport: { width: 900, height: 700 } });
  let script;
  all = () => script;
  recorder(context, (all) => (script = all));
  const page = await context.newPage();
  const type = async (locator, text) => {
    await locator.click();
    await page.keyboard.type(text);
  };
  await page.goto(__ENV.SITE);
  await type(page.getByLabel('User name'), 'ada "x"');
  await type(page.getByLabel('Password'), 't0pse');
  await page.getByRole('button', { name: 'Show' }).click();
  await type(page.getByLabel('Password'), 'cret');
  await page.getByLabel('Size').focus();
  await page.keyboard.press('ArrowDown');
  await page.getByLabel('I agree').check();
  await page.getByText('Fancy box').click();
  await type(page.getByTestId('note'), 'hi');
  await page.getByRole('button', { name: 'Delete' }).nth(1).click();
  await page.locator('#plain i').click();
  await page.getByText('Twice').dblclick();
  await page.getByText('Shadow').click();
  await page.frameLocator('iframe').getByRole('button').click();
  const popup = context.waitForEvent('page');
  await page.getByRole('link', { name: 'Popup' }).click();
  await (await popup).getByRole('button', { name: 'Inside' }).click();
  await until(() => /Inside/.test(script));
  await (await popup).close();
  await Promise.all([page.waitForNavigation(), page.getByRole('button', { name: 'Send' }).click()]);
  await until(() => /waitForNavigation/.test(script));
  await page.goBack();
  await until(() => /goBack/.test(script));
  await page.getByLabel('User name').click();
  await Promise.all([page.waitForNavigation(), page.keyboard.press('Enter')]);
  await until(() => script.split('waitForNavigation').length === 3);
  await context.close();
  console.log(JSON.stringify(script));
}
