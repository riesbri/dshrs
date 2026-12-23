//! The Ctrl+T tool inspector: retained tool results and tool runs.

use super::{App, Tone};
use crate::{
    modal::{Modal, PickerKind},
    picker::{Item, Picker},
    transcript::{RunInfo, View},
};

const TOOL_RESULTS_HINT: &str = "Enter jump & toggle · ctrl+t runs · Esc close";

const TOOL_RUNS_HINT: &str = "Enter open/fold · ctrl+t results · Esc close";

const TOOL_RUNS_LOST_HINT: &str = "target left transcript · choose another · esc close";

/// What the open tool inspector's cached rows were built from. A cheap
/// equality check avoids reconstructing runs, labels and summaries on
/// unrelated updates, keys and redraws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ToolInspectorKey {
    pub(super) transcript: u64,
    pub(super) view: View,
    pub(super) runs: bool,
}

/// One run as a two-line inspector row: state, failure count and summary on
/// the label line; turn, ordinals and call targets/status on the detail line.
fn tool_run_item(run: &RunInfo) -> Item {
    let state = if run.open { "▾ open" } else { "▸ closed" };
    let mut facts = vec![state.to_owned()];
    if run.failed > 0 {
        facts.push(format!("{} failed", run.failed));
    }
    if run.no_result > 0 {
        facts.push(if run.no_result == 1 {
            "no result".into()
        } else {
            format!("{} no result", run.no_result)
        });
    }
    facts.push(run.phrase.clone());
    let label = facts.join(" · ");
    let mut ordered: Vec<_> = run.calls.iter().collect();
    // Put actionable states first so a narrow dialog still shows the pending
    // or failed target instead of truncating it behind completed calls.
    ordered.sort_by_key(|call| {
        if call.running {
            0
        } else if call.failed {
            1
        } else if call.no_result {
            2
        } else {
            3
        }
    });
    let calls = ordered
        .into_iter()
        .map(|call| {
            let base = if call.context.is_empty() {
                call.label.clone()
            } else if run.calls.len() == 1 {
                format!("{} {}", call.label, call.context)
            } else {
                call.context.clone()
            };
            let status = if call.running {
                "running"
            } else if call.no_result {
                "no result"
            } else if call.failed {
                "failed"
            } else {
                ""
            };
            if status.is_empty() {
                base
            } else {
                format!("{base} ({status})")
            }
        })
        .collect::<Vec<_>>();
    let detail = if calls.is_empty() {
        format!("turn {} · run {}", run.turn, run.ordinal)
    } else {
        format!(
            "{} · run {} · turn {}",
            calls.join(", "),
            run.ordinal,
            run.turn
        )
    };
    Item {
        search: String::new(),
        label,
        badge: None,
        detail,
        value: format!("run:{}", run.id),
    }
}

impl App {
    fn tool_output_items(&self) -> Vec<Item> {
        self.transcript
            .tool_outputs()
            .map(|(tool, expanded)| {
                let (label, detail) = self
                    .transcript
                    .tool_label_context(&tool.id)
                    .map(|(label, context)| (label.to_owned(), context.to_owned()))
                    .unwrap_or_else(|| (tool.label(), tool.context()));
                Item {
                    search: String::new(),
                    label,
                    value: tool.id.clone(),
                    detail,
                    badge: expanded.then(|| ("expanded".into(), Tone::Info)),
                }
            })
            .collect()
    }

    fn tool_run_items(&self) -> Vec<Item> {
        let runs = self.transcript.runs(self.transcript_view());
        runs.iter().rev().map(tool_run_item).collect()
    }

    fn tool_inspector_key(&self, runs: bool) -> ToolInspectorKey {
        ToolInspectorKey {
            transcript: self.transcript.revision(),
            view: self.transcript_view(),
            runs,
        }
    }

