mod app;
mod attachments;
mod bridge;
mod catalog;
mod chrome_selection;
mod cli;
mod clipboard;
mod commands;
mod compaction;
mod composer;
mod composer_selection;
mod conversation;
mod custom_wire;
mod desktop;
mod dialog;
mod diff;
mod display;
mod external;
mod find;
mod herdr;
mod highlight;
mod input;
mod inspection;
mod interaction;
mod links;
mod live;
mod managed;
mod markdown;
mod modal;
mod mouse;
mod optimization;
mod output;
mod paste_editor;
mod phase;
mod picker;
mod prompt_history;
mod prompt_store;
mod provider_editor;
mod review_ui;
mod review_wire;
mod sdk;
mod sdk_frame;
mod sdk_writer;
mod select;
mod send;
mod settings;
mod settings_ui;
mod shell;
mod spare;
mod startup_report;
mod steer;
mod stopwatch;
mod syntax;
mod theme;
mod tokens;
mod transcript;
mod transport;
mod view;
mod viewport;
mod voice;
mod wake;
mod whale;
mod work;
mod wrap;

use app::{App, Effect};
use crossterm::{
    cursor::Show,
    event::{
        DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
        EnableFocusChange, EnableMouseCapture, Event, KeyEventKind, KeyboardEnhancementFlags,
        MouseEventKind, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{
        EnterAlternateScreen, LeaveAlternateScreen, SetTitle, disable_raw_mode, enable_raw_mode,
    },
};
use ratatui::{Terminal, backend::CrosstermBackend};
use sdk::SdkSession;
#[cfg(feature = "voice")]
use std::sync::mpsc;
use std::{
    env,
    io::{self, IsTerminal, Stdout, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use transcript::Info;
use transport::Transport;

type Screen = Terminal<CrosstermBackend<output::FrameWriter<Stdout>>>;

struct RawMode;

/// Takes over the terminal: raw mode, the alternate screen and the input
/// modes the composer needs. `RawMode`'s drop undoes all of it.
fn enter_terminal(mouse: mouse::Mode) -> io::Result<RawMode> {
    enable_raw_mode()?;
    let raw = RawMode;
    execute!(
        io::stdout(),
        EnterAlternateScreen,
        EnableFocusChange,
        EnableBracketedPaste,
        PushKeyboardEnhancementFlags(
            KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                // Preserve the layout's shifted character (e.g. Spanish Shift+7 -> /).
                | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
        )
    )?;
    capture_mouse(mouse)?;
    Ok(raw)
}

/// Asks the terminal for the reports `mode` needs, and no others.
fn capture_mouse(mode: mouse::Mode) -> io::Result<()> {
    let mut out = io::stdout();
    execute!(out, DisableMouseCapture)?;
    match mode {
        mouse::Mode::On => execute!(out, EnableMouseCapture),
        // Buttons and wheel in SGR encoding, without motion.
        mouse::Mode::Scroll => {
            out.write_all(b"\x1b[?1000h\x1b[?1006h")?;
            out.flush()
        }
        mouse::Mode::Off => Ok(()),
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        // Frames are sent whole, so no update should be open; close one anyway
        // in case the process is leaving after a failed write.
        let _ = io::stdout().write_all(output::END);
        let _ = execute!(
            io::stdout(),
            PopKeyboardEnhancementFlags,
            DisableMouseCapture,
            DisableFocusChange,
            DisableBracketedPaste,
            LeaveAlternateScreen,
            Show
        );
        let _ = disable_raw_mode();
    }
}

/// Flushes buffered phase markers on every ordinary return from `main`,
/// including early returns and `?` errors. `std::process::exit` skips
/// destructors, so any path that exits directly must call `phase::flush()`
/// before exiting.
struct PhaseFlush;

impl Drop for PhaseFlush {
    fn drop(&mut self) {
        phase::flush();
    }
}

/// Said once, when dshrs creates the shared provider row.
fn shared_notice(shared: &desktop::Shared) -> Option<String> {
    shared.created.then(|| {
        format!(
            "Models are now shared with DeepSeek Harness Desktop through cordis.patch.yml in the Harness home ({}).",
            match shared.providers.len() {
                0 => "no custom providers yet".to_owned(),
                _ => shared.providers.join(", "),
            }
        )
    })
}

fn main() -> io::Result<()> {
    startup_report::init();
    phase::mark("main_start", "-");
    let _phase_flush = PhaseFlush;
    let args: Vec<_> = env::args().skip(1).collect();
    if let Some(command) = args.first().map(String::as_str) {
        match command {
            "--version" | "-V" if args.len() == 1 => {
                println!("dshrs {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "setup" if args.len() == 1 => {
                if let Some(desktop) = desktop::selected()? {
                    let shared = desktop.share(&desktop::default_home()?)?;
                    println!(
                        "Using DeepSeek Harness Desktop {} at {}. Sessions, credentials and models are shared with it.",
                        desktop.version,
                        desktop.app.display()
                    );
                    println!(
                        "Custom providers: {}",
                        match shared.providers.len() {
                            0 => "none".to_owned(),
                            _ => shared.providers.join(", "),
                        }
                    );
                    if let Some(warning) = desktop.mismatch(&managed::manifest()?.harness_version) {
                        println!("{warning}");
                    }
                    if managed::configured_model()?.is_none()
                        && let Some(route) = shared.route
                    {
                        println!("New sessions start on {route}, Desktop's default model.");
                    }
                    return Ok(());
                }
                println!("{}", managed::setup()?);
                if managed::configured_model()?.is_none() && io::stdin().is_terminal() {
                    eprint!("Default model as PROVIDER/MODEL (Enter to skip): ");
                    use std::io::Write;
                    io::stderr().flush()?;
                    let mut route = String::new();
                    io::stdin().read_line(&mut route)?;
                    let route = route.trim();
                    if !route.is_empty() {
                        managed::set_model(route)?;
                        println!("Saved. Add its API key or sign in with /providers.");
                    }
                }
                return Ok(());
            }
            "doctor" if args.len() == 1 => {
                println!("{}", managed::doctor()?);
                return Ok(());
            }
            spare::COMMAND if args.len() == 1 => return spare::hold(),
            "rollback" if args.len() == 1 => {
                println!("{}", managed::rollback_frontend()?);
                return Ok(());
            }
            "update" if args.len() == 1 || args.as_slice() == ["update", "--check"] => {
                if args.len() == 2 {
                    println!("{}", managed::update_check()?);
                } else {
                    println!("{}", managed::update_frontend()?);
                }
                return Ok(());
            }
            _ => {}
        }
    }
    let explicit_dsh = args
        .iter()
        .any(|arg| arg == "--dsh" || arg.starts_with("--dsh="))
        || env::var_os("DSHRS_DSH").is_some();
    let desktop = if explicit_dsh {
        None
    } else {
        desktop::selected()?
    };
    let mut startup_notices = Vec::new();
    let mut options = match cli::parse(&args, |home| {
        if let Some(route) = managed::configured_model()
            .map_err(|error| format!("Could not read the saved model: {error}"))?
        {
            return Ok(Some(route));
        }
        // Nothing saved yet: start on the model Desktop starts on.
        let Some(desktop) = &desktop else {
            return Ok(None);
        };
        let shared = desktop::default_home()
            .and_then(|default| desktop.share(home.unwrap_or(&default)))
            .map_err(|error| error.to_string())?;
        startup_notices.extend(shared_notice(&shared));
        Ok(shared.route)
    }) {
        Ok(cli::Parsed::Run(options)) => options,
        Ok(cli::Parsed::Help) => {
            println!("{}", cli::USAGE);
            return Ok(());
        }
        Err(message) => {
            eprintln!("dshrs: {message}\n\n{}", cli::USAGE);
            // `process::exit` does not run the flush guard's destructor.
            phase::flush();
            std::process::exit(2);
        }
    };
    phase::mark(
        "args_parsed",
        format_args!(
            "resume={} bridge={}",
            u8::from(options.resume.is_some()),
            u8::from(options.bridge)
        ),
    );
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other("an interactive terminal is required"));
    }
    // A broken file only costs the preferences; the model is read separately.
    let saved = managed::config().unwrap_or_default();
    theme::init(saved["theme"].as_str());
    // Everything that can wake the event loop rings this channel.
    let (wakeups, waker, input_tx) = wake::channel();
    let stopping = Arc::new(AtomicBool::new(false));
    let mut signals = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
        signal_hook::consts::SIGINT,
    ])?;
    let signal_handle = signals.handle();
    {
        let stopping = Arc::clone(&stopping);
        let waker = waker.clone();
        std::thread::Builder::new()
            .name("signals".into())
            .spawn(move || {
                for _ in signals.forever() {
                    stopping.store(true, Ordering::Release);
                    waker.ring();
                }
            })?;
    }
    phase::mark("signals_ready", "-");

    let cwd = env::current_dir()?;
    if let Some(desktop) = &desktop {
        // No home means Harness's own default, which is the one Desktop uses.
        options.dsh = desktop.dsh().to_string_lossy().into_owned();
        let home = match &options.home {
            Some(home) => home.clone(),
            None => desktop::default_home()?,
        };
        if !desktop::is_shared(&home) {
            match desktop.share(&home) {
                Ok(shared) => startup_notices.extend(shared_notice(&shared)),
                Err(error) => startup_notices.push(error.to_string()),
            }
        }
        if options.home.is_none() {
            startup_notices.extend(desktop::switch_notice(
                &managed::root()?.join("harness-home"),
                &managed::state_dir()?.join("desktop-switch-noticed"),
            ));
        }
        startup_notices.extend(desktop.mismatch(&managed::manifest()?.harness_version));
    } else if !explicit_dsh {
        match managed::selected_harness()? {
            Some(path) => {
                options.dsh = path.to_string_lossy().into_owned();
                if options.home.is_none() {
                    options.home = Some(managed::root()?.join("harness-home"));
                }
            }
            None => {
                return Err(io::Error::other(
                    "No Harness was found. Install the DeepSeek Harness desktop app, or run `dshrs setup` to install a managed copy; use --dsh only for development or preview overrides.",
                ));
            }
        }
    }
    phase::mark(
        "managed_resolved",
        format_args!("explicit={}", u8::from(explicit_dsh)),
    );
    let base_dsh = options.dsh.clone();
    let mut models = None;
    if let Some(runtime) = catalog::Runtime::find(&base_dsh) {
        match runtime.selected() {
            Ok(Some(dsh)) => options.dsh = dsh.to_string_lossy().into_owned(),
            Ok(None) => {}
            Err(error) => eprintln!("dshrs: using the original Harness: {error}"),
        }
    } else {
        let selected = catalog::overlay::Overlay::find(&base_dsh)
            .and_then(|overlay| overlay.map_or(Ok(None), |overlay| overlay.selected()));
        match selected {
            Ok(selected) => models = selected,
            Err(error) => startup_notices.push(format!("Using Harness's own models: {error}")),
        }
    }
    phase::mark(
        "runtime_selected",
        format_args!(
            "switched={}",
            u8::from(options.dsh != base_dsh || models.is_some())
        ),
    );
    // Development overrides always launch their own Harness.
    let spare = (!explicit_dsh)
        .then(|| spare::Spare::new(&options, models.as_ref(), &cwd))
        .flatten();
    let ready = spare.as_ref().and_then(spare::Spare::claim);
    let session = SdkSession::start(&options, models.as_ref(), &cwd, ready, waker.clone());
    options.dsh = base_dsh;
    let mut session = session?;
    phase::mark("session_started", "-");
    let info = Info {
        model: format!("{}/{}", options.provider, options.model),
        cwd: transcript::display_path(&cwd),
        session: options
            .resume
            .clone()
            .unwrap_or_else(|| session.session().to_owned()),
    };
    phase::mark("terminal_enter_start", "-");
    let mut raw = Some(enter_terminal(
        saved["mouse"]
            .as_str()
            .and_then(mouse::Mode::parse)
            .unwrap_or_default(),
    )?);
    phase::mark("terminal_ready", "-");
    let (writer, frames) = output::frame_writer(io::stdout());
    let mut terminal = Terminal::new(CrosstermBackend::new(writer))?;
    let mut app = App::new(info);
    if options.starts_empty() {
        app.whale = whale::Whale::start();
    }
    app.viewport.set_smooth(viewport::smooth_from_env(
        env::var(viewport::SMOOTH_SCROLL_ENV).ok().as_deref(),
    ));
    app.apply_preferences(&saved);
    let launch_cwd = cwd.to_string_lossy().into_owned();
    // Only a convenience: without it, history holds this session's prompts.
    let prompts = prompt_store::PromptStore::open(&launch_cwd).ok();
    if let Some(Ok(past)) = prompts.as_ref().map(prompt_store::PromptStore::load) {
        app.set_past_prompts(past);
    }
    app.set_launch(app::Launch {
        prompt: options.prompt.take(),
        resume: if options.pick_session {
            app::LaunchResume::Pick
        } else if options.continue_latest {
            app::LaunchResume::Latest {
                last: managed::last_session(&launch_cwd).unwrap_or_default(),
                cwd: launch_cwd.clone(),
            }
        } else {
            app::LaunchResume::No
        },
    });
    for notice in startup_notices {
        app.apply(transport::Update::Notice(notice));
    }
    phase::mark("app_created", "-");
    // Herdr environment is read once. Outside it this is inert, so the event
    // loop below writes exactly the same output as before.
    let mut herdr = herdr::Herdr::new(&options, explicit_dsh);
    app.herdr_pane = herdr.detected();
    phase::mark("run_enter", "-");
    let result = run(
        &mut terminal,
        &frames,
        &mut session,
        &mut app,
        &mut herdr,
        &options.dsh,
        &stopping,
        &mut raw,
        Wiring {
            wakeups,
            waker,
            input_tx,
            spare: spare.as_ref(),
            prompts: prompts.as_ref(),
        },
    );
    save_prompts(prompts.as_ref(), &mut app);
    signal_handle.close();
    drop(terminal);
    drop(raw);
    // The terminal is restored; clear the sidebar before Harness teardown so a
    // stale working/blocked entry cannot outlive the visible session.
    herdr.release();
    drop(session);
    // The one prepared during a long session may have expired since.
    if app.connection == app::Connection::Ready
        && let Some(spare) = &spare
    {
        spare.prepare();
    }
    phase::flush();
    // A scheduled frame can discover a closed PTY before the input thread
    // does. macOS still reports a terminal but returns EIO on that write.
    if !io::stdout().is_terminal()
        || (result
            .as_ref()
            .is_err_and(|e| e.raw_os_error() == Some(libc::EIO))
            && input::tty_hung_up())
    {
        return Ok(());
    }
    if app.prompted() {
        // Only `--continue` misses this; it then falls back to Harness's list.
        let _ = managed::remember_session(&launch_cwd, &app.info.session);
        if let Some(hint) = cli::resume_hint(&options, explicit_dsh, &app.info.session) {
            println!("Resume from the same directory with:\n  {hint}");
        } else {
            println!(
                "Resume using the original launch options and the session ID shown in /status."
            );
        }
    }
    result
}

