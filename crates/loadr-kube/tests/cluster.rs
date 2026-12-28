//! Faults and the operator against a Kubernetes API that is a map in memory. Real
//! clusters are for `.github/workflows/ci.yml`.

use std::collections::btree_map::{BTreeMap, Entry};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use hyper::{Method, Request, Response};
use loadr_config::{ChaosStep, Dur, KillPods, ServerFaults};
use loadr_kube::chaos::{self, Chaos};
use loadr_kube::operator::Operator;
use loadr_kube::Kube;
use serde_json::{json, Value};

const PODS: &str = "/api/v1/namespaces/shop/pods";
const SERVICES: &str = "/api/v1/namespaces/shop/services";
const JOBS: &str = "/apis/batch/v1/namespaces/shop/jobs";
const TESTS: &str = "/apis/loadr.io/v1alpha1/namespaces/shop/loadtests";

/// Objects by their path, and what was changed, in order.
#[derive(Default)]
struct Cluster {
    objects: Mutex<BTreeMap<String, Value>>,
    changes: Mutex<Vec<String>>,
    /// Why pods do not start.
    stuck: Mutex<Option<&'static str>>,
}

fn merge(target: &mut Value, change: &Value) {
    let Value::Object(fields) = change else {
        *target = change.clone();
        return;
    };
    if !target.is_object() {
        *target = json!({});
    }
    for (key, value) in fields {
        if value.is_null() {
            target.as_object_mut().expect("an object").remove(key);
        } else {
            merge(&mut target[key], value);
        }
    }
}

impl Cluster {
    async fn start() -> (Arc<Self>, Kube) {
        let cluster = Arc::new(Cluster::default());
        let server = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = server.local_addr().expect("address");
        let own = cluster.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = server.accept().await {
                let own = own.clone();
                let service = hyper::service::service_fn(move |request| {
                    let own = own.clone();
                    async move { Ok::<_, Infallible>(own.answer(request).await) }
                });
                let io = hyper_util::rt::TokioIo::new(tcp);
                tokio::spawn(
                    hyper::server::conn::http1::Builder::new().serve_connection(io, service),
                );
            }
        });
        let kube = Kube::at(&format!("http://{address}")).expect("an address");
        (cluster, kube)
    }

    async fn answer(&self, request: Request<Incoming>) -> Response<Full<Bytes>> {
        let (parts, body) = request.into_parts();
        let body = body.collect().await.expect("a body").to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let path = parts.uri.path().trim_end_matches("/status").to_string();
        let query = parts.uri.query().unwrap_or_default();
        if parts.method != Method::GET {
            let change = format!("{} {}", parts.method, parts.uri.path());
            self.changes.lock().expect("lock").push(change);
        }
        let mut objects = self.objects.lock().expect("lock");
        let (status, answer) = match parts.method {
            Method::GET if path.ends_with("/log") => (200, json!("disturbed 3 of 9 requests")),
            Method::GET if objects.contains_key(&path) => (200, objects[&path].clone()),
            Method::GET
                if ["pods", "services", "jobs", "loadtests"]
                    .iter()
                    .any(|k| path.ends_with(k)) =>
            {
                let label = url::form_urlencoded::parse(query.as_bytes())
                    .find(|(name, _)| name == "labelSelector")
                    .map(|(_, label)| label.into_owned());
                let fits = |object: &Value| {
                    let Some((key, value)) = label.as_deref().and_then(|it| it.split_once('='))
                    else {
                        return true;
                    };
                    object["metadata"]["labels"][key] == value
                };
                let within = format!("{path}/");
                let items = objects
                    .iter()
                    .filter(|(at, object)| at.starts_with(&within) && fits(object));
                (
                    200,
                    json!({ "items": items.map(|(_, object)| object).collect::<Vec<_>>() }),
                )
            }
            Method::POST => {
                let name = body["metadata"]["name"].as_str().expect("a name");
                let at = format!("{path}/{name}");
                if let Entry::Vacant(place) = objects.entry(at.clone()) {
                    let mut object = body.clone();
                    object["metadata"]["resourceVersion"] = json!("1");
                    if at.starts_with(SERVICES) {
                        object["spec"]["clusterIP"] = json!("10.0.0.9");
                    }
                    if at.starts_with(PODS) {
                        object["status"] = match *self.stuck.lock().expect("lock") {
                            None => {
                                json!({ "conditions": [{ "type": "Ready", "status": "True" }] })
                            }
                            Some(why) => json!({ "containerStatuses": [
                                { "state": { "waiting": { "reason": why } } },
                            ] }),
                        };
                    }
                    place.insert(object.clone());
                    (201, object)
                } else {
                    (409, json!({ "message": format!("{name} already exists") }))
                }
            }
            Method::PATCH if objects.contains_key(&path) => {
                let object = objects.get_mut(&path).expect("there");
                let wanted = &body["metadata"]["resourceVersion"];
                if !wanted.is_null() && *wanted != object["metadata"]["resourceVersion"] {
                    (409, json!({ "message": "the object has been modified" }))
                } else {
                    merge(object, &body);
                    (200, object.clone())
                }
            }
            Method::DELETE if objects.remove(&path).is_some() => (200, json!({})),
            _ => (404, json!({ "message": format!("{path} not found") })),
        };
        let text = match answer {
            Value::String(text) => text,
            answer => answer.to_string(),
        };
        let mut response = Response::new(Full::new(Bytes::from(text)));
        *response.status_mut() = hyper::StatusCode::from_u16(status).expect("a status");
        response
    }

    fn put(&self, path: &str, object: Value) {
        self.objects
            .lock()
            .expect("lock")
            .insert(path.to_string(), object);
    }

    fn get(&self, path: &str) -> Value {
        let objects = self.objects.lock().expect("lock");
        objects.get(path).cloned().unwrap_or(Value::Null)
    }

    fn count(&self, below: &str) -> usize {
        let objects = self.objects.lock().expect("lock");
        objects
            .keys()
            .filter(|path| path.starts_with(below))
            .count()
    }

    /// A service `cart` with three pods.
    fn with_cart(&self) -> Value {
        let ports = json!([
            { "name": "http", "port": 80, "targetPort": 8080, "nodePort": 31000, "protocol": "TCP" },
            { "name": "metrics", "port": 90, "targetPort": "metrics", "protocol": "TCP" },
        ]);
        let service = json!({
            "metadata": { "name": "cart", "resourceVersion": "7" },
            "spec": { "selector": { "app": "cart", "tier": "web" }, "ports": ports },
        });
        self.put(&format!("{SERVICES}/cart"), service.clone());
        for i in 0..3 {
            let name = format!("cart-{i}");
            let pod = json!({ "metadata": { "name": name, "labels": { "app": "cart" } } });
            self.put(&format!("{PODS}/{name}"), pod);
        }
        service
    }
}

