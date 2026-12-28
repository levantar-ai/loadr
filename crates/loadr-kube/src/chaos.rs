//! Faults on the server's side: a proxy in front of a service for a while, and pods that
//! are killed.
//!
//! The proxy gets the service's traffic because the service's selector is changed to it.
//! That needs no privileges in the cluster, nothing in the pods under test, and is undone
//! by putting the selector back. Until then it is kept in an annotation of the service.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use loadr_config::{ChaosStep, KillPods, ServerFaults};
use rand::seq::SliceRandom as _;
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use crate::client::{failed, valid};
use crate::{Error, Kube};

const LABEL: &str = "loadr.io/fault";
const SELECTOR: &str = "loadr.io/selector";
/// How long the proxy may take to start, which includes pulling its image.
const START: Duration = Duration::from_secs(120);
/// How long faults go on at most when nobody is left to end them.
const MARGIN: Duration = Duration::from_secs(60);

/// The image of this version.
pub fn default_image() -> String {
    format!("ghcr.io/levantar-ai/loadr:{}", env!("CARGO_PKG_VERSION"))
}

struct Names {
    services: String,
    service: String,
    origin: String,
    pods: String,
    pod: String,
}

fn names(namespace: &str, service: &str) -> Result<Names, Error> {
    let (namespace, service) = (valid(namespace)?, valid(service)?);
    let services = format!("/api/v1/namespaces/{namespace}/services");
    let pods = format!("/api/v1/namespaces/{namespace}/pods");
    // Names of services have 63 characters at most.
    let short: String = service.chars().take(48).collect();
    Ok(Names {
        service: format!("{services}/{service}"),
        origin: format!("{services}/{short}-loadr-origin"),
        pod: format!("{pods}/{short}-loadr-fault"),
        services,
        pods,
    })
}

fn last(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or_default()
}

/// The selector of a service that faults can be put in front of.
async fn selector_of(kube: &Kube, names: &Names) -> Result<(Value, Map<String, Value>), Error> {
    let service = kube.get(&names.service).await?;
    let name = last(&names.service);
    if service["metadata"]["annotations"][SELECTOR].is_string() {
        return Err(failed(format!(
            "the service {name} already has faults; `loadr chaos clean` removes them"
        )));
    }
    let selector = service["spec"]["selector"].as_object();
    let selector = selector.filter(|selector| !selector.is_empty()).cloned();
    let selector =
        selector.ok_or_else(|| failed(format!("the service {name} does not select any pods")))?;
    let ports = service["spec"]["ports"].as_array();
    if ports.is_some_and(|ports| ports.iter().any(|port| port["protocol"] == "UDP")) {
        return Err(failed(format!(
            "the service {name} has UDP ports, which would be cut off"
        )));
    }
    Ok((service, selector))
}

/// Put faults in front of a service, which last until [`revert`].
pub async fn inject(
    kube: &Kube,
    namespace: &str,
    service: &str,
    faults: &ServerFaults,
    lasts: Duration,
    image: &str,
) -> Result<(), Error> {
    let names = names(namespace, service)?;
    let (found, selector) = selector_of(kube, &names).await?;
    // The pods stay reachable for the proxy under another name.
    let origin = json!({
        "apiVersion": "v1", "kind": "Service",
        "metadata": { "name": last(&names.origin), "labels": labels(&names) },
        "spec": { "selector": selector, "ports": ports_of(&found) },
    });
    let origin = kube.create(&names.services, &origin).await;
    let origin = origin.map_err(|e| match e.is_status(409) {
        true => failed(format!(
            "something is left of earlier faults in {service}; `loadr chaos clean` removes it"
        )),
        false => e,
    })?;
    let to = (&found, &origin, &selector);
    let result = switch(kube, &names, to, faults, lasts, image).await;
    if result.is_err() {
        let _ = remove(kube, &names).await;
    }
    result
}

fn labels(names: &Names) -> Value {
    json!({ LABEL: last(&names.service), "app.kubernetes.io/managed-by": "loadr" })
}

