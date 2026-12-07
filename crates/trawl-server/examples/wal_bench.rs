use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use clap::Parser;
use trawl_server::ingest::wal::WalWriter;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    dir: PathBuf,
    #[arg(long, default_value_t = 12)]
    services: usize,
    #[arg(long, default_value_t = 4)]
    writers: usize,
    #[arg(long, default_value_t = 200)]
    requests: usize,
    #[arg(long, default_value_t = 100)]
    events_per_group: usize,
    #[arg(long, default_value_t = 5)]
    warmup: usize,
    #[arg(long, default_value_t = 3)]
    rounds: usize,
}

fn group_body(service: &str, events: usize) -> Vec<u8> {
    let mut body = Vec::new();
    for n in 0..events {
        let line = format!(
            "{{\"timestamp\":\"2026-12-06T12:00:00.{n:06}Z\",\"service\":\"{service}\",\
             \"host\":\"node-{n:03}.lab.example\",\"level\":\"info\",\"pid\":{pid},\
             \"message\":\"GET /api/v1/items/{n} HTTP/1.1 200 {bytes} \
             user_agent=\\\"Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36\\\" \
             referer=\\\"https://app.lab.example/dashboard\\\" duration_ms={dur}\",\
             \"request_id\":\"{n:016x}{n:016x}\",\"region\":\"eu-west-1\"}}\n",
            pid = 1000 + n % 50,
            bytes = 512 + n * 7,
            dur = 3 + n % 40,
        );
        body.extend_from_slice(line.as_bytes());
    }
    body
}

/// Why a writer stopped before its last request.
enum Stop {
    /// Another writer failed, so this one stopped without an error of its own.
    Peer,
    Failed(String),
}

/// Holds every writer until all of them finished warming up, and lets
/// them all go at once when one of them fails instead.
struct StartGate {
    arrived: Mutex<usize>,
    released: Condvar,
    writers: usize,
    failed: AtomicBool,
}

/// Fails the gate when a writer ends before it arrived, so a panic or an
/// early return cannot leave its peers waiting for it.
struct Arrival<'a> {
    gate: &'a StartGate,
    pending: bool,
}

impl Drop for Arrival<'_> {
    fn drop(&mut self) {
        if self.pending {
            self.gate.fail();
        }
    }
}

impl StartGate {
    fn arrive(&self, mut arrival: Arrival<'_>) -> Result<(), Stop> {
        arrival.pending = false;
        let mut arrived = self.arrived.lock().expect("start gate lock");
        *arrived += 1;
        self.released.notify_all();
        let arrived = self
            .released
            .wait_while(arrived, |arrived| {
                *arrived < self.writers && !self.failed.load(Ordering::Acquire)
            })
            .expect("start gate lock");
        drop(arrived);
        self.check()
    }

    fn fail(&self) {
        self.failed.store(true, Ordering::Release);
        let _arrived = self.arrived.lock().expect("start gate lock");
        self.released.notify_all();
    }

    fn check(&self) -> Result<(), Stop> {
        if self.failed.load(Ordering::Acquire) {
            Err(Stop::Peer)
        } else {
            Ok(())
        }
    }
}

type WriterResult = Result<Vec<Duration>, Stop>;

fn run_writers<F>(
    writers: usize,
    gate: &StartGate,
    writer_run: F,
) -> Result<Vec<WriterResult>, String>
where
    F: Fn(Arrival<'_>) -> WriterResult + Sync,
{
    let mut spawn_error = None;
    let results = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for n in 0..writers {
            let spawned = std::thread::Builder::new()
                .name(format!("writer-{n}"))
                .spawn_scoped(scope, || {
                    let arrival = Arrival {
                        gate,
                        pending: true,
                    };
                    let result = writer_run(arrival);
                    if result.is_err() {
                        gate.fail();
                    }
                    result
                });
            match spawned {
                Ok(handle) => handles.push(handle),
                Err(e) => {
                    gate.fail();
                    spawn_error = Some(format!(
                        "spawn writer {n} of {writers}: {e}; only {} started",
                        handles.len()
                    ));
                    break;
                }
            }
        }
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err(Stop::Failed("a writer thread panicked".to_owned())))
            })
            .collect()
    });
    match spawn_error {
        Some(e) => Err(e),
        None => Ok(results),
    }
}

