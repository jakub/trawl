use std::path::{Path, PathBuf};
use std::sync::Barrier;
use std::time::{Duration, Instant};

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
    events: usize,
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

fn run_mode(wal_dir: &Path, args: &Args, batch: bool) -> Vec<Duration> {
    let writer = WalWriter::new(wal_dir.to_path_buf());
    writer.ensure_dir().expect("create the WAL root");
    let bodies: Vec<(String, Vec<u8>)> = (0..args.services)
        .map(|n| {
            let service = format!("svc{n:02}");
            let body = group_body(&service, args.events);
            (service, body)
        })
        .collect();
    let start = Barrier::new(args.writers);
    let mut all = Vec::new();
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..args.writers)
            .map(|_| {
                scope.spawn(|| {
                    let groups: Vec<(&str, &str, &[u8])> = bodies
                        .iter()
                        .map(|(service, body)| ("prod", service.as_str(), body.as_slice()))
                        .collect();
                    let request = || {
                        let began = Instant::now();
                        if batch {
                            for outcome in writer.write_batch(&groups) {
                                outcome.expect("batch write");
                            }
                        } else {
                            for &(env, service, body) in &groups {
                                writer.write(env, service, body).expect("serial write");
                            }
                        }
                        began.elapsed()
                    };
                    for _ in 0..args.warmup {
                        request();
                    }
                    start.wait();
                    (0..args.requests).map(|_| request()).collect::<Vec<_>>()
                })
            })
            .collect();
        for handle in handles {
            all.extend(handle.join().expect("writer thread"));
        }
    });
    all.sort();
    all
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
    let args = Args::parse();
    std::fs::create_dir_all(&args.dir).expect("create --dir");
    let mut serial_all = Vec::new();
    let mut batch_all = Vec::new();
    for round in 1..=args.rounds {
        let order = if round % 2 == 1 {
            [("serial", false), ("batch", true)]
        } else {
            [("batch", true), ("serial", false)]
        };
        for (label, batch) in order {
            let wal_dir = args
                .dir
                .join(format!("wal-r{round}-{label}-{}", std::process::id()));
            let mut times = run_mode(&wal_dir, &args, batch);
            let files = count_files(&wal_dir);
            std::fs::remove_dir_all(&wal_dir).expect("remove the run's WAL files");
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
            "mode={label} services={} writers={} events={} rounds={} warmup={} {}",
            args.services,
            args.writers,
            args.events,
            args.rounds,
            args.warmup,
            summary(times),
        );
    }
}
