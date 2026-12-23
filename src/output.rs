//! Terminal output that reaches the terminal one whole frame at a time.
//!
//! Ratatui's Crossterm backend flushes several times per frame: it moves and
//! shows the cursor with `execute!`, which flushes, after writing the cells.
//! Over plain stdout (line-buffered, ~1 KiB) a large frame also leaves in
//! pieces. `FrameWriter` holds everything written during a frame, including
//! those flushes, and submits it, wrapped in synchronized-update markers (DEC
//! mode 2026), as one buffer through a single `write_all`.
//!
//! That is a guarantee about submission, not delivery: the OS may still
//! accept the buffer in several `write` calls (a full PTY, a slow pipe), and
//! a reader may see it in pieces. Terminals that support mode 2026 hold the
//! display until the end marker, so they show whole frames; terminals that
//! do not ignore the markers and may draw a frame as it arrives.
use std::{
    cell::RefCell,
    io::{self, Write},
    rc::Rc,
};

/// Begin synchronized update.
const BEGIN: &[u8] = b"\x1b[?2026h";
/// End synchronized update. Harmless when no update is open.
pub const END: &[u8] = b"\x1b[?2026l";
/// Keep at most this much buffer between frames after an unusually big one.
const RETAINED: usize = 1 << 18;

struct Shared<W: Write> {
    inner: W,
    frame: Vec<u8>,
    holding: bool,
}

/// The `Write` end, given to Ratatui's backend.
pub struct FrameWriter<W: Write>(Rc<RefCell<Shared<W>>>);

/// The control end, kept by the event loop. Ratatui's own accessor for the
/// backend's writer is unstable, so the two ends share state instead.
pub struct Frames<W: Write>(Rc<RefCell<Shared<W>>>);

pub fn frame_writer<W: Write>(inner: W) -> (FrameWriter<W>, Frames<W>) {
    let shared = Rc::new(RefCell::new(Shared {
        inner,
        frame: Vec::with_capacity(1 << 16),
        holding: false,
    }));
    (FrameWriter(Rc::clone(&shared)), Frames(shared))
}

impl<W: Write> Frames<W> {
    /// Starts holding output for a frame.
    pub fn begin(&self) {
        let mut shared = self.0.borrow_mut();
        shared.frame.clear();
        shared.frame.extend_from_slice(BEGIN);
        shared.holding = true;
    }

    /// Writes a control sequence immediately between frames and flushes it.
    /// When a frame is already open, the sequence is appended to that frame so
    /// it stays ordered after the cells already held, and is committed with
    /// them.
    pub fn emit(&self, bytes: &[u8]) -> io::Result<()> {
        let mut shared = self.0.borrow_mut();
        if shared.holding {
            shared.frame.extend_from_slice(bytes);
            return Ok(());
        }
        shared.inner.write_all(bytes)?;
        shared.inner.flush()
    }

    /// Submits the held frame, closed by the end marker, as one buffer. If that
    /// fails part-way, tries once more to close the update, so a terminal is
    /// never left waiting for a frame that will not finish.
    pub fn commit(&self) -> io::Result<()> {
        let mut shared = self.0.borrow_mut();
        let shared = &mut *shared;
        shared.holding = false;
        shared.frame.extend_from_slice(END);
        let sent = shared
            .inner
            .write_all(&shared.frame)
            .and_then(|()| shared.inner.flush());
        shared.release();
        if sent.is_err() {
            shared.close_update();
        }
        sent
    }

    /// Drops a frame that could not be completed and closes any update.
    pub fn abandon(&self) {
        let mut shared = self.0.borrow_mut();
        shared.holding = false;
        shared.release();
        shared.close_update();
    }

    #[cfg(test)]
    pub fn with_inner<T>(&self, read: impl FnOnce(&W) -> T) -> T {
        read(&self.0.borrow().inner)
    }
}

impl<W: Write> Shared<W> {
    fn release(&mut self) {
        self.frame.clear();
        if self.frame.capacity() > RETAINED {
            self.frame.shrink_to(RETAINED);
        }
    }

    fn close_update(&mut self) {
        let _ = self.inner.write_all(END);
        let _ = self.inner.flush();
    }
}

impl<W: Write> Write for FrameWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut shared = self.0.borrow_mut();
        if shared.holding {
            shared.frame.extend_from_slice(buf);
            Ok(buf.len())
        } else {
            shared.inner.write(buf)
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut shared = self.0.borrow_mut();
        if shared.holding {
            Ok(())
        } else {
            shared.inner.flush()
        }
    }
}

