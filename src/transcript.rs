mod cells;
mod runs;
mod search;
mod shell;
mod text;
mod tools;

pub use cells::{
    more_reasoning_rows, reasoning_rows_indented, streaming_thought_row, streaming_thought_time,
    thought_shows_time,
};
pub(crate) use runs::run_icon;
use runs::{Hint, Kind, Summary, ToolFacts, kind, summary_row};
pub use runs::{LIVE_LINE_LEAD, RunInfo};
pub use search::FindField;
pub use search::FindMatch;
use search::{
    NameSegment, display_name_mapped, name_highlight, parse_tool_arguments,
    target_text_from_parsed, tool_target_text,
};
pub(crate) use search::{SearchCell, count_field, display_name, for_each_field_match, nth_field};
#[cfg(test)]
pub(crate) use search::{
    name_mapping_builds, reset_name_mapping_builds, reset_tool_argument_parses,
    tool_argument_parses,
};
pub use shell::Shell;
pub use text::truncate;
use text::{
    cut_to_columns, fit, fit_line, locate_line_range, locate_source_line, preview_row,
    push_lines_budgeted, result_lines, row_has_highlight, take_prefix_width, window_text,
};
pub use tools::CallDetail;
pub(crate) use tools::call_details;
use tools::{DETAILED_PREVIEW, RESULT_GUTTER, render_tool, summarize};

use crate::{
    diff::Applied,
    display::{safe_text, safe_text_owned},
    stopwatch::Stopwatch,
    theme,
    transport::{AppliedDiffs, SubagentOutcome, Thought, Todo},
    wrap::{RowCopy, WrappedRow},
};
use ratatui::text::{Line, Span};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// Static facts about the attached Harness session, shown in the header and footer.
#[derive(Clone, Default)]
pub struct Info {
    pub model: String,
    pub cwd: String,
    pub session: String,
}

pub enum Cell {
    Header(Info),
    User(String),
    /// What another agent told the subagent on screen.
    Told {
        from: String,
        text: String,
    },
    Assistant(String),
    Thinking(Thought),
    Tool(Tool),
    Shell(Shell),
    Todos(Vec<Todo>),
    Notice(String),
    /// The subagent whose conversation this is.
    Subagent(String),
    /// Subagents Harness started one after the other.
    SubagentsStarted(Vec<Started>),
    /// A settled subagent, with Harness's summary and recorded outcome.
    SubagentSettled {
        summary: String,
        outcome: SubagentOutcome,
    },
    Error(String),
}

/// A subagent that Harness started.
pub struct Started {
    pub child: String,
    /// What the list of subagents calls it.
    pub title: String,
    /// The model it runs on, once known.
    pub model: Option<String>,
}

impl Cell {
    /// A call that has no result yet, made safe to draw.
    pub fn tool_call(id: String, name: String, arguments: String) -> Self {
        Self::Tool(Tool {
            id,
            name: safe_text_owned(name),
            arguments: safe_text_owned(arguments),
            output: None,
            error: false,
            diff: None,
        })
    }
}

/// A tool call and, once Harness reports it, its result.
pub struct Tool {
    pub id: String,
    pub name: String,
    pub arguments: String,
    pub output: Option<String>,
    pub error: bool,
    /// The change a successful result applied, when Harness reported it.
    pub diff: Option<Applied>,
}

impl Tool {
    pub fn label(&self) -> String {
        display_name(&self.name)
    }

    pub fn context(&self) -> String {
        summarize(&self.arguments)
    }
}

/// How reasoning is presented (`/thinking`). Independent of [`Display`]:
/// changing the display mode never changes this, and vice versa.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Thinking {
    /// One row: what is being written while it streams, then its first line.
    /// A click on its `✻` expands one thought.
    #[default]
    Collapsed,
    Full,
    Hidden,
}

/// How tool activity is presented (`/view`, Ctrl-O for Detailed). A display
/// mode only chooses defaults for presentation; it never changes, hides from
/// copy-on-demand, or reorders the cells underneath.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Display {
    /// Prompts and replies first: tool runs fold to one summary row, and a
    /// lone successful call is one line. Failures and running calls stay.
    Focus,
    /// Lone calls keep a short output preview; runs list one line per call
    /// and fold once they finish if they are long.
    #[default]
    Normal,
    /// Every call is listed with a longer output preview.
    Detailed,
}

impl Display {
    pub const MODES: [(Display, &'static str, &'static str); 3] = [
        (
            Display::Focus,
            "focus",
            "One summary per turn: interim replies fold with the tools",
        ),
        (
            Display::Normal,
            "normal",
            "One summary line per tool run; failures listed; click to open",
        ),
        (
            Display::Detailed,
            "detailed",
            "Tool runs open: every call with its output preview",
        ),
    ];

    pub fn id(self) -> &'static str {
        Self::MODES
            .iter()
            .find(|(mode, ..)| *mode == self)
            .map_or("normal", |(_, id, _)| id)
    }

    pub fn parse(id: &str) -> Option<Self> {
        Self::MODES
            .iter()
            .find(|(_, name, _)| *name == id)
            .map(|(mode, ..)| *mode)
    }
}

/// Presentation choices that change a cell's layout, so they key the cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub display: Display,
    pub thinking: Thinking,
    /// The active find target, temporarily revealing and highlighting only
    /// that run/call while find is open.
    pub find: Option<FindMatch>,
    /// `/diffs`: applied edits show their diff under the call.
    pub diffs: bool,
}

impl Default for View {
    fn default() -> Self {
        Self {
            display: Display::default(),
            thinking: Thinking::default(),
            find: None,
            diffs: true,
        }
    }
}

/// What a click on a [`Hit`] target toggles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    /// One tool call's full output, or one collapsed thought.
    Expand,
    /// A run of consecutive tool calls (the cell that draws its heading).
    Group,
    /// The `✻` marker of a thought streaming as the active run's live line:
    /// expands the live stream, never toggles the run.
    Stream,
}

