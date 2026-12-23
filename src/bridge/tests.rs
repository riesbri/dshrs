use super::*;

#[test]
fn plugin_connects_back_over_a_private_socket() {
    let mut bridge = Bridge::prepare(crate::wake::Waker::detached()).unwrap();
    let mode = fs::metadata(&bridge.endpoint.as_ref().unwrap().dir)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
    let patch = fs::read_to_string(bridge.patch().unwrap()).unwrap();
    assert!(patch.contains("dshrs-bridge.mjs") && patch.contains(SOCKET_FILE));
    let socket = socket_path(&bridge.endpoint.as_ref().unwrap().dir);
    let mut plugin = UnixStream::connect(&socket).unwrap();
    writeln!(
        plugin,
        r#"{{"jsonrpc":"2.0","method":"bridge/ready","params":{{}}}}"#
    )
    .unwrap();
    let frame = loop {
        if let Ok(Some(frame)) = bridge.next() {
            break frame;
        }
    };
    assert_eq!(frame["method"], "bridge/ready");
    assert!(bridge.connected());
    let (id, _send) = bridge
        .request("session/interrupt", json!({"sessionId": "s"}), None)
        .unwrap();
    let mut line = String::new();
    BufReader::new(&plugin).read_line(&mut line).unwrap();
    assert!(line.contains("session/interrupt") && line.contains(&format!("\"id\":{id}")));
    drop(plugin);
    let dir = bridge.endpoint.as_ref().unwrap().dir.clone();
    drop(bridge);
    assert!(!dir.exists());
}

