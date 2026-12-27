//! Per-VU state: variables, cookies, data cursors, protocol extensions, and
//! the template expression resolver.

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

use rand::rngs::SmallRng;
use rand::SeedableRng;

use crate::cookies::CookieJar;
use crate::data::{DataFeeds, NextRowError};
use crate::metrics::{MetricRegistry, MetricsBus, Tags};

/// Type-keyed storage protocol handlers use for per-VU state
/// (connection pools, gRPC channels, ...).
#[derive(Default)]
pub struct Extensions {
    map: HashMap<TypeId, Box<dyn Any + Send>>,
}

impl Extensions {
    pub fn get<T: Any + Send>(&self) -> Option<&T> {
        self.map
            .get(&TypeId::of::<T>())
            .and_then(|b| b.downcast_ref())
    }

    pub fn get_mut<T: Any + Send>(&mut self) -> Option<&mut T> {
        self.map
            .get_mut(&TypeId::of::<T>())
            .and_then(|b| b.downcast_mut())
    }

    pub fn get_or_insert_with<T: Any + Send>(&mut self, init: impl FnOnce() -> T) -> &mut T {
        self.map
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Box::new(init()))
            .downcast_mut()
            .expect("extension type invariant")
    }

    pub fn insert<T: Any + Send>(&mut self, value: T) {
        self.map.insert(TypeId::of::<T>(), Box::new(value));
    }
}

/// Static, run-wide context shared by all VUs.
pub struct RunContext {
    /// Resolved `variables:` (env-interpolated at startup).
    pub variables: serde_json::Map<String, serde_json::Value>,
    /// Resolved secrets, see [`RunContext::redact`].
    pub secrets: HashMap<String, String>,
    /// Captured process environment.
    pub env: HashMap<String, String>,
    pub data: DataFeeds,
    pub registry: Arc<MetricRegistry>,
    /// Directory of the test definition (for `open()` / file bodies).
    pub base_dir: std::path::PathBuf,
    /// Data from JS `setup()`.
    pub setup_data: parking_lot::RwLock<serde_json::Value>,
    /// When the test's clock started: once every VU had loaded its script.
    pub started: parking_lot::RwLock<std::time::Instant>,
    pub counts: RunCounts,
}

impl RunContext {
    /// `text` for a log, without the test's secrets.
    pub fn redact<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        let mut text = std::borrow::Cow::from(text);
        let asked = self.counts.services.known.lock();
        for secret in self.secrets.values().chain(asked.values().flatten()) {
            if !secret.is_empty() && text.contains(secret.as_str()) {
                text = text.replace(secret.as_str(), "***").into();
            }
        }
        text
    }

    /// The secret `name`, `None` if nobody knows it. With a service it is `source:name`,
    /// or only `name` if the service has none, and may take some time.
    pub fn secret(&self, name: &str) -> Result<Option<String>, String> {
        if let Some(secret) = self.secrets.get(name) {
            return Ok(Some(secret.clone()));
        }
        let services = &self.counts.services;
        let (source, own) = name.split_once(':').unwrap_or(("", name));
        let mut sources = services.sources.get().into_iter().flatten();
        let Some((_, ask)) = sources.find(|(known, _)| known == source) else {
            return Ok(None);
        };
        // Held meanwhile: all VUs ask for the same at once.
        let mut known = services.known.lock();
        if let Some(secret) = known.get(name) {
            return Ok(secret.clone());
        }
        let secret = ask(own).map_err(|e| format!("cannot get the secret `{name}`: {e}"))?;
        known.insert(name.to_string(), secret.clone());
        Ok(secret)
    }
}

/// Asks a service for a secret; `None` if it does not know it.
pub type SecretLookup = Arc<dyn Fn(&str) -> Result<Option<String>, String> + Send + Sync>;

/// Services that have secrets, by the name of their source.
#[derive(Default)]
pub struct SecretServices {
    pub sources: std::sync::OnceLock<Vec<(String, SecretLookup)>>,
    known: parking_lot::Mutex<HashMap<String, Option<String>>>,
}

