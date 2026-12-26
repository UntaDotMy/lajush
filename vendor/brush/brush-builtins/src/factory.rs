use std::collections::HashMap;
use std::marker::PhantomData;

#[allow(clippy::wildcard_imports)]
use super::*;

#[allow(unused_imports, reason = "not all builtins are used in all configs")]
use brush_core::builtins::{self, Registration};

/// Identifies well-known sets of builtins.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum BuiltinSet {
    /// Identifies builtins appropriate for POSIX `sh` compatibility.
    ShMode,
    /// Identifies builtins appropriate for a more full-featured `bash`-compatible shell.
    BashMode,
}

/// The lists that [`default_builtins`] takes the built-in commands from, for a
/// [`builtins::Table`].
pub struct Builtins<SE>(PhantomData<SE>);

impl<SE: brush_core::ShellExtensions> Builtins<SE> {
    /// The special builtins of `sh`.
    pub const SPECIAL: &'static builtins::Named<SE> = &[
        #[cfg(feature = "builtin.break")]
        (
            "break",
            Registration::of::<break_::BreakCommand>()
                .special()
                .quickly(quick::leave_loop),
        ),
        #[cfg(feature = "builtin.colon")]
        (
            ":",
            Registration::of::<colon::ColonCommand>()
                .special()
                .quickly(quick::nothing),
        ),
        #[cfg(feature = "builtin.continue")]
        (
            "continue",
            Registration::of::<continue_::ContinueCommand>()
                .special()
                .quickly(quick::leave_loop),
        ),
        #[cfg(feature = "builtin.dot")]
        (".", Registration::of::<dot::DotCommand>().special()),
        #[cfg(feature = "builtin.eval")]
        ("eval", Registration::of::<eval::EvalCommand>().special()),
        #[cfg(feature = "builtin.exec")]
        ("exec", Registration::of::<exec::ExecCommand>().special()),
        #[cfg(feature = "builtin.exit")]
        ("exit", Registration::of::<exit::ExitCommand>().special()),
        #[cfg(feature = "builtin.export")]
        (
            "export",
            Registration::of::<export::ExportCommand>().special(),
        ),
        #[cfg(feature = "builtin.return")]
        (
            "return",
            Registration::of::<return_::ReturnCommand>()
                .special()
                .quickly(quick::return_),
        ),
        #[cfg(feature = "builtin.set")]
        ("set", Registration::of::<set::SetCommand>().special()),
        #[cfg(feature = "builtin.shift")]
        (
            "shift",
            Registration::of::<shift::ShiftCommand>()
                .special()
                .quickly(quick::shift),
        ),
        #[cfg(feature = "builtin.trap")]
        ("trap", Registration::of::<trap::TrapCommand>().special()),
        #[cfg(feature = "builtin.unset")]
        ("unset", Registration::of::<unset::UnsetCommand>().special()),
        #[cfg(feature = "builtin.declare")]
        (
            "readonly",
            Registration::of::<declare::DeclareCommand>().special(),
        ),
        #[cfg(feature = "builtin.times")]
        ("times", Registration::of::<times::TimesCommand>().special()),
    ];

    /// The other builtins of `sh`.
    pub const PLAIN: &'static builtins::Named<SE> = &[
        #[cfg(feature = "builtin.alias")]
        ("alias", Registration::of::<alias::AliasCommand>()),
        #[cfg(feature = "builtin.bg")]
        ("bg", Registration::of::<bg::BgCommand>()),
        #[cfg(feature = "builtin.cd")]
        ("cd", Registration::of::<cd::CdCommand>()),
        #[cfg(feature = "builtin.command")]
        (
            "command",
            Registration::of::<command::CommandCommand>().making_way(command::successor),
        ),
        #[cfg(feature = "builtin.false")]
        (
            "false",
            Registration::of::<false_::FalseCommand>().quickly(quick::nothing),
        ),
        #[cfg(feature = "builtin.fg")]
        ("fg", Registration::of::<fg::FgCommand>()),
        #[cfg(feature = "builtin.getopts")]
        ("getopts", Registration::of::<getopts::GetOptsCommand>()),
        #[cfg(feature = "builtin.hash")]
        ("hash", Registration::of::<hash::HashCommand>()),
        #[cfg(feature = "builtin.help")]
        ("help", Registration::of::<help::HelpCommand>()),
        #[cfg(feature = "builtin.jobs")]
        ("jobs", Registration::of::<jobs::JobsCommand>()),
        #[cfg(all(feature = "builtin.kill", unix))]
        ("kill", Registration::of::<kill::KillCommand>()),
        #[cfg(feature = "builtin.declare")]
        ("local", Registration::of::<declare::DeclareCommand>()),
        #[cfg(feature = "builtin.pwd")]
        ("pwd", Registration::of::<pwd::PwdCommand>()),
        #[cfg(feature = "builtin.read")]
        (
            "read",
            Registration::of::<read::ReadCommand>().quickly(quick::read),
        ),
        #[cfg(feature = "builtin.true")]
        (
            "true",
            Registration::of::<true_::TrueCommand>().quickly(quick::nothing),
        ),
        #[cfg(feature = "builtin.type")]
        ("type", Registration::of::<type_::TypeCommand>()),
        #[cfg(all(feature = "builtin.ulimit", unix))]
        ("ulimit", Registration::of::<ulimit::ULimitCommand>()),
        #[cfg(feature = "builtin.umask")]
        ("umask", Registration::of::<umask::UmaskCommand>()),
        #[cfg(feature = "builtin.unalias")]
        ("unalias", Registration::of::<unalias::UnaliasCommand>()),
        #[cfg(feature = "builtin.wait")]
        ("wait", Registration::of::<wait::WaitCommand>()),
        #[cfg(feature = "builtin.fc")]
        ("fc", Registration::of::<fc::FcCommand>()),
    ];

    /// What bash has besides.
    pub const BASH: &'static builtins::Named<SE> = &[
        #[cfg(feature = "builtin.builtin")]
        ("builtin", Registration::of::<builtin_::BuiltinCommand>()),
        #[cfg(feature = "builtin.declare")]
        ("declare", Registration::of::<declare::DeclareCommand>()),
        #[cfg(feature = "builtin.echo")]
        (
            "echo",
            Registration::of::<echo::EchoCommand>().quickly(quick::echo),
        ),
        #[cfg(feature = "builtin.enable")]
        ("enable", Registration::of::<enable::EnableCommand>()),
        #[cfg(feature = "builtin.let")]
        (
            "let",
            Registration::of::<let_::LetCommand>().quickly(quick::let_),
        ),
        #[cfg(feature = "builtin.mapfile")]
        ("mapfile", Registration::of::<mapfile::MapFileCommand>()),
        #[cfg(feature = "builtin.mapfile")]
        ("readarray", Registration::of::<mapfile::MapFileCommand>()),
        #[cfg(feature = "builtin.printf")]
        (
            "printf",
            Registration::of::<printf::PrintfCommand>().quickly(quick::printf),
        ),
        #[cfg(feature = "builtin.shopt")]
        ("shopt", Registration::of::<shopt::ShoptCommand>()),
        #[cfg(feature = "builtin.dot")]
        ("source", Registration::of::<dot::DotCommand>().special()),
        #[cfg(all(feature = "builtin.suspend", unix))]
        ("suspend", Registration::of::<suspend::SuspendCommand>()),
        #[cfg(feature = "builtin.test")]
        (
            "test",
            Registration::of::<test::TestCommand>().quickly(quick::test),
        ),
        #[cfg(feature = "builtin.test")]
        (
            "[",
            Registration::of::<test::TestCommand>().quickly(quick::test),
        ),
        #[cfg(feature = "builtin.declare")]
        ("typeset", Registration::of::<declare::DeclareCommand>()),
        #[cfg(feature = "builtin.complete")]
        ("complete", Registration::of::<complete::CompleteCommand>()),
        #[cfg(feature = "builtin.compgen")]
        ("compgen", Registration::of::<complete::CompGenCommand>()),
        #[cfg(feature = "builtin.compopt")]
        ("compopt", Registration::of::<complete::CompOptCommand>()),
        #[cfg(feature = "builtin.dirs")]
        ("dirs", Registration::of::<dirs::DirsCommand>()),
        #[cfg(feature = "builtin.popd")]
        ("popd", Registration::of::<popd::PopdCommand>()),
        #[cfg(feature = "builtin.pushd")]
        ("pushd", Registration::of::<pushd::PushdCommand>()),
        #[cfg(feature = "builtin.bind")]
        ("bind", Registration::of::<bind::BindCommand>()),
        #[cfg(feature = "builtin.history")]
        ("history", Registration::of::<history::HistoryCommand>()),
        #[cfg(feature = "builtin.caller")]
        ("caller", Registration::of::<caller::CallerCommand>()),
        ("disown", Registration::of::<unimp::UnimplementedCommand>()),
        ("logout", Registration::of::<unimp::UnimplementedCommand>()),
    ];
}

/// Returns the default set of built-in commands.
///
/// # Arguments
///
/// * `set` - The set of built-ins to return.
pub fn default_builtins<SE: brush_core::ShellExtensions>(
    set: BuiltinSet,
) -> HashMap<String, Registration<SE>> {
    let bash = match set {
        BuiltinSet::ShMode => &[],
        BuiltinSet::BashMode => Builtins::BASH,
    };
    let all = [Builtins::SPECIAL, Builtins::PLAIN, bash];
    let named = all.into_iter().flatten();
    named.map(|&(name, of)| (name.to_owned(), of)).collect()
}
