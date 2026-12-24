use crate::{
    composer::Composer,
    theme,
    transcript::{CallDetail, truncate},
    transport::{Answer, Approval, AuthPrompt, Control, Outcome, Questions, Reply},
    wrap::{WrappedRow, wrap, wrap_rows},
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Margin, Rect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
};
use std::cell::{Cell, RefCell};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ApprovalChoice {
    Yes,
    No,
}

const APPROVAL_HINT: &str = "↑↓ select · enter confirm · esc cancel";
/// The tool's row, a spacer, both choices and the hint.
const APPROVAL_CHROME: usize = 5;

fn approval_head(approval: &Approval) -> Line<'static> {
    let t = theme::get();
    let mut head = vec![
        Span::styled("Allow ", t.bold()),
        Span::styled(
            approval.tool.clone(),
            t.accent().add_modifier(Modifier::BOLD),
        ),
        Span::styled("?", t.bold()),
    ];
    if approval.child_session.is_some() {
        head.push(Span::styled("  (from a subagent)", t.muted()));
    }
    Line::from(head)
}

/// Yes/No approval input. `ready` is armed only after the event loop has
/// submitted a frame showing this panel and observed a quiet input poll, so an
/// Enter already queued behind the request cannot approve it.
pub struct ApprovalInput {
    choice: ApprovalChoice,
    ready: bool,
}

impl ApprovalInput {
    /// `details_shown` preselects **Yes**. Without call details **No** is
    /// preselected, so a fresh Enter never allows a call blind.
    fn new(details_shown: bool) -> Self {
        Self {
            choice: if details_shown {
                ApprovalChoice::Yes
            } else {
                ApprovalChoice::No
            },
            ready: false,
        }
    }

    fn rows(&self) -> [Line<'static>; 2] {
        let t = theme::get();
        [(ApprovalChoice::Yes, "Yes"), (ApprovalChoice::No, "No")].map(|(choice, label)| {
            if self.choice == choice {
                Line::from(vec![
                    Span::styled("❯ ", t.selection_marker()),
                    Span::styled(label, t.selection_primary()),
                ])
            } else {
                Line::styled(format!("  {label}"), t.text())
            }
        })
    }

    fn idle(&mut self) -> bool {
        if self.ready {
            return false;
        }
        self.ready = true;
        true
    }

    fn waiting_for_idle(&self) -> bool {
        !self.ready
    }

    fn key(&mut self, key: KeyEvent) -> Option<Outcome> {
        if key.kind != KeyEventKind::Press {
            return None;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Esc, KeyModifiers::NONE) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                Some(Outcome::Cancel)
            }
            (KeyCode::Up, KeyModifiers::NONE) if self.ready => {
                self.choice = ApprovalChoice::Yes;
                None
            }
            (KeyCode::Down, KeyModifiers::NONE) if self.ready => {
                self.choice = ApprovalChoice::No;
                None
            }
            (KeyCode::Enter, KeyModifiers::NONE) if self.ready => Some(match self.choice {
                ApprovalChoice::Yes => Outcome::AllowOnce,
                ApprovalChoice::No => Outcome::Reject,
            }),
            // Reported repeats/releases, modified Enter, paste and ordinary
            // text never decide; they leave the highlighted choice alone.
            _ => None,
        }
    }
}

/// The scrollable middle of an approval: the whole call, then its reason.
#[derive(Default)]
pub struct ApprovalView {
    /// Rows laid out for this width and palette. A call can carry a whole
    /// file, so it is wrapped once rather than on every frame.
    rows: RefCell<(usize, usize, Vec<WrappedRow>)>,
    top: Cell<usize>,
    /// Detail rows the last frame had room for.
    page: Cell<usize>,
}

impl ApprovalView {
    fn overflows(&self) -> bool {
        let page = self.page.get();
        page > 0 && self.rows.borrow().2.len() > page
    }

    /// Moves by `rows`, stopping at the ends; false when everything is shown.
    fn scroll(&self, down: bool, rows: usize) -> bool {
        if !self.overflows() {
            return false;
        }
        let last = self.rows.borrow().2.len() - self.page.get();
        let top = self.top.get();
        self.top.set(if down {
            (top + rows).min(last)
        } else {
            top.saturating_sub(rows)
        });
        true
    }

    fn lay_out(&self, details: Option<&[CallDetail]>, reason: Option<&str>, width: usize) {
        let theme = theme::generation();
        let mut rows = self.rows.borrow_mut();
        if (rows.0, rows.1) != (width, theme) {
            *rows = (width, theme, approval_rows(details, reason, width));
        }
    }
}

/// Text from a call as terminal-safe lines: tabs keep their indentation and
/// control or direction-changing characters become visible marks.
fn call_lines(text: &str) -> Vec<String> {
    let text = crate::display::modal(&text.replace('\t', "    "));
    let text = text.strip_suffix('\n').unwrap_or(&text);
    text.split('\n').map(str::to_owned).collect()
}

