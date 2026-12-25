//! `jobs`, `wait`, `disown`, `logout` and `suspend`, as bash's. See `docs/file-tools.md`.

use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
use brush_core::commands::{CommandArg, ExecutionContext};
use brush_core::env::{split_element, valid_reference_target};
use brush_core::jobs::{InheritedWork, Job, JobManager, JobState, Seen};
use brush_core::places;
use brush_core::sys::signal::Signal;
use brush_core::traps::TrapSignal;
use brush_core::variables::ShellValueLiteral;
use brush_core::{ExecutionControlFlow, ExecutionResult};
use brush_parser::ast;

use crate::background::{self, Look, Shape, Work};
use crate::engine::{Extensions, Shell};

/// The status of `wait` for a job that is not there.
const NO_JOB: u8 = 127;
/// The signals that bash has nothing to say of where they end a job without job control.
const QUIET: [i32; 3] = [2, 13, 15];
const INT: i32 = 2;
/// The signal that `kill` sends unless told otherwise.
const TERM: i32 = 15;
/// How often `wait -n` looks at programs under job control.
const LOOK: std::time::Duration = std::time::Duration::from_millis(10);
const USAGE: u8 = 2;
/// The signal that has a stopped process go on.
const CONT: i32 = 18;

/// A job of the shell's list that is not yet waited for.
pub(crate) struct Row {
    /// Its place in [`JobManager::jobs`]; no such place if it is the parent's.
    place: usize,
    /// Its place in [`JobManager::inherited`], if it is the parent's.
    parent_s: Option<usize>,
    id: usize,
    /// Its command line.
    text: Arc<str>,
    kind: Kind,
    /// Whether the shell knows that it is over: see [`Work::is_known`].
    is_over: bool,
    /// The signal that stopped it, under job control: without it a shell does not hear of that.
    stopped_by: Option<i32>,
    /// When the shell told how it ended, if it did, or `wait` in a script. Job specs still find it until the shell waits for a process or starts a substitution, has another job, or `jobs` runs again.
    told: Option<Instant>,
    /// Whether it can have no mark any more: see [`remove`].
    is_unmarked: bool,
}

/// What becomes of a job on the list once `wait`, `fg` or the end of a program has taken its status.
#[derive(Clone, Copy)]
enum Then {
    /// It goes, and the shell picks its current and previous job anew.
    Goes,
    /// It goes with all others that are waited for, so the marks stay as they are.
    GoesWithAll,
    /// Job specs still find it for a while: see [`Row::told`].
    Stays,
}

enum Kind {
    Work(Arc<Work>),
    /// Programs under job control.
    Programs,
    /// Such programs of the shell that this one is a subshell of: their process group, or else the first of them.
    Theirs {
        id: i64,
        is_group: bool,
    },
    /// Such programs, now over.
    Over(Arc<Result<ExecutionResult, brush_core::Error>>),
}

impl Row {
    fn is_stopped(&self) -> bool {
        self.stopped_by.is_some()
    }

    /// Whether `jobs` shows it: one that was over when it was looked for only with job control. @param control: whether there is job control.
    fn is_listed(&self, control: bool) -> bool {
        control || !matches!(self.kind, Kind::Over(_))
    }

    /// Whether it was over before another began. @param later: the other.
    fn is_before(&self, later: &Self) -> bool {
        matches!((&self.kind, &later.kind), (Kind::Work(work), Kind::Work(later)) if work.is_before(later))
    }
}

/// So many jobs that are done with may stay between others on the list: taking each off would take longer.
const MANY_GONE: usize = 32;

/// Notes that a job is off the shell's list. @param jobs: the list. @param place: the job's place.
fn take_off(jobs: &mut JobManager, place: usize) {
    if let Some(job) = jobs.jobs.get_mut(place) {
        job.state = JobState::Done;
        job.told = None;
        job.result = None;
        jobs.seen.gone += 1;
    }
}

/// Takes a job off the shell's list. If it was the current or the previous one, the shell picks those anew, and none that it knows to be over. @param shell: the shell. @param place: the job's place.
fn remove(shell: &mut Shell, place: usize) {
    take_off(shell.jobs_mut(), place);
    let Some(later) = shell.jobs_mut().jobs.get_mut(place + 1..) else { return };
    // @param job: a job.
    let is_there = |job: &&mut Job| job.told.is_some() || !matches!(job.state, JobState::Done);
    if later.iter_mut().filter(is_there).take(2).count() < 2 {
        unmark(shell);
    }
}

/// Has no job that the shell knows to be over be the current or the previous one any more. @param shell: the shell.
fn unmark(shell: &mut Shell) {
    let signals = Arc::clone(shell.signals());
    for job in &mut shell.jobs_mut().jobs {
        job.is_unmarked |= job.info().and_then(background::work_of).is_some_and(|work| work.is_known(&signals));
    }
}

/// Takes jobs that are done with off the end of the shell's list, so that a later job can have their numbers. @param jobs: the list.
fn trim(jobs: &mut JobManager) {
    while let Some(job) = jobs.jobs.last_mut() {
        match background::look(job) {
            Look::Gone => {}
            Look::Work(work) if work.is_disowned() => {}
            _ => return,
        }
        jobs.jobs.pop();
        jobs.seen.jobs = jobs.seen.jobs.min(jobs.jobs.len());
    }
}

/// What [`clean`] does about a job.
enum News {
    /// Tells that it was stopped.
    Stopped,
    /// Takes it off the list: that it is over was told before.
    Known,
    /// Takes it off the list, and may tell how it ended: its ID, its status and the signal that ended it.
    Ended(i64, u8, Option<i32>),
}

/// Takes off the list what bash's shell has heard of by now: the jobs that were over when it last waited for a process. How they went stays known for their IDs. In a script from a file or from standard input, those that no signal ended stay until `jobs` or `wait` has told of them; in a command or process substitution, the one that `$!` names does.
/// @param shell: the shell. @returns a line for each that `jobs` has not told of, as `jobs` shows it.
pub(crate) fn clean(shell: &mut Shell) -> String {
    let all = news(shell);
    if all.is_empty() {
        trim(shell.jobs_mut());
        return String::new();
    }
    // @param news: what there is to do about a job. @returns whether a line says it.
    let is_line = |news: &News| match news {
        News::Stopped => true,
        News::Known => false,
        News::Ended(_, _, signal) => has_line(shell, *signal),
    };
    let mut marked = Vec::new();
    if all.iter().any(|(_, news)| is_line(news)) {
        marked = all_rows(shell);
    }
    let marks = current(&marked);
    let mut lines = String::new();
    for (place, news) in all {
        let (id, text) = (shell.jobs().jobs[place].id, Arc::clone(&shell.jobs().jobs[place].command_line));
        let mark = marked.iter().position(|row| row.place == place).map_or(' ', |at| mark(marks, at));
        match news {
            News::Stopped => lines.push_str(&format!("\n{}\n", line(id, mark, "", "Stopped", &text))),
            News::Known => remove(shell, place),
            News::Ended(process, status, signal) => {
                remove(shell, place);
                shell.task_spawner().remember(process, status);
                if has_line(shell, signal) {
                    lines.push_str(&line(id, mark, "", &ending(status, signal), &text));
                    lines.push('\n');
                }
            }
        }
    }
    trim(shell.jobs_mut());
    lines
}

