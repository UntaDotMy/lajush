use brush_core::{ExecutionResult, builtins};
use std::io::Write;

use crate::numeric;

/// Return the context of the current subroutine call.
#[derive(winnow_args::Args)]
#[arg(disable_help_short, disable_version_flag, disable_help_subcommand)]
pub(crate) struct CallerCommand {
    /// The number of call frames to go back.
    #[arg(positional, value_name = "EXPR")]
    args: Vec<String>,
}

brush_winnow_args_adapter::impl_parse_args!(
    CallerCommand,
    parse = |invocation| Ok(Self {
        args: numeric::args::<Self>(invocation)?
    })
);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for CallerCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        /// What there's no file for.
        const NO_SOURCE: &str = "NULL";

        // The Nth caller (e.g., 0 = the immediate caller, 1 = its caller) is what runs the Nth of
        // the functions and scripts, and is itself the next of them.
        let mut calls = context.shell.call_stack().calls();
        let is_called = context.shell.call_stack().calls().next().is_some();
        if let Some(letter) = numeric::option(&self.args).filter(|_| is_called) {
            writeln!(context.complaint(), "caller: -{letter}: invalid option")?;
            writeln!(context.stderr(), "caller: usage: caller [expr]")?;
            return builtins::misused(&context);
        }
        let args = match self.args.as_slice() {
            [first, rest @ ..] if first == "--" => rest,
            args => args,
        };
        let given = args.first().map(String::as_str);
        let expr = given.filter(|_| is_called);
        // Signed as in bash: a number too large for i64 is invalid, not just a missing frame.
        let Some(at) = expr.map_or(Some(0), numeric::whole) else {
            let word = expr.unwrap_or_default();
            writeln!(context.complaint(), "caller: {word}: invalid number")?;
            writeln!(context.stderr(), "caller: usage: caller [expr]")?;
            return builtins::misused(&context);
        };
        let Ok(at) = usize::try_from(at) else {
            return Ok(ExecutionResult::general_error());
        };
        let (called, caller) = (calls.nth(at), calls.next());

        // When the expr is provided, we display "LINE FUNCTION_NAME FILENAME".
        // When the expr is omitted, we only display "LINE FILENAME", also where nothing calls.
        let line = match (called, caller) {
            (Some(called), Some(caller)) if given.is_some() => {
                std::format!("{} {} {}", called.line, caller.name, caller.source)
            }
            (Some(called), caller) if given.is_none() => {
                let source = caller.map_or(NO_SOURCE, |caller| caller.source);
                std::format!("{} {source}", called.line)
            }
            _ => return Ok(ExecutionResult::general_error()),
        };
        writeln!(context.stdout(), "{line}")?;

        Ok(ExecutionResult::success())
    }
}
