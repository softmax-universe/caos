#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

const SIGTERM: i32 = 15;
const ESRCH: i32 = 3;

#[test]
fn runnerd_macos_sigterm_kills_child_pgid_cleans_workdir_and_requeues() {
    let root = std::env::temp_dir().join(format!("runnerd-it-sigterm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let work_root = root.join("runs");
    std::fs::create_dir_all(&work_root).unwrap();

    let pid_file = root.join("child.pid");
    let grandchild_pid_file = root.join("grandchild.pid");
    let mock_caos = root.join("mock-caos.sh");
    // Mock `caos runner --job=-`: consume stdin, spawn sleeping grandchild, write both PIDs, wait.
    std::fs::write(
        &mock_caos,
        format!(
            "#!/bin/sh\nset -eu\ncat >/dev/null\nsleep 30 &\ngrandchild=$!\necho \"$grandchild\" > \"{}\"\necho \"$$\" > \"{}\"\nwait\n",
            grandchild_pid_file.display(),
            pid_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&mock_caos, std::fs::Permissions::from_mode(0o755)).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let seen_polls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_results: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let polls_c = Arc::clone(&seen_polls);
    let results_c = Arc::clone(&seen_results);

    std::thread::spawn(move || {
        let mut dispatched = false;
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream);
            let mut req_line = String::new();
            if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                continue;
            }
            let path = req_line.split_whitespace().nth(1).unwrap_or("").to_string();
            let mut len = 0usize;
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
                if let Some((k, v)) = h.split_once(':') {
                    if k.eq_ignore_ascii_case("content-length") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            let mut body = vec![0u8; len];
            if len > 0 {
                let _ = reader.read_exact(&mut body);
            }
            let body_str = String::from_utf8_lossy(&body).into_owned();
            let mut stream = reader.into_inner();
            if path == "/runner/poll" {
                polls_c.lock().unwrap().push(body_str);
                if !dispatched {
                    dispatched = true;
                    let job = r#"{"job":{"req":"1111111111111111111111111111111111111111","nonce":"sigterm-nonce-1","image_ref":"host://darwin-arm64/iphone-paired","secrets":{"TOK":"top-secret-abc"}}}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{job}",
                        job.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else {
                    std::thread::sleep(Duration::from_millis(200));
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\nConnection: close\r\n\r\n{\"idle\":true}",
                    );
                }
            } else if path == "/runner/result" {
                results_c.lock().unwrap().push(body_str);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
                break;
            }
        }
    });

    let mut runnerd = Command::new(env!("CARGO_BIN_EXE_runnerd"))
        .arg("--backend=macos")
        .env("CAOS_SERVER_URL", format!("http://{addr}"))
        .env(
            "CAOS_HOST_PROFILES",
            "host://darwin-arm64/iphone-paired=1:preserve_home",
        )
        .env("CAOS_MACOS_WORK_ROOT", &work_root)
        .env("CAOS_BIN", &mock_caos)
        .env("CAOS_WORKER_BIN", "/bin/true")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Wait until mock `caos runner` starts and `.meta.json` exists.
    let deadline = Instant::now() + Duration::from_secs(5);
    let meta_path = work_root.join("sigterm-nonce-1/.meta.json");
    while Instant::now() < deadline {
        if pid_file.exists() && grandchild_pid_file.exists() && meta_path.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(pid_file.exists(), "mock caos did not start");
    assert!(grandchild_pid_file.exists(), "grandchild pid not written");
    assert!(meta_path.exists(), ".meta.json was not written");
    let child_pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let grandchild_pid: i32 = std::fs::read_to_string(&grandchild_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    // Send SIGTERM to runnerd and wait for clean exit.
    assert_eq!(unsafe { kill(runnerd.id() as i32, SIGTERM) }, 0);
    let exit_deadline = Instant::now() + Duration::from_secs(8);
    let status = loop {
        if let Some(status) = runnerd.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < exit_deadline,
            "runnerd did not exit promptly after SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(status.success(), "expected exit 0 on SIGTERM, got {status}");

    // Verify child PGID (leader + grandchild) is dead, workdir is wiped, and requeue:true was posted.
    std::thread::sleep(Duration::from_millis(50));
    for pid in [child_pid, grandchild_pid] {
        let kill_rc = unsafe { kill(pid, 0) };
        assert_eq!(kill_rc, -1, "expected pid {pid} to be dead");
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(ESRCH));
    }
    assert!(!work_root.join("sigterm-nonce-1").exists());

    let polls = seen_polls.lock().unwrap();
    assert!(!polls.is_empty());
    let p: serde_json::Value = serde_json::from_str(&polls[0]).unwrap();
    // Exact blob OID under `required.base` for "host://darwin-arm64/iphone-paired", never `{}`.
    assert!(p["required"]["base"].as_str().unwrap().len() == 40);

    let results = seen_results.lock().unwrap();
    assert_eq!(
        results.len(),
        1,
        "expected exactly 1 requeue POST: {results:?}"
    );
    let r: serde_json::Value = serde_json::from_str(&results[0]).unwrap();
    assert_eq!(r["req"], "1111111111111111111111111111111111111111");
    assert_eq!(r["nonce"], "sigterm-nonce-1");
    assert_eq!(r["requeue"], true);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn runnerd_macos_preflight_blocks_poll_until_ready() {
    let root = std::env::temp_dir().join(format!("runnerd-it-preflight-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let work_root = root.join("runs");
    std::fs::create_dir_all(&work_root).unwrap();

    let gate = root.join("ready");
    let count_file = root.join("checks");
    let preflight = format!(
        "echo check >> \"{}\"; test -f \"{}\"",
        count_file.display(),
        gate.display()
    );

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let first_poll = Arc::new(Mutex::new(None));
    let first_poll_c = Arc::clone(&first_poll);

    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream);
            let mut req_line = String::new();
            if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                continue;
            }
            let path = req_line.split_whitespace().nth(1).unwrap_or("").to_string();
            let mut len = 0usize;
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
                if let Some((k, v)) = h.split_once(':') {
                    if k.eq_ignore_ascii_case("content-length") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            let mut body = vec![0u8; len];
            if len > 0 {
                let _ = reader.read_exact(&mut body);
            }
            if path == "/runner/poll" {
                let mut guard = first_poll_c.lock().unwrap();
                if guard.is_none() {
                    *guard = Some(Instant::now());
                }
            }
            let _ = reader.into_inner().write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\nConnection: close\r\n\r\n{\"idle\":true}",
            );
        }
    });

    let mut runnerd = Command::new(env!("CARGO_BIN_EXE_runnerd"))
        .arg("--backend=macos")
        .env("CAOS_SERVER_URL", format!("http://{addr}"))
        .env(
            "CAOS_HOST_PROFILES",
            "host://darwin-arm64/iphone-paired=1:preserve_home",
        )
        .env("CAOS_MACOS_WORK_ROOT", &work_root)
        .env("CAOS_MACOS_PREFLIGHT_CMD_IPHONE_PAIRED", &preflight)
        .env("CAOS_MACOS_PREFLIGHT_RETRY_SECS", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // Wait for at least 1 failed preflight check while confirming NO poll arrived yet.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if count_file.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(count_file.exists(), "preflight command never executed");
    std::thread::sleep(Duration::from_millis(250));
    assert!(
        first_poll.lock().unwrap().is_none(),
        "runnerd polled before preflight passed"
    );

    // Flip the preflight gate and verify polling starts shortly after.
    std::fs::write(&gate, "ok").unwrap();
    let poll_deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < poll_deadline {
        if first_poll.lock().unwrap().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        first_poll.lock().unwrap().is_some(),
        "runnerd did not begin polling after preflight recovered"
    );

    assert_eq!(unsafe { kill(runnerd.id() as i32, SIGTERM) }, 0);
    let _ = runnerd.wait();
    let _ = std::fs::remove_dir_all(&root);
}