/// Goes through what is off the list once that is most of it. @param jobs: the list.
fn shrink(jobs: &mut JobManager) {
    if jobs.seen.gone <= MANY_GONE || jobs.seen.gone <= jobs.jobs.len() / 2 {
        return;
    }
    jobs.jobs.retain(|job| job.told.is_some() || !matches!(job.state, JobState::Done) || job.result.is_some());
    jobs.seen = Seen { told: 0..jobs.jobs.len(), ..Seen::default() };
}

/// The jobs of which a shell has something new to say or to forget, by their places. What it has seen before is looked at again only where that can have changed: a script may have thousands of jobs, and ask for each.
/// @param shell: the shell.
fn news(shell: &mut Shell) -> Vec<(usize, News)> {
    shrink(shell.jobs_mut());
    let (tells_all, is_substitution) = (tells_all(shell), shell.jobs().is_substitution());
    let (control, signals) = (shell.options().enable_job_control, Arc::clone(shell.signals()));
    let (last_wait, ended) = (signals.last_wait(), background::ended());
    let waited = last_wait.map(|wait| wait.at);
    let tells_none = !control && !tells_all && !is_substitution;
    let count = shell.jobs().jobs.len();
    let seen = std::mem::take(&mut shell.jobs_mut().seen);
    let has_waited = control || seen.waited != waited || seen.jobs > count;
    let is_same = seen.jobs <= count && (!has_waited || tells_none && seen.ended == Some(ended));
    let first = if is_same { seen.jobs } else { 0 };
    let told = if has_waited { seen.told.start.min(first)..seen.told.end.min(first) } else { 0..0 };
    let mut is_quiet = !is_same || seen.ended == Some(ended);
    let mut is_settled = true;
    let mut all = Vec::new();
    let mut still_told = if has_waited { None } else { Some(seen.told.clone()).filter(|told| !told.is_empty()) };
    for place in told.chain(first..count) {
        let is_last = is_last(shell, place);
        let job = &mut shell.jobs_mut().jobs[place];
        if job.told.is_none() {
            let has_signal = job.info().and_then(background::known).is_none_or(|work| work.has_signal());
            let is_gone = matches!(job.state, JobState::Done) && job.result.is_none();
            if is_gone || tells_none && !has_signal {
                continue;
            }
            is_quiet = false;
        }
        let look = background::look(job);
        match &look {
            Look::Gone => continue,
            Look::Work(work) if work.is_disowned() => continue,
            Look::Work(work) if control && !work.is_over() && work.stopped_by().is_some() => {
                if work.stop_is_news() && tells_all {
                    all.push((place, News::Stopped));
                }
                continue;
            }
            Look::Programs if matches!(job.state, JobState::Stopped(_)) => continue,
            _ => {}
        }
        if let Some(told) = job.told {
            if last_wait.is_some_and(|wait| wait.at > told) {
                all.push((place, News::Known));
            } else {
                still_told = Some(still_told.map_or(place, |told| told.start.min(place))..place + 1);
            }
            continue;
        }
        let (id, (status, signal)) = match &look {
            Look::Work(work) if work.is_old(&signals) => (work.id_now(), work.outcome()),
            Look::Over(result) => (job.process_group_id().map_or(0, i64::from), outcome(result)),
            _ => continue,
        };
        let stays = if is_substitution { is_last } else { signal.is_none() && !tells_all };
        is_settled &= !(stays && is_substitution);
        if !stays {
            all.push((place, News::Ended(id, status, signal)));
        }
    }
    let ended = is_quiet.then_some(ended);
    shell.jobs_mut().seen = Seen { jobs: if is_settled { count } else { 0 }, waited, ended, told: still_told.unwrap_or_default(), ..seen };
    all
}

/// Takes jobs off the list of which has been told that they are over. @param shell: the shell. @param is_meant: whether to take one off, by when that was.
fn remove_told(shell: &mut Shell, is_meant: impl Fn(Instant) -> bool) {
    let count = shell.jobs().jobs.len();
    let told = std::mem::take(&mut shell.jobs_mut().seen.told);
    let mut still_told = None;
    for place in told.start..told.end.min(count) {
        let Some(told) = shell.jobs().jobs[place].told else { continue };
        if is_meant(told) {
            remove(shell, place);
        } else {
            still_told = Some(still_told.map_or(place, |told: std::ops::Range<usize>| told.start)..place + 1);
        }
    }
    shell.jobs_mut().seen.told = still_told.unwrap_or_default();
    trim(shell.jobs_mut());
}

/// Takes the jobs off the list that `jobs` has told are over. @param shell: the shell.
fn forget_told(shell: &mut Shell) {
    remove_told(shell, |_| true);
}

/// The status of a job, and the signal that ended it, if one did. @param result: what it ended with.
fn outcome(result: &Result<ExecutionResult, brush_core::Error>) -> (u8, Option<i32>) {
    result.as_ref().map_or((1, None), |result| (result.ended_by.map_or_else(|| result.exit_code.into(), status_of), result.ended_by))
}

/// Takes off the list what [`clean`] does, but with job control only what has been told of: the shell tells of the others first. @param shell: the shell.
pub(crate) fn tidy(shell: &mut Shell) {
    if !shell.options().enable_job_control {
        clean(shell);
        return;
    }
    let last_wait = shell.signals().last_wait();
    remove_told(shell, |told| last_wait.is_some_and(|wait| wait.at > told));
}

/// The jobs a shell knows, oldest first, without those that [`tidy`] takes off. @param shell: the shell.
fn rows(shell: &mut Shell) -> Vec<Row> {
    tidy(shell);
    all_rows(shell)
}

/// When a shell looks at its jobs.
#[derive(Clone, Copy)]
struct Now {
    at: Instant,
    /// When it last ended to wait for anything.
    paused: Option<Instant>,
}

impl Now {
    /// This moment. @param shell: the shell.
    fn of(shell: &Shell) -> Self {
        Self { at: Instant::now(), paused: shell.signals().last_pause() }
    }
}

/// The jobs on the list, oldest first. @param shell: the shell.
fn all_rows(shell: &mut Shell) -> Vec<Row> {
    let control = shell.options().enable_job_control;
    let now = Now::of(shell);
    let jobs = shell.jobs_mut().jobs.iter_mut().enumerate();
    jobs.filter_map(|(place, job)| row_of(place, job, control, now)).collect()
}

/// A job as it is now; nothing if it is off the list or the shell was told to forget it.
/// @param place: its place on the list. @param job: the job. @param control: whether there is job control. @param now: when it is looked at.
fn row_of(place: usize, job: &mut Job, control: bool, now: Now) -> Option<Row> {
    let (mut stopped_by, mut is_over) = (None, false);
    let kind = match background::look(job) {
        Look::Work(work) if work.is_disowned() => return None,
        Look::Work(work) => {
            is_over = work.is_known_at(now.at, now.paused);
            stopped_by = work.stopped_by().filter(|_| control && !work.is_over());
            Kind::Work(work)
        }
        Look::Programs => {
            stopped_by = if let JobState::Stopped(signal) = job.state { Some(signal) } else { None };
            Kind::Programs
        }
        Look::Over(result) => {
            is_over = true;
            Kind::Over(result)
        }
        Look::Gone => return None,
    };
    let text = job.command_line.clone();
    Some(Row { place, parent_s: None, id: job.id, text, kind, is_over, stopped_by, told: job.told, is_unmarked: job.is_unmarked })
}

