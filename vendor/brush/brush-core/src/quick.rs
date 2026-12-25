//! The quick way to run commands: those that come to nothing but texts, numbers and plain variables
//! are read once, and then run without anything being waited for or made anew.
//!
//! What isn't as plain as that when its turn comes, such as a variable that is a reference or a
//! number with something wrong in it, is left to the way that knows all of it and says what is
//! wrong. Nothing has been done for such a command by then, so it's as if it had never been here.

mod arith;
mod choice;
mod glob;
mod steps;
mod testing;
mod words;

use std::borrow::Cow;
use std::sync::Arc;

use brush_parser::ast::{self, SourceLocation as _};
use brush_parser::{ParserOptions, SourcePosition};

pub(crate) use arith::push_number;
pub(crate) use choice::Choice;
pub(crate) use steps::{Step, Steps, written};

use self::arith::Sum;
use self::testing::Test;
use self::words::{Fields, Piece, Subscript, Word};
use crate::env::{EnvironmentLookup, EnvironmentScope};
use crate::traps::TrapSignal;
use crate::variables::{ShellValue, ShellValueUnsetType, ShellVariable};
use crate::{
    ExecutionParameters, ExecutionResult, Shell, error, extensions, functions, rawbytes, stack,
};

/// How many commands of a list run before the shell thinks of a pause.
const COMMANDS_BEFORE_PAUSE: u32 = 16;

/// What the quick way needs over and over, kept in the shell between its commands.
#[derive(Default)]
pub(crate) struct Scratch {
    /// The words of a command.
    fields: Fields,
    /// A value that is put together before it's assigned.
    text: String,
    /// How many commands have run.
    turns: u32,
}

/// The options of a shell that say what a command is, apart from its text.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Mode {
    /// Whether there are patterns such as `@(a|b)`.
    has_extended_globs: bool,
    /// Whether the shell is in POSIX mode.
    is_posix: bool,
    /// Whether it's called `sh`.
    is_sh: bool,
}

impl Mode {
    /// Returns that of a shell.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    fn of(shell: &Shell<impl extensions::ShellExtensions>) -> Self {
        Self {
            has_extended_globs: shell.options().extended_globbing,
            is_posix: shell.options().posix_mode,
            is_sh: shell.options().sh_mode,
        }
    }
}

/// What a trap or a message says of a command: its text and where it is.
struct Note {
    /// Its text, as `$BASH_COMMAND` has it.
    text: String,
    /// Where it starts.
    position: Option<Arc<SourcePosition>>,
    /// The line it's said to be on.
    line: Option<usize>,
}

/// What a pipeline is, read once.
struct Plan {
    /// What it was read with.
    mode: Mode,
    /// What is said of it.
    note: Note,
    /// What it does.
    kind: Kind,
}

/// What a pipeline does.
enum Kind {
    /// More than is done here.
    Long,
    /// It's one compound command, with nothing around it.
    Compound,
    /// It calls a builtin or a function with these words.
    Call(Vec<Word>),
    /// A command that has a variable set for it: a builtin's, one of [`OF_TEXT`].
    CallWith(String, Vec<Piece>, Vec<Word>),
    /// It sets variables.
    Set(Vec<Setting>),
    /// It's a call of `local` for these variables.
    Local(Vec<(String, Option<Vec<Piece>>)>),
    /// `((…))`.
    Sum(Sum),
    /// `[[ … ]]`.
    Test(Test),
}

/// A variable that is set.
enum Setting {
    /// `name=…`, or `name+=…`.
    Text(String, Vec<Piece>, bool),
    /// `name=$((…))` where what is in the brackets sets variables, too.
    Sum(String, Sum),
    /// `name[…]=…`, or `name[…]+=…`.
    Element(String, Subscript, Vec<Piece>, bool),
    /// `name+=(…)`, or `name=(…)`.
    Elements(String, Vec<Word>, bool),
}

/// Variables as they were.
#[derive(Default)]
struct Before(Vec<(String, Option<ShellVariable>)>);

impl Before {
    /// Keeps a variable as it is.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `name` - The variable.
    fn note(&mut self, shell: &Shell<impl extensions::ShellExtensions>, name: &str) {
        let var = shell.env().get_own(name).map(|(_, var)| var.clone());
        self.0.push((name.to_owned(), var));
    }

