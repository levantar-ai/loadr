//! `loadr chaos`: faults in services on Kubernetes, by hand or as a part of a test.

use std::net::SocketAddr;
use std::sync::Arc;

use clap::{Args, Subcommand};
use loadr_config::{ChaosStep, Dur, KillPods, ServerFaults};
use loadr_kube::chaos::{self, Chaos};
use loadr_kube::proxy::{Proxy, Route};
use loadr_kube::Kube;
use tokio_util::sync::CancellationToken;

use super::run::asked_to_stop;
use crate::color::Colorize as _;

#[derive(Subcommand)]
pub enum ChaosCommand {
    /// Delay, fail or drop requests to a service on Kubernetes for a while
    Service(ServiceArgs),
    /// Kill some pods on Kubernetes
    KillPods(KillArgs),
    /// Undo what a `loadr chaos` that was killed has left
    Clean(ClusterArgs),
    /// Delay, fail or drop what goes through this proxy; needs no Kubernetes
    Proxy(ProxyArgs),
}

#[derive(Args)]
pub struct ClusterArgs {
    /// Default: that of the context, or of the pod that loadr runs in
    #[arg(short, long)]
    pub namespace: Option<String>,
    /// Context of the kubeconfig
    #[arg(long)]
    pub context: Option<String>,
}

impl ClusterArgs {
    async fn connect(&self) -> anyhow::Result<(Kube, String)> {
        let kube = Kube::connect(self.context.as_deref()).await?;
        let namespace = self.namespace.clone();
        let namespace = namespace.unwrap_or_else(|| kube.namespace.clone());
        Ok((kube, namespace))
    }
}

#[derive(Args)]
pub struct FaultArgs {
    /// Added to the time of every answer
    #[arg(long, value_parser = Dur::parse)]
    pub delay: Option<Dur>,
    /// The delay is this much more or less, at random
    #[arg(long, value_parser = Dur::parse)]
    pub jitter: Option<Dur>,
    /// Share of requests that get `--status` as their answer, from 0 to 1
    #[arg(long, default_value = "0")]
    pub error_rate: f64,
    /// The status of those errors; gRPC calls get UNAVAILABLE
    #[arg(long, default_value = "503")]
    pub status: u16,
    /// Share of requests whose connection is closed without an answer, from 0 to 1
    #[arg(long, default_value = "0")]
    pub drop_rate: f64,
    /// Only requests whose path starts with this (repeatable)
    #[arg(long, value_name = "PREFIX")]
    pub path: Vec<String>,
}

impl FaultArgs {
    fn faults(self) -> anyhow::Result<ServerFaults> {
        let faults = ServerFaults {
            delay: self.delay,
            jitter: self.jitter,
            error_rate: self.error_rate,
            status: self.status,
            drop_rate: self.drop_rate,
            paths: self.path,
        };
        match faults.problem() {
            Some(problem) => anyhow::bail!("{problem}"),
            None => Ok(faults),
        }
    }
}

#[derive(Args)]
pub struct ServiceArgs {
    /// Name of the service
    pub service: String,
    /// How long
    #[arg(long = "for", value_name = "DURATION", value_parser = Dur::parse)]
    pub lasts: Dur,
    #[command(flatten)]
    pub faults: FaultArgs,
    /// Image of the proxy in the cluster (default: loadr's own, in this version)
    #[arg(long, default_value_t = chaos::default_image())]
    pub image: String,
    #[command(flatten)]
    pub cluster: ClusterArgs,
}

#[derive(Args)]
pub struct KillArgs {
    /// Labels of the pods, such as `app=checkout`
    #[arg(short = 'l', long)]
    pub selector: String,
    /// How many of them (default: 1)
    #[arg(long, conflicts_with = "percent")]
    pub count: Option<u32>,
    /// How many of them, in percent; at least one
    #[arg(long)]
    pub percent: Option<f64>,
    /// How long they may take to end: 0s is a crash (default: what the pod says)
    #[arg(long, value_name = "DURATION", value_parser = Dur::parse)]
    pub grace_period: Option<Dur>,
    #[command(flatten)]
    pub cluster: ClusterArgs,
}

