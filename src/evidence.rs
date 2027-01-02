use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::Mutation;
use crate::blacklist::MutationChecksum;

/// Evidence for one mutation.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct MutationEvidence {
    /// Source path relative to the supplied root.
    pub source: PathBuf,
    /// One-based line at the start of the mutation.
    pub line: usize,
    /// Stable mutant ID for this evidence.
    pub stable_id: StableMutantId,
    /// Blacklist checksum for this evidence.
    pub blacklist_checksum: MutationChecksum,
    /// Unified diff of the changed lines.
    pub diff: String,
}

/// A stable mutant ID in 32-character lower-case ASCII hexadecimal form.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct StableMutantId(String);

impl StableMutantId {
    /// Parse exactly 32 lower-case ASCII hexadecimal characters.
    pub fn parse(value: &str) -> Option<Self> {
        valid_hex(value).then(|| Self(value.to_owned()))
    }

    pub(crate) fn into_string(self) -> String {
        self.0
    }

    /// Return the ID as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub(crate) fn valid_hex(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn encode_md5_hex(digest: md5::Digest) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut buffer = [0u8; 32];
    for (index, &byte) in digest.0.iter().enumerate() {
        buffer[index * 2] = HEX[(byte >> 4) as usize];
        buffer[index * 2 + 1] = HEX[(byte & 0x0f) as usize];
    }
    String::from_utf8(buffer.to_vec()).expect("hex digits must be valid ASCII")
}

pub(crate) fn portable_path_str(path: &Path) -> String {
    portable_path(path)
}

pub(crate) struct EvidencePlanInput<'a> {
    pub(crate) source_rel: &'a Path,
    pub(crate) source_name: &'a str,
    pub(crate) mutator: &'a str,
    pub(crate) mutation: &'a Mutation,
    pub(crate) text: &'a str,
    pub(crate) source_lines: SourceLines<'a>,
}

pub(crate) fn plan_candidate_evidence<F>(
    input: &EvidencePlanInput<'_>,
    seen_base_ids: &mut std::collections::HashSet<[u8; 16]>,
    mut keep_candidate: F,
) -> Option<MutationEvidence>
where
    F: FnMut(usize, &MutationChecksum) -> bool,
{
    let (range, replacement) = input.mutation.identity();
    if let Some((first, last)) = window_bounds(input.text, input.source_lines, &range) {
        let (segment, window_end) = window_segment(
            input.source_lines.lines,
            input.source_lines.starts,
            &range,
            replacement,
            first,
            last,
        );
        let before_window = &input.source_lines.lines[first..=window_end];
        if let Some(evidence) = plan_from_window(
            input,
            before_window,
            &segment,
            first,
            &range,
            seen_base_ids,
            &mut keep_candidate,
        ) {
            return evidence;
        }
    }
    plan_from_full_text(input, &range, seen_base_ids, &mut keep_candidate)
}

fn plan_from_window<F>(
    input: &EvidencePlanInput<'_>,
    before_window: &[&str],
    segment: &str,
    first: usize,
    range: &Range<usize>,
    seen_base_ids: &mut std::collections::HashSet<[u8; 16]>,
    keep_candidate: &mut F,
) -> Option<Option<MutationEvidence>>
where
    F: FnMut(usize, &MutationChecksum) -> bool,
{
    let after_window: Vec<&str> = segment.split_inclusive('\n').collect();
    let changes = window_changes(before_window, &after_window, first)?;
    Some(finish_planned_evidence(
        input,
        &changes,
        range,
        seen_base_ids,
        keep_candidate,
    ))
}

fn plan_from_full_text<F>(
    input: &EvidencePlanInput<'_>,
    range: &Range<usize>,
    seen_base_ids: &mut std::collections::HashSet<[u8; 16]>,
    keep_candidate: &mut F,
) -> Option<MutationEvidence>
where
    F: FnMut(usize, &MutationChecksum) -> bool,
{
    let source_lines = input.source_lines.lines;
    let mutant = input.mutation.apply(input.text);
    let after_lines: Vec<&str> = match &mutant {
        Some(m) => m.split_inclusive('\n').collect(),
        None => Vec::new(),
    };
    let changes = if mutant.is_some() {
        let prefix = shared_prefix(source_lines, &after_lines);
        let suffix = shared_suffix(&source_lines[prefix..], &after_lines[prefix..]);
        ChangedLines {
            before: &source_lines[prefix..source_lines.len() - suffix],
            after: &after_lines[prefix..after_lines.len() - suffix],
            first_line: mutation_line(input.text, input.mutation),
        }
    } else {
        ChangedLines {
            before: &[],
            after: &[],
            first_line: 1,
        }
    };
    finish_planned_evidence(input, &changes, range, seen_base_ids, keep_candidate)
}

