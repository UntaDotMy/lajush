//! Call stack representations.

use crate::{functions, traps};
use std::{
    borrow::Cow,
    collections::{HashSet, VecDeque},
    sync::Arc,
};

use brush_parser::ast::SourceLocation;

/// What the commands of a command line are said to come from.
const COMMAND_LINE: &str = "environment";
/// What those of an interactive session or of the standard input are said to come from.
const STANDARD_INPUT: &str = "main";

/// Encapsulates info regarding a script call.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ScriptCall {
    /// The type of script call.
    pub call_type: ScriptCallType,
    /// The source info for the script called.
    pub source_info: crate::SourceInfo,
}

impl ScriptCall {
    /// Returns the name of the script that was called.
    pub fn name(&self) -> Cow<'_, str> {
        self.source_info.source.as_str().into()
    }
}

/// The type of script call.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ScriptCallType {
    /// A script was sourced.
    Source,
    /// A script was executed.
    Run,
}

impl std::fmt::Display for ScriptCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.call_type {
            ScriptCallType::Source => write!(f, "source({})", self.source_info),
            ScriptCallType::Run => write!(f, "script({})", self.source_info),
        }
    }
}

/// Represents the type of a frame, indicating how it was invoked from
/// a different source context.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FrameType {
    /// A script was called (sourced or executed).
    Script(ScriptCall),
    /// A function was called.
    Function(FunctionCall),
    /// A trap handler was invoked.
    TrapHandler(traps::TrapSignal),
    /// A string was eval'd.
    Eval,
    /// A command-line string (i.e., -c) was executed.
    CommandString,
    /// An interactive command session was started.
    InteractiveSession,
}

impl FrameType {
    /// Returns a name for the frame (i.e., script path or function name).
    pub fn name(&self) -> Cow<'_, str> {
        match self {
            Self::Script(call) => call.name(),
            Self::Function(call) => call.name(),
            Self::TrapHandler(_) => "trap".into(),
            Self::Eval => "eval".into(),
            Self::CommandString => "-c".into(),
            Self::InteractiveSession => "interactive".into(),
        }
    }

    /// Returns `true` if the frame is for a function call.
    pub const fn is_function(&self) -> bool {
        matches!(self, Self::Function(..))
    }

    /// Returns `true` if the frame is for a script call.
    pub const fn is_script(&self) -> bool {
        matches!(self, Self::Script(..))
    }

    /// Returns `true` if the frame is for a trap handler.
    pub const fn is_trap_handler(&self) -> bool {
        matches!(self, Self::TrapHandler(_))
    }

    /// Returns `true` if the frame is for an interactive session.
    pub const fn is_interactive_session(&self) -> bool {
        matches!(self, Self::InteractiveSession)
    }

    /// Returns `true` if the frame is for a command string being executed.
    pub const fn is_command_string(&self) -> bool {
        matches!(self, Self::CommandString)
    }

    /// Returns `true` if the frame is for a sourced script.
    pub const fn is_sourced_script(&self) -> bool {
        matches!(self, Self::Script(call) if matches!(call.call_type, ScriptCallType::Source))
    }

    /// Returns `true` if the frame is for a run script.
    pub const fn is_run_script(&self) -> bool {
        matches!(self, Self::Script(call) if matches!(call.call_type, ScriptCallType::Run))
    }
}

impl std::fmt::Display for FrameType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Script(call) => call.fmt(f),
            Self::Function(call) => call.fmt(f),
            Self::TrapHandler(_) => write!(f, "trap"),
            Self::Eval => write!(f, "eval"),
            Self::CommandString => write!(f, "-c"),
            Self::InteractiveSession => write!(f, "interactive"),
        }
    }
}

/// Describes the target of a function call.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FunctionCall {
    /// The name of the function invoked.
    pub function_name: String,
    /// The invoked function.
    pub function: functions::Registration,
}

impl FunctionCall {
    /// Returns the name of the function that was called.
    pub fn name(&self) -> Cow<'_, str> {
        self.function_name.as_str().into()
    }
}

impl std::fmt::Display for FunctionCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "func({})", self.function_name)
    }
}