/// The job whose ID was asked for before and is this: looking for it so takes no copy of the others, and begins where the last one was found, for they are often asked for in the order in which they began. @param shell: the shell. @param pid: the ID.
fn row_with(shell: &mut Shell, pid: i64) -> Option<Row> {
    let control = shell.options().enable_job_control;
    let now = Now::of(shell);
    let jobs = shell.jobs_mut();
    let next = jobs.seen.found.min(jobs.jobs.len());
    // @param place: a job's place.
    let is_it = |place: &usize| {
        let info = jobs.jobs[*place].info();
        info.and_then(background::known).is_some_and(|work| work.given_id() == Some(pid))
    };
    let place = (next..jobs.jobs.len()).chain(0..next).find(is_it)?;
    jobs.seen.found = place + 1;
    row_of(place, &mut jobs.jobs[place], control, now)
}

/// The jobs to list or signal: those a command substitution's parent had when it started, as in `$(jobs -p)`, and the shell's own. @param shell: the shell.
fn listed(shell: &mut Shell) -> Vec<Row> {
    let own = rows(shell);
    let control = shell.options().enable_job_control;
    let jobs = shell.jobs();
    let is_script = !jobs.is_substitution() && !tells_all(shell);
    let parent_s = jobs.inherited().iter().enumerate().filter_map(|(at, job)| {
        // @param kind: what the job is. @param is_over: whether the shell knows that it is over. @param stopped_by: what stopped it.
        let row = |kind, is_over, stopped_by: Option<i32>| Row {
            place: usize::MAX,
            parent_s: Some(at),
            id: job.id,
            text: job.command_line.clone(),
            kind,
            is_over,
            stopped_by: stopped_by.filter(|_| control),
            told: None,
            is_unmarked: false,
        };
        let info = match &job.work {
            InheritedWork::Known(info) => info,
            InheritedWork::Programs { id, is_group, stopped_by } => {
                return Some(row(Kind::Theirs { id: i64::from(*id), is_group: *is_group }, false, *stopped_by));
            }
        };
        let work = background::work_of(info).filter(|work| !work.is_disowned() && job.told.is_none())?;
        let stays = is_script || job.is_kept && jobs.is_substitution() && jobs.is_last_background(info);
        if !stays && work.is_old(shell.signals()) {
            return None;
        }
        let (is_over, stopped_by) = (work.is_known(shell.signals()), work.stopped_by());
        Some(row(Kind::Work(work), is_over, stopped_by))
    });
    parent_s.chain(own).collect()
}

/// The places in `rows` of the current job, which `+` marks, and of the one before it: the newest, stopped ones first, as bash picks them. One that
/// was over when the current one began is not that. @param rows: the jobs.
fn current(rows: &[Row]) -> [Option<usize>; 2] {
    let mut newest: Vec<usize> = (0..rows.len()).filter(|&i| !rows[i].is_unmarked).collect();
    newest.sort_by_key(|&i| std::cmp::Reverse((rows[i].is_stopped(), rows[i].id)));
    let first = newest.first().copied();
    let before = newest.into_iter().skip(1).find(|&i| first.is_none_or(|first| !rows[i].is_before(&rows[first])));
    [first, before]
}

/// Finds the job that a job spec names, with or without its `%`; `Err` is what to say of an ambiguous one before "no such job".
/// @param rows: the jobs. @param spec: the job spec.
fn find(rows: &[Row], spec: &str) -> Result<Option<usize>, String> {
    let name = spec.strip_prefix('%').unwrap_or(spec);
    let [newest, before] = current(rows);
    let part = name.strip_prefix('?');
    // @param row: a job.
    let matches = |row: &Row| part.map_or_else(|| row.text.starts_with(name), |part| row.text.contains(part));
    match name {
        "" | "%" | "+" => return Ok(newest),
        "-" => return Ok(before.or(newest)),
        _ if name.bytes().all(|b| b.is_ascii_digit()) => {
            return Ok(name.parse().ok().and_then(|id: usize| rows.iter().position(|row| row.id == id)));
        }
        _ => {}
    }
    let mut found = (0..rows.len()).filter(|&i| matches(&rows[i]));
    match (found.next(), found.next()) {
        (Some(_), Some(_)) => Err(format!("{}: ambiguous job spec", part.unwrap_or(name))),
        (one, _) => Ok(one),
    }
}

/// What `kill` sends a signal to for a job spec.
pub(crate) enum Target {
    Work(Arc<Work>),
    /// Programs of the shell, by the job's place on its list.
    Programs(usize),
    /// Programs of the shell that this one is a subshell of: a process, or a process group as a negative number.
    Theirs(i64),
}

/// The job `kill` is to signal. @param shell: the shell. @param spec: the job spec. @returns the job, or why there is none.
pub(crate) fn target(shell: &mut Shell, spec: &str) -> Result<Target, String> {
    let rows = listed(shell);
    let missing = || format!("{spec}: no such job");
    let row = &rows[find(&rows, spec)?.ok_or_else(missing)?];
    match &row.kind {
        Kind::Work(work) => Ok(Target::Work(Arc::clone(work))),
        Kind::Programs => Ok(Target::Programs(row.place)),
        Kind::Theirs { id, is_group } => Ok(Target::Theirs(if *is_group { -id } else { *id })),
        Kind::Over(_) => Err(missing()),
    }
}

/// What `jobs` puts after a job's number. @param marks: from [`current`]. @param at: the job's place.
fn mark(marks: [Option<usize>; 2], at: usize) -> char {
    match marks {
        [Some(newest), _] if newest == at => '+',
        [_, Some(before)] if before == at => '-',
        _ => ' ',
    }
}

/// What a job is made of. @param shell: the shell, which knows its functions and built-ins. @param text: the job's command line.
pub(crate) fn shape<SE: brush_core::extensions::ShellExtensions>(shell: &brush_core::Shell<SE>, text: &str) -> Shape {
    let Ok(program) = shell.parse_string(text) else { return Shape::default() };
    let [ast::CompoundList(items)] = program.complete_commands.as_slice() else { return Shape::default() };
    let [ast::CompoundListItem(list, _)] = items.as_slice() else { return Shape::default() };
    if list.first.timed.is_some() {
        return Shape::default();
    }
    if let Some(only) = becoming(list) {
        return Shape { programs: usize::from(becomes_program(shell, only)), is_group: false };
    }
    let plain = list.additional.is_empty()
        && list.first.seq.iter().all(|command| matches!(command, ast::Command::Simple(command) if runs_program(shell, command)));
    Shape { programs: if plain { list.first.seq.len() } else { 0 }, is_group: false }
}

/// The only command of a list. @param list: the list.
fn becoming(list: &ast::AndOrList) -> Option<&ast::Command> {
    match list.first.seq.as_slice() {
        [only] if list.additional.is_empty() => Some(only),
        _ => None,
    }
}

