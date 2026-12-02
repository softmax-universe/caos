//! Opt-in comparative benchmark. Copy this file and its `mod` declaration into
//! compute.rs at 3c7eb5ab to measure the exact same workload on the baseline.
//! cargo test --release --locked -p server redis_performance -- --ignored --nocapture --test-threads=1
//! Uses an instrumented loopback RESP stub, not a real Redis. No service needed.
use super::*;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Barrier};
use std::time::Instant;

#[derive(Default)]
struct State {
    strings: HashMap<String, String>,
    lists: HashMap<String, Vec<String>>,
    gets: HashMap<String, usize>,
    commands: usize,
    batches: usize,
}

struct Stub {
    addr: String,
    state: Arc<Mutex<State>>,
    connections: Arc<AtomicUsize>,
    delay_ms: Arc<AtomicU64>,
}

fn command(r: &mut impl BufRead) -> Option<Vec<String>> {
    let mut line = String::new();
    if r.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let n: usize = line.trim().strip_prefix('*')?.parse().ok()?;
    let mut args = Vec::new();
    for _ in 0..n {
        line.clear();
        r.read_line(&mut line).ok()?;
        let len: usize = line.trim().strip_prefix('$')?.parse().ok()?;
        let mut bytes = vec![0; len + 2];
        r.read_exact(&mut bytes).ok()?;
        args.push(String::from_utf8(bytes[..len].to_vec()).ok()?);
    }
    Some(args)
}

fn bulk(v: Option<&String>) -> String {
    v.map_or_else(|| "$-1\r\n".into(), |v| format!("${}\r\n{v}\r\n", v.len()))
}

