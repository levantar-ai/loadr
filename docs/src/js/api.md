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
- More `params`: `cookies`, `jar`, `redirects` (maximum), `auth: 'digest'` (with
  `https://user:password@host/`; basic is the default), `responseType` (`'text'`,
  `'binary'`, `'none'`), `throw` and `responseCallback`.
- `http.expectedStatuses(404, { min: 200, max: 299 })` says which statuses are not
  failures in `http_req_failed`. Pass it as `responseCallback`, or to
  `http.setResponseCallback()` for every request.
- `http.cookieJar()` is the VU's jar and `new http.CookieJar()` a separate one:
  `set(url, name, value, options?)`, `cookiesForURL(url)`, `delete(url, name)` and
  `clear(url)`.
- The response also has `cookies`, `request`, `error_code`, and `timings` without
  the `_ms` endings. `headers` can be read in any case.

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
  `exec.scenario`: `name`, `executor`, `startTime`, `iterationInTest`.
  `exec.instance`: `currentTestRunDuration`. In distributed runs
  `iterationInTest` counts per agent.
- `parseHTML(text)` returns a selection with jQuery-like methods: `find`, `first`,
  `eq`, `filter`, `each`, `map`, `attr`, `text`, `html`, `val`, `children`,
  `parent`, `next`, `serializeObject` and so on.

## Environment & files

```js
__ENV.MY_VAR                       // process environment (string | undefined)
__VU, __ITER                       // VU id (from 1), iteration (from 0)
open('./payload.json')             // file contents as string
open('./blob.bin', 'b')            // as bytes
```

`open()` resolves relative to the test file's directory and refuses to read
outside it. On V8, `open()` and `__ENV` also work at the top level of the script.

## `console`

`console.log/info/warn/error/debug` route into loadr's structured logging
(visible with `-v`, in the web UI log view, and in agent logs).
