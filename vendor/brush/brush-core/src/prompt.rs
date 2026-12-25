use crate::{
    ExecutionParameters, error, expansion, extensions,
    shell::Shell,
    sys::{self, users},
    wellknownvars::{BASH_MAJOR, BASH_MINOR, BASH_PATCH},
};
use brush_parser::prompt::PromptPiece;
use std::path::Path;

pub(crate) async fn expand_prompt(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    spec: &str,
) -> Result<String, error::Error> {
    // Parse the prompt spec into its pieces.
    let prompt_pieces = parse_prompt(spec)?;

    // Now, render each piece.
    let mut formatted_prompt = String::new();
    let expand = shell.options().expand_prompt_strings;
    for piece in prompt_pieces {
        // When further expansion is enabled, we scope expansion to source text from
        // the original prompt spec. That also includes handling `\\`, which escapes
        // what follows it, and `\044`, which stands for a `$` that expands.
        let apply_quoting = expand
            && !matches!(
                piece,
                PromptPiece::Literal(_)
                    | PromptPiece::EscapedSequence(_)
                    | PromptPiece::Backslash
                    | PromptPiece::AsciiCharacter(_)
            );

        let formatted_piece = format_prompt_piece(shell, piece)?;

        if apply_quoting {
            formatted_prompt.push_str(
                &brush_parser::word::DoubleQuotedTextKind::Prompt.quote(&formatted_piece),
            );
        } else {
            formatted_prompt.push_str(&formatted_piece);
        }
    }

    if expand {
        match expansion::basic_expand_prompt_word(shell, params, &formatted_prompt).await {
            Ok(expanded) => formatted_prompt = expanded,
            // As in bash, a prompt that fails to expand (e.g., a bad substitution) is reported
            // and shown as it was before this expansion. It's done here, not in the callers,
            // because every prompt (PS0-PS2, PS4, `${x@P}`) wants it and only here is the
            // unexpanded text at hand.
            Err(err) => {
                let _ = shell.display_error(&mut params.stderr(shell), &err);
            }
        }
    }

    Ok(formatted_prompt)
}

#[cached::macros::cached(max_size = 64, key = "String", convert = r#"{ spec.to_owned() }"#)]
fn parse_prompt(
    spec: &str,
) -> Result<Vec<brush_parser::prompt::PromptPiece>, brush_parser::WordParseError> {
    brush_parser::prompt::parse(spec)
}

fn format_prompt_piece(
    shell: &Shell<impl extensions::ShellExtensions>,
    piece: brush_parser::prompt::PromptPiece,
) -> Result<String, error::Error> {
    let formatted = match piece {
        brush_parser::prompt::PromptPiece::EscapedSequence(s) => s,
        brush_parser::prompt::PromptPiece::Literal(l) => l,
        brush_parser::prompt::PromptPiece::AsciiCharacter(c) => {
            char::from_u32(c).map_or_else(String::new, |c| c.to_string())
        }
        brush_parser::prompt::PromptPiece::Backslash => "\\".to_owned(),
        brush_parser::prompt::PromptPiece::BellCharacter => "\x07".to_owned(),
        brush_parser::prompt::PromptPiece::CarriageReturn => "\r".to_owned(),
        brush_parser::prompt::PromptPiece::CurrentCommandNumber => {
            shell.command_number().to_string()
        }
        brush_parser::prompt::PromptPiece::CurrentHistoryNumber => {
            // It's of the command that is yet to come.
            (shell.history().count() + 1).to_string()
        }
        brush_parser::prompt::PromptPiece::CurrentUser => {
            // As bash says it where the system has no name for the user, as in many containers.
            users::get_current_username().unwrap_or_else(|_| "I have no name!".to_owned())
        }
        brush_parser::prompt::PromptPiece::CurrentWorkingDirectory {
            tilde_replaced,
            basename,
        } => format_current_working_directory(shell, tilde_replaced, basename),
        brush_parser::prompt::PromptPiece::Date(format) => format_date(
            jiff::Timestamp::now().as_second(),
            &shell.time_zone(),
            &format,
        ),
        brush_parser::prompt::PromptPiece::DollarOrPound => {
            if users::is_root() {
                "#".to_owned()
            } else {
                "$".to_owned()
            }
        }
        // NOTE: We mimic bash and convert \[ into \001, a.k.a. RL_PROMPT_START_IGNORE.
        // It will need to get removed before it's actually displayed. While present it
        // also has the important (compatible) side effect of ensuring the text on either
        // side of it is not concatenated together, potentially resulting in incompatible
        // variable expansions. Also, we *only* do this if the shell is interactive.
        brush_parser::prompt::PromptPiece::EndNonPrintingSequence => {
            if shell.options().interactive {
                "\x02".to_owned()
            } else {
                String::new()
            }
        }
        brush_parser::prompt::PromptPiece::EscapeCharacter => "\x1b".to_owned(),
        brush_parser::prompt::PromptPiece::Hostname {
            only_up_to_first_dot,
        } => {
            let hn = sys::network::get_hostname()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            if only_up_to_first_dot && let Some((first, _)) = hn.split_once('.') {
                return Ok(first.to_owned());
            }
            hn
        }
        brush_parser::prompt::PromptPiece::Newline => "\n".to_owned(),
        brush_parser::prompt::PromptPiece::NumberOfManagedJobs => {
            shell.jobs().jobs.len().to_string()
        }
        brush_parser::prompt::PromptPiece::ShellBaseName => {
            if let Some(shell_name) = shell.current_shell_name() {
                Path::new(shell_name.as_ref())
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default()
            } else {
                String::new()
            }
        }
        brush_parser::prompt::PromptPiece::ShellRelease => {
            std::format!("{BASH_MAJOR}.{BASH_MINOR}.{BASH_PATCH}")
        }
        brush_parser::prompt::PromptPiece::ShellVersion => {
            std::format!("{BASH_MAJOR}.{BASH_MINOR}")
        }
        // NOTE: See above note for EndNonPrintingSequence
        brush_parser::prompt::PromptPiece::StartNonPrintingSequence => {
            if shell.options().interactive {
                "\x01".to_owned()
            } else {
                String::new()
            }
        }
        brush_parser::prompt::PromptPiece::TerminalDeviceBaseName => {
            sys::terminal::try_get_terminal_device_path()
                .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_string()))
                .unwrap_or_else(|| "tty".to_owned())
        }
        brush_parser::prompt::PromptPiece::Time(time_fmt) => format_time(
            jiff::Timestamp::now().as_second(),
            &shell.time_zone(),
            &time_fmt,
        ),
    };

    Ok(formatted)
}