fn approval_rows(
    details: Option<&[CallDetail]>,
    reason: Option<&str>,
    width: usize,
) -> Vec<WrappedRow> {
    let t = theme::get();
    let mut rows = Vec::new();
    let mut block = |text: &str, style: ratatui::style::Style, first: &str, rest: &str| {
        for (index, line) in call_lines(text).into_iter().enumerate() {
            let lead = if index == 0 { first } else { rest };
            rows.extend(wrap_rows(
                &[Span::styled(line, style)],
                width,
                &[Span::styled(lead.to_owned(), t.muted())],
                &[Span::raw(" ".repeat(lead.width()))],
            ));
        }
    };
    for detail in details.unwrap_or_default() {
        match detail {
            CallDetail::Target(text) => block(text, t.text(), "", ""),
            CallDetail::Removed(text) if text.is_empty() => {}
            CallDetail::Removed(text) => block(text, t.fg(t.removed), "- ", "- "),
            CallDetail::Added(text) => block(text, t.fg(t.added), "+ ", "+ "),
            CallDetail::Argument(name, value) => {
                let name = crate::display::single_line(name);
                if value.contains('\n') {
                    block(&format!("{name}:"), t.muted(), "", "");
                    let patch = value.starts_with("*** Begin Patch");
                    for line in call_lines(value) {
                        let style = match line.as_bytes().first() {
                            Some(b'+') if patch => t.fg(t.added),
                            Some(b'-') if patch => t.fg(t.removed),
                            _ => t.subdued(),
                        };
                        block(&line, style, "  ", "  ");
                    }
                } else {
                    block(value, t.subdued(), &format!("{name}: "), "");
                }
            }
        }
    }
    if details.is_none() {
        block(
            "Harness did not show this call's details here.",
            t.fg(t.warn),
            "",
            "",
        );
    }
    if let Some(reason) = reason {
        block(
            reason,
            t.subdued().add_modifier(Modifier::ITALIC),
            "reason ",
            "       ",
        );
    }
    rows
}

/// A Harness request that holds the bottom of the screen until answered.
pub enum Interaction {
    Approval {
        approval: Approval,
        /// What the guarded call does, when the transcript shows it.
        details: Option<Vec<CallDetail>>,
        view: ApprovalView,
        input: ApprovalInput,
    },
    Questions {
        set: Questions,
        index: usize,
        answers: Vec<Answer>,
        cursor: usize,
        picked: Vec<bool>,
        custom: Composer,
        typing: bool,
    },
    /// A provider sign-in flow asking for a choice, text or a secret.
    Auth {
        prompt: AuthPrompt,
        cursor: usize,
        input: Composer,
    },
}

pub enum Step {
    Stay,
    /// Answered: the reply for Harness and a line for the transcript.
    Done(Reply, String),
    /// A sign-in prompt was answered or the attempt cancelled.
    Control(Control),
}

impl Interaction {
    pub fn approval(approval: Approval, details: Option<Vec<CallDetail>>) -> Self {
        let input = ApprovalInput::new(details.is_some());
        Self::Approval {
            approval,
            details,
            view: ApprovalView::default(),
            input,
        }
    }

    pub fn questions(set: Questions) -> Self {
        let mut interaction = Self::Questions {
            set,
            index: 0,
            answers: Vec::new(),
            cursor: 0,
            picked: Vec::new(),
            custom: Composer::default(),
            typing: false,
        };
        interaction.reset_question();
        interaction
    }

    pub fn auth(prompt: AuthPrompt) -> Self {
        Self::Auth {
            prompt,
            cursor: 0,
            input: Composer::default(),
        }
    }

    pub fn ticket(&self) -> u64 {
        match self {
            Self::Approval { approval, .. } => approval.ticket,
            Self::Questions { set, .. } => set.ticket,
            Self::Auth { .. } => 0,
        }
    }

    pub fn request(&self) -> Option<&str> {
        match self {
            Self::Questions { set, .. } => Some(&set.request),
            Self::Approval { .. } | Self::Auth { .. } => None,
        }
    }

    /// The sign-in prompt this panel answers, if any.
    pub fn auth_prompt(&self) -> Option<(u64, u64)> {
        match self {
            Self::Auth { prompt, .. } => Some((prompt.attempt, prompt.prompt)),
            _ => None,
        }
    }

    /// The call of the attached session an approval is for.
    pub fn approval_call(&self) -> Option<&str> {
        match self {
            Self::Approval { approval, .. } if approval.child_session.is_none() => {
                approval.call.as_deref()
            }
            _ => None,
        }
    }

    pub fn is_approval(&self) -> bool {
        matches!(self, Self::Approval { .. })
    }

    /// Pages (or, for the wheel, steps) through a call too long for the panel.
    /// False when it is not an approval or the whole call is already shown.
    pub fn scroll_call(&self, down: bool, page: bool) -> bool {
        match self {
            Self::Approval { view, .. } => {
                let rows = if page {
                    view.page.get().saturating_sub(1).max(1)
                } else {
                    3
                };
                view.scroll(down, rows)
            }
            _ => false,
        }
    }