/// Whether the process of a background command becomes that of a program, as in bash: it runs one, or it is a subshell that ends with one and does nothing before that takes time or starts another. @param shell: the shell. @param command: the command.
fn becomes_program<SE: brush_core::extensions::ShellExtensions>(shell: &brush_core::Shell<SE>, command: &ast::Command) -> bool {
    let ast::Command::Compound(ast::CompoundCommand::Subshell(inner), _) = command else {
        return matches!(command, ast::Command::Simple(command) if runs_program(shell, command));
    };
    let steps: Vec<&ast::Pipeline> =
        inner.list.0.iter().flat_map(|ast::CompoundListItem(list, _)| list.iter().map(|(_, step)| step)).collect();
    let in_order = inner.list.0.iter().all(|ast::CompoundListItem(list, end)| {
        matches!(end, ast::SeparatorOperator::Sequence) && !list.additional.iter().any(|next| matches!(next, ast::AndOr::Or(_)))
    });
    // @param step: a step before the last.
    let is_quick = |step: &&ast::Pipeline| match step.seq.as_slice() {
        [ast::Command::Simple(command)] => {
            let name = command.word_or_name.as_ref().map(|name| name.value.as_str());
            name.is_none_or(|name| QUICK.contains(&name) && shell.funcs().get(name).is_none())
        }
        _ => false,
    };
    let Some((last, before)) = steps.split_last() else { return false };
    in_order
        && before.iter().all(is_quick)
        && !last.bang
        && last.timed.is_none()
        && matches!(last.seq.as_slice(), [last] if becomes_program(shell, last))
}

/// What a subshell may do before it becomes a program, such as `(cd app && npm start)`: nothing of it takes time.
const QUICK: [&str; 9] = [":", "cd", "export", "set", "shopt", "true", "ulimit", "umask", "unset"];

/// Whether a command runs a program: itself, or through `env`, `command` or `exec`. @param shell: the shell. @param command: the command.
fn runs_program<SE: brush_core::extensions::ShellExtensions>(shell: &brush_core::Shell<SE>, command: &ast::SimpleCommand) -> bool {
    let Some(name) = &command.word_or_name else { return false };
    if shell.funcs().get(&name.value).is_some() {
        return false;
    }
    let after = command.suffix.iter().flat_map(|suffix| &suffix.0).filter_map(|item| match item {
        ast::CommandPrefixOrSuffixItem::Word(word) | ast::CommandPrefixOrSuffixItem::AssignmentWord(_, word) => Some(word.value.clone()),
        ast::CommandPrefixOrSuffixItem::IoRedirect(_) => None,
    });
    let mut words: Vec<String> = std::iter::once(name.value.clone()).chain(after).collect();
    loop {
        let Some(name) = words.first() else { return false };
        let is_own = shell.builtins().get(name).is_some_and(|b| b.is_enabled());
        let of_command = match name.as_str() {
            "env" if is_own => {
                words = crate::env::command_in(words.split_off(1));
                continue;
            }
            "nohup" if is_own => {
                words = crate::nohup::command_in(words.split_off(1));
                continue;
            }
            "command" => true,
            "exec" => false,
            _ => return crate::launch::is_process(shell, name),
        };
        let mut at = 1;
        while let Some(option) = words.get(at).filter(|word| word.starts_with('-')) {
            at += match option.as_str() {
                "--" | "-p" if of_command => 1,
                "-a" if !of_command => 2,
                "--" | "-c" | "-l" | "-cl" | "-lc" if !of_command => 1,
                _ => return false,
            };
        }
        words.drain(..at.min(words.len()));
    }
}

/// Declares a command: its type, what `help` says of it, and that it takes its arguments as they are.
/// @param $doc: the type's documentation. @param $name: the type. @param $what: the description.
macro_rules! command {
    ($(#[$doc:meta])* $name:ident, $what:literal) => {
        $(#[$doc])*
        pub struct $name {
            args: Vec<CommandArg>,
        }

        impl ParseArgs for $name {
            /// @param name: the command. @param content_type: what is asked for. @param _options: unused.
            fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
                Ok(match content_type {
                    ContentType::ShortDescription => format!("{name} - {}\n", $what),
                    _ => String::new(),
                })
            }

            /// @param invocation: the command line.
            fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
                Ok(Self { args: invocation.into_args() })
            }
        }
    };
}

command!(
    /// The `jobs` builtin.
    Jobs,
    "list jobs"
);
command!(
    /// The `wait` builtin.
    Wait,
    "wait for jobs and return their status"
);
command!(
    /// The `fg` builtin.
    Fg,
    "have a job go on, and wait for it"
);
command!(
    /// The `bg` builtin.
    Bg,
    "have a stopped job go on"
);
command!(
    /// The `disown` builtin.
    Disown,
    "take jobs off the shell's list"
);
command!(
    /// The `logout` builtin.
    Logout,
    "leave a login shell"
);
command!(
    /// The `suspend` builtin.
    Suspend,
    "stop the shell, where job control can start it again"
);

/// The options of a command line, as bash's own commands read them: up to the first argument that is none.
struct Options<'a> {
    set: String,
    /// What the option that takes a value got.
    value: Option<&'a str>,
    rest: &'a [&'a str],
}

impl<'a> Options<'a> {
    /// `Err` is what is wrong. @param args: the arguments. @param flags: the options. @param valued: the one that takes a value.
    fn read(args: &'a [&'a str], flags: &str, valued: Option<char>) -> Result<Self, String> {
        let mut read = Options { set: String::new(), value: None, rest: args };
        while let [first, after @ ..] = read.rest {
            let Some(letters) = first.strip_prefix('-').filter(|l| !l.is_empty()) else { break };
            read.rest = after;
            if letters == "-" {
                break;
            }
            for (at, letter) in letters.char_indices() {
                if valued == Some(letter) {
                    let attached = &letters[at + letter.len_utf8()..];
                    read.value = Some(match (attached, read.rest) {
                        ("", [value, after @ ..]) => {
                            read.rest = after;
                            value
                        }
                        ("", []) => return Err(format!("-{letter}: option requires an argument")),
                        _ => attached,
                    });
                    break;
                }
                if !flags.contains(letter) {
                    return Err(format!("-{letter}: invalid option"));
                }
                read.set.push(letter);
            }
        }
        Ok(read)
    }

    /// @param letter: an option.
    fn has(&self, letter: char) -> bool {
        self.set.contains(letter)
    }
}

/// A job as `jobs` shows it. @param id: its number. @param mark: from [`mark`]. @param pid: its ID, if that is shown.
/// @param state: what it does. @param text: its command line.
fn line(id: usize, mark: char, pid: &str, state: &str, text: &str) -> String {
    let gap = if pid.is_empty() { "  ".to_owned() } else { format!(" {pid:>5} ") };
    format!("[{id}]{mark}{gap}{state:<24}{text}")
}

/// What `jobs -l` calls a stop. @param signal: what stopped the job.
fn stop_text(signal: i32) -> &'static str {
    match signal {
        19 => "Stopped (signal)",
        21 => "Stopped (tty input)",
        22 => "Stopped (tty output)",
        _ => "Stopped",
    }
}