/// A fixed, content-free name for an input event in phase logs.
fn input_kind(event: &Event) -> Option<&'static str> {
    match event {
        Event::Paste(_) => Some("paste"),
        Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
            crossterm::event::KeyCode::Enter if key.modifiers.is_empty() => Some("enter"),
            _ => Some("key"),
        },
        _ => None,
    }
}

struct VoiceCapture {
    #[cfg(feature = "voice")]
    ui_tx: voice::UiSender,
    #[cfg(feature = "voice")]
    ui_rx: mpsc::Receiver<voice::VoiceEvent>,
    #[cfg(feature = "voice")]
    stream: Option<cpal::Stream>,
    #[cfg(feature = "voice")]
    worker: Option<std::thread::JoinHandle<()>>,
}

impl VoiceCapture {
    fn new(_waker: &wake::Waker) -> Self {
        #[cfg(feature = "voice")]
        let (tx, ui_rx) = mpsc::sync_channel(32);
        Self {
            #[cfg(feature = "voice")]
            ui_tx: voice::UiSender {
                tx,
                waker: _waker.clone(),
            },
            #[cfg(feature = "voice")]
            ui_rx,
            #[cfg(feature = "voice")]
            stream: None,
            #[cfg(feature = "voice")]
            worker: None,
        }
    }