fn run_mode(wal_dir: &Path, args: &Args, batch: bool) -> Result<Vec<Duration>, String> {
    let writer = WalWriter::new(wal_dir.to_path_buf());
    writer
        .ensure_dir()
        .map_err(|e| format!("create the WAL root {}: {e}", wal_dir.display()))?;
    let bodies: Vec<(String, Vec<u8>)> = (0..args.services)
        .map(|n| {
            let service = format!("svc{n:02}");
            let body = group_body(&service, args.events_per_group);
            (service, body)
        })
        .collect();
    let gate = StartGate {
        arrived: Mutex::new(0),
        released: Condvar::new(),
        writers: args.writers,
        failed: AtomicBool::new(false),
    };
    let groups: Vec<(&str, &str, &[u8])> = bodies
        .iter()
        .map(|(service, body)| ("prod", service.as_str(), body.as_slice()))
        .collect();
    let request = || -> Result<Duration, Stop> {
        let began = Instant::now();
        if batch {
            for outcome in writer.write_batch(&groups) {
                outcome.map_err(|e| Stop::Failed(format!("batch write: {e}")))?;
            }
        } else {
            for &(env, service, body) in &groups {
                writer
                    .write(env, service, body)
                    .map_err(|e| Stop::Failed(format!("serial write: {e}")))?;
            }
        }
        Ok(began.elapsed())
    };
    let writer_run = |arrival: Arrival<'_>| -> Result<Vec<Duration>, Stop> {
        for _ in 0..args.warmup {
            gate.check()?;
            request()?;
        }
        gate.arrive(arrival)?;
        (0..args.requests)
            .map(|_| {
                gate.check()?;
                request()
            })
            .collect()
    };
    let results = run_writers(args.writers, &gate, writer_run)?;
    let mut all = Vec::new();
    let mut first_error = None;
    for result in results {
        match result {
            Ok(times) => all.extend(times),
            Err(Stop::Peer) => {}
            Err(Stop::Failed(e)) => {
                first_error.get_or_insert(e);
            }
        }
    }
    if let Some(e) = first_error {
        return Err(e);
    }
    all.sort();
    Ok(all)
}

fn percentile(sorted: &[Duration], p: f64) -> f64 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "a rank below the sample count is a small non-negative integer"
    )]
    let rank = ((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1].as_secs_f64() * 1000.0
}

fn count_files(dir: &Path) -> usize {
    let mut count = 0;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                count += 1;
            }
        }
    }
    count
}

fn summary(times: &mut [Duration]) -> String {
    times.sort();
    format!(
        "requests={} p50_ms={:.2} p90_ms={:.2} p99_ms={:.2} max_ms={:.2}",
        times.len(),
        percentile(times, 0.50),
        percentile(times, 0.90),
        percentile(times, 0.99),
        percentile(times, 1.0),
    )
}

fn main() {
    if let Err(e) = run(&Args::parse()) {
        eprintln!("wal_bench: {e}");
        std::process::exit(1);
    }
}

fn run(args: &Args) -> Result<(), String> {
    std::fs::create_dir_all(&args.dir)
        .map_err(|e| format!("create --dir {}: {e}", args.dir.display()))?;
    let started = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|e| format!("read the clock: {e}"))?
        .as_nanos();
    let mut serial_all = Vec::new();
    let mut batch_all = Vec::new();
    for round in 1..=args.rounds {
        let order = if round % 2 == 1 {
            [("serial", false), ("batch", true)]
        } else {
            [("batch", true), ("serial", false)]
        };
        for (label, batch) in order {
            let wal_dir = args.dir.join(format!(
                "wal-{started}-{}-r{round}-{label}",
                std::process::id()
            ));
            std::fs::create_dir(&wal_dir)
                .map_err(|e| format!("create the run directory {}: {e}", wal_dir.display()))?;
            let mut times = run_mode(&wal_dir, args, batch).map_err(|e| {
                format!(
                    "round {round} {label}: {e}; its files stay in {}",
                    wal_dir.display()
                )
            })?;
            let files = count_files(&wal_dir);
            std::fs::remove_dir_all(&wal_dir)
                .map_err(|e| format!("remove the run directory {}: {e}", wal_dir.display()))?;
            println!(
                "round={round} mode={label} services={} files={files} {}",
                args.services,
                summary(&mut times),
            );
            if batch {
                batch_all.extend(times);
            } else {
                serial_all.extend(times);
            }
        }
    }
    for (label, times) in [("serial", &mut serial_all), ("batch", &mut batch_all)] {
        println!(
            "mode={label} services={} writers={} events_per_group={} rounds={} warmup={} {}",
            args.services,
            args.writers,
            args.events_per_group,
            args.rounds,
            args.warmup,
            summary(times),
        );
    }
    Ok(())
}
