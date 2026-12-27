# JS API reference

The `loadr` module re-exports the whole standard library, so a single specifier works: `import { http, check, sleep, Trend } from 'loadr'`. Or import from the focused sub-modules:
`import http from 'loadr/http'`, `import { check, sleep, group } from 'loadr'`,
`import { Counter, Gauge, Rate, Trend } from 'loadr/metrics'`.

## `http`

```js
http.get(url, params?)
http.post(url, body?, params?)        // also put, patch, del, head, options
http.request(method, url, body?, params?)
```

- `body`: string, or object (serialized as JSON with `Content-Type: application/json`).
- `params`: `{ headers: {}, timeout: 5000 /* ms */, tags: {}, name: 'metric name' }`,
  and [more with `loadr/http`](#more-in-loadrhttp-v8).
- Relative URLs join `defaults.http.base_url`. Requests use the VU's cookie
  jar, connection pool and TLS settings, and emit the full `http_*` metric
  family.

Response object:

```js
{
  status: 200, status_text: 'OK',
  body: '...',            // string
  json(),                 // parsed body (or null)
  headers: { 'content-type': '...' },   // lower-cased keys
  duration_ms: 87.2,
  timings: { dns_ms, connect_ms, tls_ms, sending_ms, waiting_ms, receiving_ms, duration_ms, blocked_ms },
  error: null,            // transport error string, if any
  url: 'https://...',     // final URL after redirects
  protocol: 'HTTP/2'
}
```

### More in `loadr/http` (V8)

On V8, the client imported from `loadr` or `loadr/http` can also do the following.
The global `http` and QuickJS have only what is above.

```js
import http from 'loadr/http';

const [a, b] = http.batch(['https://a/', ['POST', 'https://b/', { id: 1 }]]);
const res = await http.asyncRequest('GET', 'https://a/');
http.post(url, { note: 'hi', photo: http.file(open('./p.png', 'b'), 'p.png', 'image/png') });
http.get(http.url`https://a/users/${id}`);   // one metric name for every id

res.json('items.0.name');      // also items.#, items.#.name, items.#(price>5).name
res.html('h1').text();
res.submitForm({ formSelector: '#login', fields: { user: 'ada' } });
res.clickLink({ selector: 'a.next' });
```

- `batch` sends up to 20 requests at once, 6 per host, and takes an array or an
  object. `asyncRequest` calls made together are sent together.
- More `params`: `cookies`, `jar`, `redirects` (maximum), `auth: 'digest'` or
  `'ntlm'` (with `https://user:password@host/`; basic is the default),
  `compression` of the body (`'gzip'`, `'deflate'`, `'br'`, or several in order),
  `responseType` (`'text'`, `'binary'`, `'none'`), `throw` and `responseCallback`.
- A Windows domain goes before the user: `https://DOMAIN%5Cuser:password@host/`. NTLM
  requests in a `batch` are sent one after the other.
- `http.expectedStatuses(404, { min: 200, max: 299 })` says which statuses are not
  failures in `http_req_failed`. Pass it as `responseCallback`, or to
  `http.setResponseCallback()` for every request.
- `http.cookieJar()` is the VU's jar and `new http.CookieJar()` a separate one:
  `set(url, name, value, options?)`, `cookiesForURL(url)`, `delete(url, name)` and
  `clear(url)`.
- The response also has `cookies`, `request`, `error_code`, and `timings` without
  the `_ms` endings. `headers` can be read in any case. `remote_ip`, `remote_port`,
  `tls_version` (`http.TLS_1_3`) and `tls_cipher_suite` describe its connection.

## `check(value, conditions, tags?)`

```js
check(res, {
  'status 200': (r) => r.status === 200,
  'fast': (r) => r.duration_ms < 200,
  'flag set': someBoolean,
});
```

Each key records a pass/fail sample into the `checks` metric (tag
`check=<key>`). Returns `true` when all passed. Never throws.

## `sleep(seconds)` and `group(name, fn)`

```js
sleep(1.5);
group('checkout', () => { http.post('/cart', ...); });
```

Groups nest; samples inside carry `group="::checkout"` tags.

## Metrics

```js
const errors = new Counter('business_errors');
const queue = new Gauge('queue_depth');
const hits = new Rate('cache_hits');
const renderTime = new Trend('render_time');

errors.add(1);
queue.add(42);
hits.add(true);                       // or 1/0
renderTime.add(16.6, { page: 'home' });   // value + extra tags
```

Metrics are registered on first use (or declare them in YAML `metrics:` to
use them in thresholds with validation).

## `session` — the VU bridge

```js
session.vu              // VU id (number)
session.iteration       // current iteration (0-based)
session.scenario        // scenario name
session.vars.foo        // shared variable store: ${foo} in YAML sees this
session.vars.foo = 'x'
session.data('users')   // current data row for a source: {col: value}
session.cookieGet(url, name)
session.cookieSet(url, name, value)
session.cookiesClear()
// conveniences for YAML one-liners:
session.counterAdd(name, value, tags?)
session.gaugeSet(name, value, tags?)
session.rateAdd(name, pass, tags?)
session.trendAdd(name, value, tags?)
```

## `crypto`

```js
crypto.sha256('data', 'hex')       // or 'base64'
crypto.sha1('data', 'hex')
crypto.md5('data', 'hex')
crypto.hmac('sha256', 'secret', 'data', 'hex')
crypto.randomBytes(16)             // array of bytes
crypto.uuidv4()                    // string
```

On V8 there is also the standard
[`crypto.subtle`](https://developer.mozilla.org/docs/Web/API/SubtleCrypto): digests,
HMAC, AES (CBC, CTR, GCM), ECDSA and ECDH (P-256, P-384, P-521), RSA signatures and
RSA-OAEP, PBKDF2 and HKDF, with keys as `raw`, `jwk`, `spki` or `pkcs8`. RSA keys can be
imported but not generated, AES-GCM tags have 128 bits, and the salt of RSA-PSS is as
long as the hash.

## `encoding`

```js
encoding.b64encode('hello')        // 'aGVsbG8='
encoding.b64decode('aGVsbG8=')     // 'hello'
```

## More modules (V8)

```js
import { SharedArray } from 'loadr/data';
import exec from 'loadr/execution';
import { parseHTML } from 'loadr/html';
import secrets from 'loadr/secrets';
import { setTimeout } from 'loadr/timers';
import { fail, randomSeed } from 'loadr';
import { createHash, createHMAC } from 'loadr/crypto';

// Loaded once and shared by all VUs, read-only.
const users = new SharedArray('users', () => JSON.parse(open('./users.json')));

export default async function () {
  const user = users[exec.scenario.iterationInTest % users.length];
  const key = await secrets.get('api_key');   // `secrets:` in YAML, or the environment
  exec.vu.tags.plan = user.plan;              // on everything this VU measures from now on
  if (!key) exec.test.abort('no API key');
}
```

- `exec.vu`: `idInTest`, `iterationInScenario`, `iterationInInstance`, `tags`.
  `exec.scenario`: `name`, `executor`, `startTime`, `progress` (0 to 1),
  `iterationInTest`. `exec.instance`: `currentTestRunDuration`, `iterationsCompleted`,
  `iterationsInterrupted`, `vusActive`, `vusInitialized`. `exec.test`: `abort()`,
  `options`. In distributed runs `iterationInTest` counts per agent.
- `parseHTML(text)` returns a selection with jQuery-like methods: `find`, `first`,
  `eq`, `filter`, `each`, `map`, `attr`, `text`, `html`, `val`, `children`,
  `parent`, `next`, `serializeObject` and so on.

## WebSocket (V8)

```js
import { WebSocket } from 'loadr/ws';     // also a global

export default function () {
  const ws = new WebSocket('wss://chat.example.com/', null, { headers: { 'x-key': 'k' } });
  ws.onopen = () => ws.send('hello');
  ws.onmessage = ({ data }) => {          // text, or an ArrayBuffer
    check(data, { greeted: (text) => text.includes('welcome') });
    ws.close();
  };
}
```

- The iteration lasts until its sockets are closed, so several can be open at once.
- The third argument takes `headers`, `tags` and `timeout` (to connect). `ping(data)`
  sends a ping; `onping` and `onpong` listen for them.
- `connect(url, params?, (socket) => { ... })` from `loadr/ws` runs one connection and
  returns when it is closed. `socket` has `on(event, fn)` for `open`, `message`,
  `binaryMessage`, `ping`, `pong`, `error` and `close`, and `send`, `sendBinary`,
  `ping`, `close`, `setTimeout` and `setInterval`.
- The `name` tag is the address without its login and query, unless `tags` has one.
- Messages are not compressed. Metrics are those of the
  [`ws` protocol](../protocols/websocket.md#metrics).

## gRPC (V8)

```js
import grpc from 'loadr/grpc';

const client = new grpc.Client();
client.load(['protos'], 'greeter.proto');  // directories to search, then files

export default function () {
  if (__ITER === 0) client.connect('greeter.example.com:443');
  const res = client.invoke('hello.Greeter/SayHello', { name: 'ada' },
    { metadata: { 'x-key': 'k' }, timeout: '2s' });
  check(res, { ok: (r) => r.status === grpc.StatusOK && r.message.text === 'hi ada' });
}
```

- `connect(address, params?)` takes `plaintext` (no TLS), `reflect` (ask the server
  instead of `load`), `reflectMetadata`, `timeout`, `authority`, `maxReceiveSize`,
  `maxSendSize` and `tls: { cacerts, cert, key, insecureSkipVerify }` in PEM format.
  `loadProtoset(file)` reads a compiled descriptor set.
- A connection lasts until `client.close()` or the end of the test.
- `invoke` returns `status`, `message`, `headers`, `trailers` and `error`.
  `asyncInvoke` takes the same arguments and returns a promise.
- `new grpc.Stream(client, method, params?)` has `on('data' | 'error' | 'end', fn)`,
  `write(message)`, `end()` once you have sent everything, and `close()` to give up.

## Browser (V8)

```js
import { browser } from 'loadr/browser';

export default async function () {
  const page = await browser.newPage();
  await page.goto('https://shop.example.com/');
  await page.getByLabel('User name').fill('ada');
  await page.getByRole('button', { name: 'Log in' }).click();
  await page.locator('#welcome').waitFor();
  check(await page.title(), { 'logged in': (title) => title === 'My shop' });
  await page.screenshot({ path: 'shots/home.png' });
  await page.close();                      // records the page's web vitals
}
```

Pages run in Chrome or Chromium on Linux and macOS, which you install yourself; `CHROME` in the
environment names another program. The API follows
[Playwright's](https://playwright.dev/docs/api/class-page), and everything that talks to
the page returns a promise:

- `browser`: `newPage(options?)`, `newContext(options?)`, `context()`,
  `closeContext()`, `version()`. A context has its own cookies and takes `viewport`,
  `userAgent`, `locale`, `timezoneId`, `geolocation`, `permissions`, `colorScheme`,
  `extraHTTPHeaders`, `httpCredentials`, `ignoreHTTPSErrors`, `isMobile`, `hasTouch`
  and `offline`. Contexts close when the iteration ends. The login in `httpCredentials`
  only goes to sites you open with `goto`, or to `httpCredentials.origin` if you set it.
- Find elements with `locator(selector)`, `getByRole`, `getByLabel`, `getByText`,
  `getByPlaceholder`, `getByAltText`, `getByTitle`, `getByTestId` and
  `frameLocator`. Selectors are CSS, `//xpath` or `text=...`, joined with `>>`.
  Actions wait until the element can be used, and fail if several match.
- `press('ControlOrMeta+A')` uses Command on a Mac and Control elsewhere.
- Also there: `keyboard`, `mouse`, `touchscreen`, `evaluate`, `waitForURL`,
  `waitForResponse`, `waitForFunction`, `route` (answer or change requests), `on` for
  `console`, `dialog`, `popup`, `request` and `response`, `throttleNetwork` and
  `throttleCPU`.
- `setInputFiles` takes `{ name, mimeType, buffer }`, e.g. with `open(path, 'b')`.
- Pages cannot open `file:` addresses or save downloads, and screenshots may only be saved as `.png` or
  `.jpg` in the working directory or the test's directory.
- The first request of a window that a page opens can leave before `route` applies.
- Every page needs the memory and processor time of a browser tab. Use few VUs next to
  a scenario that sends plain requests.

## Environment & files

```js
__ENV.MY_VAR                       // process environment (string | undefined)
__VU, __ITER                       // VU id (from 1), iteration (from 0)
open('./payload.json')             // file contents as string
open('./blob.bin', 'b')            // as bytes
```

`open()` resolves relative to the test file's directory and refuses to read
outside it, unless you allow more: `loadr run --allow-read ../shared test.js`. That
works in local runs only. On V8, `open()` and `__ENV` also work at the top level of the script.

## `console`

`console.log/info/warn/error/debug` route into loadr's structured logging
(visible with `-v`, in the web UI log view, and in agent logs).
