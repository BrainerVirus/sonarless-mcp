//! STUB: ported by its slice.

/// Prints a usage error (or the help asked for) with the flag it was probably after; returns the exit status.
pub fn usage_error(e: clap::Error) -> i32 {
    let _ = e.print();
    i32::from(e.use_stderr())
}
