use super::*;
use crate::wake;
use serde_json::{Value, json};
use std::{io::PipeReader, os::fd::OwnedFd, time::Duration};

const GUARD: Duration = Duration::from_secs(3);

struct ReadWithGuard(PipeReader);

impl Read for ReadWithGuard {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut fd = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd is borrowed and the poll slot is live for this call.
        let ready = unsafe { libc::poll(&mut fd, 1, GUARD.as_millis() as libc::c_int) };
        match ready {
            -1 => Err(io::Error::last_os_error()),
            0 => Err(io::ErrorKind::TimedOut.into()),
            _ => self.0.read(buf),
        }
    }
}

fn pipe(fill: bool) -> (ReadWithGuard, ChildStdin, usize) {
    let (reader, writer) = io::pipe().unwrap();
    let mut writer = ChildStdin::from(OwnedFd::from(writer));
    let mut filled = 0;
    if fill {
        set_nonblocking(&writer).unwrap();
        loop {
            match writer.write(&[b'x'; 4096]) {
                Ok(n) => filled += n,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("fill test pipe: {error}"),
            }
        }
        // The first loop can leave space for a small JSON-RPC write.
        loop {
            match writer.write(b"x") {
                Ok(n) => filled += n,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("fill last test pipe bytes: {error}"),
            }
        }
        assert_ne!(filled, 0);
    }
    (ReadWithGuard(reader), writer, filled)
}

fn request(id: u64) -> Frame {
    Frame::request(id, "ordinary", Value::Null).unwrap()
}

fn response(id: u64, body: Value) -> Frame {
    Frame::response(json!(id), body).unwrap()
}

fn teardown() -> Frame {
    Frame::request(99, "shutdown", Value::Null).unwrap()
}

fn until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + GUARD;
    while !predicate() {
        assert!(Instant::now() < deadline, "writer test did not reach phase");
        thread::yield_now();
    }
}

fn backpressured(outbox: &Outbox) {
    until(|| outbox.0.backpressured.load(Ordering::Acquire));
}

fn read_tail(mut input: ReadWithGuard, filled: usize) -> Vec<Value> {
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes).unwrap();
    assert_eq!(&bytes[..filled], vec![b'x'; filled]);
    assert!(bytes.ends_with(b"\n"));
    bytes[filled..]
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect()
}

#[test]
fn force_wakes_idle_poll_without_waiting_for_child_or_pipe_io() {
    let (mut input, writer, _) = pipe(false);
    let outbox = Outbox::spawn(writer, Waker::detached()).unwrap();
    until(|| outbox.0.polling_idle.load(Ordering::Acquire));
    outbox.force();
    let mut bytes = Vec::new();
    assert_eq!(input.read_to_end(&mut bytes).unwrap(), 0);
    assert!(outbox.take_failure().is_none());
}