fn slow() -> ServerFaults {
    ServerFaults {
        delay: Some(Dur::from_millis(200)),
        ..Default::default()
    }
}

const MINUTE: Duration = Duration::from_secs(60);

#[tokio::test]
async fn a_service_gets_faults_and_is_then_as_before() {
    let (cluster, kube) = Cluster::start().await;
    let before = cluster.with_cart();
    let cart = format!("{SERVICES}/cart");
    chaos::inject(&kube, "shop", "cart", &slow(), MINUTE, "img:1")
        .await
        .expect("inject");

    // The service sends to the proxy, and the proxy to the pods.
    let during = cluster.get(&cart);
    assert_eq!(
        during["spec"]["selector"],
        json!({ "loadr.io/fault": "cart" })
    );
    let origin = cluster.get(&format!("{SERVICES}/cart-loadr-origin"));
    assert_eq!(origin["spec"]["selector"], before["spec"]["selector"]);
    assert_eq!(origin["spec"]["ports"][0]["nodePort"], Value::Null);
    let pod = cluster.get(&format!("{PODS}/cart-loadr-fault"));
    assert_eq!(pod["metadata"]["labels"]["loadr.io/fault"], "cart");
    let container = &pod["spec"]["containers"][0];
    assert_eq!(
        container["args"],
        json!([
            "chaos",
            "proxy",
            "--route=0.0.0.0:8080=10.0.0.9:80",
            "--route=0.0.0.0:20001=10.0.0.9:90",
            "--delay=200ms",
            "--for=120s"
        ])
    );
    assert_eq!(
        container["ports"],
        json!([{ "containerPort": 8080 }, { "containerPort": 20001, "name": "metrics" }])
    );

    // Not a second time, which would take the proxy for the service's own pods.
    let twice = chaos::inject(&kube, "shop", "cart", &slow(), MINUTE, "img:1").await;
    assert!(twice
        .expect_err("twice")
        .to_string()
        .contains("loadr chaos clean"));
    assert_eq!(cluster.get(&cart), during);

    let said = chaos::revert(&kube, "shop", "cart").await.expect("revert");
    assert_eq!(said, "disturbed 3 of 9 requests");
    let mut after = cluster.get(&cart);
    assert_eq!(after["metadata"]["annotations"], json!({}));
    after["metadata"]
        .as_object_mut()
        .expect("metadata")
        .remove("annotations");
    assert_eq!(after, before);
    assert_eq!((cluster.count(SERVICES), cluster.count(PODS)), (1, 3));
}

