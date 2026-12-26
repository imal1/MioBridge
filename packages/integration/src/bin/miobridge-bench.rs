//! Reproducible, sequential HTTP measurements against a disposable pair of
//! nodes. No SSH, DNS, third-party services, publication, or live credentials.
use anyhow::{Context, Result, ensure};
use miobridge_core::{MioBridgeCore, RuntimePaths, StateStore};
use miobridge_integration::{
    fixture::{Fixture, private_endpoint},
    report::compare_files,
};
use miobridge_protocol::{request_timestamp, sign};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::{
    env,
    net::SocketAddr,
    path::Path,
    time::{Duration, Instant},
};

struct Probe {
    client: Client,
    agent: String,
    main: String,
    id: String,
    secret: String,
    admin: String,
    sources: usize,
    samples: usize,
    warmup: usize,
}

#[derive(Clone, Copy, Debug)]
enum Operation {
    SignedHealth,
    SignedStatus,
    SignedUrls,
    ClusterStatus,
    SubscriptionPreflight,
    ControlHealth,
}
impl Operation {
    fn path(self) -> &'static str {
        match self {
            Self::SignedHealth => "/api/health",
            Self::ControlHealth => "/health",
            Self::SignedUrls => "/api/urls",
            Self::SignedStatus => "/api/status",
            Self::ClusterStatus => "/api/cluster/status",
            Self::SubscriptionPreflight => "/api/subscription-jobs/preflight",
        }
    }
    fn signed(self) -> bool {
        matches!(
            self,
            Self::SignedHealth | Self::SignedStatus | Self::SignedUrls
        )
    }
    fn validate(self, value: &Value, count: usize) -> Result<()> {
        let data = &value["data"];
        let valid = match self {
            Self::SignedHealth | Self::ControlHealth => {
                value["status"] == "healthy"
                    && value["memory"]["rss"].as_u64().is_some_and(|n| n > 0)
            }
            Self::SignedStatus => data["nodesCount"] == count,
            Self::SignedUrls => data["sources"].as_array().is_some_and(|a| a.len() == count),
            Self::ClusterStatus => data["onlineNodes"] == 1 && data["totalProxies"] == count,
            Self::SubscriptionPreflight => {
                data["ready"] == true
                    && data["nodesEstimated"] == count
                    && data["warnings"].as_array().is_some_and(Vec::is_empty)
            }
        };
        ensure!(
            valid,
            "invalid response for {self:?}, expected fixture size {count}"
        );
        Ok(())
    }
}

fn socket(name: &str) -> Result<SocketAddr> {
    private_endpoint(&env::var(name).with_context(|| format!("missing {name}"))?)
}
fn endpoint(name: &str) -> Result<String> {
    Ok(format!("http://{}", socket(name)?))
}
fn number(key: &str, default: usize) -> Result<usize> {
    Ok(env::var(key)
        .ok()
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(default))
}
/// Optional transport control on the same isolated pair. A single tiny,
/// fixed request over a warm connection involves no HTTP, HMAC or disk I/O.
const PING: [u8; 4] = *b"mio?";
const PONG: [u8; 4] = *b"mio!";