fn ports_of(service: &Value) -> Vec<Value> {
    let mut ports = service["spec"]["ports"].as_array().cloned();
    for port in ports.iter_mut().flatten() {
        if let Some(port) = port.as_object_mut() {
            // Belongs to one service only.
            port.remove("nodePort");
        }
    }
    ports.unwrap_or_default()
}

async fn switch(
    kube: &Kube,
    names: &Names,
    (service, origin, selector): (&Value, &Value, &Map<String, Value>),
    faults: &ServerFaults,
    lasts: Duration,
    image: &str,
) -> Result<(), Error> {
    let name = last(&names.service);
    let ports = ports_of(service);
    let address = origin["spec"]["clusterIP"].as_str().unwrap_or_default();
    let address = match address.contains(':') {
        true => format!("[{address}]"),
        false => address.to_string(),
    };

    // The service sends to ports by number or name; the proxy has the same ones.
    let mut own_ports = Vec::new();
    let mut args = vec!["chaos".to_string(), "proxy".to_string()];
    let mut low = false;
    for (i, port) in ports.iter().enumerate() {
        let target = port.get("targetPort").unwrap_or(&port["port"]);
        let own = match target.as_u64() {
            Some(number) => json!({ "containerPort": number }),
            None => json!({ "containerPort": 20_000 + i, "name": target }),
        };
        if own_ports.contains(&own) {
            continue;
        }
        low |= own["containerPort"].as_u64() < Some(1024);
        args.push(format!(
            "--route=0.0.0.0:{}={address}:{}",
            own["containerPort"], port["port"]
        ));
        own_ports.push(own);
    }
    args.extend(crate::proxy::arguments(faults));
    args.push(format!("--for={}s", (lasts + MARGIN).as_secs()));
    let first = own_ports.first().map(|port| port["containerPort"].clone());
    let mut security = json!({
        "runAsNonRoot": true, "runAsUser": 65532,
        "seccompProfile": { "type": "RuntimeDefault" },
    });
    if low {
        let allow = json!({ "name": "net.ipv4.ip_unprivileged_port_start", "value": "0" });
        security["sysctls"] = json!([allow]);
    }
    let pod = json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": { "name": last(&names.pod), "labels": labels(names) },
        "spec": {
            "automountServiceAccountToken": false,
            "terminationGracePeriodSeconds": 5,
            "securityContext": security,
            "containers": [{
                "name": "proxy",
                "image": image,
                "args": args,
                "ports": own_ports,
                "readinessProbe": { "tcpSocket": { "port": first }, "periodSeconds": 1 },
                "resources": { "requests": { "cpu": "50m", "memory": "64Mi" } },
                "securityContext": {
                    "allowPrivilegeEscalation": false,
                    "readOnlyRootFilesystem": true,
                    "capabilities": { "drop": ["ALL"] },
                },
            }],
        },
    });
    kube.create(&names.pods, &pod).await?;
    wait_until_ready(kube, &names.pod).await?;

    let mut change: Map<String, Value> = selector
        .keys()
        .map(|key| (key.clone(), Value::Null))
        .collect();
    change.insert(LABEL.to_string(), json!(name));
    let change = json!({
        "metadata": {
            // Refused if someone has changed the service since it was read.
            "resourceVersion": service["metadata"]["resourceVersion"],
            "annotations": { SELECTOR: Value::Object(selector.clone()).to_string() },
        },
        "spec": { "selector": change },
    });
    kube.merge(&names.service, &change).await.map(|_| ())
}

