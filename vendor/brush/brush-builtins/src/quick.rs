//! The plain uses of builtins that loops are made of, done at once. What isn't one of them is left to
//! the builtin itself.

use std::io::Write;

use brush_core::{
    Error, ExecutionControlFlow, ExecutionExitCode, ExecutionParameters, ExecutionResult, Shell,
    ShellExtensions, arithmetic::Evaluatable as _, env, rawbytes, reading, tests,
};

use crate::{echo, numeric, printf, read};

/// What a builtin comes to, if it was a plain use of it.
type Outcome = Option<Result<ExecutionResult, Error>>;

/// Runs `:`, `true` and `false`.
///
/// # Arguments
///
/// * `_shell` - The shell.
/// * `_params` - The command's parameters.
/// * `words` - The command's words.
#[cfg(any(
    feature = "builtin.colon",
    feature = "builtin.true",
    feature = "builtin.false"
))]
pub(crate) fn nothing<SE: ShellExtensions>(
    _shell: &mut Shell<SE>,
    _params: &ExecutionParameters,
    words: &[String],
) -> Outcome {
    let (name, args) = words.split_first()?;
    if args.first().is_some_and(|arg| arg.starts_with('-')) {
        return None;
    }
    Some(Ok(ExecutionResult::new((name == "false").into())))
}

/// Runs `[` and `test`.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The command's parameters.
/// * `words` - The command's words.
#[cfg(feature = "builtin.test")]
pub(crate) fn test<SE: ShellExtensions>(
    shell: &mut Shell<SE>,
    params: &ExecutionParameters,
    words: &[String],
) -> Outcome {
    let operands = match words {
        [name, operands @ .., last] if name == "[" && last == "]" => operands,
        [name, operands @ ..] if name != "[" => operands,
        _ => return None,
    };
    let holds = tests::eval_quickly(operands, shell, params)?;
    Some(Ok(ExecutionResult::new((!holds).into())))
}

/// Runs `echo`.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The command's parameters.
/// * `words` - The command's words.
#[cfg(feature = "builtin.echo")]
pub(crate) fn echo<SE: ShellExtensions>(
    shell: &mut Shell<SE>,
    params: &ExecutionParameters,
    words: &[String],
) -> Outcome {
    let (_, args) = words.split_first()?;
    let mut stdout = params.try_stdout(shell)?;
    Some(echo::text(args, shell.options()).and_then(|text| {
        stdout.write_all(&text)?;
        stdout.flush()?;
        Ok(ExecutionResult::success())
    }))
}

/// Runs `printf`.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The command's parameters.
/// * `words` - The command's words.
#[cfg(feature = "builtin.printf")]
pub(crate) fn printf<SE: ShellExtensions>(
    shell: &mut Shell<SE>,
    params: &ExecutionParameters,
    words: &[String],
) -> Outcome {
    let (command, args) = words.split_first()?;
    let (variable, args) = match args {
        [option, name, args @ ..] if option == "-v" => (Some(name), args),
        args => (None, args),
    };
    if variable.is_some_and(|name| !env::valid_variable_name(name) || !shell.takes_text(name)) {
        return None;
    }
    let (format, args) = match args {
        [end, format, args @ ..] if end == "--" => (format, args),
        [format, ..] if format.starts_with('-') => return None,
        [format, args @ ..] => (format, args),
        [] => return None,
    };
    printf::print_quickly(shell, params, command, variable, format, args)
}

