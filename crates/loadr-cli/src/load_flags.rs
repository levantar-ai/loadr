//! Flags that change how a test runs. Each is also an option that a script can
//! export, so they become one more layer of `options`.

use anyhow::Context as _;
use clap::Args;
use serde_json::{json, Map, Value};

#[derive(Args, Default)]
pub struct LoadFlags {
    /// Number of users
    #[arg(short = 'u', long, env = "LOADR_VUS", help_heading = "Load")]
    pub vus: Option<u64>,
    /// How long to run, e.g. `2m`
    #[arg(short, long, env = "LOADR_DURATION", help_heading = "Load")]
    pub duration: Option<String>,
    /// Iterations to run in total, shared among the users
    #[arg(short, long, env = "LOADR_ITERATIONS", help_heading = "Load")]
    pub iterations: Option<u64>,
    /// Ramp to a number of users, `DURATION:USERS`. Repeatable.
    #[arg(
        short,
        long,
        env = "LOADR_STAGES",
        value_name = "STAGE",
        value_delimiter = ',',
        help_heading = "Load"
    )]
    pub stage: Vec<String>,
    /// One user, one iteration
    #[arg(long, conflicts_with_all = ["vus", "duration", "iterations", "stage"], help_heading = "Load")]
    pub once: bool,
    /// Run only these scenarios (comma-separated)
    #[arg(
        long,
        value_name = "NAME",
        value_delimiter = ',',
        help_heading = "Load"
    )]
    pub scenario: Vec<String>,
    /// Run a part of the load, e.g. `1/4:1/2` or `10%`, and other parts elsewhere
    #[arg(
        long,
        env = "LOADR_EXECUTION_SEGMENT",
        value_name = "PART",
        help_heading = "Load"
    )]
    pub execution_segment: Option<String>,
    /// Where all parts begin and end, needed if they differ in size: `0,1/4,1`
    #[arg(
        long,
        env = "LOADR_EXECUTION_SEGMENT_SEQUENCE",
        value_name = "CUTS",
        requires = "execution_segment",
        help_heading = "Load"
    )]
    pub execution_segment_sequence: Option<String>,
    /// Shortest time an iteration takes
    #[arg(
        long,
        env = "LOADR_MIN_ITERATION_DURATION",
        value_name = "DURATION",
        help_heading = "Load"
    )]
    pub min_iteration_duration: Option<String>,
    /// Leave out the script's `setup()`
    #[arg(long, env = "LOADR_NO_SETUP", help_heading = "Load")]
    pub no_setup: bool,
    /// Leave out the script's `teardown()`
    #[arg(long, env = "LOADR_NO_TEARDOWN", help_heading = "Load")]
    pub no_teardown: bool,
    /// Do not judge the run by its thresholds
    #[arg(long, env = "LOADR_NO_THRESHOLDS", help_heading = "Load")]
    pub no_thresholds: bool,

    /// Most requests per second of the whole test
    #[arg(long, env = "LOADR_RPS", help_heading = "HTTP")]
    pub rps: Option<f64>,
    /// Most requests of one `http.batch()` at once
    #[arg(long, env = "LOADR_BATCH", help_heading = "HTTP")]
    pub batch: Option<u32>,
    /// Like --batch, for each host
    #[arg(long, env = "LOADR_BATCH_PER_HOST", help_heading = "HTTP")]
    pub batch_per_host: Option<u32>,
    /// Redirects to follow
    #[arg(long, env = "LOADR_MAX_REDIRECTS", help_heading = "HTTP")]
    pub max_redirects: Option<u32>,
    #[arg(long, env = "LOADR_USER_AGENT", help_heading = "HTTP")]
    pub user_agent: Option<String>,
    /// Do not check the certificates of servers
    #[arg(long, env = "LOADR_INSECURE_SKIP_TLS_VERIFY", help_heading = "HTTP")]
    pub insecure_skip_tls_verify: bool,
    /// Open a new connection for every request
    #[arg(long, env = "LOADR_NO_CONNECTION_REUSE", help_heading = "HTTP")]
    pub no_connection_reuse: bool,
    /// Open new connections in every iteration
    #[arg(long, env = "LOADR_NO_VU_CONNECTION_REUSE", help_heading = "HTTP")]
    pub no_vu_connection_reuse: bool,
    /// Keep cookies from one iteration to the next
    #[arg(long, env = "LOADR_NO_COOKIES_RESET", help_heading = "HTTP")]
    pub no_cookies_reset: bool,
    /// Read response bodies, but do not keep them
    #[arg(long, env = "LOADR_DISCARD_RESPONSE_BODIES", help_heading = "HTTP")]
    pub discard_response_bodies: bool,
    /// Failed requests throw an error in the script
    #[arg(short = 'w', long, env = "LOADR_THROW", help_heading = "HTTP")]
    pub throw: bool,

    /// Never connect to these addresses, e.g. `10.0.0.0/8`. Repeatable.
    #[arg(
        long,
        alias = "blacklist-ip",
        env = "LOADR_BLOCK_IPS",
        value_name = "RANGE",
        value_delimiter = ',',
        help_heading = "Network"
    )]
    pub block_ip: Vec<String>,
    /// Never connect to these hosts, e.g. `*.example.com`. Repeatable.
    #[arg(
        long,
        alias = "block-hostnames",
        env = "LOADR_BLOCK_HOSTS",
        value_name = "PATTERN",
        value_delimiter = ',',
        help_heading = "Network"
    )]
    pub block_host: Vec<String>,
    /// How to look up hosts, e.g. `ttl=5m,select=random,policy=preferIPv4`
    #[arg(long, env = "LOADR_DNS", help_heading = "Network")]
    pub dns: Option<String>,
    /// Addresses of this machine to connect from: addresses, ranges or subnets
    #[arg(
        long,
        env = "LOADR_LOCAL_IPS",
        value_delimiter = ',',
        help_heading = "Network"
    )]
    pub local_ips: Vec<String>,

    /// Tag for all samples, `NAME=VALUE`. Repeatable.
    #[arg(long, value_name = "NAME=VALUE", help_heading = "Results")]
    pub tag: Vec<String>,
    /// Built-in tags that samples carry (comma-separated)
    #[arg(
        long,
        env = "LOADR_SYSTEM_TAGS",
        value_delimiter = ',',
        help_heading = "Results"
    )]
    pub system_tags: Vec<String>,
    /// Statistics that the summary shows for timings, e.g. `avg,p(99)`
    #[arg(
        long,
        env = "LOADR_SUMMARY_TREND_STATS",
        value_name = "STATS",
        value_delimiter = ',',
        help_heading = "Results"
    )]
    pub summary_trend_stats: Vec<String>,
    /// Unit of the summary's timings: `s`, `ms` or `us`
    #[arg(
        long,
        env = "LOADR_SUMMARY_TIME_UNIT",
        value_name = "UNIT",
        help_heading = "Results"
    )]
    pub summary_time_unit: Option<String>,
}

