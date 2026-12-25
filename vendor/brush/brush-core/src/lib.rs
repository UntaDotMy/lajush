//! Core implementation of the brush shell. Implements the shell's abstraction, its interpreter, and
//! various facilities used internally by the shell.

pub mod aliases;
pub mod arithmetic;
mod braceexpansion;
pub mod builtins;
pub mod callstack;
mod case;
pub mod commands;
pub mod completion;
pub mod elements;
pub mod endings;
pub mod env;
pub mod error;
pub mod escape;
pub mod expansion;
mod extendedtests;
pub mod extensions;
mod filetests;
pub mod functions;
pub mod handed;
pub mod history;
pub mod int_utils;
pub mod interfaces;
mod interp;
mod ioutils;
pub mod jobs;
pub mod keyed;
mod keywords;
pub mod limits;
#[cfg(unix)]
pub mod lone;
mod menu;
pub mod namedoptions;
pub mod openfiles;
pub mod options;
pub mod pathcache;
pub mod pathsearch;
pub mod patterns;
pub mod places;
pub mod processes;
mod procsub;
mod prompt;
mod quick;
pub mod random;
pub mod rawbytes;
pub mod reading;
pub mod regex;
pub mod results;
pub mod scripts;
mod shared;
mod shell;
pub mod signals;
pub mod sourceinfo;
pub mod strftime;
pub mod sys;
pub mod tasks;
pub mod terminal;
pub mod tests;
pub mod timing;
pub mod trace_categories;
pub mod traps;
pub mod variables;
mod wellknownvars;

/// Re-export parser types used in core definitions.
pub mod parser {
    pub use brush_parser::{
        BindingParseError, ParseError, ParserImpl, SourcePosition, SourcePositionOffset,
        SourceSpan, TestCommandParseError, WordParseError, ast,
    };
}

pub use brush_parser::stack;
pub use commands::{CommandArg, ExecutionContext};
pub use error::{BuiltinError, Error, ErrorKind};
pub use extensions::ShellExtensions;
pub use interp::{ExecutionParameters, ProcessGroupPolicy};
pub use parser::{SourcePosition, SourcePositionOffset, SourceSpan};
pub use results::{ExecutionControlFlow, ExecutionExitCode, ExecutionResult, ExecutionSpawnResult};
pub use shell::{
    CreateOptions, ProfileLoadBehavior, RcLoadBehavior, SavedCommandStatus, Shell, ShellBuilder,
    ShellBuilderState, ShellFd, ShellState, descriptor_in, path_in,
};
pub use sourceinfo::SourceInfo;
pub use variables::{ShellValue, ShellVariable};