    fn poll(&mut self, app: &mut App) -> bool {
        #[cfg(feature = "voice")]
        {
            let mut redraw = self.drain_events(app);
            redraw |= self.recover_finished_worker(app);
            redraw
        }
        #[cfg(not(feature = "voice"))]
        {
            let _ = app;
            false
        }
    }

    #[cfg(feature = "voice")]
    fn drain_events(&mut self, app: &mut App) -> bool {
        let mut redraw = false;
        while let Ok(event) = self.ui_rx.try_recv() {
            if let voice::VoiceEvent::Tagged { generation, event } = event {
                redraw |= app.voice_event(generation, *event);
            }
        }
        redraw
    }

    #[cfg(feature = "voice")]
    fn recover_finished_worker(&mut self, app: &mut App) -> bool {
        if !self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            return false;
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }

        // The worker may have queued a final/error/stopped event after the
        // first drain but before it exited. Apply those before fallback failure.
        let mut redraw = self.drain_events(app);
        self.stream = None;
        if matches!(
            app.voice_state,
            voice::State::Recording | voice::State::Finalizing
        ) {
            app.voice_fail("Voice worker failed".into());
            redraw = true;
        }
        redraw
    }

    fn sync(&mut self, _app: &App) {
        // Dropping the microphone closes its audio channel. A canceled generation
        // cannot publish text while the worker drains and winds down.
        #[cfg(feature = "voice")]
        if _app.voice_state != voice::State::Recording {
            self.stream = None;
        }
    }

    fn apply(&mut self, app: &mut App, action: voice::Action) {
        match action {
            voice::Action::Start => self.start(app),
            voice::Action::Stop => {
                #[cfg(feature = "voice")]
                app.voice_stop();
            }
            voice::Action::InsertSpace => app.voice_space(),
            voice::Action::None | voice::Action::Pending => {}
        }
    }

    fn start(&mut self, app: &mut App) {
        #[cfg(feature = "voice")]
        {
            if self
                .worker
                .as_ref()
                .is_some_and(|worker| !worker.is_finished())
            {
                app.voice_wait_for_worker();
                return;
            }
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
            let generation = app.voice_start();
            let (tx, rx) = mpsc::sync_channel(64);
            match voice::capture(tx, self.ui_tx.clone(), generation).and_then(|(stream, rate)| {
                let worker = voice::start_deepgram(rx, self.ui_tx.clone(), rate, generation)?;
                Ok((stream, worker))
            }) {
                Ok((stream, worker)) => {
                    self.stream = Some(stream);
                    self.worker = Some(worker);
                }
                Err(error) => app.voice_fail(error),
            }
        }
        #[cfg(not(feature = "voice"))]
        app.voice_fail("Rebuild with --features voice to enable microphone capture".into());
    }
}