impl LoadFlags {
    /// How much load to run, as script options. Replaces what the script asks for.
    pub fn load(&self) -> anyhow::Result<Map<String, Value>> {
        let mut options = Map::new();
        if self.once {
            options.insert("vus".to_string(), 1.into());
            options.insert("iterations".to_string(), 1.into());
        }
        if let Some(vus) = self.vus {
            options.insert("vus".to_string(), vus.into());
        }
        if let Some(duration) = &self.duration {
            options.insert("duration".to_string(), duration.as_str().into());
        }
        if let Some(iterations) = self.iterations {
            options.insert("iterations".to_string(), iterations.into());
        }
        let mut stages = Vec::new();
        for stage in &self.stage {
            let parts = stage.rsplit_once(':');
            let parts = parts.and_then(|(time, users)| Some((time, users.parse::<u64>().ok()?)));
            let (duration, target) =
                parts.with_context(|| format!("--stage {stage}: use DURATION:USERS"))?;
            stages.push(json!({ "duration": duration, "target": target }));
        }
        if !stages.is_empty() {
            options.insert("stages".to_string(), stages.into());
        }
        Ok(options)
    }

    /// How to run it, as script options.
    pub fn run(&self) -> Map<String, Value> {
        let segment = self.execution_segment.as_deref();
        let cuts = self.execution_segment_sequence.as_deref();
        let all = [
            ("noSetup", self.no_setup.then_some(true.into())),
            ("noTeardown", self.no_teardown.then_some(true.into())),
            ("noThresholds", self.no_thresholds.then_some(true.into())),
            ("executionSegment", segment.map(Value::from)),
            ("executionSegmentSequence", cuts.map(Value::from)),
        ];
        let given = all
            .into_iter()
            .filter_map(|(name, value)| Some((name.to_string(), value?)));
        given.collect()
    }

    pub fn is_empty(&self) -> anyhow::Result<bool> {
        let none = self.load()?.is_empty() && self.settings()?.is_empty() && self.run().is_empty();
        Ok(none && self.scenario.is_empty())
    }