    pub fn is_questions(&self) -> bool {
        matches!(self, Self::Questions { .. })
    }

    pub fn is_plan_review(&self) -> bool {
        matches!(self, Self::Questions { set, .. } if set.items.iter().any(|item| item.plan_review))
    }

    /// An approval that will only take keys, or show its confirmation cue,
    /// once input has gone idle: the loop schedules a deadline for it.
    pub fn approval_waiting_for_idle(&self) -> bool {
        matches!(
            self,
            Self::Approval { input, .. } if input.waiting_for_idle()
        )
    }

    pub fn approval_input_idle(&mut self) -> bool {
        match self {
            Self::Approval { input, .. } => input.idle(),
            _ => false,
        }
    }

    fn reset_question(&mut self) {
        if let Self::Questions {
            set,
            index,
            cursor,
            picked,
            custom,
            typing,
            ..
        } = self
        {
            let options = set.items.get(*index).map_or(0, |item| item.options.len());
            *cursor = 0;
            *picked = vec![false; options];
            custom.clear();
            *typing = options == 0;
        }
    }

    pub fn paste(&mut self, text: &str) {
        if matches!(self, Self::Approval { .. }) {
            return;
        }
        if let Self::Auth { input, .. } = self {
            input.paste(text.trim());
            return;
        }
        if let Self::Questions {
            custom,
            typing: true,
            ..
        } = self
        {
            custom.paste(text);
        }
    }

    /// Escape-like dismissal (Esc or Ctrl-C).
    pub fn dismiss(&self) -> Step {
        match self {
            Self::Approval { .. } => Step::Done(Reply::Approval(Outcome::Cancel), String::new()),
            Self::Questions { .. } => Step::Done(Reply::Dismissed, "Dismissed the question".into()),
            Self::Auth { prompt, .. } => Step::Control(Control::CancelSignIn {
                attempt: prompt.attempt,
            }),
        }
    }