fn echo() -> Result<()> {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind(socket("BENCH_ECHO")?)?;
    let (mut stream, peer) = listener.accept()?;
    ensure!(peer.ip() == socket("BENCH_PEER")?.ip(), "unexpected peer");
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    for _ in 0..3250 {
        let mut bytes = [0; 4];
        match stream.read_exact(&mut bytes) {
            Ok(()) => ensure!(bytes == PING, "invalid probe"),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        }
        stream.write_all(&PONG)?;
    }
    Ok(())
}
fn tcp_round_trip(warmup: usize, samples: usize) -> Result<Value> {
    use std::io::{Read, Write};
    let mut stream =
        std::net::TcpStream::connect_timeout(&socket("BENCH_ECHO")?, Duration::from_secs(5))?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut values = Vec::with_capacity(samples);
    for iteration in 0..warmup + samples {
        let now = Instant::now();
        stream.write_all(&PING)?;
        let mut bytes = [0; 4];
        stream.read_exact(&mut bytes)?;
        let nanos = now.elapsed().as_nanos() as u64;
        ensure!(bytes == PONG, "invalid probe response");
        if iteration >= warmup {
            values.push(nanos);
        }
    }
    Ok(distribution(&mut values))
}
impl Probe {
    fn new() -> Result<Self> {
        let samples = number("BENCH_SAMPLES", 500)?;
        let warmup = number("BENCH_WARMUP", 50)?;
        ensure!(
            (1..=3000).contains(&samples) && warmup <= 250,
            "invalid sample size"
        );
        let client = Client::builder()
            .no_proxy()
            .http1_only()
            .tcp_nodelay(true)
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            client,
            main: endpoint("BENCH_CONTROL")?,
            agent: endpoint("BENCH_AGENT")?,
            id: env::var("BENCH_NODE_ID")?,
            secret: env::var("BENCH_AGENT_SECRET")?,
            admin: env::var("BENCH_ADMIN_TOKEN")?,
            sources: number("BENCH_SOURCES", 16)?,
            samples,
            warmup,
        })
    }
    fn signed(&self, path: &str) -> reqwest::RequestBuilder {
        let stamp = request_timestamp();
        let signature = sign(&self.secret, &stamp, "GET", path, b"");
        self.client
            .get(format!("{}{path}", self.agent))
            .header("X-Node-Id", &self.id)
            .header("X-Timestamp", stamp)
            .header("X-Signature", signature)
    }
    async fn request(&self, op: Operation) -> Result<(u64, Value)> {
        let start = Instant::now();
        let path = op.path();
        let request = if op.signed() {
            self.signed(path)
        } else if matches!(op, Operation::SubscriptionPreflight) {
            self.client
                .post(format!("{}{path}", self.main))
                .bearer_auth(&self.admin)
                .json(&json!({}))
        } else {
            self.client
                .get(format!("{}{path}", self.main))
                .bearer_auth(&self.admin)
        };
        let response = request.send().await?;
        ensure!(
            response.status() == StatusCode::OK,
            "{op:?} responded {}",
            response.status()
        );
        let bytes = response.bytes().await?;
        let nanoseconds = start.elapsed().as_nanos() as u64;
        let value: Value = serde_json::from_slice(&bytes)?;
        op.validate(&value, self.sources)?;
        Ok((nanoseconds, value))
    }
    async fn measure(&self, op: Operation) -> Result<Value> {
        for _ in 0..self.warmup {
            self.request(op).await?;
        }
        let mut values = Vec::with_capacity(self.samples);
        for _ in 0..self.samples {
            values.push(self.request(op).await?.0);
        }
        Ok(distribution(&mut values))
    }
    /// Measure the production revalidation policy against both generations.
    /// Old Agents return a complete body. New Agents may confirm a previous
    /// body, but only with the same validator and a fresh authenticated reply.
    async fn revalidation(&self) -> Result<(Value, usize, u64)> {
        let mut validator: Option<reqwest::header::HeaderValue> = None;
        let mut validated = 0;
        let mut transferred = 0;
        let mut times = Vec::with_capacity(self.samples);
        for iteration in 0..=self.warmup + self.samples {
            let start = Instant::now();
            let mut request = self.signed("/api/urls");
            if let Some(tag) = validator.as_ref() {
                request = request.header("If-None-Match", tag);
            }
            let response = request.send().await?;
            let status = response.status();
            let tag = response.headers().get("etag").cloned();
            let body = response.bytes().await?;
            let elapsed = start.elapsed().as_nanos() as u64;
            match status {
                StatusCode::OK => {
                    Operation::SignedUrls
                        .validate(&serde_json::from_slice(&body)?, self.sources)?;
                    validator = tag;
                }
                StatusCode::NOT_MODIFIED => {
                    ensure!(
                        validator.is_some() && tag == validator && body.is_empty(),
                        "unverified conditional reply"
                    );
                }
                _ => anyhow::bail!("revalidation failed with {status}"),
            }
            // In addition to the warmup, prime one complete copy for the
            // conditional request. Never time a hit without checking its data.
            if iteration > self.warmup {
                times.push(elapsed);
                validated += usize::from(status == StatusCode::NOT_MODIFIED);
                transferred += body.len() as u64;
            }
        }
        Ok((distribution(&mut times), validated, transferred))
    }

    async fn memory(&self) -> Result<Value> {
        let (_, main) = self.request(Operation::ControlHealth).await?;
        let (_, agent) = self.request(Operation::SignedHealth).await?;
        let main = main["memory"]["rss"]
            .as_u64()
            .context("missing dashboard RSS")?;
        let agent = agent["memory"]["rss"]
            .as_u64()
            .context("missing agent RSS")?;
        Ok(json!({"control":main,"agent":agent,"combined":main+agent}))
    }
    async fn require_auth(&self) -> Result<()> {
        // Fail the run if a local shortcut or unauthenticated endpoint is
        // accidentally substituted for the signed, non-loopback Agent.
        let status = self
            .client
            .get(format!("{}/api/health", self.agent))
            .send()
            .await?
            .status();
        ensure!(
            status == StatusCode::UNAUTHORIZED,
            "Agent did not require HMAC. Run the client on a separate test host."
        );
        Ok(())
    }

    // Exercise the actual controller stack too. This includes signing, body
    // decoding and (for collection) validation, persistence and profile binding.
    // Always use a new local store, never the operator's runtime directory.
    async fn production_client(&self) -> Result<Value> {
        self.require_auth().await?;
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("fixture");
        fixture(&root)?;
        let home = root.join("control");
        let core = MioBridgeCore::new(RuntimePaths::new(&home), StateStore::local(&home))?;
        let node = core.repository.find(&self.id).await?;
        let mut report =
            json!({"samples":self.samples,"warmup":self.warmup,"sources":self.sources,"unit":"us"});
        for op in [
            Operation::SignedHealth,
            Operation::SignedStatus,
            Operation::SignedUrls,
        ] {
            let mut times = Vec::with_capacity(self.samples);
            for i in 0..self.warmup + self.samples {
                let start = Instant::now();
                let value = core
                    .agent
                    .get(&node, op.path(), Duration::from_secs(10))
                    .await?;
                let elapsed = start.elapsed();
                op.validate(&value, self.sources)?;
                if i >= self.warmup {
                    times.push(elapsed.as_nanos() as u64);
                }
            }
            report[format!("{op:?}")] = distribution(&mut times);
        }
        let mut times = Vec::with_capacity(self.samples);
        for i in 0..self.warmup + self.samples {
            let start = Instant::now();
            // collect() forces a new authenticated observation for each
            // enabled Agent. Offline fallback always carries a warning.
            let result = core.aggregation.collect().await?;
            let elapsed = start.elapsed();
            ensure!(
                result.errors.is_empty() && result.sources.len() == self.sources,
                "unexpected, missing or stale sources"
            );
            if i >= self.warmup {
                times.push(elapsed.as_nanos() as u64);
            }
        }
        report["CollectRemoteSources"] = distribution(&mut times);
        Ok(report)
    }

    async fn run(&self) -> Result<Value> {
        self.require_auth().await?;
        self.request(Operation::ClusterStatus).await?;
        let mut report = json!({"samples":self.samples,"warmup":self.warmup,"sources":self.sources,"unit":"us","rssWarmBytes":self.memory().await?});
        if env::var_os("BENCH_ECHO").is_some() {
            report["TcpRoundTrip"] = tcp_round_trip(self.warmup, self.samples)?;
        }
        for op in [
            Operation::SignedHealth,
            Operation::SignedStatus,
            Operation::SignedUrls,
            Operation::ClusterStatus,
        ] {
            report[format!("{op:?}")] = self.measure(op).await?;
        }
        let (timing, validated, transferred) = self.revalidation().await?;
        report["SignedRevalidation"] = timing;
        report["notModifiedResponses"] = validated.into();
        report["revalidationBodyBytes"] = transferred.into();
        report["rssLoadBytes"] = self.memory().await?;
        // The control plane signs requests independently. Wait outside the
        // timed interval until every monotonic timestamp used above is past.
        let clock = request_timestamp().parse::<i64>()?;
        let delay = clock - miobridge_protocol::now_ms();
        if delay >= 0 {
            tokio::time::sleep(Duration::from_millis(delay as u64 + 2)).await;
        }
        report["SubscriptionPreflight"] = self.measure(Operation::SubscriptionPreflight).await?;
        report["rssPreflightBytes"] = self.memory().await?;
        Ok(report)
    }
}