fn finish_planned_evidence<F>(
    input: &EvidencePlanInput<'_>,
    changes: &ChangedLines<'_>,
    range: &Range<usize>,
    seen_base_ids: &mut std::collections::HashSet<[u8; 16]>,
    keep_candidate: &mut F,
) -> Option<MutationEvidence>
where
    F: FnMut(usize, &MutationChecksum) -> bool,
{
    let base_digest = stable_mutant_id_digest(input.source_name, input.mutator, changes, None);
    let repeated = !seen_base_ids.insert(base_digest.0);
    let location = repeated.then_some(range);
    let checksum = blacklist_checksum(changes, location);
    if !keep_candidate(changes.first_line, &checksum) {
        return None;
    }
    let stable_digest = match location {
        Some(loc) => stable_mutant_id_digest(input.source_name, input.mutator, changes, Some(loc)),
        None => base_digest,
    };
    Some(MutationEvidence {
        source: input.source_rel.to_path_buf(),
        line: changes.first_line,
        stable_id: StableMutantId(encode_md5_hex(stable_digest)),
        blacklist_checksum: checksum,
        diff: unified_diff(input.source_name, changes),
    })
}

/// Build evidence for a mutation in `text`.
///
/// `source` must have `root` as a lexical path prefix. The returned source is
/// relative to that root. Paths are not canonicalized. To match the planner,
/// use its source root and source paths. CRLF line endings retain the carriage
/// return in the hashes. An unterminated last line is supported.
///
/// For each source and mutator, maintain a set of base IDs in mutation order.
/// Compute base evidence with `repeated` set to `false` first. Pass `true` only
/// for a subsequent mutation with the same base ID. The planner checks custom
/// mutations and skips no-ops before evidence. It inserts base IDs before the
/// source, changed-line, and blacklist filters.
///
/// The result contains the relative source, one-based mutation start line,
/// stable mutant ID, blacklist checksum, and unified diff. An invalid byte
/// range or a source outside the root returns an error.
pub fn mutation_evidence(
    root: &Path,
    source: &Path,
    mutator: &str,
    mutation: &Mutation,
    text: &str,
    repeated: bool,
) -> Result<MutationEvidence, String> {
    let (range, _) = mutation.identity();
    if text.get(range.clone()).is_none() {
        return Err("mutation range is invalid for source text".to_owned());
    }
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let starts = line_starts(&lines);
    mutation_evidence_internal(
        root,
        source,
        mutator,
        mutation,
        text,
        SourceLines {
            lines: &lines,
            starts: &starts,
        },
        repeated.then_some(&range),
    )
}

/// Returns the byte offset of the start of each line.
pub(crate) fn line_starts(lines: &[&str]) -> Vec<usize> {
    let mut starts = Vec::with_capacity(lines.len());
    let mut offset = 0;
    for line in lines {
        starts.push(offset);
        offset += line.len();
    }
    starts
}

/// Source lines with the byte offset of the start of each line.
///
/// Invariant: `starts` must come from `line_starts(lines)` for the same
/// text. `windowed_evidence` relies on `starts[0] == 0` and on each start
/// matching its line in `lines`.
#[derive(Clone, Copy)]
pub(crate) struct SourceLines<'a> {
    pub(crate) lines: &'a [&'a str],
    pub(crate) starts: &'a [usize],
}