    /// Makes the variables what they were.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    fn restore(self, shell: &mut Shell<impl extensions::ShellExtensions>) {
        for (name, var) in self.0.into_iter().rev() {
            match (shell.env_mut().get_own_mut(&name), var) {
                (Some((_, changed)), Some(var)) => *changed = var,
                (Some(_), None) => {
                    let _ = shell.env_mut().unset(&name);
                }
                (None, _) => (),
            }
        }
    }
}

/// How far a list has come.
#[derive(Default)]
pub(crate) struct Place {
    /// The item that is next, or that is running.
    item: usize,
    /// How many of its pipelines are over.
    link: usize,
    /// What the last of them came to.
    result: ExecutionResult,
    /// Whether the shell has just paused.
    has_paused: bool,
}

impl Place {
    /// Goes on behind the pipeline whose turn it was.
    ///
    /// # Arguments
    ///
    /// * `result` - What it came to.
    pub(crate) const fn go_on(&mut self, result: ExecutionResult) {
        self.link += 1;
        self.result = result;
    }

    /// Returns whether the pipeline whose turn it is is the last of a list.
    ///
    /// # Arguments
    ///
    /// * `list` - The list.
    pub(crate) fn is_at_end_of(&self, list: &ast::CompoundList) -> bool {
        self.item + 1 == list.0.len()
            && list
                .0
                .last()
                .is_some_and(|ast::CompoundListItem(last, _)| self.link == last.additional.len())
    }

    /// Goes on behind the item whose turn it was, which now runs in the background.
    pub(crate) const fn go_on_beside(&mut self) {
        self.link = usize::MAX;
        self.result = ExecutionResult::success();
    }

    /// Goes on after a pause.
    pub(crate) const fn go_on_after_pause(&mut self) {
        self.has_paused = true;
    }
}

/// A call of a function.
pub(crate) struct Call {
    /// The function.
    pub(crate) function: functions::Registration,
    /// The name it's called by.
    pub(crate) name: String,
    /// The words behind that.
    pub(crate) args: Vec<String>,
}

