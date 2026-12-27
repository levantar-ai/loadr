//! The aggregator: turns the sample stream into live snapshots, threshold
//! inputs, end-of-run summaries, and mergeable deltas for distributed mode.
//!
//! Trends use HDR histograms (3 significant figures, auto-resize). Distributed
//! aggregation merges histograms — percentiles are computed only after merging.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hdrhistogram::serialization::{Deserializer as HdrDeserializer, Serializer as _, V2Serializer};
use hdrhistogram::Histogram;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::metrics::{now_millis, MetricKind, Sample, Tags};

/// Trend values are stored ×1000 in the histogram (3 decimal places).
const TREND_SCALE: f64 = 1000.0;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SeriesKey {
    metric: Arc<str>,
    tags: Arc<Tags>,
}

#[derive(Debug)]
enum SeriesData {
    Counter {
        total: f64,
        flushed: f64,
    },
    Gauge {
        last: f64,
        min: f64,
        max: f64,
        seq: u64,
    },
    Rate {
        passes: u64,
        total: u64,
        flushed_passes: u64,
        flushed_total: u64,
    },
    Trend {
        hist: Histogram<u64>,
        /// Delta histogram since the last `take_delta` (distributed mode).
        delta_hist: Histogram<u64>,
        sum: f64,
        count: u64,
        min: f64,
        max: f64,
    },
}

#[derive(Debug)]
struct Series {
    kind: MetricKind,
    data: SeriesData,
    /// Counter total at the last snapshot, for interval rates.
    snap_counter: f64,
    snap_count: u64,
}

fn new_histogram() -> Histogram<u64> {
    // 3 significant figures, auto-resizing. `new` only fails for sigfig > 5.
    let mut h = Histogram::<u64>::new(3).unwrap_or_else(|_| Histogram::<u64>::new(2).expect("hdr"));
    h.auto(true);
    h
}

impl Series {
    fn new(kind: MetricKind) -> Self {
        let data = match kind {
            MetricKind::Counter => SeriesData::Counter {
                total: 0.0,
                flushed: 0.0,
            },
            MetricKind::Gauge => SeriesData::Gauge {
                last: 0.0,
                min: f64::INFINITY,
                max: f64::NEG_INFINITY,
                seq: 0,
            },
            MetricKind::Rate => SeriesData::Rate {
                passes: 0,
                total: 0,
                flushed_passes: 0,
                flushed_total: 0,
            },
            MetricKind::Trend => SeriesData::Trend {
                hist: new_histogram(),
                delta_hist: new_histogram(),
                sum: 0.0,
                count: 0,
                min: f64::INFINITY,
                max: f64::NEG_INFINITY,
            },
        };
        Series {
            kind,
            data,
            snap_counter: 0.0,
            snap_count: 0,
        }
    }

    fn record(&mut self, value: f64, seq: u64) {
        match &mut self.data {
            SeriesData::Counter { total, .. } => *total += value,
            SeriesData::Gauge {
                last,
                min,
                max,
                seq: gseq,
            } => {
                *last = value;
                *min = min.min(value);
                *max = max.max(value);
                *gseq = seq;
            }
            SeriesData::Rate { passes, total, .. } => {
                *total += 1;
                if value != 0.0 {
                    *passes += 1;
                }
            }
            SeriesData::Trend {
                hist,
                delta_hist,
                sum,
                count,
                min,
                max,
            } => {
                let scaled = (value * TREND_SCALE).round().max(0.0) as u64;
                // auto-resize histograms only fail on overflow of u64 range
                let _ = hist.record(scaled);
                let _ = delta_hist.record(scaled);
                *sum += value;
                *count += 1;
                *min = min.min(value);
                *max = max.max(value);
            }
        }
    }
}

/// Aggregated values for one series (or a merged selector view).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AggValues {
    pub count: u64,
    pub sum: f64,
    pub avg: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub med: Option<f64>,
    pub p90: Option<f64>,
    pub p95: Option<f64>,
    pub p99: Option<f64>,
    pub p999: Option<f64>,
    /// Rate metrics: pass fraction in [0,1].
    pub rate: Option<f64>,
    /// Gauges: last value.
    pub last: Option<f64>,
    /// Counters and rate-of-events: per-second rate over the whole run.
    pub per_second: Option<f64>,
}