async fn wait_until_ready(kube: &Kube, pod: &str) -> Result<(), Error> {
    let started = tokio::time::Instant::now();
    loop {
        let found = kube.get(pod).await?;
        let conditions = found["status"]["conditions"].as_array();
        let ready = |it: &Value| it["type"] == "Ready" && it["status"] == "True";
        if conditions.is_some_and(|all| all.iter().any(ready)) {
            return Ok(());
        }
        let waiting = &found["status"]["containerStatuses"][0]["state"]["waiting"];
        let why = waiting["reason"]
            .as_str()
            .unwrap_or("it is not scheduled yet");
        let hopeless = [
            "ErrImagePull",
            "ImagePullBackOff",
            "CrashLoopBackOff",
            "InvalidImageName",
        ];
        if started.elapsed() > START || hopeless.contains(&why) {
            let more = waiting["message"].as_str().unwrap_or_default();
            return Err(failed(format!(
                "the pod {} does not start: {why} {more}",
                last(pod)
            )));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Give a service its own selector back and remove the proxy. Returns what the proxy
/// says that it did.
pub async fn revert(kube: &Kube, namespace: &str, service: &str) -> Result<String, Error> {
    let names = names(namespace, service)?;
    let found = kube.get(&names.service).await?;
    if let Some(selector) = found["metadata"]["annotations"][SELECTOR].as_str() {
        let selector: Value = serde_json::from_str(selector)
            .map_err(|e| failed(format!("the annotation {SELECTOR} of {service}: {e}")))?;
        let mut change = json!({ LABEL: Value::Null });
        for (key, value) in selector.as_object().into_iter().flatten() {
            change[key] = value.clone();
        }
        let change = json!({
            "metadata": { "annotations": { SELECTOR: Value::Null } },
            "spec": { "selector": change },
        });
        kube.merge(&names.service, &change).await?;
    }
    remove(kube, &names).await
}

async fn remove(kube: &Kube, names: &Names) -> Result<String, Error> {
    // The proxy says it when it is told to stop, and goes on for a moment: nodes take
    // some time to hear about the change.
    kube.delete(&names.pod, Some(5)).await?;
    let mut said = String::new();
    for _ in 0..60 {
        match kube.get(&format!("{}/log?tailLines=1", names.pod)).await {
            Ok(Value::String(line)) if line.contains(" of ") => said = line.trim().to_string(),
            _ => {}
        }
        if kube.find(&names.pod).await?.is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    kube.delete(&names.origin, None).await?;
    Ok(said)
}

/// Undo what is left of faults in a namespace. Returns the services.
pub async fn clean(kube: &Kube, namespace: &str) -> Result<Vec<String>, Error> {
    let services = format!("/api/v1/namespaces/{}/services", valid(namespace)?);
    let mut cleaned = Vec::new();
    for service in kube.list(&services).await? {
        let meta = &service["metadata"];
        let changed = meta["annotations"][SELECTOR].is_string();
        // A run that was killed at the wrong moment leaves only the copy.
        let copied = meta["labels"][LABEL].as_str();
        let name = if changed {
            meta["name"].as_str()
        } else {
            copied
        };
        if let Some(name) = name.filter(|name| !cleaned.iter().any(|done| done == name)) {
            cleaned.push(name.to_string());
        }
    }
    for name in &cleaned {
        revert(kube, namespace, name).await?;
    }
    Ok(cleaned)
}

async fn victims(kube: &Kube, namespace: &str, kill: &KillPods) -> Result<Vec<String>, Error> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("labelSelector", &kill.selector)
        .append_pair("fieldSelector", "status.phase=Running")
        .finish();
    let pods = format!("/api/v1/namespaces/{}/pods?{query}", valid(namespace)?);
    let pods = kube.list(&pods).await?;
    let mut names: Vec<String> = pods
        .iter()
        .map(|pod| &pod["metadata"])
        .filter(|meta| meta["deletionTimestamp"].is_null())
        .filter_map(|meta| meta["name"].as_str().map(str::to_string))
        .collect();
    if names.is_empty() {
        return Err(failed(format!(
            "no pod runs in {namespace} with {}",
            kill.selector
        )));
    }
    names.shuffle(&mut rand::rng());
    let count = match kill.percent {
        Some(percent) => (names.len() as f64 * percent / 100.0).ceil() as usize,
        None => kill.count.unwrap_or(1) as usize,
    };
    names.truncate(count);
    Ok(names)
}

/// Kill some of the pods with a label. Returns their names.
pub async fn kill_pods(
    kube: &Kube,
    namespace: &str,
    kill: &KillPods,
) -> Result<Vec<String>, Error> {
    let names = victims(kube, namespace, kill).await?;
    for name in &names {
        let pod = format!("/api/v1/namespaces/{namespace}/pods/{}", valid(name)?);
        let grace = kill
            .grace_period
            .map(|grace| grace.as_duration().as_secs_f64().ceil() as u64);
        kube.delete(&pod, grace).await?;
    }
    Ok(names)
}

/// The `chaos:` of a test, while it runs.
pub struct Chaos {
    stop: CancellationToken,
    steps: tokio::task::JoinSet<Result<(), Error>>,
}

impl Chaos {
    /// Look whether all of it can be done, before there is any load.
    pub async fn check(kube: &Kube, steps: &[ChaosStep]) -> Result<(), Error> {
        for step in steps {
            let namespace = step.namespace.as_deref().unwrap_or(&kube.namespace);
            if let Some(service) = &step.service {
                selector_of(kube, &names(namespace, service)?).await?;
            }
            if let Some(kill) = &step.kill_pods {
                victims(kube, namespace, kill).await?;
            }
        }
        Ok(())
    }

    /// Time starts when `begun` ends. `image` is that of the proxy. `say` gets a line for everything that happens.
    pub fn start(
        kube: Arc<Kube>,
        steps: Vec<ChaosStep>,
        image: &str,
        begun: impl Future<Output = ()> + Send + 'static,
        say: impl Fn(String) + Clone + Send + Sync + 'static,
    ) -> Self {
        let stop = CancellationToken::new();
        let start = CancellationToken::new();
        let mut tasks = tokio::task::JoinSet::new();
        for step in steps {
            let (kube, stop, say) = (kube.clone(), stop.clone(), say.clone());
            let (start, image) = (start.clone(), image.to_string());
            tasks.spawn(async move {
                let wait = async {
                    start.cancelled().await;
                    let at = step.at.map_or(Duration::ZERO, |at| at.as_duration());
                    tokio::time::sleep(at).await;
                };
                tokio::select! {
                    () = stop.cancelled() => {
                        let what = step.service.as_deref().unwrap_or("the pods");
                        say(format!("nothing happened to {what}: the test was over before"));
                        return Ok(());
                    }
                    () = wait => {}
                }
                run(&kube, &step, &image, &stop, &say).await
            });
        }
        let stopped = stop.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = stopped.cancelled() => {}
                () = begun => start.cancel(),
            }
        });
        Chaos { stop, steps: tasks }
    }

    /// Wait until all is done, or until `end`. Returns what went wrong.
    pub async fn finish_after(self, end: impl Future) -> Vec<Error> {
        let stop = self.stop.clone();
        let done = self.join();
        tokio::pin!(done);
        tokio::select! {
            problems = &mut done => return problems,
            _ = end => stop.cancel(),
        }
        done.await
    }

    /// End what still goes on, and undo it. Returns what went wrong, all along.
    pub async fn finish(self) -> Vec<Error> {
        self.stop.cancel();
        self.join().await
    }

    async fn join(mut self) -> Vec<Error> {
        let mut problems = Vec::new();
        while let Some(done) = self.steps.join_next().await {
            match done {
                Ok(Ok(())) => {}
                Ok(Err(e)) => problems.push(e),
                Err(e) => problems.push(failed(e.to_string())),
            }
        }
        problems
    }
}

async fn run(
    kube: &Kube,
    step: &ChaosStep,
    image: &str,
    stop: &CancellationToken,
    say: &impl Fn(String),
) -> Result<(), Error> {
    let namespace = step.namespace.as_deref().unwrap_or(&kube.namespace);
    if let Some(kill) = &step.kill_pods {
        let killed = kill_pods(kube, namespace, kill).await?;
        say(format!("killed {}", killed.join(", ")));
    }
    if let Some(service) = &step.service {
        let lasts = step
            .lasts
            .map_or(Duration::ZERO, |lasts| lasts.as_duration());
        let faults = step.faults.clone().unwrap_or_default();
        inject(kube, namespace, service, &faults, lasts, image).await?;
        let faults = crate::proxy::arguments(&faults).join(" ").replace("--", "");
        say(format!("{service} has faults now: {faults}"));
        tokio::select! {
            () = stop.cancelled() => {}
            () = tokio::time::sleep(lasts) => {}
        }
        let said = revert(kube, namespace, service).await?;
        say(format!("{service} is as it was. {said}"));
    }
    Ok(())
}