/// A clickable region of a rendered cell: row `row`, columns `cols.0..cols.1`.
/// Targets sit only on cells that carry no copyable text (a decorative
/// prefix, or a row whose copy metadata is hidden), so a click that toggles
/// can never also be the first half of a word-copy double-click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub row: usize,
    pub cols: (usize, usize),
    pub toggle: Toggle,
}

/// Rendered lines plus the copy metadata produced by the same layout.
#[derive(Default)]
pub struct RenderedContent {
    pub lines: Vec<Line<'static>>,
    pub copy: Vec<RowCopy>,
    /// Click targets, by row within this content.
    pub targets: Vec<Hit>,
    /// Row within this content where the active find match is drawn (the
    /// exact occurrence, or its bounded excerpt), for scroll anchoring.
    pub find_row: Option<usize>,
    /// Status dots of live work, by row and span within this content.
    /// The cached rows hold their static style; the view pulses them at
    /// draw time (`Transcript::pulses`), so the pulse never invalidates the
    /// render cache.
    pub pulses: Vec<Pulse>,
}

/// Where a live status dot is drawn: a row and the span on it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pulse {
    pub row: usize,
    pub span: usize,
}

impl RenderedContent {
    fn new() -> Self {
        Self::default()
    }

    fn from_wrapped(rows: Vec<WrappedRow>) -> Self {
        let mut content = Self::new();
        content.push_wrapped(rows);
        content
    }

    fn push_wrapped(&mut self, rows: Vec<WrappedRow>) {
        for row in rows {
            self.lines.push(row.line);
            self.copy.push(row.copy);
        }
    }

    fn push_hidden(&mut self, line: Line<'static>) {
        self.lines.push(line);
        self.copy.push(RowCopy::hidden());
    }

    /// A click target on row `row` that expands or collapses the call.
    fn expand_target(&mut self, row: usize, cols: (usize, usize)) {
        self.targets.push(Hit {
            row,
            cols,
            toggle: Toggle::Expand,
        });
    }

    /// A derived row of a call (a result summary, `no output`, an
    /// affordance) under its `{indent}  {mark} ` gutter: hidden from copy;
    /// when `toggle`, the whole row expands or collapses the call.
    fn push_status(
        &mut self,
        indent: usize,
        width: usize,
        mark: &str,
        text: &str,
        style: ratatui::style::Style,
        toggle: bool,
    ) {
        let t = theme::get();
        let row = self.lines.len();
        let room = width.saturating_sub(indent + RESULT_GUTTER);
        self.push_hidden(Line::from(vec![
            Span::styled(format!("{}  {mark} ", " ".repeat(indent)), t.muted()),
            Span::styled(truncate(text, room), style),
        ]));
        if toggle {
            self.expand_target(row, (0, usize::MAX));
        }
    }

    /// Appends `other` below these rows, moving its click targets with it.
    fn append(&mut self, other: RenderedContent) {
        let offset = self.lines.len();
        self.lines.extend(other.lines);
        self.copy.extend(other.copy);
        self.targets
            .extend(other.targets.into_iter().map(|hit| Hit {
                row: hit.row + offset,
                ..hit
            }));
    }
}

/// How much of one cell a layout shows. Decided per cell by the grouping
/// pass from the display mode, the reasoning setting and explicit toggles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Level {
    /// No rows (a folded run member, or hidden reasoning).
    Hidden,
    /// One header row (a collapsed thought's first line).
    #[default]
    Line,
    /// The header and at most this many output rows.
    Preview(usize),
    /// The arguments and the whole output, up to `TOOL_FULL` rows.
    Full,
}

/// One cell's place in the presentation, derived (never stored by Harness).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Presentation {
    /// Drawn directly under the previous shown cell, without a blank row:
    /// members of one tool run read as one block.
    joined: bool,
    /// Columns of indentation (run members sit under their summary).
    indent: usize,
    level: Level,
    /// Set on the first call of a run: it draws the run's summary.
    heading: Option<Summary>,
    /// The user expanded this cell; drawn so it can be collapsed again.
    expanded: bool,
    /// A call without a result while its turn still runs. Once the turn
    /// has ended, a missing result is shown as such, not as running.
    pending: bool,
    /// Active find target when it falls on this cell. Presentation-only:
    /// clears back to the user's folds when find closes.
    reveal: Option<FindMatch>,
    /// The call shows its applied diff (`/diffs on`, a successful result
    /// with valid hunks) in place of its output preview.
    diff: bool,
    /// The last cell of an active run ends with a row for the live line,
    /// below everything the run shows, so that it stays in view as the run
    /// grows. `draw_live_line` fills it.
    live_line: bool,
    /// How long the call ran, once it has finished.
    took: Option<Duration>,
}

/// Shows paths under the home directory as `~/…`.
pub fn display_path(path: &std::path::Path) -> String {
    match std::env::var_os("HOME").map(std::path::PathBuf::from) {
        Some(home) if path.starts_with(&home) && home.as_os_str().len() > 1 => {
            let rest = path.strip_prefix(&home).unwrap_or(path);
            if rest.as_os_str().is_empty() {
                "~".into()
            } else {
                format!("~/{}", rest.display())
            }
        }
        _ => path.display().to_string(),
    }
}

/// A cell's rows and the width they were wrapped at.
/// Keyed by width and theme only: the display mode and reasoning setting
/// reach a cell through its `Presentation`, and `regroup` marks exactly the
/// cells whose presentation changed, so a mode switch never re-renders an
/// unchanged prompt or reply.
type Rendered = ((usize, usize), RenderedContent);