impl AggValues {
    /// Look up the aggregation a threshold expression asks for.
    pub fn value_for(&self, agg: &loadr_config::Agg, kind: MetricKind) -> Option<f64> {
        use loadr_config::Agg;
        match agg {
            Agg::Avg => self.avg,
            Agg::Min => self.min,
            Agg::Max => self.max,
            Agg::Med => self.med,
            Agg::Percentile(p) => match *p {
                p if (p - 90.0).abs() < 1e-9 => self.p90,
                p if (p - 95.0).abs() < 1e-9 => self.p95,
                p if (p - 99.0).abs() < 1e-9 => self.p99,
                p if (p - 99.9).abs() < 1e-9 => self.p999,
                // Other percentiles are resolved during evaluation against the
                // merged histogram (see Aggregator::aggregate_selector_percentile).
                _ => None,
            },
            // SLO expressions resolve to the equivalent percentile lookup
            // (slo(99.9%) -> p99.9; slo(50%) -> median). thresholds::evaluate
            // resolves before calling here; this arm keeps the match total.
            Agg::Slo(n) => match *n {
                n if (n - 50.0).abs() < 1e-9 => self.med,
                n if (n - 90.0).abs() < 1e-9 => self.p90,
                n if (n - 95.0).abs() < 1e-9 => self.p95,
                n if (n - 99.0).abs() < 1e-9 => self.p99,
                n if (n - 99.9).abs() < 1e-9 => self.p999,
                _ => None,
            },
            Agg::Rate => match kind {
                MetricKind::Rate => self.rate,
                _ => self.per_second,
            },
            Agg::Count => Some(if kind == MetricKind::Counter {
                self.sum
            } else {
                self.count as f64
            }),
            Agg::Value => self.last,
        }
    }
}

/// Snapshot of one series.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeriesSnapshot {
    pub metric: String,
    pub kind: MetricKind,
    pub tags: Tags,
    pub agg: AggValues,
    /// Events recorded since the previous snapshot (for live RPS displays).
    pub interval_count: u64,
    /// Counter increase since the previous snapshot.
    pub interval_sum: f64,
}

/// A point-in-time view of every series.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub timestamp_ms: u64,
    pub elapsed_secs: f64,
    /// Seconds since the previous snapshot (interval_* values cover this window).
    pub interval_secs: f64,
    pub series: Vec<SeriesSnapshot>,
}

impl Snapshot {
    /// Find a series by metric name with no tags or any tags (first match).
    pub fn find(&self, metric: &str) -> Option<&SeriesSnapshot> {
        self.series.iter().find(|s| s.metric == metric)
    }

    /// Sum interval counts across all series of a metric (e.g. live RPS).
    pub fn interval_count(&self, metric: &str) -> u64 {
        self.series
            .iter()
            .filter(|s| s.metric == metric)
            .map(|s| s.interval_count)
            .sum()
    }

    /// Sum interval counts across *every* request-counter series — any metric
    /// whose name ends in `_reqs` (`http_reqs`, `grpc_reqs`, and plugin
    /// families like `mongo_reqs` / `goecho_reqs`). Used for live and timeline
    /// throughput so non-HTTP protocols aren't reported as zero RPS.
    pub fn interval_request_count(&self) -> u64 {
        self.series
            .iter()
            .filter(|s| s.metric.ends_with("_reqs"))
            .map(|s| s.interval_count)
            .sum()
    }
}

/// Serializable, mergeable delta for distributed aggregation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeriesDelta {
    pub metric: String,
    pub kind: MetricKind,
    pub tags: Tags,
    pub data: SeriesDeltaData,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeriesDeltaData {
    Counter {
        delta: f64,
    },
    Gauge {
        last: f64,
        min: f64,
        max: f64,
    },
    Rate {
        passes: u64,
        total: u64,
    },
    /// HDR histogram, V2 encoding, base64; plus float min/max/sum for exactness.
    Trend {
        hdr_b64: String,
        sum: f64,
        count: u64,
        min: f64,
        max: f64,
    },
}