pub(crate) fn mutation_evidence_internal(
    source_root: &Path,
    source: &Path,
    mutator: &str,
    mutation: &Mutation,
    text: &str,
    source_lines: SourceLines<'_>,
    location: Option<&Range<usize>>,
) -> Result<MutationEvidence, String> {
    let source = source
        .strip_prefix(source_root)
        .map(Path::to_path_buf)
        .map_err(|_| {
            format!(
                "path is outside the stable source root: {}",
                source.display()
            )
        })?;
    let source_name = portable_path(&source);
    if let Some(evidence) = windowed_evidence(
        &source,
        &source_name,
        mutator,
        mutation,
        text,
        source_lines,
        location,
    ) {
        return Ok(evidence);
    }
    let source_lines = source_lines.lines;
    let mutant = mutation.apply(text);
    let after_lines: Vec<&str> = match &mutant {
        Some(m) => m.split_inclusive('\n').collect(),
        None => Vec::new(),
    };
    let changes = if mutant.is_some() {
        let prefix = shared_prefix(source_lines, &after_lines);
        let suffix = shared_suffix(&source_lines[prefix..], &after_lines[prefix..]);
        let before = &source_lines[prefix..source_lines.len() - suffix];
        let after = &after_lines[prefix..after_lines.len() - suffix];
        ChangedLines {
            before,
            after,
            first_line: mutation_line(text, mutation),
        }
    } else {
        ChangedLines {
            before: &[],
            after: &[],
            first_line: 1,
        }
    };
    let stable_id = stable_mutant_id(&source_name, mutator, &changes, location);
    let blacklist_checksum = blacklist_checksum(&changes, location);
    let diff = unified_diff(&source_name, &changes);
    Ok(MutationEvidence {
        source,
        line: changes.first_line,
        stable_id,
        blacklist_checksum,
        diff,
    })
}

/// Builds evidence from only the lines that touch the mutation range.
///
/// The caller falls back to the full-text computation when the shared
/// prefix or suffix reaches a window edge, so both paths return the same
/// changed lines. Returns `None` for ranges that the window cannot cover.
fn windowed_evidence(
    source: &Path,
    source_name: &str,
    mutator: &str,
    mutation: &Mutation,
    text: &str,
    lines: SourceLines<'_>,
    location: Option<&Range<usize>>,
) -> Option<MutationEvidence> {
    let (range, replacement) = mutation.identity();
    let (first, last) = window_bounds(text, lines, &range)?;
    let (segment, window_end) =
        window_segment(lines.lines, lines.starts, &range, replacement, first, last);
    let before_window = &lines.lines[first..=window_end];
    let after_window: Vec<&str> = segment.split_inclusive('\n').collect();
    let changes = window_changes(before_window, &after_window, first)?;
    Some(build_evidence(
        source,
        source_name,
        mutator,
        &changes,
        location,
    ))
}

fn build_evidence(
    source: &Path,
    source_name: &str,
    mutator: &str,
    changes: &ChangedLines<'_>,
    location: Option<&Range<usize>>,
) -> MutationEvidence {
    MutationEvidence {
        source: source.to_path_buf(),
        line: changes.first_line,
        stable_id: stable_mutant_id(source_name, mutator, changes, location),
        blacklist_checksum: blacklist_checksum(changes, location),
        diff: unified_diff(source_name, changes),
    }
}

/// Returns the first and last line indices that touch `range`.
///
/// Returns `None` when the line index does not match the lines or when the
/// range cannot be covered by a window.
fn window_bounds(
    text: &str,
    lines: SourceLines<'_>,
    range: &Range<usize>,
) -> Option<(usize, usize)> {
    if lines.lines.is_empty() || lines.starts.len() != lines.lines.len() {
        return None;
    }
    text.get(range.clone())?;
    if range.start == text.len() && text.ends_with('\n') {
        return None;
    }
    let line_of = |byte: usize| lines.starts.partition_point(|start| *start <= byte) - 1;
    let first = line_of(range.start);
    let last = if range.end == range.start {
        first
    } else {
        line_of(range.end - 1)
    };
    Some((first, last))
}

/// Builds the mutated text for lines `first` through `last`.
///
/// When the segment does not end with a newline, the next source line is
/// appended so a merge with that line stays inside the window. Returns the
/// segment and the last line index in the window.
fn window_segment(
    lines: &[&str],
    starts: &[usize],
    range: &Range<usize>,
    replacement: &str,
    first: usize,
    last: usize,
) -> (String, usize) {
    let head = &lines[first][..range.start - starts[first]];
    let tail = &lines[last][range.end - starts[last]..];
    let mut segment = String::with_capacity(head.len() + replacement.len() + tail.len());
    segment.push_str(head);
    segment.push_str(replacement);
    segment.push_str(tail);
    let mut window_end = last;
    if !segment.ends_with('\n') && window_end + 1 < lines.len() {
        segment.push_str(lines[window_end + 1]);
        window_end += 1;
    }
    (segment, window_end)
}