/// Why a list goes no further by itself.
pub(crate) enum Stop<'a> {
    /// All of it has run.
    Done(ExecutionResult),
    /// An error ends it.
    Failed(error::Error),
    /// Something else may run now.
    Pause,
    /// This item is to run in the background.
    Beside(&'a ast::AndOrList),
    /// This pipeline is to run the long way.
    Long(&'a ast::Pipeline, IsCondition),
    /// This command is to run, a compound one that is a pipeline by itself.
    Compound(&'a ast::Command, &'a ast::CompoundCommand, IsCondition),
    /// A function is to run.
    Call(Box<Call>, IsCondition),
    /// A pipeline has run, but what comes of its end takes longer: a trap, or the shell's own end.
    Ended(ExecutionResult, IsCondition),
}

/// The variables that can be set for a builtin here: nothing but their texts matters to it.
const OF_TEXT: [&str; 4] = ["IFS", "LC_ALL", "LANG", "TZ"];

/// Whether a failure of a command is only an answer, and never ends the shell.
pub(crate) type IsCondition = bool;

/// What running a command came to.
enum Ran {
    /// It's over.
    Over(ExecutionResult),
    /// It calls a function.
    Calls(Box<Call>),
    /// An error ends the list.
    Failed(error::Error),
}

impl Ran {
    /// Returns what comes of what a builtin returned.
    ///
    /// # Arguments
    ///
    /// * `outcome` - What it returned.
    /// * `name` - Its name.
    /// * `shell` - The shell.
    /// * `params` - The parameters it ran with.
    /// * `is_fatal` - Whether its errors end the shell.
    fn of(
        outcome: Result<ExecutionResult, error::Error>,
        name: &str,
        shell: &Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
        is_fatal: bool,
    ) -> Self {
        let outcome =
            outcome.or_else(|error| shell.failed_quick_builtin(params, name, error, is_fatal));
        outcome.map_or_else(Self::Failed, Self::Over)
    }
}

/// Runs a list for as long as nothing in it takes the long way.
///
/// # Arguments
///
/// * `list` - The list.
/// * `place` - How far it has come.
/// * `shell` - The shell.
/// * `params` - The list's parameters.
/// * `is_condition` - Whether the list is the condition of another command.
pub(crate) fn advance<'a>(
    list: &'a ast::CompoundList,
    place: &mut Place,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    is_condition: IsCondition,
) -> Stop<'a> {
    let is_condition = is_condition || params.suppress_errexit;
    let is_plain = is_plain(shell, params);
    let mode = Mode::of(shell);
    while let Some(ast::CompoundListItem(ao_list, separator)) = list.0.get(place.item) {
        if place.link == 0 {
            shell.scratch.turns = shell.scratch.turns.wrapping_add(1);
            // One that never waits for anything would otherwise keep its runtime from doing
            // anything else, dropping it included.
            if !std::mem::take(&mut place.has_paused)
                && shell.scratch.turns.is_multiple_of(COMMANDS_BEFORE_PAUSE)
                && stack::is_pause_due()
            {
                return Stop::Pause;
            }
            if matches!(separator, ast::SeparatorOperator::Async) {
                return Stop::Beside(ao_list);
            }
        }

        while let Some(pipeline) = next_of(ao_list, place) {
            // Only the last of them is one whose failure counts.
            let is_condition = is_condition || place.link < ao_list.additional.len();
            let plan = is_plain
                .then(|| pipeline.kept.get_or_init(|| Plan::of(pipeline, shell)))
                .flatten()
                .filter(|plan| plan.mode == mode);
            let Some(plan) = plan else {
                return Stop::Long(pipeline, is_condition);
            };
            if let (Kind::Compound, [command @ ast::Command::Compound(compound, _)]) =
                (&plan.kind, pipeline.seq.as_slice())
            {
                return Stop::Compound(command, compound, is_condition);
            }
            let mut result = match plan.run(shell, params, is_condition) {
                None => return Stop::Long(pipeline, is_condition),
                // The status it's to be turned into is known only once it has run.
                Some(Ran::Calls(_)) if pipeline.bang => return Stop::Long(pipeline, is_condition),
                Some(Ran::Calls(call)) => return Stop::Call(call, is_condition),
                Some(Ran::Failed(error)) => return Stop::Failed(error),
                Some(Ran::Over(result)) => result,
            };
            shell.set_only_pipeline_status(result.exit_code.into());
            if pipeline.bang && !result.is_return_or_exit() {
                result.exit_code = u8::from(result.is_success()).into();
            }
            shell.set_last_exit_status(result.exit_code.into());

            let is_condition = is_condition || pipeline.bang;
            let is_failure = !result.is_success() && !is_condition;
            let counts = is_failure
                && (shell.options().exit_on_nonzero_command_exit
                    || shell.traps().handles(TrapSignal::Err));
            if counts || shell.signals().has_pending() {
                return Stop::Ended(result, is_condition);
            }
            place.go_on(result);
        }

        shell.set_last_exit_status(place.result.exit_code.into());
        if !place.result.is_normal_flow() {
            break;
        }
        place.item += 1;
        place.link = 0;
    }
    Stop::Done(std::mem::take(&mut place.result))
}

/// Returns the pipeline of an item that runs next, if one does.
///
/// # Arguments
///
/// * `ao_list` - The item.
/// * `place` - How far it has come; goes on behind the pipelines that don't run.
fn next_of<'a>(ao_list: &'a ast::AndOrList, place: &mut Place) -> Option<&'a ast::Pipeline> {
    if place.link == 0 {
        return Some(&ao_list.first);
    }
    if !place.result.is_normal_flow() {
        return None;
    }
    while let Some(next) = ao_list.additional.get(place.link - 1) {
        match next {
            ast::AndOr::And(pipeline) if place.result.is_success() => return Some(pipeline),
            ast::AndOr::Or(pipeline) if !place.result.is_success() => return Some(pipeline),
            _ => place.link += 1,
        }
    }
    None
}

/// Whether nothing is asked of a shell that has to be done around each of its commands.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The parameters of its commands.
fn is_plain(shell: &Shell<impl extensions::ShellExtensions>, params: &ExecutionParameters) -> bool {
    let options = shell.options();
    !(options.print_commands_and_arguments
        || options.do_not_execute_commands
        || options.interactive
        || options.enable_job_control
        || options.export_variables_on_modification
        || options.place_all_assignment_args_in_command_env
        || params.is_apart()
        || shell.traps().handles(TrapSignal::Debug))
}

