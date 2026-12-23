//! Local find over the retained transcript. Presentation only: matches are
//! derived from committed cells and never stored in the Harness session.
//!
//! Production find is lazy: each cell contributes only its match counts per
//! field (and a content version so unchanged cells are reused across transcript
//! updates). The current occurrence is resolved on demand by scanning only the
//! cells/fields leading to it; no collection of every occurrence is ever built.
use crate::{
    composer::Composer,
    transcript::{
        Anchor, FindMatch, SearchCell, Transcript, count_field, for_each_field_match, nth_field,
    },
};

/// Saved reading position to restore when find closes. Following the tail is
/// kept as such so new output is followed again afterwards; a fixed row is
/// remembered by stable cell anchor instead of a possibly stale row number.
pub struct FindOrigin {
    pub tail: bool,
    pub anchor: Option<Anchor>,
    /// Reading offset inside provisional live rows when the committed
    /// transcript has no cell at the top of the page.
    pub live_anchor: Option<usize>,
}

/// Match counts for one retained, searchable cell. Counts are indexed by
/// [`crate::transcript::FindField::order`]: 0 = prompt/reply/tool name,
/// 1 = tool target, 2 = tool result. Fixed-size, independent of how many
/// occurrences the cell contains.
#[derive(Clone, Debug)]
struct CellMatches {
    id: u64,
    /// Matches in all earlier cells, so global occurrence lookups are bounded
    /// binary searches instead of rescanning every cell on each step.
    prefix: usize,
    /// Searchable content revision of this cell (bumped when a tool result
    /// arrives), used to reuse the counts when the transcript changes.
    version: u64,
    counts: [usize; 3],
    total: usize,
}

impl CellMatches {
    fn count(cell: SearchCell<'_>, id: u64, version: u64, needle: &Needle) -> Self {
        let mut counts = [0usize; 3];
        for &field in cell.fields() {
            counts[field.order() as usize] = count_field(cell, field, needle);
        }
        let total = counts.iter().sum();
        Self {
            id,
            prefix: 0,
            version,
            counts,
            total,
        }
    }
}

pub struct Find {
    pub query: Composer,
    needle: Needle,
    /// Per searchable cell counts, in transcript order. Bounded by the
    /// transcript's cell limit (512), never by the number of occurrences.
    cells: Vec<CellMatches>,
    total: usize,
    pub current: Option<usize>,
    /// The occurrence `current` resolves to; refreshed lazily on query or
    /// transcript changes and on stepping, so rendering never rescans text.
    current_match: Option<FindMatch>,
    /// Ordinal of `current_match` within its cell and that cell's content
    /// version, so an unchanged cell keeps its current occurrence across
    /// transcript updates without rescanning its fields.
    current_ordinal: Option<usize>,
    current_version: Option<u64>,
    pub wrapped: bool,
    /// The next frame should move the viewport to the current match.
    pub scroll_pending: bool,
    /// The match the viewport is currently pinned to, and its find row in the
    /// last layout, so a relayout can follow it without fighting manual scroll.
    pub pinned_match: Option<FindMatch>,
    pub pinned_row: Option<usize>,
    /// Transcript revision the counts were computed from.
    pub revision: u64,
    /// Sanitized query text last matched.
    computed_query: String,
    synced: bool,
    pub origin: FindOrigin,
    /// Test instrumentation: cells whose match counts were recomputed by the
    /// last `refresh` (unchanged cells reuse their cached counts).
    #[cfg(test)]
    last_refresh_scans: usize,
}