fn connect(bridge: &Bridge) -> UnixStream {
    let plugin = UnixStream::connect(socket_path(&bridge.endpoint.as_ref().unwrap().dir)).unwrap();
    // A hang guard. macOS refuses socket options (EINVAL) once the other
    // end has already closed, in which case a read returns EOF at once.
    let _ = plugin.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    plugin
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    // A hang guard, not a performance threshold.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "{what}");
        thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// Shutdown closes the socket for both sides even though the reader
/// thread holds its own clone, so the plugin sees EOF, the reader exits,
/// and nothing further can be written.
#[test]
fn shutdown_closes_the_connection_and_ends_the_reader() {
    let mut bridge = Bridge::prepare(crate::wake::Waker::detached()).unwrap();
    let mut plugin = connect(&bridge);
    writeln!(plugin, r#"{{"jsonrpc":"2.0","method":"bridge/ready"}}"#).unwrap();
    wait_until("the plugin never connected", || {
        matches!(bridge.next(), Ok(Some(_)))
    });
    assert!(bridge.connected());
    bridge.shutdown();
    assert!(!bridge.connected());
    assert!(
        bridge
            .request("session/interrupt", json!({}), None)
            .is_err()
    );
    let mut line = String::new();
    assert_eq!(BufReader::new(&plugin).read_line(&mut line).unwrap(), 0);
    wait_until("the reader thread did not exit", || {
        bridge.reader_finished()
    });
    bridge.shutdown(); // idempotent
}

/// Retirement can land after the reader accepted the plugin but
/// before it published the connection. Whatever the interleaving, the
/// connection must not survive: the reader would otherwise keep its own
/// handle, stay blocked reading, and leave the plugin connected.
#[test]
fn shutdown_racing_connection_publication_still_closes_it() {
    let (accepted, wait_accept) = std::sync::mpsc::channel();
    let (release, wait_release) = std::sync::mpsc::channel::<()>();
    let mut bridge = Bridge::prepare_with(crate::wake::Waker::detached(), PACING, move || {
        accepted.send(()).unwrap();
        let _ = wait_release.recv();
    })
    .unwrap();
    let plugin = connect(&bridge);
    wait_accept
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the connection was not accepted");
    // Retire while the reader holds the accepted socket unpublished, then
    // let it publish. The receiver stays alive, as it does in the window
    // between `shutdown` and dropping the bridge.
    bridge.shutdown();
    release.send(()).unwrap();
    let mut line = String::new();
    assert_eq!(
        BufReader::new(&plugin).read_line(&mut line).unwrap(),
        0,
        "the plugin was left connected"
    );
    wait_until("the reader thread did not exit", || {
        bridge.reader_finished()
    });
    assert!(!bridge.connected());
    assert!(matches!(bridge.next(), Ok(None) | Err(_)));
    assert!(!bridge.connected(), "a retired bridge cannot reconnect");
}

/// Retiring a bridge the plugin never connected to wakes the reader
/// out of `accept`, so it exits and releases the listener; a plugin that
/// arrives afterwards is refused and never published.
#[test]
fn shutdown_before_the_plugin_connects_ends_the_reader() {
    let mut bridge = Bridge::prepare(crate::wake::Waker::detached()).unwrap();
    bridge.shutdown();
    wait_until("the reader thread did not exit", || {
        bridge.reader_finished()
    });
    assert!(UnixStream::connect(socket_path(&bridge.endpoint.as_ref().unwrap().dir)).is_err());
    assert!(bridge.next().is_err() && !bridge.connected());
    bridge.shutdown(); // idempotent
}

/// Dropping a bridge that never connected must not leave its reader
/// thread blocked in `accept` for the rest of the process.
#[test]
fn dropping_an_unconnected_bridge_ends_the_reader() {
    let mut bridge = Bridge::prepare(crate::wake::Waker::detached()).unwrap();
    // Take the reader's handle out first: dropping the bridge drops the
    // handle with it, and a detached thread can no longer be observed.
    // The placeholder thread exits at once and is never inspected.
    let reader = std::mem::replace(&mut bridge.reader, thread::spawn(|| {}));
    let dir = bridge.endpoint.as_ref().unwrap().dir.clone();
    assert!(!reader.is_finished());
    drop(bridge);
    assert!(!dir.exists());
    wait_until("the reader thread outlived its bridge", || {
        reader.is_finished()
    });
    reader.join().unwrap();
}

/// A connection accepted but not yet taken from the channel is
/// closed as well; it must not outlive a retired bridge.
#[test]
fn shutdown_closes_a_connection_not_yet_taken() {
    let (wakeups, waker, _input) = crate::wake::channel();
    let mut bridge = Bridge::prepare(waker).unwrap();
    let plugin = connect(&bridge);
    // The reader publishes the connection, then rings.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    assert!(
        wakeups.wait(Some(deadline)).is_some(),
        "the connection was not accepted"
    );
    assert!(
        !bridge.connected(),
        "the connection is still in the channel"
    );
    bridge.shutdown();
    let mut line = String::new();
    assert_eq!(BufReader::new(&plugin).read_line(&mut line).unwrap(), 0);
    wait_until("the reader thread did not exit", || {
        bridge.reader_finished()
    });
}

/// A connected bridge whose plugin end reads nothing until the test does.
fn connected(pacing: Pacing) -> (Bridge, UnixStream) {
    let mut bridge = Bridge::prepare_with(crate::wake::Waker::detached(), pacing, || {}).unwrap();
    let mut plugin = connect(&bridge);
    writeln!(plugin, r#"{{"jsonrpc":"2.0","method":"bridge/ready"}}"#).unwrap();
    wait_until("the plugin never connected", || {
        matches!(bridge.next(), Ok(Some(_)))
    });
    (bridge, plugin)
}

fn pad(bytes: usize) -> Value {
    json!({"pad": "x".repeat(bytes)})
}

/// Blocks the writer on a frame that cannot be written in full.
fn stall(bridge: &mut Bridge) -> SendHandle {
    bridge.shrink_send_buffer();
    bridge.request("test/fill", pad(64 * 1024), None).unwrap().1
}

fn queued_bytes(bridge: &Bridge) -> usize {
    bridge
        .writer
        .as_ref()
        .unwrap()
        .queued_bytes
        .load(Ordering::Acquire)
}

/// Requests are bounded by bytes, including the frame being
/// written, and by frames waiting behind it; anything over is refused
/// unsent, and a single frame over the byte bound is never accepted.
#[test]
fn the_queue_is_bounded_by_bytes_and_frames() {
    let (mut bridge, _plugin) = connected(PACING);
    assert_eq!(
        bridge.request("test/fill", pad(QUEUED_BYTES), None).err(),
        Some(Refused::TooLarge)
    );
    let _stalled = stall(&mut bridge);
    assert_eq!(
        bridge
            .request("test/fill", pad(QUEUED_BYTES - 32 * 1024), None)
            .err(),
        Some(Refused::Busy),
        "the blocked frame still counts against the byte bound"
    );
    let mut handles = Vec::new();
    while let Ok((_, handle)) = bridge.request("test/fill", json!({}), None) {
        handles.push(handle);
        assert!(
            handles.len() <= QUEUED_FRAMES,
            "the frame bound was not enforced"
        );
    }
    assert!(handles.len() >= QUEUED_FRAMES - 1, "{}", handles.len());
    assert!(queued_bytes(&bridge) <= QUEUED_BYTES);
    assert_eq!(
        bridge.request("test/fill", json!({}), None).err(),
        Some(Refused::Busy)
    );
    assert!(
        bridge.connected(),
        "a full queue does not retire the bridge"
    );
}

/// A plugin that drains nothing for the stall limit retires the
/// bridge, and the writer thread ends.
#[test]
fn a_sustained_stall_retires_the_connection() {
    let (mut bridge, _plugin) = connected(Pacing {
        poll: Duration::from_millis(10),
        stall_limit: Duration::from_millis(100),
    });
    let _stalled = stall(&mut bridge);
    let mut lost = None;
    wait_until("the stall was never detected", || {
        lost = bridge.next().err();
        lost.is_some()
    });
    assert_eq!(lost, Some(Lost::Stalled));
    assert!(!bridge.connected());
    wait_until("the writer did not exit", || bridge.writer_finished());
}

/// A pause shorter than the stall limit is not a stall: once the
/// plugin reads again, every frame arrives whole and in order.
#[test]
fn a_transient_stall_is_tolerated() {
    let (mut bridge, plugin) = connected(Pacing {
        poll: Duration::from_millis(10),
        stall_limit: Duration::from_secs(5),
    });
    let _stalled = stall(&mut bridge);
    let (id, _handle) = bridge
        .request("session/interrupt", json!({}), None)
        .unwrap();
    // Several polls without progress, well inside the limit.
    thread::sleep(Duration::from_millis(100));
    assert_eq!(bridge.next(), Ok(None));
    let mut reader = BufReader::new(&plugin);
    let mut ids = Vec::new();
    while ids.last() != Some(&id) {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        ids.push(
            serde_json::from_str::<Value>(&line).unwrap()["id"]
                .as_u64()
                .unwrap(),
        );
    }
    assert_eq!(ids, [id - 1, id]);
    assert!(bridge.connected() && !bridge.writer_finished());
}

/// Shutdown during a stall returns without waiting for the
/// writer; the writer then fails at once and exits, and a request it
/// had not begun is never written.
#[test]
fn shutdown_during_a_stall_never_waits_for_the_writer() {
    let (mut bridge, plugin) = connected(PACING);
    let stalled = stall(&mut bridge);
    let (id, queued) = bridge
        .request("session/interrupt", json!({}), None)
        .unwrap();
    bridge.shutdown();
    assert!(queued.cancel(), "a queued request is still withdrawable");
    drop(stalled);
    wait_until("the writer did not exit", || bridge.writer_finished());
    wait_until("the reader did not exit", || bridge.reader_finished());
    let mut received = String::new();
    std::io::Read::read_to_string(&mut &plugin, &mut received).unwrap();
    assert!(
        !received.contains(&format!("\"id\":{id},")),
        "{}",
        received.len()
    );
}

/// The writer claims a frame or the caller withdraws it, never
/// both, however the two race.
#[test]
fn a_frame_is_either_withdrawn_or_written() {
    let (mut bridge, plugin) = connected(PACING);
    let (ids, received) = std::sync::mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(plugin).lines() {
            let Ok(line) = line else { return };
            let frame: Value = serde_json::from_str(&line).unwrap();
            if ids.send(frame["id"].as_u64().unwrap()).is_err() {
                return;
            }
        }
    });
    let mut withdrawn = Vec::new();
    let mut kept = Vec::new();
    for n in 0..2_000 {
        let (id, handle) = loop {
            match bridge.request("session/interrupt", json!({}), None) {
                Ok(queued) => break queued,
                Err(Refused::Busy) => thread::yield_now(),
                Err(refused) => panic!("{refused}"),
            }
        };
        if n % 2 == 0 {
            // Races the writer: either outcome is fine, but it must hold.
            if handle.cancel() {
                withdrawn.push(id);
            }
        } else {
            kept.push((id, handle));
        }
    }
    let last = kept.last().unwrap().0;
    let mut seen = Vec::new();
    while seen.last() != Some(&last) {
        seen.push(
            received
                .recv_timeout(Duration::from_secs(5))
                .expect("a kept frame was never written"),
        );
    }
    assert!(withdrawn.iter().all(|id| !seen.contains(id)));
    assert!(kept.iter().all(|(id, _)| seen.contains(id)));
    assert!(
        seen.windows(2).all(|pair| pair[0] < pair[1]),
        "frames stay in order"
    );
}