    /// A click on choice `index`: what moving to it and confirming does. A
    /// question that takes several answers toggles it instead.
    pub fn click(&mut self, index: usize) -> Step {
        let mut code = KeyCode::Enter;
        match self {
            Self::Auth { cursor, .. } => *cursor = index,
            Self::Approval { input, .. } if input.ready => {
                input.choice = if index == 0 {
                    ApprovalChoice::Yes
                } else {
                    ApprovalChoice::No
                };
            }
            Self::Approval { .. } => return Step::Stay,
            Self::Questions {
                set,
                index: item,
                cursor,
                ..
            } => {
                *cursor = index;
                if set
                    .items
                    .get(*item)
                    .is_some_and(|item| item.multi && index < item.options.len())
                {
                    code = KeyCode::Char(' ');
                }
            }
        }
        self.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// The labels of the choices on screen, in order.
    fn choices(&self) -> Vec<&str> {
        match self {
            Self::Approval { .. } => vec!["Yes", "No"],
            Self::Auth { prompt, .. } if prompt.kind == "select" => {
                prompt.options.iter().map(|(_, label)| &**label).collect()
            }
            Self::Questions {
                set,
                index,
                typing: false,
                ..
            } => set.items.get(*index).map_or_else(Vec::new, |item| {
                item.options
                    .iter()
                    .map(|(label, _)| &**label)
                    .chain(["Other…"])
                    .collect()
            }),
            _ => Vec::new(),
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Step {
        if let Self::Auth {
            prompt,
            cursor,
            input,
        } = self
        {
            let answer = |value: String| {
                Step::Control(Control::Answer {
                    attempt: prompt.attempt,
                    prompt: prompt.prompt,
                    value,
                })
            };
            if key.code == KeyCode::Esc {
                return self.dismiss();
            }
            if prompt.kind == "select" {
                let count = prompt.options.len();
                return match key.code {
                    KeyCode::Up | KeyCode::BackTab => {
                        *cursor = cursor.saturating_sub(1);
                        Step::Stay
                    }
                    KeyCode::Down | KeyCode::Tab => {
                        *cursor = (*cursor + 1).min(count.saturating_sub(1));
                        Step::Stay
                    }
                    KeyCode::Enter if count > 0 => answer(prompt.options[*cursor].0.clone()),
                    KeyCode::Char(digit @ '1'..='9') if (digit as usize - '1' as usize) < count => {
                        answer(prompt.options[digit as usize - '1' as usize].0.clone())
                    }
                    _ => Step::Stay,
                };
            }
            return match key.code {
                KeyCode::Enter if !input.text().trim().is_empty() => {
                    answer(input.text().trim().to_owned())
                }
                KeyCode::Backspace => {
                    input.backspace();
                    Step::Stay
                }
                KeyCode::Left => {
                    input.left();
                    Step::Stay
                }
                KeyCode::Right => {
                    input.right();
                    Step::Stay
                }
                KeyCode::Char(ch)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    input.insert(ch);
                    Step::Stay
                }
                _ => Step::Stay,
            };
        }
        match self {
            Self::Auth { .. } => unreachable!("handled above"),
            Self::Approval { input, .. } => match input.key(key) {
                // Harness reports the decision itself (approval/decided).
                Some(outcome) => Step::Done(Reply::Approval(outcome), String::new()),
                None => Step::Stay,
            },
            Self::Questions {
                set,
                index,
                answers,
                cursor,
                picked,
                custom,
                typing,
            } => {
                let Some(item) = set.items.get(*index) else {
                    return Step::Done(Reply::Answers(std::mem::take(answers)), String::new());
                };
                let other = item.options.len();
                let answer = if *typing {
                    match key.code {
                        KeyCode::Esc if other > 0 => {
                            *typing = false;
                            return Step::Stay;
                        }
                        KeyCode::Esc => return self.dismiss(),
                        KeyCode::Enter
                            if !key
                                .modifiers
                                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
                        {
                            let text = custom.text().trim().to_owned();
                            if text.is_empty() {
                                return Step::Stay;
                            }
                            Answer {
                                id: item.id.clone(),
                                selected: Vec::new(),
                                custom: Some(text),
                            }
                        }
                        KeyCode::Enter => {
                            custom.insert('\n');
                            return Step::Stay;
                        }
                        KeyCode::Backspace => {
                            custom.backspace();
                            return Step::Stay;
                        }
                        KeyCode::Left => {
                            custom.left();
                            return Step::Stay;
                        }
                        KeyCode::Right => {
                            custom.right();
                            return Step::Stay;
                        }
                        KeyCode::Char(ch)
                            if !key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            custom.insert(ch);
                            return Step::Stay;
                        }
                        _ => return Step::Stay,
                    }
                } else {
                    match key.code {
                        KeyCode::Esc => return self.dismiss(),
                        KeyCode::Up | KeyCode::BackTab => {
                            *cursor = cursor.saturating_sub(1);
                            return Step::Stay;
                        }
                        KeyCode::Down | KeyCode::Tab => {
                            *cursor = (*cursor + 1).min(other);
                            return Step::Stay;
                        }
                        KeyCode::Char(' ') if item.multi && *cursor < other => {
                            picked[*cursor] = !picked[*cursor];
                            return Step::Stay;
                        }
                        KeyCode::Char(digit @ '1'..='9') if !item.multi => {
                            let choice = digit as usize - '1' as usize;
                            if choice > other {
                                return Step::Stay;
                            }
                            *cursor = choice;
                            if choice == other {
                                *typing = true;
                                return Step::Stay;
                            }
                            Answer {
                                id: item.id.clone(),
                                selected: vec![item.options[choice].0.clone()],
                                custom: None,
                            }
                        }
                        KeyCode::Enter if *cursor == other => {
                            *typing = true;
                            return Step::Stay;
                        }
                        KeyCode::Enter => {
                            let mut selected: Vec<String> = item
                                .options
                                .iter()
                                .zip(picked.iter())
                                .filter(|(_, picked)| **picked)
                                .map(|((label, _), _)| label.clone())
                                .collect();
                            if selected.is_empty() {
                                selected.push(item.options[*cursor].0.clone());
                            }
                            Answer {
                                id: item.id.clone(),
                                selected,
                                custom: None,
                            }
                        }
                        _ => return Step::Stay,
                    }
                };
                answers.push(answer);
                *index += 1;
                if *index < set.items.len() {
                    self.reset_question();
                    return Step::Stay;
                }
                let Self::Questions { set, answers, .. } = self else {
                    unreachable!()
                };
                let summary = set
                    .items
                    .iter()
                    .zip(answers.iter())
                    .map(|(item, answer)| {
                        let label = item.header.clone().unwrap_or_else(|| item.question.clone());
                        let choice = answer
                            .custom
                            .clone()
                            .unwrap_or_else(|| answer.selected.join(", "));
                        format!("{} → {}", truncate(&label, 40), truncate(&choice, 60))
                    })
                    .collect::<Vec<_>>()
                    .join(" · ");
                Step::Done(Reply::Answers(std::mem::take(answers)), summary)
            }
        }
    }

    /// Rows the panel needs at `width`, borders included.
    pub fn height(&self, width: u16) -> u16 {
        let width = usize::from(width.saturating_sub(4)).max(1);
        let rows = match self {
            Self::Approval {
                approval,
                details,
                view,
                ..
            } => {
                view.lay_out(details.as_deref(), approval.reason.as_deref(), width);
                view.rows.borrow().2.len() + APPROVAL_CHROME
            }
            _ => self.lines(width).0.len(),
        };
        u16::try_from(rows + 2).unwrap_or(u16::MAX)
    }

    /// The approval's rows for a panel of exactly this size. The tool and the
    /// two choices always show; whatever part of the call does not fit is
    /// announced and can be paged to.
    fn approval_lines(&self, width: usize, height: usize) -> Vec<Line<'static>> {
        let Self::Approval {
            approval,
            details,
            view,
            input,
        } = self
        else {
            return Vec::new();
        };
        let t = theme::get();
        view.lay_out(details.as_deref(), approval.reason.as_deref(), width);
        let rows = view.rows.borrow();
        let total = rows.2.len();
        // Tight panels give up the spacer, then the hint, then the call.
        let spacer = height > 5;
        let hint = height > 4;
        let room = height.saturating_sub(3 + usize::from(spacer) + usize::from(hint));
        let mut lines = vec![approval_head(approval)];
        if room == 0 {
            view.page.set(0);
            if total > 0 {
                lines[0].push_span(Span::styled(
                    format!("  ({total} rows hidden)"),
                    t.fg(t.warn),
                ));
            }
        } else if total <= room {
            view.page.set(room);
            view.top.set(0);
            lines.extend(rows.2.iter().map(|row| row.line.clone()));
        } else {
            // One row says how much is out of view, unless that would leave
            // nothing of the call itself; then the tool's row says it.
            let page = room.saturating_sub(1).max(1);
            view.page.set(page);
            let top = view.top.get().min(total - page);
            view.top.set(top);
            lines.extend(rows.2[top..top + page].iter().map(|row| row.line.clone()));
            let span = if page == 1 {
                format!("row {} of {total}", top + 1)
            } else {
                format!("rows {}–{} of {total}", top + 1, top + page)
            };
            let cue = format!("{span} · pgup/pgdn");
            if room > 1 {
                lines.push(Line::styled(truncate(&cue, width), t.fg(t.warn)));
            } else {
                lines[0].push_span(Span::styled(format!("  {cue}"), t.fg(t.warn)));
            }
        }
        if spacer {
            lines.push(Line::default());
        }
        lines.extend(input.rows());
        if hint {
            lines.push(Line::styled(truncate(APPROVAL_HINT, width), t.muted()));
        }
        if height < 3 {
            lines.remove(0);
        }
        lines
    }

