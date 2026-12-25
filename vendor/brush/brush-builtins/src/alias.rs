use itertools::Itertools;
use std::io::Write;

use brush_core::parser::ast::{AssignmentName, AssignmentValue};
use brush_core::{CommandArg, ExecutionResult, builtins};

use crate::write_alias_definition;

/// Manage aliases within the shell.
#[derive(winnow_args::Args)]
#[arg(
    usage = "alias [-p] [name[=value] ... ]",
    disable_help_short,
    disable_version_flag,
    disable_help_subcommand
)]
pub(crate) struct AliasCommand {
    /// Print all defined aliases in a reusable format.
    #[arg(short = 'p')]
    print: bool,

    // The aliases to display or update. Skipped by winnow-args, and filled in by
    // `impl_parse_args!`.
    #[arg(skip)]
    aliases: Vec<CommandArg>,
}

brush_winnow_args_adapter::impl_parse_args!(AliasCommand, declarations = aliases);

/// Returns what `alias` is given as a word. As in bash, only the name is left of a list.
///
/// # Arguments
///
/// * `arg` - The argument.
fn word(arg: &CommandArg) -> String {
    match arg {
        CommandArg::Assignment(assignment)
            if matches!(assignment.value, AssignmentValue::Array(_)) =>
        {
            match &assignment.name {
                AssignmentName::VariableName(name) => name.clone(),
                AssignmentName::ArrayElementName(name, index) => format!("{name}[{index}]"),
            }
        }
        arg => arg.to_string(),
    }
}

/// Returns whether an alias can have a name: one without anything that ends or quotes a word, or
/// that is expanded in one, and without a slash.
///
/// # Arguments
///
/// * `name` - The name.
fn is_name(name: &str) -> bool {
    let is_wrong = |c| "()<>;&| \t\n'\"\\$`/".contains(c);
    !name.contains(is_wrong)
}

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for AliasCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<brush_core::ExecutionResult, Self::Error> {
        let mut exit_code = ExecutionResult::success();

        // In POSIX mode, bash leaves out the `alias` prefix unless -p is given.
        let reusable = self.print || !context.shell.options().posix_mode;

        if self.print || self.aliases.is_empty() {
            // Aliases are stored unordered; bash lists them sorted by name.
            for (name, value) in context.shell.aliases().iter().sorted() {
                write_alias_definition(context.stdout(), name, value, false, reusable)?;
            }
        }
        for alias in self.aliases.iter().map(word) {
            if let Some((name, unexpanded_value)) = alias.split_once('=')
                && !name.is_empty()
            {
                if !is_name(name) {
                    writeln!(
                        context.complaint(),
                        "{}: `{name}': invalid alias name",
                        context.command_name
                    )?;
                    exit_code = ExecutionResult::general_error();
                    continue;
                }
                context
                    .shell
                    .aliases_mut()
                    .insert(name.to_owned(), unexpanded_value.to_owned());
            } else if let Some(value) = context.shell.aliases().get(&alias) {
                write_alias_definition(context.stdout(), &alias, value, false, reusable)?;
            } else {
                writeln!(
                    context.complaint(),
                    "{}: {alias}: not found",
                    context.command_name
                )?;
                exit_code = ExecutionResult::general_error();
            }
        }

        Ok(exit_code)
    }
}