#[tokio::test]
async fn nothing_is_left_when_the_proxy_does_not_start() {
    let (cluster, kube) = Cluster::start().await;
    let before = cluster.with_cart();
    *cluster.stuck.lock().expect("lock") = Some("ErrImagePull");
    let failed = chaos::inject(&kube, "shop", "cart", &slow(), MINUTE, "nope").await;
    let failed = failed.expect_err("no image").to_string();
    assert!(failed.contains("ErrImagePull"), "{failed}");
    assert_eq!(cluster.get(&format!("{SERVICES}/cart")), before);
    assert_eq!((cluster.count(SERVICES), cluster.count(PODS)), (1, 3));
}

#[tokio::test]
async fn services_that_would_break_are_left_alone() {
    let (cluster, kube) = Cluster::start().await;
    cluster.put(
        &format!("{SERVICES}/outside"),
        json!({ "metadata": { "name": "outside" } }),
    );
    let dns = json!({ "metadata": { "name": "dns" }, "spec": {
        "selector": { "app": "dns" }, "ports": [{ "port": 53, "protocol": "UDP" }] } });
    cluster.put(&format!("{SERVICES}/dns"), dns);
    for (name, why) in [
        ("outside", "select"),
        ("dns", "UDP"),
        ("gone", "not found"),
        ("../x", "not a name"),
    ] {
        let failed = chaos::inject(&kube, "shop", name, &slow(), MINUTE, "i").await;
        let failed = failed.expect_err(name).to_string();
        assert!(failed.contains(why), "{name}: {failed}");
    }
    assert!(cluster.changes.lock().expect("lock").is_empty());
}

#[tokio::test]
async fn clean_undoes_what_was_killed_halfway() {
    let (cluster, kube) = Cluster::start().await;
    let before = cluster.with_cart();
    chaos::inject(&kube, "shop", "cart", &slow(), MINUTE, "i")
        .await
        .expect("inject");
    // Before the service was changed, another one has only its copy.
    let copy = json!({ "metadata": { "name": "web-loadr-origin", "labels": { "loadr.io/fault": "web" } } });
    cluster.put(&format!("{SERVICES}/web-loadr-origin"), copy);
    cluster.put(
        &format!("{SERVICES}/web"),
        json!({ "metadata": { "name": "web" } }),
    );

    let cleaned = chaos::clean(&kube, "shop").await.expect("clean");
    assert_eq!(cleaned, ["cart", "web"]);
    let cart = cluster.get(&format!("{SERVICES}/cart"));
    assert_eq!(cart["spec"], before["spec"]);
    assert_eq!((cluster.count(SERVICES), cluster.count(PODS)), (2, 3));
    assert!(chaos::clean(&kube, "shop").await.expect("clean").is_empty());
}

#[tokio::test]
async fn kills_as_many_pods_as_asked() {
    let (cluster, kube) = Cluster::start().await;
    cluster.with_cart();
    cluster.put(
        &format!("{PODS}/other"),
        json!({ "metadata": { "name": "other", "labels": {} } }),
    );
    let kill = |count, percent| KillPods {
        selector: "app=cart".to_string(),
        count,
        percent,
        grace_period: None,
    };
    let killed = chaos::kill_pods(&kube, "shop", &kill(None, Some(34.0)))
        .await
        .expect("kill");
    assert_eq!((killed.len(), cluster.count(PODS)), (2, 2));
    chaos::kill_pods(&kube, "shop", &kill(Some(5), None))
        .await
        .expect("kill");
    assert!(!cluster.get(&format!("{PODS}/other")).is_null());
    let none = chaos::kill_pods(&kube, "shop", &kill(None, None)).await;
    assert!(none.expect_err("none").to_string().contains("app=cart"));
}