/// What the event loop waits on (see `wake`).
struct Wiring<'a> {
    wakeups: wake::Wakeups,
    waker: wake::Waker,
    input_tx: std::sync::mpsc::SyncSender<wake::Wake>,
    /// The next window's Harness, still to be prepared.
    spare: Option<&'a spare::Spare>,
    prompts: Option<&'a prompt_store::PromptStore>,
}

/// A dropped frame is retried after this long.
const REDRAW_RETRY: Duration = Duration::from_millis(20);
/// How long input must stay quiet, after the approval's frame is submitted,
/// before approval input counts as idle.
const APPROVAL_QUIET: Duration = Duration::from_millis(20);

/// When approval input counts as idle, if it can: only while the front
/// approval waits for idle input, everything has been drawn (`redraw` is
/// false, so the frame showing its current state was submitted) and no held
/// key remains; then `APPROVAL_QUIET` after the later of the last input taken
/// and the frame that first showed the panel as it is. The loop also requires that its wait ran
/// out with nothing queued.
fn approval_idle_at(
    waiting: bool,
    redraw: bool,
    backlog: bool,
    held: usize,
    input_at: Instant,
    presented_at: Option<Instant>,
) -> Option<Instant> {
    if !waiting || redraw || backlog || held > 0 {
        return None;
    }
    Some(input_at.max(presented_at?) + APPROVAL_QUIET)
}

fn hold_input_for_repaint(app: &App, retry_at: Option<Instant>, already_held: bool) -> bool {
    retry_at.is_some()
        && (already_held || app.approval_active() || app.awaiting_response().is_some())
}

