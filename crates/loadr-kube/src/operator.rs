//! Runs the tests that `LoadTest` resources describe, each one once.
//!
//! A test is a job with one pod. With several agents that pod has the controller too, and
//! the agents are a second job. Everything belongs to the resource, so Kubernetes removes
//! it along with that.

use std::time::Duration;

use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use crate::client::{failed, valid};
use crate::{Error, Kube};

const API: &str = "/apis/loadr.io/v1alpha1";
/// Fields of a test that are fields of its pods.
const OF_PODS: [&str; 4] = [
    "serviceAccountName",
    "imagePullSecrets",
    "nodeSelector",
    "tolerations",
];

/// Where to look for tests, and how to run them.
pub struct Operator {
    /// Only there, or everywhere.
    pub namespace: Option<String>,
    /// For tests that do not name one.
    pub image: String,
    pub every: Duration,
}

impl Operator {
    // shortcut: asks for the list again and again, which is fine for hundreds of tests.
    // With thousands, watch it instead.
    pub async fn run(&self, kube: &Kube, stop: CancellationToken) {
        loop {
            if let Err(e) = self.look(kube).await {
                tracing::warn!("{e}");
            }
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(self.every) => {}
            }
        }
    }

    /// Bring every test one step further.
    pub async fn look(&self, kube: &Kube) -> Result<(), Error> {
        let path = match &self.namespace {
            Some(namespace) => format!("{API}/namespaces/{}/loadtests", valid(namespace)?),
            None => format!("{API}/loadtests"),
        };
        for test in kube.list(&path).await? {
            let phase = test["status"]["phase"].as_str().unwrap_or_default();
            let gone = !test["metadata"]["deletionTimestamp"].is_null();
            if gone || ["Passed", "Failed", "Error"].contains(&phase) {
                continue;
            }
            let name = test["metadata"]["name"].as_str().unwrap_or_default();
            // One test does not hold up the others.
            if let Err(e) = self.advance(kube, &test).await {
                tracing::warn!("{name}: {e}");
            }
        }
        Ok(())
    }

    async fn advance(&self, kube: &Kube, test: &Value) -> Result<(), Error> {
        let meta = &test["metadata"];
        let namespace = valid(meta["namespace"].as_str().unwrap_or_default())?;
        let name = valid(meta["name"].as_str().unwrap_or_default())?;
        let own = format!("{API}/namespaces/{namespace}/loadtests/{name}/status");
        let jobs = format!("/apis/batch/v1/namespaces/{namespace}/jobs");
        let services = format!("/api/v1/namespaces/{namespace}/services");
        let set = async |status: Value| {
            let differs = |key: &&str| status[key] != test["status"][key];
            if ["phase", "message"].iter().any(differs) {
                kube.merge(&own, &json!({ "status": status })).await?;
            }
            Ok::<_, Error>(())
        };

        let plan = match Plan::new(test, &self.image) {
            Ok(plan) => plan,
            Err(e) => {
                return set(json!({ "phase": "Error", "message": e.to_string() })).await;
            }
        };
        let job = format!("{jobs}/{}", plan.job);
        let Some(found) = kube.find(&job).await? else {
            if ![Value::Null, json!("Pending")].contains(&test["status"]["phase"]) {
                let message = "someone has deleted the job";
                return set(json!({ "phase": "Error", "message": message })).await;
            }
            let start = async {
                if plan.agents > 1 {
                    let policies = format!(
                        "/apis/networking.k8s.io/v1/namespaces/{namespace}/networkpolicies"
                    );
                    kube.ensure(&policies, &plan.only_agents()).await?;
                    kube.ensure(&services, &plan.service()).await?;
                    kube.ensure(&jobs, &plan.agents_job()).await?;
                }
                // The last one: it is the sign that all is there.
                kube.ensure(&jobs, &plan.test_job()).await
            };
            // Such as a quota that is used up. The next look tries again.
            if let Err(e) = start.await {
                set(json!({ "phase": "Pending", "message": e.to_string() })).await?;
                return Err(e);
            }
            tracing::info!("{namespace}/{name} starts with {} agent(s)", plan.agents);
            return set(json!({ "phase": "Starting", "message": Value::Null })).await;
        };

        let pods = format!(
            "/api/v1/namespaces/{namespace}/pods?labelSelector=job-name%3D{}",
            plan.job
        );
        let pods = kube.list(&pods).await?;
        let state = pods.first().and_then(|pod| {
            let all = pod["status"]["containerStatuses"].as_array()?;
            Some(&all.iter().find(|one| one["name"] == "test")?["state"])
        });
        let state = state.unwrap_or(&Value::Null);
        let conditions = found["status"]["conditions"].as_array();
        let is = |kind: &str| {
            let holds = |it: &Value| it["type"] == kind && it["status"] == "True";
            conditions.is_some_and(|all| all.iter().any(holds))
        };
        let over = is("Complete") || is("Failed");
        if !over && state["terminated"].is_null() {
            let waiting = &state["waiting"];
            let usual = ["ContainerCreating", "PodInitializing"];
            let reason = waiting["reason"]
                .as_str()
                .filter(|why| !usual.contains(why));
            let phase = if state["running"].is_object() {
                "Running"
            } else {
                "Starting"
            };
            let mut status = json!({ "phase": phase });
            if let Some(reason) = reason {
                let more = waiting["message"].as_str().unwrap_or_default();
                status["message"] = json!(format!("{reason}: {more}"));
            } else {
                status["message"] = Value::Null;
            }
            return set(status).await;
        }
        let end = &state["terminated"];
        let code = end["exitCode"].as_i64();
        let message = end["message"].as_str().or_else(|| {
            let failed = conditions?.iter().find(|it| it["type"] == "Failed")?;
            failed["message"].as_str()
        });
        // Of a longer log, the end says why.
        let message = message.unwrap_or_default().trim();
        let start = message.len().saturating_sub(1000);
        let start = (start..=message.len()).find(|at| message.is_char_boundary(*at));
        let phase = match code {
            Some(0) => "Passed",
            // The ones for tests that did run and did not pass.
            Some(99 | 108 | 110) => "Failed",
            _ => "Error",
        };
        if plan.agents > 1 {
            kube.delete(&format!("{jobs}/{}", plan.agents_name()), None)
                .await?;
            kube.delete(&format!("{services}/{}", plan.job), None)
                .await?;
        }
        tracing::info!("{namespace}/{name}: {phase}");
        set(json!({
            "phase": phase,
            "exitCode": code,
            "message": &message[start.unwrap_or(0)..],
            "finishedAt": end["finishedAt"],
        }))
        .await
    }
}

