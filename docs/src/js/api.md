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
  `tls_version` (`http.TLS_1_3`) and `tls_cipher_suite` describe its connection. `ocsp` is
  what the server sent about its certificate, e.g. `ocsp.status === http.OCSP_STATUS_GOOD`.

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

Groups nest; samples inside carry `group="::checkout"` tags, and `group_duration` is the
time each took.

## Metrics

```js
const errors = new Counter('business_errors');
const queue = new Gauge('queue_depth');
const hits = new Rate('cache_hits');
const renderTime = new Trend('render_time', true);   // true: milliseconds, not plain numbers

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

There are also `sha384`, `sha512`, `sha512_224`, `sha512_256`, `md4` and `ripemd160`.

On V8 there is also the standard
[`crypto.subtle`](https://developer.mozilla.org/docs/Web/API/SubtleCrypto): digests,
HMAC, AES (CBC, CTR, GCM), ECDSA and ECDH (P-256, P-384, P-521), Ed25519, X25519, RSA
signatures and RSA-OAEP, PBKDF2 and HKDF, with keys as `raw`, `jwk`, `spki` or `pkcs8`.
AES-GCM tags have 128 bits.

```js
import { parse } from 'loadr/crypto/x509';   // V8

const cert = parse(open('./server.pem'));    // or getSubject, getIssuer, getAltNames
if (new Date(cert.notAfter) < new Date()) fail(`expired: ${cert.subject.commonName}`);
```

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
  const key = await secrets.get('api_key');   // --secret(s), `secrets:` in YAML, or the environment
  exec.vu.tags.plan = user.plan;              // on everything this VU measures from now on
  if (!key) exec.test.abort('no API key');
}
```

- `exec.vu`: `idInTest`, `iterationInScenario`, `iterationInInstance`, `tags`.
  `exec.scenario`: `name`, `executor`, `startTime`, `progress` (0 to 1),
  `iterationInTest`. `exec.instance`: `currentTestRunDuration`, `iterationsCompleted`,
  `iterationsInterrupted`, `vusActive`, `vusInitialized`. `exec.test`: `abort()`, `fail()`
  (the test goes on, and fails at the end), `options`. In distributed runs `iterationInTest` counts per agent.
- `parseHTML(text)` returns a selection with jQuery-like methods: `find`, `first`,
  `eq`, `filter`, `each`, `map`, `attr`, `text`, `html`, `val`, `children`,
  `parent`, `next`, `serializeObject` and so on.