#[derive(Args)]
pub struct ProxyArgs {
    /// Where to listen and where it goes: `8080=api.test:80`, `0.0.0.0:5432=db:5432`
    /// (repeatable). Without an address it listens on 127.0.0.1
    #[arg(long, required = true, value_name = "LISTEN=HOST:PORT", value_parser = route)]
    pub route: Vec<(SocketAddr, String)>,
    #[command(flatten)]
    pub faults: FaultArgs,
    /// After this, everything passes unchanged (default: never)
    #[arg(long = "for", value_name = "DURATION", value_parser = Dur::parse)]
    pub lasts: Option<Dur>,
}

fn route(text: &str) -> Result<(SocketAddr, String), String> {
    let (listen, upstream) = text.split_once('=').ok_or("expected LISTEN=HOST:PORT")?;
    let listen = match listen.parse::<u16>() {
        Ok(port) => SocketAddr::from(([127, 0, 0, 1], port)),
        Err(_) => listen
            .parse()
            .map_err(|_| format!("`{listen}` is neither a port nor an address with one"))?,
    };
    let port = upstream.rsplit_once(':').map(|(_, port)| port.parse());
    match port {
        Some(Ok::<u16, _>(_)) => Ok((listen, upstream.to_string())),
        _ => Err(format!("`{upstream}` is not HOST:PORT")),
    }
}

fn say(text: impl std::fmt::Display) {
    eprintln!("{} {text}", "chaos:".red().bold());
}

pub fn execute(command: ChaosCommand) -> anyhow::Result<i32> {
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async move {
        match command {
            ChaosCommand::Service(args) => {
                let step = ChaosStep {
                    service: Some(args.service),
                    faults: Some(args.faults.faults()?),
                    lasts: Some(args.lasts),
                    ..Default::default()
                };
                let (kube, namespace) = args.cluster.connect().await?;
                let step = ChaosStep {
                    namespace: Some(namespace),
                    ..step
                };
                let running = Chaos::start(
                    Arc::new(kube),
                    vec![step],
                    &args.image,
                    std::future::ready(()),
                    say,
                );
                let problems = running.finish_after(asked_to_stop()).await;
                report(&problems)
            }
            ChaosCommand::KillPods(args) => {
                let kill = KillPods {
                    selector: args.selector,
                    count: args.count,
                    percent: args.percent,
                    grace_period: args.grace_period,
                };
                if let Some(problem) = kill.problem() {
                    anyhow::bail!("{problem}");
                }
                let (kube, namespace) = args.cluster.connect().await?;
                let killed = chaos::kill_pods(&kube, &namespace, &kill).await?;
                say(format!("killed {}", killed.join(", ")));
                Ok(0)
            }
            ChaosCommand::Clean(args) => {
                let (kube, namespace) = args.connect().await?;
                match chaos::clean(&kube, &namespace).await?.as_slice() {
                    [] => say(format!("nothing to undo in {namespace}")),
                    services => say(format!("{} as before", services.join(", "))),
                }
                Ok(0)
            }
            ChaosCommand::Proxy(args) => {
                let faults = args.faults.faults()?;
                let routes = args.route.into_iter();
                let routes = routes.map(|(listen, upstream)| Route { listen, upstream });
                let lasts = args.lasts.map(|lasts| lasts.as_duration());
                let proxy = Proxy::bind(routes.collect(), faults, lasts).await?;
                for address in proxy.addresses() {
                    say(format!("listening on {address}"));
                }
                let stop = CancellationToken::new();
                let stopped = stop.clone();
                tokio::spawn(async move {
                    asked_to_stop().await;
                    // Those that still come in, on Kubernetes, while nodes hear of the change.
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    stopped.cancel();
                });
                let (hit, seen) = proxy.serve(stop).await;
                println!("disturbed {hit} of {seen} requests");
                Ok(0)
            }
        }
    })
}

/// 1 if something went wrong.
pub fn report(problems: &[loadr_kube::Error]) -> anyhow::Result<i32> {
    for problem in problems {
        say(problem);
    }
    Ok(i32::from(!problems.is_empty()))
}

