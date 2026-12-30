//! What `destroy` says about files it moved, lost or left behind, in one place so
//! the wording is easy to change.

use std::path::Path;

use anyhow::Result;

use crate::kept::Moved;
use crate::save_prompt::{SaveMode, UnsavedWork};
use crate::vcs::record::sanitize_single_line;

pub(crate) fn print_unsaved_banner(work: &UnsavedWork) {
    crate::emit!("Workspace has unsaved work that won't survive teardown:");
    for f in &work.changed_paths {
        crate::emit!("    changed:  {}", sanitize_single_line(f));
    }
    for c in &work.commits {
        crate::emit!("    commit:   {}", c.display_line());
    }
    for s in &work.stranded {
        crate::emit!("    stranded: {}", s.display_line());
    }
}

pub(crate) fn print_too_large(work: &UnsavedWork) {
    for f in &work.oversized {
        crate::emit!("    large:    {}", sanitize_single_line(f));
    }
}

pub(crate) fn print_asking_again() {
    crate::emit!("The files changed while the question was open. Asking again.");
}

/// Each file on its own indented line, each line starting with a newline.
pub(crate) fn file_lines(files: &[String]) -> String {
    files
        .iter()
        .map(|f| sanitize_single_line(f))
        .map(|f| format!("\n    {}", if f.is_empty() { "(whitespace path)" } else { &f }))
        .collect()
}

/// How to review a kept workspace, or delete it anyway. `files` is where they are now, and
/// `reference` the path `destroy` takes: a path still answers after the repository has
/// forgotten the workspace, when its id no longer does.
pub(crate) fn kept_footer(files: &Path, reference: &Path) -> String {
    let destroy = format!("workon destroy {} --no-save", shell_word(&reference.display().to_string()));
    format!(
        "Look at the files: cd {}\nDelete the workspace and these files: {}",
        shell_word(&files.display().to_string()),
        crate::mux::current().command(&destroy)
    )
}

/// `text` as one shell word, quoted only when a shell would otherwise split or expand it.
pub(crate) fn shell_word(text: &str) -> String {
    let text = sanitize_single_line(text);
    if text.chars().all(|c| c.is_alphanumeric() || "/._-+,:@=".contains(c)) {
        return text;
    }
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// What is gone for good after deleting without saving. `never_recorded` is `None`
/// where the backend keeps no record of uncommitted files.
pub(crate) fn not_saved_line(project: &Path, never_recorded: Option<&[String]>, had_unsaved: bool) -> Option<String> {
    let project = shell_word(&project.display().to_string());
    match never_recorded {
        Some(files) if !files.is_empty() => {
            let names: Vec<String> = files.iter().map(|f| sanitize_single_line(f)).collect();
            Some(format!(
                "Not saved. These files were never recorded by jj and can't be recovered: {}",
                names.join(", ")
            ))
        }
        Some(_) => had_unsaved.then(|| format!("Not saved. Recover later with: jj -R {project} log")),
        None => had_unsaved.then(|| {
            format!(
                "Not saved. Uncommitted and untracked files can't be recovered. Unbranched commits: \
                 git -C {project} fsck --lost-found"
            )
        }),
    }
}

/// Default-yes answer: empty input (bare Enter, or EOF from a closed
/// session) and any `y`/`yes` mean yes; only an explicit `n`/`no`/other
/// declines.
pub(crate) fn is_affirmative(answer: &str) -> bool {
    let a = answer.trim();
    a.is_empty() || a.eq_ignore_ascii_case("y") || a.eq_ignore_ascii_case("yes")
}

/// Decide whether teardown saves the unsaved work it found. `Save`/`NoSave` are
/// non-interactive; `Prompt` asks on stderr and reads stdin (default yes).
pub(crate) fn should_save(save: &SaveMode, ws_id: &str) -> Result<bool> {
    match save {
        SaveMode::Save => Ok(true),
        SaveMode::NoSave => Ok(false),
        SaveMode::Prompt => {
            // Default yes: the prompt only fires for work that would otherwise
            // be lost, so preserving is almost always what you want. Empty/EOF
            // (you closed the session without answering) counts as yes.
            crate::emit::prompt(format_args!("Save under workon/{}? [Y/n] ", sanitize_single_line(ws_id)))?;
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            Ok(is_affirmative(&answer))
        }
    }
}

pub(crate) fn print_kept_large_files(moved: &Moved) {
    if moved.files.is_empty() {
        return;
    }
    crate::emit!("Kept large files in {}:", sanitize_single_line(&moved.folder.display().to_string()));
    for file in &moved.files {
        crate::emit!("    {} ({})", sanitize_single_line(&file.name), human_size(file.bytes));
    }
}

pub(crate) fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut tenths = bytes.saturating_mul(10) / 1024;
    let mut unit = 0;
    while tenths >= 10_240 && unit + 1 < UNITS.len() {
        tenths /= 1024;
        unit += 1;
    }
    format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_with_a_space_or_quote_is_quoted_for_the_shell() {
        assert_eq!(shell_word("/a/proj-ws_1"), "/a/proj-ws_1");
        assert_eq!(shell_word("/a b/it's"), r"'/a b/it'\''s'");
    }

    #[test]
    fn an_empty_list_of_unrecorded_files_names_none() {
        assert_eq!(not_saved_line(Path::new("/p"), Some(&[]), false), None);
    }

    #[test]
    fn sizes_use_the_largest_unit_that_fits() {
        assert_eq!(human_size(12), "12 B");
        assert_eq!(human_size(1024), "1.0 KiB");
        assert_eq!(human_size(2048 << 40), "2048.0 TiB");
        assert_eq!(human_size(1536), "1.5 KiB");
        assert_eq!(human_size(2 * 1024 * 1024), "2.0 MiB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0 GiB");
    }
}