    /// All other settings, as script options.
    pub fn settings(&self) -> anyhow::Result<Map<String, Value>> {
        let mut options = Map::new();
        let mut set = |name: &str, value: Value| {
            let empty = value.is_null() || value == false || value == json!([]);
            if !empty {
                options.insert(name.to_string(), value);
            }
        };
        set("minIterationDuration", json!(self.min_iteration_duration));
        set("rps", json!(self.rps));
        set("batch", json!(self.batch));
        set("batchPerHost", json!(self.batch_per_host));
        set("maxRedirects", json!(self.max_redirects));
        set("userAgent", json!(self.user_agent));
        set(
            "insecureSkipTLSVerify",
            self.insecure_skip_tls_verify.into(),
        );
        set("noConnectionReuse", self.no_connection_reuse.into());
        set("noVUConnectionReuse", self.no_vu_connection_reuse.into());
        set("noCookiesReset", self.no_cookies_reset.into());
        set("discardResponseBodies", self.discard_response_bodies.into());
        set("throw", self.throw.into());
        set("blacklistIPs", json!(self.block_ip));
        set("blockHostnames", json!(self.block_host));
        set("localIPs", json!(self.local_ips));
        set("systemTags", json!(self.system_tags));
        set("summaryTrendStats", json!(self.summary_trend_stats));
        set("summaryTimeUnit", json!(self.summary_time_unit));
        let pairs = |flag: &str, items: &mut dyn Iterator<Item = &str>| {
            let mut pairs = Map::new();
            for item in items {
                let (name, value) = item
                    .split_once('=')
                    .filter(|(name, _)| !name.is_empty())
                    .with_context(|| format!("--{flag} {item}: use NAME=VALUE"))?;
                pairs.insert(name.trim().to_string(), value.into());
            }
            anyhow::Ok(pairs)
        };
        let tags = pairs("tag", &mut self.tag.iter().map(String::as_str))?;
        if !tags.is_empty() {
            set("tags", tags.into());
        }
        if let Some(dns) = &self.dns {
            set("dns", pairs("dns", &mut dns.split(','))?.into());
        }
        Ok(options)
    }
}

/// Put `layer` over `options`: how much load to run is replaced as a whole.
pub fn put_over(options: &mut Map<String, Value>, layer: Map<String, Value>) {
    const LOADS: [&str; 4] = ["duration", "iterations", "stages", "scenarios"];
    if LOADS.iter().any(|name| layer.contains_key(*name)) {
        options.retain(|name, _| !LOADS.contains(&name.as_str()));
    }
    for (name, value) in layer {
        match (options.get_mut(&name), value) {
            // Added to the others.
            (Some(Value::Object(known)), Value::Object(tags)) if name == "tags" => {
                known.extend(tags);
            }
            (_, value) => {
                options.insert(name, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        flags: LoadFlags,
    }

    #[test]
    fn flags_become_options() {
        let args = "x -u 5 --stage 10s:20 -s 1m30s:0 --tag a=b=c --tag d=e --rps 5 \
                    --block-host *.a.test,b.test --blacklist-ip 10.0.0.0/8 \
                    --dns ttl=0,select=first --summary-trend-stats avg,p(99)";
        let flags = Cli::parse_from(args.split_whitespace()).flags;
        let mut options = json!({
            "scenarios": { "a": {} }, "tags": { "a": 1, "z": 2 }, "vus": 1, "batch": 3,
        });
        let options = options.as_object_mut().expect("object");
        put_over(options, flags.load().expect("load"));
        put_over(options, flags.settings().expect("settings"));
        let expected = json!({
            "vus": 5, "batch": 3, "rps": 5.0,
            "stages": [{ "duration": "10s", "target": 20 }, { "duration": "1m30s", "target": 0 }],
            "tags": { "a": "b=c", "d": "e", "z": 2 },
            "blockHostnames": ["*.a.test", "b.test"], "blacklistIPs": ["10.0.0.0/8"],
            "dns": { "ttl": "0", "select": "first" }, "summaryTrendStats": ["avg", "p(99)"],
        });
        assert_eq!(Value::from(options.clone()), expected);

        for wrong in ["x --stage 10s", "x --stage 10s:x"] {
            let flags = Cli::parse_from(wrong.split_whitespace()).flags;
            assert!(flags.load().is_err(), "{wrong}");
        }
        for wrong in ["x --tag a", "x --dns fast"] {
            let flags = Cli::parse_from(wrong.split_whitespace()).flags;
            assert!(flags.settings().is_err(), "{wrong}");
        }
    }
}