/// The status of a job that a signal ended or stopped. @param signal: the signal.
pub(crate) fn status_of(signal: i32) -> u8 {
    u8::try_from(128 + signal).unwrap_or(u8::MAX)
}

/// What bash calls the end of a job. @param status: its status. @param signal: what ended it, if a signal did.
fn ending(status: u8, signal: Option<i32>) -> String {
    match (signal, status) {
        (Some(signal), _) => brush_core::signals::text_of(signal).into_owned(),
        (None, 0) => "Done".to_owned(),
        (None, status) => format!("Exit {status}"),
    }
}

/// Whether a shell in a script has a line of the `jobs` kind for a job that ended. Of what other signals ended, unless the shell has a trap for them, it says as much as without job control, and that comes from the engine.
/// @param shell: the shell. @param signal: what ended the job, if a signal did.
fn has_line(shell: &Shell, signal: Option<i32>) -> bool {
    // @param signal: what ended the job.
    let is_quiet = |signal| QUIET.contains(&signal) || TrapSignal::try_from(signal).is_ok_and(|signal| shell.traps().handles(signal));
    !shell.jobs().is_substitution() && signal.map_or_else(|| tells_all(shell), is_quiet)
}

/// Whether the shell tells by itself of jobs that stopped, or ended without a signal: see [`clean`]. @param shell: the shell.
fn tells_all(shell: &Shell) -> bool {
    shell.options().tells_of_jobs() && !shell.jobs().is_substitution()
}

/// Whether `$!` names a job. @param shell: the shell. @param place: the job's place.
fn is_last(shell: &Shell, place: usize) -> bool {
    let info = shell.jobs().jobs.get(place).and_then(Job::info);
    info.is_some_and(|info| shell.jobs().is_last_background(info))
}

/// Takes the status of a job that is over, and takes it off the list. One that failed says why, and has status 1, unless it never started: the shell has said that then.
/// @param context: the running command. @param row: the job. @param then: what becomes of it. @returns the status, and the signal that ended it, if one did.
async fn settle(context: &mut ExecutionContext<'_, Extensions>, row: Row, then: Then) -> (u8, Option<i32>) {
    let mut err = context.stderr();
    let shell = &mut *context.shell;
    let work = if let Kind::Work(work) = &row.kind { Some(Arc::clone(work)) } else { None };
    let result = match (row.kind, shell.jobs_mut().jobs.get_mut(row.place)) {
        (Kind::Over(result), _) => result,
        (_, Some(job)) if work.as_ref().is_none_or(|work| work.ended_by().is_none()) => Arc::new(job.wait().await),
        _ => Arc::new(Ok(ExecutionResult::success())),
    };
    if shell.jobs().jobs.get(row.place).is_some_and(|job| !matches!(job.state, JobState::Stopped(_))) {
        match then {
            Then::Goes => remove(shell, row.place),
            Then::GoesWithAll => take_off(shell.jobs_mut(), row.place),
            Then::Stays => shell.jobs_mut().tell(row.place),
        }
    }
    trim(shell.jobs_mut());
    let is_told = work.as_ref().is_some_and(|work| work.refusal().is_some());
    if let Err(e) = result.as_ref()
        && !is_told
    {
        let _ = writeln!(err, "{}: {}: {}", context.command_name, row.text, reason(e));
    }
    let (status, signal) = work.as_ref().map_or_else(|| outcome(&result), |work| work.outcome());
    if let Some(work) = work {
        shell.task_spawner().remember(work.id_now(), status);
    }
    (status, signal)
}

/// The innermost of an error's causes, for the outer ones say only what kind it is. @param e: the error.
fn reason(e: &dyn std::error::Error) -> String {
    e.source().map_or_else(|| e.to_string(), reason)
}

/// Waits until one of these jobs is over. @param rows: the jobs. @returns its place among them.
async fn first_over(rows: &[Row]) -> usize {
    if let Some(over) = rows.iter().position(|row| matches!(row.kind, Kind::Over(_))) {
        let mut before = rows[..over].iter();
        let earlier = before.position(|row| matches!(&row.kind, Kind::Work(work) if work.is_over()));
        return earlier.unwrap_or(over);
    }
    let works = rows.iter().enumerate();
    background::first_over(works.filter_map(|(at, row)| if let Kind::Work(work) = &row.kind { Some((at, work)) } else { None })).await
}

/// Says what is wrong with a command line. @param context: the running command. @param why: the reason. @param usage: how it is used.
fn misused(context: &ExecutionContext<'_, Extensions>, why: &str, usage: &str) -> ExecutionResult {
    let name = &context.command_name;
    let _ = writeln!(context.complaint(), "{name}: {why}\n{name}: usage: {usage}");
    ExecutionResult::new(USAGE)
}

/// Finds the job an argument names, or says that there is none. @param context: the running command. @param rows: the jobs. @param spec: the job spec.
fn named(context: &ExecutionContext<'_, Extensions>, rows: &[Row], spec: &str) -> Option<usize> {
    let name = &context.command_name;
    let found = find(rows, spec);
    if let Err(why) = &found {
        let _ = writeln!(context.complaint(), "{name}: {why}");
    }
    let ambiguous = found.is_err();
    let found = found.ok().flatten();
    if found.is_none() && !(ambiguous && name == "wait") {
        let spec = if spec.is_empty() { "current" } else { spec };
        let _ = writeln!(context.complaint(), "{name}: {spec}: no such job");
    }
    found
}

/// The ID of a job's process, or the number that stands for one. @param shell: the shell. @param row: the job.
async fn id_of(shell: &Shell, row: &Row) -> i64 {
    match &row.kind {
        Kind::Work(work) => work.id().await,
        Kind::Theirs { id, .. } => *id,
        _ => shell.jobs().jobs.get(row.place).and_then(brush_core::jobs::Job::process_group_id).map_or(0, i64::from),
    }
}

/// The job with this ID. @param shell: the shell. @param rows: the jobs. @param pid: the ID.
async fn with_id(shell: &Shell, rows: &[Row], pid: i64) -> Option<usize> {
    for (at, row) in rows.iter().enumerate() {
        if id_of(shell, row).await == pid {
            return Some(at);
        }
    }
    None
}

impl Builtin<Extensions> for Jobs {
    type Error = brush_core::Error;