#[test]
fn full_pipe_does_not_claim_and_shutdown_drains_only_committed_replies() {
    let (input, writer, filled) = pipe(true);
    let outbox = Outbox::spawn(writer, Waker::detached()).unwrap();
    let first = outbox.enqueue(request(1), Class::Ordinary, None).unwrap();
    backpressured(&outbox);
    assert!(first.cancel(), "an EAGAIN attempt did not transmit a byte");
    outbox.respond(response(10, Value::Null)).unwrap();
    let obsolete = outbox.enqueue(request(2), Class::Ordinary, None).unwrap();
    outbox.respond(response(11, Value::Null)).unwrap();
    outbox.shutdown(teardown());
    assert!(matches!(
        outbox.enqueue(request(3), Class::Ordinary, None),
        Err(Refused::Closed)
    ));
    assert_eq!(
        outbox.respond(response(12, Value::Null)),
        Err(Refused::Closed)
    );
    let frames = read_tail(input, filled);
    assert_eq!(
        frames
            .iter()
            .map(|f| f["id"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [10, 11, 99]
    );
    assert!(obsolete.cancel());
}

#[test]
fn authority_deadline_withdraws_a_full_pipe_head_before_ui_cancellation() {
    let (mut input, writer, filled) = pipe(true);
    let outbox = Outbox::spawn(writer, Waker::detached()).unwrap();
    let first = outbox
        .enqueue(
            request(1),
            Class::Ordinary,
            Some(Instant::now() + Duration::from_millis(500)),
        )
        .unwrap();
    backpressured(&outbox);
    // Observe actual removal before cancelling or draining any pipe bytes.
    until(|| outbox.0.queue.lock().unwrap().usage[Lane::Ordinary as usize].count == 0);
    let second = outbox.enqueue(request(2), Class::Ordinary, None).unwrap();
    let mut bytes = vec![0; filled];
    input.read_exact(&mut bytes).unwrap();
    let mut read = io::BufReader::new(input);
    let mut line = String::new();
    use io::BufRead;
    read.read_line(&mut line).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["id"], 2);
    assert!(first.cancel());
    assert!(!second.cancel());
}

#[test]
fn partial_frame_is_started_and_force_works_with_live_read_descriptor() {
    let (mut input, writer, _) = pipe(false);
    let outbox = Outbox::spawn(writer, Waker::detached()).unwrap();
    let frame = Frame::request(1, "ordinary", json!("a".repeat(512 * 1024))).unwrap();
    let first = outbox.enqueue(frame, Class::Ordinary, None).unwrap();
    let second = outbox.enqueue(request(2), Class::Ordinary, None).unwrap();
    backpressured(&outbox);
    assert!(!first.cancel());
    outbox.force();
    // Confirm the writer exited while the peer still holds the read FD;
    // draining first would itself release backpressure and mask a bug.
    until(|| outbox.0.queue.lock().unwrap().frames.is_empty());
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes).unwrap();
    assert!(bytes.starts_with(b"{"));
    assert!(!bytes.contains(&b'\n'));
    assert!(second.cancel());
    assert!(outbox.take_failure().is_none());
}

#[test]
fn epipe_on_first_syscall_leaves_the_request_definitely_unsent() {
    // Construct the writer step directly so idle poll cannot observe the
    // peer's close before we exercise the real first write syscall.
    let (_other_read, other_write, _) = pipe(false);
    let outbox = Outbox::spawn(other_write, Waker::detached()).unwrap();
    let (input, writer, _) = pipe(false);
    set_nonblocking(&writer).unwrap();
    drop(input);
    let (_control_tx, control) = UnixStream::pair().unwrap();
    let mut writer = Pipe {
        shared: &outbox.0,
        input: writer,
        control,
    };
    let (state, handle) = SendState::queued();
    let frame = request(1);
    let entry = Entry {
        charge: Charge {
            lane: Lane::Ordinary,
            bytes: frame.retained_bytes(),
        },
        frame,
        request: Some((state, None)),
    };
    let error = writer
        .send(&entry, &mut Vec::with_capacity(BUFFER))
        .unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::EPIPE));
    assert!(handle.cancel());
}

#[test]
fn pipe_loss_publishes_before_waking_and_preserves_delivery_classification() {
    let (input, writer, _) = pipe(false);
    let (wakeups, waker, _sender) = wake::channel();
    let outbox = Outbox::spawn(writer, waker).unwrap();
    let first = outbox
        .enqueue(
            Frame::request(1, "ordinary", json!("a".repeat(512 * 1024))).unwrap(),
            Class::Ordinary,
            None,
        )
        .unwrap();
    let second = outbox.enqueue(request(2), Class::Ordinary, None).unwrap();
    backpressured(&outbox);
    drop(input);
    assert!(wakeups.wait(Some(Instant::now() + GUARD)).is_some());
    assert_eq!(
        outbox.take_failure().unwrap().kind(),
        io::ErrorKind::BrokenPipe
    );
    assert!(outbox.take_failure().is_none());
    assert!(matches!(
        outbox.enqueue(request(3), Class::Ordinary, None),
        Err(Refused::Closed)
    ));
    assert!(!first.cancel());
    assert!(second.cancel());
}