/// A committed cell and its layout.
struct Entry {
    id: u64,
    cell: Cell,
    cache: Option<Rendered>,
    /// Edits invalidate the next layout, not the rows already shown. A mouse
    /// selection can keep using the last layout until it releases the view.
    dirty: bool,
    /// Rows this cell had in the last layout (`height`); 0 if not laid out.
    laid_out: usize,
    /// The Harness turn that produced it; tool runs never span two turns.
    turn: u64,
    /// The user expanded this call's output or this thought.
    expanded: bool,
    /// The user opened or folded the run this call leads; `None` follows
    /// the display mode.
    group_open: Option<bool>,
    /// Derived by `regroup`; matches `cache` whenever the cache is current.
    presentation: Presentation,
    /// A call's parsed facts (`None` for other cells).
    facts: Option<ToolFacts>,
    /// Searchable content version: bumped when a tool result changes.
    find_version: u64,
    /// How long a call has been running here. Replayed calls have none.
    running: Option<Stopwatch>,
    /// How long the call ran, by Harness's record.
    took: Option<Duration>,
}

/// Cells that arrived since the transcript started, for the "new below"
/// indicator. Updates to a cell (a tool result, a newer todo snapshot) are
/// not arrivals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Arrivals {
    /// Prompts, replies, notices, subagent starts and settlements, and errors.
    pub messages: u64,
    pub tools: u64,
}

impl Arrivals {
    pub fn since(self, seen: Arrivals) -> Arrivals {
        Arrivals {
            messages: self.messages.saturating_sub(seen.messages),
            tools: self.tools.saturating_sub(seen.tools),
        }
    }
}

/// Source bytes of stale cells above which one layout renders them on several
/// threads. A reopened session with large Markdown replies, or a resize of
/// one, lays out every cell at once; below this the work is a few
/// milliseconds and threads would only add their start-up cost.
const PARALLEL_RENDER_MIN_BYTES: usize = 256 * 1024;
/// Upper bound on render threads, including the UI thread. Four keeps most
/// of the gain (bench-bytes reopen 73 -> 45 ms; eight: 40 ms) for a third of
/// the extra peak memory (+2.2 MiB; eight: +6.3 MiB).
const PARALLEL_RENDER_MAX_THREADS: usize = 4;

/// Renders `jobs` at `width`, in order. Rendering a cell is a pure function
/// of the cell, its presentation, its facts, the width and the theme, so the
/// rows are identical however the work is spread.
fn render_entries(jobs: &[&Entry], width: usize) -> Vec<RenderedContent> {
    let render = |entry: &Entry| {
        entry
            .cell
            .render(width, &entry.presentation, entry.facts.as_ref())
    };
    let bytes: usize = jobs.iter().map(|entry| entry.cell.source_bytes()).sum();
    let threads = if bytes < PARALLEL_RENDER_MIN_BYTES {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, std::num::NonZero::get)
            .min(PARALLEL_RENDER_MAX_THREADS)
            .min(jobs.len())
    };
    if threads <= 1 {
        return jobs.iter().map(|entry| render(entry)).collect();
    }
    // Cells differ widely in size, so workers take the next cell as they
    // finish rather than a fixed share.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        loop {
            let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some(entry) = jobs.get(index) else {
                return done;
            };
            done.push((index, render(entry)));
        }
    };
    let mut out: Vec<Option<RenderedContent>> =
        std::iter::repeat_with(|| None).take(jobs.len()).collect();
    std::thread::scope(|scope| {
        // A thread the system refuses leaves its share to the others.
        let workers: Vec<_> = (1..threads)
            .filter_map(|_| {
                std::thread::Builder::new()
                    .name("dshrs-layout".into())
                    .spawn_scoped(scope, work)
                    .ok()
            })
            .collect();
        for (index, content) in work() {
            out[index] = Some(content);
        }
        for worker in workers {
            let done = worker
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            for (index, content) in done {
                out[index] = Some(content);
            }
        }
    });
    out.into_iter()
        .map(|content| content.expect("every cell is rendered once"))
        .collect()
}

/// Bounded presentation cache of committed cells; Harness keeps the real history.
pub struct Transcript {
    cells: VecDeque<Entry>,
    limit: usize,
    /// Rows of the last layout removed from the top by eviction since
    /// `take_evicted_rows`; the viewport subtracts them to stay on its content.
    evicted_rows: usize,
    /// Stable identities for presented cells, independent of row offsets.
    next_cell_id: u64,
    /// The current Harness turn, stamped on each pushed cell.
    turn: u64,
    arrivals: Arrivals,
    /// The view the current presentation was derived for; `None` after any
    /// change that can move a run boundary or a call's status.
    grouped: Option<View>,
    /// A turn is running: the last run is active (present tense, hint).
    live: bool,
    /// What the live line says while no output is streaming; derived by
    /// `regroup`.
    hint: Option<Hint>,
    /// The latest row of a thought still streaming into the active run,
    /// shown as its live line instead of as rows of its own (which would
    /// vanish into the run when the thought commits).
    streaming: Option<String>,
    /// A thought streaming into the active run draws rows of its own.
    thought_in_place: bool,
    /// When the next layout is drawn, for the time on the live line.
    now: Option<Instant>,
    /// What streaming tool-call arguments prepare (`Preparing Write… · 12.0 KB`), when
    /// they are the latest provisional output: the active run's live line.
    preparing: Option<String>,
    /// Layouts done so far (`height` calls), to tell a relocation snapshot
    /// taken from the last layout from a stale one.
    layouts: u64,
    /// Where every laid-out cell was before the first eviction since the last
    /// layout, so the reader's row can be found again by cell id.
    relocation: Option<Relocation>,
    /// Cheap monotonic revision of content, run structure, open state and
    /// live/turn activity. Every mutation that can change a derived run or
    /// its presentation bumps it, so observers such as the run inspector and
    /// find can skip rebuilding with one integer comparison.
    revision: u64,
    #[cfg(test)]
    renders: usize,
}

/// A row of the transcript pinned to a cell: its id and the row's offset from
/// the cell's own first row. A run heading drawn above a call is `-1`, and a
/// blank separator above the cell (or its heading) is the next row up, so a
/// call that gains or loses the heading keeps its own rows in place.
pub type Anchor = (u64, isize);