/// Draws one frame and submits it as one buffer. With `repaint`, the frame
/// first clears the screen and redraws every cell, inside the same update,
/// so recovering from a dropped frame never shows a blank screen. A frame
/// that fails is dropped with its update closed; the caller then repaints.
pub fn draw<B, W>(
    screen: &mut ratatui::Terminal<B>,
    frames: &Frames<W>,
    repaint: bool,
    render: impl FnOnce(&mut ratatui::Frame),
) -> io::Result<()>
where
    B: ratatui::backend::Backend,
    B::Error: Send + Sync + 'static,
    W: Write,
{
    frames.begin();
    let cleared = if repaint {
        // Ratatui 0.30's `Terminal::clear` queries the cursor position through
        // terminal input, which the input thread owns. Clear the screen
        // directly and reset both buffers so the next draw repaints every cell.
        let cleared = screen
            .backend_mut()
            .clear_region(ratatui::backend::ClearType::All)
            .map_err(backend_error);
        cleared.map(|()| {
            screen.swap_buffers();
            screen.swap_buffers();
        })
    } else {
        Ok(())
    };
    match cleared.and_then(|()| screen.draw(render).map(drop).map_err(backend_error)) {
        Ok(()) => frames.commit(),
        Err(error) => {
            frames.abandon();
            Err(error)
        }
    }
}

/// Keeps an I/O error intact so the loop can classify it as recoverable;
/// other backends (such as the test backend) only report an opaque error.
fn backend_error<E: std::error::Error + Send + Sync + 'static>(error: E) -> io::Error {
    let text = error.to_string();
    let error: Box<dyn std::any::Any + Send + Sync> = Box::new(error);
    error
        .downcast::<io::Error>()
        .map_or_else(|_| io::Error::other(text), |error| *error)
}