    /// Leaves out a job that is over once the shell has waited for another process, unless there is job control, as bash does; `wait` can still ask for its status. @param context: the running command.
    async fn execute(self, mut context: ExecutionContext<'_, Extensions>) -> Result<ExecutionResult, Self::Error> {
        const SYNOPSIS: &str = "jobs [-lnprs] [jobspec ...] or jobs -x command [args]";
        let texts = crate::builtin_io::arg_texts(&self.args);
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        let options = match Options::read(&texts, "lnprsx", None) {
            Ok(options) => options,
            Err(why) => return Ok(misused(&context, &why, SYNOPSIS)),
        };
        let control = context.shell.options().enable_job_control;
        forget_told(context.shell);
        let mut rows = listed(context.shell);
        rows.retain(|row| row.is_listed(control));
        if options.has('x') {
            return run_with_ids(context, &rows, options.rest).await;
        }
        let marks = current(&rows);
        let mut status = 0;
        let mut shown = Vec::new();
        for spec in options.rest {
            match named(&context, &rows, spec) {
                Some(at) => shown.push(at),
                None => status = 1,
            }
        }
        if options.rest.is_empty() {
            shown.extend(0..rows.len());
        }
        let mut out = context.stdout();
        let mut rows: Vec<Option<Row>> = rows.into_iter().map(Some).collect();
        for at in shown {
            let Some(row) = &rows[at] else { continue };
            let over = row.is_over;
            if options.has('r') && (over || row.is_stopped()) || options.has('s') && !row.is_stopped() {
                continue;
            }
            if let Kind::Work(work) = &row.kind
                && work.show()
                && options.has('n')
                && !over
            {
                continue;
            }
            let id = if options.has('p') || options.has('l') { id_of(context.shell, row).await.to_string() } else { String::new() };
            if options.has('p') {
                writeln!(out, "{id}")?;
                continue;
            }
            if let Kind::Work(work) = &row.kind
                && over
                && options.rest.is_empty()
            {
                let (status, signal) = work.outcome();
                writeln!(out, "{}", line(row.id, mark(marks, at), &id, &ending(status, signal), &row.text))?;
                let job_id = work.id_now();
                let jobs = context.shell.jobs_mut();
                if let Some(job) = row.parent_s.and_then(|at| jobs.inherited_mut().get_mut(at)) {
                    job.told = Some(Instant::now());
                } else {
                    jobs.tell(row.place);
                }
                context.shell.task_spawner().remember(job_id, status);
                continue;
            }
            if over {
                if let Some(row) = rows[at].take() {
                    tell(&mut context, row, mark(marks, at), &id).await?;
                }
                continue;
            }
            let text = &row.text;
            let (state, text) = match row.stopped_by {
                Some(signal) if options.has('l') => (stop_text(signal), text.clone()),
                Some(_) => ("Stopped", text.clone()),
                None => ("Running", format!("{text} &").into()),
            };
            writeln!(out, "{}", line(row.id, mark(marks, at), &id, state, &text))?;
        }
        Ok(ExecutionResult::new(status))
    }
}

/// Takes a job off the list; returns how it went as a line to show, its status, and the signal that ended it, if one did.
/// @param context: the running command. @param row: the job. @param mark: its mark. @param pid: its ID, if that is shown. @param then: what becomes of it.
async fn report(context: &mut ExecutionContext<'_, Extensions>, row: Row, mark: char, pid: &str, then: Then) -> (String, u8, Option<i32>) {
    let id = row.id;
    let text = row.text.clone();
    let place = row.place;
    let (status, signal) = settle(context, row, then).await;
    let is_stopped = context.shell.jobs().jobs.get(place).is_some_and(|job| matches!(job.state, JobState::Stopped(_)));
    let state = if is_stopped { "Stopped".to_owned() } else { ending(status, signal) };
    (line(id, mark, pid, &state, &text), status, signal)
}

/// Shows how a job went, and takes it off the list. @param context: the running command. @param row: the job. @param mark: its mark. @param pid: its ID, if that is shown.
async fn tell(context: &mut ExecutionContext<'_, Extensions>, row: Row, mark: char, pid: &str) -> Result<u8, brush_core::Error> {
    let (line, status, _) = report(context, row, mark, pid, Then::Goes).await;
    writeln!(context.stdout(), "{line}")?;
    Ok(status)
}

/// `jobs -x`: runs a command with the IDs of jobs in place of their job specs. @param context: the running command. @param rows: the jobs. @param words: the command.
async fn run_with_ids(
    context: ExecutionContext<'_, Extensions>,
    rows: &[Row],
    words: &[&str],
) -> Result<ExecutionResult, brush_core::Error> {
    let mut command = Vec::new();
    for word in words {
        let job = if word.starts_with('%') { find(rows, word).ok().flatten() } else { None };
        command.push(match job {
            Some(at) => id_of(context.shell, &rows[at]).await.to_string(),
            None => crate::builtin_io::bash_quote(word),
        });
    }
    let source = brush_core::SourceInfo::from("jobs");
    let result = context.shell.run_string(command.join(" "), &source, &context.params).await?;
    Ok(ExecutionResult::new(result.exit_code.into()))
}

impl Builtin<Extensions> for Wait {
    type Error = brush_core::Error;

    /// A signal the shell has a `trap` for ends the wait: its status is 128 and the signal's number, and the trap runs next. One that ends the shell leaves `$?` as it was. A signal counts though the wait is over too, for the job that sent it may be. @param context: the running command.
    async fn execute(self, mut context: ExecutionContext<'_, Extensions>) -> Result<ExecutionResult, Self::Error> {
        let signals = std::sync::Arc::clone(context.shell.signals());
        let done = tokio::select! {
            biased;
            done = self.wait(&mut context) => Some(done),
            _ = signals.arrived() => None,
        };
        let Some(signal) = signals.first_arrived() else {
            return done.unwrap_or_else(|| Ok(ExecutionResult::new(context.shell.last_exit_status())));
        };
        if signals.ending().is_some() {
            return Ok(ExecutionResult::new(context.shell.last_exit_status()));
        }
        let number = i32::try_from(signal).ok().and_then(|number| u8::try_from(number).ok()).unwrap_or(0);
        Ok(ExecutionResult::new(128 + number))
    }
}

impl Wait {
    /// Waits for what the command line names. @param context: the running command.
    async fn wait(&self, context: &mut ExecutionContext<'_, Extensions>) -> Result<ExecutionResult, brush_core::Error> {
        const SYNOPSIS: &str = "wait [-fn] [-p var] [id ...]";
        let texts = crate::builtin_io::arg_texts(&self.args);
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        let options = match Options::read(&texts, "fn", Some('p')) {
            Ok(options) => options,
            Err(why) => return Ok(misused(context, &why, SYNOPSIS)),
        };
        if let Some(name) = options.value {
            if !valid_reference_target(name) {
                writeln!(context.complaint(), "wait: `{name}': not a valid identifier")?;
                return Ok(ExecutionResult::new(1));
            }
            if split_element(name).is_none() {
                context.shell.env_mut().unset(name)?;
            }
        }
        let next = options.has('n');
        if options.rest.is_empty() && !next {
            wait_for_all(context).await?;
            return Ok(ExecutionResult::new(0));
        }
        let mut status = NO_JOB;
        let mut asked = Vec::new();
        for id in options.rest {
            match wanted(context, id).await {
                Wanted::Job(row) if next => asked.push(row),
                Wanted::Job(row) => {
                    if row.is_stopped() && id.starts_with('%') {
                        writeln!(context.complaint(), "warning: wait_for_job: job {} is stopped", row.id)?;
                    }
                    let then = if row.told.is_none() && !tells_all(context.shell) { Then::Stays } else { Then::Goes };
                    status = finish(context, row, options.value, then).await?;
                }
                Wanted::Beside(_) if next => {
                    writeln!(context.complaint(), "wait: {id}: no such job")?;
                    status = NO_JOB;
                }
                Wanted::Beside(work) => {
                    work.finished().await;
                    if let Some(name) = options.value {
                        places::assign_to_word(context.shell, &context.params, name, ShellValueLiteral::Scalar((*id).to_owned())).await?;
                    }
                    status = work.outcome().0;
                }
                Wanted::Known(known) => status = known,
                Wanted::None(failed) => status = failed,
            }
        }
        if next {
            if options.rest.is_empty() {
                asked = rows(context.shell);
            }
            asked.retain(|row| !row.is_stopped() && row.told.is_none());
            if !asked.is_empty() {
                let first = first_of(context.shell, &mut asked).await;
                status = finish(context, asked.swap_remove(first), options.value, Then::Goes).await?;
            }
        }
        Ok(ExecutionResult::new(status))
    }
}

