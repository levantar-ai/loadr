# The CLI

```text
loadr <COMMAND>

Commands:
  run          Run a test (standalone, or submit to a controller)
  new          Write a first test to start from
  archive      Pack a test and all the files it needs into one file, to run anywhere
  deps         List the files and modules that a test needs
  inspect      Print a script's options, or a YAML test with its defaults, as JSON
  validate     Validate test files and print diagnostics
  convert      Convert tests of other tools, HAR and access-log files to loadr YAML
  controller   Run the distributed-mode controller
  agent        Run a load-generating agent
  chaos        Make services and pods on Kubernetes fail for a while
  operator     Run tests that are created as objects in Kubernetes
  record       Record a session as a test, by proxy or in a browser
  mcp          Let AI agents check and run tests
  plugin       List, install, enable, disable and inspect plugins
  report       Render an HTML report from a summary JSON file
  schema       Print the JSON Schema for test definitions
  completions  Generate shell completions
  version      Print version information
```

Global flags: `-q/--quiet` (errors only), `-v/--verbose` (repeat for more),
`--no-color`.

## `loadr run`

```bash
loadr run test.yaml                         # run locally
loadr run -e staging test.yaml              # apply the env.staging overrides
loadr run shop.js                           # a JavaScript/TypeScript test, no YAML
loadr run -e BASE_URL=http://localhost shop.js   # set a variable for this run (repeatable)
loadr run --vus 50 --duration 2m test.yaml  # override single-scenario load
loadr run --ui test.yaml                    # serve the live web UI during the run
loadr run --summary-export out.json test.yaml
loadr run -o json=samples.jsonl test.yaml   # ad-hoc output (repeatable)
loadr run --quiet test.yaml                 # summary only, no live progress
loadr run --controller host:6464 test.yaml  # submit via the controller's API port
```

| Exit code | Meaning |
|---|---|
| 0 | run finished, all thresholds passed |
| 1 | error (I/O, controller, ...) |
| 99 | run finished but thresholds failed |
| 104, 107 | the test is invalid, or its script has an error |
| 105 | stopped with Ctrl-C or `SIGTERM`, with a summary |
| 108, 110 | the test aborted itself, or marked itself as failed |

[All exit codes](../reference/exit-codes.md)

### Changing a test from the command line

These work for scripts and YAML tests, win over what the test says, and most can also be
set as `LOADR_...` in the environment (`loadr run --help` lists them all):

| Flags | For |
|---|---|
| `-u`, `-d`, `-i`, `-s 1m:50` or `--once`, `--scenario NAME` | the load |
| `--execution-segment 1/4:1/2` | a part of the load, with the others on other machines |
| `--rps`, `--batch`, `--max-redirects`, `--user-agent`, `--insecure-skip-tls-verify`, ... | HTTP |
| `--block-host`, `--block-ip`, `--dns`, `--local-ips` | the network |
| `--no-setup`, `--no-teardown`, `--no-thresholds` | leaving out parts |
| `--tag`, `--system-tags`, `--summary-mode`, `--summary-trend-stats`, `--summary-time-unit` | results |
| `--http-debug[=full]`, `--log-output file=run.log`, `--log-format json`, `--console-output` | logs |
| `-p`, `-l` | wait for a click on Resume in the web UI; keep it open after the test |

`-c options.json` reads a script's options from a file; those in the script win.

### Secrets

```bash
loadr run --secrets keys.env shop.js                             # NAME=VALUE lines
loadr run --secrets 'https://vault.example.com/v1/{name}' shop.js    # ask a web service
loadr run --secrets vault.json shop.js                           # ... that needs more
loadr run --secrets prod:keys.env shop.js                        # secrets.source('prod')
```

```json
{
  "url": "https://vault.example.com/v1/{name}",
  "headers": { "X-Vault-Token": "${env.VAULT_TOKEN}" },
  "path": "data.value"
}
```

`path` finds the secret in a JSON answer; `method`, `timeout` and `retries` are optional. The
service must use https unless it runs on this machine, and is asked once for each name.
`--secret NAME=VALUE` is for trying things out: other users can see it in the process list.
Scripts read secrets with `secrets.get('NAME')` from `loadr/secrets`, and loadr hides them in
logs, traces and reports.