    /// Panel rows and, while typing, the cursor's row and column.
    fn lines(&self, width: usize) -> (Vec<Line<'static>>, Option<(usize, usize)>) {
        let t = theme::get();
        let mut lines = Vec::new();
        let mut cursor = None;
        let option = |lines: &mut Vec<Line<'static>>,
                      index: usize,
                      selected: bool,
                      mark: &str,
                      label: &str,
                      description: Option<&str>| {
            let lead = if selected { "› " } else { "  " };
            let text = format!("{lead}{}. {mark}{label}", index + 1);
            let mut spans = vec![Span::styled(
                truncate(&text, width),
                if selected { t.selected() } else { t.text() },
            )];
            if let Some(description) = description {
                let room = width.saturating_sub(text.width() + 3);
                if room > 8 {
                    spans.push(Span::styled(
                        format!(" — {}", truncate(description, room)),
                        if selected {
                            t.band().fg(t.subdued)
                        } else {
                            t.subdued()
                        },
                    ));
                }
            }
            lines.push(Line::from(spans));
        };
        match self {
            Self::Auth {
                prompt,
                cursor: selected,
                input,
            } => {
                lines.extend(wrap(
                    &[Span::styled(prompt.message.clone(), t.bold())],
                    width,
                    &[],
                    &[],
                ));
                lines.push(Line::default());
                if prompt.kind == "select" {
                    for (index, (_, label)) in prompt.options.iter().enumerate() {
                        option(&mut lines, index, index == *selected, "", label, None);
                    }
                } else {
                    let shown = if prompt.kind == "secret" {
                        "•".repeat(input.text().chars().count())
                    } else {
                        input.text().to_owned()
                    };
                    let shown = if shown.is_empty() {
                        prompt.placeholder.clone().unwrap_or_default()
                    } else {
                        truncate(&shown, width.saturating_sub(4))
                    };
                    cursor = Some((
                        lines.len(),
                        4 + input.text().width().min(width.saturating_sub(5)),
                    ));
                    lines.push(Line::from(vec![
                        Span::styled("  > ", t.accent()),
                        Span::styled(
                            shown,
                            if input.is_empty() {
                                t.muted()
                            } else {
                                t.fg(ratatui::style::Color::Reset)
                            },
                        ),
                    ]));
                }
                lines.push(Line::default());
                lines.push(Line::styled(
                    truncate(
                        if prompt.kind == "select" {
                            "enter choose · 1-9 pick · esc cancel sign-in"
                        } else {
                            "enter send · esc cancel sign-in"
                        },
                        width,
                    ),
                    t.muted(),
                ));
            }
            Self::Approval {
                approval,
                details,
                view,
                input,
            } => {
                lines.push(approval_head(approval));
                view.lay_out(details.as_deref(), approval.reason.as_deref(), width);
                lines.extend(view.rows.borrow().2.iter().map(|row| row.line.clone()));
                lines.push(Line::default());
                lines.extend(input.rows());
                lines.push(Line::styled(truncate(APPROVAL_HINT, width), t.muted()));
            }
            Self::Questions {
                set,
                index,
                cursor: selected,
                picked,
                custom,
                typing,
                ..
            } => {
                let Some(item) = set.items.get(*index) else {
                    return (lines, None);
                };
                let mut head = Vec::new();
                if let Some(header) = &item.header {
                    head.push(Span::styled(format!(" {header} "), t.selected()));
                    head.push(Span::raw(" "));
                }
                if set.items.len() > 1 {
                    head.push(Span::styled(
                        format!("{}/{}", index + 1, set.items.len()),
                        t.muted(),
                    ));
                }
                if !head.is_empty() {
                    lines.push(Line::from(head));
                }
                lines.extend(wrap(
                    &[Span::styled(item.question.clone(), t.bold())],
                    width,
                    &[],
                    &[],
                ));
                if item.detail.is_some() {
                    lines.push(Line::styled(
                        "  details are in the transcript above · pgup to read",
                        t.muted(),
                    ));
                }
                lines.push(Line::default());
                for (number, (label, description)) in item.options.iter().enumerate() {
                    let mark = if item.multi {
                        if picked.get(number).copied().unwrap_or(false) {
                            "[x] "
                        } else {
                            "[ ] "
                        }
                    } else {
                        ""
                    };
                    option(
                        &mut lines,
                        number,
                        !*typing && number == *selected,
                        mark,
                        label,
                        description.as_deref(),
                    );
                }
                let other = item.options.len();
                if *typing {
                    let layout = custom.layout(width.saturating_sub(4).max(1));
                    let first = lines.len();
                    for (row, text) in layout.rows.iter().enumerate() {
                        let lead = if row == 0 { "  > " } else { "    " };
                        lines.push(Line::from(vec![
                            Span::styled(lead, t.accent()),
                            Span::raw(text.clone()),
                        ]));
                    }
                    cursor = Some((first + layout.cursor.0, 4 + layout.cursor.1));
                } else {
                    option(
                        &mut lines,
                        other,
                        *selected == other,
                        "",
                        "Other…",
                        Some("type your own answer"),
                    );
                }
                lines.push(Line::default());
                let hint = match (*typing, item.multi) {
                    (true, _) => "enter send · shift+enter new line · esc back",
                    (false, true) => "space toggle · enter confirm · esc dismiss",
                    (false, false) => "enter choose · 1-9 pick · esc dismiss",
                };
                lines.push(Line::styled(truncate(hint, width), t.muted()));
            }
        }
        (lines, cursor)
    }

    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let t = theme::get();
        let title = match self {
            Self::Approval { .. } => " Permission ",
            Self::Questions { .. } => " Harness asks ",
            Self::Auth { .. } => " Sign in ",
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(t.fg(t.warn))
            .title(Span::styled(
                title,
                t.fg(t.warn).add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area).inner(Margin::new(1, 0));
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        let width = usize::from(inner.width).max(1);
        let (lines, cursor) = if self.is_approval() {
            (self.approval_lines(width, usize::from(inner.height)), None)
        } else {
            self.lines(width)
        };
        let skip = lines.len().saturating_sub(usize::from(inner.height));
        if let Some((row, column)) = cursor
            && row >= skip
            && row - skip < usize::from(inner.height)
        {
            frame.set_cursor_position((
                inner.x + column.min(usize::from(inner.width)) as u16,
                inner.y + (row - skip) as u16,
            ));
        }
        crate::mouse::surface(inner);
        if let Self::Approval { view, .. } = self {
            // The call starts under the tool's row. Copied, a wrapped
            // command is the one line it was.
            let rows = view.rows.borrow();
            let shown = rows.2.iter().skip(view.top.get()).take(view.page.get());
            for (row, y) in shown.zip(inner.y + 1..inner.bottom()) {
                if row.copy.soft {
                    crate::mouse::soft_wrap(y, row.copy.join.clone(), row.copy.start);
                }
            }
        }
        // The hint, where it fits, is the last row. The choices end right
        // above it, or above the blank row that sets it apart.
        let hint = !self.is_approval() || inner.height > 4;
        let gap = usize::from(hint) + usize::from(!self.is_approval());
        let screen = |row: usize| Some(inner.y + row.checked_sub(skip)? as u16);
        if hint
            && let Some(last) = lines.len().checked_sub(1)
            && let Some(y) = screen(last)
        {
            crate::mouse::hints(inner.x, y, inner.right(), &lines[last]);
        }
        let choices = self.choices();
        let first = lines.len().checked_sub(choices.len() + gap);
        // What the choices are about, as far as it is in view: a click must
        // not answer for a command that only just scrolled in. Moving
        // between choices or ticking them asks nothing new.
        let shown: Vec<_> = first
            .filter(|_| !choices.is_empty())
            .and_then(|first| lines.get(skip..first))
            .unwrap_or_default()
            .iter()
            .map(Line::to_string)
            .collect();
        crate::mouse::guard((self.ticket(), shown));
        if let Some(first) = first {
            for (index, label) in choices.into_iter().enumerate() {
                if let Some(y) = screen(first + index).filter(|y| *y < inner.bottom()) {
                    crate::mouse::row(Rect::new(inner.x, y, inner.width, 1), index, label);
                }
            }
        }
        frame.render_widget(Paragraph::new(lines).scroll((skip as u16, 0)), inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::Question;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn approval() -> Interaction {
        Interaction::approval(
            Approval {
                ticket: 3,
                tool: "bash".into(),
                call: Some("c".into()),
                reason: Some("writes outside the workspace".into()),
                child_session: None,
                arguments: None,
            },
            Some(vec![CallDetail::Target("rm -rf build".into())]),
        )
    }

    fn question(id: &str, multi: bool) -> Question {
        Question {
            id: id.into(),
            header: Some("Plan review".into()),
            question: "Approve this plan?".into(),
            detail: Some("1. do it".into()),
            options: vec![
                ("Approve".into(), None),
                ("Keep planning".into(), Some("revise first".into())),
            ],
            multi,
            plan_review: false,
        }
    }

    #[test]
    fn approval_defaults_to_yes_and_one_fresh_enter_allows_once() {
        let mut panel = approval();
        let stay = |panel: &mut Interaction, event| assert!(matches!(panel.key(event), Step::Stay));
        assert!(panel.approval_waiting_for_idle());

        // An Enter already queued with the request cannot decide it.
        stay(&mut panel, key(KeyCode::Enter));
        assert!(panel.approval_input_idle());
        assert!(!panel.approval_waiting_for_idle());
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            stay(
                &mut panel,
                KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, kind),
            );
        }
        stay(
            &mut panel,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL),
        );
        stay(
            &mut panel,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
        );
        panel.paste("\r\n1\u{19}\u{07}");
        for code in [
            KeyCode::Tab,
            KeyCode::Char(' '),
            KeyCode::Char('1'),
            KeyCode::Char('y'),
            KeyCode::Char('n'),
        ] {
            stay(&mut panel, key(code));
        }
        stay(
            &mut panel,
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
        );
        stay(
            &mut panel,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
        );
        stay(
            &mut panel,
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
        );
        assert!(matches!(
            panel.key(key(KeyCode::Enter)),
            Step::Done(Reply::Approval(Outcome::AllowOnce), _)
        ));
    }