fn repaint_input_owner(app: &App, event: &Event) -> Option<u64> {
    match event {
        Event::Key(_) | Event::Paste(_) => app
            .interactions
            .front()
            .map(interaction::Interaction::ticket),
        _ => None,
    }
}

struct SubmittedFrame {
    at: Instant,
    activity: view::ActivityFrames,
}

/// The two short, high-frequency animations keep their precise wait; the
/// absolute activity boundary and Work's clock refresh use a normal wait.
fn frame_deadlines(
    app: &App,
    submitted: Option<&SubmittedFrame>,
    retry_at: Option<Instant>,
) -> (Option<Instant>, Option<Instant>) {
    if retry_at.is_some() {
        // A failed frame cannot satisfy a phase boundary. Don't let an
        // overdue animation defeat the redraw backoff.
        return (retry_at, None);
    }
    let Some(frame) = submitted else {
        return (None, None);
    };
    let precise = if app.gliding() {
        Some(frame.at + Duration::from_millis(8))
    } else if frame.activity.tokens {
        Some(frame.at + tokens::FRAME)
    } else {
        None
    };
    let next = [
        frame.activity.next,
        app.work_frame_cadence().map(|cadence| frame.at + cadence),
        precise,
    ]
    .into_iter()
    .flatten()
    .min();
    (next, precise)
}

fn draw_app_frame<B, W>(
    screen: &mut Terminal<B>,
    frames: &output::Frames<W>,
    repaint: bool,
    app: &mut App,
    now: Instant,
) -> io::Result<SubmittedFrame>
where
    B: ratatui::backend::Backend,
    B::Error: Send + Sync + 'static,
    W: io::Write,
{
    // A frame can be submitted for a stream delta or key before the periodic
    // animation tick is due; advance the counter for this frame too.
    app.advance_tokens(now);
    let mut activity = view::ActivityFrames::default();
    output::draw(screen, frames, repaint, |frame| {
        activity = view::render_at(app, frame, now);
    })?;
    let at = Instant::now();
    app.mouse.submitted(at);
    Ok(SubmittedFrame { at, activity })
}

/// Harness updates applied per loop turn before input gets a turn.
const UPDATES_PER_TURN: usize = 64;
const RAW_FRAMES_PER_TURN: usize = 128;

/// Applies one turn's Harness updates. Returns whether any were applied and
/// whether work may be left behind (either budget ran out).
fn apply_updates(transport: &mut impl Transport, app: &mut App) -> io::Result<(bool, bool)> {
    // Keep one raw allowance for the whole turn, including polls that
    // translate no App update.
    let mut remaining = RAW_FRAMES_PER_TURN;
    let mut applied = 0;
    // A history reply is translated into all of its updates at once, queued
    // ahead of anything else. Finish a replay in the turn that reached
    // it so no frame presents a partial transcript. The rest is already in
    // memory (one page, at most Harness's 5,000-event cap): this never waits
    // on Harness, and an empty or exhausted poll still ends the turn.
    while applied < UPDATES_PER_TURN || app.replaying() {
        match transport.poll(&mut remaining)? {
            transport::Inbound::Update(update) => {
                app.apply(update);
                applied += 1;
            }
            transport::Inbound::Empty => return Ok((applied > 0, false)),
            transport::Inbound::Exhausted => break,
        }
    }
    Ok((applied > 0, true))
}

