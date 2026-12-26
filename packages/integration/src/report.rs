//! Pair whole runs, never individual HTTP requests. Summarize the median
//! of each run's percentile so one long or unusually fast run cannot dominate.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fs, path::Path};

const TARGET: f64 = 0.10;

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Distribution {
    min: f64,
    p50: f64,
    p95: f64,
    p99: f64,
    max: f64,
}
impl Distribution {
    fn validate(self) -> Result<()> {
        let numbers = [self.min, self.p50, self.p95, self.p99, self.max];
        ensure!(
            numbers.into_iter().all(|n| n.is_finite() && n > 0.) && numbers.is_sorted(),
            "invalid latency distribution"
        );
        Ok(())
    }

    fn percentiles(self) -> [f64; 3] {
        [self.p50, self.p95, self.p99]
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
struct Memory {
    control: u64,
    agent: u64,
    combined: u64,
}
impl Memory {
    fn validate(self) -> Result<()> {
        ensure!(
            self.control > 0
                && self.agent > 0
                && self.control.checked_add(self.agent) == Some(self.combined),
            "invalid RSS totals"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    samples: usize,
    warmup: usize,
    sources: usize,
    unit: String,
    rss_warm_bytes: Memory,
    rss_load_bytes: Memory,
    rss_preflight_bytes: Memory,
    #[serde(rename = "SignedHealth")]
    health: Distribution,
    #[serde(rename = "SignedStatus")]
    status: Distribution,
    #[serde(rename = "SignedUrls")]
    urls: Distribution,
    #[serde(rename = "SignedRevalidation")]
    revalidated: Option<Distribution>,
    #[serde(rename = "ClusterStatus")]
    cluster: Distribution,
    #[serde(rename = "SubscriptionPreflight")]
    preflight: Distribution,
    #[serde(rename = "TcpRoundTrip")]
    tcp: Option<Distribution>,
}
impl Run {
    fn validate(&self) -> Result<()> {
        ensure!(self.unit == "us", "unexpected timing unit");
        ensure!(
            (1..=3000).contains(&self.samples) && self.warmup <= 250,
            "unexpected sample count"
        );
        ensure!(
            (1..=4096).contains(&self.sources),
            "unexpected number of sources"
        );
        for value in [
            self.rss_warm_bytes,
            self.rss_load_bytes,
            self.rss_preflight_bytes,
        ] {
            value.validate()?;
        }
        for value in [
            self.health,
            self.status,
            self.urls,
            self.cluster,
            self.preflight,
        ] {
            value.validate()?;
        }
        if let Some(value) = self.tcp {
            value.validate()?
        }
        if let Some(value) = self.revalidated {
            value.validate()?
        }
        Ok(())
    }
    fn compatible_with(&self, first: &Self) -> Result<()> {
        self.validate()?;
        ensure!(
            self.samples == first.samples
                && self.warmup == first.warmup
                && self.sources == first.sources,
            "workload changed: use identical samples, warmup and source count"
        );
        ensure!(
            self.tcp.is_some() == first.tcp.is_some()
                && self.revalidated.is_some() == first.revalidated.is_some(),
            "the two measurement suites must contain the same operations"
        );
        Ok(())
    }
    pub fn read(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let result: Self = serde_json::from_slice(&bytes)
            .with_context(|| format!("expected one complete JSON report in {}", path.display()))?;
        result.validate()?;
        Ok(result)
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Measurement {
    pub name: String,
    pub before: f64,
    pub after: f64,
    /// A fraction of the baseline, e.g. 0.10 means a 90% reduction.
    pub ratio: f64,
    pub unit: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub within_target: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Comparison {
    pub pairs: usize,
    pub samples_per_run: usize,
    pub warmup: usize,
    pub sources: usize,
    pub target_fraction: f64,
    pub memory: Vec<Measurement>,
    pub latency: Vec<Measurement>,
    pub memory_passed: bool,
    pub signed_latency_passed: bool,
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    if n.is_multiple_of(2) {
        values[n / 2 - 1].midpoint(values[n / 2])
    } else {
        values[n / 2]
    }
}

fn measure(
    pairs: &[(Run, Run)],
    name: String,
    unit: &'static str,
    gate: bool,
    value: impl Fn(&Run) -> f64,
) -> Measurement {
    let before = median(pairs.iter().map(|(old, _)| value(old)).collect());
    let after = median(pairs.iter().map(|(_, new)| value(new)).collect());
    Measurement {
        name,
        before,
        after,
        unit,
        ratio: after / before,
        within_target: gate.then_some(after <= before * TARGET),
    }
}

type Timing = fn(&Run) -> Distribution;
type MemorySample = fn(&Run) -> Memory;

pub fn compare(pairs: &[(Run, Run)]) -> Result<Comparison> {
    let first = &pairs
        .first()
        .context("at least one baseline/candidate pair is required")?
        .0;
    for (original, candidate) in pairs {
        original.compatible_with(first)?;
        candidate.compatible_with(first)?;
    }
    let stages: [(&str, MemorySample); 3] = [
        ("warm", |r| r.rss_warm_bytes),
        ("load", |r| r.rss_load_bytes),
        ("preflight", |r| r.rss_preflight_bytes),
    ];
    let mut memory = Vec::new();
    for (stage, read) in stages {
        for name in ["control", "agent", "combined"] {
            memory.push(measure(
                pairs,
                format!("{stage}.{name}"),
                "bytes",
                true,
                |r| {
                    let sample = read(r);
                    (match name {
                        "control" => sample.control,
                        "agent" => sample.agent,
                        _ => sample.combined,
                    }) as f64
                },
            ));
        }
    }
    // Keep the actual cross-host calls separate from the control plane, which
    // may serve an existing cluster view. An optional raw TCP echo estimates
    // the transport cost and never counts as a successful application result.
    let mut operations: Vec<(&str, Timing, bool)> = vec![
        ("SignedHealth", |r| r.health, true),
        ("SignedStatus", |r| r.status, true),
        ("SignedUrls", |r| r.urls, true),
        ("ClusterStatus", |r| r.cluster, false),
        ("SubscriptionPreflight", |r| r.preflight, false),
    ];
    if first.tcp.is_some() {
        operations.push(("TcpRoundTrip", |r| r.tcp.unwrap(), false));
    }
    if first.revalidated.is_some() {
        operations.push(("SignedRevalidation", |r| r.revalidated.unwrap(), false));
    }
    let mut latency = Vec::new();
    for (name, read, signed) in operations {
        for (index, q) in ["p50", "p95", "p99"].iter().enumerate() {
            latency.push(measure(
                pairs,
                format!("{name}.{q}"),
                "us",
                signed && index < 2,
                |r| read(r).percentiles()[index],
            ));
        }
    }
    Ok(Comparison {
        pairs: pairs.len(),
        samples_per_run: first.samples,
        warmup: first.warmup,
        sources: first.sources,
        target_fraction: TARGET,
        memory_passed: memory.iter().all(|v| v.within_target != Some(false)),
        signed_latency_passed: latency.iter().all(|v| v.within_target != Some(false)),
        memory,
        latency,
    })
}

pub fn compare_files(paths: &[impl AsRef<Path>]) -> Result<Comparison> {
    ensure!(
        !paths.is_empty() && paths.len().is_multiple_of(2),
        "expected alternating baseline and candidate report paths"
    );
    let mut used = HashSet::new();
    let mut pairs = Vec::new();
    for pair in paths.as_chunks::<2>().0 {
        for path in pair {
            let canonical = path.as_ref().canonicalize()?;
            ensure!(
                used.insert(canonical),
                "a report was supplied more than once"
            );
        }
        pairs.push((Run::read(pair[0].as_ref())?, Run::read(pair[1].as_ref())?));
    }
    compare(&pairs)
}
