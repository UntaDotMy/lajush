//! The three parts of `for ((…; …; …))`.

use std::sync::LazyLock;

use brush_parser::ParserOptions;
use brush_parser::ast;

use super::Mode;
use super::arith::Sum;
use crate::{Shell, extensions};

/// What stands for a part that isn't there.
static NOTHING: LazyLock<ast::UnexpandedArithmeticExpr> =
    LazyLock::new(|| ast::UnexpandedArithmeticExpr {
        value: "1".to_owned(),
    });

/// Returns a part as it counts: as in bash, one that has nothing in it is `1`.
///
/// # Arguments
///
/// * `part` - The part, if there's one.
pub(crate) fn written(
    part: Option<&ast::UnexpandedArithmeticExpr>,
) -> &ast::UnexpandedArithmeticExpr {
    part.filter(|part| !part.value.trim().is_empty())
        .unwrap_or(&NOTHING)
}

/// The parts, each read once.
pub(crate) struct Steps {
    /// What they were read with.
    mode: Mode,
    /// What is before the loop, what is asked before each turn, and what is behind each.
    parts: [Step; 3],
}

/// One of them.
pub(crate) struct Step {
    /// Its text, as `$BASH_COMMAND` has it.
    pub(crate) text: String,
    /// What it does, unless that takes the long way.
    sum: Option<Sum>,
}

impl Steps {
    /// Returns those of a loop, or nothing if the shell's options have changed since they were
    /// read.
    ///
    /// # Arguments
    ///
    /// * `clause` - The loop.
    /// * `shell` - The shell.
    pub(crate) fn of<'a>(
        clause: &'a ast::ArithmeticForClauseCommand,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> Option<&'a Self> {
        let mode = Mode::of(shell);
        let steps = clause.kept.get_or_init(|| {
            let options = shell.parser_options();
            let parts = [&clause.initializer, &clause.condition, &clause.updater];
            Self {
                mode,
                parts: parts.map(|part| Step::of(written(part.as_ref()), &options)),
            }
        });
        steps.filter(|steps| steps.mode == mode)
    }

    /// Returns what is before the loop, what is asked before each turn, and what is behind each.
    pub(crate) const fn parts(&self) -> &[Step; 3] {
        &self.parts
    }
}

impl Step {
    /// Reads one.
    ///
    /// # Arguments
    ///
    /// * `expr` - Its text.
    /// * `options` - How words are read.
    fn of(expr: &ast::UnexpandedArithmeticExpr, options: &ParserOptions) -> Self {
        Self {
            text: std::format!("(({expr}))"),
            sum: Sum::read(&expr.value, options),
        }
    }

    /// Works it out. Returns nothing, with nothing done, if that takes the long way.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    pub(crate) fn work(&self, shell: &mut Shell<impl extensions::ShellExtensions>) -> Option<i64> {
        self.sum.as_ref()?.work(shell)
    }
}