/// How far the run is, for scripts that ask.
#[derive(Default)]
pub struct RunCounts {
    pub completed: AtomicU64,
    /// Iterations cut short by the end of the test.
    pub interrupted: AtomicU64,
    /// VUs whose script is loaded.
    pub initialized: AtomicU64,
    /// Why a script says that the test failed.
    pub failed: parking_lot::Mutex<Option<String>>,
    /// The test's settings, in the names that scripts use.
    pub options: std::sync::OnceLock<serde_json::Value>,
    /// Set if this is not the whole test.
    pub partition: std::sync::OnceLock<crate::executor::Partition>,
    /// Set if samples do not carry the usual tags.
    pub system_tags: std::sync::OnceLock<SystemTags>,
    /// Set if somebody wants to know about every iteration.
    pub spans: std::sync::OnceLock<tokio::sync::mpsc::Sender<crate::output::IterationSpan>>,
    pub services: SecretServices,
    /// Running VUs of each scenario.
    pub active: parking_lot::Mutex<Vec<Arc<AtomicU64>>>,
}

/// Which of the tags that loadr itself gives to samples to leave out or add.
pub struct SystemTags {
    without: Vec<&'static str>,
    with: Vec<&'static str>,
}

impl SystemTags {
    const USUAL: [&'static str; 9] = [
        "check",
        "error_kind",
        "expected_response",
        "group",
        "method",
        "name",
        "proto",
        "scenario",
        "status",
    ];
    /// They cost memory: many of their values differ from request to request.
    const OTHERS: [&'static str; 8] = [
        "error",
        "error_code",
        "ip",
        "iter",
        "tls_version",
        "ocsp_status",
        "url",
        "vu",
    ];

    /// `None` for the usual tags. `needed` are those that thresholds look at.
    pub fn choose(chosen: Option<&[String]>, needed: &[&str]) -> Option<Self> {
        let needed = |name: &str| needed.contains(&name);
        let named = |name: &str| chosen.is_some_and(|tags| tags.iter().any(|tag| tag == name));
        let mut without = Vec::from(Self::USUAL);
        // The summary lists checks by their tag.
        without
            .retain(|name| chosen.is_some() && *name != "check" && !named(name) && !needed(name));
        let mut with = Vec::from(Self::OTHERS);
        with.retain(|name| named(name) || needed(name));
        let usual = without.is_empty() && with.is_empty();
        (!usual).then_some(SystemTags { without, with })
    }

    pub fn has(&self, name: &str) -> bool {
        self.with.contains(&name)
    }
}

/// Everything one virtual user owns.
pub struct VuContext {
    pub vu_id: u64,
    pub scenario: Arc<str>,
    pub iteration: u64,
    /// Tags applied to every sample this VU emits (scenario + global tags).
    pub base_tags: Arc<Tags>,
    /// Group stack (innermost last); rendered into the `group` tag as `::a::b`.
    pub groups: Vec<String>,
    /// When the groups of a script began.
    pub group_starts: Vec<std::time::Instant>,
    /// Per-VU variables: extracted values, JS-set values.
    pub vars: serde_json::Map<String, serde_json::Value>,
    pub cookies: CookieJar,
    pub metrics: MetricsBus,
    pub run: Arc<RunContext>,
    /// Environment variables of this scenario only.
    pub env: Arc<BTreeMap<String, String>>,
    pub rng: SmallRng,
    pub extensions: Extensions,
    /// Per-VU data feeder state (cursors + shuffle orders).
    pub data_state: crate::data::VuFeedState,
    /// Rows fetched this iteration (one row per source per iteration).
    pub current_rows: HashMap<String, Arc<crate::data::Row>>,
    /// Whether the most recent request failed (drives `retry` success).
    pub last_request_failed: bool,
    /// Number of this iteration among all of the scenario's (0-based).
    pub scenario_iteration: u64,
    /// Set by a script to stop the whole test.
    pub abort: Option<String>,
    /// What went wrong in this iteration.
    pub failure: Option<String>,
    /// Cancelled when the VU has to stop, even in the middle of an iteration.
    pub stop: tokio_util::sync::CancellationToken,
    /// The tag sets of the latest samples.
    tag_sets: parking_lot::Mutex<std::collections::VecDeque<TagSet>>,
}