#[allow(clippy::too_many_arguments)]
fn run(
    screen: &mut Screen,
    frames: &output::Frames<Stdout>,
    transport: &mut impl Transport,
    app: &mut App,
    herdr: &mut herdr::Herdr,
    dsh: &str,
    stopping: &AtomicBool,
    raw: &mut Option<RawMode>,
    wiring: Wiring<'_>,
) -> io::Result<()> {
    let Wiring {
        wakeups,
        waker,
        input_tx,
        mut spare,
        prompts,
    } = wiring;
    let mut input = Some(input::spawn(input_tx.clone())?);
    phase::mark("input_started", "-");
    let mut desktop = clipboard::Desktop::system();
    let mut capture = VoiceCapture::new(&waker);
    let mut redraw = true;
    let mut first_frame_drawn = false;
    // Herdr state is re-derived only after an update or input changed the app,
    // never on animation frames or idle wakeups.
    let mut herdr_dirty = true;
    // A dropped frame left the terminal out of step; clear before drawing.
    let mut retry_at = None;
    // The approval gate: when input was last taken.
    let mut input_at = Instant::now();
    let mut submitted = None;
    // Input held while a decision panel could not be written. Replay in
    // order once a frame is submitted.
    let mut held = std::collections::VecDeque::new();
    let mut title = None;
    let mut mouse_mode = app.mouse.mode;
    let mut catalog_job: Option<catalog::Job> = None;
    let mut clipboard_job: Option<clipboard::ClipboardJob> = None;
    while !stopping.load(Ordering::Acquire) {
        if let Some(result) = catalog_job.as_mut().and_then(catalog::Job::poll) {
            catalog_job = None;
            app.catalog_status(result);
            redraw = true;
        }
        if !app.reading_clipboard() {
            clipboard_job = None;
        }
        if let Some(result) = clipboard_job
            .as_ref()
            .and_then(clipboard::ClipboardJob::poll)
        {
            clipboard_job = None;
            match result {
                Ok(clipboard::Contents::Image(image)) => {
                    app.clipboard_image(|app| load_image(app, image.path()));
                }
                Ok(clipboard::Contents::Text(text)) => app.clipboard_text(&text),
                Err(reason) => app.clipboard_failed(&reason),
            }
            redraw = true;
        }
        if let Some(changes) = app.take_unsaved_preferences()
            && let Err(error) = managed::save_config(changes)
        {
            app.notify(
                format!(
                    "Preference not saved: {}",
                    display::single_line(&error.to_string())
                ),
                app::Tone::Warning,
            );
            redraw = true;
        }
        if mouse_mode != app.mouse.mode {
            mouse_mode = app.mouse.mode;
            capture_mouse(mouse_mode)?;
        }
        if title.as_ref() != Some(&app.title) {
            let name = if app.title.is_empty() {
                "dshrs".to_owned()
            } else {
                // OSC title boundary: keep the whole payload on one line and
                // neutralize controls/bidi/separators (including ESC/BEL).
                format!("{} · dshrs", display::single_line(&app.title))
            };
            execute!(io::stdout(), SetTitle(name))?;
            title = Some(app.title.clone());
        }
        let (applied, backlog) = apply_updates(transport, app)?;
        if applied {
            redraw = true;
            herdr_dirty = true;
        }
        // Prompts Harness just took, and commands run by the last key.
        save_prompts(prompts, app);
        // Not before: two Harnesses booting at once would slow this one down.
        if app.connection == app::Connection::Ready
            && let Some(spare) = spare.take()
        {
            spare.prepare();
        }
        if backlog {
            // Do not start or apply a permission change with lifecycle events
            // still queued behind the batch.
            app.cancel_unsent_permission_change();
        }
        let now = Instant::now();
        if app.deadline(now).is_some_and(|at| now >= at) {
            redraw |= app.tick(now);
        }
        // Drain timed Work effects as well as effects raised by updates.
        let drained = drain_effects(transport, app, &mut catalog_job, dsh, &waker, &mut desktop)?;
        match drained {
            Drain::Quit => return Ok(()),
            // Sending can apply a failure update immediately.
            Drain::Dispatched => herdr_dirty = true,
            Drain::Empty => {}
        }
        capture.sync(app);
        redraw |= capture.poll(app);
        capture.sync(app);
        let voice_action = app.voice_tick(Instant::now());
        if voice_action != voice::Action::None {
            capture.apply(app, voice_action);
            redraw = true;
        }
        let now = Instant::now();
        if herdr_dirty {
            herdr.observe(app, frames)?;
            herdr_dirty = false;
        }
        let (frame_due, _) = frame_deadlines(app, submitted.as_ref(), retry_at);
        // Back off a failed frame, not fresh changes. A decision arriving
        // during the backoff must get a draw attempt before the next key.
        if redraw || frame_due.is_some_and(|at| now >= at) {
            redraw = false;
            let first_frame = !first_frame_drawn;
            if first_frame {
                phase::mark("first_frame_draw_start", "-");
            }
            match draw_app_frame(screen, frames, retry_at.is_some(), app, now) {
                Ok(frame) => {
                    submitted = Some(frame);
                    retry_at = None;
                    if first_frame {
                        phase::mark("first_frame_submitted", "-");
                        first_frame_drawn = true;
                        app.first_frame_submitted(Instant::now());
                    }
                    if let Some(effect) = app.demand_visible_session_titles() {
                        let quit = dispatch_effect(
                            transport,
                            app,
                            &mut catalog_job,
                            dsh,
                            &waker,
                            &mut desktop,
                            effect,
                        )?;
                        if quit {
                            return Ok(());
                        }
                        herdr_dirty = true;
                        // Apply any immediate outcome (for example a bridge
                        // refusal) before sleeping for replies.
                        continue;
                    }
                }
                Err(error) if output::recoverable(&error) => {
                    retry_at = Some(Instant::now() + REDRAW_RETRY);
                    app.cancel_selection();
                    app.mouse.forget();
                }
                Err(error) => return Err(error),
            }
        }
        // Sleep until there is work: a message, or the nearest deadline.
        let now = Instant::now();
        let approval_idle = approval_idle_at(
            app.approval_waiting_for_idle(),
            redraw || retry_at.is_some(),
            backlog,
            held.len(),
            input_at,
            app.mouse.decision_at(),
        );
        let release_held = !held.is_empty() && retry_at.is_none();
        let (next_frame, precise) = frame_deadlines(app, submitted.as_ref(), retry_at);
        let deadline = if backlog || release_held {
            Some(now)
        } else {
            [
                next_frame,
                app.deadline(now),
                app.voice_deadline(),
                app.selection_deadline(),
                transport.deadline(),
                approval_idle,
            ]
            .into_iter()
            .flatten()
            .min()
        };
        let wake = if release_held {
            let (event, at, owner) = held.pop_front().expect("held input is ready");
            // A decision key buffered for one panel must not act on its
            // replacement (or on the composer if the panel was withdrawn).
            if repaint_input_owner(app, &event) != owner {
                continue;
            }
            Some(wake::Wake::Input(event, at))
        } else if let Some(at) = deadline.filter(|at| Some(*at) == precise) {
            // A page glide's frames and the footer token counter's short catch-up
            // must land on time; everything else keeps the cheaper wait.
            wakeups.wait_precisely(at)
        } else {
            wakeups.wait(deadline)
        };
        // Anything queued from here on rings again (see `wake`).
        wakeups.rearm();
        let handling_start = Instant::now();
        let mut taken_kind = None;
        let mut input_queued_us = 0u128;
        let (event, received_at) = match wake {
            // Mouse coordinates are unreliable until the terminal repaints.
            Some(wake::Wake::Input(Event::Mouse(_), _)) if retry_at.is_some() => continue,
            Some(wake::Wake::Input(event, at))
                if hold_input_for_repaint(app, retry_at, !held.is_empty()) =>
            {
                let owner = repaint_input_owner(app, &event);
                held.push_back((event, at, owner));
                continue;
            }
            Some(wake::Wake::Input(event, at)) => {
                // Moving the pointer decides nothing, and must not keep a
                // waiting permission panel from taking keys.
                if !matches!(&event, Event::Mouse(mouse) if mouse.kind == MouseEventKind::Moved) {
                    input_at = Instant::now();
                }
                if let Some(kind) = input_kind(&event) {
                    taken_kind = Some(kind);
                    input_queued_us = at.elapsed().as_micros();
                    phase::mark(
                        "input_taken",
                        format_args!("kind={kind} queued_us={input_queued_us}"),
                    );
                }
                (event, at)
            }
            Some(wake::Wake::InputEnd(None)) => break,
            Some(wake::Wake::InputEnd(Some(error))) => return Err(error),
            Some(wake::Wake::Ready) => continue,
            None => {
                // The wait ran out with nothing queued. Auto-scroll and the
                // approval idle gate only advance after pending input has had
                // its turn, so a release or key stops them immediately.
                if app
                    .selection_deadline()
                    .is_some_and(|at| Instant::now() >= at)
                {
                    redraw |= app.selection_tick(Instant::now());
                }
                if approval_idle.is_some_and(|at| Instant::now() >= at) {
                    redraw |= app.approval_input_idle();
                }
                continue;
            }
        };
        let effect = match event {
            Event::Resize(..) | Event::FocusLost => {
                app.cancel_selection();
                app.mouse.rest();
                None
            }
            Event::Mouse(mouse) => match app.mouse_event(mouse, received_at) {
                Some(effect) => effect,
                None => continue,
            },
            Event::Paste(text) => {
                app.terminal_paste(&text);
                None
            }
            Event::Key(key) => {
                let action = app.voice_key(key, Instant::now());
                capture.apply(app, action);
                if action == voice::Action::None && app::takes_key(key) {
                    app.key_received_at(key)
                } else {
                    None
                }
            }
            _ => continue,
        };
        if let Some(kind) = taken_kind {
            phase::mark(
                "input_applied",
                format_args!(
                    "kind={kind} queue_us={input_queued_us} handle_us={}",
                    handling_start.elapsed().as_micros()
                ),
            );
        }
        capture.sync(app);
        redraw = true;
        let effect = match effect {
            Some(Effect::PasteClipboard { images }) => {
                match desktop.read(images, waker.clone()) {
                    Ok(job) => clipboard_job = Some(job),
                    Err(error) => app.clipboard_failed(&error.to_string()),
                }
                None
            }
            Some(effect @ (Effect::Editor | Effect::Suspend)) => {
                // The other program reads the same terminal, so both the
                // input thread and the terminal modes must be gone first.
                let quiet = input.take().is_none_or(input::Input::stop);
                drop(raw.take());
                if !quiet {
                    app.notify("The terminal is busy · try again", app::Tone::Warning);
                } else if effect == Effect::Suspend {
                    // The shell continues dshrs here after `fg`. Harness is
                    // not stopped, so a running turn goes on.
                    let _ = signal_hook::low_level::raise(signal_hook::consts::SIGTSTP);
                } else {
                    let edited = external::edit(&app.editor_text(), || {
                        // Keep serving Harness; its answers have deadlines.
                        let served = apply_updates(transport, app).is_ok()
                            && drain_effects(
                                transport,
                                app,
                                &mut catalog_job,
                                dsh,
                                &waker,
                                &mut io::sink(),
                            )
                            .is_ok_and(|drained| drained != Drain::Quit);
                        served && !stopping.load(Ordering::Acquire)
                    });
                    app.edited(edited);
                }
                *raw = Some(enter_terminal(app.mouse.mode)?);
                mouse_mode = app.mouse.mode;
                input = Some(input::spawn(input_tx.clone())?);
                // The screen holds whatever the other program left.
                retry_at = Some(Instant::now());
                None
            }
            effect => effect,
        };
        if let Some(effect) = effect {
            let quit = dispatch_effect(
                transport,
                app,
                &mut catalog_job,
                dsh,
                &waker,
                &mut desktop,
                effect,
            )?;
            if quit {
                return Ok(());
            }
        }
        // Key handling can settle an interaction or start a session before the
        // next transport update arrives.
        herdr_dirty = true;
    }
    Ok(())
}