impl Find {
    pub fn new(query: &str, origin: FindOrigin, revision: u64) -> Self {
        let mut input = Composer::default();
        let query = crate::display::find_query(query);
        if !query.is_empty() {
            input.paste(&query);
        }
        Self {
            query: input,
            needle: Needle::new(""),
            cells: Vec::new(),
            total: 0,
            current: None,
            current_match: None,
            current_ordinal: None,
            current_version: None,
            wrapped: false,
            scroll_pending: false,
            pinned_match: None,
            pinned_row: None,
            revision,
            computed_query: String::new(),
            synced: false,
            origin,
            #[cfg(test)]
            last_refresh_scans: 0,
        }
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    pub fn current_match(&self) -> Option<FindMatch> {
        self.current_match
    }

    pub fn position(&self) -> Option<(usize, usize)> {
        let index = self.current?;
        Some((index + 1, self.total()))
    }

    #[cfg(test)]
    pub(crate) fn cached_cells(&self) -> usize {
        self.cells.len()
    }

    #[cfg(test)]
    pub(crate) fn last_refresh_scans(&self) -> usize {
        self.last_refresh_scans
    }

    fn locate_cache_cell(&self, id: u64) -> Option<(usize, usize, u64, usize)> {
        let index = self.cells.partition_point(|cell| cell.id < id);
        let cell = self.cells.get(index)?;
        (cell.id == id).then_some((cell.prefix, index, cell.version, cell.total))
    }

    /// Resolves global occurrence `index` to its `FindMatch` by skipping cached
    /// cell/field counts and scanning only the target field's occurrences.
    fn resolve_index(&mut self, transcript: &Transcript, index: usize) -> Option<FindMatch> {
        let mut resolved = None;
        if index < self.total {
            let cell_index = self
                .cells
                .partition_point(|cell_matches| cell_matches.prefix + cell_matches.total <= index);
            if let Some(cell_matches) = self.cells.get(cell_index) {
                let within = index - cell_matches.prefix;
                if let Some((version, cell)) = transcript.search_cell(cell_matches.id) {
                    let mut offset = within;
                    for &field in cell.fields() {
                        let count = cell_matches.counts[field.order() as usize];
                        if offset >= count {
                            offset -= count;
                            continue;
                        }
                        if let Some((start, end)) = nth_field(cell, field, &self.needle, offset) {
                            resolved = Some((
                                FindMatch {
                                    cell: cell_matches.id,
                                    field,
                                    start,
                                    end,
                                },
                                within,
                                version,
                            ));
                        }
                        break;
                    }
                }
            }
        }
        if let Some((m, ordinal, version)) = resolved {
            self.current_match = Some(m);
            self.current_ordinal = Some(ordinal);
            self.current_version = Some(version);
            Some(m)
        } else {
            self.current_match = None;
            self.current_ordinal = None;
            self.current_version = None;
            None
        }
    }

    /// Recomputes match counts when the query or retained transcript changed.
    /// A query edit starts from the first match; an eviction keeps the current
    /// match if its cell survived, otherwise lands on the next surviving match
    /// (or the first) and requests a scroll only when the target changed.
    pub fn refresh(&mut self, transcript: &Transcript) {
        let query = crate::display::find_query(self.query.text());
        let revision = transcript.revision();
        if self.synced && self.computed_query == query && self.revision == revision {
            return;
        }
        #[cfg(test)]
        {
            self.last_refresh_scans = 0;
        }
        let query_changed = !self.synced || self.computed_query != query;
        let old = self.current_match;
        self.computed_query = query.clone();
        self.revision = revision;
        self.synced = true;
        if query_changed {
            self.needle = Needle::new(&query);
            if self.needle.is_empty() {
                self.cells.clear();
                self.total = 0;
            } else {
                self.rebuild_counts(transcript);
            }
            self.wrapped = false;
            self.pinned_match = None;
            self.pinned_row = None;
            if self.total == 0 {
                self.current = None;
                self.current_match = None;
                self.current_ordinal = None;
                self.current_version = None;
                self.scroll_pending = false;
            } else {
                self.current = Some(0);
                self.resolve_index(transcript, 0);
                self.scroll_pending = true;
            }
            return;
        }
        if self.computed_query.is_empty() {
            self.cells.clear();
            self.total = 0;
            self.current = None;
            self.current_match = None;
            self.current_ordinal = None;
            self.current_version = None;
            self.scroll_pending = false;
            self.pinned_match = None;
            self.pinned_row = None;
            self.wrapped = false;
            return;
        }
        self.update_counts(transcript);
        if self.total == 0 {
            self.current = None;
            self.current_match = None;
            self.current_ordinal = None;
            self.current_version = None;
            self.scroll_pending = false;
            self.pinned_match = None;
            self.pinned_row = None;
            self.wrapped = false;
            return;
        }
        match old {
            Some(old) => {
                // Fast path: the current cell's searchable content did not
                // change, so its occurrence and ordinal are still valid.
                let mut index = None;
                let mut kept = false;
                if let Some((prefix, _, version, total)) = self.locate_cache_cell(old.cell)
                    && self.current_version == Some(version)
                    && let Some(ordinal) = self.current_ordinal
                    && ordinal < total
                {
                    index = Some(prefix + ordinal);
                    kept = true;
                }
                // If the cell was rescanned but the exact occurrence still
                // exists, keep it and refresh its ordinal/version from the
                // same scan instead of resolving the field a second time.
                if index.is_none()
                    && let Some((found, ordinal, version)) =
                        self.find_index_of_match(transcript, &old)
                {
                    index = Some(found);
                    kept = true;
                    self.current_ordinal = Some(ordinal);
                    self.current_version = Some(version);
                }
                if let Some(index) = index {
                    self.current = Some(index);
                    if kept {
                        self.current_match = Some(old);
                    } else {
                        self.resolve_index(transcript, index);
                    }
                } else {
                    let after = match_position(&old);
                    let index = self.first_index_from(transcript, after).unwrap_or(0);
                    self.current = Some(index);
                    self.resolve_index(transcript, index);
                    self.pinned_match = None;
                    self.pinned_row = None;
                    self.scroll_pending = true;
                    self.wrapped = false;
                }
            }
            // Matches appeared from new arrivals while none were selected:
            // update the count without pulling the reader's viewport away.
            None => {
                self.current = Some(0);
                self.resolve_index(transcript, 0);
            }
        }
    }

    fn rebuild_counts(&mut self, transcript: &Transcript) {
        self.cells.clear();
        let mut total = 0usize;
        for (id, version, cell) in transcript.search_cells() {
            if cell.fields().is_empty() {
                continue;
            }
            #[cfg(test)]
            {
                self.last_refresh_scans += 1;
            }
            let mut entry = CellMatches::count(cell, id, version, &self.needle);
            entry.prefix = total;
            total += entry.total;
            self.cells.push(entry);
        }
        self.total = total;
    }

    /// Reuses cached cell counts keyed by (id, content version); drops cells
    /// that were evicted and scans only new or changed cells.
    fn update_counts(&mut self, transcript: &Transcript) {
        let old = std::mem::take(&mut self.cells);
        let mut old_index = 0usize;
        let mut cells = Vec::with_capacity(old.len());
        let mut total = 0usize;
        for (id, version, cell) in transcript.search_cells() {
            if cell.fields().is_empty() {
                continue;
            }
            while old_index < old.len() && old[old_index].id < id {
                old_index += 1;
            }
            let mut reused = None;
            if old_index < old.len() && old[old_index].id == id {
                let candidate = &old[old_index];
                old_index += 1;
                if candidate.version == version {
                    reused = Some(candidate.clone());
                }
            }
            let mut entry = match reused {
                Some(entry) => entry,
                None => {
                    #[cfg(test)]
                    {
                        self.last_refresh_scans += 1;
                    }
                    CellMatches::count(cell, id, version, &self.needle)
                }
            };
            entry.prefix = total;
            total += entry.total;
            cells.push(entry);
        }
        self.cells = cells;
        self.total = total;
    }

    /// Exact global index, in-cell ordinal and content version of `m` if that
    /// same occurrence still exists.
    fn find_index_of_match(
        &self,
        transcript: &Transcript,
        m: &FindMatch,
    ) -> Option<(usize, usize, u64)> {
        let (prefix, cache_index, _, _) = self.locate_cache_cell(m.cell)?;
        let (version, cell) = transcript.search_cell(m.cell)?;
        if version != self.cells[cache_index].version {
            return None;
        }
        let mut before_fields = 0usize;
        for &field in cell.fields() {
            let count = self.cells[cache_index].counts[field.order() as usize];
            if field == m.field {
                let mut ordinal = 0usize;
                let mut found = None;
                for_each_field_match(cell, field, &self.needle, &mut |start, end| {
                    if start == m.start && end == m.end {
                        found = Some(before_fields + ordinal);
                        return false;
                    }
                    if start > m.start {
                        return false;
                    }
                    ordinal += 1;
                    true
                });
                return found.map(|within| (prefix + within, within, version));
            }
            before_fields += count;
        }
        None
    }

    /// First global index whose normalized position is at or after `after`.
    fn first_index_from(&self, transcript: &Transcript, after: (u64, u8, usize)) -> Option<usize> {
        let start_index = self
            .cells
            .partition_point(|cell_matches| cell_matches.id < after.0);
        for cell_matches in &self.cells[start_index..] {
            if cell_matches.total == 0 {
                continue;
            }
            if cell_matches.id > after.0 {
                return Some(cell_matches.prefix);
            }
            let (version, cell) = transcript.search_cell(cell_matches.id)?;
            if version != cell_matches.version {
                return None;
            }
            let mut local = 0usize;
            for &field in cell.fields() {
                let count = cell_matches.counts[field.order() as usize];
                if count == 0 {
                    continue;
                }
                let order = field.order();
                if order < after.1 {
                    local += count;
                    continue;
                }
                let mut ordinal = 0usize;
                let mut found = None;
                for_each_field_match(cell, field, &self.needle, &mut |start, _end| {
                    if order > after.1 || start >= after.2 {
                        found = Some(local + ordinal);
                        return false;
                    }
                    ordinal += 1;
                    true
                });
                if found.is_some() {
                    return found.map(|within| cell_matches.prefix + within);
                }
                local += count;
            }
        }
        None
    }

    /// Moves to the next (`forward`) or previous match, wrapping at the ends.
    pub fn step(&mut self, forward: bool, transcript: &Transcript) -> bool {
        if self.total == 0 {
            self.current = None;
            self.current_match = None;
            self.current_ordinal = None;
            self.current_version = None;
            self.wrapped = false;
            self.scroll_pending = false;
            return false;
        }
        let len = self.total;
        let index = match self.current {
            Some(index) if index < len => {
                if forward {
                    if index + 1 >= len {
                        self.wrapped = true;
                        0
                    } else {
                        self.wrapped = false;
                        index + 1
                    }
                } else if index == 0 {
                    self.wrapped = true;
                    len - 1
                } else {
                    self.wrapped = false;
                    index - 1
                }
            }
            _ => {
                self.wrapped = false;
                if forward { 0 } else { len - 1 }
            }
        };
        self.current = Some(index);
        self.scroll_pending = true;
        self.pinned_match = None;
        self.pinned_row = None;
        self.resolve_index(transcript, index);
        true
    }
}

/// A case-insensitive literal needle with a KMP failure table precomputed at
/// construction. Matching is lazy and allocation-light: an ASCII
/// haystack/query uses a direct case-insensitive byte scan, while Unicode
/// folding streams characters through KMP, mapping every lowered character
/// back to the exact original byte span without allocating a lowercased copy
/// of the haystack or a char-to-byte table. Both scans are O(haystack +
/// needle) in the worst case; the failure table and the Unicode span ring are
/// reused across every field/cell scan.
#[derive(Clone, Debug)]
pub struct Needle {
    lower: String,
    lower_chars: Vec<char>,
    ascii: bool,
    /// KMP failure table over `lower_chars`. For an ASCII needle each char is
    /// one byte with the same equality, so the same table serves the byte scan.
    prefix: Vec<usize>,
    /// Reconstruction ring for Unicode scans: slots hold the original byte
    /// span of the last lowered characters, sized once to the needle length.
    ring: std::cell::RefCell<Vec<(usize, usize)>>,
}

impl Needle {
    pub fn new(query: &str) -> Self {
        let lower = query.to_lowercase();
        let lower_chars: Vec<char> = lower.chars().collect();
        let ascii = lower.is_ascii();
        let prefix = kmp_prefix(&lower_chars);
        let ring_len = if lower_chars.len() > 1 {
            lower_chars.len()
        } else {
            0
        };
        Self {
            ascii,
            prefix,
            ring: std::cell::RefCell::new(vec![(0, 0); ring_len]),
            lower,
            lower_chars,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.lower.is_empty()
    }

    /// Number of non-overlapping matches in `text`.
    pub fn count(&self, text: &str) -> usize {
        let mut count = 0usize;
        self.for_each(text, |_, _| {
            count += 1;
            true
        });
        count
    }

    /// The `n`th non-overlapping match (`0`-based), scanning lazily without
    /// materializing earlier occurrences.
    pub fn nth(&self, text: &str, n: usize) -> Option<(usize, usize)> {
        let mut index = 0usize;
        let mut found = None;
        self.for_each(text, |start, end| {
            if index == n {
                found = Some((start, end));
                return false;
            }
            index += 1;
            true
        });
        found
    }

    /// Non-overlapping literal matches in `text`, in order, with byte ranges
    /// into the original `text`. Convenience for tests; production find uses
    /// `for_each`, `count` and `nth`.
    #[cfg(test)]
    pub fn matches(&self, text: &str) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        self.for_each(text, |start, end| {
            out.push((start, end));
            true
        });
        out
    }