/// The first row of a placed cell's own content, below any run heading.
/// A folded lead draws only its heading: its own rows are empty, and the
/// heading still counts as the row above them, so opening or folding the run
/// keeps the heading's anchor identity.
fn body_start(start: usize, entry: &Entry, rows: usize) -> usize {
    let heading = usize::from(entry.presentation.heading.is_some());
    start + heading.min(rows)
}

/// The last layout's cell positions, captured before an eviction. Evicting
/// can refold a run (a run of six becomes five and opens), so subtracting
/// the evicted rows cannot keep the reader in place; relocating by cell id
/// can.
pub struct Relocation {
    layout: u64,
    total: usize,
    /// Rows already subtracted from the viewport since the snapshot, in
    /// frames a held selection kept the old layout (`note_held_shift`).
    evicted: usize,
    /// `(id, first own row, end row)` per laid-out cell, in order.
    cells: Vec<(u64, usize, usize)>,
}

impl Relocation {
    /// Where a row of the old layout is now, after `height` (less any rows a
    /// held selection already subtracted). Rows of an evicted cell land on the
    /// oldest row left; rows after the committed cells (the live reply) move
    /// with the committed total.
    pub fn relocate(&self, transcript: &Transcript, row: usize, committed: usize) -> usize {
        let row = row + self.evicted;
        for &(id, body, end) in &self.cells {
            if row < end {
                let offset = row as isize - body as isize;
                return transcript.row_of(id, offset).unwrap_or(0);
            }
        }
        (row + committed).saturating_sub(self.total)
    }

    #[cfg(test)]
    fn shifted_row(&self, row: usize) -> usize {
        row.saturating_sub(self.evicted)
    }
}

/// Where each placed (non-empty) entry starts, honouring the blank row
/// between cells that are not joined into one run.
struct Placed<'a> {
    entries: std::collections::vec_deque::Iter<'a, Entry>,
    end: usize,
    shown: bool,
}

impl<'a> Iterator for Placed<'a> {
    type Item = (usize, &'a Entry, &'a RenderedContent);

    fn next(&mut self) -> Option<Self::Item> {
        for entry in self.entries.by_ref() {
            let Some((_, content)) = &entry.cache else {
                continue;
            };
            if content.lines.is_empty() {
                continue;
            }
            let start = self.end + usize::from(self.shown && !entry.presentation.joined);
            self.shown = true;
            self.end = start + content.lines.len();
            return Some((start, entry, content));
        }
        None
    }
}

impl Transcript {
    pub fn new(limit: usize) -> Self {
        Self {
            cells: VecDeque::new(),
            limit,
            evicted_rows: 0,
            next_cell_id: 0,
            turn: 0,
            arrivals: Arrivals::default(),
            grouped: None,
            live: false,
            hint: None,
            streaming: None,
            thought_in_place: false,
            now: None,
            preparing: None,
            layouts: 0,
            relocation: None,
            revision: 0,
            #[cfg(test)]
            renders: 0,
        }
    }

    /// Cheap monotonic revision of everything a derived run list depends on:
    /// cells, eviction/re-heading, open state, live status, turn changes and
    /// presentation regrouping. Reading it never walks the cells.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn touch(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// A call with no result is running only while its owning turn is the
    /// current live turn; a call left over from an earlier turn has no
    /// result, it is not running again.
    fn turn_is_live(&self, turn: u64) -> bool {
        self.live && turn == self.turn
    }

    fn call_running(&self, entry: &Entry, tool: &Tool) -> bool {
        tool.output.is_none() && self.turn_is_live(entry.turn)
    }

    /// A held selection subtracted `rows` evicted rows from the viewport
    /// instead of relocating; the snapshot adds them back when it is used.
    pub fn note_held_shift(&mut self, rows: usize) {
        if let Some(relocation) = &mut self.relocation {
            relocation.evicted += rows;
        }
    }

    /// The relocation captured since the last layout, if any. Call once per
    /// frame, after `height`; a snapshot from an older layout is dropped.
    pub fn take_relocation(&mut self) -> Option<Relocation> {
        let layout = self.layouts;
        self.relocation
            .take()
            .filter(|relocation| relocation.layout.wrapping_add(1) == layout)
    }

    pub(crate) fn header_only(&self) -> bool {
        self.cells.len() == 1 && matches!(self.cells[0].cell, Cell::Header(_))
    }

    /// Update the first committed header without disturbing later transcript
    /// cells. A header that has already been evicted is left absent.
    pub fn set_header(&mut self, info: Info) {
        if let Some(entry) = self.cells.front_mut()
            && matches!(entry.cell, Cell::Header(_))
        {
            entry.cell = Cell::Header(info);
            entry.cache = None;
            entry.dirty = true;
            self.touch();
        }
    }

    /// Whether a turn is running, so the last run reads as in progress.
    pub fn set_live(&mut self, live: bool) {
        if self.live != live {
            self.live = live;
            self.grouped = None;
            self.touch();
        }
    }

    /// Whether the live tail run is open under `view`; `None` when a thought
    /// committing now would not join a live run at the tail. Fold state is
    /// derived the same way `regroup` derives it (including a find reveal).
    pub fn tail_run_open(&self, view: View) -> Option<bool> {
        let mut index = 0;
        while index < self.cells.len() {
            let Some(end) = self.run_end(index, view.display) else {
                index += 1;
                continue;
            };
            if end + 1 == self.cells.len() {
                let first = &self.cells[index];
                if !self.turn_is_live(first.turn) {
                    return None;
                }
                return Some(self.run_open(index, end, view));
            }
            index = end + 1;
        }
        None
    }

    /// The latest row of a thought streaming into the active run, if any.
    pub fn set_streaming_thought(&mut self, line: Option<String>) {
        // Only its arrival and end change the layout; the words in between
        // are drawn over the cached rows.
        if self.streaming.is_some() != line.is_some() {
            self.grouped = None;
            self.touch();
        }
        self.streaming = line;
    }