const TAG_SETS: usize = 16;

/// A tag set and what it was made from. VUs repeat the same few.
struct TagSet {
    base: Arc<Tags>,
    groups: Vec<String>,
    extras: Vec<(String, String)>,
    tags: Arc<Tags>,
}

impl TagSet {
    fn is_for(&self, vu: &VuContext, extras: &[(&str, &str)]) -> bool {
        Arc::ptr_eq(&self.base, &vu.base_tags)
            && self.groups == vu.groups
            && self.extras.len() == extras.len()
            && self
                .extras
                .iter()
                .zip(extras)
                .all(|((k, v), e)| (k.as_str(), v.as_str()) == *e)
    }
}

impl VuContext {
    pub fn new(
        vu_id: u64,
        scenario: Arc<str>,
        base_tags: Arc<Tags>,
        metrics: MetricsBus,
        run: Arc<RunContext>,
        cookies_auto: bool,
    ) -> Self {
        VuContext {
            vu_id,
            scenario,
            iteration: 0,
            base_tags,
            groups: Vec::new(),
            group_starts: Vec::new(),
            vars: serde_json::Map::new(),
            cookies: CookieJar::new(cookies_auto),
            metrics,
            run,
            env: Default::default(),
            rng: SmallRng::seed_from_u64(0x10ad ^ vu_id.wrapping_mul(0x9E37_79B9_7F4A_7C15)),
            extensions: Extensions::default(),
            data_state: crate::data::VuFeedState::new(),
            current_rows: HashMap::new(),
            last_request_failed: false,
            scenario_iteration: 0,
            abort: None,
            failure: None,
            stop: Default::default(),
            tag_sets: Default::default(),
        }
    }

    /// Begin a group; give what this returns to [`Self::leave_group`].
    pub fn enter_group(&mut self, name: String) -> std::time::Instant {
        self.groups.push(name);
        std::time::Instant::now()
    }

    pub fn leave_group(&mut self, entered: std::time::Instant) {
        static NAME: std::sync::LazyLock<Arc<str>> =
            std::sync::LazyLock::new(|| Arc::from("group_duration"));
        let ms = entered.elapsed().as_secs_f64() * 1000.0;
        let tags = self.sample_tags(&[]);
        let trend = crate::metrics::MetricKind::Trend;
        self.metrics.emit_value(&NAME, trend, ms, &tags);
        self.groups.pop();
    }

    /// Tags for a sample: base tags + group + extras.
    pub fn sample_tags(&self, extras: &[(&str, &str)]) -> Arc<Tags> {
        let system = self.run.counts.system_tags.get();
        if extras.is_empty() && self.groups.is_empty() && system.is_none() {
            return self.base_tags.clone();
        }
        let mut sets = self.tag_sets.lock();
        // The number of the iteration is in the tags, but not in what tells sets apart.
        let known = !system.is_some_and(|system| system.has("iter"));
        let set = sets.iter().find(|set| known && set.is_for(self, extras));
        if let Some(set) = set {
            return Arc::clone(&set.tags);
        }
        let mut tags = (*self.base_tags).clone();
        if !self.groups.is_empty() {
            tags.insert("group".to_string(), format!("::{}", self.groups.join("::")));
        }
        for (k, v) in extras {
            tags.insert((*k).to_string(), (*v).to_string());
        }
        if let Some(system) = system {
            for name in &system.without {
                tags.remove(*name);
            }
            let own = [
                ("vu", self.vu_id),
                ("iter", self.iteration.saturating_sub(1)),
            ];
            for (name, value) in own.into_iter().filter(|(name, _)| system.has(name)) {
                tags.insert(name.to_string(), value.to_string());
            }
        }
        let tags = Arc::new(tags);
        if sets.len() == TAG_SETS {
            sets.pop_front();
        }
        sets.push_back(TagSet {
            base: Arc::clone(&self.base_tags),
            groups: self.groups.clone(),
            extras: extras
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            tags: Arc::clone(&tags),
        });
        tags
    }