#[test]
fn frame_limits_do_not_consume_the_reply_or_settlement_reservations() {
    let (_input, writer, _) = pipe(true);
    let outbox = Outbox::spawn(writer, Waker::detached()).unwrap();
    let first_reply = response(1, Value::Null);
    outbox.respond(first_reply).unwrap();
    backpressured(&outbox);
    // All the following entries remain behind the blocked reply so even
    // cancelled-but-not-destroyed allocations remain charged.
    for id in 0..LANES_FRAMES {
        drop(
            outbox
                .enqueue(request(id as u64), Class::Ordinary, None)
                .unwrap(),
        );
    }
    assert!(matches!(
        outbox.enqueue(request(1), Class::Ordinary, None),
        Err(Refused::Busy)
    ));
    for id in 1..LANES_FRAMES {
        outbox.respond(response(id as u64, Value::Null)).unwrap();
    }
    assert_eq!(outbox.respond(response(1, Value::Null)), Err(Refused::Busy));
    let _wait = outbox.enqueue(request(1), Class::Settlement, None).unwrap();
    assert!(matches!(
        outbox.enqueue(request(2), Class::Settlement, None),
        Err(Refused::Busy)
    ));
    outbox.shutdown(teardown());
}

#[test]
fn cancellation_racing_real_writes_matches_every_observed_frame() {
    let (input, writer, _) = pipe(false);
    let outbox = Outbox::spawn(writer, Waker::detached()).unwrap();
    let reader = thread::spawn(move || read_tail(input, 0));
    let mut started = Vec::new();
    for id in 100..612 {
        let deadline = Instant::now() + GUARD;
        let pending = loop {
            match outbox.enqueue(request(id), Class::Ordinary, None) {
                Ok(pending) => break pending,
                Err(Refused::Busy) if Instant::now() < deadline => thread::yield_now(),
                Err(error) => panic!("enqueue race frame: {error}"),
            }
        };
        if id % 2 == 0 {
            thread::yield_now();
        }
        if !pending.cancel() {
            started.push(id);
        }
    }
    outbox.shutdown(teardown());
    started.push(99);
    let ids = reader
        .join()
        .unwrap()
        .into_iter()
        .map(|frame| frame["id"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, started);
}

#[test]
fn only_one_large_query_can_be_retained_even_after_its_handle_is_dropped() {
    let (input, writer, filled) = pipe(true);
    let outbox = Outbox::spawn(writer, Waker::detached()).unwrap();
    outbox.respond(response(10, Value::Null)).unwrap();
    backpressured(&outbox);
    let query = |id| Frame::query(id, "session".into(), "x".repeat(2 * 1024 * 1024), &[]).unwrap();
    drop(outbox.enqueue(query(1), Class::Ordinary, None).unwrap());
    assert!(matches!(
        outbox.enqueue(query(2), Class::Ordinary, None),
        Err(Refused::Busy)
    ));
    let ordinary = outbox.enqueue(request(3), Class::Ordinary, None).unwrap();
    outbox.shutdown(teardown());
    let frames = read_tail(input, filled);
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["id"], 10);
    assert!(ordinary.cancel());
}

#[test]
fn actual_frame_payload_bytes_have_separate_lane_limits() {
    let (_input, writer, _) = pipe(true);
    let outbox = Outbox::spawn(writer, Waker::detached()).unwrap();
    let block = || json!("b".repeat(768 * 1024));
    let send = |id| Frame::request(id, "ordinary", block()).unwrap();
    let _head = outbox.enqueue(send(1), Class::Ordinary, None).unwrap();
    backpressured(&outbox);
    for id in 2..=5 {
        drop(outbox.enqueue(send(id), Class::Ordinary, None).unwrap());
    }
    assert!(matches!(
        outbox.enqueue(send(6), Class::Ordinary, None),
        Err(Refused::Busy)
    ));
    for id in 1..=5 {
        outbox.respond(response(id, block())).unwrap();
    }
    assert_eq!(outbox.respond(response(6, block())), Err(Refused::Busy));
    assert!(matches!(
        outbox.enqueue(
            Frame::request(7, "ordinary", json!("a".repeat(2 * 1024 * 1024))).unwrap(),
            Class::Ordinary,
            None,
        ),
        Err(Refused::TooLarge)
    ));
}
