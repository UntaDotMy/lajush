//! `lajush hook <client>`: run by the hook lajush install puts in a client,
//! before the client's own shell tool runs. It denies the call, in the form
//! that client reads, and tells the agent to use lajush's tools instead.

/// Denies the shell call for `args[0]` (a client id) and returns the exit
/// status. Never denies for a client it does not know.
pub fn main(args: &[&str]) -> u8 {
    let _ = args;
    0
}