    /// Begin a new iteration: bump the counter, clear per-iteration row cache.
    pub fn begin_iteration(&mut self) {
        self.iteration += 1;
        self.current_rows.clear();
    }

    /// The data row for `source` in the current iteration (fetched once).
    pub fn data_row(&mut self, source: &str) -> Result<Arc<crate::data::Row>, NextRowError> {
        if let Some(row) = self.current_rows.get(source) {
            return Ok(row.clone());
        }
        let row = self
            .run
            .data
            .next_row(source, &mut self.data_state, &mut self.rng)?;
        self.current_rows.insert(source.to_string(), row.clone());
        Ok(row)
    }

    pub fn env_var(&self, name: &str) -> Option<&String> {
        self.env.get(name).or_else(|| self.run.env.get(name))
    }

    /// The same for `__ENV`, which may be without the environment of this process.
    pub fn script_env(&self, name: &str) -> Option<&String> {
        let all = || self.run.env.get(name);
        let own = self.env.get(name);
        own.or_else(|| crate::script::shows_env(name).then(all).flatten())
    }

    /// Resolve a `${...}` template expression. Returns `None` for unknown
    /// references and `Err` for exhausted `stop`-mode data sources.
    ///
    /// `js:` expressions are NOT handled here — the flow runner intercepts them.
    pub fn resolve_expr(&mut self, expr: &str) -> Result<Option<String>, NextRowError> {
        // Namespaced references.
        if let Some(name) = expr.strip_prefix("env.") {
            return Ok(self.env_var(name).cloned());
        }
        if let Some(name) = expr.strip_prefix("vars.") {
            return Ok(self.run.variables.get(name).map(json_to_string));
        }
        if let Some(name) = expr.strip_prefix("secrets.") {
            let secret = self.run.secret(name);
            return Ok(secret.unwrap_or_else(|e| {
                tracing::warn!("{e}");
                None
            }));
        }
        if let Some(rest) = expr.strip_prefix("data.") {
            let (source, column) = match rest.split_once('.') {
                Some((s, c)) => (s, c),
                None => return Ok(None),
            };
            let row = self.data_row(source)?;
            return Ok(row.get(column).cloned());
        }
        // Built-ins.
        match expr {
            "vu" => return Ok(Some(self.vu_id.to_string())),
            "iteration" => return Ok(Some(self.iteration.saturating_sub(1).to_string())),
            "scenario" => return Ok(Some(self.scenario.to_string())),
            _ => {}
        }
        // Bare name: per-VU variable (extracted / JS-set), then static variable.
        if let Some(v) = self.vars.get(expr) {
            return Ok(Some(json_to_string(v)));
        }
        if let Some(v) = self.run.variables.get(expr) {
            return Ok(Some(json_to_string(v)));
        }
        Ok(None)
    }
}