/// A frame whose owner's deadline passes while it waits behind a
/// stalled one must not begin once the plugin reads again, even if the
/// event loop has not yet processed that deadline.
#[test]
fn an_overdue_queued_frame_is_never_begun() {
    let (mut bridge, plugin) = connected(PACING);
    let stalled = stall(&mut bridge);
    let (late, overdue) = bridge
        .request("session/interrupt", json!({}), Some(Instant::now()))
        .unwrap();
    let (kept, _kept) = bridge
        .request(
            "models/list",
            json!({}),
            Some(Instant::now() + Duration::from_secs(60)),
        )
        .unwrap();
    drop(stalled);
    let mut reader = BufReader::new(&plugin);
    let mut ids = Vec::new();
    while ids.last() != Some(&kept) {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        ids.push(
            serde_json::from_str::<Value>(&line).unwrap()["id"]
                .as_u64()
                .unwrap(),
        );
    }
    assert!(
        !ids.contains(&late),
        "an overdue frame was written: {ids:?}"
    );
    assert!(overdue.cancel(), "the overdue frame is reported unsent");
}

/// Drains the bridge the way the event loop does (wait, rearm, then read
/// until empty) until the connection is lost. A wait that times out
/// means a producer published without ringing, or rang before it
/// published: a lost wakeup.
fn drain_until_lost(wakeups: &crate::wake::Wakeups, bridge: &mut Bridge) -> (Vec<Value>, Lost) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut frames = Vec::new();
    loop {
        assert!(wakeups.wait(Some(deadline)).is_some(), "a wakeup was lost");
        wakeups.rearm();
        loop {
            match bridge.next() {
                Ok(Some(frame)) => frames.push(frame),
                Ok(None) => break,
                Err(lost) => return (frames, lost),
            }
        }
    }
}

