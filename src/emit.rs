//! The one writer for teardown.
//!
//! A closed pipe (`workon destroy … | head`, or stderr closed with it) used to
//! panic inside `eprintln` after the workspace was forgotten and before its
//! folder was deleted. Status lines ignore a closed pipe. The save prompt
//! reports a failed write instead, so the workspace is kept rather than removed
//! on an answer nobody saw.
//!
//! Inputs: text this process formats. The owner and our code write it. A closed
//! pipe is the kernel, and it is never a reason to stop a teardown that has
//! already decided to delete.

use std::fmt::Arguments;
use std::io::{self, Write};

/// One status line on stderr. A closed or interrupted pipe is ignored.
pub(crate) fn line(args: Arguments<'_>) {
    let mut err = io::stderr().lock();
    let _ = writeln!(err, "{args}");
}

/// One line on stdout, for `destroy --json`. A closed pipe is ignored.
pub(crate) fn stdout_line(args: Arguments<'_>) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{args}");
}

/// The save prompt, without a newline. A failed write is returned so teardown
/// keeps the workspace.
pub(crate) fn prompt(args: Arguments<'_>) -> io::Result<()> {
    let mut err = io::stderr().lock();
    write!(err, "{args}")?;
    err.flush()
}

#[macro_export]
macro_rules! emit {
    ($($tt:tt)*) => {
        $crate::emit::line(::std::format_args!($($tt)*))
    };
}

#[macro_export]
macro_rules! emit_out {
    ($($tt:tt)*) => {
        $crate::emit::stdout_line(::std::format_args!($($tt)*))
    };
}