impl Plan {
    /// Reads a pipeline.
    ///
    /// # Arguments
    ///
    /// * `pipeline` - The pipeline.
    /// * `shell` - The shell.
    fn of(pipeline: &ast::Pipeline, shell: &Shell<impl extensions::ShellExtensions>) -> Self {
        let options = shell.parser_options();
        let command = match pipeline.seq.as_slice() {
            [command] if pipeline.timed.is_none() => Some(command),
            _ => None,
        };
        let kind = command.and_then(|command| Kind::of(command, pipeline.bang, &options));
        let note = match (&kind, command) {
            (Some(_), Some(ast::Command::Simple(simple))) => std::format!("{simple:#}"),
            (Some(_), Some(ast::Command::Compound(ast::CompoundCommand::Arithmetic(sum), _))) => {
                std::format!("(({}))", sum.expr)
            }
            (Some(Kind::Test(_)), Some(ast::Command::Compound(test, _))) => {
                std::format!("{test:#}")
            }
            _ => String::new(),
        };
        Self {
            mode: Mode::of(shell),
            note: Note {
                text: note,
                position: command.and_then(|c| c.location().map(|span| span.start)),
                line: command.and_then(ast::Command::line),
            },
            kind: kind.unwrap_or(Kind::Long),
        }
    }

    /// Runs it. Returns nothing, with nothing done, if it takes the long way.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `params` - The parameters of the list it's in.
    /// * `is_condition` - Whether its failure is only an answer.
    fn run(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
        is_condition: IsCondition,
    ) -> Option<Ran> {
        if matches!(self.kind, Kind::Long | Kind::Compound) {
            return None;
        }
        shell.begin_command(&self.note);
        match &self.kind {
            Kind::Long | Kind::Compound => None,
            Kind::Call(words) => {
                let mut fields = std::mem::take(&mut shell.scratch.fields);
                fields.clear();
                let ran = call(words, &mut fields, shell, params, is_condition);
                shell.scratch.fields = fields;
                ran
            }
            Kind::CallWith(name, value, words) => {
                let mut fields = std::mem::take(&mut shell.scratch.fields);
                fields.clear();
                let ran = call_with((name, value), words, &mut fields, shell, params);
                shell.scratch.fields = fields;
                ran
            }
            Kind::Set(settings) => {
                if let [setting] = settings.as_slice() {
                    setting.apply(shell)?;
                } else {
                    let mut before = Before::default();
                    for setting in settings {
                        before.note(shell, setting.name());
                        if setting.apply(shell).is_none() {
                            before.restore(shell);
                            return None;
                        }
                    }
                }
                shell.set_last_argument("");
                Some(Ran::Over(ExecutionResult::success()))
            }
            Kind::Local(variables) => {
                let mut fields = std::mem::take(&mut shell.scratch.fields);
                fields.clear();
                let made = make_local(variables, &mut fields, shell);
                shell.scratch.fields = fields;
                made.map(|()| Ran::Over(ExecutionResult::success()))
            }
            Kind::Sum(sum) => {
                let is_zero = sum.work(shell)? == 0;
                Some(Ran::Over(ExecutionResult::new(is_zero.into())))
            }
            Kind::Test(test) => {
                let holds = test.holds(shell)?;
                Some(Ran::Over(ExecutionResult::new((!holds).into())))
            }
        }
    }
}

impl Kind {
    /// Reads a command. Returns nothing for one that always takes the long way.
    ///
    /// # Arguments
    ///
    /// * `command` - The command.
    /// * `is_negated` - Whether a `!` is before it.
    /// * `options` - How words are read.
    fn of(command: &ast::Command, is_negated: bool, options: &ParserOptions) -> Option<Self> {
        match command {
            ast::Command::Simple(simple) => Self::of_simple(simple, options),
            ast::Command::Compound(ast::CompoundCommand::Arithmetic(sum), None) => {
                Sum::read(&sum.expr.value, options).map(Self::Sum)
            }
            ast::Command::Compound(ast::CompoundCommand::ExtendedTest(test), None) => {
                Test::read(&test.expr, options).map(Self::Test)
            }
            ast::Command::Compound(ast::CompoundCommand::Coprocess(_), _) => None,
            ast::Command::Compound(_, None) if !is_negated => Some(Self::Compound),
            _ => None,
        }
    }