    /// Whether a thought streaming into the active run draws its own rows
    /// after the committed ones, so the live line need not name it.
    pub fn set_thought_in_place(&mut self, in_place: bool) {
        if self.thought_in_place != in_place {
            self.thought_in_place = in_place;
            self.grouped = None;
            self.touch();
        }
    }

    /// What streaming tool-call arguments prepare, if they are the latest
    /// provisional output. The live line names it before a thought.
    pub fn set_preparing(&mut self, what: Option<String>) {
        if self.preparing.is_some() != what.is_some() {
            self.grouped = None;
        }
        self.preparing = what;
    }

    /// Cells pushed from now on belong to a new Harness turn. A live run
    /// from the previous turn stops reading as active immediately.
    pub fn begin_turn(&mut self) {
        self.turn = self.turn.wrapping_add(1);
        self.grouped = None;
        self.touch();
    }

    pub fn push(&mut self, cell: Cell) {
        if self.cells.len() == self.limit
            && self
                .relocation
                .as_ref()
                .is_none_or(|relocation| relocation.layout != self.layouts)
        {
            // The first eviction since the last layout: remember where every
            // cell of that layout was. Later evictions before the next layout
            // relocate against the same snapshot.
            let mut total = 0;
            let cells: Vec<_> = self
                .placed()
                .map(|(start, entry, content)| {
                    let rows = content.lines.len();
                    total = start + rows;
                    (entry.id, body_start(start, entry, rows), total)
                })
                .collect();
            // Nothing laid out yet: nobody is reading a position to keep.
            self.relocation = (!cells.is_empty()).then_some(Relocation {
                layout: self.layouts,
                total,
                evicted: 0,
                cells,
            });
        }
        if self.cells.len() == self.limit
            && let Some(evicted) = self.cells.pop_front()
            && evicted.laid_out > 0
        {
            // Exactly what leaves the last layout as drawn from the caches:
            // its rows (a lead's heading included) and the blank row that
            // separated it from the next shown cell. A cell joined to it (a
            // run member) had no blank row to lose. This is what a held
            // selection sees; once the transcript is laid out again, the
            // relocation snapshot corrects for any refolding.
            let gap = self
                .cells
                .iter()
                .find(|entry| entry.laid_out > 0)
                .is_some_and(|entry| !entry.presentation.joined);
            self.evicted_rows += evicted.laid_out + usize::from(gap);
        }
        match &cell {
            // A subagent start or settlement replaced a notice and is at
            // least as worth knowing about, so it counts as a message.
            Cell::User(_)
            | Cell::Told { .. }
            | Cell::Assistant(_)
            | Cell::Notice(_)
            | Cell::Shell(_)
            | Cell::SubagentsStarted(_)
            | Cell::SubagentSettled { .. }
            | Cell::Error(_) => {
                self.arrivals.messages += 1;
            }
            // A call starts without output. A result whose call already left
            // the bounded cache arrives as a finished call: an update, not new.
            Cell::Tool(tool) if tool.output.is_none() => self.arrivals.tools += 1,
            Cell::Tool(_) => {}
            Cell::Header(_) | Cell::Subagent(_) | Cell::Thinking(_) | Cell::Todos(_) => {}
        }
        let facts = match &cell {
            Cell::Tool(tool) => Some(ToolFacts::of(tool)),
            _ => None,
        };
        self.cells.push_back(Entry {
            id: self.next_cell_id,
            facts,
            cell,
            cache: None,
            dirty: false,
            laid_out: 0,
            turn: self.turn,
            expanded: false,
            group_open: None,
            presentation: Presentation::default(),
            find_version: 0,
            running: None,
            took: None,
        });
        self.next_cell_id = self.next_cell_id.wrapping_add(1);
        self.revision = self.revision.wrapping_add(1);
        self.grouped = None;
        self.touch();
    }

    /// Every cell that has arrived; compare two readings with `since`.
    pub fn arrivals(&self) -> Arrivals {
        self.arrivals
    }

    /// Rows removed from the top of the last layout by eviction since the
    /// last call. Cells pushed and evicted between two layouts count nothing:
    /// they were never part of it.
    pub fn take_evicted_rows(&mut self) -> usize {
        std::mem::take(&mut self.evicted_rows)
    }

    pub fn has_evicted_rows(&self) -> bool {
        self.evicted_rows != 0
    }

    fn call_mut(&mut self, id: &str) -> Option<&mut Entry> {
        self.cells
            .iter_mut()
            .rev()
            .find(|entry| matches!(&entry.cell, Cell::Tool(tool) if tool.id == id))
    }

    /// The call just pushed runs from `now`.
    pub fn start_call(&mut self, now: Instant) {
        if let Some(entry) = self.cells.back_mut() {
            entry.running = Some(Stopwatch::started(now));
        }
    }

    /// Stops a running call's time while it waits for an approval.
    pub fn hold_call(&mut self, id: &str, held: bool, now: Instant) {
        if let Some(running) = self.call_mut(id).and_then(|entry| entry.running.as_mut()) {
            if held {
                running.pause(now);
            } else {
                running.run(now);
            }
        }
    }

    /// How long a finished call ran.
    pub fn set_took(&mut self, id: &str, elapsed: Duration) {
        if let Some(entry) = self.call_mut(id) {
            entry.took = Some(elapsed);
            self.grouped = None;
            self.touch();
        }
    }

    /// The time the next layout is for.
    pub fn set_now(&mut self, now: Instant) {
        self.now = Some(now);
    }

    /// When the time on the live line changes next, if it shows one.
    pub fn next_second(&self, now: Instant) -> Option<Instant> {
        self.running_call()?.next_second(now)
    }