/// Computes the changed lines inside a window.
///
/// Returns `None` when the shared prefix or suffix reaches a window edge,
/// because the changed lines may extend past the window.
fn window_changes<'a>(
    before_window: &'a [&'a str],
    after_window: &'a [&'a str],
    first: usize,
) -> Option<ChangedLines<'a>> {
    let prefix = shared_prefix(before_window, after_window);
    let suffix = shared_suffix(&before_window[prefix..], &after_window[prefix..]);
    if prefix + suffix == before_window.len().min(after_window.len()) {
        return None;
    }
    Some(ChangedLines {
        before: &before_window[prefix..before_window.len() - suffix],
        after: &after_window[prefix..after_window.len() - suffix],
        first_line: first + 1,
    })
}

struct ChangedLines<'a> {
    before: &'a [&'a str],
    after: &'a [&'a str],
    first_line: usize,
}

fn shared_prefix(before: &[&str], after: &[&str]) -> usize {
    before
        .iter()
        .zip(after)
        .take_while(|(before, after)| before == after)
        .count()
}

fn shared_suffix(before: &[&str], after: &[&str]) -> usize {
    before
        .iter()
        .rev()
        .zip(after.iter().rev())
        .take_while(|(before, after)| before == after)
        .count()
}

fn mutation_line(source: &str, mutation: &Mutation) -> usize {
    let (range, _) = mutation.identity();
    source.get(..range.start).map_or(1, |prefix| {
        prefix.bytes().filter(|byte| *byte == b'\n').count() + 1
    })
}

fn stable_mutant_id(
    source: &str,
    mutator: &str,
    changes: &ChangedLines<'_>,
    location: Option<&Range<usize>>,
) -> StableMutantId {
    StableMutantId(encode_md5_hex(stable_mutant_id_digest(
        source, mutator, changes, location,
    )))
}

fn stable_mutant_id_digest(
    source: &str,
    mutator: &str,
    changes: &ChangedLines<'_>,
    location: Option<&Range<usize>>,
) -> md5::Digest {
    let mut context = md5::Context::new();
    context.consume(source.as_bytes());
    context.consume(b"\0");
    context.consume(mutator.as_bytes());
    context.consume(b"\0");
    consume_source_lines(&mut context, changes.before);
    context.consume(b"\0");
    consume_source_lines(&mut context, changes.after);
    consume_location(&mut context, location);
    context.finalize()
}

fn blacklist_checksum(
    changes: &ChangedLines<'_>,
    location: Option<&Range<usize>>,
) -> MutationChecksum {
    let mut context = md5::Context::new();
    consume_checksum_lines(&mut context, b"-", changes.before);
    consume_checksum_lines(&mut context, b"+", changes.after);
    consume_location(&mut context, location);
    MutationChecksum::from_digest(context.finalize())
}

fn consume_source_lines(context: &mut md5::Context, lines: &[&str]) {
    for line in lines {
        context.consume(line.trim_end_matches('\n').as_bytes());
        context.consume(b"\n");
    }
}

fn consume_checksum_lines(context: &mut md5::Context, marker: &[u8], lines: &[&str]) {
    for line in lines {
        context.consume(marker);
        context.consume(line.trim_end_matches('\n').as_bytes());
        context.consume(b"\n");
    }
}

fn consume_location(context: &mut md5::Context, location: Option<&Range<usize>>) {
    let Some(location) = location else {
        return;
    };
    let mut start_buf = [0u8; 20];
    let mut end_buf = [0u8; 20];
    context.consume(b"\0");
    context.consume(format_usize(location.start, &mut start_buf));
    context.consume(b":");
    context.consume(format_usize(location.end, &mut end_buf));
}

fn format_usize(mut value: usize, buffer: &mut [u8; 20]) -> &[u8] {
    let mut cursor = buffer.len();
    loop {
        cursor -= 1;
        buffer[cursor] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            return &buffer[cursor..];
        }
    }
}

fn unified_diff(source: &str, changes: &ChangedLines<'_>) -> String {
    use std::fmt::Write;

    let mut diff = String::new();
    diff.push_str("--- ");
    diff.push_str(source);
    diff.push_str("\n+++ ");
    diff.push_str(source);
    diff.push_str("\n@@ -");
    let _ = writeln!(
        diff,
        "{},{} +{},{} @@",
        changes.first_line,
        changes.before.len(),
        changes.first_line,
        changes.after.len()
    );
    append_diff_lines(&mut diff, '-', changes.before);
    append_diff_lines(&mut diff, '+', changes.after);
    diff
}

