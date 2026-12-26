//! The tail of one job's output, bounded in lines and bytes.

use super::model::{JobOutput, OutputChannel, OutputChunk};
use std::collections::VecDeque;

const JOB_TAIL_BYTES: usize = 32 * 1024;
const JOB_PARTIAL_BYTES: usize = 8 * 1024;
const JOB_MAX_LINES: usize = 2_000;

#[derive(Clone, Debug)]
pub(super) struct OutputLine {
    pub(super) text: String,
    pub(super) channel: Option<OutputChannel>,
    pub(super) gap_before: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct JobTail {
    pub(super) job_id: String,
    pub(super) lines: VecDeque<OutputLine>,
    pub(super) partial: String,
    pub(super) partial_channel: Option<OutputChannel>,
    next: u64,
    pub(super) gap: bool,
    pub(super) settled: bool,
    bytes: usize,
}

impl JobTail {
    pub(super) fn of(job_id: &str) -> Self {
        Self {
            job_id: job_id.to_owned(),
            ..Self::default()
        }
    }

    pub(super) fn push(&mut self, output: JobOutput) {
        if output.next < self.next {
            // A late observation from a replaced cursor cannot rewind the tail.
            return;
        }
        if output.from != self.next && (self.next != 0 || output.from != 0) {
            // The bridge cursor moved discontinuously. Keep the newer bytes but
            // never pretend the skipped region was displayed.
            self.lines.clear();
            self.partial.clear();
            self.partial_channel = None;
            self.bytes = 0;
            self.gap = true;
        }
        self.gap |= output.gap;
        self.next = output.next;
        self.settled |= output.settled;
        for chunk in output.chunks {
            self.absorb(chunk);
        }
    }

    fn absorb(&mut self, chunk: OutputChunk) {
        let text = chunk.text;
        if chunk.gap_before && !self.partial.is_empty() {
            self.finish_line(chunk.channel, true);
            self.gap = true;
        }
        if chunk.gap_before {
            self.gap = true;
        }
        if self.partial_channel.is_none() {
            self.partial_channel = chunk.channel;
        }
        let mut rest = text.as_str();
        while let Some(index) = rest.find('\n') {
            let more = index + 1 < rest.len();
            self.partial
                .push_str(rest[..index].trim_end_matches(['\r', '\n']));
            // A newline ending the chunk is a terminator; a newline with more
            // data after it may delimit a real blank line and is preserved.
            let keep_empty = !self.partial.is_empty() || more;
            self.finish_line(self.partial_channel, keep_empty);
            rest = &rest[index + 1..];
        }
        self.partial.push_str(rest);
        if self.partial.len() > JOB_PARTIAL_BYTES {
            let keep = tail_bytes(&self.partial, JOB_PARTIAL_BYTES);
            self.partial = keep;
            self.gap = true;
        }
        self.trim();
    }

    fn finish_line(&mut self, channel: Option<OutputChannel>, keep_empty: bool) {
        let text = std::mem::take(&mut self.partial);
        self.partial_channel = None;
        if text.is_empty() && !keep_empty {
            return;
        }
        self.bytes += text.len();
        let gap_before = self.gap;
        self.gap = false;
        self.lines.push_back(OutputLine {
            text,
            channel,
            gap_before,
        });
        self.trim();
    }

    fn trim(&mut self) {
        while self.lines.len() > JOB_MAX_LINES
            || (self.bytes > JOB_TAIL_BYTES && self.lines.len() > 1)
        {
            if let Some(line) = self.lines.pop_front() {
                self.bytes = self.bytes.saturating_sub(line.text.len());
                if let Some(next) = self.lines.front_mut() {
                    next.gap_before = true;
                } else {
                    self.gap = true;
                }
            } else {
                break;
            }
        }
    }

    pub(super) fn lines(&self) -> impl Iterator<Item = &OutputLine> {
        self.lines.iter()
    }
}

fn tail_bytes(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut start = text.len() - limit;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}
