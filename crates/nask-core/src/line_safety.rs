// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Line-safety for caller-supplied text rendered into one-line record
//! entries.
//!
//! The History renderer emits one `- ` list item per action and the parser
//! accepts only `- ` items, so a raw line break in any value that lands in
//! a History entry renders an entry the materialized record can no longer
//! parse. [`LineBreakViolation`] is the shared refusal: each seam reports
//! it through its own error enum (`SubtaskError::LineBreak`,
//! `IssueError::LineBreak`, `ArchiveError::LineBreak`), so a bad argument
//! is reported as such before any byte is written.

use thiserror::Error;

/// A caller-supplied value that must stay on a single line; the message
/// names the field (`"close reason"`, `"subtask reason"`, `"label"`, …).
#[derive(Debug, Error, PartialEq, Eq)]
#[error("{0} must be a single line — line breaks are not allowed")]
pub struct LineBreakViolation(String);

/// Refuse a value that carries a line break. `field` names the argument in
/// the message (`"close reason"`, `"subtask reason"`, `"label"`, …).
///
/// # Errors
///
/// [`LineBreakViolation`] when `value` carries LF or CR.
pub(crate) fn validate_single_line(field: &str, value: &str) -> Result<(), LineBreakViolation> {
    if value.contains('\n') || value.contains('\r') {
        return Err(LineBreakViolation(field.to_string()));
    }
    Ok(())
}

/// Render a value that may legitimately carry line breaks as one physical
/// line: LF and CR become the two-character escapes `\n` / `\r`. Used for
/// values read from an existing record rather than supplied by the caller
/// (an old title), where refusing is not an option — the record entry
/// must still stay a single `- ` line.
#[must_use]
pub(crate) fn escape_line_breaks(value: &str) -> String {
    value.replace('\n', "\\n").replace('\r', "\\r")
}