    fn build_tool_inspector_items(&mut self, runs: bool) -> Vec<Item> {
        #[cfg(test)]
        {
            self.tool_inspector_builds += 1;
        }
        if runs {
            self.tool_run_items()
        } else {
            self.tool_output_items()
        }
    }

    /// Open the Ctrl-T inspector on completed results (default) or on every
    /// tool run, including lone and pending ones.
    pub(super) fn open_tool_inspector(&mut self, runs: bool) {
        let key = self.tool_inspector_key(runs);
        let items = self.build_tool_inspector_items(runs);
        if runs {
            self.open_picker(
                PickerKind::ToolRuns,
                Picker::new("Tool runs", TOOL_RUNS_HINT, "No tool runs")
                    .with_items(items)
                    .stacked(),
            );
        } else {
            self.open_picker(
                PickerKind::ToolOutputs,
                Picker::new(
                    "Tool results",
                    TOOL_RESULTS_HINT,
                    "No completed tool results",
                )
                .with_items(items),
            );
        }
        self.tool_inspector = Some(key);
    }

    /// Keep the inspector's live list in step with the transcript while it is
    /// open. Rebuilds only when the cached transcript/view revision changed;
    /// repeated calls after the same revision are an O(1) no-op. The focused
    /// value is stable; if its run disappears the picker has no selection
    /// rather than acting on whatever now occupies the old index.
    pub(crate) fn sync_tool_inspector(&mut self) {
        let Some(kind) = self.picker_kind() else {
            return;
        };
        let runs = match kind {
            PickerKind::ToolRuns => true,
            PickerKind::ToolOutputs => false,
            _ => return,
        };
        let key = self.tool_inspector_key(runs);
        if self.tool_inspector == Some(key) {
            self.sync_tool_inspector_hint();
            return;
        }
        let items = self.build_tool_inspector_items(runs);
        {
            let Some(Modal::Picker { picker, .. }) = &mut self.modal else {
                return;
            };
            picker.refresh_items(items);
        }
        self.tool_inspector = Some(key);
        self.sync_tool_inspector_hint();
    }

    /// Keep the inspector's hint in step with the current selection (for
    /// example after the user moves away from a lost target) without
    /// rebuilding any rows.
    pub(super) fn sync_tool_inspector_hint(&mut self) {
        let Some(Modal::Picker { picker, kind }) = &mut self.modal else {
            return;
        };
        let normal = match kind {
            PickerKind::ToolRuns => TOOL_RUNS_HINT,
            PickerKind::ToolOutputs => TOOL_RESULTS_HINT,
            _ => return,
        };
        let lost = picker.selection_lost() && !picker.items.is_empty();
        let hint = if lost { TOOL_RUNS_LOST_HINT } else { normal };
        if picker.hint != hint {
            picker.hint = hint.into();
        }
    }

    #[cfg(test)]
    pub(crate) fn tool_inspector_build_count(&self) -> usize {
        self.tool_inspector_builds
    }

    pub(super) fn switch_tool_inspector(&mut self) {
        let Some(kind) = self.picker_kind() else {
            return;
        };
        let to_runs = matches!(kind, PickerKind::ToolOutputs);
        let key = self.tool_inspector_key(to_runs);
        let items = self.build_tool_inspector_items(to_runs);
        {
            let Some(Modal::Picker { picker, kind }) = &mut self.modal else {
                return;
            };
            *kind = if to_runs {
                PickerKind::ToolRuns
            } else {
                PickerKind::ToolOutputs
            };
            picker.title = if to_runs {
                "Tool runs".into()
            } else {
                "Tool results".into()
            };
            picker.hint = if to_runs {
                TOOL_RUNS_HINT.into()
            } else {
                TOOL_RESULTS_HINT.into()
            };
            picker.empty = if to_runs {
                "No tool runs".into()
            } else {
                "No completed tool results".into()
            };
            picker.set_stacked(to_runs);
            picker.set_items(items);
        }
        self.tool_inspector = Some(key);
    }
}
