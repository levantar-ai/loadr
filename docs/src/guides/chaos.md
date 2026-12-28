# Chaos testing (fault injection)

A load test that only runs on a healthy network tells you how the system
behaves on a good day. The `faults:` block degrades the traffic loadr
generates — **added latency jitter** and **dropped requests** — so you can
rehearse the bad day: do the retries fire, do the
[thresholds](../yaml/thresholds.md) catch it, do the dashboards and alerts
light up?

```yaml
faults:
  latency:
    jitter: 100ms            # extra client-side delay per request
    distribution: gaussian   # gaussian | uniform
  drop_rate: 0.05            # drop 5% of requests
  drop_mode: before_send     # dropped before they leave the client

scenarios:
  api:
    executor: constant-vus
    vus: 20
    duration: 2m
    flow:
      - request: { url: /api/orders }
```

These faults are injected **in the load generator**, not in your infrastructure —
nothing is installed on the target, and turning chaos off is deleting four
lines of YAML. That makes this the cheap, repeatable end of chaos engineering:
same plan, same CI job, plus faults.

To make a service or pods in your cluster fail instead, see
[Faults in Kubernetes](#faults-in-kubernetes).

## `latency` — jitter

Every request gets an extra delay before it completes, drawn per request from
the configured distribution and scaled by `jitter`:

| `distribution` | Shape of the added delay |
|---|---|
| `uniform` | spread evenly across the jitter range |
| `gaussian` | clustered around the middle with occasional outliers (never negative) |

The delay is indistinguishable from network latency to everything downstream:
it lands in `http_req_duration`, moves the percentiles, and trips latency
thresholds exactly as real slowness would.

## `drop_rate` / `drop_mode` — loss

`drop_rate` is the fraction (`0..1`) of requests to drop. `drop_mode:
before_send` (the only mode today) fails the request before it leaves the
client — it never reaches the target, and it counts as a failed request in
`http_req_failed`, checks and error-rate thresholds.

## The `faults_injected` counter

Every injected fault — a jittered request or a dropped one — increments the
**`faults_injected`** counter. It appears in the summary and on the run
[timeline](../reporting.md), so you can see chaos overlaid on the latency and
error charts, and you can threshold on it like any counter:

```yaml
thresholds:
  faults_injected: [ "count>0" ]      # fail the run if chaos silently no-oped
  http_req_failed: [ "rate<0.10" ]    # ...while proving errors stay bounded
```

## What to assert under chaos

A chaos run flips the intent of your gates: instead of "nothing goes wrong",
assert "when things go wrong, the system degrades the way we promised".

```yaml
faults:
  latency: { jitter: 200ms, distribution: uniform }
  drop_rate: 0.02
  drop_mode: before_send

thresholds:
  http_req_duration: [ "slo(95%) < 800ms" ]   # SLO holds despite jitter
  checks: [ "rate>0.90" ]                     # graceful degradation, not collapse
  faults_injected: [ "count>0" ]
```

Keep the chaos plan separate from your clean-baseline plan — and never feed a
chaos run to [`loadr compare`](compare.md) as a baseline.

## Faults in Kubernetes

`chaos:` makes things go wrong behind the front door: a service that is slow or fails,
and pods that die, at set times during the test.

```yaml
chaos:
  - at: 30s                    # after the start of the test (default: at once)
    for: 1m
    service: payments
    namespace: shop            # default: that of your kubeconfig
    faults:
      delay: 200ms             # added to every answer
      jitter: 50ms             # more or less than that, at random
      error_rate: 0.2          # this share gets `status` as its answer
      status: 503              # the default; gRPC calls get UNAVAILABLE
      drop_rate: 0.01          # this share gets no answer at all
      paths: [ /v1/charge ]    # only these (default: all)
  - at: 2m
    kill_pods:
      selector: app=checkout
      percent: 33              # or `count`; one pod if there is neither
      grace_period: 0s         # a crash (default: what the pod says)
```

A test only does this if whoever runs it agrees:

```bash
loadr run --allow-chaos test.yaml            # in the current context
loadr run --allow-chaos --kube-context staging test.yaml
```

Scripts have the same as `options.chaos`. Without a test, such as next to one that is
running already:

```bash
loadr chaos service payments --for 5m --delay 200ms --error-rate 0.2
loadr chaos kill-pods -l app=checkout --percent 33 --grace-period 0s
loadr chaos clean                            # undo what a killed loadr has left
loadr chaos proxy --route 8080=api.test:80 --delay 1s   # anywhere, without Kubernetes
```

### How it works, and what to look out for

loadr starts a proxy pod and lets the service send its traffic there; the proxy passes it
on to your pods. Nothing in your pods changes. At the end, after Ctrl-C and after errors,
the service gets its own selector back. If loadr is killed or loses its connection in
between, the faults stop by themselves soon after their time, but the proxy stays in the
way: run `loadr chaos clean`.

- Connections that are open already stay with the pods they go to. Clients that keep them
  only see the faults on new ones.
- Your pods see the address of the proxy, not that of the client.
- Tools that keep a cluster as it is in Git (Argo CD, Flux) may undo the change early.
- Services with UDP ports or without a selector are refused.
- The cluster has to be able to pull `ghcr.io/levantar-ai/loadr`, or the image that
  `--chaos-image` names.
- Only `loadr run` does this, also with `--controller`; not runs started in the web UI.
- loadr talks to the cluster through `kubectl proxy`, limited to what it needs. On
  Windows that opens a port on 127.0.0.1 for as long as it runs, which other users of the
  same machine could use.
- After the first Ctrl-C, wait: loadr puts the service back before it ends.

It needs these rights in the namespace:

```yaml
rules:
  - { apiGroups: [""], resources: [services], verbs: [get, list, create, patch, delete] }
  - { apiGroups: [""], resources: [pods], verbs: [get, list, create, delete] }
  - { apiGroups: [""], resources: [pods/log], verbs: [get] }
```