    fn shown(panel: &Interaction, width: usize, height: usize) -> Vec<String> {
        panel
            .approval_lines(width, height)
            .iter()
            .map(|line| line.spans.iter().map(|span| &*span.content).collect())
            .collect()
    }

    fn approval_of(details: Option<Vec<CallDetail>>) -> Interaction {
        Interaction::approval(
            Approval {
                ticket: 3,
                tool: "bash".into(),
                call: Some("c".into()),
                reason: None,
                child_session: None,
                arguments: None,
            },
            details,
        )
    }

    #[test]
    fn approval_without_details_defaults_to_no() {
        let mut panel = approval_of(None);
        let rows = shown(&panel, 60, 9);
        assert!(
            rows.iter()
                .any(|row| row.starts_with("Harness did not show"))
        );
        assert!(rows.contains(&"❯ No".to_owned()));
        assert!(!rows.contains(&"❯ Yes".to_owned()));
        panel.approval_input_idle();
        assert!(matches!(
            panel.key(key(KeyCode::Enter)),
            Step::Done(Reply::Approval(Outcome::Reject), _)
        ));
    }

    #[test]
    fn approval_shows_every_line_of_a_command_that_fits() {
        let panel = approval_of(Some(vec![
            CallDetail::Target("echo one\n\trm -rf two\u{202e}".into()),
            CallDetail::Argument("timeoutMs".into(), "5".into()),
        ]));
        assert_eq!(panel.height(64), 3 + 5 + 2);
        assert_eq!(
            shown(&panel, 60, 8),
            [
                "Allow bash?",
                "echo one",
                "    rm -rf two\u{fffd}",
                "timeoutMs: 5",
                "",
                "❯ Yes",
                "  No",
                APPROVAL_HINT,
            ]
        );
        assert!(!panel.scroll_call(true, true), "nothing is out of view");
    }