/// Represents a single frame in a `CallStack`.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Frame {
    /// The type of frame.
    pub frame_type: FrameType,
    /// The source information for the frame. The locations associated with AST nodes
    /// executed in this frame should be interpreted as being relative to this
    /// source info.
    pub source_info: crate::SourceInfo,
    /// The location of the entry point into this frame, within the frame of
    /// reference of `source_info`. May be `None` if the entry point is not known.
    pub entry: Option<Arc<crate::SourcePosition>>,
    /// Information about the currently executing location. For the topmost frame on
    /// the stack, this represents the current execution location. For older frames,
    /// this represents the site from which a control transfer was made to the next
    /// younger frame. May be `None` if the current location is not known. When present,
    /// it is relative to the frame of reference of `source_info`.
    pub current: Option<Arc<crate::SourcePosition>>,
    /// The line that the shell says the currently executing command is on, which need not be the
    /// one it starts on; see [`brush_parser::ast::SourceLocation::line`].
    pub line: Option<usize>,
    /// The line that the shell goes by between simple commands: that of the loop or `case` around
    /// them, or of the function's body, or else the last one read. Bash tells it of what a signal
    /// ended.
    pub line_around: Option<usize>,
    /// Positional arguments (not including $0). May not be present for all frames.
    pub args: Vec<String>,
    /// Optionally, indicates an additional line offset within the current source context.
    pub current_line_offset: usize,
    /// The options to go back to when a function ends that made them local (`local -`).
    #[cfg_attr(feature = "serde", serde(skip))]
    pub outer_options: Option<Box<crate::options::RuntimeOptions>>,
    /// Which positional parameters its commands see.
    pub parameters: Parameters,
}

/// Which positional parameters the commands of a call frame see.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Parameters {
    /// Those outside of it.
    Outer,
    /// Its own arguments.
    Own,
    /// Its own arguments, which are those outside of it too once it ends: `set` gave them in a
    /// sourced script.
    OwnAndOuter,
}

impl Frame {
    /// Returns the adjusted source info for this frame, combining the
    /// frame's `source_info` and `current_line_offset`, if present.
    pub fn adjusted_source_info(&self) -> crate::SourceInfo {
        self.pos_as_source_info(None)
    }

    /// Returns the current position as a new `SourceInfo`, combining the
    /// frame's `source_info` and `current` position.
    pub fn current_pos_as_source_info(&self) -> crate::SourceInfo {
        self.pos_as_source_info(self.current.as_ref())
    }

    fn pos_as_source_info(&self, pos: Option<&Arc<crate::SourcePosition>>) -> crate::SourceInfo {
        let mut new_start = if let Some(existing_start) = &self.source_info.start {
            if let Some(current) = pos {
                Some(Arc::new(crate::SourcePosition {
                    byte_offset: existing_start.byte_offset + current.byte_offset,
                    line: existing_start.line + (current.line - 1),
                    column: if current.line <= 1 {
                        existing_start.column + (current.column - 1)
                    } else {
                        current.column
                    },
                }))
            } else {
                Some(existing_start.clone())
            }
        } else {
            pos.cloned()
        };

        if self.current_line_offset > 0 {
            new_start = if let Some(new_start) = new_start {
                let mut pos = (*new_start).clone();
                pos.line += self.current_line_offset;

                Some(Arc::new(pos))
            } else {
                Some(Arc::new(crate::SourcePosition {
                    byte_offset: 0,
                    line: self.current_line_offset + 1,
                    column: 1,
                }))
            };
        }

        crate::SourceInfo {
            source: self.source_info.source.clone(),
            start: new_start,
        }
    }

    /// Returns the current line number.
    pub fn current_line(&self) -> Option<usize> {
        self.line.map(|line| self.line_in_source(line))
    }

    /// Returns the number of the line that the shell goes by between simple commands.
    pub fn line_around(&self) -> Option<usize> {
        self.line_around.map(|line| self.line_in_source(line))
    }

    /// Returns the number that a line of what the frame runs has in its source.
    ///
    /// # Arguments
    ///
    /// * `line` - The line's number in what the frame runs.
    fn line_in_source(&self, line: usize) -> usize {
        let start_line = self.source_info.start.as_ref().map_or(1, |pos| pos.line);
        start_line.saturating_sub(1) + line + self.current_line_offset
    }

    /// Returns whether the frame is for the handler of an `ERR` trap.
    const fn is_for_failure(&self) -> bool {
        matches!(
            self.frame_type,
            FrameType::TrapHandler(traps::TrapSignal::Err)
        )
    }
}

