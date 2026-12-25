# Embedded JavaScript overview

loadr embeds its JavaScript engines (QuickJS by default, or V8) so dynamic logic lives next to the
declarative YAML. JS is usable three ways:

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
  memory_limit_mb: 64        # per-VU heap limit (default 64)
  engine: quickjs            # or v8 (default quickjs)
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

## Choosing an engine

Both engines are compiled into the `loadr` binary and run the same scripts with
the same standard library; there is nothing else to install.

- `quickjs` (default) — a small interpreter with very little cost per VU. Best
  for high VU counts and scripts that mostly wait on the network.
- `v8` — JIT-compiled, and the only engine that can import your own files and
  npm packages. Each VU uses more memory.

### Importing files and npm packages (V8)

```yaml
js:
  engine: v8
  file: ./script.js
```

```js
import { login } from './lib/auth.js';   // local file
import users from './users.json';        // JSON
import dayjs from 'dayjs';               // from node_modules
```

Run `npm install` next to the test to download packages; Node and npm are not
needed to run it. ES modules, CommonJS (`require`), `package.json` `exports`
and dynamic `import()` work as they do in Node, with these limits:

- Of Node's own modules only `buffer` exists; packages that need others (`fs`,
  `net`, `node:crypto`, ...) fail to load.
- These globals are provided: `Buffer`, `URL`, `URLSearchParams`, `TextEncoder`,
  `TextDecoder` (UTF-8 only), `Event`, `EventTarget`, `queueMicrotask`,
  `setTimeout`, `setInterval`, `setImmediate` and their `clear` functions.
- Timers fire while loadr waits for a promise your function returned, and count
  towards `timeout`. Any still waiting when the function finishes are dropped.
- Imports may only read from the test's project (the closest directory with a
  `package.json` below your home directory, or else the test's directory) and from
  the `node_modules` of that directory and its parents.
- [Distributed runs](../distributed/controller-agents.md#data-files) send agents
  everything the script imports by a literal name; `require(someVariable)` is not
  found.

## Isolation & limits

Every VU gets its **own** JS runtime and context — no shared mutable state
between VUs (each VU is fully isolated). Each runtime enforces:

- a heap limit (`memory_limit_mb`) — exceeding it throws (on V8, `ArrayBuffer`
  contents are not counted);
- a wall-clock interrupt per call (`timeout`) — infinite loops are killed;
- no filesystem or network access except through the provided APIs
  (`open()` is restricted to the test's directory).

## Values flow both ways

- Extracted YAML values appear in JS as `session.vars.<name>`.
- Values set from JS (`session.vars.x = ...`) are usable in YAML as `${x}`.
- `setup()`'s return value is passed to every scenario function and is
  readable in hooks.