    #[test]
    fn approval_pages_through_a_call_that_does_not_fit() {
        let command: Vec<_> = (1..=9).map(|n| format!("line {n}")).collect();
        let panel = approval_of(Some(vec![CallDetail::Target(command.join("\n"))]));
        let rows = shown(&panel, 60, 9);
        assert_eq!(rows.len(), 9);
        assert_eq!(
            rows[1..5],
            ["line 1", "line 2", "line 3", "rows 1–3 of 9 · pgup/pgdn"]
        );
        for _ in 0..9 {
            assert!(panel.scroll_call(true, true));
        }
        assert_eq!(
            shown(&panel, 60, 9)[1..5],
            ["line 7", "line 8", "line 9", "rows 7–9 of 9 · pgup/pgdn"]
        );
        // However short the panel, hidden rows are announced and the choices
        // stay visible.
        for height in 3..9 {
            let rows = shown(&panel, 60, height);
            assert_eq!(rows.len(), height, "{rows:?}");
            assert!(
                rows.iter()
                    .any(|row| row.contains("of 9") || row.contains("rows hidden"))
            );
            assert!(rows.iter().any(|row| row == "❯ Yes") && rows.iter().any(|row| row == "  No"));
        }
        assert_eq!(shown(&panel, 60, 2), ["❯ Yes", "  No"]);
    }