/// A function or script being run, as `FUNCNAME`, `BASH_LINENO`, `BASH_SOURCE` and `caller` show it.
#[derive(Debug)]
pub struct Call<'a> {
    /// The function's name; `source` or `main` for a script.
    pub name: Cow<'a, str>,
    /// Where what runs comes from.
    pub source: &'a str,
    /// The line it was called on.
    pub line: usize,
}

/// Options for formatting a call stack.
#[derive(Default)]
pub struct FormatOptions {
    /// Whether or not to show args.
    pub show_args: bool,
    /// Whether or not to show frame entry points.
    pub show_entry_points: bool,
}

/// Helper struct for formatting a call stack with custom options.
///
/// This struct implements `Display` and can be used to write a formatted
/// call stack to any type that implements `io::Write`.
pub struct FormatCallStack<'a> {
    stack: &'a CallStack,
    options: &'a FormatOptions,
}

impl<'a> FormatCallStack<'a> {
    /// Creates a new formatter for the given call stack with the specified options.
    ///
    /// # Arguments
    ///
    /// * `stack` - The call stack to format.
    /// * `options` - The formatting options to use.
    pub const fn new(stack: &'a CallStack, options: &'a FormatOptions) -> Self {
        Self { stack, options }
    }
}

impl std::fmt::Display for FormatCallStack<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.stack.fmt_with_options(f, self.options)
    }
}

/// Where a frame is in the text around the one it runs.
#[derive(Debug)]
pub(crate) struct OuterText {
    current: Option<Arc<crate::SourcePosition>>,
    line: Option<usize>,
    line_around: Option<usize>,
    line_offset: usize,
}

/// Encapsulates a script call stack.
#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CallStack {
    /// The frames, the current one first. A subshell shares them with the shell it's a copy of.
    frames: VecDeque<Arc<Frame>>,
    func_call_depth: usize,
    script_source_depth: usize,
    /// How many texts of commands (e.g., what `eval` is given) are being run in one another.
    text_depth: usize,
    /// How many traps' handlers are being run in one another, also by the shells that this one is a
    /// subshell of.
    handler_depth: usize,
    /// What [`Self::nesting`] was where the shell became a subshell of another.
    parent_nesting: Option<usize>,
    /// What the depths came to when the `EXIT` trap began, and what is to be shown for that.
    at_exit: Option<(usize, usize)>,
    active_trap_signals: HashSet<traps::TrapSignal>,
    trap_delivery_suppress_count: usize,
}

impl CallStack {
    /// Creates a formatter for this call stack with the given options.
    ///
    /// # Arguments
    ///
    /// * `options` - The formatting options to use.
    pub const fn format<'a>(&'a self, options: &'a FormatOptions) -> FormatCallStack<'a> {
        FormatCallStack::new(self, options)
    }

    /// Formats the call stack with the given options.
    ///
    /// # Arguments
    ///
    /// * `f` - The formatter to write to.
    /// * `options` - The formatting options.
    fn fmt_with_options(
        &self,
        f: &mut std::fmt::Formatter<'_>,
        options: &FormatOptions,
    ) -> std::fmt::Result {
        if self.is_empty() {
            return Ok(());
        }

        color_print::cwriteln!(f, "<underline>Call stack (most recent first):</underline>")?;

        for (index, frame) in self.iter().enumerate() {
            let si = frame.current_pos_as_source_info();

            color_print::cwrite!(
                f,
                "   <dim>#{index}</dim><yellow>|</yellow> <strong>{}</strong>",
                si.source
            )?;

            if let Some(pos) = &si.start {
                color_print::cwrite!(f, ":<cyan>{}</cyan>,<cyan>{}</cyan>", pos.line, pos.column)?;
            }

            color_print::cwrite!(f, " (<dim>{}</dim>", frame.frame_type)?;

            if options.show_entry_points {
                if let Some(entry) = &frame.entry {
                    let entry_si = frame.pos_as_source_info(Some(entry));
                    if let Some(entry_start) = &entry_si.start {
                        color_print::cwrite!(
                            f,
                            " <dim>entered at {}:{}</dim>",
                            entry_si.source,
                            entry_start
                        )?;
                    }
                }
            }

            color_print::cwriteln!(f, ")")?;

            if !frame.args.is_empty() && options.show_args {
                for (i, arg) in frame.args.iter().enumerate() {
                    color_print::cwriteln!(
                        f,
                        "     <yellow>${}</yellow>: <blue>{}</blue>",
                        i + 1,
                        arg
                    )?;
                }
            }
        }

        Ok(())
    }
}

