# Migrating from k6

Two paths, freely mixed:

1. **Automatic**: `loadr convert script.js -o test.yaml` translates options,
   scenarios, stages, thresholds, plain `http.*` calls, `check`s, `sleep`s and
   `group`s into YAML, and preserves anything it can't translate as embedded
   JS with warnings.
2. **Keep your script**: `loadr run script.js` runs HTTP scripts as they are, with
   the script's own `options`. `k6/*` imports resolve to loadr's modules.

## Concept map

| k6 | loadr |
|---|---|
| `export const options = { vus, duration }` | scenario with `constant-vus` |
| `options.stages` | `ramping-vus` + `stages:` |
| `options.scenarios.<name>` | `scenarios.<name>` (same executor names) |
| `options.thresholds` | `thresholds:` (same expression syntax) |
| `import http from 'k6/http'` | works as-is |
| `check(res, {...})` | works as-is; or YAML `checks:` |
| `sleep(n)` | works as-is; or YAML `think_time` |
| `group(name, fn)` | works as-is; or YAML `group:` step |
| `Trend/Counter/Rate/Gauge` | work as-is; or YAML `metrics:` |
| `__ENV.FOO` | works as-is; or `${env.FOO}` in YAML |
| `open('data.csv')` + papaparse | `data:` block (CSV native) |
| `setup()` / `teardown()` | identical lifecycle |
| `k6 run script.js` | `loadr run script.js`, or `loadr run test.yaml` |
| `k6 run -e NAME=value` | `loadr run -e NAME=value` |
| exit code 99 on threshold failure | identical, as are [those for other failures](../reference/exit-codes.md) |
| `--out junit` / xk6-output-junit | `--junit` (built in) + [GitHub Action](../ci/github-actions.md) |
| k6 Cloud / dashboards | built-in web UI + Prometheus/Grafana outputs |
| `K6_VUS`, `K6_DURATION`, ... | `LOADR_VUS`, `LOADR_DURATION`, ... |
| xk6 extensions | [plugins](../plugins/overview.md) (no rebuild), called with [`request()`](../js/api.md#any-protocol-v8) |

## What the converter handles

`loadr convert` covers the common 90%: `vus`/`duration`/`stages`/
`iterations`, the full `options.scenarios` matrix (camelCase →
snake_case), thresholds incl. `abortOnFail`/`delayAbortEval`, `http.get/post/
put/del/patch/head/options/request` with literal URLs/bodies/headers,
`JSON.stringify` bodies, `check` patterns (status equality, `body.includes`,
duration comparisons — others become `js` conditions), `sleep` (constant and
`Math.random()` uniform), `group`, custom metric declarations, and
recognized imports.

Anything else — loops, conditionals, custom logic — is preserved verbatim in
the `js:` block and listed as a warning, so the converted test **always runs**.

## Differences to know

- **Trend values**: loadr's `res.duration_ms` ≈ k6's `res.timings.duration`.
  The converter rewrites the common forms; review custom timing math.
- **Modules**: all of k6's own modules work, those in `k6/experimental` included.
- **Browser**: close the page to record its web vitals. Tests that block hosts or
  addresses can use neither a context's `proxy` nor `connectOverCDP()`.
- **TLS**: of several certificates in `tlsAuth` without `domains`, the first is used.
- **`http`**: `compression: 'zstd'` is an error.
- **Secrets**: `--secret-source` is [`--secret` and `--secrets`](../getting-started/cli.md#secrets).
- **Other flags**: `--out` works; `k6 new`, `archive`, `deps` and `inspect` are `loadr new`,
  `archive`, `deps` and `inspect`. k6's archives and its REST API are not supported, nor
  is Grafana Cloud.
- **Exit codes**: a file that does not exist and a wrong command line are 1 or 2, not 255.
- **`open()` and imports** cannot leave the test's directory (or its npm project or git
  repository, for imports). `--allow-read <DIR>` allows another one.
- **`maxVUs`** in `loadr inspect` adds up the peaks of scenarios that overlap.
- **`check()`** records a failure when a condition throws, instead of stopping the
  iteration.
- **HTML** is parsed as written; missing tags are not repaired as in a browser.