    /// Records a tool result on its call; the diff comes back when the call
    /// is not shown. A failed result keeps no diff: it applied nothing.
    pub fn update_tool(
        &mut self,
        id: &str,
        output: &str,
        error: bool,
        diff: Option<Applied>,
    ) -> Result<(), Option<Applied>> {
        for entry in self.cells.iter_mut().rev() {
            if let Cell::Tool(tool) = &mut entry.cell
                && tool.id == id
            {
                tool.output = Some(output.to_owned());
                tool.error = error;
                tool.diff = diff.filter(|_| !error);
                entry.dirty = true;
                entry.find_version = entry.find_version.wrapping_add(1);
                self.revision = self.revision.wrapping_add(1);
                self.grouped = None;
                self.touch();
                return Ok(());
            }
        }
        Err(diff)
    }

    /// Records a call's result, made safe to draw. A result whose call is not
    /// here comes back as a cell of its own.
    pub fn finish_tool(
        &mut self,
        id: String,
        output: String,
        error: bool,
        diffs: Option<AppliedDiffs>,
    ) -> Option<Cell> {
        let output = safe_text_owned(output);
        // Tabs keep their indentation; other control text is made
        // safe to draw, as for any output.
        let diff = diffs
            .filter(|_| !error)
            .and_then(|diffs| Applied::new(&diffs, |text| safe_text(&text.replace('\t', "    "))));
        let diff = self.update_tool(&id, &output, error, diff).err()?;
        Some(Cell::Tool(Tool {
            id,
            name: "tool".into(),
            arguments: String::new(),
            output: Some(output),
            error,
            diff,
        }))
    }

    /// Names the model of a subagent already in the transcript.
    pub fn set_subagent_model(&mut self, id: &str, name: String) {
        for entry in self.cells.iter_mut().rev() {
            if let Cell::SubagentsStarted(started) = &mut entry.cell
                && let Some(started) = started.iter_mut().find(|started| started.child == id)
            {
                if started.model.as_ref() != Some(&name) {
                    started.model = Some(name);
                    entry.dirty = true;
                    self.revision = self.revision.wrapping_add(1);
                    self.touch();
                }
                return;
            }
        }
    }

    pub fn tool_outputs(&self) -> impl Iterator<Item = (&Tool, bool)> {
        self.cells
            .iter()
            .rev()
            .filter_map(|entry| match &entry.cell {
                Cell::Tool(tool) if tool.output.is_some() => Some((tool, entry.expanded)),
                _ => None,
            })
    }

    /// Expand or collapse one tool call's output (Ctrl-T).
    pub fn toggle_tool(&mut self, id: String) {
        if let Some(entry) = self
            .cells
            .iter()
            .rev()
            .find(|entry| matches!(&entry.cell, Cell::Tool(tool) if tool.id == id))
        {
            self.toggle(entry.id, Toggle::Expand);
        }
    }

    /// Open or fold one run by its lead cell id, using the same explicit
    /// `group_open` state as a click on its summary. Regroups first so a run
    /// that arrived since the last layout still has its heading.
    pub fn toggle_run(&mut self, id: u64, view: View) -> bool {
        self.regroup(view);
        self.toggle(id, Toggle::Group)
    }

    /// Applies a click target found by `hit`. False when the cell is gone.
    /// One tool output is expanded at a time: expanding another collapses
    /// the previous one, so inspection never piles up hundreds of rows.
    pub fn toggle(&mut self, id: u64, toggle: Toggle) -> bool {
        let Some(index) = self.cells.iter().position(|entry| entry.id == id) else {
            return false;
        };
        if toggle == Toggle::Expand
            && matches!(self.cells[index].cell, Cell::Tool(_))
            && !self.cells[index].expanded
        {
            for entry in &mut self.cells {
                if matches!(entry.cell, Cell::Tool(_)) {
                    entry.expanded = false;
                }
            }
        }
        match toggle {
            Toggle::Expand => {
                let entry = &mut self.cells[index];
                entry.expanded = !entry.expanded;
            }
            Toggle::Group => {
                // The live line belongs to the run's last cell; its heading,
                // to the first.
                let lead = if self.cells[index].presentation.live_line {
                    self.cells
                        .range(..=index)
                        .rposition(|entry| entry.presentation.heading.is_some())
                } else {
                    Some(index)
                };
                let Some(entry) = lead.and_then(|lead| self.cells.get_mut(lead)) else {
                    return false;
                };
                let Some(heading) = &entry.presentation.heading else {
                    return false;
                };
                entry.group_open = Some(!heading.open);
            }
            Toggle::Stream => return false,
        }
        self.grouped = None;
        self.touch();
        true
    }

    /// Everything a shown tool call asks for, for approval prompts.
    pub fn call_details(&self, id: &str) -> Option<Vec<CallDetail>> {
        self.cells.iter().rev().find_map(|entry| match &entry.cell {
            Cell::Tool(tool) if tool.id == id => Some(call_details(&tool.arguments)),
            _ => None,
        })
    }

    /// One-line description of a shown tool call.
    #[cfg(test)]
    pub fn tool_summary(&self, id: &str) -> Option<String> {
        self.cells.iter().rev().find_map(|entry| match &entry.cell {
            Cell::Tool(tool) if tool.id == id => Some(match &entry.facts {
                Some(facts) => facts.context_line().to_owned(),
                None => tool.context(),
            }),
            _ => None,
        })
    }

    /// Cached label and one-line context of a shown tool call, for pickers;
    /// reuses the facts parsed when the call arrived instead of reparsing.
    pub fn tool_label_context(&self, id: &str) -> Option<(&str, &str)> {
        self.cells
            .iter()
            .rev()
            .find_map(|entry| match (&entry.cell, &entry.facts) {
                (Cell::Tool(tool), Some(facts)) if tool.id == id => {
                    Some((facts.label.as_str(), facts.context_line()))
                }
                _ => None,
            })
    }

    /// Subagents started one after the other are listed together.
    pub fn push_started(&mut self, started: Started) {
        if let Some(entry) = self.cells.back_mut()
            && entry.turn == self.turn
            && let Cell::SubagentsStarted(all) = &mut entry.cell
        {
            all.push(started);
            entry.dirty = true;
            self.arrivals.messages += 1;
            self.revision = self.revision.wrapping_add(1);
            self.touch();
        } else {
            self.push(Cell::SubagentsStarted(vec![started]));
        }
    }