fn format_current_working_directory(
    shell: &Shell<impl extensions::ShellExtensions>,
    tilde_replaced: bool,
    basename: bool,
) -> String {
    let mut working_dir_str = crate::rawbytes::path_text(shell.working_dir()).into_owned();

    if tilde_replaced {
        working_dir_str = shell.tilde_shorten(working_dir_str);
    }

    if basename && let Some(filename) = Path::new(&working_dir_str).file_name() {
        working_dir_str = filename.to_string_lossy().to_string();
    }

    // ast-grep-ignore: platform-cfg-outside-sys
    if cfg!(windows) {
        working_dir_str = working_dir_str.replace('\\', "/");
    }

    working_dir_str
}

/// The time as a prompt shows it.
///
/// # Arguments
///
/// * `now` - The time, in seconds since 1970 in UTC.
/// * `zone` - The time zone.
/// * `format` - How the prompt asks for it.
fn format_time(
    now: i64,
    zone: &jiff::tz::TimeZone,
    format: &brush_parser::prompt::PromptTimeFormat,
) -> String {
    let fmt = match format {
        brush_parser::prompt::PromptTimeFormat::TwelveHourAM => "%I:%M %p",
        brush_parser::prompt::PromptTimeFormat::TwelveHourHHMMSS => "%I:%M:%S",
        brush_parser::prompt::PromptTimeFormat::TwentyFourHourHHMM => "%H:%M",
        brush_parser::prompt::PromptTimeFormat::TwentyFourHourHHMMSS => "%H:%M:%S",
    };

    crate::strftime::strftime(fmt, now, zone)
}

/// The date as a prompt shows it.
///
/// # Arguments
///
/// * `now` - The time, in seconds since 1970 in UTC.
/// * `zone` - The time zone.
/// * `format` - How the prompt asks for it.
fn format_date(
    now: i64,
    zone: &jiff::tz::TimeZone,
    format: &brush_parser::prompt::PromptDateFormat,
) -> String {
    let fmt = match format {
        brush_parser::prompt::PromptDateFormat::WeekdayMonthDate => "%a %b %d",
        brush_parser::prompt::PromptDateFormat::Custom(fmt) if fmt.is_empty() => "%X",
        brush_parser::prompt::PromptDateFormat::Custom(fmt) => fmt.as_str(),
    };

    crate::strftime::strftime(fmt, now, zone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_time() {
        // Create a well-known test date/time.
        let dt = "2024-12-25T13:34:56Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_second();

        assert_eq!(
            format_time(
                dt,
                &jiff::tz::TimeZone::UTC,
                &brush_parser::prompt::PromptTimeFormat::TwelveHourAM
            ),
            "01:34 PM"
        );

        assert_eq!(
            format_time(
                dt,
                &jiff::tz::TimeZone::UTC,
                &brush_parser::prompt::PromptTimeFormat::TwentyFourHourHHMMSS
            ),
            "13:34:56"
        );

        assert_eq!(
            format_time(
                dt,
                &jiff::tz::TimeZone::UTC,
                &brush_parser::prompt::PromptTimeFormat::TwelveHourHHMMSS
            ),
            "01:34:56"
        );
    }

    #[test]
    fn test_format_date() {
        // Create a well-known test date/time.
        let dt = "2024-12-25T12:34:56Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_second();

        assert_eq!(
            format_date(
                dt,
                &jiff::tz::TimeZone::UTC,
                &brush_parser::prompt::PromptDateFormat::WeekdayMonthDate
            ),
            "Wed Dec 25"
        );

        assert_eq!(
            format_date(
                dt,
                &jiff::tz::TimeZone::UTC,
                &brush_parser::prompt::PromptDateFormat::Custom(String::from("%Y-%m-%d"))
            ),
            "2024-12-25"
        );

        assert_eq!(
            format_date(
                dt,
                &jiff::tz::TimeZone::UTC,
                &brush_parser::prompt::PromptDateFormat::Custom(String::from(
                    "%Y-%m-%d %H:%M:%S.%f"
                ))
            ),
            "2024-12-25 12:34:56.%f"
        );
    }
}
