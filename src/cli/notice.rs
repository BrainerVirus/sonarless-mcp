//! STUB: ported by its slice.
use clap::ArgMatches;

pub struct Notice;

/// Starts the daily release check for a terminal command.
pub fn start(_name: &str, _args: &ArgMatches) -> Notice {
    Notice
}

impl Notice {
    /// Prints the update notice, if there is one, after the command.
    pub fn print(self) {}
}