    /// Todo lists are whole snapshots; a newer one replaces a trailing older one.
    pub fn push_todos(&mut self, todos: Vec<Todo>) {
        if let Some(entry) = self.cells.back_mut()
            && matches!(entry.cell, Cell::Todos(_))
        {
            entry.cell = Cell::Todos(todos);
            entry.dirty = true;
            self.grouped = None;
            self.touch();
        } else {
            self.push(Cell::Todos(todos));
        }
    }

    /// Whether the committed thought containing `text` is expanded.
    #[cfg(test)]
    pub fn thought_expanded(&self, text: &str) -> Option<bool> {
        self.cells.iter().find_map(|entry| match &entry.cell {
            Cell::Thinking(thought) if thought.text.contains(text) => Some(entry.expanded),
            _ => None,
        })
    }

    /// The newest cell's identity.
    pub fn last_id(&self) -> Option<u64> {
        self.cells.back().map(|entry| entry.id)
    }

    /// Expand one cell: a committed thought the user already expanded while
    /// it streamed. A cell already evicted is ignored.
    pub fn expand(&mut self, id: u64) {
        if let Some(entry) = self.cells.iter_mut().find(|entry| entry.id == id) {
            entry.expanded = true;
            self.grouped = None;
            self.touch();
        }
    }

    pub fn clear(&mut self) {
        self.cells.clear();
        self.evicted_rows = 0;
        self.grouped = None;
        self.relocation = None;
        self.touch();
    }

    #[cfg(test)]
    pub fn cells(&self) -> impl Iterator<Item = &Cell> {
        self.cells.iter().map(|entry| &entry.cell)
    }

    /// Searchable cells in transcript order with their id and content version.
    /// Find caches per-cell counts keyed by these, so unchanged cells are not
    /// rescanned when the transcript changes.
    pub(crate) fn search_cells(&self) -> impl Iterator<Item = (u64, u64, SearchCell<'_>)> {
        self.cells.iter().map(|entry| {
            (
                entry.id,
                entry.find_version,
                SearchCell::new(&entry.cell, entry.facts.as_ref()),
            )
        })
    }

    pub(crate) fn search_cell(&self, id: u64) -> Option<(u64, SearchCell<'_>)> {
        for entry in &self.cells {
            if entry.id == id {
                return Some((
                    entry.find_version,
                    SearchCell::new(&entry.cell, entry.facts.as_ref()),
                ));
            }
            if entry.id > id {
                break;
            }
        }
        None
    }

    /// Test convenience: collects every match over committed prompt/reply
    /// text, canonical tool names (with label aliases), full explicit targets
    /// and retained results, in transcript order. Production find never calls
    /// this; it stores per-cell counts and resolves occurrences lazily.
    #[cfg(test)]
    pub fn find_matches(&self, query: &str) -> Vec<FindMatch> {
        let needle = crate::find::Needle::new(query);
        if needle.is_empty() {
            return Vec::new();
        }
        let mut matches = Vec::new();
        for entry in &self.cells {
            let search = SearchCell::new(&entry.cell, entry.facts.as_ref());
            for &field in search.fields() {
                for_each_field_match(search, field, &needle, &mut |start, end| {
                    matches.push(FindMatch {
                        cell: entry.id,
                        field,
                        start,
                        end,
                    });
                    true
                });
            }
        }
        matches
    }

    /// The transcript row of the active find target after `height`. A cell
    /// that was evicted, was not rendered, or could not identify the exact
    /// occurrence has no row: never silently return the cell's first row.
    pub fn find_row(&self, reveal: &FindMatch) -> Option<usize> {
        for (start, entry, content) in self.placed() {
            if entry.id == reveal.cell {
                let local = content.find_row?;
                if local >= content.lines.len() {
                    return None;
                }
                return Some(start + local);
            }
        }
        None
    }

    /// The same anchor when its cell survives; otherwise the top of the next
    /// surviving cell (eviction removes oldest cells first). `None` when no
    /// cell survives at or after the old anchor.
    pub fn surviving_anchor(&self, id: u64, offset: isize) -> Option<Anchor> {
        if self.cells.iter().any(|entry| entry.id == id) {
            return Some((id, offset));
        }
        self.cells
            .iter()
            .find(|entry| entry.id > id)
            .map(|entry| (entry.id, 0))
    }

