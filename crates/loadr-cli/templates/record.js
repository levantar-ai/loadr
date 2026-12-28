// What `loadr record --browser` runs. Each line it prints is the whole script so far, as
// an error since it runs with `--quiet`.
import { browser, recorder } from 'loadr/browser';

export default async function () {
  const context = await browser.newContext({ viewport: null });
  recorder(context, (script) => console.error(JSON.stringify(script)));
  const page = await context.newPage();
  await page.goto(__ENV.LOADR_RECORD_URL).catch(() => {}); // Chrome says why.
  // Until the last window is closed.
  while (context.pages().length) await new Promise((resolve) => setTimeout(resolve, 200));
}