- [Where secrets come from](../getting-started/cli.md#secrets) is up to the command line.

### Big files and CSV

```js
import { open as openFile } from 'loadr/fs';
import { parse, Parser } from 'loadr/csv';

const file = await openFile('./users.csv');              // one copy for all VUs
const users = await parse(file, { asObjects: true });    // the whole file, shared as well

export default async function () {
  const user = users[exec.scenario.iterationInTest % users.length];
  for await (const [id, name] of new Parser(file, { skipFirstLine: true })) { /* ... */ }
}
```

A file has `read(Uint8Array)`, `seek(offset, SeekMode.Start)` and `stat()`. CSV options are
`delimiter`, `skipFirstLine`, `fromLine`, `toLine` and `asObjects`. `loadr/streams` has the
web's `ReadableStream`, `WritableStream` and `TransformStream`.

### Redis

```js
import { Client } from 'loadr/redis';

const redis = new Client('redis://localhost:6379');      // rediss:// for TLS

export default async function () {
  await redis.set('user:1', 'ada', 60);                  // seconds to live, optional
  check(await redis.get('user:1'), { found: (name) => name === 'ada' });
  await redis.sendCommand('GEOADD', 'towns', 13.4, 52.5, 'Berlin');   // any command
}
```

Connections open when they are first needed. Options can also be an object with `socket`
(`host`, `port`, `tls`, timeouts, `poolSize`), `username`, `password` and `database`; with
`masterName` for sentinels, or `{ cluster: { nodes: [...] } }`. See
[loadr.d.ts](https://loadr.io/docs/js/loadr.d.ts) for all commands. The
[Redis plugin](../plugins/redis.md) does the same for YAML tests.

## Assertions (V8)

```js
import http from 'loadr/http';
import { browser } from 'loadr/browser';
import { expect } from 'loadr/expect';

export default async function () {
  const res = http.get('https://shop.example.com/api/cart');
  expect(res.status, 'the cart loads').toBe(200);
  expect(res.json()).toMatchObject({ currency: 'EUR', items: expect.any(Array) });

  const page = await browser.newPage();
  await page.goto('https://shop.example.com/');
  await expect(page.locator('h1')).toHaveText('Welcome');     // waits for it
  await page.close();
}
```

| | `check()` | `expect()` |
|---|---|---|
| When it fails | the iteration goes on | it throws, which ends the iteration |
| The test | passes, unless a threshold on `checks` fails | [does not pass](../reference/exit-codes.md) (exit code 110) |
| Use it for | how often something holds under load | what must always hold, functional and browser tests |

- **Values:** `toBe`, `toEqual`, `toStrictEqual`, `toMatchObject`, `toBeTruthy`, `toBeFalsy`,
  `toBeNull`, `toBeUndefined`, `toBeDefined`, `toBeNaN`, `toBeGreaterThan`,
  `toBeGreaterThanOrEqual`, `toBeLessThan`, `toBeLessThanOrEqual`, `toBeCloseTo`,
  `toBeInstanceOf`, `toContain`, `toContainEqual`, `toHaveLength`, `toHaveProperty`,
  `toMatch`, `toThrow`.
- **Pages and locators:** `toBeVisible`, `toBeHidden`, `toBeEnabled`, `toBeDisabled`,
  `toBeEditable`, `toBeChecked`, `toBeInViewport`, `toHaveText`, `toContainText`,
  `toHaveValue`, `toHaveAttribute`, `toHaveCount`, `toHaveTitle`, `toHaveURL`. They retry for
  5 seconds, so `await` them.
- **`.not`** turns each around.
- **Parts of a value:** `expect.any(Number)`, `expect.anything()`, `expect.objectContaining()`,
  `expect.arrayContaining()`, `expect.stringContaining()`, `expect.stringMatching()`.
- **`expect.soft(...)`** goes on after a failure; the test still does not pass.
- **`expect.configure({ timeout: '10s', interval: 50, soft: true })`** returns an `expect`
  with other settings.
- The second argument names the assertion, which then shows up among the checks too.
- An error that the script catches does not count.

## Any protocol (V8)

`request()` reaches everything that has no module of its own: [plugins](../plugins/overview.md)
such as Kafka, PostgreSQL and MQTT, [TCP and UDP](../protocols/sockets.md),
[DNS and ping](../protocols/dns-ping.md).

```js
import { check } from 'loadr';
import { request } from 'loadr/request';

export const options = {
  plugins: ['kafka', 'postgres'],          // or { name, config }
  thresholds: { kafka_req_duration: ['p(95)<100'] },
};

export default function () {
  const sent = request('kafka://localhost:9092/orders', {
    plugin: { operation: 'produce', key: 'o-1', value: JSON.stringify({ id: 1 }) },
  });
  check(sent, { stored: (r) => r.error === null });

  const row = request('postgres://app:secret@localhost/shop', {
    sql: { query: 'SELECT total FROM orders WHERE id = $1', params: ['1'] },
  });
  check(row, { 'has a total': (r) => r.details.rows === 1 });

  const echo = request('tcp://localhost:7', { body: 'hi', socket: { readBytes: 2 } });
}
```

- `plugin` holds what the plugin's page describes for YAML tests, in the same form. So do
  `sql` for databases, and `method`, `headers`, `body` and `timeout`.
- `tags` go on the samples, `name` replaces the address in them. Logins and queries in an
  address stay out of the metrics.
- The response has `status`, `statusText`, `headers`, `body` (text), `bytes()`, `json()`,
  `error` (`null` if there is none), `duration`, `timings`, and `details`: what the
  protocol reports besides, such as `rows`.
- A failure is in `error`; only mistakes in the call throw.
- Metrics are those of YAML tests, such as `kafka_reqs` and `kafka_req_duration`.
- A plugin has to be installed (`loadr plugin install kafka`), on agents too, or be in
  the directory that `--plugins-dir` names. A script cannot name a file to load.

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
- The third argument takes `headers`, `tags`, `timeout` (to connect) and
  `compression: 'deflate'`. `ping(data)`
  sends a ping; `onping` and `onpong` listen for them.
- `connect(url, params?, (socket) => { ... })` from `loadr/ws` runs one connection and
  returns when it is closed. `socket` has `on(event, fn)` for `open`, `message`,
  `binaryMessage`, `ping`, `pong`, `error` and `close`, and `send`, `sendBinary`,
  `ping`, `close`, `setTimeout` and `setInterval`.
- The `name` tag is the address without its login and query, unless `tags` has one.
- Metrics are those of the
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
  `maxSendSize` and `tls: { cacerts, cert, key, password, insecureSkipVerify }` in PEM
  format. `loadProtoset(file)` reads a compiled descriptor set. Both loads return the
  methods they found.
- `healthCheck(service?)` asks the server's health service:
  `client.healthCheck().status === grpc.HealthCheckServing`.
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

Pages run in Chrome or Chromium, which you install yourself; the
[environment](../protocols/browser.md#runtime-requirement) names another program or its flags. The API follows
[Playwright's](https://playwright.dev/docs/api/class-page), and everything that talks to
the page returns a promise:

- `browser`: `newPage(options?)`, `newContext(options?)`, `context()`,
  `closeContext()`, `version()`. A context has its own cookies and takes `viewport`,
  `userAgent`, `locale`, `timezoneId`, `geolocation`, `permissions`, `colorScheme`,
  `extraHTTPHeaders`, `httpCredentials`, `ignoreHTTPSErrors`, `isMobile`, `hasTouch`,
  `offline` and `proxy: { server, username, password, bypass }`. `...devices['Pixel 7']` has
  those of a phone. Contexts close when the iteration ends. The login in `httpCredentials`
  only goes to sites you open with `goto`, or to `httpCredentials.origin` if you set it.
- Find elements with `locator(selector)`, `getByRole`, `getByLabel`, `getByText`,
  `getByPlaceholder`, `getByAltText`, `getByTitle`, `getByTestId` and
  `frameLocator`. Selectors are CSS, `//xpath` or `text=...`, joined with `>>`.
  Actions wait until the element can be used, and fail if several match.
- `chromium.connectOverCDP('ws://host:9222/devtools/browser/...')` uses a browser that runs
  elsewhere. Neither that nor `proxy` works in tests that block hosts or addresses.
- `press('ControlOrMeta+A')` uses Command on a Mac and Control elsewhere.
- Also there: `keyboard`, `mouse`, `touchscreen`, `evaluate`, `waitForURL`,
  `waitForResponse`, `waitForFunction`, `route` (answer or change requests), `on` for
  `console`, `dialog`, `popup`, `request` and `response`, `throttleNetwork` and
  `throttleCPU`, `emulateVisionDeficiency`, `workers`, and the headers, sizes and timings of
  requests as they were sent.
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
`loadr run --no-system-env` leaves only what `-e` sets in `__ENV`.

## `console`

`console.log/info/warn/error/debug` route into loadr's structured logging
(visible with `-v`, in the web UI log view, and in agent logs).