impl std::fmt::Display for CallStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.fmt_with_options(f, &FormatOptions::default())
    }
}

impl std::ops::Index<usize> for CallStack {
    type Output = Frame;

    fn index(&self, index: usize) -> &Self::Output {
        &self.frames[index]
    }
}

impl CallStack {
    /// Creates a new empty script call stack.
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes the top from from the stack. If the stack is empty, does nothing and
    /// returns `None`; otherwise, returns the removed call frame.
    pub fn pop(&mut self) -> Option<Frame> {
        let frame = self.frames.pop_front()?;

        if frame.frame_type.is_function() {
            self.func_call_depth = self.func_call_depth.saturating_sub(1);
        }

        if frame.frame_type.is_sourced_script() {
            self.script_source_depth = self.script_source_depth.saturating_sub(1);
        }

        if let FrameType::TrapHandler(signal) = &frame.frame_type {
            self.active_trap_signals.remove(signal);
            self.handler_depth = self.handler_depth.saturating_sub(1);
            if *signal == traps::TrapSignal::Exit {
                self.at_exit = None;
            }
        }

        Some(Arc::unwrap_or_clone(frame))
    }

    /// Returns a reference to the current (topmost) call frame in the stack.
    /// Returns `None` if the stack is empty.
    pub fn current_frame(&self) -> Option<&Frame> {
        self.iter().next()
    }

    /// Returns the current call frame, to be changed, if there is one.
    pub fn current_frame_mut(&mut self) -> Option<&mut Frame> {
        self.frames.front_mut().map(Arc::make_mut)
    }

    /// Returns the innermost frame that is as asked for, to be changed.
    ///
    /// # Arguments
    ///
    /// * `is_it` - Whether a frame is.
    fn innermost_mut(&mut self, is_it: impl Fn(&Frame) -> bool) -> Option<&mut Frame> {
        self.frames
            .iter_mut()
            .find(|frame| is_it(frame))
            .map(Arc::make_mut)
    }

    /// Returns the frame whose own arguments are the positional parameters now, if any.
    pub(crate) fn parameters(&self) -> Option<&Frame> {
        self.iter()
            .find(|frame| frame.parameters != Parameters::Outer)
    }

    /// Returns the frame whose own arguments are the positional parameters now, if any.
    pub(crate) fn parameters_mut(&mut self) -> Option<&mut Frame> {
        self.innermost_mut(|frame| frame.parameters != Parameters::Outer)
    }

    /// Returns the frame of the function being run, if any.
    pub(crate) fn current_function_mut(&mut self) -> Option<&mut Frame> {
        self.innermost_mut(|frame| frame.frame_type.is_function())
    }

    /// Has the positions in the current frame be those in a text (e.g., what `eval` is given) that
    /// starts at its current one, and returns what [`Self::leave_text`] needs to undo that.
    ///
    /// # Arguments
    ///
    /// * `is_part` - Whether the text is a part of the current command, as a substitution is: it
    ///   starts where the command does then, not where the shell says that it is.
    pub(crate) fn enter_text(&mut self, is_part: bool) -> Option<OuterText> {
        self.text_depth += 1;
        let frame = self.current_frame_mut()?;
        let outer = OuterText {
            current: frame.current.clone(),
            line: frame.line,
            line_around: frame.line_around,
            line_offset: frame.current_line_offset,
        };
        let start = frame.current.as_ref().map(|position| position.line);
        let line = start.filter(|_| is_part).or(frame.line).unwrap_or(1);
        frame.current_line_offset += line.saturating_sub(1);
        Some(outer)
    }

    /// Goes back to the text [`Self::enter_text`] was called in.
    ///
    /// # Arguments
    ///
    /// * `outer` - What it returned.
    pub(crate) fn leave_text(&mut self, outer: Option<OuterText>) {
        self.text_depth = self.text_depth.saturating_sub(1);
        if let Some(frame) = self.current_frame_mut()
            && let Some(outer) = outer
        {
            frame.current = outer.current;
            frame.line = outer.line;
            frame.line_around = outer.line_around;
            frame.current_line_offset = outer.line_offset;
        }
    }