/// A batch of series deltas (one flush interval from one agent).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MetricsDelta {
    pub series: Vec<SeriesDelta>,
}

/// Keeps the addresses it is found by alive, so that they stay unique.
struct Recent {
    tags: Arc<Tags>,
    /// Metric and its position in `Aggregator::series`.
    series: Vec<(Arc<str>, usize)>,
}

/// Tag sets to remember. Runs with a new tag set per request never reuse one.
const MAX_RECENT: usize = 16_384;

/// The aggregator.
pub struct Aggregator {
    series: IndexMap<SeriesKey, Series>,
    /// Series of the tag sets seen lately, by the tag set's address: comparing
    /// every tag of every sample is slow, and VUs reuse their tag sets.
    recent: HashMap<usize, Recent>,
    start: Instant,
    last_snapshot: Instant,
    seq: u64,
}

impl Default for Aggregator {
    fn default() -> Self {
        Self::new()
    }
}

impl Aggregator {
    pub fn new() -> Self {
        Aggregator {
            series: IndexMap::new(),
            recent: HashMap::new(),
            start: Instant::now(),
            last_snapshot: Instant::now(),
            seq: 0,
        }
    }

    pub fn record(&mut self, sample: &Sample) {
        let values = [(&sample.metric, sample.kind, sample.value)];
        self.record_all(&sample.tags, values.into_iter());
    }

    /// Record values that share one tag set.
    pub fn record_all<'a>(
        &mut self,
        tags: &Arc<Tags>,
        values: impl Iterator<Item = (&'a Arc<str>, MetricKind, f64)>,
    ) {
        let address = Arc::as_ptr(tags) as usize;
        if self.recent.len() >= MAX_RECENT && !self.recent.contains_key(&address) {
            self.recent.clear();
        }
        let recent = self.recent.entry(address).or_insert_with(|| Recent {
            tags: Arc::clone(tags),
            series: Vec::new(),
        });
        for (metric, kind, value) in values {
            self.seq += 1;
            let known = recent.series.iter().find(|(m, _)| m == metric);
            let index = match known {
                Some((_, index)) => *index,
                None => {
                    let entry = self.series.entry(SeriesKey {
                        metric: Arc::clone(metric),
                        tags: Arc::clone(&recent.tags),
                    });
                    let index = entry.index();
                    entry.or_insert_with(|| Series::new(kind));
                    recent.series.push((Arc::clone(metric), index));
                    index
                }
            };
            self.series[index].record(value, self.seq);
        }
    }

    /// Count the test's time from now on; what was recorded so far stays.
    pub fn start_clock(&mut self) {
        self.start = Instant::now();
        self.last_snapshot = self.start;
    }

    pub fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    fn agg_values(series: &Series, elapsed_secs: f64) -> AggValues {
        let mut out = AggValues::default();
        match &series.data {
            SeriesData::Counter { total, .. } => {
                out.sum = *total;
                out.count = *total as u64;
                if elapsed_secs > 0.0 {
                    out.per_second = Some(*total / elapsed_secs);
                }
            }
            SeriesData::Gauge { last, min, max, .. } => {
                out.last = Some(*last);
                out.min = min.is_finite().then_some(*min);
                out.max = max.is_finite().then_some(*max);
                out.count = 1;
            }
            SeriesData::Rate { passes, total, .. } => {
                out.count = *total;
                out.sum = *passes as f64;
                if *total > 0 {
                    out.rate = Some(*passes as f64 / *total as f64);
                }
                if elapsed_secs > 0.0 {
                    out.per_second = Some(*total as f64 / elapsed_secs);
                }
            }
            SeriesData::Trend {
                hist,
                sum,
                count,
                min,
                max,
                ..
            } => {
                out.count = *count;
                out.sum = *sum;
                if *count > 0 {
                    out.avg = Some(*sum / *count as f64);
                    out.min = Some(*min);
                    out.max = Some(*max);
                    out.med = Some(hist.value_at_quantile(0.5) as f64 / TREND_SCALE);
                    out.p90 = Some(hist.value_at_quantile(0.90) as f64 / TREND_SCALE);
                    out.p95 = Some(hist.value_at_quantile(0.95) as f64 / TREND_SCALE);
                    out.p99 = Some(hist.value_at_quantile(0.99) as f64 / TREND_SCALE);
                    out.p999 = Some(hist.value_at_quantile(0.999) as f64 / TREND_SCALE);
                }
                if elapsed_secs > 0.0 {
                    out.per_second = Some(*count as f64 / elapsed_secs);
                }
            }
        }
        out
    }