/// The `chaos:` of a test, ready to start. Nothing has happened yet.
pub struct Planned {
    kube: Arc<Kube>,
    steps: Vec<ChaosStep>,
    image: String,
}

/// What whoever runs a test says about its `chaos:`.
#[derive(Args, Default)]
pub struct PlannedArgs {
    /// Let the test do what its `chaos:` says to services and pods on Kubernetes
    #[arg(long)]
    pub allow_chaos: bool,
    /// Context of the kubeconfig for --allow-chaos (default: the current one)
    #[arg(long, value_name = "CONTEXT", requires = "allow_chaos")]
    pub kube_context: Option<String>,
    /// Image of the proxy that makes the faults (default: loadr's own, in this version)
    #[arg(long, value_name = "IMAGE", requires = "allow_chaos",
        default_value_t = chaos::default_image())]
    pub chaos_image: String,
}

impl Planned {
    pub async fn new(steps: &[ChaosStep], args: &PlannedArgs) -> anyhow::Result<Option<Self>> {
        if steps.is_empty() {
            return Ok(None);
        }
        // The test may come from someone else, and the cluster is that of whoever runs it.
        anyhow::ensure!(
            args.allow_chaos,
            "this test changes services or kills pods on Kubernetes (`chaos:`). \
             If you want that, run it with --allow-chaos"
        );
        let kube = Kube::connect(args.kube_context.as_deref()).await?;
        Chaos::check(&kube, steps).await?;
        let (kube, steps) = (Arc::new(kube), steps.to_vec());
        let image = args.chaos_image.clone();
        Ok(Some(Planned { kube, steps, image }))
    }

    /// Time starts when `begun` ends.
    pub fn start(self, begun: impl std::future::Future<Output = ()> + Send + 'static) -> Chaos {
        Chaos::start(self.kube, self.steps, &self.image, begun, say)
    }
}

#[derive(Args)]
pub struct OperatorArgs {
    /// Only tests in this namespace (default: all)
    #[arg(short, long)]
    pub namespace: Option<String>,
    /// Image for tests that do not name one (default: loadr's own, in this version)
    #[arg(long)]
    pub image: Option<String>,
    /// How often to look for changes
    #[arg(long, default_value = "3s", value_parser = Dur::parse)]
    pub interval: Dur,
    /// Context of the kubeconfig, outside of a cluster
    #[arg(long)]
    pub context: Option<String>,
    /// Print what to install into the cluster for it, and exit
    #[arg(long)]
    pub manifest: bool,
}

const MANIFEST: &str = include_str!("../../templates/operator.yaml");

pub fn operator(args: OperatorArgs) -> anyhow::Result<i32> {
    let image = args.image.unwrap_or_else(chaos::default_image);
    if args.manifest {
        print!("{}", MANIFEST.replace("LOADR_IMAGE", &image));
        return Ok(0);
    }
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async move {
        let kube = Kube::connect(args.context.as_deref()).await?;
        let operator = loadr_kube::operator::Operator {
            namespace: args.namespace,
            image,
            every: args.interval.as_duration(),
        };
        // Says what is missing, such as the definition of LoadTest or a permission.
        operator.look(&kube).await?;
        tracing::info!("looking for tests");
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        tokio::spawn(async move {
            asked_to_stop().await;
            stopped.cancel();
        });
        operator.run(&kube, stop).await;
        Ok(0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes() {
        let (listen, upstream) = route("8080=api:80").expect("a route");
        assert_eq!(
            (listen.to_string().as_str(), upstream.as_str()),
            ("127.0.0.1:8080", "api:80")
        );
        let (listen, upstream) = route("0.0.0.0:80=[fd00::1]:81").expect("a route");
        assert_eq!((listen.port(), upstream.as_str()), (80, "[fd00::1]:81"));
        for wrong in ["", "80", "80=api", "x=api:80", "80=api:http"] {
            assert!(route(wrong).is_err(), "{wrong}");
        }
    }
}