    /// Calls `f(start, end)` for each non-overlapping match in order until `f`
    /// returns false.
    pub fn for_each(&self, text: &str, mut f: impl FnMut(usize, usize) -> bool) {
        if self.lower.is_empty() || text.is_empty() {
            return;
        }
        if self.ascii && text.is_ascii() {
            // KMP over case-folded ASCII bytes using the precomputed failure
            // table. Each byte is consumed once; resetting after a match keeps
            // occurrences non-overlapping without rescanning the prefix.
            let haystack = text.as_bytes();
            let needle = self.lower.as_bytes();
            let m = needle.len();
            let mut matched = 0usize;
            for (index, &byte) in haystack.iter().enumerate() {
                let byte = byte.to_ascii_lowercase();
                while matched > 0 && byte != needle[matched] {
                    matched = self.prefix[matched - 1];
                }
                if byte == needle[matched] {
                    matched += 1;
                }
                if matched == m {
                    let end = index + 1;
                    let start = end - m;
                    if !f(start, end) {
                        return;
                    }
                    matched = 0;
                }
            }
            return;
        }
        let m = self.lower_chars.len();
        if m == 1 {
            let target = self.lower_chars[0];
            let mut last_end: Option<usize> = None;
            for (start, ch) in text.char_indices() {
                let end = start + ch.len_utf8();
                if ch.is_ascii() {
                    let lower = ch.to_ascii_lowercase();
                    if lower == target
                        && !last_end.is_some_and(|previous| start < previous)
                        && !f(start, end)
                    {
                        return;
                    }
                } else {
                    for lower in ch.to_lowercase() {
                        if lower == target {
                            if last_end.is_some_and(|previous| start < previous) {
                                continue;
                            }
                            last_end = Some(end);
                            if !f(start, end) {
                                return;
                            }
                        }
                    }
                }
                if ch.is_ascii() && ch.to_ascii_lowercase() == target {
                    last_end = Some(end);
                }
            }
            return;
        }
        // KMP over the lowercased character stream using the failure table
        // precomputed at construction. The fixed ring records the original span
        // of the last `m` lowered characters so a match start maps back to the
        // whole original character(s), including folded expansions.
        let target = &self.lower_chars;
        let prefix = &self.prefix;
        let mut matched = 0usize;
        let mut head = 0usize;
        let mut last_end: Option<usize> = None;
        let mut borrowed = self.ring.try_borrow_mut().ok();
        let mut local_ring = Vec::new();
        let ring: &mut [(usize, usize)] = match borrowed.as_deref_mut() {
            Some(ring) => {
                if ring.len() != m {
                    ring.resize(m, (0, 0));
                }
                ring.as_mut_slice()
            }
            None => {
                // Reentrant scan on the same needle; use a local ring.
                local_ring.resize(m, (0, 0));
                local_ring.as_mut_slice()
            }
        };
        let mut emit = |lower: char, start: usize, end: usize| -> bool {
            ring[head] = (start, end);
            head = (head + 1) % m;
            while matched > 0 && lower != target[matched] {
                matched = prefix[matched - 1];
            }
            if lower == target[matched] {
                matched += 1;
            }
            if matched == m {
                // After at least `m` pushes the ring is full and `head` is the
                // oldest of the last `m` lowered characters.
                let (original_start, _) = ring[head];
                if !last_end.is_some_and(|previous| original_start < previous) {
                    if !f(original_start, end) {
                        return false;
                    }
                    last_end = Some(end);
                }
                matched = 0;
            }
            true
        };
        for (start, ch) in text.char_indices() {
            let end = start + ch.len_utf8();
            if ch.is_ascii() {
                let lower = ch.to_ascii_lowercase();
                if !emit(lower, start, end) {
                    return;
                }
            } else {
                for lower in ch.to_lowercase() {
                    if !emit(lower, start, end) {
                        return;
                    }
                }
            }
        }
    }
}

/// KMP failure table: `table[i]` is the length of the longest proper prefix of
/// `pattern[..=i]` that is also a suffix.
fn kmp_prefix<T: PartialEq>(pattern: &[T]) -> Vec<usize> {
    let mut table = vec![0usize; pattern.len()];
    let mut matched = 0usize;
    for index in 1..pattern.len() {
        while matched > 0 && pattern[index] != pattern[matched] {
            matched = table[matched - 1];
        }
        if pattern[index] == pattern[matched] {
            matched += 1;
        }
        table[index] = matched;
    }
    table
}

/// Inclusive normalized search position inside the transcript: cell id,
/// field order within a cell, and byte offset in that field.
pub fn match_position(m: &FindMatch) -> (u64, u8, usize) {
    (
        m.cell,
        crate::transcript::FindField::order(m.field),
        m.start,
    )
}

#[cfg(test)]
mod tests;