fn append_diff_lines(diff: &mut String, marker: char, lines: &[&str]) {
    for line in lines {
        diff.push(marker);
        diff.push_str(line);
        if !line.ends_with('\n') {
            diff.push('\n');
        }
    }
}

fn portable_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::Mutation;

    use super::{
        MutationEvidence, SourceLines, StableMutantId, consume_location, line_starts,
        mutation_evidence_internal, mutation_line,
    };

    fn evidence_for_text(
        source_root: &Path,
        source: &Path,
        mutator: &str,
        mutation: &Mutation,
        text: &str,
    ) -> Result<MutationEvidence, String> {
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let starts = line_starts(&lines);
        mutation_evidence_internal(
            source_root,
            source,
            mutator,
            mutation,
            text,
            SourceLines {
                lines: &lines,
                starts: &starts,
            },
            None,
        )
    }

    #[test]
    fn window_bounds_use_byte_offsets_and_exclude_the_end() {
        let text = "é\r\nb\nc";
        let lines = ["é\r\n", "b\n", "c"];
        let starts = line_starts(&lines);
        assert_eq!(starts, [0, 4, 6]);
        let index = SourceLines {
            lines: &lines,
            starts: &starts,
        };
        for (range, expected) in [
            (0..1, None),
            (1..2, None),
            (0..4, Some((0, 0))),
            (4..4, Some((1, 1))),
            (4..6, Some((1, 1))),
            (3..5, Some((0, 1))),
            (6..7, Some((2, 2))),
            (7..7, Some((2, 2))),
            (7..8, None),
        ] {
            assert_eq!(super::window_bounds(text, index, &range), expected);
        }
        let short = SourceLines {
            starts: &starts[..2],
            ..index
        };
        assert_eq!(super::window_bounds(text, short, &(0..2)), None);
        assert_eq!(
            super::window_bounds(
                "é\r\nb\n",
                SourceLines {
                    lines: &lines[..2],
                    starts: &starts[..2],
                },
                &(6..6)
            ),
            None
        );
    }

    #[test]
    fn window_segment_includes_the_next_line_only_when_joined() {
        let lines = ["a\n", "bc\n", "end"];
        let starts = line_starts(&lines);
        for (range, replacement, first, expected, last) in [
            (1..2, "", 0, "abc\n", 1),
            (4..5, "!", 1, "bc!end", 2),
            (2..3, "x", 1, "xc\n", 1),
            (5..6, "", 2, "nd", 2),
        ] {
            let segment = super::window_segment(&lines, &starts, &range, replacement, first, first);
            assert_eq!(segment, (expected.to_owned(), last));
        }
    }

    #[test]
    fn window_changes_reject_ambiguous_insertions_and_deletions() {
        let short = ["a\n", "b\n"];
        let long = ["a\n", "x\n", "b\n"];
        assert!(super::window_changes(&short, &long, 0).is_none());
        assert!(super::window_changes(&long, &short, 0).is_none());
        let other = ["a\n", "y\n", "b\n"];
        let changes = super::window_changes(&long, &other, 3).expect("one changed line");
        assert_eq!(changes.before, ["x\n"]);
        assert_eq!(changes.after, ["y\n"]);
        assert_eq!(changes.first_line, 4);
    }

    #[test]
    fn evidence_matches_full_text_for_all_small_edit_ranges() {
        let root = Path::new("src");
        let path = Path::new("src/lib.rs");
        for text in ["", "a\na\n", "é\r\nβ\nz", "x\n\ny\n"] {
            let lines: Vec<_> = text.split_inclusive('\n').collect();
            // Omit the index to force the full-text fallback for the reference result.
            let full = SourceLines {
                lines: &lines,
                starts: &[],
            };
            for start in 0..=text.len() {
                for end in start..=text.len() {
                    if text.get(start..end).is_none() {
                        continue;
                    }
                    for replacement in ["", "x", "\n", "a\nb", "é\r\n"] {
                        let range = start..end;
                        let edit = Mutation::new(range.clone(), replacement);
                        let expected = mutation_evidence_internal(
                            root,
                            path,
                            "edit",
                            &edit,
                            text,
                            full,
                            Some(&range),
                        )
                        .unwrap();
                        let actual =
                            super::mutation_evidence(root, path, "edit", &edit, text, true);
                        assert_eq!(
                            actual.unwrap(),
                            expected,
                            "{text:?} {range:?} {replacement:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn evidence_uses_the_mutago_stable_id_rule() {
        let source = "pub fn unchecked() -> bool { true }\n";
        let mutation = Mutation::new(29..33, "false");
        let evidence = evidence_for_text(
            Path::new("workspace"),
            Path::new("workspace/checked/src/lib.rs"),
            "conditional/bool-literal",
            &mutation,
            source,
        )
        .expect("source must be inside the workspace layout");

        assert_eq!(
            evidence.stable_id.as_str(),
            "7e44f5b6649ca4de087acb260e75a287"
        );
        assert_eq!(
            evidence.diff,
            "--- checked/src/lib.rs\n+++ checked/src/lib.rs\n@@ -1,1 +1,1 @@\n-pub fn unchecked() -> bool { true }\n+pub fn unchecked() -> bool { false }\n"
        );
        assert_eq!(
            evidence.blacklist_checksum.as_str(),
            format!(
                "{:x}",
                md5::compute(
                    "-pub fn unchecked() -> bool { true }\n+pub fn unchecked() -> bool { false }\n"
                )
            )
        );
    }

    #[test]
    fn evidence_keeps_shared_prefix_and_suffix_out_of_the_diff() {
        let source = "fn first() {}\npub fn unchecked() -> bool { true }\nfn last() {}\n";
        let start = source.find("true").expect("fixture must contain true");
        let mutation = Mutation::new(start..start + 4, "false");
        let evidence = evidence_for_text(
            Path::new("workspace"),
            Path::new("workspace/checked/src/lib.rs"),
            "conditional/bool-literal",
            &mutation,
            source,
        )
        .expect("source must be inside the workspace layout");

        assert_eq!(evidence.line, 2);
        assert_eq!(
            evidence.diff,
            "--- checked/src/lib.rs\n+++ checked/src/lib.rs\n@@ -2,1 +2,1 @@\n-pub fn unchecked() -> bool { true }\n+pub fn unchecked() -> bool { false }\n"
        );
        assert_eq!(
            evidence.blacklist_checksum.as_str(),
            format!(
                "{:x}",
                md5::compute(
                    "-pub fn unchecked() -> bool { true }\n+pub fn unchecked() -> bool { false }\n"
                )
            )
        );
    }

    #[test]
    fn evidence_keeps_the_mutation_start_line_when_equal_lines_shift_the_diff() {
        let source = "fn duplicated() {\n    counter();\n    counter();\n}\n";
        let first_start = source
            .find("    counter();")
            .expect("first statement must exist");
        let first_end = first_start + "    counter();\n".len();
        let second_start = source[first_end..]
            .find("    counter();")
            .expect("second statement must exist")
            + first_end;
        let second_end = second_start + "    counter();\n".len();
        let first_mutation = Mutation::new(first_start..first_end, "");
        let second_mutation = Mutation::new(second_start..second_end, "");
        let second_range = second_mutation.identity().0;
        let lines: Vec<&str> = source.split_inclusive('\n').collect();
        let starts = line_starts(&lines);
        let first = mutation_evidence_internal(
            Path::new("workspace"),
            Path::new("workspace/checked/src/lib.rs"),
            "statement/remove",
            &first_mutation,
            source,
            SourceLines {
                lines: &lines,
                starts: &starts,
            },
            None,
        )
        .expect("first mutation evidence must be generated");
        let second = mutation_evidence_internal(
            Path::new("workspace"),
            Path::new("workspace/checked/src/lib.rs"),
            "statement/remove",
            &second_mutation,
            source,
            SourceLines {
                lines: &lines,
                starts: &starts,
            },
            Some(&second_range),
        )
        .expect("second mutation evidence must be generated");

        assert_eq!(first.line, 2);
        assert_eq!(second.line, 3);
        assert_ne!(first.stable_id.as_str(), second.stable_id.as_str());
        assert_ne!(
            first.blacklist_checksum.as_str(),
            second.blacklist_checksum.as_str()
        );
    }

    #[test]
    fn evidence_helpers_preserve_invalid_line_defaults_and_location_identity() {
        let source = "fn checked() {}\n";
        let invalid = Mutation::new(source.len() + 1..source.len() + 1, "");
        assert_eq!(mutation_line(source, &invalid), 1);

        let mut context = md5::Context::new();
        context.consume(b"diff");
        consume_location(&mut context, Some(&(0..1)));
        assert_eq!(context.finalize(), md5::compute(b"diff\x000:1"));

        let mut context = md5::Context::new();
        context.consume(b"diff");
        consume_location(&mut context, Some(&(4..12)));
        assert_eq!(context.finalize(), md5::compute(b"diff\x004:12"));
    }

    #[test]
    fn plan_candidate_evidence_rehashes_colliding_base_ids_and_supports_filtering_and_fallback() {
        use super::{EvidencePlanInput, plan_candidate_evidence};
        use std::collections::HashSet;

        let source = "fn checked() {\n    step();\n    step();\n}\n";
        let first_start = source.find("step();").expect("first statement");
        let second_start = source[first_start + 1..]
            .find("step();")
            .map(|offset| first_start + 1 + offset)
            .expect("second statement");
        let lines: Vec<&str> = source.split_inclusive('\n').collect();
        let starts = line_starts(&lines);
        let source_lines = SourceLines {
            lines: &lines,
            starts: &starts,
        };
        let mut seen = HashSet::new();

        let first = plan_candidate_evidence(
            &EvidencePlanInput {
                source_rel: Path::new("src/lib.rs"),
                source_name: "src/lib.rs",
                mutator: "statement/remove",
                mutation: &Mutation::new(first_start..first_start + "step();".len(), ""),
                text: source,
                source_lines,
            },
            &mut seen,
            |line, _| line == 2,
        )
        .expect("first plan must emit evidence");
        let second = plan_candidate_evidence(
            &EvidencePlanInput {
                source_rel: Path::new("src/lib.rs"),
                source_name: "src/lib.rs",
                mutator: "statement/remove",
                mutation: &Mutation::new(second_start..second_start + "step();".len(), ""),
                text: source,
                source_lines,
            },
            &mut seen,
            |line, _| line == 3,
        )
        .expect("second plan must emit evidence");
        let filtered_out = plan_candidate_evidence(
            &EvidencePlanInput {
                source_rel: Path::new("src/lib.rs"),
                source_name: "src/lib.rs",
                mutator: "statement/remove",
                mutation: &Mutation::new(first_start..first_start + "step();".len(), ""),
                text: source,
                source_lines,
            },
            &mut seen,
            |_, _| false,
        );
        let invalid_fallback = plan_candidate_evidence(
            &EvidencePlanInput {
                source_rel: Path::new("src/lib.rs"),
                source_name: "src/lib.rs",
                mutator: "statement/remove",
                mutation: &Mutation::new(source.len() + 1..source.len() + 1, ""),
                text: source,
                source_lines,
            },
            &mut seen,
            |line, _| line == 1,
        )
        .expect("invalid range must fall back to full text");
        let newline_fallback = plan_candidate_evidence(
            &EvidencePlanInput {
                source_rel: Path::new("src/lib.rs"),
                source_name: "src/lib.rs",
                mutator: "statement/remove",
                mutation: &Mutation::new(first_start..first_start + "step();\n".len(), ""),
                text: source,
                source_lines,
            },
            &mut seen,
            |_, _| true,
        )
        .expect("newline deletion must produce evidence via full text fallback");

        assert!(filtered_out.is_none());
        assert_eq!(first.line, 2);
        assert_eq!(second.line, 3);
        assert_ne!(first.stable_id, second.stable_id);
        assert_ne!(first.blacklist_checksum, second.blacklist_checksum);
        assert_eq!(invalid_fallback.line, 1);
        assert!(newline_fallback.diff.contains("-    step();"));
    }

    #[test]
    fn stable_mutant_id_requires_lower_case_md5_hexadecimal() {
        assert!(StableMutantId::parse(&"a".repeat(32)).is_some());
        assert!(StableMutantId::parse(&"f".repeat(32)).is_some());
        assert!(StableMutantId::parse("0123456789abcdef0123456789abcdef").is_some());
        assert!(StableMutantId::parse(&"a".repeat(31)).is_none());
        assert!(StableMutantId::parse(&"a".repeat(33)).is_none());
        assert!(StableMutantId::parse(&"g".repeat(32)).is_none());
        assert!(StableMutantId::parse(&"A".repeat(32)).is_none());
    }
}
