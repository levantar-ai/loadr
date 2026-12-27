# Embedded JavaScript overview

loadr embeds its JavaScript engines (V8 and QuickJS) so dynamic logic lives next to the
declarative YAML. JS is usable four ways:

## 1. Inline expressions

Anywhere `${...}` works, `${js: <expr>}` evaluates in the VU's runtime:

```yaml
headers:
  X-Request-Id: "${js: crypto.uuidv4()}"
params:
  page: "${js: Math.ceil(Math.random() * 10)}"
```

## 2. Inline script steps

```yaml
flow:
  - js: "session.counterAdd('pages_viewed', 1)"
  - js:
      script: |
        const row = session.data('users');
        session.vars.greeting = `hello ${row.username}`;
  - js:
      call: warmCache        # an exported function from the module
```

## 3. A module (inline or file)

```yaml
js:
  file: ./script.js          # or  script: |  (inline source)
  timeout: 10s               # per-call wall-clock limit (default 10s)
  memory_limit_mb: 64        # per-VU heap limit (see "Isolation & limits")
  engine: v8                 # or quickjs (default v8)
```

The module is an ES module that imports loadr's built-in standard library:

```js
import http from 'loadr/http';
import { check, sleep, group } from 'loadr';
import { Counter, Trend } from 'loadr/metrics';

export function setup() { /* once, before VUs start */ return {...}; }
export default function (data) { /* per iteration when exec/default used */ }
export function teardown(data) { /* once, after the run */ }
export function beforeRequest(req) { /* around every YAML request */ return req; }
export function afterRequest(res) { /* ... */ }
```

## 4. A test that is only a script

```sh
loadr run shop.js                                  # or .mjs, .ts, .mts
loadr run shop.js --vus 20 --duration 1m           # replaces the script's load
loadr run shop.js -e BASE_URL=https://test.example # __ENV.BASE_URL
```

```js
import http from 'loadr/http';
import { check, sleep } from 'loadr';

export const options = {
  scenarios: {
    browse: { executor: 'constant-vus', vus: 10, duration: '1m' },
    buy: { executor: 'constant-arrival-rate', rate: 5, duration: '1m',
           preAllocatedVUs: 10, exec: 'buy' },
  },
  thresholds: { http_req_duration: ['p(95)<400'] },
};

export default function () { http.get(`${__ENV.BASE_URL}/`); sleep(1); }
export function buy() { http.post(`${__ENV.BASE_URL}/cart`, { sku: 1 }); }
```