/// Stringify a JSON value the way users expect in interpolation.
pub fn json_to_string(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;

    fn run_ctx() -> Arc<RunContext> {
        let mut variables = serde_json::Map::new();
        variables.insert("api_key".to_string(), serde_json::json!("k-123"));
        let mut env = HashMap::new();
        env.insert("HOME_REGION".to_string(), "eu-west-2".to_string());
        let mut secrets = HashMap::new();
        secrets.insert("db".to_string(), "hunter2".to_string());
        let mut sources = IndexMap::new();
        let mut row = IndexMap::new();
        row.insert("user".to_string(), serde_json::json!("u1"));
        sources.insert(
            "users".to_string(),
            loadr_config::DataSource::Inline {
                rows: vec![row],
                mode: loadr_config::DataMode::Shared,
                on_eof: loadr_config::OnEof::Recycle,
                pick: loadr_config::PickStrategy::Sequential,
            },
        );
        let data = DataFeeds::load(&sources, std::path::Path::new(".")).expect("data");
        Arc::new(RunContext {
            variables,
            secrets,
            env,
            data,
            registry: Arc::new(MetricRegistry::with_builtins()),
            base_dir: ".".into(),
            setup_data: parking_lot::RwLock::new(serde_json::Value::Null),
            started: parking_lot::RwLock::new(std::time::Instant::now()),
            counts: Default::default(),
        })
    }

    fn vu() -> VuContext {
        let (bus, _rx) = MetricsBus::new();
        VuContext::new(
            7,
            Arc::from("browse"),
            Arc::new(Tags::new()),
            bus,
            run_ctx(),
            true,
        )
    }

    #[test]
    fn resolves_namespaces() {
        let mut vu = vu();
        vu.begin_iteration();
        assert_eq!(vu.resolve_expr("vars.api_key").unwrap().unwrap(), "k-123");
        assert_eq!(
            vu.resolve_expr("env.HOME_REGION").unwrap().unwrap(),
            "eu-west-2"
        );
        assert_eq!(vu.resolve_expr("secrets.db").unwrap().unwrap(), "hunter2");
        assert_eq!(vu.resolve_expr("data.users.user").unwrap().unwrap(), "u1");
        assert_eq!(vu.resolve_expr("vu").unwrap().unwrap(), "7");
        assert_eq!(vu.resolve_expr("scenario").unwrap().unwrap(), "browse");
        assert_eq!(vu.resolve_expr("iteration").unwrap().unwrap(), "0");
        assert!(vu.resolve_expr("nope").unwrap().is_none());
    }

    #[test]
    fn extracted_vars_take_precedence() {
        let mut vu = vu();
        vu.vars
            .insert("api_key".to_string(), serde_json::json!("extracted"));
        assert_eq!(vu.resolve_expr("api_key").unwrap().unwrap(), "extracted");
        // Namespaced access still reaches the static variable.
        assert_eq!(vu.resolve_expr("vars.api_key").unwrap().unwrap(), "k-123");
    }

    #[test]
    fn data_row_stable_within_iteration() {
        let mut vu = vu();
        vu.begin_iteration();
        let a = vu.resolve_expr("data.users.user").unwrap().unwrap();
        let b = vu.resolve_expr("data.users.user").unwrap().unwrap();
        assert_eq!(a, b, "same iteration sees the same row");
    }

    #[test]
    fn group_tags() {
        let mut vu = vu();
        vu.groups.push("checkout".to_string());
        vu.groups.push("payment".to_string());
        let tags = vu.sample_tags(&[("name", "pay")]);
        assert_eq!(tags.get("group").unwrap(), "::checkout::payment");
        assert_eq!(tags.get("name").unwrap(), "pay");
    }

    #[test]
    fn tag_sets_are_reused_until_what_they_are_made_from_changes() {
        let mut vu = vu();
        let status = |vu: &VuContext, status: &str| vu.sample_tags(&[("status", status)]);
        let first = status(&vu, "200");
        assert!(Arc::ptr_eq(&first, &status(&vu, "200")));
        assert_eq!(status(&vu, "500")["status"], "500");
        vu.groups.push("login".to_string());
        assert_eq!(status(&vu, "200")["group"], "::login");
        vu.groups.clear();
        Arc::make_mut(&mut vu.base_tags).insert("team".to_string(), "a".to_string());
        assert_eq!(status(&vu, "200")["team"], "a");
        for i in 0..100 {
            assert_eq!(status(&vu, &i.to_string())["status"], i.to_string());
        }
    }

    #[test]
    fn extensions_typemap() {
        struct PoolState(u32);
        let mut vu = vu();
        vu.extensions.get_or_insert_with(|| PoolState(1)).0 += 1;
        assert_eq!(vu.extensions.get_mut::<PoolState>().unwrap().0, 2);
    }
}