/// A line longer than any frame the plugin can write ends the
/// connection as a protocol violation, published before its ring. The
/// longest legitimate frame still arrives; nothing after the violation
/// is read, and the reader exits without buffering the rest.
#[test]
fn an_oversized_line_is_a_protocol_violation() {
    let (wakeups, waker, _input) = crate::wake::channel();
    let mut bridge = Bridge::prepare(waker).unwrap();
    let mut plugin = connect(&bridge);
    let frame = |pad: usize| {
        format!(
            r#"{{"jsonrpc":"2.0","method":"test/pad","params":{{"pad":"{}"}}}}"#,
            "x".repeat(pad)
        )
    };
    let longest = frame(MAX_LINE - frame(0).len() - 1);
    assert_eq!(longest.len() + 1, MAX_LINE);
    writeln!(plugin, "{longest}").unwrap();
    writeln!(plugin, "not a frame").unwrap();
    // Exactly one byte too many, so the reader consumes all of it.
    plugin.write_all(&vec![b'x'; MAX_LINE + 1]).unwrap();
    writeln!(plugin, r#"{{"jsonrpc":"2.0","method":"test/after"}}"#).unwrap();
    let (frames, lost) = drain_until_lost(&wakeups, &mut bridge);
    assert_eq!(lost, Lost::Oversized);
    let methods: Vec<_> = frames.iter().map(|frame| &frame["method"]).collect();
    assert_eq!(methods, ["test/pad"], "only frames before the violation");
    assert_eq!(
        frames[0]["params"]["pad"].as_str().unwrap().len(),
        MAX_LINE - frame(0).len() - 1
    );
    assert!(!bridge.connected());
    wait_until("the reader thread did not exit", || {
        bridge.reader_finished()
    });
}

/// The plugin only ever writes UTF-8, so a line that is not is a
/// protocol violation, not a disconnection.
#[test]
fn a_line_that_is_not_utf8_is_a_protocol_violation() {
    let (wakeups, waker, _input) = crate::wake::channel();
    let mut bridge = Bridge::prepare(waker).unwrap();
    let mut plugin = connect(&bridge);
    writeln!(plugin, r#"{{"jsonrpc":"2.0","method":"bridge/ready"}}"#).unwrap();
    plugin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"\xff\"}\n")
        .unwrap();
    let (frames, lost) = drain_until_lost(&wakeups, &mut bridge);
    assert_eq!(lost, Lost::NotUtf8);
    assert_eq!(frames.len(), 1);
    wait_until("the reader thread did not exit", || {
        bridge.reader_finished()
    });
}

/// A plugin that writes `count` 1 KiB frames from its own thread, then
/// closes. Far more than the inbound queue plus any socket buffer, so
/// it can only finish once the event loop has taken most of them.
fn flood(bridge: &Bridge, count: usize) -> thread::JoinHandle<()> {
    let mut plugin = connect(bridge);
    thread::spawn(move || {
        for n in 0..count {
            let frame = json!({"jsonrpc": "2.0", "method": "test/flood",
                    "params": {"n": n, "pad": "x".repeat(1024)}});
            if writeln!(plugin, "{frame}").is_err() {
                return;
            }
        }
    })
}

/// The inbound queue is bounded. While the loop takes nothing,
/// the reader stops and the backlog stays with the plugin; polling never
/// blocks. Draining then delivers every frame once, in order, with no
/// lost wakeup, followed by the plugin's close.
#[test]
fn a_full_inbound_queue_backpressures_the_plugin_without_blocking_the_loop() {
    let (wakeups, waker, _input) = crate::wake::channel();
    let mut bridge = Bridge::prepare(waker).unwrap();
    let count = 4 * 1024;
    let plugin = flood(&bridge, count);
    // Long enough for an unbounded reader to take every frame.
    let waited = Instant::now();
    while !plugin.is_finished() && waited.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!plugin.is_finished(), "the backlog was not pushed back");
    let started = Instant::now();
    assert!(matches!(bridge.next(), Ok(Some(_))));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "polling blocked"
    );
    let (frames, lost) = drain_until_lost(&wakeups, &mut bridge);
    assert_eq!(lost, Lost::Closed);
    let order: Vec<_> = frames
        .iter()
        .map(|frame| frame["params"]["n"].as_u64().unwrap())
        .collect();
    assert_eq!(order, (1..count as u64).collect::<Vec<_>>());
    plugin.join().unwrap();
}

