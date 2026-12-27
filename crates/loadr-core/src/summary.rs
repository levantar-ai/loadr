//! End-of-run summary: structured data plus console/JSON renderers.

use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal as _;

use loadr_config::MetricSelector;
use serde::{Deserialize, Serialize};

use crate::aggregate::{AggValues, Aggregator, SeriesSnapshot, Snapshot};
use crate::error::Cause;
use crate::metrics::MetricKind;
use crate::thresholds::{CompiledThreshold, ThresholdStatus};

/// Per-check pass/fail counts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckSummary {
    pub name: String,
    pub passes: u64,
    pub fails: u64,
}

/// One metric in the summary, merged across all tag combinations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricSummary {
    pub metric: String,
    pub kind: MetricKind,
    /// Trend values are milliseconds.
    pub agg: AggValues,
}

/// A single time bucket in the run timeline, derived from one live snapshot.
///
/// One point is emitted per snapshot interval. All values describe the run at
/// `elapsed_secs`; throughput and `error_rate` cover the interval window, while
/// latency percentiles and `active_vus` are point-in-time. This is the data the
/// HTML report charts and is exact enough for visual analysis (latency
/// percentiles come from the live, count-weighted merge — the aggregate table
/// remains the source of exact end-of-run figures).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TimelinePoint {
    /// Seconds since the run started.
    pub elapsed_secs: f64,
    /// Successful + failed requests per second over the interval.
    pub rps: f64,
    /// Completed iterations per second over the interval.
    pub iterations_ps: f64,
    /// Active virtual users at this instant.
    pub active_vus: f64,
    /// Fraction of requests that failed over the interval, in `[0, 1]`.
    pub error_rate: f64,
    /// `http_req_duration` average in milliseconds (null if no samples yet).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub latency_avg: Option<f64>,
    /// `http_req_duration` p50 in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub latency_p50: Option<f64>,
    /// `http_req_duration` p95 in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub latency_p95: Option<f64>,
    /// `http_req_duration` p99 in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub latency_p99: Option<f64>,
    /// External system metrics (from `observe:`) sampled at this point, keyed by
    /// canonical metric name. Empty unless load↔system correlation is configured.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub external: BTreeMap<String, f64>,
}

impl TimelinePoint {
    /// Derive a timeline point from a live snapshot.
    pub fn from_snapshot(snap: &crate::aggregate::Snapshot) -> TimelinePoint {
        let interval = if snap.interval_secs > 0.0 {
            snap.interval_secs
        } else {
            1.0
        };

        // Throughput over the interval (summed across all tag sets).
        let interval_count = |metric: &str| -> f64 {
            snap.series
                .iter()
                .filter(|s| s.metric == metric)
                .map(|s| s.interval_count)
                .sum::<u64>() as f64
        };

        // Pass/fail merged exactly across tag sets: a "failed" rate metric.
        let error_rate = {
            let (passes, total) = snap
                .series
                .iter()
                .filter(|s| s.metric == "http_req_failed")
                .fold((0.0_f64, 0_u64), |(p, t), s| {
                    (p + s.agg.sum, t + s.agg.count)
                });
            if total > 0 {
                passes / total as f64
            } else {
                0.0
            }
        };

        // Latency: count-weighted merge of the trend statistic across tag sets.
        let latency = |pick: fn(&AggValues) -> Option<f64>| -> Option<f64> {
            let mut acc = 0.0_f64;
            let mut total = 0_u64;
            for s in snap
                .series
                .iter()
                .filter(|s| s.metric.ends_with("_req_duration"))
            {
                if s.agg.count == 0 {
                    continue;
                }
                if let Some(v) = pick(&s.agg) {
                    acc += v * s.agg.count as f64;
                    total += s.agg.count;
                }
            }
            (total > 0).then_some(acc / total as f64)
        };

        let active_vus = snap
            .series
            .iter()
            .filter(|s| s.metric == "vus")
            .filter_map(|s| s.agg.last)
            .sum();

        TimelinePoint {
            elapsed_secs: snap.elapsed_secs,
            rps: snap.interval_request_count() as f64 / interval,
            iterations_ps: interval_count("iterations") / interval,
            active_vus,
            error_rate,
            latency_avg: latency(|a| a.avg),
            latency_p50: latency(|a| a.med),
            latency_p95: latency(|a| a.p95),
            latency_p99: latency(|a| a.p99),
            external: BTreeMap::new(),
        }
    }
}