    /// Produce a snapshot and roll the interval window.
    pub fn snapshot(&mut self) -> Snapshot {
        let elapsed = self.start.elapsed().as_secs_f64();
        let interval = self.last_snapshot.elapsed().as_secs_f64();
        self.last_snapshot = Instant::now();
        let mut out = Vec::with_capacity(self.series.len());
        for (key, series) in self.series.iter_mut() {
            let agg = Self::agg_values(series, elapsed);
            let (interval_count, interval_sum) = match &series.data {
                SeriesData::Counter { total, .. } => {
                    let d = *total - series.snap_counter;
                    series.snap_counter = *total;
                    (d.max(0.0) as u64, d)
                }
                SeriesData::Rate { total, .. } => {
                    let d = total.saturating_sub(series.snap_count);
                    series.snap_count = *total;
                    (d, d as f64)
                }
                SeriesData::Trend { count, .. } => {
                    let d = count.saturating_sub(series.snap_count);
                    series.snap_count = *count;
                    (d, d as f64)
                }
                SeriesData::Gauge { .. } => (0, 0.0),
            };
            out.push(SeriesSnapshot {
                metric: key.metric.to_string(),
                kind: series.kind,
                tags: (*key.tags).clone(),
                agg,
                interval_count,
                interval_sum,
            });
        }
        out.sort_by(|a, b| a.metric.cmp(&b.metric).then_with(|| a.tags.cmp(&b.tags)));
        Snapshot {
            timestamp_ms: now_millis(),
            elapsed_secs: elapsed,
            interval_secs: interval,
            series: out,
        }
    }

    /// Merge every series of `metric` whose tags include all of `tag_filter`.
    pub fn aggregate_selector(
        &self,
        metric: &str,
        tag_filter: &[(String, String)],
    ) -> Option<(MetricKind, AggValues)> {
        let elapsed = self.start.elapsed().as_secs_f64();
        let mut matched: Vec<&Series> = Vec::new();
        for (key, series) in &self.series {
            if &*key.metric == metric
                && tag_filter
                    .iter()
                    .all(|(k, v)| key.tags.get(k).map(|tv| tv == v).unwrap_or(false))
            {
                matched.push(series);
            }
        }
        if matched.is_empty() {
            return None;
        }
        let kind = matched[0].kind;
        if matched.len() == 1 {
            return Some((kind, Self::agg_values(matched[0], elapsed)));
        }
        // Merge.
        let mut merged = Series::new(kind);
        for s in matched {
            match (&mut merged.data, &s.data) {
                (SeriesData::Counter { total, .. }, SeriesData::Counter { total: t2, .. }) => {
                    *total += t2;
                }
                (
                    SeriesData::Gauge {
                        last,
                        min,
                        max,
                        seq,
                    },
                    SeriesData::Gauge {
                        last: l2,
                        min: m2,
                        max: x2,
                        seq: s2,
                    },
                ) => {
                    if *s2 >= *seq {
                        *last = *l2;
                        *seq = *s2;
                    }
                    *min = min.min(*m2);
                    *max = max.max(*x2);
                }
                (
                    SeriesData::Rate { passes, total, .. },
                    SeriesData::Rate {
                        passes: p2,
                        total: t2,
                        ..
                    },
                ) => {
                    *passes += p2;
                    *total += t2;
                }
                (
                    SeriesData::Trend {
                        hist,
                        sum,
                        count,
                        min,
                        max,
                        ..
                    },
                    SeriesData::Trend {
                        hist: h2,
                        sum: s2,
                        count: c2,
                        min: m2,
                        max: x2,
                        ..
                    },
                ) => {
                    let _ = hist.add(h2);
                    *sum += s2;
                    *count += c2;
                    *min = min.min(*m2);
                    *max = max.max(*x2);
                }
                _ => {}
            }
        }
        Some((kind, Self::agg_values(&merged, elapsed)))
    }