impl Stub {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stub = Self {
            addr: listener.local_addr().unwrap().to_string(),
            state: Arc::default(),
            connections: Arc::default(),
            delay_ms: Arc::default(),
        };
        let (state, count, delay) = (
            stub.state.clone(),
            stub.connections.clone(),
            stub.delay_ms.clone(),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                count.fetch_add(1, Ordering::SeqCst);
                stream.set_nodelay(true).unwrap();
                let (state, delay) = (state.clone(), delay.clone());
                std::thread::spawn(move || {
                    let mut r = BufReader::new(stream);
                    loop {
                        let empty = r.buffer().is_empty();
                        let Some(a) = command(&mut r) else { break };
                        let reply = {
                            let mut s = state.lock().unwrap();
                            s.commands += 1;
                            if empty {
                                s.batches += 1;
                            }
                            match a[0].as_str() {
                                "GET" => {
                                    *s.gets.entry(a[1].clone()).or_default() += 1;
                                    bulk(s.strings.get(&a[1]))
                                }
                                "SET" => {
                                    if a[3..].iter().any(|x| x == "NX")
                                        && s.strings.contains_key(&a[1])
                                    {
                                        "$-1\r\n".into()
                                    } else {
                                        s.strings.insert(a[1].clone(), a[2].clone());
                                        "+OK\r\n".into()
                                    }
                                }
                                "RPUSH" => {
                                    let v = s.lists.entry(a[1].clone()).or_default();
                                    v.extend(a[2..].iter().cloned());
                                    format!(":{}\r\n", v.len())
                                }
                                "LRANGE" => {
                                    let v = s.lists.get(&a[1]).cloned().unwrap_or_default();
                                    let mut out = format!("*{}\r\n", v.len());
                                    for x in &v {
                                        out.push_str(&bulk(Some(x)));
                                    }
                                    out
                                }
                                other => panic!("unexpected benchmark command: {other}"),
                            }
                        };
                        std::thread::sleep(Duration::from_millis(delay.load(Ordering::SeqCst)));
                        if r.get_mut().write_all(reply.as_bytes()).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        stub
    }

    fn snapshot(&self) -> (usize, usize, usize) {
        let s = self.state.lock().unwrap();
        (
            s.commands,
            self.connections.load(Ordering::SeqCst),
            s.batches,
        )
    }

    fn gets(&self, key: &str) -> usize {
        *self.state.lock().unwrap().gets.get(key).unwrap_or(&0)
    }

    fn config(&self) -> Config {
        let dir = std::env::temp_dir().join(format!(
            "redis-bench-{}-{}",
            std::process::id(),
            self.addr.replace(':', "-")
        ));
        let repo = gix::init_bare(&dir).unwrap();
        Config {
            registry_push_url: "http://127.0.0.1:1".into(),
            registry_pull_host: "unused".into(),
            redis_addr: self.addr.clone(),
            cache_namespace: "redis-bench".into(),
            git_dir: dir.display().to_string(),
            secrets_git: dir.display().to_string(),
            repo: repo.into_sync(),
        }
    }
}

#[test]
#[ignore = "opt-in loopback performance benchmark; prints measurements, no timing assertions"]
fn redis_performance() {
    let stub = Stub::start();
    let config = Arc::new(stub.config());
    let start = Instant::now();
    for i in 0..5000 {
        cache_set(&stub.addr, "bench:value", &i.to_string()).unwrap();
        assert_eq!(
            cache_get(&stub.addr, "bench:value").unwrap(),
            Some(i.to_string())
        );
    }
    println!(
        "BENCH sequential commands=10000 elapsed_ms={:.3} connections={}",
        start.elapsed().as_secs_f64() * 1000.,
        stub.snapshot().1
    );

    let root = format!("{:040x}", 0xabc);
    crate::status::requested(&config, &root);
    crate::status::started(&config, &root);
    for i in 0..1000 {
        let child = format!("{:040x}", 0x1000 + i);
        crate::status::child(&config, &root, "map", &format!("child-{i}"), &child);
        crate::status::requested(&config, &child);
        crate::status::started(&config, &child);
    }
    let before = stub.snapshot();
    let start = Instant::now();
    let body = crate::status::serve(&config, &root, "all=1").unwrap();
    let elapsed = start.elapsed();
    let after = stub.snapshot();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["children"].as_array().unwrap().len(), 1000);
    println!(
        "BENCH status nodes=1001 elapsed_ms={:.3} commands={} connections={} receive_batches={}",
        elapsed.as_secs_f64() * 1000.,
        after.0 - before.0,
        after.1 - before.1,
        after.2 - before.2
    );

    let mut latency = Vec::new();
    let mut reads = Vec::new();
    for i in 0..200 {
        let ticket = format!("{:040x}", 0x10000 + i);
        let key = ticket_key(&config, &ticket);
        let (go, work) = mpsc::channel();
        let (sent, finished) = mpsc::channel();
        start_work(&config, &ticket, move |_, _| {
            work.recv().unwrap();
            sent.send(Instant::now()).unwrap();
            Ok("blob abc".into())
        })
        .unwrap();
        let before = stub.gets(&key);
        let cfg = config.clone();
        let t = ticket.clone();
        let waiter = std::thread::spawn(move || {
            wait_ticket(&cfg, &t).unwrap();
            Instant::now()
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while stub.gets(&key) == before {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_micros(100));
        }
        // Deterministic spread across the old 100ms poll interval.
        std::thread::sleep(Duration::from_millis(1 + (i * 37 % 95)));
        go.send(()).unwrap();
        let finished = finished.recv().unwrap();
        latency.push(
            waiter
                .join()
                .unwrap()
                .duration_since(finished)
                .as_secs_f64()
                * 1000.,
        );
        reads.push(stub.gets(&key) - before);
    }
    latency.sort_by(f64::total_cmp);
    println!("BENCH wait trials=200 p50_ms={:.3} p99_ms={:.3} reads_per_wait={:.3} min_reads={} max_reads={}", latency[99], latency[197], reads.iter().sum::<usize>() as f64/200., reads.iter().min().unwrap(), reads.iter().max().unwrap());

    // Lease initialization is already warm. Block job bodies until all starts
    // return; time only start_work admission, not the subsequent completion.
    stub.delay_ms.store(50, Ordering::SeqCst);
    let launch = Arc::new(Barrier::new(33));
    let finish = Arc::new(Barrier::new(33));
    let mut threads = Vec::new();
    for i in 0..32 {
        let (cfg, launch, finish) = (config.clone(), launch.clone(), finish.clone());
        threads.push(std::thread::spawn(move || {
            launch.wait();
            start_work(&cfg, &format!("{:040x}", 0x20000 + i), move |_, _| {
                finish.wait();
                Ok("blob abc".into())
            })
            .unwrap();
        }));
    }
    let start = Instant::now();
    launch.wait();
    for thread in threads {
        thread.join().unwrap();
    }
    println!(
        "BENCH contention starts=32 reply_delay_ms=50 admission_ms={:.3}",
        start.elapsed().as_secs_f64() * 1000.
    );
    stub.delay_ms.store(0, Ordering::SeqCst);
    finish.wait();
    for i in 0..32 {
        wait_ticket(&config, &format!("{:040x}", 0x20000 + i)).unwrap();
    }
    std::fs::remove_dir_all(&config.git_dir).unwrap();
}

#[test]
#[ignore = "requires an explicitly supplied unreachable address; use an outer timeout"]
fn redis_dead_address() {
    let addr = std::env::var("CAOS_BENCH_DEAD_ADDR")
        .expect("set CAOS_BENCH_DEAD_ADDR to a blackholed IP:port");
    let start = Instant::now();
    let error = cache_get(&addr, "bench:dead").unwrap_err();
    println!(
        "BENCH dead addr={addr} elapsed_ms={:.3} error={error}",
        start.elapsed().as_secs_f64() * 1000.
    );
}