fn distribution(measurements: &mut [u64]) -> Value {
    measurements.sort_unstable();
    let percentile =
        |q: usize| measurements[(measurements.len() * q).div_ceil(100) - 1] as f64 / 1000.0;
    json!({"p50":percentile(50),"p95":percentile(95),"p99":percentile(99),
        "min":measurements[0] as f64/1000.0,"max":measurements.last().copied().unwrap_or_default() as f64/1000.0})
}
const USAGE: &str = "miobridge-bench [run | client | echo | sources | fixture DIR | compare OLD NEW ... | check OLD NEW ...]";

fn fixture(root: &Path) -> Result<()> {
    let default = std::path::absolute(root)?.join("agent/kernel.json");
    let options = Fixture {
        control: socket("BENCH_CONTROL")?,
        agent: socket("BENCH_AGENT")?,
        node_id: env::var("BENCH_NODE_ID")?,
        signing_key: env::var("BENCH_AGENT_SECRET")?,
        admin_token: env::var("BENCH_ADMIN_TOKEN")?,
        agent_file: env::var_os("BENCH_KERNEL_FILE")
            .map(Into::into)
            .unwrap_or(default),
        count: number("BENCH_SOURCES", 16)?,
    };
    options.write(root)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("run") if args.len() <= 1 => println!("{}", Probe::new()?.run().await?),
        Some("client") if args.len() == 1 => {
            println!("{}", Probe::new()?.production_client().await?)
        }
        Some("echo") if args.len() == 1 => echo()?,
        Some("sources") if args.len() == 1 => {
            let sources = miobridge_integration::sources::workspace_sources()?;
            println!("{}", serde_json::to_string_pretty(&sources)?);
        }
        Some("fixture") if args.len() == 2 => fixture(Path::new(&args[1]))?,
        Some("compare" | "check") => {
            let report = compare_files(&args[1..])?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            if args[0] == "check" {
                ensure!(
                    report.pairs >= 3 && report.samples_per_run >= 100 && report.warmup >= 10,
                    "check requires 3 or more pairs, 100 samples and 10 warmups"
                );
                ensure!(
                    report.memory_passed && report.signed_latency_passed,
                    "candidate did not reach both 10% targets"
                );
            }
        }
        Some("--help" | "-h") => println!("{USAGE}"),
        _ => anyhow::bail!("{USAGE}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn percentiles_are_nearest_rank_and_use_microseconds() {
        let mut values = (1..=100).rev().map(|v| v * 1000).collect::<Vec<_>>();
        let stats = distribution(&mut values);
        assert_eq!(stats["p50"], 50.0);
        assert_eq!(stats["p95"], 95.0);
        assert_eq!(stats["p99"], 99.0);
    }
    #[test]
    fn never_report_a_guarded_failure_or_a_stale_cache_hit_as_success() {
        let mut value = json!({"data":{"ready":true,"nodesEstimated":16,"warnings":["cache hit"]}});
        assert!(
            Operation::SubscriptionPreflight
                .validate(&value, 16)
                .is_err()
        );
        value["data"]["warnings"] = json!([]);
        assert!(
            Operation::SubscriptionPreflight
                .validate(&value, 16)
                .is_ok()
        );
        assert!(Operation::SignedUrls.validate(&value, 16).is_err());
    }
}