/// Adds newly sent prompts to this directory's history on disk.
fn save_prompts(store: Option<&prompt_store::PromptStore>, app: &mut App) {
    let sent = app.take_unsaved_prompts();
    if let Some(store) = store.filter(|_| !sent.is_empty())
        && let Err(error) = store.append(&sent)
    {
        app.notify(
            format!(
                "Prompt history not saved: {}",
                display::single_line(&error.to_string())
            ),
            app::Tone::Warning,
        );
    }
}

/// What draining the effects of an update or timer turn did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drain {
    /// Nothing was queued.
    Empty,
    /// At least one effect was dispatched.
    Dispatched,
    /// `/quit` or Ctrl+C: end the event loop.
    Quit,
}

fn load_image(app: &App, path: &std::path::Path) -> Result<attachments::Image, String> {
    let remaining =
        attachments::MAX_MESSAGE_BYTES.saturating_sub(attachments::inline_image_bytes(&app.staged));
    attachments::load(path, remaining, &app.image_budget)
}

/// The loop's one effect-dispatch path, shared by input and update/timer drain.
/// Transport failures become operation-specific feedback updates and never end
/// the loop or retry; only terminal clipboard I/O can return an error here.
/// Returns whether the effect ends the event loop.
fn dispatch_effect(
    transport: &mut impl Transport,
    app: &mut App,
    catalog_job: &mut Option<catalog::Job>,
    dsh: &str,
    waker: &wake::Waker,
    clipboard: &mut impl clipboard::Clipboard,
    effect: Effect,
) -> io::Result<bool> {
    use transport::Update;
    let failed = match effect {
        Effect::UpdateCatalog { rollback } => {
            if catalog_job.is_some() {
                app.catalog_status(Ok("A catalog operation is already running.".into()));
            } else {
                match catalog::Job::start(dsh, rollback, waker.clone()) {
                    Ok(job) => {
                        *catalog_job = Some(job);
                        app.catalog_status(Ok(if rollback {
                            "Rolling back the catalog for the next launch…".into()
                        } else {
                            "Checking for a compatible Pi AI catalog…".into()
                        }));
                    }
                    Err(error) => app.catalog_status(Err(error)),
                }
            }
            return Ok(false);
        }
        Effect::Attach(path) => {
            let image = load_image(app, std::path::Path::new(&path));
            app.attached(image);
            return Ok(false);
        }
        // Only keys raise these, and the loop owns what they need.
        Effect::Editor | Effect::PasteClipboard { .. } | Effect::Suspend => return Ok(false),
        Effect::Copy(text) => {
            clipboard.copy(&text)?;
            return Ok(false);
        }
        Effect::OpenLink(url) => {
            match external::open_link(&url) {
                Ok(true) => app.notify("Opening link in the browser", app::Tone::Info),
                Ok(false) => {
                    clipboard.copy(&url)?;
                    app.notify(
                        "Remote session · link sent to your clipboard",
                        app::Tone::Info,
                    );
                }
                Err(error) => {
                    app.notify(format!("Could not open link: {error}"), app::Tone::Warning)
                }
            }
            return Ok(false);
        }
        Effect::Quit => {
            phase::mark("quit_effect", "-");
            return Ok(true);
        }
        Effect::Submit(text) => {
            phase::mark("submit_effect", "-");
            transport
                .submit(&text, app.submission_attachments())
                .map_err(|error| Update::SubmissionUncertain(error.to_string()))
        }
        Effect::Respond(ticket, reply) => transport
            .respond(ticket, reply)
            .map_err(|error| Update::Failed(format!("Could not answer Harness: {error}"))),
        Effect::NewSession => match transport.new_session() {
            Ok(Some(session)) => {
                app.session_started(session);
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(error) => Err(Update::NewSessionRejected(format!(
                "Could not start a new session: {error}"
            ))),
        },
        Effect::Resume(session) => {
            phase::mark("resume_effect", "-");
            transport
                .resume(&session)
                .map_err(|error| Update::ResumeRejected(format!("Could not resume: {error}")))
        }
        Effect::Cd(path) => transport
            .set_cwd(&path)
            .map_err(|error| Update::CwdFailed(format!("Could not change directory: {error}"))),
        Effect::Interrupt => transport
            .interrupt()
            .map_err(|error| Update::InterruptFailed(format!("Could not interrupt: {error}"))),
        Effect::Control(control) => transport
            .control(control)
            .map_err(|error| Update::Failed(format!("Harness request failed: {error}"))),
    };
    if let Err(update) = failed {
        app.apply(update);
    }
    Ok(false)
}

/// Drains the effects `App` queued during update and timed-maintenance turns,
/// in one pass: effects that a failure update queues wait for the next turn.
fn drain_effects(
    transport: &mut impl Transport,
    app: &mut App,
    catalog_job: &mut Option<catalog::Job>,
    dsh: &str,
    waker: &wake::Waker,
    clipboard: &mut impl clipboard::Clipboard,
) -> io::Result<Drain> {
    let effects = app.take_effects();
    if effects.is_empty() {
        return Ok(Drain::Empty);
    }
    for effect in effects {
        if dispatch_effect(transport, app, catalog_job, dsh, waker, clipboard, effect)? {
            return Ok(Drain::Quit);
        }
    }
    Ok(Drain::Dispatched)
}

#[cfg(test)]
mod tests;