    /// Exact percentile for an arbitrary p over a (merged) selector.
    pub fn aggregate_selector_percentile(
        &self,
        metric: &str,
        tag_filter: &[(String, String)],
        percentile: f64,
    ) -> Option<f64> {
        let mut merged: Option<Histogram<u64>> = None;
        let mut any = false;
        for (key, series) in &self.series {
            if &*key.metric == metric
                && tag_filter
                    .iter()
                    .all(|(k, v)| key.tags.get(k).map(|tv| tv == v).unwrap_or(false))
            {
                if let SeriesData::Trend { hist, .. } = &series.data {
                    any = true;
                    match &mut merged {
                        Some(m) => {
                            let _ = m.add(hist);
                        }
                        None => merged = Some(hist.clone()),
                    }
                }
            }
        }
        if !any {
            return None;
        }
        merged.map(|h| h.value_at_quantile(percentile / 100.0) as f64 / TREND_SCALE)
    }

    /// Drain a delta of everything recorded since the previous `take_delta`.
    pub fn take_delta(&mut self) -> MetricsDelta {
        let mut out = Vec::new();
        for (key, series) in self.series.iter_mut() {
            let data = match &mut series.data {
                SeriesData::Counter { total, flushed } => {
                    let delta = *total - *flushed;
                    if delta == 0.0 {
                        continue;
                    }
                    *flushed = *total;
                    SeriesDeltaData::Counter { delta }
                }
                SeriesData::Gauge { last, min, max, .. } => SeriesDeltaData::Gauge {
                    last: *last,
                    min: *min,
                    max: *max,
                },
                SeriesData::Rate {
                    passes,
                    total,
                    flushed_passes,
                    flushed_total,
                } => {
                    let dp = *passes - *flushed_passes;
                    let dt = *total - *flushed_total;
                    if dt == 0 {
                        continue;
                    }
                    *flushed_passes = *passes;
                    *flushed_total = *total;
                    SeriesDeltaData::Rate {
                        passes: dp,
                        total: dt,
                    }
                }
                SeriesData::Trend {
                    delta_hist,
                    sum,
                    count: _,
                    min,
                    max,
                    ..
                } => {
                    if delta_hist.is_empty() {
                        continue;
                    }
                    let mut buf = Vec::new();
                    let mut ser = V2Serializer::new();
                    if ser.serialize(delta_hist, &mut buf).is_err() {
                        continue;
                    }
                    let taken_count = delta_hist.len();
                    *delta_hist = new_histogram();
                    use base64::Engine as _;
                    SeriesDeltaData::Trend {
                        hdr_b64: base64::engine::general_purpose::STANDARD.encode(&buf),
                        // sum/min/max here describe the cumulative series; count is the delta.
                        sum: *sum,
                        count: taken_count,
                        min: *min,
                        max: *max,
                    }
                }
            };
            out.push(SeriesDelta {
                metric: key.metric.to_string(),
                kind: series.kind,
                tags: (*key.tags).clone(),
                data,
            });
        }
        MetricsDelta { series: out }
    }

