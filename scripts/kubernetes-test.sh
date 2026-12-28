#!/usr/bin/env bash
# `loadr operator` and `loadr chaos` on a real cluster: k3s in Docker.
#   docker build -f deploy/Dockerfile -t loadr . && scripts/kubernetes-test.sh loadr
set -euo pipefail

image=${1:?usage: kubernetes-test.sh IMAGE}
k3s=rancher/k3s:v1.33.6-k3s1
name=loadr-kubernetes-test
dir=$(mktemp -d)
start=$SECONDS
step() { echo "== $((SECONDS - start))s $*"; }
finish() {
  code=$?
  if [ $code != 0 ]; then
    kubectl get loadtests,jobs,pods,services -A || true
    kubectl get events -A --field-selector type=Warning | tail -20 || true
    kubectl logs -n loadr deployment/loadr-operator --tail=20 || true
    for pod in $(kubectl get pods -o name); do echo "-- $pod"; kubectl logs --all-containers --tail=40 "$pod" || true; done
  fi
  docker rm -f "$name" >/dev/null
  rm -rf "$dir"
  exit $code
}
trap finish EXIT

step "a cluster"
docker run -d --privileged --name "$name" --tmpfs /run --tmpfs /var/run -p 127.0.0.1::6443 "$k3s" \
  server --disable=traefik,metrics-server,local-storage,servicelb \
  --kubelet-arg='eviction-hard=nodefs.available<1%,imagefs.available<1%' \
  --kubelet-arg='eviction-minimum-reclaim=nodefs.available=0,imagefs.available=0' \
  >/dev/null
# k3s is kubectl too, if it is called that.
docker cp -q "$name:/bin/k3s" "$dir/kubectl"
docker create --name "$name-image" "$image" >/dev/null
docker cp -q "$name-image:/usr/local/bin/loadr" "$dir/loadr"
docker rm "$name-image" >/dev/null
export PATH="$dir:$PATH" KUBECONFIG="$dir/config" HOME="$dir"
until docker exec "$name" cat /etc/rancher/k3s/k3s.yaml > "$dir/k3s.yaml" 2>/dev/null; do sleep 1; done
port=$(docker port "$name" 6443/tcp | cut -d: -f2)
sed "s/:6443/:$port/" "$dir/k3s.yaml" > "$dir/config"
docker tag "$image" loadr:test
until docker exec "$name" ctr version >/dev/null 2>&1; do sleep 0.5; done
docker save loadr:test | docker exec -i "$name" ctr images import - >/dev/null
until kubectl get serviceaccount default >/dev/null 2>&1; do sleep 1; done

step "a shop, and the operator"
loadr operator --manifest --image loadr:test | kubectl apply -f - >/dev/null
kubectl apply -f - >/dev/null <<'YAML'
apiVersion: apps/v1
kind: Deployment
metadata: { name: cart }
spec:
  replicas: 2
  selector: { matchLabels: { app: cart } }
  template:
    metadata: { labels: { app: cart } }
    spec:
      containers:
        - name: cart
          # Any web server.
          image: loadr:test
          args: [controller, --ui-bind=0.0.0.0:80, --storage-dir=/tmp/x]
          ports: [{ name: web, containerPort: 80 }]
          readinessProbe: { httpGet: { path: /healthz, port: web }, periodSeconds: 1 }
---
apiVersion: v1
kind: Service
metadata: { name: cart }
spec:
  selector: { app: cart }
  ports: [{ name: http, port: 8080, targetPort: web }]
---
apiVersion: v1
kind: ServiceAccount
metadata: { name: chaos }
---
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata: { name: chaos }
rules:
  - { apiGroups: [""], resources: [services], verbs: [get, list, create, patch, delete] }
  - { apiGroups: [""], resources: [pods], verbs: [get, list, create, delete] }
  - { apiGroups: [""], resources: [pods/log], verbs: [get] }