/// Waits until one of these jobs is over, also of those that are programs under job control, which nothing tells of. @param shell: the shell. @param rows: the jobs. @returns its place among them.
async fn first_of(shell: &mut Shell, rows: &mut [Row]) -> usize {
    while rows.iter().any(|row| matches!(row.kind, Kind::Programs)) {
        if let Ok(first) = tokio::time::timeout(LOOK, first_over(rows)).await {
            return first;
        }
        for row in &mut *rows {
            if matches!(row.kind, Kind::Programs)
                && let Look::Over(result) = background::look(&mut shell.jobs_mut().jobs[row.place])
            {
                row.kind = Kind::Over(result);
            }
        }
    }
    first_over(rows).await
}

/// What an argument of `wait` names.
enum Wanted {
    Job(Row),
    /// A process substitution.
    Beside(Arc<Work>),
    /// A job waited for before, with this status.
    Known(u8),
    /// Nothing: the status for that.
    None(u8),
}

/// Finds what an argument of `wait` names, or says why there is none. @param context: the running command. @param id: the argument.
async fn wanted(context: &mut ExecutionContext<'_, Extensions>, id: &str) -> Wanted {
    if id.starts_with('%') {
        let mut rows = rows(context.shell);
        return named(context, &rows, id).map_or(Wanted::None(NO_JOB), |at| Wanted::Job(rows.swap_remove(at)));
    }
    tidy(context.shell);
    let Some(pid) = id.parse::<i64>().ok().filter(|_| id.starts_with(|c: char| c.is_ascii_digit())) else {
        let _ = writeln!(context.complaint(), "wait: `{id}': not a pid or valid job spec");
        return Wanted::None(1);
    };
    if let Some(row) = row_with(context.shell, pid) {
        return Wanted::Job(row);
    }
    let mut rows = all_rows(context.shell);
    if let Some(at) = with_id(context.shell, &rows, pid).await {
        return Wanted::Job(rows.swap_remove(at));
    }
    let beside = context.shell.task_spawner().beside();
    if let Some(work) = beside.into_iter().find(|work| work.given_id() == Some(pid)) {
        return Wanted::Beside(work);
    }
    context.shell.task_spawner().remembered(pid).map_or_else(
        || {
            let _ = writeln!(context.complaint(), "wait: pid {pid} is not a child of this shell");
            Wanted::None(NO_JOB)
        },
        Wanted::Known,
    )
}

/// Waits for a job and takes it off the list; returns its status. @param context: the running command. @param row: the job. @param variable: gets the job's ID. @param then: what becomes of it.
async fn finish(
    context: &mut ExecutionContext<'_, Extensions>,
    row: Row,
    variable: Option<&str>,
    then: Then,
) -> Result<u8, brush_core::Error> {
    let control = context.shell.options().enable_job_control;
    let stopped_by = match &row.kind {
        Kind::Work(work) if control => work.finished_or_stopped().await,
        Kind::Work(work) => {
            work.finished().await;
            None
        }
        _ => row.stopped_by,
    };
    context.shell.signals().has_waited_for_children();
    if let Some(name) = variable {
        let id = id_of(context.shell, &row).await;
        places::assign_to_word(context.shell, &context.params, name, ShellValueLiteral::Scalar(id.to_string())).await?;
    }
    if control {
        let rows = rows(context.shell);
        let place = rows.iter().position(|other| other.id == row.id);
        let mark = mark(current(&rows), place.unwrap_or(usize::MAX));
        if let Some(signal) = stopped_by {
            if tells_all(context.shell) && !row.is_stopped() {
                writeln!(context.stderr(), "\n{}", line(row.id, mark, "", "Stopped", &row.text))?;
            }
            if matches!(then, Then::GoesWithAll) {
                warn_of_stopped(context, &row).await?;
            }
            return Ok(status_of(signal));
        }
        let is_told = row.told.is_some();
        let (line, status, signal) = report(context, row, mark, "", then).await;
        if !is_told && has_line(context.shell, signal) {
            writeln!(context.stderr(), "{line}")?;
        }
        return Ok(status);
    }
    Ok(settle(context, row, then).await.0)
}

/// Says that `wait` does not wait for a job, since it is stopped. @param context: the running command. @param row: the job.
async fn warn_of_stopped(context: &mut ExecutionContext<'_, Extensions>, row: &Row) -> Result<(), brush_core::Error> {
    let pid = id_of(context.shell, row).await;
    writeln!(context.complaint(), "wait: warning: job {}[{pid}] stopped", row.id)?;
    Ok(())
}

/// Waits for the jobs and process substitutions of the shell. The job that `$!` names stays on the list if it was over already, as in bash. @param context: the running command.
async fn wait_for_all(context: &mut ExecutionContext<'_, Extensions>) -> Result<(), brush_core::Error> {
    for row in rows(context.shell) {
        let is_last = is_last(context.shell, row.place);
        if row.is_stopped() {
            warn_of_stopped(context, &row).await?;
        } else if row.is_over {
            if !is_last {
                settle(context, row, Then::GoesWithAll).await;
            }
        } else {
            finish(context, row, None, Then::GoesWithAll).await?;
        }
    }
    let beside = context.shell.task_spawner().beside();
    background::wait_beside(&beside).await;
    context.shell.task_spawner().forget();
    Ok(())
}

/// Whether the shell has job control, without which `fg` and `bg` say so. @param context: the running command.
fn has_job_control(context: &ExecutionContext<'_, Extensions>) -> bool {
    let has_it = context.shell.options().enable_job_control;
    if !has_it {
        let _ = writeln!(context.complaint(), "{}: no job control", context.command_name);
    }
    has_it
}

/// Has a job go on. @param shell: the shell. @param row: the job.
fn go_on(shell: &mut Shell, row: &Row) -> Result<(), brush_core::Error> {
    if let Kind::Work(work) = &row.kind {
        let _ = work.signal(CONT, true, crate::kill::deliver);
        return Ok(());
    }
    shell.jobs_mut().jobs[row.place].move_to_background()
}

/// A job of this process that `fg` waits for: what interrupts the wait is for the job, for no terminal sends it any signal.
struct Waited(Option<Arc<Work>>);

impl Drop for Waited {
    fn drop(&mut self) {
        if let Some(work) = &self.0 {
            let _ = work.signal(INT, true, crate::kill::deliver);
        }
    }
}

impl Builtin<Extensions> for Fg {
    type Error = brush_core::Error;