#[tokio::test]
async fn the_chaos_of_a_test_keeps_its_times_and_ends_with_it() {
    let (cluster, kube) = Cluster::start().await;
    let before = cluster.with_cart();
    let kube = Arc::new(kube);
    let service = |at: u64, lasts: u64| ChaosStep {
        at: Some(Dur::from_millis(at)),
        lasts: Some(Dur::from_millis(lasts)),
        service: Some("cart".to_string()),
        faults: Some(slow()),
        namespace: Some("shop".to_string()),
        ..Default::default()
    };
    let steps = vec![service(0, 300), service(100_000, 1)];
    Chaos::check(&kube, &steps).await.expect("fine");
    let said = Arc::new(Mutex::new(Vec::new()));
    let say = {
        let said = said.clone();
        move |line: String| said.lock().expect("lock").push(line)
    };
    let selector = || cluster.get(&format!("{SERVICES}/cart"))["spec"]["selector"].clone();
    let begun = tokio_util::sync::CancellationToken::new();
    let running = Chaos::start(
        kube.clone(),
        steps,
        "i",
        begun.clone().cancelled_owned(),
        say.clone(),
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        selector(),
        before["spec"]["selector"],
        "not before the test begins"
    );
    begun.cancel();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_ne!(selector(), before["spec"]["selector"]);
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(selector(), before["spec"]["selector"]);
    assert!(running.finish().await.is_empty());
    let lines = std::mem::take(&mut *said.lock().expect("lock"));
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(
        lines[0].contains("cart has faults now: delay=200ms"),
        "{lines:?}"
    );
    assert!(lines[2].contains("nothing happened to cart"), "{lines:?}");

    // A test that ends while there are faults.
    let long = vec![service(0, 100_000)];
    let running = Chaos::start(kube.clone(), long, "i", std::future::ready(()), say.clone());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_ne!(selector(), before["spec"]["selector"]);
    assert!(running.finish().await.is_empty());
    assert_eq!(selector(), before["spec"]["selector"]);

    // Wrong ones are found before there is any load.
    let mut gone = service(0, 1);
    gone.service = Some("gone".to_string());
    assert!(Chaos::check(&kube, &[gone]).await.is_err());
}

fn operator() -> Operator {
    Operator {
        namespace: Some("shop".to_string()),
        image: "loadr:1".to_string(),
        every: Duration::from_secs(1),
    }
}

fn load_test(agents: u64) -> Value {
    json!({
        "metadata": { "name": "peak", "namespace": "shop", "uid": "u-1" },
        "spec": {
            "test": { "configMap": "tests", "file": "peak.js" },
            "agents": agents,
            "args": ["--vus=5"],
            "env": [{ "name": "BASE_URL", "value": "http://cart" }],
            "nodeSelector": { "pool": "load" },
            "hostNetwork": true,
        },
    })
}