/// The end-of-run summary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Summary {
    pub name: Option<String>,
    pub run_id: String,
    pub started_ms: u64,
    pub ended_ms: u64,
    pub duration_secs: f64,
    pub scenarios: Vec<String>,
    pub metrics: Vec<MetricSummary>,
    pub checks: Vec<CheckSummary>,
    pub thresholds: Vec<ThresholdStatus>,
    /// All thresholds passed (true when there are none).
    pub thresholds_passed: bool,
    /// Set when the run was aborted (reason).
    pub aborted: Option<String>,
    /// What kind of reason `aborted` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Cause>,
    /// The final full snapshot (per-tag series detail).
    pub snapshot: Snapshot,
    /// Per-interval time series for charting (throughput, latency percentiles,
    /// active VUs, error rate). One point per snapshot interval. Empty for
    /// summaries produced before timeline capture existed.
    #[serde(default)]
    pub timeline: Vec<TimelinePoint>,
    /// The statistics of each trend that `summary_trend_stats` asks for.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub trend_stats: BTreeMap<String, Vec<(String, f64)>>,
    /// Unit of the timings on the console.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_unit: Option<loadr_config::TimeUnit>,
    /// The figures of each group and scenario.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<SummarySection>,
    /// Trends that are plain numbers, not times.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub numbers: BTreeSet<String>,
    /// The metrics that thresholds select by tag, for [`Self::to_script_json`].
    #[serde(skip)]
    pub selected: Vec<MetricSummary>,
    #[serde(skip)]
    pub no_color: bool,
}

/// The trends that the plan does not declare as times.
pub fn number_trends(plan: &loadr_config::TestPlan) -> BTreeSet<String> {
    let trends = plan
        .metrics
        .iter()
        .filter(|(_, metric)| MetricKind::from(metric.kind) == MetricKind::Trend && !metric.time);
    trends.map(|(name, _)| name.clone()).collect()
}

/// The statistics `wanted` of a trend.
fn chosen_stats(
    agg: &Aggregator,
    name: &str,
    tags: &[(String, String)],
    values: &AggValues,
    wanted: &[String],
) -> Vec<(String, f64)> {
    let value = |stat: &String| {
        let value = match loadr_config::parse_agg(stat).ok()? {
            loadr_config::Agg::Percentile(p) => agg.aggregate_selector_percentile(name, tags, p),
            stat => values.value_for(&stat, MetricKind::Trend),
        };
        Some((stat.clone(), value?))
    };
    wanted.iter().filter_map(value).collect()
}

/// The figures of one group or scenario.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SummarySection {
    /// `group` or `scenario`.
    pub kind: String,
    pub name: String,
    pub metrics: Vec<MetricSummary>,
    pub checks: Vec<CheckSummary>,
}

/// How `aborted` starts if the test ran to its end, but a script said that it failed.
pub const MARKED_FAILED: &str = "marked as failed by the script: ";