- `options` takes `scenarios` (or just `vus` with `duration`, `iterations` or
  `stages`), `thresholds`, `tags`, `hosts`, `userAgent`, `maxRedirects`,
  `insecureSkipTLSVerify`, `discardResponseBodies`, `noConnectionReuse` and those in
  the table below. loadr warns about any other. Without `options` the test is one
  iteration. Most have a [flag](../getting-started/cli.md#changing-a-test-from-the-command-line) too.
- `loadr new` writes a first script to start from.
- A threshold on something that never happened, such as `http_reqs: ['count>0']` without
  a request, counts as zero. In YAML tests it passes.
- The test's clock starts once every user has loaded the script.
- An iteration may take 10 minutes, and starts without cookies.
- `handleSummary(data)` may return an object of files to write, by path, with
  `stdout` for the console. They must be in the working directory or the test's
  directory, not hidden, and end in `.json`, `.html`, `.txt`, `.xml`, `.csv` or
  `.md`. Project files such as `package.json` are refused; other files with that
  name are replaced. `data.metrics.<name>.values` holds the results, and
  `data.root_group` the checks of each group. If it fails, loadr prints its own summary.
- `js.standalone: true` gives a YAML test the same cookie and summary behaviour.
- Scripts run directly use V8, and the proxies in `HTTP_PROXY`, `HTTPS_PROXY` and
  `NO_PROXY`. With `--controller`, `-e KEY=VALUE` is refused: set the variables where the
  agents run.

| Option | Effect |
|---|---|
| `rps` | most requests per second of all scenarios together |
| `batch`, `batchPerHost` | how many requests `http.batch()` sends at once (20, and 6 per host) |
| `minIterationDuration` | shorter iterations wait until this long has passed |
| `noCookiesReset` | keep cookies from one iteration to the next |
| `summaryTrendStats` | what the summary shows for timings, e.g. `['avg', 'p(99.9)', 'count']` |
| `throw` | requests that get no response throw |
| `tlsAuth` | client certificates in PEM format, `[{ cert, key, password, domains: ['*.example.com'] }]`; of several without `domains` the first is used |
| `tlsVersion`, `tlsCipherSuites` | `{ min: 'tls1.0', max: 'tls1.3' }`, by default from `tls1.2`; ciphers up to TLS 1.2, [old ones too](../protocols/http.md#old-servers) |
| `tlsAIAFetch` | get the issuer of a certificate if the server left it out |
| `blockHostnames`, `blacklistIPs` | hosts (`*.example.com`) and addresses (`10.0.0.0/8`) never to connect to |
| `dns`, `localIPs` | `{ ttl: '5m', select: 'random', policy: 'preferIPv4' }`; addresses of this machine to connect from |
| `noVUConnectionReuse` | new connections in every iteration |
| `systemTags` | the built-in tags that samples carry |
| `summaryTimeUnit` | `'s'`, `'ms'` or `'us'` |
| `setupTimeout`, `teardownTimeout`, `handleSummaryTimeout` | time limits of these functions |
| `httpDebug`, `consoleOutput`, `paused`, `executionSegment`, ... | about one run; see the flags of the same names |
| `env` of a scenario | adds to `__ENV` in that scenario |

With `--controller`, agents get the certificates and keys in `tlsAuth` too.

## Choosing an engine

Both engines are compiled into the `loadr` binary and run the same scripts with
the same standard library; there is nothing else to install.

- `v8` (default) — JIT-compiled, and the only engine that can import your own
  files and npm packages, and use WebSocket, gRPC and browser pages from scripts.
- `quickjs` — a small interpreter. The process starts about 10 MB smaller. Each VU
  with a simple script then takes about 0.2 MB on either engine.

### Importing files and npm packages (V8)

```js
import { login } from './lib/auth.js';   // local file
import users from './users.json';        // JSON
import dayjs from 'dayjs';               // from node_modules
import { v4 } from 'https://example.com/uuid.js'; // downloaded once per run
```

Run `npm install` next to the test to download packages; Node and npm are not
needed to run it. ES modules, CommonJS (`require`), `package.json` `exports`
and dynamic `import()` work as they do in Node, with these limits:

- Of Node's own modules these exist, with or without `node:`: `assert`, `buffer`,
  `crypto`, `events`, `path`, `perf_hooks`, `process`, `querystring`, `stream`,
  `string_decoder`, `timers`, `url` (only `URL` and `URLSearchParams`) and `util`.
  Packages that need others (`fs`, `net`, `http`, ...) fail to load.
- `crypto` has hashes, HMAC, random values, RSA and EC signatures with keys in PEM
  format, AES in CBC, CTR and GCM mode, RSA encryption, PBKDF2 and HKDF. That covers
  creating and checking tokens with `jsonwebtoken`. It cannot generate RSA keys, which
  `crypto.subtle` can.
- These globals are provided: `Buffer`, `process`, `performance`, `URL`, `URLSearchParams`, `TextEncoder`,
  `TextDecoder` (UTF-8 only), `Event`, `EventTarget`, `AbortController`, `Blob`, the web streams, `queueMicrotask`,
  `setTimeout`, `setInterval`, `setImmediate` and their `clear` functions.
- Timers fire while loadr waits for a promise your function returned, and count
  towards `timeout`. Any still waiting when the function finishes are dropped.
- Imports may only read from the test's project (the closest directory with a
  `package.json` below your home directory, or else the test's directory) and from
  the `node_modules` of that directory and its parents, stopping below any that
  every user can write to, such as `/tmp`. Files of the same git repository and those
  below an `--allow-read <DIR>` can be imported too.
- `https://` imports run whatever the server returns, with the same rights as your
  script: like an npm package, they can use `open()` on files in the test's
  directory, `__ENV` and secrets, and send requests. Pin a version and use hosts
  you trust. Their own imports must be `https://` too. Every agent downloads its
  own copy.
- [Distributed runs](../distributed/controller-agents.md#data-files) send agents
  everything the script imports by a literal name; `require(someVariable)` is not
  found.

### TypeScript

`js.file` may be a `.ts` file on either engine, and imports may be too. loadr
removes the types without checking them; run `tsc` for that. Import types with
`import type`: it is optional, but keeps line numbers in errors exact.

For completion and checking in your editor, save
[loadr.d.ts](https://loadr.io/docs/js/loadr.d.ts) next to the test with this
`tsconfig.json`:

```json
{
  "compilerOptions": {
    "target": "ES2022",
    "module": "Preserve",
    "lib": ["ES2022", "DOM"],
    "types": [],
    "strict": true,
    "noEmit": true,
    "skipLibCheck": true,
    "allowImportingTsExtensions": true,
    "verbatimModuleSyntax": true
  }
}
```

`DOM` supplies types such as `URL` and `setTimeout`, but also describes browser
features that loadr lacks, `fetch` for example.

## Finding slow code and debugging

Both options use V8, watch the first VU, and work in local runs only.

```sh
loadr run test.yaml --profile script.cpuprofile
```

prints the script lines that took the most time and writes a profile that Chrome
DevTools (Performance tab) and VS Code open.

```sh
loadr run test.yaml --inspect
```

waits for Chrome: open `chrome://inspect`, click *inspect*, and the script stops
on its first line. Breakpoints, stepping and the console work as usual. Use one
VU, and `per-vu-iterations` so that the test does not end while you are paused.
`--inspect=127.0.0.1:9230` picks another port; other machines cannot connect,
because whoever does can run code in the test.

## Isolation & limits

Every VU gets its **own** JS context — no shared mutable state between VUs (each
VU is fully isolated). On V8, VUs share the engine around their contexts, which
saves about 1 MB each; one that waits for a response or sleeps does not hold up
the others. Each VU has:

- a heap limit (`memory_limit_mb`) — exceeding it throws. On V8, `ArrayBuffer`
  contents are not counted, and VUs that share an engine also share their 64 MB
  each; set `memory_limit_mb` to give every VU an engine and a limit to itself;
- a wall-clock interrupt per call (`timeout`) — infinite loops are killed;
- no filesystem or network access except through the provided APIs
  (`open()` is restricted to the test's directory and those given with
  `--allow-read <DIR>`).

On x86-64 Linux, V8 has 4 GB for the scripts of all VUs in one process. Keep large data in a `SharedArray`, which does not count, and spread
bigger tests over several [agents](../distributed/overview.md).

## Values flow both ways

- Extracted YAML values appear in JS as `session.vars.<name>`.
- Values set from JS (`session.vars.x = ...`) are usable in YAML as `${x}`.
- `setup()`'s return value is passed to every scenario function and is
  readable in hooks.