    /// Returns the position in the current (topmost) call frame in the stack,
    /// expressed as a new `SourceInfo`. Note that this may not be identical
    /// to that frame's `SourceInfo` since it may include an offset representing
    /// the current execution position within that source.
    pub fn current_pos_as_source_info(&self) -> crate::SourceInfo {
        let Some(frame) = self.frames.front() else {
            return crate::SourceInfo::default();
        };

        frame.current_pos_as_source_info()
    }

    /// Updates the currently executing position in the top stack frame.
    ///
    /// # Arguments
    ///
    /// * `position` - Where what runs now starts, if that's known.
    /// * `line` - The line it's said to be on.
    pub fn set_current_pos(
        &mut self,
        position: Option<Arc<crate::SourcePosition>>,
        line: Option<usize>,
    ) {
        if let Some(frame) = self.current_frame_mut() {
            frame.current = position;
            frame.line = line;
        }
    }

    /// Has the current frame go by a line between simple commands, and returns the one it went by.
    ///
    /// # Arguments
    ///
    /// * `line` - The line's number in what the frame runs.
    pub(crate) fn go_by_line(&mut self, line: Option<usize>) -> Option<usize> {
        let frame = self.current_frame_mut()?;
        std::mem::replace(&mut frame.line_around, line)
    }