impl Summary {
    /// Build the summary from the final aggregator state.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        name: Option<String>,
        run_id: String,
        started_ms: u64,
        scenarios: Vec<String>,
        agg: &mut Aggregator,
        thresholds: Vec<ThresholdStatus>,
        aborted: Option<String>,
        timeline: Vec<TimelinePoint>,
        trend_stats: &[String],
    ) -> Summary {
        let snapshot = agg.snapshot();
        // Merge each metric across all tag sets.
        let metric_names: Vec<(String, MetricKind)> = {
            let mut seen = BTreeMap::new();
            for s in &snapshot.series {
                seen.entry(s.metric.clone()).or_insert(s.kind);
            }
            seen.into_iter().collect()
        };
        let metrics: Vec<MetricSummary> = metric_names
            .iter()
            .filter_map(|(m, _)| {
                agg.aggregate_selector(m, &[])
                    .map(|(kind, values)| MetricSummary {
                        metric: m.clone(),
                        kind,
                        agg: values,
                    })
            })
            .collect();

        let trends = metrics.iter().filter(|m| m.kind == MetricKind::Trend);
        let trend_stats = trends
            .filter(|_| !trend_stats.is_empty())
            .map(|m| {
                let values = chosen_stats(agg, &m.metric, &[], &m.agg, trend_stats);
                (m.metric.clone(), values)
            })
            .collect();

        // Check summaries from `checks` series tagged with `check`.
        let checks = check_summaries(snapshot.series.iter());

        let thresholds_passed = thresholds.iter().all(|t| t.passed);
        let ended_ms = crate::metrics::now_millis();
        Summary {
            name,
            run_id,
            started_ms,
            ended_ms,
            duration_secs: snapshot.elapsed_secs,
            scenarios,
            metrics,
            checks,
            thresholds,
            thresholds_passed,
            aborted,
            cause: None,
            snapshot,
            timeline,
            trend_stats,
            time_unit: None,
            sections: Vec::new(),
            numbers: BTreeSet::new(),
            selected: Vec::new(),
            no_color: false,
        }
    }

    /// Add the metrics that `thresholds` select by tag, with those that never had a
    /// value, and the requests that went as expected.
    pub fn select(
        &mut self,
        thresholds: &[CompiledThreshold],
        agg: &Aggregator,
        trend_stats: &[String],
    ) {
        let expected = MetricSelector {
            metric: "http_req_duration".to_string(),
            tags: vec![("expected_response".to_string(), "true".to_string())],
        };
        let selectors = thresholds.iter().map(|t| (&t.selector, t.empty));
        for (selector, empty) in selectors.chain([(&expected, None)]) {
            let name = selector.to_string();
            let mut known = self.metrics.iter().chain(&self.selected);
            if known.any(|m| m.metric == name) {
                continue;
            }
            let found = agg.aggregate_selector(&selector.metric, &selector.tags);
            let empty = empty.map(|kind| (kind, AggValues::default()));
            let Some((kind, values)) = found.or(empty) else {
                continue;
            };
            if kind == MetricKind::Trend && !trend_stats.is_empty() {
                let (metric, tags) = (&selector.metric, &selector.tags);
                let stats = match values.count {
                    0 => trend_stats.iter().map(|stat| (stat.clone(), 0.0)).collect(),
                    _ => chosen_stats(agg, metric, tags, &values, trend_stats),
                };
                self.trend_stats.insert(name.clone(), stats);
            }
            self.selected.push(MetricSummary {
                metric: name,
                kind,
                agg: values,
            });
        }
    }

    /// Add the figures of each group, and of each scenario if there are several.
    pub fn add_sections(&mut self, agg: &mut Aggregator) {
        for kind in ["group", "scenario"] {
            let series = &self.snapshot.series;
            let names = series.iter().filter_map(|s| s.tags.get(kind));
            let names: std::collections::BTreeSet<_> = names.cloned().collect();
            if kind == "scenario" && self.scenarios.len() < 2 {
                continue;
            }
            for name in names {
                if kind == "scenario" && !self.scenarios.contains(&name) {
                    continue;
                }
                let tags = [(kind.to_string(), name.clone())];
                let metrics = self.metrics.iter().filter_map(|m| {
                    let (kind, values) = agg.aggregate_selector(&m.metric, &tags)?;
                    Some(MetricSummary {
                        metric: m.metric.clone(),
                        kind,
                        agg: values,
                    })
                });
                let within = series.iter().filter(|s| s.tags.get(kind) == Some(&name));
                self.sections.push(SummarySection {
                    metrics: metrics.collect(),
                    checks: check_summaries(within),
                    kind: kind.to_string(),
                    name,
                });
            }
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// The `data` argument of a standalone script's `handleSummary()`.
    pub fn to_script_json(&self, setup_data: serde_json::Value) -> serde_json::Value {
        use serde_json::json;
        let mut metrics = serde_json::Map::new();
        for m in self.metrics.iter().chain(&self.selected) {
            let a = &m.agg;
            let passes = a.sum as u64;
            let z = |value: Option<f64>| value.unwrap_or(0.0);
            let (kind, values) = match m.kind {
                MetricKind::Trend => (
                    "trend",
                    json!({
                        "avg": z(a.avg), "min": z(a.min), "med": z(a.med), "max": z(a.max),
                        "p(90)": z(a.p90), "p(95)": z(a.p95), "p(99)": z(a.p99),
                        "p(99.9)": z(a.p999), "count": a.count,
                    }),
                ),
                MetricKind::Counter => (
                    "counter",
                    json!({ "count": a.sum, "rate": z(a.per_second) }),
                ),
                MetricKind::Rate => (
                    "rate",
                    json!({
                        "rate": z(a.rate),
                        "passes": passes,
                        "fails": a.count.saturating_sub(passes),
                    }),
                ),
                MetricKind::Gauge => (
                    "gauge",
                    json!({ "value": z(a.last), "min": z(a.min), "max": z(a.max) }),
                ),
            };
            let name = m.metric.split('{').next().unwrap_or_default();
            let contains = match (kind, name) {
                ("trend", name) if !self.is_number(name) => "time",
                (_, "data_sent" | "data_received") => "data",
                _ => "default",
            };
            let mut metric = json!({ "type": kind, "contains": contains, "values": values });
            if let Some(chosen) = self.trend_stats.get(&m.metric) {
                metric["values"] = chosen
                    .iter()
                    .map(|(stat, value)| (stat.clone(), json!(value)))
                    .collect::<serde_json::Map<_, _>>()
                    .into();
            }
            let thresholds: serde_json::Map<_, _> = self
                .thresholds
                .iter()
                .filter(|t| t.metric == m.metric)
                .map(|t| (t.expression.clone(), json!({ "ok": t.passed })))
                .collect();
            if !thresholds.is_empty() {
                metric["thresholds"] = thresholds.into();
            }
            metrics.insert(m.metric.clone(), metric);
        }
        let shown = match self.trend_stats.values().next() {
            Some(chosen) => chosen.iter().map(|(stat, _)| stat.as_str()).collect(),
            None => vec!["avg", "min", "med", "max", "p(90)", "p(95)"],
        };
        json!({
            "metrics": metrics,
            "root_group": self.group("", ""),
            "options": {
                "summaryTrendStats": shown,
                "summaryTimeUnit": self.time_unit.map_or("", |unit| unit.name()),
                "noColor": self.no_color,
            },
            "state": {
                "isStdOutTTY": std::io::stdout().is_terminal(),
                "isStdErrTTY": std::io::stderr().is_terminal(),
                "testRunDurationMs": self.duration_secs * 1000.0,
            },
            "setup_data": setup_data,
        })
    }

    /// The group at `path` with its checks and the groups in it.
    fn group(&self, name: &str, path: &str) -> serde_json::Value {
        use serde_json::json;
        let series = &self.snapshot.series;
        let place = |s: &SeriesSnapshot| s.tags.get("group").cloned().unwrap_or_default();
        let checks = check_summaries(series.iter().filter(|s| place(s) == path));
        let checks = checks.into_iter().map(|c| {
            let path = format!("{path}::{}", c.name);
            json!({
                "name": c.name, "path": path, "id": path,
                "passes": c.passes, "fails": c.fails,
            })
        });
        let within = format!("{path}::");
        let names = series.iter().filter_map(|s| {
            let place = place(s);
            let below = place.strip_prefix(&within)?.split("::").next()?;
            Some(below.to_string())
        });
        let names: BTreeSet<String> = names.collect();
        let groups = names.iter();
        let groups = groups.map(|name| self.group(name, &format!("{within}{name}")));
        json!({
            "name": name, "path": path, "id": path,
            "groups": groups.collect::<Vec<_>>(), "checks": checks.collect::<Vec<_>>(),
        })
    }

    /// Whether the trend `name` is a plain number, not a time.
    fn is_number(&self, name: &str) -> bool {
        let mut builtin = crate::metrics::BUILTIN_METRIC_DEFS.iter();
        self.numbers.contains(name) || builtin.any(|(known, _, time)| *known == name && !time)
    }

    /// Why the run did not just end, for people.
    fn ended_by(&self) -> Option<String> {
        let reason = self.aborted.as_ref()?;
        Some(match self.cause {
            Some(Cause::MarkedFailed) => format!("run {reason}"),
            Some(Cause::Script | Cause::TeardownTimeout) => reason.clone(),
            _ => format!("run aborted: {reason}"),
        })
    }

    /// The exit code of `loadr run`.
    pub fn exit_code(&self) -> i32 {
        match self.cause {
            Some(cause) => cause as i32,
            None if self.aborted.is_some() => 1,
            None if self.thresholds_passed => 0,
            None => Cause::Thresholds as i32,
        }
    }

    /// Console summary rendering (plain text; the CLI adds color).
    pub fn render_console(&self) -> String {
        let mut out = String::new();
        let title = self.name.as_deref().unwrap_or("loadr test");
        out.push_str(&format!(
            "\n  {} — {} scenario(s), {:.1}s\n\n",
            title,
            self.scenarios.len(),
            self.duration_secs
        ));
        if let Some(reason) = self.ended_by() {
            out.push_str(&format!("  ! {reason}\n\n"));
        }

        self.render_metrics(
            &self.metrics,
            &self.checks,
            Some(&self.trend_stats),
            &mut out,
        );
        for section in &self.sections {
            out.push_str(&format!("\n  {} {}\n\n", section.kind, section.name));
            self.render_metrics(&section.metrics, &section.checks, None, &mut out);
        }

        if !self.thresholds.is_empty() {
            out.push_str("\n  thresholds:\n");
            for t in &self.thresholds {
                let mark = if t.passed { "✓" } else { "✗" };
                let observed = t
                    .observed
                    .map(|v| format!("{v:.2}"))
                    .unwrap_or_else(|| "no samples".to_string());
                out.push_str(&format!(
                    "    {mark} {}: {} (observed: {})\n",
                    t.metric, t.expression, observed
                ));
            }
        }
        out.push('\n');
        out
    }

    fn render_metrics(
        &self,
        metrics: &[MetricSummary],
        checks: &[CheckSummary],
        trend_stats: Option<&BTreeMap<String, Vec<(String, f64)>>>,
        out: &mut String,
    ) {
        // Checks first.
        if !checks.is_empty() {
            let total_pass: u64 = checks.iter().map(|c| c.passes).sum();
            let total_fail: u64 = checks.iter().map(|c| c.fails).sum();
            let pct = if total_pass + total_fail > 0 {
                100.0 * total_pass as f64 / (total_pass + total_fail) as f64
            } else {
                100.0
            };
            out.push_str(&format!(
                "  checks{} {:>6.2}% — ✓ {} ✗ {}\n",
                dots("checks"),
                pct,
                total_pass,
                total_fail
            ));
            for c in checks {
                let mark = if c.fails == 0 { "✓" } else { "✗" };
                out.push_str(&format!(
                    "    {mark} {} ({} / {})\n",
                    c.name,
                    c.passes,
                    c.passes + c.fails
                ));
            }
            out.push('\n');
        }

        for m in metrics {
            if m.metric == "checks" {
                continue;
            }
            let number = |v: Option<f64>| v.map_or("-".to_string(), fmt_num);
            let is_score = self.is_number(&m.metric);
            let fmt = |v| {
                if is_score {
                    number(v)
                } else {
                    fmt_ms(v, self.time_unit)
                }
            };
            let chosen = trend_stats.and_then(|stats| stats.get(&m.metric));
            let line = match m.kind {
                MetricKind::Trend if chosen.is_some() => {
                    let stats = chosen.into_iter().flatten().map(|(stat, value)| {
                        let count = stat == "count";
                        let value = Some(*value);
                        format!("{stat}={}", if count { number(value) } else { fmt(value) })
                    });
                    stats.collect::<Vec<_>>().join(" ")
                }
                MetricKind::Trend => format!(
                    "avg={} min={} med={} max={} p(90)={} p(95)={} p(99)={}",
                    fmt(m.agg.avg),
                    fmt(m.agg.min),
                    fmt(m.agg.med),
                    fmt(m.agg.max),
                    fmt(m.agg.p90),
                    fmt(m.agg.p95),
                    fmt(m.agg.p99),
                ),
                MetricKind::Counter => format!(
                    "{} ({}/s)",
                    fmt_num(m.agg.sum),
                    fmt_num(m.agg.per_second.unwrap_or(0.0))
                ),
                MetricKind::Rate => format!(
                    "{:.2}% — ✓ {} ✗ {}",
                    m.agg.rate.unwrap_or(0.0) * 100.0,
                    m.agg.sum as u64,
                    m.agg.count - m.agg.sum as u64
                ),
                MetricKind::Gauge => format!(
                    "value={} min={} max={}",
                    fmt_num(m.agg.last.unwrap_or(0.0)),
                    fmt_num(m.agg.min.unwrap_or(0.0)),
                    fmt_num(m.agg.max.unwrap_or(0.0))
                ),
            };
            out.push_str(&format!("  {}{} {}\n", m.metric, dots(&m.metric), line));
        }
    }

    /// Render the run as a JUnit XML report.
    ///
    /// Each threshold and each check becomes a `<testcase>`, grouped into a
    /// `thresholds` and a `checks` `<testsuite>`. A failed threshold, a check
    /// with any failures, and an aborted run each emit a `<failure>`. This is the
    /// shape every CI test reporter (GitHub Actions, GitLab, Jenkins, Bamboo)
    /// understands, so a loadr run drops straight into a pipeline's test panel.
    pub fn render_junit(&self) -> String {
        let suite_name = self.name.as_deref().unwrap_or("loadr test");
        let time = format!("{:.3}", self.duration_secs);

        // Thresholds suite: one testcase per threshold.
        let mut threshold_cases = String::new();
        let mut threshold_failures = 0u64;
        for t in &self.thresholds {
            let observed = t
                .observed
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "no samples".to_string());
            let name = format!("{}: {}", t.metric, t.expression);
            if t.passed {
                threshold_cases.push_str(&format!(
                    "    <testcase name=\"{}\" classname=\"threshold\"/>\n",
                    xml_escape(&name)
                ));
            } else {
                threshold_failures += 1;
                let msg = format!("threshold {} failed (observed: {})", t.expression, observed);
                threshold_cases.push_str(&format!(
                    "    <testcase name=\"{}\" classname=\"threshold\">\n      <failure message=\"{}\"/>\n    </testcase>\n",
                    xml_escape(&name),
                    xml_escape(&msg)
                ));
            }
        }

        // Checks suite: one testcase per named check.
        let mut check_cases = String::new();
        let mut check_failures = 0u64;
        for c in &self.checks {
            let total = c.passes + c.fails;
            if c.fails == 0 {
                check_cases.push_str(&format!(
                    "    <testcase name=\"{}\" classname=\"check\"/>\n",
                    xml_escape(&c.name)
                ));
            } else {
                check_failures += 1;
                let msg = format!("{} of {} checks failed", c.fails, total);
                check_cases.push_str(&format!(
                    "    <testcase name=\"{}\" classname=\"check\">\n      <failure message=\"{}\"/>\n    </testcase>\n",
                    xml_escape(&c.name),
                    xml_escape(&msg)
                ));
            }
        }

        // A run-level testcase that fails when the run was aborted, so a crash or
        // abort_on_fail never reports as an all-green suite.
        let (run_case, run_failures) = match &self.ended_by() {
            Some(reason) => (
                format!(
                    "    <testcase name=\"run completed\" classname=\"run\">\n      <failure message=\"{}\"/>\n    </testcase>\n",
                    xml_escape(reason)
                ),
                1u64,
            ),
            None => (
                "    <testcase name=\"run completed\" classname=\"run\"/>\n".to_string(),
                0u64,
            ),
        };

        let threshold_total = self.thresholds.len() as u64;
        let check_total = self.checks.len() as u64;
        let total_tests = threshold_total + check_total + 1;
        let total_failures = threshold_failures + check_failures + run_failures;

        let mut out = String::new();
        out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        out.push_str(&format!(
            "<testsuites name=\"loadr: {}\" tests=\"{}\" failures=\"{}\" time=\"{}\">\n",
            xml_escape(suite_name),
            total_tests,
            total_failures,
            time
        ));
        out.push_str(&format!(
            "  <testsuite name=\"thresholds\" tests=\"{}\" failures=\"{}\" time=\"{}\">\n{}  </testsuite>\n",
            threshold_total, threshold_failures, time, threshold_cases
        ));
        out.push_str(&format!(
            "  <testsuite name=\"checks\" tests=\"{}\" failures=\"{}\" time=\"{}\">\n{}  </testsuite>\n",
            check_total, check_failures, time, check_cases
        ));
        out.push_str(&format!(
            "  <testsuite name=\"run\" tests=\"1\" failures=\"{}\" time=\"{}\">\n{}  </testsuite>\n",
            run_failures, time, run_case
        ));
        out.push_str("</testsuites>\n");
        out
    }
}