/// What one `LoadTest` asks for.
struct Plan {
    job: String,
    agents: u64,
    owner: Value,
    labels: Map<String, Value>,
    file: String,
    config_map: String,
    args: Vec<Value>,
    env: Value,
    resources: Value,
    image: String,
    pod_spec: Map<String, Value>,
}

impl Plan {
    fn new(test: &Value, image: &str) -> Result<Self, Error> {
        let (meta, spec) = (&test["metadata"], &test["spec"]);
        let name = meta["name"].as_str().unwrap_or_default();
        let text = |value: &Value, what: &str| {
            let text = value.as_str().filter(|text| !text.is_empty());
            text.map(str::to_string)
                .ok_or_else(|| failed(format!("spec.{what} is missing")))
        };
        let file = text(&spec["test"]["file"], "test.file")?;
        if file.starts_with('-') || file.contains('/') {
            return Err(failed(
                "spec.test.file is the name of a file in the config map",
            ));
        }
        // Names of jobs go into labels, which have 63 characters at most.
        if name.len() > 44 {
            return Err(failed("metadata.name has more than 44 characters"));
        }
        let job = format!("{name}-loadr");
        let labels = json!({
            "app.kubernetes.io/managed-by": "loadr",
            "loadr.io/loadtest": name,
        });
        Ok(Plan {
            job,
            agents: spec["agents"].as_u64().unwrap_or(1),
            owner: json!([{
                "apiVersion": "loadr.io/v1alpha1", "kind": "LoadTest",
                "name": name, "uid": meta["uid"], "controller": true,
            }]),
            labels: labels.as_object().cloned().unwrap_or_default(),
            file,
            config_map: text(&spec["test"]["configMap"], "test.configMap")?,
            args: spec["args"].as_array().cloned().unwrap_or_default(),
            env: spec["env"].as_array().map_or(json!([]), |env| json!(env)),
            resources: spec.get("resources").cloned().unwrap_or(json!({})),
            image: spec["image"].as_str().unwrap_or(image).to_string(),
            pod_spec: spec
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(key, _)| OF_PODS.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        })
    }

    fn agents_name(&self) -> String {
        format!("{}-agents", self.job)
    }

    fn meta(&self, name: &str) -> Value {
        json!({ "name": name, "labels": self.labels, "ownerReferences": self.owner })
    }