    /// Iterates through the functions and scripts being run, the innermost first. What a command
    /// line or the standard input gives isn't one. What the handler of an `ERR` trap calls is said
    /// to be called where the command is that failed, and so is what that calls, as in bash.
    pub fn calls(&self) -> impl Iterator<Item = Call<'_>> {
        let handler = self.iter().position(Frame::is_for_failure);
        let failure = handler.map(|at| self.frames[at].current_line_offset + 1);
        self.iter().enumerate().filter_map(move |(at, frame)| {
            let outer = self.frames.get(at + 1);
            let line = failure
                .filter(|_| handler.is_some_and(|handler| at < handler))
                .or_else(|| outer?.current_line())
                .unwrap_or(1);
            match &frame.frame_type {
                FrameType::Function(call) => Some(Call {
                    name: call.name(),
                    source: &call.function.source().source,
                    line,
                }),
                FrameType::Script(call) => {
                    let is_sourced = matches!(call.call_type, ScriptCallType::Source);
                    Some(Call {
                        name: if is_sourced { "source" } else { "main" }.into(),
                        source: &call.source_info.source,
                        line: if is_sourced { line } else { 0 },
                    })
                }
                _ => None,
            }
        })
    }

    /// Returns the script file whose text runs, which may be that of a function, and the line in
    /// it. Without one, what runs comes from a command line or the standard input.
    pub fn place_in_file(&self) -> Option<(&str, usize)> {
        self.place_of_line(self.current_frame()?.line?)
    }

    /// Returns the number that a line of what runs has in the file or text that it comes from.
    ///
    /// # Arguments
    ///
    /// * `line` - The line's number in what runs.
    pub fn line_in_source(&self, line: usize) -> usize {
        self.current_frame()
            .map_or(line, |frame| frame.line_in_source(line))
    }

    /// Returns the script file whose text runs, as [`Self::place_in_file`] does, and the number
    /// that a line of what runs has in it.
    ///
    /// # Arguments
    ///
    /// * `line` - The line's number in what runs.
    pub fn place_of_line(&self, line: usize) -> Option<(&str, usize)> {
        let line = self.current_frame()?.line_in_source(line);
        let source = self.iter().find_map(|frame| match &frame.frame_type {
            FrameType::Function(call) => Some(&*call.function.source().source)
                .filter(|source| ![COMMAND_LINE, STANDARD_INPUT].contains(source))
                .map_or(Some(None), |source| Some(Some(source))),
            FrameType::Script(call) => Some(Some(&*call.source_info.source)),
            _ => None,
        });
        Some((source??, line))
    }

    /// Pushes a new script call frame onto the stack.
    ///
    /// # Arguments
    ///
    /// * `call_type` - The type of script call (sourced or executed).
    /// * `source_info` - The source of the script.
    /// * `args` - The positional arguments for the script call.
    pub fn push_script(
        &mut self,
        call_type: ScriptCallType,
        source_info: &crate::SourceInfo,
        args: impl IntoIterator<Item = String>,
    ) {
        let args: Vec<_> = args.into_iter().collect();
        // A sourced script has parameters of its own only if it was given some, and one that the
        // shell runs has the shell's.
        let has_own = matches!(call_type, ScriptCallType::Source) && !args.is_empty();
        self.frames.push_front(Arc::new(Frame {
            frame_type: FrameType::Script(ScriptCall {
                call_type,
                source_info: source_info.to_owned(),
            }),
            args,
            source_info: source_info.to_owned(),
            current_line_offset: 0,
            outer_options: None,
            parameters: if has_own {
                Parameters::Own
            } else {
                Parameters::Outer
            },
            current: None, // TODO(source-info): fill this out
            line: None,
            line_around: None,
            entry: None, // TODO(source-info): fill this out
        }));

        if matches!(call_type, ScriptCallType::Source) {
            self.script_source_depth += 1;
        }
    }

    /// Pushes a new trap handler frame onto the stack.
    ///
    /// # Arguments
    ///
    /// * `signal` - The signal being handled.
    /// * `handler` - The trap handler being invoked, if any.
    pub fn push_trap_handler(
        &mut self,
        signal: traps::TrapSignal,
        handler: Option<&traps::TrapHandler>,
    ) {
        let source = handler.map_or_else(String::new, |h| h.source_info.source.clone());

        // The handler's lines count from the one of the command that the shell runs it for, if it
        // does that at once.
        let is_for_command = matches!(
            signal,
            traps::TrapSignal::Err | traps::TrapSignal::Debug | traps::TrapSignal::Return
        );
        let line = self
            .current_frame()
            .filter(|_| is_for_command)
            .and_then(Frame::current_line)
            .unwrap_or(1);

        self.frames.push_front(Arc::new(Frame {
            frame_type: FrameType::TrapHandler(signal),
            args: vec![],
            source_info: crate::SourceInfo::from(source.as_str()),
            current_line_offset: line.saturating_sub(1),
            outer_options: None,
            parameters: Parameters::Outer,
            current: None, // TODO(source-info): fill this out
            line: None,
            line_around: None,
            entry: None, // TODO(source-info): fill this out
        }));

        self.active_trap_signals.insert(signal);
        self.handler_depth += 1;
        if signal == traps::TrapSignal::Exit {
            // The shell has left all that it was in.
            let shown = self.parent_nesting.map_or(0, |nesting| nesting + 1);
            self.at_exit = Some((self.depths(), shown));
        }
    }

    /// Notes that the shell is no subshell of another.
    pub(crate) const fn stand_alone(&mut self) {
        self.parent_nesting = None;
    }

    /// Notes that the shell is a subshell from here on.
    pub(crate) fn go_apart(&mut self) {
        self.parent_nesting = Some(self.nesting());
    }

    /// Pushes a new eval frame onto the stack.
    pub fn push_eval(&mut self) {
        self.frames.push_front(Arc::new(Frame {
            frame_type: FrameType::Eval,
            args: vec![],
            source_info: crate::SourceInfo::from("eval"), // TODO(source-info): fill this out
            current_line_offset: 0,
            outer_options: None,
            parameters: Parameters::Outer,
            current: None, // TODO(source-info): fill this out
            line: None,
            line_around: None,
            entry: None, // TODO(source-info): fill this out
        }));
    }

    /// Pushes a new command string frame onto the stack.
    pub fn push_command_string(&mut self) {
        self.frames.push_front(Arc::new(Frame {
            frame_type: FrameType::CommandString,
            args: vec![],
            source_info: crate::SourceInfo::from(COMMAND_LINE),
            current_line_offset: 0,
            outer_options: None,
            parameters: Parameters::Outer,
            current: None, // TODO(source-info): fill this out
            line: None,
            line_around: None,
            entry: None, // TODO(source-info): fill this out
        }));
    }

    /// Pushes a new interactive session frame onto the stack.
    pub fn push_interactive_session(&mut self) {
        self.frames.push_front(Arc::new(Frame {
            frame_type: FrameType::InteractiveSession,
            args: vec![],
            current_line_offset: 0,
            outer_options: None,
            parameters: Parameters::Outer,
            source_info: crate::SourceInfo::from(STANDARD_INPUT),
            current: None, // TODO(source-info): fill this out
            line: None,
            line_around: None,
            entry: None, // TODO(source-info): fill this out
        }));
    }

    /// Pushes a new function call frame onto the stack.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the function being called.
    /// * `function` - The function being called.
    /// * `args` - The positional arguments for the function call.
    pub fn push_function(
        &mut self,
        name: impl Into<String>,
        function: &functions::Registration,
        args: impl IntoIterator<Item = String>,
    ) {
        // Not collected, which would keep them where the words of the command were, in several
        // times the memory.
        let args = args.into_iter();
        let mut own = Vec::with_capacity(args.size_hint().0);
        own.extend(args);

        self.frames.push_front(Arc::new(Frame {
            frame_type: FrameType::Function(FunctionCall {
                function_name: name.into(),
                function: function.to_owned(),
            }),
            args: own,
            source_info: function.source().clone(),
            entry: function.definition().location().map(|span| span.start),
            current: None, // TODO(source-info): fill this out
            line: None,
            line_around: function
                .definition()
                .body
                .location()
                .map(|span| span.start.line),
            current_line_offset: 0,
            outer_options: None,
            parameters: Parameters::Own,
        }));

        self.func_call_depth += 1;
    }

    /// Iterates through the function calls on the stack.
    pub fn iter_function_calls(&self) -> impl Iterator<Item = &FunctionCall> {
        self.iter().filter_map(|frame| {
            if let FrameType::Function(call) = &frame.frame_type {
                Some(call)
            } else {
                None
            }
        })
    }

    /// Iterates through the script calls on the stack.
    pub fn iter_script_calls(&self) -> impl Iterator<Item = &ScriptCall> {
        self.iter().filter_map(|frame| {
            if let FrameType::Script(call) = &frame.frame_type {
                Some(call)
            } else {
                None
            }
        })
    }

    /// Returns whether or not the current script stack frame is a sourced script.
    pub fn in_sourced_script(&self) -> bool {
        self.iter_script_calls()
            .next()
            .is_some_and(|call| matches!(call.call_type, ScriptCallType::Source))
    }

    /// Returns the current depth of function calls in the call stack.
    pub const fn function_call_depth(&self) -> usize {
        self.func_call_depth
    }

    /// Returns the current depth of sourced script calls in the call stack.
    pub const fn script_source_depth(&self) -> usize {
        self.script_source_depth
    }

    /// Returns how many texts of commands are being run in one another.
    pub(crate) const fn text_depth(&self) -> usize {
        self.text_depth
    }

    /// Returns how many texts of any kind are being run in one another: those of commands and
    /// substitutions, sourced files and traps' handlers. `set -x` shows it.
    pub(crate) fn nesting(&self) -> usize {
        self.at_exit.map_or_else(
            || self.depths(),
            |(depths, shown)| shown + self.depths().saturating_sub(depths),
        )
    }

    /// Returns how many texts, sourced files and handlers the shell is in, in one another.
    const fn depths(&self) -> usize {
        self.text_depth + self.script_source_depth + self.handler_depth
    }

    /// Returns whether what runs is a text within another, as what `eval` runs, a sourced file or a
    /// trap's handler is.
    pub(crate) fn is_in_text(&self) -> bool {
        self.text_depth > 0 || self.in_sourced_script() || self.is_in_trap_handler()
    }

    /// Returns whether the given trap signal is currently being handled
    /// (i.e., there is an active frame on the stack for this signal).
    pub fn is_trap_signal_active(&self, signal: traps::TrapSignal) -> bool {
        self.active_trap_signals.contains(&signal)
    }

    /// Returns whether the shell is running a trap's handler.
    pub(crate) fn is_in_trap_handler(&self) -> bool {
        !self.active_trap_signals.is_empty()
    }

    /// Clears the set of active trap signals. This should be called when
    /// creating subshells so they start with fresh trap execution state
    /// independent of the parent shell's currently-executing traps.
    pub fn clear_active_trap_signals(&mut self) {
        self.active_trap_signals.clear();
    }

    /// Returns whether the given trap signal is currently suppressed.
    pub const fn is_trap_delivery_suppressed(&self) -> bool {
        self.trap_delivery_suppress_count > 0
    }

    /// Acquires a block on trap delivery, preventing traps from being delivered until
    /// the block is released. Multiple blocks may be acquired, and trap delivery will
    /// remain suppressed until all blocks have been released.
    pub const fn acquire_trap_delivery_block(&mut self) {
        self.trap_delivery_suppress_count += 1;
    }

    /// Releases a block on trap delivery; note that trap delivery will remain
    /// suppressed until all blocks have been released.
    pub const fn release_trap_delivery_block(&mut self) {
        self.trap_delivery_suppress_count = self.trap_delivery_suppress_count.saturating_sub(1);
    }

    /// Returns whether or not the shell is actively executing in a shell function.
    pub const fn in_function(&self) -> bool {
        self.func_call_depth > 0
    }

    /// Returns the stack as an `EXIT` trap has it that runs once the functions on it are left: they
    /// are still shown, but nothing is in them any more.
    pub(crate) fn left(&self) -> Self {
        Self {
            func_call_depth: 0,
            ..self.clone()
        }
    }

    /// Returns the current depth of the call stack.
    pub fn depth(&self) -> usize {
        self.frames.len()
    }

    /// Returns whether or not the call stack is empty.
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Returns an iterator over the call frames, starting from the most
    /// recent.
    pub fn iter(&self) -> impl Iterator<Item = &Frame> {
        self.frames.iter().map(|frame| &**frame)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::SourceInfo;
    use pretty_assertions::assert_matches;

    #[test]
    fn test_call_stack_new() {
        let stack = CallStack::new();
        assert!(stack.is_empty());
        assert_eq!(stack.depth(), 0);
    }

    #[test]
    fn test_call_stack_default() {
        let stack = CallStack::default();
        assert!(stack.is_empty());
        assert_eq!(stack.depth(), 0);
    }

    #[test]
    fn test_call_stack_push_pop() {
        let mut stack = CallStack::new();

        stack.push_script(
            ScriptCallType::Source,
            &SourceInfo::from(PathBuf::from("script1.sh")),
            vec![],
        );
        assert!(!stack.is_empty());
        assert_eq!(stack.depth(), 1);

        stack.push_script(
            ScriptCallType::Run,
            &SourceInfo::from(PathBuf::from("script2.sh")),
            vec![],
        );
        assert_eq!(stack.depth(), 2);

        let frame = stack.pop().unwrap();
        assert_matches!(
            frame.frame_type,
            FrameType::Script(ScriptCall {
                call_type: ScriptCallType::Run,
                source_info: SourceInfo {
                    source: file_path,
                    ..
                },
            }) if &file_path == "script2.sh"
        );
        assert_eq!(stack.depth(), 1);

        let frame = stack.pop().unwrap();
        assert_matches!(
            frame.frame_type,
            FrameType::Script(ScriptCall {
                call_type: ScriptCallType::Source,
                source_info: SourceInfo {
                    source: file_path,
                    ..
                },
            }) if &file_path == "script1.sh"
        );
        assert_eq!(stack.depth(), 0);
        assert!(stack.is_empty());
    }

    #[test]
    fn test_call_stack_pop_empty() {
        let mut stack = CallStack::new();
        assert!(stack.pop().is_none());
    }

    #[test]
    fn test_in_sourced_script() {
        let mut stack = CallStack::new();
        assert!(!stack.in_sourced_script());

        stack.push_script(
            ScriptCallType::Run,
            &SourceInfo::from(PathBuf::from("script1.sh")),
            vec![],
        );
        assert!(!stack.in_sourced_script());

        stack.push_script(
            ScriptCallType::Source,
            &SourceInfo::from(PathBuf::from("script2.sh")),
            vec![],
        );
        assert!(stack.in_sourced_script());

        stack.pop();
        assert!(!stack.in_sourced_script());
    }

    #[test]
    fn test_call_stack_iter() {
        let mut stack = CallStack::new();
        stack.push_script(
            ScriptCallType::Source,
            &SourceInfo::from(PathBuf::from("script1.sh")),
            vec![],
        );
        stack.push_script(
            ScriptCallType::Run,
            &SourceInfo::from(PathBuf::from("script2.sh")),
            vec![],
        );
        stack.push_script(
            ScriptCallType::Source,
            &SourceInfo::from(PathBuf::from("script3.sh")),
            vec![],
        );

        let frames: Vec<_> = stack.iter().collect();
        assert_eq!(frames.len(), 3);
        assert_matches!(&frames[0].frame_type, FrameType::Script(ScriptCall { source_info: SourceInfo { source: file_path, .. }, .. }) if file_path == "script3.sh");
        assert_matches!(&frames[1].frame_type, FrameType::Script(ScriptCall { source_info: SourceInfo { source: file_path, .. }, .. }) if file_path == "script2.sh");
        assert_matches!(&frames[2].frame_type, FrameType::Script(ScriptCall { source_info: SourceInfo { source: file_path, .. }, .. }) if file_path == "script1.sh");
    }
}