/// Escape the five XML special characters for safe attribute/text content.
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

fn dots(name: &str) -> String {
    let width = 30usize.saturating_sub(name.len());
    format!("{}:", ".".repeat(width.max(2)))
}

/// Passes and fails of each check in `series`.
fn check_summaries<'a>(
    series: impl Iterator<Item = &'a crate::aggregate::SeriesSnapshot>,
) -> Vec<CheckSummary> {
    let mut checks: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for s in series.filter(|s| s.metric == "checks") {
        let name = s.tags.get("check").cloned();
        let name = name.unwrap_or_else(|| "unnamed".to_string());
        let entry = checks.entry(name).or_insert((0, 0));
        let passes = s.agg.sum as u64;
        entry.0 += passes;
        entry.1 += s.agg.count - passes;
    }
    let checks = checks.into_iter();
    checks
        .map(|(name, (passes, fails))| CheckSummary {
            name,
            passes,
            fails,
        })
        .collect()
}

fn fmt_ms(v: Option<f64>, unit: Option<loadr_config::TimeUnit>) -> String {
    use loadr_config::TimeUnit;
    match v {
        None => "-".to_string(),
        Some(ms) if unit == Some(TimeUnit::S) => format!("{:.2}s", ms / 1000.0),
        Some(ms) if unit == Some(TimeUnit::Ms) => format!("{ms:.2}ms"),
        Some(ms) if unit == Some(TimeUnit::Us) => format!("{:.2}µs", ms * 1000.0),
        Some(ms) if ms >= 1000.0 => format!("{:.2}s", ms / 1000.0),
        Some(ms) if ms >= 1.0 => format!("{ms:.2}ms"),
        Some(ms) => format!("{:.0}µs", ms * 1000.0),
    }
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v:.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{now_millis, Sample, Tags};
    use std::sync::Arc;

    fn build_summary() -> Summary {
        build_with(&[])
    }

    fn build_with(trend_stats: &[String]) -> Summary {
        let mut agg = Aggregator::new();
        let mut tags = Tags::new();
        tags.insert("check".into(), "status is 200".into());
        let tags = Arc::new(tags);
        for i in 0..10 {
            agg.record(&Sample {
                metric: Arc::from("checks"),
                kind: MetricKind::Rate,
                value: if i < 9 { 1.0 } else { 0.0 },
                tags: tags.clone(),
                timestamp_ms: now_millis(),
            });
            agg.record(&Sample {
                metric: Arc::from("http_req_duration"),
                kind: MetricKind::Trend,
                value: 10.0 + i as f64,
                tags: Arc::new(Tags::new()),
                timestamp_ms: now_millis(),
            });
        }
        Summary::build(
            Some("demo".into()),
            "run-1".into(),
            now_millis(),
            vec!["default".into()],
            &mut agg,
            vec![ThresholdStatus {
                metric: "http_req_duration".into(),
                expression: "p(95)<400".into(),
                observed: Some(18.0),
                passed: true,
                abort_on_fail: false,
            }],
            None,
            Vec::new(),
            trend_stats,
        )
    }

    #[test]
    fn shows_the_chosen_statistics() {
        let s = build_with(&["max".into(), "p(50)".into(), "count".into()]);
        let stats = &s.trend_stats["http_req_duration"];
        assert_eq!(stats[0], ("max".to_string(), 19.0));
        assert!((13.0..16.0).contains(&stats[1].1), "{stats:?}");
        assert_eq!(stats[2].1, 10.0);
        assert!(!s.trend_stats.contains_key("checks"));
        let text = s.render_console();
        let line = text.lines().find(|l| l.contains("http_req_duration..."));
        let line = line.expect("line");
        assert!(line.contains("max=19.00ms p(50)=1"), "{line}");
        assert!(line.ends_with("count=10"), "{line}");
        let values =
            &s.to_script_json(serde_json::Value::Null)["metrics"]["http_req_duration"]["values"];
        assert_eq!(values.as_object().map(|v| v.len()), Some(3));
    }

    #[test]
    fn builds_checks_and_metrics() {
        let s = build_summary();
        assert_eq!(s.checks.len(), 1);
        assert_eq!(s.checks[0].passes, 9);
        assert_eq!(s.checks[0].fails, 1);
        assert!(s.thresholds_passed);
        assert!(s
            .metrics
            .iter()
            .any(|m| m.metric == "http_req_duration" && m.agg.count == 10));
    }

    #[test]
    fn console_render_contains_key_lines() {
        let s = build_summary();
        let text = s.render_console();
        assert!(text.contains("checks"));
        assert!(text.contains("✓ 9 ✗ 1"));
        assert!(text.contains("http_req_duration"));
        assert!(text.contains("p(95)<400"));
        assert!(text.contains("✓ http_req_duration"));
    }

    #[test]
    fn junit_render_passing_threshold_and_run() {
        let s = build_summary();
        let xml = s.render_junit();
        assert!(xml.starts_with("<?xml version=\"1.0\""));
        assert!(xml.contains("<testsuites name=\"loadr: demo\""));
        // 1 threshold + 1 check + 1 run testcase; the check has 1 failing sample.
        assert!(xml.contains("tests=\"3\" failures=\"1\""));
        // Passing threshold and completed run are self-closing (no failure).
        assert!(xml.contains(
            "<testcase name=\"http_req_duration: p(95)&lt;400\" classname=\"threshold\"/>"
        ));
        assert!(xml.contains("<testcase name=\"run completed\" classname=\"run\"/>"));
        // The check with one failed sample reports a failure.
        assert!(xml.contains("<testcase name=\"status is 200\" classname=\"check\">"));
        assert!(xml.contains("1 of 10 checks failed"));
    }

    #[test]
    fn junit_render_marks_failures_and_escapes() {
        let mut agg = Aggregator::new();
        let mut tags = Tags::new();
        tags.insert("check".into(), "body has <tag> & \"quote\"".into());
        let tags = Arc::new(tags);
        for i in 0..10 {
            agg.record(&Sample {
                metric: Arc::from("checks"),
                kind: MetricKind::Rate,
                value: if i < 6 { 1.0 } else { 0.0 },
                tags: tags.clone(),
                timestamp_ms: now_millis(),
            });
        }
        let s = Summary::build(
            Some("esc & <test>".into()),
            "run-2".into(),
            now_millis(),
            vec!["default".into()],
            &mut agg,
            vec![ThresholdStatus {
                metric: "http_req_failed".into(),
                expression: "rate<0.01".into(),
                observed: Some(0.4),
                passed: false,
                abort_on_fail: false,
            }],
            Some("threshold rate<0.01 crossed".into()),
            Vec::new(),
            &[],
        );
        let xml = s.render_junit();
        // 1 threshold + 1 check + 1 run, all three failing.
        assert!(xml.contains("tests=\"3\" failures=\"3\""));
        assert!(xml.contains("<testsuites name=\"loadr: esc &amp; &lt;test&gt;\""));
        assert!(xml.contains("body has &lt;tag&gt; &amp; &quot;quote&quot;"));
        assert!(xml.contains("4 of 10 checks failed"));
        assert!(xml.contains("threshold rate&lt;0.01 failed (observed: 0.40)"));
        assert!(xml.contains("run aborted: threshold rate&lt;0.01 crossed"));
    }

    #[test]
    fn json_round_trip() {
        let s = build_summary();
        let json = s.to_json();
        let back: Summary = serde_json::from_value(json).expect("round trip");
        assert_eq!(back.run_id, "run-1");
        assert_eq!(back.checks.len(), 1);
    }

    #[test]
    fn timeline_point_from_snapshot() {
        let mut agg = Aggregator::new();
        for i in 0..20 {
            agg.record(&Sample {
                metric: Arc::from("http_reqs"),
                kind: MetricKind::Counter,
                value: 1.0,
                tags: Arc::new(Tags::new()),
                timestamp_ms: now_millis(),
            });
            agg.record(&Sample {
                metric: Arc::from("http_req_duration"),
                kind: MetricKind::Trend,
                value: 10.0 + i as f64,
                tags: Arc::new(Tags::new()),
                timestamp_ms: now_millis(),
            });
            agg.record(&Sample {
                metric: Arc::from("http_req_failed"),
                kind: MetricKind::Rate,
                value: if i % 4 == 0 { 1.0 } else { 0.0 },
                tags: Arc::new(Tags::new()),
                timestamp_ms: now_millis(),
            });
        }
        agg.record(&Sample {
            metric: Arc::from("vus"),
            kind: MetricKind::Gauge,
            value: 5.0,
            tags: Arc::new(Tags::new()),
            timestamp_ms: now_millis(),
        });
        let snap = agg.snapshot();
        let p = TimelinePoint::from_snapshot(&snap);
        assert!(p.rps > 0.0, "rps should be positive");
        assert_eq!(p.active_vus, 5.0);
        // 5 of 20 requests failed → 25%.
        assert!((p.error_rate - 0.25).abs() < 1e-9, "err={}", p.error_rate);
        assert!(p.latency_p95.unwrap() >= p.latency_p50.unwrap());
        assert!(p.latency_avg.unwrap() > 0.0);
    }

    #[test]
    fn timeline_counts_plugin_protocol_requests() {
        // A plugin-only run emits `<family>_reqs` / `<family>_req_duration`,
        // never `http_reqs`. The timeline must still report real throughput and
        // latency. Regression: live/report RPS used to be hardcoded to
        // http_reqs, so plugin runs showed 0 RPS while saturated.
        let mut agg = Aggregator::new();
        for i in 0..15 {
            agg.record(&Sample {
                metric: Arc::from("mongo_reqs"),
                kind: MetricKind::Counter,
                value: 1.0,
                tags: Arc::new(Tags::new()),
                timestamp_ms: now_millis(),
            });
            agg.record(&Sample {
                metric: Arc::from("mongo_req_duration"),
                kind: MetricKind::Trend,
                value: 5.0 + i as f64,
                tags: Arc::new(Tags::new()),
                timestamp_ms: now_millis(),
            });
        }
        let snap = agg.snapshot();
        assert_eq!(
            snap.interval_request_count(),
            15,
            "rollup should count plugin _reqs families"
        );
        let p = TimelinePoint::from_snapshot(&snap);
        assert!(p.rps > 0.0, "plugin rps should be positive, got {}", p.rps);
        assert!(
            p.latency_p95.unwrap() > 0.0,
            "plugin latency should be reported"
        );
    }

    #[test]
    fn timeline_survives_round_trip() {
        let mut s = build_summary();
        s.timeline = vec![TimelinePoint {
            elapsed_secs: 1.0,
            rps: 10.0,
            iterations_ps: 4.0,
            active_vus: 3.0,
            error_rate: 0.1,
            latency_avg: Some(12.0),
            latency_p50: Some(10.0),
            latency_p95: Some(40.0),
            latency_p99: None,
            external: BTreeMap::new(),
        }];
        let back: Summary = serde_json::from_value(s.to_json()).expect("round trip");
        assert_eq!(back.timeline.len(), 1);
        assert_eq!(back.timeline[0].rps, 10.0);
        assert_eq!(back.timeline[0].latency_p99, None);
    }

    /// What scripts read: groups in groups, metrics by tag and those without a value.
    #[test]
    fn script_data_has_groups_and_selected_metrics() {
        let mut agg = Aggregator::new();
        let mut record = |metric: &str, kind, value, tags: &[(&str, &str)]| {
            let tags = tags.iter().map(|(k, v)| (k.to_string(), v.to_string()));
            agg.record(&Sample {
                metric: Arc::from(metric),
                kind,
                value,
                tags: Arc::new(tags.collect::<Tags>()),
                timestamp_ms: now_millis(),
            });
        };
        let (rate, trend) = (MetricKind::Rate, MetricKind::Trend);
        record("checks", rate, 1.0, &[("check", "a")]);
        record("checks", rate, 0.0, &[("check", "a"), ("group", "::x::y")]);
        record("group_duration", trend, 2.0, &[("group", "::empty")]);
        record("size", trend, 5.0, &[("kind", "big")]);
        record("size", trend, 1.0, &[]);
        let plan: loadr_config::TestPlan = serde_yaml::from_str(
            "js: { standalone: true }
metrics: { size: { kind: trend }, late: { kind: trend, time: true } }
thresholds:
  'size{kind:big}': ['max<9']
  'late': ['avg<1', 'avg>1']
  'http_reqs{x:y}': ['rate>1']
  'http_req_failed': ['rate>1']
",
        )
        .expect("plan");
        let mut thresholds = crate::thresholds::compile_thresholds(&plan.thresholds).expect("ok");
        crate::thresholds::count_nothing_as_zero(&mut thresholds, &plan);
        let statuses = crate::thresholds::evaluate_final(&thresholds, &agg);
        let passed: Vec<bool> = statuses.iter().map(|status| status.passed).collect();
        assert_eq!(passed, [true, true, false, false, true]);

        let wanted = ["max".to_string(), "p(50)".to_string()];
        let none = (Vec::new(), None, Vec::new());
        let mut summary = Summary::build(
            None,
            String::new(),
            0,
            none.0,
            &mut agg,
            statuses,
            none.1,
            none.2,
            &wanted,
        );
        summary.numbers = number_trends(&plan);
        summary.select(&thresholds, &agg, &wanted);
        assert!(summary.render_console().contains("max=5 p(50)="));
        let data = summary.to_script_json(serde_json::Value::Null);
        let big = &data["metrics"]["size{kind:big}"];
        assert_eq!(
            (&big["contains"], &big["values"]["max"]),
            (&"default".into(), &5.0.into())
        );
        assert_eq!(big["thresholds"]["max<9"]["ok"], true);
        let late = &data["metrics"]["late"];
        assert_eq!(
            (&late["contains"], &late["values"]["max"]),
            (&"time".into(), &0.0.into())
        );
        assert_eq!(data["metrics"]["http_reqs{x:y}"]["values"]["rate"], 0.0);
        let root = &data["root_group"];
        assert_eq!(root["checks"][0]["passes"], 1);
        assert_eq!(root["groups"][0]["name"], "empty");
        let inner = &root["groups"][1]["groups"][0];
        assert_eq!(
            (&inner["path"], &inner["checks"][0]["fails"]),
            (&"::x::y".into(), &1.into())
        );
    }
}