/// Runs `read` for a line that is there already.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The command's parameters.
/// * `words` - The command's words.
#[cfg(feature = "builtin.read")]
pub(crate) fn read<SE: ShellExtensions>(
    shell: &mut Shell<SE>,
    params: &ExecutionParameters,
    words: &[String],
) -> Outcome {
    let (is_raw, names) = match words {
        [_, option, names @ ..] if option == "-r" => (true, names),
        [_, names @ ..] => (false, names),
        [] => return None,
    };
    let is_fine = |name: &String| env::valid_variable_name(name) && shell.takes_text(name);
    if !names.iter().all(is_fine)
        || names.is_empty() && !shell.takes_text(read::REPLY)
        || shell.signals().has_pending()
        || shell.env_str("TMOUT").is_some()
    {
        return None;
    }
    let input = params.try_stdin(shell)?;
    let ifs = shell.ifs().into_owned();
    if !ifs.is_ascii() {
        return None;
    }
    let counts_bytes = shell.counts_bytes();
    reading::with_line(&input, |line| {
        let is_plain = !line.contains(&0)
            && (is_raw || !line.contains(&b'\\'))
            && (!counts_bytes || line.is_ascii());
        let line = is_plain.then(|| rawbytes::decode(line))?;
        if names.is_empty() {
            shell.set_text(read::REPLY, &line);
        }
        let mut words = read::Words::new(&line, ifs.as_bytes(), names.len());
        for name in names {
            shell.set_text(name, words.next().unwrap_or_default());
        }
        Some(Ok(ExecutionResult::success()))
    })
}

/// Runs `let`.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `_params` - The command's parameters.
/// * `words` - The command's words.
#[cfg(feature = "builtin.let")]
pub(crate) fn let_<SE: ShellExtensions>(
    shell: &mut Shell<SE>,
    _params: &ExecutionParameters,
    words: &[String],
) -> Outcome {
    let (_, args) = words.split_first()?;
    if args.is_empty()
        || args
            .iter()
            .any(|arg| arg.starts_with('-') || arg.contains('['))
    {
        return None;
    }
    let read = |arg: &String| brush_parser::arithmetic::parse(arg).ok();
    let exprs = args.iter().map(read).collect::<Option<Vec<_>>>()?;
    let mut last = 0;
    for (expr, arg) in exprs.iter().zip(args) {
        match expr.eval(shell) {
            Ok(value) => last = value,
            Err(error) => return Some(Err(error.within(arg).into())),
        }
    }
    Some(Ok(ExecutionResult::new((last == 0).into())))
}

/// Runs `shift`.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `_params` - The command's parameters.
/// * `words` - The command's words.
#[cfg(feature = "builtin.shift")]
pub(crate) fn shift<SE: ShellExtensions>(
    shell: &mut Shell<SE>,
    _params: &ExecutionParameters,
    words: &[String],
) -> Outcome {
    let count = match words {
        [_] => 1,
        [_, count] => numeric::count(count)?,
        _ => return None,
    };
    let args = shell.current_shell_args_mut();
    if count > args.len() {
        return None;
    }
    args.drain(..count);
    Some(Ok(ExecutionResult::success()))
}

/// Runs `return`.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `_params` - The command's parameters.
/// * `words` - The command's words.
#[cfg(feature = "builtin.return")]
pub(crate) fn return_<SE: ShellExtensions>(
    shell: &mut Shell<SE>,
    _params: &ExecutionParameters,
    words: &[String],
) -> Outcome {
    let operand = match words {
        [_] => numeric::Operand::None,
        [_, number] => numeric::Operand::Number(numeric::whole(number)?),
        _ => return None,
    };
    if !(shell.in_function() || shell.in_sourced_script()) {
        return None;
    }
    let mut result = operand.status(shell);
    shell.note_return();
    result.next_control_flow = ExecutionControlFlow::ReturnFromFunctionOrScript;
    Some(Ok(result))
}

/// Runs `break` and `continue`.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `_params` - The command's parameters.
/// * `words` - The command's words.
#[cfg(any(feature = "builtin.break", feature = "builtin.continue"))]
pub(crate) fn leave_loop<SE: ShellExtensions>(
    shell: &mut Shell<SE>,
    _params: &ExecutionParameters,
    words: &[String],
) -> Outcome {
    let (name, count) = match words {
        [name] => (name, 1),
        [name, count] => (name, numeric::count(count)?),
        _ => return None,
    };
    let levels = count.min(shell.loop_depth()).checked_sub(1)?;
    let mut result = ExecutionResult::from(ExecutionExitCode::Success);
    result.next_control_flow = if name == "break" {
        ExecutionControlFlow::BreakLoop { levels }
    } else {
        ExecutionControlFlow::ContinueLoop { levels }
    };
    Some(Ok(result))
}