    /// Laid-out cells with their first row, in order.
    fn placed(&self) -> Placed<'_> {
        Placed {
            entries: self.cells.iter(),
            end: 0,
            shown: false,
        }
    }

    /// Total rows at `width`, one blank row between non-empty cells that are
    /// not joined into a run; renders and caches any cell whose layout is stale.
    pub fn height(&mut self, width: usize, view: View) -> usize {
        self.regroup(view);
        self.layouts = self.layouts.wrapping_add(1);
        let key = (width, theme::generation());
        let stale: Vec<usize> = self
            .cells
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry.dirty
                    || entry
                        .cache
                        .as_ref()
                        .is_none_or(|(cached, _)| *cached != key)
            })
            .map(|(index, _)| index)
            .collect();
        if !stale.is_empty() {
            let jobs: Vec<&Entry> = stale.iter().map(|&index| &self.cells[index]).collect();
            let rendered = render_entries(&jobs, width);
            for (index, content) in stale.into_iter().zip(rendered) {
                let entry = &mut self.cells[index];
                entry.cache = Some((key, content));
                entry.dirty = false;
                #[cfg(test)]
                {
                    self.renders += 1;
                }
            }
        }
        self.draw_live_line(width);
        let mut total = 0;
        let mut shown = false;
        for entry in self.cells.iter_mut() {
            let lines = entry
                .cache
                .as_ref()
                .map_or(0, |(_, content)| content.lines.len());
            entry.laid_out = lines;
            if lines > 0 {
                total += usize::from(shown && !entry.presentation.joined) + lines;
                shown = true;
            }
        }
        total
    }

    /// Position of a tool's header; call after updating the layout with `height`.
    pub fn tool_row(&self, id: &str) -> Option<usize> {
        self.placed()
            .find_map(|(start, entry, content)| match &entry.cell {
                Cell::Tool(tool) if tool.id == id => {
                    // A run's first call draws the heading above its own header.
                    let heading = usize::from(entry.presentation.heading.is_some());
                    Some(start + heading.min(content.lines.len() - 1))
                }
                _ => None,
            })
    }

    /// The click target at a transcript row and column of the last layout.
    pub fn hit(&self, row: usize, col: usize) -> Option<(u64, Toggle)> {
        for (start, entry, content) in self.placed() {
            if row < start {
                return None;
            }
            let local = row - start;
            if local < content.lines.len() {
                return content
                    .targets
                    .iter()
                    .find(|hit| hit.row == local && (hit.cols.0..hit.cols.1).contains(&col))
                    .map(|hit| (entry.id, hit.toggle));
            }
        }
        None
    }

    /// The cell drawn at `row` of the last layout and the row's offset in it,
    /// so a relayout (a mode switch, an expansion) can keep it in place.
    /// A separator row anchors to the cell below it with a negative offset,
    /// so it stays a separator above that cell.
    pub fn anchor(&self, row: usize) -> Option<Anchor> {
        self.placed().find_map(|(start, entry, content)| {
            let rows = content.lines.len();
            (row < start + rows).then(|| {
                let body = body_start(start, entry, rows);
                (entry.id, row as isize - body as isize)
            })
        })
    }

    /// Where `anchor`'s cell is now, after `height`. A cell that no longer
    /// shows resolves to where it would start.
    pub fn row_of(&self, id: u64, offset: isize) -> Option<usize> {
        let mut end = 0;
        let mut shown = false;
        for entry in &self.cells {
            let lines = entry
                .cache
                .as_ref()
                .map_or(0, |(_, content)| content.lines.len());
            let start = end + usize::from(shown && lines > 0 && !entry.presentation.joined);
            if entry.id == id {
                if lines == 0 {
                    return Some(start);
                }
                let body = body_start(start, entry, lines);
                let own = start + lines - body;
                return Some(match usize::try_from(offset) {
                    Ok(offset) if own > 0 => body + offset.min(own - 1),
                    // A folded lead draws only its heading.
                    Ok(_) => start,
                    Err(_) => body.saturating_sub(offset.unsigned_abs()),
                });
            }
            if lines > 0 {
                end = start + lines;
                shown = true;
            }
        }
        None
    }

    /// Borrow the presented cell containing `row`, not the mutable source
    /// cell. Separators between cells have no word to select.
    pub fn copy_cell_at(&self, row: usize) -> Option<(usize, &[RowCopy], u64)> {
        for (start, entry, content) in self.placed() {
            if row < start + content.copy.len() {
                return (row >= start).then_some((start, content.copy.as_slice(), entry.id));
            }
        }
        None
    }

    /// Cells rendered (not served from the cache) so far.
    #[cfg(test)]
    pub fn renders(&self) -> usize {
        self.renders
    }

    /// Live status dots in the `count` rows from `start`, by row within
    /// that window, for the view to pulse over the cached rows.
    pub fn pulses(&self, start: usize, count: usize) -> Vec<Pulse> {
        let mut pulses = Vec::new();
        for (first, _, content) in self.placed() {
            if first >= start + count {
                break;
            }
            for pulse in &content.pulses {
                let row = first + pulse.row;
                if (start..start + count).contains(&row) {
                    pulses.push(Pulse {
                        row: row - start,
                        ..*pulse
                    });
                }
            }
        }
        pulses
    }

    /// `count` rows starting at row `start`, with the copy metadata for the
    /// same rows. Call `height` first. Only the visible window is cloned.
    pub fn rows_with_copy(&self, start: usize, count: usize) -> (Vec<Line<'static>>, Vec<RowCopy>) {
        let mut lines = Vec::with_capacity(count);
        let mut copy = Vec::with_capacity(count);
        let mut position = 0;
        for (first, _, content) in self.placed() {
            if lines.len() == count {
                break;
            }
            let last = first + content.lines.len();
            if last <= start {
                position = last;
                continue;
            }
            // The blank separator row, if any, before this cell.
            for _ in position.max(start)..first {
                if lines.len() < count {
                    lines.push(Line::default());
                    copy.push(RowCopy::default());
                }
            }
            let skip = start.saturating_sub(first);
            for (line, row) in content.lines.iter().zip(&content.copy).skip(skip) {
                if lines.len() == count {
                    break;
                }
                lines.push(line.clone());
                copy.push(row.clone());
            }
            position = last;
        }
        (lines, copy)
    }

    #[cfg(test)]
    pub fn rows(&self, start: usize, count: usize) -> Vec<Line<'static>> {
        self.rows_with_copy(start, count).0
    }

    pub fn copy_rows(&self, start: usize, count: usize) -> Vec<RowCopy> {
        self.rows_with_copy(start, count).1
    }

    /// Every row at the default view; for tests and small transcripts.
    #[cfg(test)]
    pub fn lines(&mut self, width: usize) -> Vec<Line<'static>> {
        self.lines_in(width, View::default())
    }

    #[cfg(test)]
    pub fn lines_in(&mut self, width: usize, view: View) -> Vec<Line<'static>> {
        let height = self.height(width, view);
        self.rows(0, height)
    }
}

/// The call has an applied diff to show and `/diffs` is on.
fn shows_diff(tool: &Tool, view: View) -> bool {
    view.diffs && !tool.error && tool.output.is_some() && tool.diff.is_some()
}

fn thought_level(thinking: Thinking, expanded: bool) -> Level {
    match thinking {
        Thinking::Hidden => Level::Hidden,
        Thinking::Full => Level::Full,
        Thinking::Collapsed if expanded => Level::Full,
        Thinking::Collapsed => Level::Line,
    }
}

#[cfg(test)]
mod tests;