    /// @param context: the running command.
    async fn execute(self, mut context: ExecutionContext<'_, Extensions>) -> Result<ExecutionResult, Self::Error> {
        let texts = crate::builtin_io::arg_texts(&self.args);
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        if !has_job_control(&context) {
            return Ok(ExecutionResult::new(1));
        }
        let options = match Options::read(&texts, "", None) {
            Ok(options) => options,
            Err(why) => return Ok(misused(&context, &why, "fg [job_spec]")),
        };
        let mut rows = rows(context.shell);
        let Some(at) = named(&context, &rows, options.rest.first().copied().unwrap_or_default()) else {
            return Ok(ExecutionResult::new(1));
        };
        let mark = mark(current(&rows), at);
        let row = rows.swap_remove(at);
        if row.is_over {
            writeln!(context.complaint(), "fg: job has terminated")?;
            return Ok(ExecutionResult::new(1));
        }
        writeln!(context.stdout(), "{}", row.text)?;
        let mut waited = Waited(None);
        if let Kind::Work(work) = &row.kind {
            waited = Waited(Some(Arc::clone(work)));
            go_on(context.shell, &row)?;
        } else {
            context.shell.jobs_mut().jobs[row.place].move_to_foreground()?;
        }
        let (id, text) = (row.id, row.text.clone());
        let stopped_by = if let Kind::Work(work) = &row.kind { work.finished_or_stopped().await } else { None };
        context.shell.signals().has_waited_for_children();
        let (line, status, signal) = match stopped_by {
            Some(signal) => (line(id, '+', "", "Stopped", &text), status_of(signal), None),
            None => report(&mut context, row, mark, "", Then::Goes).await,
        };
        waited.0.take();
        let is_stopped = stopped_by.is_some() || self::rows(context.shell).iter().any(|row| row.id == id && row.is_stopped());
        if is_stopped {
            if tells_all(context.shell) {
                writeln!(context.stderr(), "\n{line}")?;
            }
        } else if signal == Some(TERM) {
            writeln!(context.stderr(), "{}", brush_core::signals::text_of(TERM))?;
        }
        let mut result = ExecutionResult::new(status);
        if signal == Some(INT) && !context.shell.signals().handles(TrapSignal::Signal(Signal::SIGINT)) {
            if context.shell.options().interactive {
                context.shell.signals().interrupt_command();
            } else {
                result.next_control_flow = ExecutionControlFlow::ExitShell;
            }
        }
        Ok(result)
    }
}

impl Builtin<Extensions> for Bg {
    type Error = brush_core::Error;

    /// @param context: the running command.
    async fn execute(self, context: ExecutionContext<'_, Extensions>) -> Result<ExecutionResult, Self::Error> {
        let texts = crate::builtin_io::arg_texts(&self.args);
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        if !has_job_control(&context) {
            return Ok(ExecutionResult::new(1));
        }
        let options = match Options::read(&texts, "", None) {
            Ok(options) => options,
            Err(why) => return Ok(misused(&context, &why, "bg [job_spec ...]")),
        };
        let rows = rows(context.shell);
        let marks = current(&rows);
        let mut status = 0;
        for spec in if options.rest.is_empty() { &[""] } else { options.rest } {
            let Some(at) = named(&context, &rows, spec) else {
                status = 1;
                continue;
            };
            let row = &rows[at];
            if row.is_over {
                writeln!(context.complaint(), "bg: job has terminated")?;
                status = 1;
            } else if row.is_stopped() {
                go_on(context.shell, row)?;
                writeln!(context.stdout(), "[{}]{} {} &", row.id, mark(marks, at), row.text)?;
            } else {
                writeln!(context.complaint(), "bg: job {} already in background", row.id)?;
            }
        }
        Ok(ExecutionResult::new(status))
    }
}

impl Builtin<Extensions> for Disown {
    type Error = brush_core::Error;

    /// With `-h` a job stays on the list: what that asks for, no `HUP` when the shell ends, is so for every job here. As in bash, `wait` has status 0 for the ID of a job that was disowned by name while it ran. @param context: the running command.
    async fn execute(self, context: ExecutionContext<'_, Extensions>) -> Result<ExecutionResult, Self::Error> {
        const SYNOPSIS: &str = "disown [-h] [-ar] [jobspec ... | pid ...]";
        let texts = crate::builtin_io::arg_texts(&self.args);
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        let options = match Options::read(&texts, "har", None) {
            Ok(options) => options,
            Err(why) => return Ok(misused(&context, &why, SYNOPSIS)),
        };
        let rows = rows(context.shell);
        let mut chosen = Vec::new();
        let mut status = 0;
        let is_for_all = options.rest.is_empty() && (options.has('a') || options.has('r'));
        if is_for_all {
            chosen.extend((0..rows.len()).filter(|&at| !(options.has('r') && (rows[at].is_stopped() || rows[at].is_over))));
        } else {
            for spec in if options.rest.is_empty() { &[""] } else { options.rest } {
                let found = match spec.parse::<i64>() {
                    Ok(pid) if pid >= 0 => {
                        let found = with_id(context.shell, &rows, pid).await;
                        if found.is_none() {
                            writeln!(context.complaint(), "disown: {spec}: no such job")?;
                        }
                        found
                    }
                    _ => named(&context, &rows, spec),
                };
                match found {
                    Some(at) => chosen.push(at),
                    None => status = 1,
                }
            }
        }
        if !options.has('h') {
            let marks = current(&rows);
            if options.has('r') || chosen.iter().any(|&at| mark(marks, at) != ' ') {
                unmark(context.shell);
            }
            for at in chosen {
                match &rows[at].kind {
                    Kind::Work(work) => {
                        if !is_for_all {
                            let id = id_of(context.shell, &rows[at]).await;
                            context.shell.task_spawner().remember(id, if rows[at].is_over { work.outcome().0 } else { 0 });
                        }
                        work.disown();
                    }
                    _ => remove(context.shell, rows[at].place),
                }
            }
            trim(context.shell.jobs_mut());
        }
        Ok(ExecutionResult::new(status))
    }
}

impl Builtin<Extensions> for Logout {
    type Error = brush_core::Error;

    /// @param context: the running command.
    async fn execute(self, context: ExecutionContext<'_, Extensions>) -> Result<ExecutionResult, Self::Error> {
        if !context.shell.options().login_shell {
            writeln!(context.complaint(), "logout: not login shell: use `exit'")?;
            return Ok(ExecutionResult::new(1));
        }
        let asked = self.args.first().and_then(|status| status.to_string().parse::<i64>().ok());
        let status = asked.map_or_else(|| context.shell.last_exit_status(), |status| (status & 0xff) as u8);
        Ok(context.shell.leave(status.into(), &context.params).await)
    }
}

impl Builtin<Extensions> for Suspend {
    type Error = brush_core::Error;

    /// Refuses: the process may serve other shells, and nothing would start it again. @param context: the running command.
    async fn execute(self, context: ExecutionContext<'_, Extensions>) -> Result<ExecutionResult, Self::Error> {
        let texts = crate::builtin_io::arg_texts(&self.args);
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        match Options::read(&texts, "f", None) {
            Err(why) => return Ok(misused(&context, &why, "suspend [-f]")),
            Ok(options) if !options.rest.is_empty() => {
                writeln!(context.complaint(), "suspend: too many arguments")?;
                return Ok(ExecutionResult::new(1));
            }
            Ok(_) => (),
        }
        writeln!(context.complaint(), "suspend: cannot suspend: no job control")?;
        Ok(ExecutionResult::new(1))
    }
}