/// Retiring the bridge while its reader is blocked on a full queue
/// releases the reader, and the plugin sees the close.
#[test]
fn dropping_a_bridge_releases_a_reader_blocked_on_a_full_queue() {
    let mut bridge = Bridge::prepare(crate::wake::Waker::detached()).unwrap();
    let plugin = flood(&bridge, 4 * 1024);
    wait_until("the plugin never connected", || {
        matches!(bridge.next(), Ok(Some(_)))
    });
    thread::sleep(Duration::from_millis(200));
    let reader = std::mem::replace(&mut bridge.reader, thread::spawn(|| {}));
    assert!(!reader.is_finished(), "the reader is blocked on the queue");
    drop(bridge);
    wait_until("the reader outlived its bridge", || reader.is_finished());
    wait_until("the plugin was left connected", || plugin.is_finished());
}

/// A line of the largest valid size is still read whole,
/// but its buffer is not kept for the small frames that follow it.
#[test]
fn a_large_line_buffer_is_released_before_the_next_read() {
    let mut input = vec![b'x'; MAX_LINE - 1];
    input.extend_from_slice(b"\n{}\n{}\n");
    let mut stream = BufReader::new(input.as_slice());
    let mut line = Vec::new();
    read_line(&mut stream, &mut line).unwrap();
    assert_eq!(line.len(), MAX_LINE, "the valid limit is unchanged");
    assert!(line.capacity() > RETAINED_LINE);
    read_line(&mut stream, &mut line).unwrap();
    assert_eq!(line, b"{}\n");
    assert!(line.capacity() <= RETAINED_LINE, "{}", line.capacity());
    // An ordinary buffer is reused, not reallocated per frame.
    let reused = line.as_ptr();
    read_line(&mut stream, &mut line).unwrap();
    assert_eq!(line.as_ptr(), reused);
    assert_eq!(read_line(&mut stream, &mut line), Err(Lost::Closed));
}