    #[test]
    fn approval_says_when_the_call_is_unknown_and_marks_edits() {
        let panel = approval_of(None);
        assert!(shown(&panel, 60, 9)[1].starts_with("Harness did not show"));
        let panel = approval_of(Some(vec![
            CallDetail::Target("src/a.rs".into()),
            CallDetail::Removed("old\n".into()),
            CallDetail::Added("new\nmore".into()),
        ]));
        assert_eq!(
            shown(&panel, 60, 10)[1..5],
            ["src/a.rs", "- old", "+ new", "+ more"]
        );
    }

    #[test]
    fn approval_arrows_select_and_escape_cancels() {
        let mut panel = approval();
        assert!(matches!(
            panel.key(key(KeyCode::Esc)),
            Step::Done(Reply::Approval(Outcome::Cancel), _)
        ));

        for gesture in [
            key(KeyCode::Esc),
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        ] {
            let mut panel = approval();
            panel.approval_input_idle();
            assert!(matches!(
                panel.key(gesture),
                Step::Done(Reply::Approval(Outcome::Cancel), _)
            ));
        }

        let mut panel = approval();
        assert!(matches!(panel.key(key(KeyCode::Down)), Step::Stay));
        panel.approval_input_idle();
        panel.key(key(KeyCode::Down));
        assert!(matches!(
            panel.key(key(KeyCode::Enter)),
            Step::Done(Reply::Approval(Outcome::Reject), _)
        ));

        let mut panel = approval();
        panel.approval_input_idle();
        panel.key(key(KeyCode::Down));
        panel.key(key(KeyCode::Up));
        assert!(matches!(
            panel.key(key(KeyCode::Enter)),
            Step::Done(Reply::Approval(Outcome::AllowOnce), _)
        ));
    }

    #[test]
    fn questions_step_through_options_custom_text_and_multi_select() {
        let mut panel = Interaction::questions(Questions {
            ticket: 1,
            request: "r".into(),
            items: vec![
                question("a", false),
                question("b", false),
                question("c", true),
            ],
        });
        assert!(matches!(panel.key(key(KeyCode::Char('2'))), Step::Stay));
        panel.key(key(KeyCode::Down));
        panel.key(key(KeyCode::Down));
        panel.key(key(KeyCode::Enter));
        for ch in "later".chars() {
            panel.key(key(KeyCode::Char(ch)));
        }
        assert!(matches!(panel.key(key(KeyCode::Enter)), Step::Stay));
        panel.key(key(KeyCode::Char(' ')));
        panel.key(key(KeyCode::Down));
        panel.key(key(KeyCode::Char(' ')));
        let Step::Done(Reply::Answers(answers), summary) = panel.key(key(KeyCode::Enter)) else {
            panic!("expected answers");
        };
        assert_eq!(answers[0].selected, ["Keep planning"]);
        assert_eq!(answers[1].custom.as_deref(), Some("later"));
        assert_eq!(answers[2].selected, ["Approve", "Keep planning"]);
        assert_eq!(
            answers.iter().map(|a| a.id.as_str()).collect::<String>(),
            "abc"
        );
        assert!(summary.starts_with("Plan review → Keep planning"));
    }

    #[test]
    fn free_text_questions_start_typing_and_esc_dismisses() {
        let mut item = question("a", false);
        item.options.clear();
        let mut panel = Interaction::questions(Questions {
            ticket: 1,
            request: "r".into(),
            items: vec![item],
        });
        panel.paste("why");
        assert!(matches!(
            panel.key(key(KeyCode::Enter)),
            Step::Done(Reply::Answers(answers), _) if answers[0].custom.as_deref() == Some("why")
        ));
        let mut panel = Interaction::questions(Questions {
            ticket: 1,
            request: "r".into(),
            items: vec![question("a", false)],
        });
        assert!(matches!(
            panel.key(key(KeyCode::Esc)),
            Step::Done(Reply::Dismissed, _)
        ));
    }

    /// The model can write the reason: it must not reorder or hide text.
    #[test]
    fn the_reason_shows_controls_as_marks() {
        let rows = |reason: &str| {
            crate::theme::with_test_palette("plain", || {
                approval_rows(Some(&[]), Some(reason), 40)
                    .iter()
                    .map(|row| row.line.to_string())
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            rows("safe \u{202e}mr\u{1b}[2K\nthen"),
            ["reason safe \u{fffd}mr\u{fffd}[2K", "       then"]
        );
    }
}