impl Cluster {
    fn phase(&self) -> String {
        let status = self.get(&format!("{TESTS}/peak"));
        status["status"]["phase"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    fn pod_says(&self, state: Value) {
        self.put(
            &format!("{PODS}/peak-loadr-x"),
            json!({
                "metadata": { "name": "peak-loadr-x", "labels": { "job-name": "peak-loadr" } },
                "status": { "containerStatuses": [{ "name": "test", "state": state }] },
            }),
        );
    }
}

#[tokio::test]
async fn a_load_test_runs_once() {
    let (cluster, kube) = Cluster::start().await;
    cluster.put(&format!("{TESTS}/peak"), load_test(1));
    let look = async || operator().look(&kube).await.expect("look");
    look().await;
    assert_eq!(cluster.phase(), "Starting");
    let job = cluster.get(&format!("{JOBS}/peak-loadr"));
    assert_eq!(job["metadata"]["ownerReferences"][0]["uid"], "u-1");
    assert_eq!(job["spec"]["backoffLimit"], 0);
    let pod = &job["spec"]["template"]["spec"];
    assert_eq!(pod["nodeSelector"], json!({ "pool": "load" }));
    assert_eq!(
        pod["hostNetwork"],
        Value::Null,
        "only what the definition has"
    );
    assert_eq!(pod["automountServiceAccountToken"], false);
    let container = &pod["containers"][0];
    assert_eq!(
        container["args"],
        json!(["run", "--no-color", "--vus=5", "/test/peak.js"])
    );
    assert_eq!((cluster.count(JOBS), cluster.count(SERVICES)), (1, 0));

    cluster
        .pod_says(json!({ "waiting": { "reason": "ErrImagePull", "message": "no such image" } }));
    look().await;
    assert_eq!(cluster.phase(), "Starting");
    let status = cluster.get(&format!("{TESTS}/peak"))["status"].clone();
    assert_eq!(status["message"], "ErrImagePull: no such image");
    cluster.pod_says(json!({ "running": {} }));
    look().await;
    assert_eq!(cluster.phase(), "Running");
    // Nothing new, nothing to write.
    let changes = cluster.changes.lock().expect("lock").len();
    look().await;
    assert_eq!(cluster.changes.lock().expect("lock").len(), changes);

    let end =
        json!({ "terminated": { "exitCode": 99, "message": "✗ p(95)<300", "finishedAt": "t" } });
    cluster.pod_says(end);
    look().await;
    let status = cluster.get(&format!("{TESTS}/peak"))["status"].clone();
    let wanted =
        json!({ "phase": "Failed", "exitCode": 99, "message": "✗ p(95)<300", "finishedAt": "t" });
    assert_eq!(status, wanted);
    let changes = cluster.changes.lock().expect("lock").len();
    look().await;
    assert_eq!(
        cluster.changes.lock().expect("lock").len(),
        changes,
        "it is over"
    );
}

#[tokio::test]
async fn agents_share_a_load_test() {
    let (cluster, kube) = Cluster::start().await;
    cluster.put(&format!("{TESTS}/peak"), load_test(3));
    operator().look(&kube).await.expect("look");
    let job = cluster.get(&format!("{JOBS}/peak-loadr"));
    let pod = &job["spec"]["template"]["spec"];
    assert_eq!(pod["initContainers"][0]["restartPolicy"], "Always");
    let args = pod["containers"][0]["args"].as_array().expect("args");
    assert!(args.contains(&json!("--wait-agents=3")), "{args:?}");
    let agents = cluster.get(&format!("{JOBS}/peak-loadr-agents"));
    assert_eq!(agents["spec"]["parallelism"], 3);
    let agent = &agents["spec"]["template"]["spec"]["containers"][0];
    assert_eq!(agent["args"][1], "--join=peak-loadr:7625");
    assert_eq!(agent["env"][0]["name"], "BASE_URL");
    let policies = "/apis/networking.k8s.io/v1/namespaces/shop/networkpolicies";
    let policy = cluster.get(&format!("{policies}/peak-loadr"));
    let from = &policy["spec"]["ingress"][0]["from"][0]["podSelector"]["matchLabels"];
    assert_eq!(from["job-name"], "peak-loadr-agents");

    cluster.pod_says(json!({ "terminated": { "exitCode": 0 } }));
    operator().look(&kube).await.expect("look");
    assert_eq!(cluster.phase(), "Passed");
    assert_eq!(
        (cluster.count(JOBS), cluster.count(SERVICES)),
        (1, 0),
        "the agents are gone"
    );
}

#[tokio::test]
async fn load_tests_that_cannot_run_say_why() {
    let (cluster, kube) = Cluster::start().await;
    let mut wrong = load_test(1);
    wrong["spec"]["test"]["file"] = json!("../../etc/passwd");
    cluster.put(&format!("{TESTS}/peak"), wrong);
    operator().look(&kube).await.expect("look");
    assert_eq!(cluster.phase(), "Error");
    assert_eq!(cluster.count(JOBS), 0);

    // Someone deletes the job of a test that runs.
    let mut running = load_test(1);
    running["status"] = json!({ "phase": "Running" });
    cluster.put(&format!("{TESTS}/peak"), running);
    operator().look(&kube).await.expect("look");
    assert_eq!(cluster.phase(), "Error");
    assert_eq!(cluster.count(JOBS), 0, "it does not run twice");
}