    /// Merge a delta from another aggregator (an agent) into this one.
    pub fn merge_delta(&mut self, delta: &MetricsDelta) {
        self.seq += 1;
        let seq = self.seq;
        for sd in &delta.series {
            let key = SeriesKey {
                metric: Arc::from(sd.metric.as_str()),
                tags: Arc::new(sd.tags.clone()),
            };
            let series = self
                .series
                .entry(key)
                .or_insert_with(|| Series::new(sd.kind));
            match (&mut series.data, &sd.data) {
                (SeriesData::Counter { total, .. }, SeriesDeltaData::Counter { delta }) => {
                    *total += delta;
                }
                (
                    SeriesData::Gauge {
                        last,
                        min,
                        max,
                        seq: gseq,
                    },
                    SeriesDeltaData::Gauge {
                        last: l2,
                        min: m2,
                        max: x2,
                    },
                ) => {
                    *last = *l2;
                    *gseq = seq;
                    *min = min.min(*m2);
                    *max = max.max(*x2);
                }
                (
                    SeriesData::Rate { passes, total, .. },
                    SeriesDeltaData::Rate {
                        passes: p2,
                        total: t2,
                    },
                ) => {
                    *passes += p2;
                    *total += t2;
                }
                (
                    SeriesData::Trend {
                        hist,
                        sum,
                        count,
                        min,
                        max,
                        ..
                    },
                    SeriesDeltaData::Trend {
                        hdr_b64,
                        min: m2,
                        max: x2,
                        ..
                    },
                ) => {
                    use base64::Engine as _;
                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(hdr_b64) {
                        let mut deser = HdrDeserializer::new();
                        if let Ok(h) = deser.deserialize::<u64, _>(&mut bytes.as_slice()) {
                            // Reconstruct sum approximately from the histogram so
                            // multi-agent averages stay consistent with percentiles.
                            let added: u64 = h.len();
                            let mean = h.mean() / TREND_SCALE;
                            let _ = hist.add(&h);
                            *count += added;
                            *sum += mean * added as f64;
                            *min = min.min(*m2);
                            *max = max.max(*x2);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(metric: &str, kind: MetricKind, value: f64, tags: &[(&str, &str)]) -> Sample {
        let tags: Tags = tags
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Sample {
            metric: Arc::from(metric),
            kind,
            value,
            tags: Arc::new(tags),
            timestamp_ms: now_millis(),
        }
    }

    #[test]
    fn trend_percentiles() {
        let mut agg = Aggregator::new();
        for i in 1..=1000 {
            agg.record(&sample("d", MetricKind::Trend, i as f64, &[]));
        }
        let snap = agg.snapshot();
        let s = snap.find("d").expect("series");
        let a = &s.agg;
        assert_eq!(a.count, 1000);
        assert!((a.avg.unwrap() - 500.5).abs() < 0.01);
        assert!((a.med.unwrap() - 500.0).abs() / 500.0 < 0.01);
        assert!((a.p95.unwrap() - 950.0).abs() / 950.0 < 0.01);
        assert!((a.p99.unwrap() - 990.0).abs() / 990.0 < 0.01);
        assert_eq!(a.min, Some(1.0));
        assert_eq!(a.max, Some(1000.0));
    }

    #[test]
    fn counter_and_rate() {
        let mut agg = Aggregator::new();
        agg.record(&sample("reqs", MetricKind::Counter, 1.0, &[]));
        agg.record(&sample("reqs", MetricKind::Counter, 2.0, &[]));
        agg.record(&sample("ok", MetricKind::Rate, 1.0, &[]));
        agg.record(&sample("ok", MetricKind::Rate, 0.0, &[]));
        agg.record(&sample("ok", MetricKind::Rate, 1.0, &[]));
        let snap = agg.snapshot();
        assert_eq!(snap.find("reqs").unwrap().agg.sum, 3.0);
        let rate = snap.find("ok").unwrap().agg.rate.unwrap();
        assert!((rate - 2.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn interval_counts_roll() {
        let mut agg = Aggregator::new();
        agg.record(&sample("reqs", MetricKind::Counter, 5.0, &[]));
        let s1 = agg.snapshot();
        assert_eq!(s1.find("reqs").unwrap().interval_sum, 5.0);
        agg.record(&sample("reqs", MetricKind::Counter, 2.0, &[]));
        let s2 = agg.snapshot();
        assert_eq!(s2.find("reqs").unwrap().interval_sum, 2.0);
        assert_eq!(s2.find("reqs").unwrap().agg.sum, 7.0);
    }

    #[test]
    fn a_metric_is_known_by_its_name() {
        // Plugins and custom metrics make a new name for every sample.
        let mut agg = Aggregator::new();
        let tags = Arc::new(Tags::new());
        for _ in 0..100 {
            let metric: Arc<str> = Arc::from("plugin_reqs");
            let value = [(&metric, MetricKind::Counter, 1.0)];
            agg.record_all(&tags, value.into_iter());
        }
        assert_eq!(agg.snapshot().series[0].agg.sum, 100.0);
        let remembered: usize = agg.recent.values().map(|r| r.series.len()).sum();
        assert_eq!(remembered, 1);
    }

    #[test]
    fn equal_tag_sets_are_one_series_wherever_they_come_from() {
        let mut agg = Aggregator::new();
        let metric: Arc<str> = Arc::from("d");
        // More tag sets than are remembered, dropped so that addresses recur.
        for i in 0..2 * MAX_RECENT {
            let user = (i % 3).to_string();
            let tags = Arc::new(Tags::from([("user".to_string(), user)]));
            let value = [(&metric, MetricKind::Counter, 1.0)];
            agg.record_all(&tags, value.into_iter());
        }
        let snapshot = agg.snapshot();
        assert_eq!(snapshot.series.len(), 3);
        let total: f64 = snapshot.series.iter().map(|s| s.agg.sum).sum();
        assert_eq!(total, 2.0 * MAX_RECENT as f64);
    }

    #[test]
    fn selector_merges_tagged_series() {
        let mut agg = Aggregator::new();
        for i in 1..=100 {
            agg.record(&sample(
                "dur",
                MetricKind::Trend,
                i as f64,
                &[("scenario", "a")],
            ));
            agg.record(&sample(
                "dur",
                MetricKind::Trend,
                (i + 100) as f64,
                &[("scenario", "b")],
            ));
        }
        let (_, all) = agg.aggregate_selector("dur", &[]).expect("merged");
        assert_eq!(all.count, 200);
        assert!((all.avg.unwrap() - 100.5).abs() < 0.01);
        let (_, only_a) = agg
            .aggregate_selector("dur", &[("scenario".into(), "a".into())])
            .expect("a");
        assert_eq!(only_a.count, 100);
        assert!((only_a.avg.unwrap() - 50.5).abs() < 0.01);
        // Arbitrary percentile via histogram merge.
        let p42 = agg.aggregate_selector_percentile("dur", &[], 42.0).unwrap();
        assert!((p42 - 84.0).abs() / 84.0 < 0.02, "p42={p42}");
    }

    /// The critical distributed-mode property: merged percentiles equal the
    /// percentiles of the union, not the average of per-agent percentiles.
    #[test]
    fn delta_merge_preserves_distribution() {
        // Agent 1 sees fast responses, agent 2 sees slow ones.
        let mut agent1 = Aggregator::new();
        let mut agent2 = Aggregator::new();
        for i in 1..=1000 {
            agent1.record(&sample("d", MetricKind::Trend, i as f64, &[]));
            agent2.record(&sample("d", MetricKind::Trend, (i + 1000) as f64, &[]));
        }
        let mut controller = Aggregator::new();
        controller.merge_delta(&agent1.take_delta());
        controller.merge_delta(&agent2.take_delta());
        let snap = controller.snapshot();
        let a = &snap.find("d").unwrap().agg;
        assert_eq!(a.count, 2000);
        // True p99 of 1..=2000 is 1980; averaging per-agent p99s would give ~1485.
        let p99 = a.p99.unwrap();
        assert!((p99 - 1980.0).abs() / 1980.0 < 0.01, "p99={p99}");
        assert_eq!(a.max, Some(2000.0));
        assert_eq!(a.min, Some(1.0));
    }

    #[test]
    fn take_delta_drains() {
        let mut agg = Aggregator::new();
        agg.record(&sample("c", MetricKind::Counter, 5.0, &[]));
        let d1 = agg.take_delta();
        assert_eq!(d1.series.len(), 1);
        let d2 = agg.take_delta();
        assert!(d2.series.is_empty(), "second delta should be empty");
        agg.record(&sample("c", MetricKind::Counter, 1.0, &[]));
        let d3 = agg.take_delta();
        match &d3.series[0].data {
            SeriesDeltaData::Counter { delta } => assert_eq!(*delta, 1.0),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn rate_delta_merge() {
        let mut a1 = Aggregator::new();
        for i in 0..10 {
            a1.record(&sample(
                "checks",
                MetricKind::Rate,
                if i < 9 { 1.0 } else { 0.0 },
                &[],
            ));
        }
        let mut ctrl = Aggregator::new();
        ctrl.merge_delta(&a1.take_delta());
        let (_, agg) = ctrl.aggregate_selector("checks", &[]).unwrap();
        assert!((agg.rate.unwrap() - 0.9).abs() < 1e-9);
    }
}