    /// Reads a simple command. Returns nothing for one that always takes the long way.
    ///
    /// # Arguments
    ///
    /// * `command` - The command.
    /// * `options` - How words are read.
    fn of_simple(command: &ast::SimpleCommand, options: &ParserOptions) -> Option<Self> {
        let prefix = command.prefix.iter().flat_map(|prefix| &prefix.0);
        let suffix = command.suffix.iter().flat_map(|suffix| &suffix.0);
        let Some(name) = &command.word_or_name else {
            let settings = prefix
                .map(|item| match item {
                    ast::CommandPrefixOrSuffixItem::AssignmentWord(assignment, _) => {
                        Setting::of(assignment, options)
                    }
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            return (command.suffix.is_none() && !settings.is_empty())
                .then_some(Self::Set(settings));
        };
        let variable = match prefix.collect::<Vec<_>>().as_slice() {
            [] => None,
            [ast::CommandPrefixOrSuffixItem::AssignmentWord(assignment, _)] => {
                match Setting::of(assignment, options)? {
                    Setting::Text(name, pieces, false) if OF_TEXT.contains(&&*name) => {
                        Some((name, pieces))
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        if name.value == "local" && variable.is_none() {
            return suffix
                .map(|item| local_variable(item, options))
                .collect::<Option<Vec<_>>>()
                .filter(|variables| !variables.is_empty())
                .map(Self::Local);
        }
        let mut words = vec![words::read(&name.value, options)?];
        for item in suffix {
            let word = match item {
                ast::CommandPrefixOrSuffixItem::Word(word) => word,
                // Only the shell's own commands for variables take it as an assignment, and none
                // of those is quick.
                ast::CommandPrefixOrSuffixItem::AssignmentWord(_, word) => word,
                ast::CommandPrefixOrSuffixItem::IoRedirect(_) => return None,
            };
            words.push(words::read(&word.value, options)?);
        }
        Some(match variable {
            Some((name, pieces)) => Self::CallWith(name, pieces, words),
            None => Self::Call(words),
        })
    }
}

/// Reads what `local` is to do for one of its words. Returns nothing if there is more to it than a
/// new variable.
///
/// # Arguments
///
/// * `item` - The word.
/// * `options` - How words are read.
fn local_variable(
    item: &ast::CommandPrefixOrSuffixItem,
    options: &ParserOptions,
) -> Option<(String, Option<Vec<Piece>>)> {
    match item {
        ast::CommandPrefixOrSuffixItem::Word(word) => {
            let name = &word.value;
            crate::env::valid_variable_name(name).then(|| (name.clone(), None))
        }
        ast::CommandPrefixOrSuffixItem::AssignmentWord(assignment, _) => {
            match Setting::of(assignment, options)? {
                Setting::Text(name, pieces, false) => Some((name, Some(pieces))),
                _ => None,
            }
        }
        ast::CommandPrefixOrSuffixItem::IoRedirect(_) => None,
    }
}

/// Calls what the words of a command name. Returns nothing, with nothing done, if that takes the
/// long way.
///
/// # Arguments
///
/// * `words` - The words.
/// * `fields` - Gets what they come to.
/// * `shell` - The shell.
/// * `params` - The parameters of the list that the command is in.
/// * `is_condition` - Whether its failure is only an answer.
fn call(
    words: &[Word],
    fields: &mut Fields,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    is_condition: IsCondition,
) -> Option<Ran> {
    for word in words {
        word.expand(fields, shell)?;
    }
    let name = fields.all().first()?;
    let builtin = shell.builtins().get(name).filter(|b| b.is_enabled());
    let is_special = shell.options().posix_mode && builtin.is_some_and(|b| b.is_special());
    if !is_special && let Some(function) = shell.funcs().get(name) {
        let function = function.clone();
        return Some(Ran::Calls(Box::new(Call {
            function,
            name: name.clone(),
            args: fields.take_arguments(),
        })));
    }
    let run = builtin?.quick()?;
    let is_fatal = is_special && !is_condition;
    let ran = run(shell, params, fields.all())?;
    if let Some(last) = fields.all().last() {
        shell.set_last_argument(last);
    }
    Some(Ran::of(ran, name, shell, params, is_fatal))
}

/// Runs a builtin with a variable set for it.
///
/// # Arguments
///
/// * `variable` - The variable, one of [`OF_TEXT`], and what it is set to.
/// * `words` - The words of the command.
/// * `fields` - Gets what they stand for.
/// * `shell` - The shell.
/// * `params` - The parameters of the command.
fn call_with(
    variable: (&str, &[Piece]),
    words: &[Word],
    fields: &mut Fields,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Option<Ran> {
    for word in words {
        word.expand(fields, shell)?;
    }
    let name = fields.all().first()?;
    let builtin = shell.builtins().get(name).filter(|b| b.is_enabled())?;
    let run = builtin.quick()?;
    if builtin.is_special() || shell.funcs().get(name).is_some() {
        return None;
    }
    let (variable, pieces) = variable;
    let mut text = String::new();
    words::append_all(pieces, &mut text, shell)?;
    if !shell.env().is_plain_or_new(variable) {
        return None;
    }

    let value = ShellVariable::new(text).exported();
    let env = shell.env_mut();
    env.push_scope(EnvironmentScope::Command);
    let is_set = env.add(variable, value, EnvironmentScope::Command).is_ok();
    let ran = is_set.then(|| run(shell, params, fields.all()));
    let is_gone = shell.env_mut().pop_scope(EnvironmentScope::Command);
    let ran = ran??;
    is_gone.ok()?;
    if let Some(last) = fields.all().last() {
        shell.set_last_argument(last);
    }
    Some(Ran::of(ran, name, shell, params, false))
}

/// Makes variables of the function that is running, as `local` does. Returns nothing, with nothing
/// done, if there is more to it.
///
/// # Arguments
///
/// * `variables` - Their names and values.
/// * `fields` - Gets the values.
/// * `shell` - The shell.
fn make_local(
    variables: &[(String, Option<Vec<Piece>>)],
    fields: &mut Fields,
    shell: &mut Shell<impl extensions::ShellExtensions>,
) -> Option<()> {
    const NAME: &str = "local";

    let is_own = shell.builtins().get(NAME).is_some_and(|b| b.is_enabled())
        && shell.funcs().get(NAME).is_none()
        && shell.in_function()
        && !shell.options().local_vars_inherit_value_and_attrs;
    if !is_own {
        return None;
    }
    for (name, value) in variables {
        // One that hides another may get some of what that is, and one that's there keeps it.
        let own = EnvironmentLookup::OnlyInCurrent(EnvironmentScope::Local);
        let is_there = shell.env().get_using_policy(name, own).is_some();
        let hides_more = |(_, var): (_, &ShellVariable)| !var.is_only_a_text() || var.is_exported();
        if is_there || shell.env().get_own(name).is_some_and(hides_more) {
            return None;
        }
        let field = fields.begin();
        if let Some(pieces) = value {
            words::append_all(pieces, field, shell)?;
        }
    }
    for ((name, value), text) in variables.iter().zip(fields.all()) {
        let value = if value.is_some() {
            ShellValue::String(text.clone())
        } else {
            ShellValue::Unset(ShellValueUnsetType::Untyped)
        };
        let var = ShellVariable::new(value);
        // There is a scope for them, so nothing can be wrong.
        let _ = shell
            .env_mut()
            .add(name.as_str(), var, EnvironmentScope::Local);
    }
    let last = variables.last().zip(fields.all().last());
    if let Some(((name, value), text)) = last {
        let mut word = std::mem::take(&mut shell.scratch.text);
        word.clear();
        word.push_str(name);
        if value.is_some() {
            word.push('=');
            rawbytes::append(&mut word, text);
        }
        shell.set_last_argument(&word);
        shell.scratch.text = word;
    }
    Some(())
}

impl Setting {
    /// Reads an assignment. Returns nothing for one that always takes the long way.
    ///
    /// # Arguments
    ///
    /// * `assignment` - The assignment.
    /// * `options` - How words are read.
    fn of(assignment: &ast::Assignment, options: &ParserOptions) -> Option<Self> {
        let is_name = |name: &str| crate::env::valid_variable_name(name);
        Some(match (&assignment.name, &assignment.value) {
            (ast::AssignmentName::VariableName(name), ast::AssignmentValue::Scalar(word)) => {
                if !is_name(name) {
                    return None;
                }
                let inner = word.value.strip_prefix("$((");
                let sum = inner.and_then(|inner| inner.strip_suffix("))"));
                match words::read_text(&word.value, options) {
                    Some(pieces) => Self::Text(name.clone(), pieces, assignment.append),
                    None if !assignment.append => {
                        let sum = Sum::read(sum?, options)?;
                        Self::Sum(name.clone(), sum)
                    }
                    None => return None,
                }
            }
            (
                ast::AssignmentName::ArrayElementName(name, index),
                ast::AssignmentValue::Scalar(word),
            ) if is_name(name) => {
                let index = Subscript::read(index, options)?;
                let pieces = words::read_text(&word.value, options)?;
                Self::Element(name.clone(), index, pieces, assignment.append)
            }
            (ast::AssignmentName::VariableName(name), ast::AssignmentValue::Array(elements))
                if is_name(name) =>
            {
                let words = elements
                    .iter()
                    .map(|element| match &element.key {
                        None => words::read(&element.value.value, options),
                        Some(_) => None,
                    })
                    .collect::<Option<Vec<_>>>()?;
                Self::Elements(name.clone(), words, assignment.append)
            }
            _ => return None,
        })
    }

    /// Returns the variable's name.
    fn name(&self) -> &str {
        match self {
            Self::Text(name, ..)
            | Self::Sum(name, _)
            | Self::Element(name, ..)
            | Self::Elements(name, ..) => name,
        }
    }

    /// Sets the variable. Returns nothing, with nothing done, if there is more to it.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    fn apply(&self, shell: &mut Shell<impl extensions::ShellExtensions>) -> Option<()> {
        match self {
            Self::Text(name, pieces, is_added) => {
                let mut text = std::mem::take(&mut shell.scratch.text);
                text.clear();
                let is_set = words::append_all(pieces, &mut text, shell).and_then(|()| {
                    let value = shell.env_mut().plain_or_new(name)?;
                    if *is_added {
                        rawbytes::append(value, &text);
                    } else {
                        std::mem::swap(value, &mut text);
                    }
                    Some(())
                });
                shell.scratch.text = text;
                is_set
            }
            Self::Sum(name, sum) => {
                // It has to be known before anything is done.
                if !shell.env().is_plain_or_new(name) {
                    return None;
                }
                let number = sum.work(shell)?;
                let value = shell.env_mut().plain_or_new(name)?;
                value.clear();
                arith::push_number(value, number);
                Some(())
            }
            Self::Element(name, index, pieces, is_added) => {
                let mut text = String::new();
                words::append_all(pieces, &mut text, shell)?;
                let value = words::element_mut(
                    shell,
                    name,
                    |shell| index.place(shell),
                    |shell| index.key(shell).map(Cow::into_owned),
                )?;
                if *is_added {
                    rawbytes::append(value, &text);
                } else {
                    *value = text;
                }
                Some(())
            }
            Self::Elements(name, words, is_added) => {
                let mut fields = std::mem::take(&mut shell.scratch.fields);
                fields.clear();
                let is_expanded = words
                    .iter()
                    .try_for_each(|word| word.expand(&mut fields, shell));
                let is_set = is_expanded.and_then(|()| {
                    let elements = shell.env_mut().plain_elements(name)?;
                    if !is_added {
                        elements.clear();
                    }
                    let next = elements.last().map_or(Some(0), |(last, _)| {
                        last.checked_add(1)
                            .filter(|next| next.checked_add(words.len() as u64).is_some())
                    })?;
                    elements.extend((next..).zip(fields.all().iter().cloned()));
                    Some(())
                });
                shell.scratch.fields = fields;
                is_set
            }
        }
    }
}

impl<SE: extensions::ShellExtensions> Shell<SE> {
    /// Tells the shell of a command that it's about to run.
    ///
    /// # Arguments
    ///
    /// * `note` - What is said of it.
    fn begin_command(&mut self, note: &Note) {
        use extensions::TaskSpawner as _;

        self.task_spawner().command_begins();
        self.follow_variables();
        self.set_current_position(note.position.clone(), note.line);
        self.note_command_text(&note.text);
    }
}