---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata: { name: chaos }
roleRef: { apiGroup: rbac.authorization.k8s.io, kind: Role, name: chaos }
subjects: [{ kind: ServiceAccount, name: chaos }]
---
apiVersion: v1
kind: ConfigMap
metadata: { name: tests }
data:
  chaos.js: |
    import http from 'loadr/http';
    export const options = {
      scenarios: { s: { executor: 'constant-arrival-rate', rate: 20, duration: '25s', preAllocatedVUs: 20 } },
      noConnectionReuse: true,
      chaos: [
        { at: '1s', for: '8s', service: 'cart',
          faults: { delay: '300ms', error_rate: 0.5, status: 418 } },
        { at: '18s', kill_pods: { selector: 'app=cart' } },
      ],
      thresholds: {
        'http_reqs{status:418}': ['count>30'],
        'http_req_duration{status:418}': ['min>=300'],
        'http_reqs{status:200}': ['count>250'],
        'http_req_duration{status:200}': ['med<300', 'max>=300'],
      },
    };
    export default () => http.get('http://cart:8080/healthz');
  agents.js: |
    import http from 'loadr/http';
    import { shop } from './shop.js';
    export const options = { vus: 4, iterations: 40, thresholds: { http_reqs: ['count==40'], checks: ['rate==1'] } };
    const { path } = JSON.parse(open('./data.json'));
    export default () => shop(http.get(__ENV.CART + path));
  data.json: '{ "path": "/healthz" }'
  shop.js: |
    import { check } from 'loadr';
    export const shop = (response) => check(response, { fine: (r) => r.status === 200 });
  fails.yaml: |
    scenarios:
      s: { executor: shared-iterations, vus: 1, iterations: 2, flow: [ { request: { url: "http://cart:8080/api/runs/none" } } ] }
    thresholds: { http_req_failed: [ "rate<0.1" ], "http_reqs{status:404}": [ "count==2" ] }
YAML
kubectl rollout status deployment/coredns -n kube-system --timeout=60s >/dev/null
kubectl rollout status deployment/cart --timeout=120s >/dev/null
kubectl rollout status deployment/loadr-operator -n loadr --timeout=60s >/dev/null

step "three load tests"
kubectl apply -f - >/dev/null <<'YAML'
apiVersion: loadr.io/v1alpha1
kind: LoadTest
metadata: { name: agents }
spec:
  test: { configMap: tests, file: agents.js }
  agents: 2
  env: [{ name: CART, value: "http://cart:8080" }]
---
apiVersion: loadr.io/v1alpha1
kind: LoadTest
metadata: { name: fails }
spec: { test: { configMap: tests, file: fails.yaml } }
YAML
ends() { # NAME PHASE
  for _ in $(seq 90); do
    phase=$(kubectl get loadtest "$1" -o 'jsonpath={.status.phase}')
    case $phase in Passed | Failed | Error) break ;; esac
    sleep 1
  done
  step "$1: $phase"
  [ "$phase" = "$2" ] || { kubectl get loadtest "$1" -o yaml; exit 1; }
}
ends fails Failed
kubectl get loadtest fails -o 'jsonpath={.status.message}' | grep 'http_req'
ends agents Passed
[ "$(kubectl get jobs -o name | grep -c agents-loadr-agents)" = 0 ]

kubectl apply -f - >/dev/null <<'YAML'
apiVersion: loadr.io/v1alpha1
kind: LoadTest
metadata: { name: chaos }
spec:
  test: { configMap: tests, file: chaos.js }
  args: [--allow-chaos, --chaos-image=loadr:test]
  serviceAccountName: chaos
YAML
ends chaos Passed
kubectl logs job/chaos-loadr | grep 'chaos:'

as_before() {
  [ "$(kubectl get service cart -o 'jsonpath={.spec.selector}{.metadata.annotations.loadr\.io/selector}')" = '{"app":"cart"}' ]
  [ -z "$(kubectl get pods,services -l loadr.io/fault -o name)" ]
}
as_before

step "from outside, until Ctrl-C"
faults=(chaos service cart --for 5m --drop-rate 1 --image loadr:test)
setsid loadr "${faults[@]}" 2> "$dir/log" & pid=$!
until grep -q 'has faults now' "$dir/log"; do sleep 0.2; kill -0 $pid || { cat "$dir/log"; exit 1; }; done
kill -INT $pid; wait $pid
cat "$dir/log"
as_before

step "killed, and cleaned"
setsid loadr "${faults[@]}" 2> "$dir/log" & pid=$!
until grep -q 'has faults now' "$dir/log"; do sleep 0.2; kill -0 $pid || { cat "$dir/log"; exit 1; }; done
kill -9 $pid; wait $pid || true
if as_before; then echo "there were no faults"; exit 1; fi
loadr chaos clean
as_before
loadr chaos kill-pods -l app=cart --grace-period 0s
step "all is well"