    fn service(&self) -> Value {
        json!({
            "apiVersion": "v1", "kind": "Service",
            "metadata": self.meta(&self.job),
            "spec": {
                // For the agents only: a name for the pod with the controller.
                "clusterIP": "None",
                "publishNotReadyAddresses": true,
                "selector": { "job-name": self.job },
                "ports": [{ "name": "grpc", "port": 7625 }],
            },
        })
    }

    /// The controller asks nobody who they are, and hands out the test.
    fn only_agents(&self) -> Value {
        json!({
            "apiVersion": "networking.k8s.io/v1", "kind": "NetworkPolicy",
            "metadata": self.meta(&self.job),
            "spec": {
                "podSelector": { "matchLabels": { "job-name": self.job } },
                "policyTypes": ["Ingress"],
                "ingress": [{
                    "from": [{
                        "podSelector": { "matchLabels": { "job-name": self.agents_name() } },
                    }],
                    "ports": [{ "port": 7625 }],
                }],
            },
        })
    }

    fn container(&self, name: &str, args: Vec<Value>) -> Value {
        json!({
            "name": name,
            "image": self.image,
            "args": args,
            "env": self.env,
            "resources": self.resources,
            "terminationMessagePolicy": "FallbackToLogsOnError",
            "securityContext": {
                "allowPrivilegeEscalation": false,
                "readOnlyRootFilesystem": true,
                "capabilities": { "drop": ["ALL"] },
            },
            "volumeMounts": [
                { "name": "test", "mountPath": "/test", "readOnly": true },
                { "name": "work", "mountPath": "/tmp" },
            ],
        })
    }

    fn job(&self, name: &str, pods: u64, spec: Value) -> Value {
        let mut pod = json!({
            "restartPolicy": "Never",
            "securityContext": {
                "runAsNonRoot": true, "runAsUser": 65532,
                "seccompProfile": { "type": "RuntimeDefault" },
            },
            // A test that uses the API brings its own account.
            "automountServiceAccountToken": self.pod_spec.contains_key("serviceAccountName"),
            "volumes": [
                { "name": "test", "configMap": { "name": self.config_map } },
                { "name": "work", "emptyDir": {} },
            ],
        });
        for (key, value) in spec.as_object().into_iter().flatten().chain(&self.pod_spec) {
            pod[key] = value.clone();
        }
        json!({
            "apiVersion": "batch/v1", "kind": "Job",
            "metadata": self.meta(name),
            "spec": {
                "parallelism": pods, "completions": pods,
                // A test that fails has failed: running it again would hide that.
                "backoffLimit": 0,
                "template": { "metadata": { "labels": self.labels }, "spec": pod },
            },
        })
    }

    fn test_job(&self) -> Value {
        let mut args = vec![json!("run"), json!("--no-color")];
        args.extend(self.args.iter().cloned());
        let mut more = json!({});
        if self.agents > 1 {
            args.push(json!("--controller=127.0.0.1:6464"));
            args.push(json!(format!("--wait-agents={}", self.agents)));
            let bind = [
                json!("controller"),
                json!("--bind=0.0.0.0:7625"),
                json!("--storage-dir=/tmp/controller"),
            ];
            let mut controller = self.container("controller", bind.to_vec());
            // Kubernetes stops it when the test is over.
            controller["restartPolicy"] = json!("Always");
            controller["startupProbe"] =
                json!({ "tcpSocket": { "port": 7625 }, "periodSeconds": 1 });
            more["initContainers"] = json!([controller]);
        }
        args.push(json!(format!("/test/{}", self.file)));
        more["containers"] = json!([self.container("test", args)]);
        self.job(&self.job, 1, more)
    }

    fn agents_job(&self) -> Value {
        let args = vec![
            json!("agent"),
            json!(format!("--join={}:7625", self.job)),
            json!("--name=$(POD_NAME)"),
        ];
        let mut agent = self.container("agent", args);
        if let Some(env) = agent["env"].as_array_mut() {
            let field = json!({ "fieldRef": { "fieldPath": "metadata.name" } });
            env.push(json!({ "name": "POD_NAME", "valueFrom": field }));
        }
        let apart = json!([{
            "maxSkew": 1,
            "topologyKey": "kubernetes.io/hostname",
            "whenUnsatisfiable": "ScheduleAnyway",
            "labelSelector": { "matchLabels": { "job-name": self.agents_name() } },
        }]);
        let spec = json!({ "containers": [agent], "topologySpreadConstraints": apart });
        self.job(&self.agents_name(), self.agents, spec)
    }
}
