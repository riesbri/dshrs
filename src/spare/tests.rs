use super::*;
use std::os::fd::AsRawFd;

fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

#[test]
fn only_window_variables_may_differ() {
    let held = map(json!({"PATH": "/bin", "TERM_SESSION_ID": "a", "HERDR_PANE_ID": "1"}));
    let wanted = map(json!({"PATH": "/bin", "HERDR_PANE_ID": "2", "TMUX_PANE": "%1"}));
    assert_eq!(
        window_changes(&held, &wanted).unwrap(),
        map(json!({"TERM_SESSION_ID": null, "HERDR_PANE_ID": "2", "TMUX_PANE": "%1"}))
    );
    assert_eq!(window_changes(&held, &held).unwrap(), Map::new());
    // Changed, added and removed alike; the answer names it without its value.
    for wanted in [
        json!({"PATH": "/usr/bin"}),
        json!({"PATH": "/bin", "API_KEY": "secret"}),
        json!({}),
    ] {
        let mut wanted = map(wanted);
        wanted.insert("TERM_SESSION_ID".into(), "a".into());
        wanted.insert("HERDR_PANE_ID".into(), "1".into());
        let name = window_changes(&held, &wanted).unwrap_err();
        assert!(["PATH", "API_KEY"].contains(&name.as_str()), "{name}");
    }
    // The identity macOS gives each launch of a terminal app is not a window's.
    let app = map(json!({"PATH": "/bin", "XPC_SERVICE_NAME": "application.term.1"}));
    let relaunched = map(json!({"PATH": "/bin", "XPC_SERVICE_NAME": "application.term.2"}));
    assert_eq!(
        window_changes(&app, &relaunched).unwrap_err(),
        "XPC_SERVICE_NAME"
    );
}

#[test]
fn messages_carry_descriptors_that_are_not_inherited() {
    let (from, to) = UnixStream::pair().unwrap();
    let (mut kept, passed) = UnixStream::pair().unwrap();
    // Longer than one read, with the descriptors on its first byte.
    let text = "x".repeat(40_000);
    let line = json!({"text": text});
    let soon = Instant::now() + Duration::from_secs(5);
    let sender = thread::spawn(move || {
        send(&from, &line, &[passed.as_fd()], soon).unwrap();
        (from, passed)
    });
    let (message, mut descriptors) = receive(&to, soon).unwrap();
    drop(sender.join().unwrap());
    assert_eq!(message["text"], text);
    let received = descriptors.pop().unwrap();
    assert!(descriptors.is_empty());
    // SAFETY: `received` is open.
    let flags = unsafe { libc::fcntl(received.as_raw_fd(), libc::F_GETFD) };
    assert_ne!(flags & libc::FD_CLOEXEC, 0);
    UnixStream::from(received).write_all(b"hi").unwrap();
    let mut heard = String::new();
    kept.read_to_string(&mut heard).unwrap();
    assert_eq!(heard, "hi");
    // A peer that leaves mid-message is an end, not a message.
    let (from, to) = UnixStream::pair().unwrap();
    (&from).write_all(b"{\"half\":").unwrap();
    drop(from);
    assert_eq!(
        receive(&to, soon).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
}

#[test]
fn a_call_leaves_other_frames_for_the_window() {
    let (stream, mut peer) = UnixStream::pair().unwrap();
    let mut plugin = Plugin {
        stream,
        received: Vec::new(),
    };
    let ready = "{\"method\":\"bridge/ready\"}\n";
    let reply = "{\"id\":\"spare/adopt\",\"result\":{\"accepted\":true}}\n";
    let later = "{\"method\":\"later\"}\n{\"meth";
    peer.write_all(format!("{ready}{reply}{later}").as_bytes())
        .unwrap();
    let second = Duration::from_secs(1);
    let answer = plugin.call("spare/adopt", &json!({}), second).unwrap();
    assert_eq!(answer["accepted"], true);
    assert_eq!(plugin.received, format!("{ready}{later}").as_bytes());
    // The window's bridge reads those first, then the live connection.
    let mut bridge = crate::bridge::Bridge::adopt(
        plugin.stream,
        plugin.received,
        crate::wake::Waker::detached(),
    );
    peer.write_all(b"od\":\"live\"}\n").unwrap();
    let mut methods = Vec::new();
    let deadline = Instant::now() + second;
    while methods.len() < 3 && Instant::now() < deadline {
        if let Some(frame) = bridge.next().unwrap() {
            methods.push(frame["method"].as_str().unwrap().to_owned());
        }
    }
    assert_eq!(methods, ["bridge/ready", "later", "live"]);
}

#[test]
fn an_unanswered_call_ends_in_time() {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let mut plugin = Plugin {
        stream,
        received: Vec::new(),
    };
    let started = Instant::now();
    let limit = Duration::from_millis(50);
    assert!(plugin.call("spare/adopt", &json!({}), limit).is_err());
    assert!(started.elapsed() < Duration::from_secs(2));
}

/// A holder around `cat`, which exits when its input closes as Harness does.
fn held(born: SystemTime) -> (Held, UnixStream) {
    let mut child = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let pipes = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let (stream, peer) = UnixStream::pair().unwrap();
    let held = Held {
        pipes,
        noise: fs::File::open("/dev/null").unwrap(),
        plugin: Plugin {
            stream,
            received: Vec::new(),
        },
        harness: Harness {
            child,
            _bridge: Endpoint::create().unwrap().0,
            _optimization: None,
        },
        launch: json!({}),
        env: Map::new(),
        stamps: stamps(&json!({})),
        born,
    };
    (held, peer)
}

#[test]
fn an_old_spare_is_not_handed_over() {
    let dir = env::temp_dir().join(format!("dshrs-spare-age-{}", std::process::id()));
    let _ = fs::remove_file(&dir);
    let listener = UnixListener::bind(&dir).unwrap();
    fs::remove_file(&dir).unwrap();
    let now = SystemTime::now();
    // Past its age, and with a clock that was set back.
    for born in [now - MAX_AGE, now + Duration::from_secs(60)] {
        let (mut old, _peer) = held(born);
        assert!(old.wait(&listener).unwrap().is_none());
        // Asleep in `poll` until a window came, it must look again.
        let reason = old.adopt(&json!({"env": {}})).unwrap_err();
        assert_eq!(reason, "the spare was too old");
    }
}

#[test]
fn a_window_in_another_directory_is_refused() {
    let (mut fit, _peer) = held(SystemTime::now());
    let elsewhere = json!(stamp(&env::temp_dir()));
    for actual in [Value::Null, elsewhere] {
        let claim = json!({"env": {}, "actual directory": actual});
        assert_eq!(
            fit.adopt(&claim).unwrap_err(),
            "the folder was moved or replaced"
        );
    }
}

#[test]
fn harness_is_not_booted_under_a_name_its_directory_lost() {
    for directory in [env::temp_dir(), "/nonexistent".into()] {
        let launch = json!({"directory": directory, "home": "/nonexistent", "dsh": "false"});
        let Err(error) = Held::boot(&launch) else {
            panic!("booted")
        };
        assert_eq!(error.to_string(), "the folder was moved or replaced");
    }
}

#[test]
fn one_deadline_covers_a_whole_message() {
    let limit = Duration::from_millis(300);
    // Each byte arrives well within the limit, the line never does.
    let (from, to) = UnixStream::pair().unwrap();
    let drip = thread::spawn(move || {
        while (&from).write_all(b"x").is_ok() {
            thread::sleep(Duration::from_millis(50));
        }
    });
    let started = Instant::now();
    let error = receive(&to, started + limit).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(started.elapsed() < limit * 4, "{:?}", started.elapsed());
    drop(to);
    drip.join().unwrap();
    // Nobody reads, or only a little at a time.
    for reads in [false, true] {
        let (from, to) = UnixStream::pair().unwrap();
        let sip = thread::spawn(move || {
            let started = Instant::now();
            while started.elapsed() < limit * 3 {
                if reads {
                    let _ = (&to).read(&mut [0; 512]).unwrap();
                }
                thread::sleep(Duration::from_millis(20));
            }
        });
        let started = Instant::now();
        let long = Value::String("x".repeat(4 * 1024 * 1024));
        let error = send(&from, &long, &[], started + limit).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < limit * 2, "{:?}", started.elapsed());
        drop(from);
        sip.join().unwrap();
    }
}