### Traces

```bash
loadr run --traces-output otlp=https://collector.example.com:4318,proto=http,header.x-key=abc shop.js
```

sends a span for the run, each scenario, user and iteration to an OpenTelemetry collector,
with the reason of those that failed. The default is gRPC to `127.0.0.1:4317`. It does not work
with `--controller`.

### Selecting scenarios by tag

Tag scenarios in YAML with the scenario-level `tags` map, then run only the
ones you want with `--tags` / `--exclude-tags`. (These same tags are also
attached to the scenario's metric samples.)

```yaml
scenarios:
  smoke_read:
    executor: shared-iterations
    vus: 2
    iterations: 10
    tags: { suite: smoke, kind: read }     # name → value pairs
    flow: [ { request: { url: /api/v1/items } } ]
  full_write:
    executor: ramping-vus
    stages: [ { duration: 1m, target: 30 } ]
    tags: { suite: full, kind: write }
    flow: [ ... ]
```

The filter matches against tag **values**, not the tag names:

- `--tags a,b` — keep a scenario if it carries **at least one** of these values
  (any-match / OR). Omit `--tags` to start from every scenario.
- `--exclude-tags a,b` — drop a scenario if it carries **any** of these values.
- Exclude always wins: a scenario matched by both `--tags` and `--exclude-tags`
  is dropped.
- Both flags take a comma-separated list and may be repeated.
- If the filter leaves no scenarios, the run fails with an error rather than
  running nothing.

```bash
loadr run --tags smoke test.yaml                 # only scenarios tagged `smoke`
loadr run --tags read,write test.yaml            # tagged `read` OR `write`
loadr run --tags full --exclude-tags write test.yaml  # full load, reads only
loadr run --exclude-tags smoke test.yaml         # everything except smoke
```

After filtering, loadr prints how many of the original scenarios remain
(unless `--quiet`).

## `loadr new`, `archive`, `deps` and `inspect`

```bash
loadr new                                   # script.js
loadr new checkout.yaml                     # a YAML test
loadr new --template browser shop.js        # or minimal, protocol, or a file of your own

loadr archive shop.js -O shop.tar           # with its options, -e variables and files
loadr run shop.tar                          # on any machine; flags still win
loadr deps shop.js                          # what it needs
loadr inspect shop.js                       # its options, with passwords and tokens hidden
```

Files that the script opens before its first iteration are packed. So are the values of `-e`
and the keys in `tlsAuth`, so share an archive with that in mind; loadr names them when it writes
one. Secret files are not packed, and packages linked by pnpm do not work.

## `loadr validate`

```console
$ loadr validate broken.yaml
error at line 12, column 5 (scenarios.api.executor): `constant-arrival-rate` requires `pre_allocated_vus`
error at line 18, column 9 (scenarios.api.flow[0].request.url): `${vars.api_kye}` is not defined under `variables:` — did you mean `api_key`?
2 error(s), 0 warning(s)
```

`--format json` emits diagnostics as JSON for editor/CI integration.

## `loadr convert`

```bash
loadr convert plan.jmx -o converted.yaml
loadr convert k6-script.js -o converted.yaml
```

Conversion warnings (unsupported constructs, things to review) print to
stderr; the output always passes `loadr validate`.

## `loadr plugin`

```bash
loadr plugin list                      # discovered plugins + enabled state
loadr plugin install ./my-plugin-dir  # copy into the plugins directory
loadr plugin info my-extractor
loadr plugin disable my-extractor
loadr plugin enable my-extractor
```

The plugins directory is `~/.loadr/plugins` (override with
`LOADR_PLUGINS_DIR` or `--plugins-dir`).

## `loadr report`

```bash
loadr run --summary-export results.json test.yaml
loadr report results.json -o report.html
```

Produces a self-contained HTML file: interactive time-series charts
(throughput, latency p50/p95/p99, active VUs, error rate) plus the aggregate
metric tables, latency percentiles, and check and threshold outcomes —
shareable with people who don't run loadr. No network assets; the charts are
inline SVG drawn by a small inline script. See [HTML reports](../reporting.md)
for the chart details and the `timeline` schema.