/// An error a frame can be dropped for and the loop can carry on after.
pub fn recoverable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// OSC 7501 (Program Status Protocol). `msg` is base64 so the whole sequence
/// stays printable ASCII and carries no control characters. Terminals that do
/// not know the sequence ignore it.
pub fn program_status(state: &str, app: &str, message: Option<&str>) -> Vec<u8> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut status = format!("\x1b]7501;state={state}:app={app}");
    if let Some(message) = message {
        status.push_str(":msg=");
        status.push_str(&STANDARD.encode(message));
    }
    status.push_str("\x1b\\");
    status.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records each write call; fails the first `failures` of them.
    #[derive(Default)]
    pub struct Sink {
        pub writes: Vec<Vec<u8>>,
        pub flushes: usize,
        pub failures: usize,
    }

    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.failures > 0 {
                self.failures -= 1;
                // Pretend a prefix went out before the failure.
                self.writes.push(buf[..buf.len().min(4)].to_vec());
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            self.writes.push(buf.to_vec());
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }

    fn writes(frames: &Frames<Sink>) -> Vec<Vec<u8>> {
        frames.with_inner(|sink| sink.writes.clone())
    }

    #[test]
    fn a_frame_and_its_flushes_leave_as_one_write() {
        let (mut writer, frames) = frame_writer(Sink::default());
        frames.begin();
        writer.write_all(b"cells").unwrap();
        writer.flush().unwrap();
        writer.write_all(b"cursor").unwrap();
        writer.flush().unwrap();
        assert!(writes(&frames).is_empty(), "held until commit");
        frames.commit().unwrap();
        assert_eq!(
            writes(&frames),
            [[BEGIN, b"cells", b"cursor", END].concat()]
        );
        // Outside a frame, output passes straight through.
        writer.write_all(b"title").unwrap();
        assert_eq!(writes(&frames).last().unwrap(), b"title");
    }

    #[test]
    fn a_failed_commit_still_closes_the_update() {
        let (mut writer, frames) = frame_writer(Sink {
            failures: 1,
            ..Sink::default()
        });
        frames.begin();
        writer.write_all(b"cells").unwrap();
        let error = frames.commit().unwrap_err();
        assert!(recoverable(&error));
        assert_eq!(writes(&frames).last().unwrap(), END);
        // The next frame starts clean.
        frames.begin();
        frames.commit().unwrap();
        assert_eq!(writes(&frames).last().unwrap(), &[BEGIN, END].concat());
    }

    #[test]
    fn abandoning_drops_the_frame_and_closes_the_update() {
        let (mut writer, frames) = frame_writer(Sink::default());
        frames.begin();
        writer.write_all(b"half a frame").unwrap();
        frames.abandon();
        assert_eq!(writes(&frames), [END.to_vec()]);
    }

    fn terminal(
        sink: Sink,
    ) -> (
        ratatui::Terminal<ratatui::backend::CrosstermBackend<FrameWriter<Sink>>>,
        Frames<Sink>,
    ) {
        use ratatui::{TerminalOptions, Viewport, layout::Rect};
        let (writer, frames) = frame_writer(sink);
        let terminal = ratatui::Terminal::with_options(
            ratatui::backend::CrosstermBackend::new(writer),
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, 40, 10)),
            },
        )
        .unwrap();
        (terminal, frames)
    }

    #[test]
    fn ratatui_frames_with_cursor_moves_leave_as_one_write() {
        use ratatui::widgets::Paragraph;
        let (mut screen, frames) = terminal(Sink::default());
        for text in ["first frame", "second, longer frame"] {
            draw(&mut screen, &frames, false, |frame| {
                frame.render_widget(Paragraph::new(text), frame.area());
                // Showing and moving the cursor makes Ratatui flush mid-frame.
                frame.set_cursor_position((3, 2));
            })
            .unwrap();
        }
        let writes = writes(&frames);
        assert_eq!(writes.len(), 2, "one write per frame");
        for write in &writes {
            assert!(write.starts_with(BEGIN) && write.ends_with(END));
            // The cursor goes to row 3, column 4 (1-based) inside the frame.
            assert!(
                write.windows(6).any(|w| w == b"\x1b[3;4H"),
                "{:?}",
                String::from_utf8_lossy(write)
            );
        }
        assert!(String::from_utf8_lossy(&writes[1]).contains("longer"));
    }

    #[test]
    fn a_failed_frame_reports_a_recoverable_error_and_closes_the_update() {
        use ratatui::widgets::Paragraph;
        let (mut screen, frames) = terminal(Sink {
            failures: 1,
            ..Sink::default()
        });
        let error = draw(&mut screen, &frames, false, |frame| {
            frame.render_widget(Paragraph::new("lost"), frame.area());
        })
        .unwrap_err();
        assert!(recoverable(&error));
        assert_eq!(writes(&frames).last().unwrap(), END);
        // The repaint clears and redraws every cell inside one update: no
        // separate, unsynchronized clear that would flash a blank screen.
        let before = writes(&frames).len();
        draw(&mut screen, &frames, true, |frame| {
            frame.render_widget(Paragraph::new("lost"), frame.area());
        })
        .unwrap();
        let writes = writes(&frames);
        assert_eq!(
            writes.len(),
            before + 1,
            "clear and frame submitted together"
        );
        let frame = String::from_utf8_lossy(writes.last().unwrap()).into_owned();
        assert!(frame.starts_with("\x1b[?2026h") && frame.ends_with("\x1b[?2026l"));
        let (clear, lost) = (frame.find("\x1b[2J").unwrap(), frame.find("lost").unwrap());
        assert!(clear < lost, "{frame:?}");
    }

    #[test]
    fn only_transient_errors_are_recoverable() {
        assert!(recoverable(&io::Error::from(io::ErrorKind::Interrupted)));
        assert!(!recoverable(&io::Error::from(io::ErrorKind::BrokenPipe)));
        assert!(!recoverable(&io::Error::other("tty gone")));
    }

    #[test]
    fn program_status_is_ascii_osc_7501_with_a_base64_message() {
        assert_eq!(
            program_status("blocked", "dshrs", Some("Tool approval")),
            b"\x1b]7501;state=blocked:app=dshrs:msg=VG9vbCBhcHByb3ZhbA==\x1b\\"
        );
        assert_eq!(
            program_status("idle", "dshrs", None),
            b"\x1b]7501;state=idle:app=dshrs\x1b\\"
        );
    }

    #[test]
    fn control_output_is_written_outside_a_frame() {
        let (mut writer, frames) = frame_writer(Sink::default());
        frames.emit(b"status").unwrap();
        assert_eq!(writes(&frames), [b"status".to_vec()]);
        // While a frame is held, the same control output stays ordered inside
        // it rather than overtaking the cells.
        frames.begin();
        writer.write_all(b"cells").unwrap();
        frames.emit(b"status").unwrap();
        assert_eq!(writes(&frames).len(), 1);
        frames.commit().unwrap();
        assert_eq!(
            writes(&frames).last().unwrap(),
            &[BEGIN, b"cells", b"status", END].concat()
        );
    }
}