#[test]
fn connecting_to_a_holder_that_never_accepts_does_not_wait() {
    let path = env::temp_dir().join(format!("dshrs-spare-full-{}", std::process::id()));
    let _ = fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    rustix::net::listen(&listener, 0).unwrap();
    let started = Instant::now();
    let mut queued = Vec::new();
    // Its queue has some length; past that every attempt fails at once.
    while let Ok(stream) = connect_now(&path) {
        queued.push(stream);
        assert!(queued.len() < 1000);
    }
    assert!(started.elapsed() < Duration::from_secs(1));
    fs::remove_file(&path).unwrap();
}

#[test]
fn a_waiting_spare_retires_when_something_it_read_changes() {
    let home = env::temp_dir().join(format!("dshrs-spare-home-{}", std::process::id()));
    fs::create_dir_all(home.join("storages")).unwrap();
    let path = home.join("socket");
    let _ = fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let (mut old, _peer) = held(SystemTime::now());
    old.launch = json!({"home": home});
    old.stamps = stamps(&old.launch);
    let (ended, outcome) = std::sync::mpsc::channel();
    thread::spawn(move || ended.send(old.wait(&listener).map(|window| window.is_none())));
    assert!(outcome.recv_timeout(Duration::from_millis(300)).is_err());
    fs::write(home.join("storages/schedule.json"), "{}").unwrap();
    let ended = outcome.recv_timeout(Duration::from_secs(15));
    fs::remove_dir_all(&home).unwrap();
    let reason = ended.expect("still waiting").unwrap_err().to_string();
    assert!(reason.ends_with("schedule.json changed"), "{reason}");
}

#[test]
fn a_harness_without_either_pipe_has_hung_up() {
    for closed in [None, Some(0), Some(1)] {
        // Stands in for a Harness that keeps running with the other pipe.
        let script = match closed {
            None => "exec sleep 5",
            Some(0) => "exec sleep 5 <&-",
            _ => "exec sleep 5 >&-",
        };
        let mut child = Command::new("sh")
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let ready = Ready {
            input: child.stdin.take().unwrap(),
            output: child.stdout.take().unwrap(),
            bridge: UnixStream::pair().unwrap().0,
            received: Vec::new(),
            log: PathBuf::new(),
            noise: fs::File::open("/dev/null").unwrap(),
            holder: UnixStream::pair().unwrap().0,
        };
        let deadline = Instant::now() + Duration::from_millis(500);
        while !ready.hung_up() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(ready.hung_up(), closed.is_some(), "{closed:?}");
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
