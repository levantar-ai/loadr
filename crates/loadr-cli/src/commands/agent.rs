//! `loadr agent` — join a controller and generate load on demand.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::color::Colorize as _;
use clap::Args;

#[derive(Args)]
pub struct AgentArgs {
    /// Controller address to join, e.g. `controller-host:7625`
    #[arg(long, value_name = "HOST:PORT")]
    pub join: String,
    /// Agent name shown in the fleet view (default: hostname)
    #[arg(long)]
    pub name: Option<String>,
    /// Stable agent id (default: generated; set for stable identity across restarts)
    #[arg(long)]
    pub id: Option<String>,
    /// Agent label, `key=value` (repeatable); used for agent targeting
    #[arg(long, value_name = "KEY=VALUE")]
    pub label: Vec<String>,
    /// Working directory for shipped data files
    #[arg(long, default_value = "/tmp/loadr-agent")]
    pub work_dir: PathBuf,
    /// CA bundle to verify the controller's TLS certificate
    #[arg(long)]
    pub tls_ca: Option<PathBuf>,
    /// Client certificate for mTLS
    #[arg(long, requires = "tls_key")]
    pub tls_cert: Option<PathBuf>,
    /// Client private key for mTLS
    #[arg(long, requires = "tls_cert")]
    pub tls_key: Option<PathBuf>,
    /// Override the TLS server name
    #[arg(long)]
    pub tls_domain: Option<String>,
}

pub fn execute(args: AgentArgs) -> anyhow::Result<i32> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let mut labels = HashMap::new();
        for label in &args.label {
            let (k, v) = label
                .split_once('=')
                .ok_or_else(|| anyhow::anyhow!("label `{label}` must be key=value"))?;
            labels.insert(k.to_string(), v.to_string());
        }
        let tls_enabled = args.tls_ca.is_some() || args.tls_cert.is_some();
        let scheme = if tls_enabled { "https" } else { "http" };
        let controller_addr = if args.join.starts_with("http") {
            args.join.clone()
        } else {
            format!("{scheme}://{}", args.join)
        };

        let name = args.name.clone().unwrap_or_else(|| {
            std::env::var("HOSTNAME").unwrap_or_else(|_| "loadr-agent".to_string())
        });

        // Real protocol and JS factories.
        let protocols: loadr_agent::ProtocolFactory = Arc::new(|http_defaults, base_dir| {
            let mut registry = loadr_protocols::builtin_registry(http_defaults, base_dir)
                .map_err(|e| e.to_string())?;
            // Browser protocol (headless Chrome via CDP); lazy until first use.
            registry.register(Arc::new(
                loadr_browser::BrowserHandler::from_config(http_defaults)
                    .map_err(|e| e.to_string())?,
            ));
            Ok(registry)
        });
        let script: loadr_agent::ScriptFactory = Arc::new(|js_config, base_dir| {
            loadr_js::JsEngine::new(js_config, base_dir)
                .map(|e| Arc::new(e) as Arc<dyn loadr_core::ScriptEngine>)
                .map_err(|e| e.to_string())
        });

        let config = loadr_agent::AgentConfig {
            controller_addr: controller_addr.clone(),
            agent_id: args.id.clone(),
            agent_name: name.clone(),
            labels,
            tls: tls_enabled.then(|| loadr_agent::AgentTls {
                ca_pem: args.tls_ca.clone(),
                cert_pem: args.tls_cert.clone(),
                key_pem: args.tls_key.clone(),
                domain: args.tls_domain.clone(),
            }),
            work_dir: args.work_dir.clone(),
            deps: loadr_agent::RunnerDeps {
                protocols,
                script: Some(script),
                complete: Some(Arc::new(add_script_identities)),
            },
        };

        eprintln!(
            "{} agent `{name}` joining {controller_addr} (Ctrl-C to leave)",
            "→".cyan()
        );
        let shutdown = tokio_util::sync::CancellationToken::new();
        {
            let shutdown = shutdown.clone();
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                eprintln!("\nleaving the fleet...");
                shutdown.cancel();
            });
        }
        loadr_agent::Agent::run(config, shutdown).await?;
        Ok(0)
    })
}

/// Client certificates in a script's `tlsAuth` are not in the plan's text.
fn add_script_identities(
    plan: &mut loadr_config::TestPlan,
    dir: &std::path::Path,
) -> Result<(), String> {
    let Some(js) = plan.js.as_ref().filter(|js| js.standalone) else {
        return Ok(());
    };
    let script = loadr_js::JsEngine::new(js, dir).map_err(|e| e.to_string())?;
    if let Some(own) = script.options().get("tlsAuth") {
        let options = serde_json::Map::from_iter([("tlsAuth".to_string(), own.clone())]);
        let (own, _) = loadr_convert::plan_from_options(Some(&options));
        plan.defaults.http.tls.identities = own.defaults.http.tls.identities;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn agents_take_client_certificates_from_the_script() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("key.pem"), "a key").expect("write");
        let script = "export const options = { tlsAuth: [
                        { domains: ['a.test'], cert: 'a certificate', key: open('key.pem') }] };
                      export default () => {};";
        std::fs::write(dir.path().join("t.js"), script).expect("write");
        let plan = "js: { file: t.js, standalone: true }\nscenarios: { s: { executor: shared-iterations, exec: default } }";
        let mut plan: loadr_config::TestPlan = serde_yaml::from_str(plan).expect("plan");
        super::add_script_identities(&mut plan, dir.path()).expect("identities");
        let [identity] = plan.defaults.http.tls.identities.as_slice() else {
            panic!("{} identities", plan.defaults.http.tls.identities.len());
        };
        assert_eq!(identity.key, "a key");
        assert_eq!(identity.domains, ["a.test"]);
    }
}
