# Kubernetes operator

With the operator, a load test is an object in the cluster: create a `LoadTest`, and the
operator starts the pods, waits for the result and writes it down.

```bash
loadr operator --manifest | kubectl apply -f -
```

That installs the `LoadTest` type and the operator in the namespace `loadr`.

## A test

Its files are in a config map:

```bash
kubectl create configmap shop-test --from-file=shop.js --from-file=users.csv
```

```yaml
apiVersion: loadr.io/v1alpha1
kind: LoadTest
metadata: { name: shop }
spec:
  test: { configMap: shop-test, file: shop.js }
  agents: 5                      # pods that make the load (default: 1)
  args: [ --tag, build=1234 ]    # more arguments for `loadr run`
  env:
    - { name: BASE_URL, value: "http://shop" }
  resources: { requests: { cpu: "1", memory: 512Mi } }
```

`image`, `serviceAccountName`, `imagePullSecrets`, `nodeSelector` and `tolerations` are
those of a pod.

## The result

```bash
kubectl get loadtests
kubectl wait loadtest/shop --for=jsonpath='{.status.phase}'=Passed --timeout=10m
kubectl logs job/shop-loadr
```

| Phase | Meaning |
|---|---|
| `Pending` | cannot start yet, such as because of a quota; `status.message` says why |
| `Starting`, `Running` | under way |
| `Passed` | all thresholds held |
| `Failed` | the test ran, and a threshold failed, or it aborted or failed itself |
| `Error` | it did not run properly; see `status.message` |

`status.exitCode` is one of the [exit codes](../reference/exit-codes.md). A test runs once
and cannot be changed: create another one for the next run. Deleting it removes all that
belongs to it.

## Security

Whoever may create a `LoadTest` in a namespace can run containers there, with its secrets
and service accounts, just as with a `Job`. The manifest gives that right to nobody. For
[chaos](../guides/chaos.md#faults-in-kubernetes) in a test, add `args: [ --allow-chaos ]` and
a `serviceAccountName` that has the rights listed there.

If there is more than one agent, a network policy lets only the test's own agents reach its
controller. That needs a network plugin that enforces such policies; the connection
between them is not encrypted.
