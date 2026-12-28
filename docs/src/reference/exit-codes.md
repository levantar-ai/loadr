# Exit codes

| Code | Meaning | Notes |
|---|---|---|
| `0` | success | run completed, every threshold passed |
| `1` | error | I/O failure, connection to controller failed, a wrong value on the command line, ... |
| `2` | wrong command line | unknown or missing arguments |
| `99` | thresholds failed | run completed (or was aborted by `abort_on_fail`) |
| `100` | `setup()` took too long | see `setup_timeout` |
| `101` | `teardown()` took too long | see `teardown_timeout` |
| `104` | invalid test | wrong YAML, script `options`, thresholds or settings; a scenario runs a function that does not exist |
| `105` | stopped from outside | Ctrl-C, `SIGTERM`, the web UI or the controller; with a summary |
| `107` | script error | the script does not load, or `setup()` or `teardown()` threw an error |
| `108` | aborted by the test | `exec.test.abort()` or `on_failure: abort_test` |
| `110` | marked as failed | `exec.test.fail()`, or an `expect()` that did not hold |
| `130` | interrupted | second Ctrl-C or `SIGTERM` (the first triggers a graceful stop with summary) |

If more than one applies, what happened to the run counts for more than its thresholds:
a run that is stopped with failed thresholds ends with `105`, not `99`. An error in an
iteration does not change the exit code: use a threshold on `checks` or `vu_exceptions`.

The JSON summary has the same as text in `cause`: `thresholds`, `setup_timeout`,
`teardown_timeout`, `config`, `stopped`, `script`, `aborted` or `marked_failed`. It is only
there if the run did not go to its end, or failed after it.

Runs on agents (`--controller`) end with the same codes.

CI example:

```yaml
- name: Load test gate
  run: loadr run -e ci --summary-export results.json --junit junit.xml perf/checkout.yaml
  # job fails automatically on any code but 0

- name: Publish report
  if: always()
  run: loadr report results.json -o report.html
```

For a turnkey setup, use the first-party
[GitHub Action and JUnit report](../ci/github-actions.md) instead — it installs
loadr, runs the plan, and surfaces thresholds in the PR's test panel.
