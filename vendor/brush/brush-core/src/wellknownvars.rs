use std::path::PathBuf;

use rand::RngExt as _;

use crate::shell::ShellState;
use crate::variables::ShellValueUnsetType;
use crate::{Shell, ShellValue, ShellVariable, error, extensions, namedoptions, sys, variables};

pub(crate) const BASH_MAJOR: u32 = 5;
pub(crate) const BASH_MINOR: u32 = 2;
pub(crate) const BASH_PATCH: u32 = 37;
const BASH_BUILD: u32 = 1;
const BASH_RELEASE: &str = "release";
const BASH_MACHINE: &str = if cfg!(windows) {
    // As Git's bash has it, whose names for ARM are those of the x64 programs it runs.
    if cfg!(target_arch = "aarch64") {
        "aarch64-pc-msys"
    } else {
        "x86_64-pc-msys"
    }
} else if cfg!(target_arch = "aarch64") {
    "aarch64-unknown-linux-gnu"
} else {
    "x86_64-pc-linux-gnu"
};

const DEFAULT_LINENO: usize = 1;

/// The variables that are what the environment says, where it says anything, and like any others
/// then. Otherwise they're the shell's own.
const GIVEN: [&str; 16] = [
    "BASH_ALIASES",
    "BASH_ARGC",
    "BASH_ARGV",
    "BASH_CMDS",
    "BASH_LINENO",
    "BASH_SOURCE",
    "DIRSTACK",
    "EUID",
    "FUNCNAME",
    "GROUPS",
    "HOSTNAME",
    "HOSTTYPE",
    "MACHTYPE",
    "OSTYPE",
    "PIPESTATUS",
    "UID",
];

/// The variables that programs get as the shell has them, if the environment had them.
const HANDED_ON: [&str; 10] = [
    "BASH",
    "BASHOPTS",
    "BASH_EXECUTION_STRING",
    "BASH_VERSION",
    "IFS",
    "OPTERR",
    "OPTIND",
    "PS4",
    "SECONDS",
    "SHELLOPTS",
];

/// At least as many variables as a shell has of its own.
const OWN_VARIABLES: usize = 64;

/// The level that no shell reaches.
const MOST_LEVELS: i32 = 1000;

/// Inherit environment variables from the host process into the shell's environment.
///
/// # Arguments
///
/// * `shell` - The shell instance to inherit environment variables into.
pub(crate) fn inherit_env_vars(
    shell: &mut Shell<impl extensions::ShellExtensions>,
) -> Result<(), error::Error> {
    let is_interactive = shell.options().interactive;
    let given = sys::env::get_host_env_vars();
    shell
        .env_mut()
        .expect_globals(given.size_hint().0 + OWN_VARIABLES);
    for (k, v) in given {
        // See if it's a function exported by an ancestor process.
        if let Some(func_name) = k.strip_prefix("BASH_FUNC_")
            && let Some(func_name) = func_name.strip_suffix("%%")
            && v.starts_with("() {")
        {
            if import_func(shell, func_name, &v)? {
                continue;
            }
            // As in bash, programs get it as it was.
            say_at_start(
                shell,
                format_args!("error importing function definition for `{func_name}'"),
            );
        }

        // The folder before this one is one, and only who is there sees a prompt.
        let is_dropped = match &*k {
            "OLDPWD" => !shell.absolute_path(&v).is_dir(),
            "PS1" | "PS2" => !is_interactive,
            _ => false,
        };
        if is_dropped {
            continue;
        }

        let mut var = ShellVariable::new(ShellValue::String(v));
        var.export();
        shell.env_mut().set_global(k, var)?;
    }

    let given = |name: &str| shell.env_str(name).map(std::borrow::Cow::into_owned);
    let (set, shopt) = (given("SHELLOPTS"), given("BASHOPTS"));
    let version = given("BASH_COMPAT");
    if let Some(names) = set {
        follow_given_options(shell, namedoptions::ShellOptionKind::SetO, &names);
    }
    if let Some(names) = shopt {
        follow_given_options(shell, namedoptions::ShellOptionKind::Shopt, &names);
    }
    if let Some(version) = version {
        follow_given_version(shell, &version);
    }

    Ok(())
}

/// Takes a function from the environment, and returns whether it's one.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `name` - The function's name.
/// * `text` - Its definition, from the parentheses on.
fn import_func(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    name: &str,
    text: &str,
) -> Result<bool, error::Error> {
    use brush_parser::ast;

    let text = std::format!("{name} {text}");
    shell.look_for_statuses(&text);
    let command = brush_parser::ProgramReader::new(text.as_bytes())
        .next_command(&shell.parser_options(), None);
    let mut lists = match command {
        Some(Ok(program)) => program.complete_commands,
        Some(Err(error)) => {
            for (line, text) in error.messages() {
                let line = line.unwrap_or(1).saturating_sub(1);
                say_at_start(shell, format_args!("{name}: line {line}: {text}"));
            }
            return Ok(false);
        }
        None => return Ok(false),
    };
    let first = lists.first_mut().map(|list| list.0.as_mut_slice());
    if let Some([ast::CompoundListItem(list, ast::SeparatorOperator::Sequence)]) = first
        && list.additional.is_empty()
        && let [ast::Command::Function(function)] = list.first.seq.as_slice()
        && !text.trim_end().ends_with(';')
    {
        let function = function.clone();
        shell.define_func(name, function, &crate::SourceInfo::default())?;
        if let Some(function) = shell.func_mut(name) {
            function.export();
            return Ok(true);
        }
    }
    say_at_start(
        shell,
        format_args!("warning: {name}: ignoring function definition attempt"),
    );
    Ok(false)
}

/// Says something about the environment as the shell starts.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `message` - What to say.
fn say_at_start(shell: &Shell<impl extensions::ShellExtensions>, message: std::fmt::Arguments<'_>) {
    use std::io::Write as _;

    let name = shell.current_shell_name().unwrap_or_default();
    let _ = shell
        .stderr()
        .write_all(std::format!("{name}: {message}\n").as_bytes());
}

/// Sets a variable of the shell's own as it starts, unless the environment has the last word on it.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `name` - The variable's name.
/// * `var` - The variable.
pub(crate) fn set_own(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    name: &str,
    mut var: ShellVariable,
) -> Result<(), error::Error> {
    let given = shell.env().get(name).map(|(_, given)| given);
    if let Some(given) = given.filter(|given| given.is_exported()) {
        if GIVEN.contains(&name) {
            return Ok(());
        }
        if name == "SECONDS" {
            let start = given.text().and_then(|text| text.parse().ok());
            shell.restart_stopwatch(start.unwrap_or_default());
        }
        if HANDED_ON.contains(&name) {
            var.export();
        }
    }
    shell.env_mut().set_global(name, var)
}

/// Returns the number that a text is, in 32 bits as bash counts levels, or 0 if it's none.
///
/// # Arguments
///
/// * `text` - The text, maybe with blanks around it.
#[expect(clippy::cast_possible_truncation)]
pub(crate) fn number(text: &str) -> i32 {
    let text = text.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b');
    text.parse::<i64>().unwrap_or_default() as i32
}

/// Returns the level (`SHLVL`) that a shell or a program is at.
///
/// # Arguments
///
/// * `shell` - The shell, which says so if that's one too many.
/// * `text` - The level that it counts from. Anything else but a number is none.
/// * `change` - How far it is from that one.
pub(crate) fn level(
    shell: &Shell<impl extensions::ShellExtensions>,
    text: &str,
    change: i32,
) -> i32 {
    let level = number(text).wrapping_add(change).max(0);
    if level < MOST_LEVELS {
        return level;
    }
    say_at_start(
        shell,
        format_args!("warning: shell level ({level}) too high, resetting to 1"),
    );
    1
}

/// Has the working directory go by the name that the environment gives it, if that's one of its
/// names: the path that led there may have symbolic links in it.
///
/// # Arguments
///
/// * `shell` - The shell.
pub(crate) fn keep_name_of_working_dir(shell: &mut Shell<impl extensions::ShellExtensions>) {
    let Some(given) = shell.env_str("PWD") else {
        return;
    };
    let given = PathBuf::from(crate::rawbytes::to_os(&given).into_owned());
    if given != shell.working_dir()
        && let Some(dir) = sys::fs::same_dir_by_name(&given, shell.working_dir())
    {
        *shell.working_dir_mut() = dir;
    }
}

/// Turns on the options that the environment asks for.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `kind` - Whether they're those of `set -o` or of `shopt`.
/// * `names` - Their names, with a `:` between them.
fn follow_given_options(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    kind: namedoptions::ShellOptionKind,
    names: &str,
) {
    let is_set = matches!(kind, namedoptions::ShellOptionKind::SetO);
    let known = namedoptions::options(kind);
    for name in names.split(':').filter(|name| !name.is_empty()) {
        match known.get(name) {
            // What these say is so or not, whatever anyone asks for.
            Some(_) if matches!(name, "login_shell" | "restricted_shell") => (),
            Some(option) => option.set(shell.options_mut(), true),
            None if is_set => {
                say_at_start(shell, format_args!("line 0: {name}: invalid option name"));
            }
            None => (),
        }
    }
}

/// Has the shell be like an older one in the ways that the environment asks for.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `version` - Which one, as `4.4` or `44`.
fn follow_given_version(shell: &mut Shell<impl extensions::ShellExtensions>, version: &str) {
    let digits: String = version.chars().filter(|c| *c != '.').collect();
    let is_known = version.len() <= digits.len() + 1
        && digits.len() == 2
        && digits
            .parse::<u32>()
            .is_ok_and(|number| (31..=BASH_MAJOR * 10 + BASH_MINOR).contains(&number));
    if is_known {
        let known = namedoptions::options(namedoptions::ShellOptionKind::Shopt);
        if let Some(option) = known.get(&std::format!("compat{digits}")) {
            option.set(shell.options_mut(), true);
        }
    } else if !version.is_empty() {
        say_at_start(
            shell,
            format_args!("BASH_COMPAT: {version}: compatibility value out of range"),
        );
    }
}

#[expect(clippy::too_many_lines)]
pub(crate) fn init_well_known_vars(
    shell: &mut Shell<impl extensions::ShellExtensions>,
) -> Result<(), error::Error> {
    let shell_version = shell.version().map(ToString::to_string);
    set_own(
        shell,
        "BRUSH_VERSION",
        ShellVariable::new(shell_version.unwrap_or_default()),
    )?;

    // BASH
    if let Some(shell_name) = shell.current_shell_name().map(|s| s.to_string()) {
        set_own(shell, "BASH", ShellVariable::new(shell_name.clone()))?;
        // Initialize $_ to the shell name ($0), unless the shell inherited one: as
        // in bash, that one stays exported until $_ is next updated.
        if shell.env_str("_").is_none() {
            shell.update_last_arg_variable(Some(shell_name));
        }
    }

    // BASHOPTS
    let mut bashopts_var = ShellVariable::new(ShellValue::Dynamic {
        array_type: ShellValueUnsetType::Untyped,
        getter: |shell| shell.options().shopt_optstr().into(),
        setter: |_, _, _| (),
    });
    bashopts_var.set_readonly();
    set_own(shell, "BASHOPTS", bashopts_var)?;

    // BASHPID
    #[cfg(not(target_family = "wasm"))] // ast-grep-ignore: platform-cfg-outside-sys
    {
        let mut bashpid_var = ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::Untyped,
            getter: |shell| shell.process_id().to_string().into(),
            setter: |_, _, _| (),
        });
        bashpid_var.treat_as_integer();
        set_own(shell, "BASHPID", bashpid_var)?;
    }

    // BASH_COMMAND
    set_own(
        shell,
        "BASH_COMMAND",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::Untyped,
            getter: |shell| {
                let text = brush_parser::normalized(shell.command_text());
                text.into_owned().into()
            },
            setter: |_, _, _| (),
        }),
    )?;

    // BASH_ALIASES
    set_own(
        shell,
        "BASH_ALIASES",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::AssociativeArray,
            getter: |shell| ShellValue::AssociativeArray(shell.aliases().to_elements()),
            setter: |shell, name, value| {
                if let Some(name) = name {
                    shell
                        .aliases_mut()
                        .insert(name.to_owned(), value.to_owned());
                }
            },
        }),
    )?;

    // BASH_ARGC
    set_own(
        shell,
        "BASH_ARGC",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::IndexedArray,
            getter: |shell| get_bash_argc_value(shell),
            setter: |_, _, _| (),
        }),
    )?;

    // BASH_ARGV
    set_own(
        shell,
        "BASH_ARGV",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::IndexedArray,
            getter: |shell| get_bash_argv_value(shell),
            setter: |_, _, _| (),
        }),
    )?;

    // BASH_ARGV0
    if let Some(name) = shell.env_str("BASH_ARGV0").map(|name| name.into_owned()) {
        shell.set_current_shell_name(name);
    }
    set_own(
        shell,
        "BASH_ARGV0",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::Untyped,
            getter: |shell| {
                let argv0 = shell.current_shell_name().unwrap_or_default();
                argv0.to_string().into()
            },
            setter: |shell, _, value| shell.set_current_shell_name(value.to_owned()),
        }),
    )?;

    set_own(
        shell,
        "BASH_CMDS",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::AssociativeArray,
            getter: |shell| {
                let known = shell.known_programs().unwrap_or_default();
                ShellValue::AssociativeArray(known.to_elements())
            },
            setter: |shell, name, value| {
                if let Some(name) = name {
                    shell.program_location_cache_mut().set(name, value.into());
                }
            },
        }),
    )?;

    // BASH_LINENO
    set_own(
        shell,
        "BASH_LINENO",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::IndexedArray,
            getter: |shell| get_bash_lineno_value(shell),
            setter: |_, _, _| (),
        }),
    )?;

    // BASH_SOURCE
    set_own(
        shell,
        "BASH_SOURCE",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::IndexedArray,
            getter: |shell| get_bash_source_value(shell),
            setter: |_, _, _| (),
        }),
    )?;

    // BASH_SUBSHELL
    set_own(
        shell,
        "BASH_SUBSHELL",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::Untyped,
            getter: |shell| shell.depth().to_string().into(),
            setter: |_, _, _| (),
        }),
    )?;

    // BASH_VERSINFO
    let mut bash_versinfo_var = ShellVariable::new(ShellValue::indexed_array_from_strs(
        [
            BASH_MAJOR.to_string().as_str(),
            BASH_MINOR.to_string().as_str(),
            BASH_PATCH.to_string().as_str(),
            BASH_BUILD.to_string().as_str(),
            BASH_RELEASE,
            BASH_MACHINE,
        ]
        .as_slice(),
    ));
    bash_versinfo_var.set_readonly();
    set_own(shell, "BASH_VERSINFO", bash_versinfo_var)?;

    // BASH_VERSION
    // This is the Bash interface version. See BRUSH_VERSION for its implementation version.
    set_own(
        shell,
        "BASH_VERSION",
        ShellVariable::new(std::format!(
            "{BASH_MAJOR}.{BASH_MINOR}.{BASH_PATCH}({BASH_BUILD})-{BASH_RELEASE}"
        )),
    )?;

    // COMP_WORDBREAKS
    let breaks_hosts = shell.options().enable_hostname_completion;
    let default_comp_wordbreaks = if breaks_hosts {
        " \t\n\"'@><=;|&(:"
    } else {
        " \t\n\"'><=;|&(:"
    };

    set_own(
        shell,
        "COMP_WORDBREAKS",
        ShellVariable::new(default_comp_wordbreaks),
    )?;

    // DIRSTACK
    set_own(
        shell,
        "DIRSTACK",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::IndexedArray,
            getter: |shell| {
                let below = shell.directory_stack().iter().rev();
                std::iter::once(shell.working_dir())
                    .chain(below.map(std::path::PathBuf::as_path))
                    .map(|p| crate::rawbytes::path_text(p).into_owned())
                    .collect::<Vec<_>>()
                    .into()
            },
            setter: |shell, index, value| {
                let index = index.unwrap_or("0").parse::<usize>().unwrap_or(0);
                let stack = shell.directory_stack_mut();
                // The first is the working directory, which only `cd` changes.
                if index > 0
                    && let Some(place) = stack.len().checked_sub(index)
                {
                    stack[place] = value.into();
                }
            },
        }),
    )?;

    // EPOCHREALTIME
    set_own(
        shell,
        "EPOCHREALTIME",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::Untyped,
            getter: |_shell| {
                let now = std::time::SystemTime::now();
                let since_epoch = now
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
                // Match bash: seconds with exactly six fractional (microsecond) digits,
                // zero-padded. Tools strip the dot and do integer math on the result
                // (atuin computes command durations this way), so the width must be fixed.
                std::format!(
                    "{}.{:06}",
                    since_epoch.as_secs(),
                    since_epoch.subsec_micros()
                )
                .into()
            },
            setter: |_, _, _| (),
        }),
    )?;

    // EPOCHSECONDS
    set_own(
        shell,
        "EPOCHSECONDS",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::Untyped,
            getter: |_shell| {
                let now = std::time::SystemTime::now();
                let since_epoch = now
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
                since_epoch.as_secs().to_string().into()
            },
            setter: |_, _, _| (),
        }),
    )?;

    // EUID
    if let Ok(euid) = sys::users::get_effective_uid() {
        let mut euid_var = ShellVariable::new(ShellValue::String(format!("{euid}")));
        euid_var.treat_as_integer().set_readonly();
        set_own(shell, "EUID", euid_var)?;
    }

    // FUNCNAME
    set_own(
        shell,
        "FUNCNAME",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::IndexedArray,
            getter: |shell| get_funcname_value(shell),
            setter: |_, _, _| (),
        }),
    )?;

    // GROUPS
    // N.B. We could compute this up front, but we choose to make it dynamic so that we
    // don't have to make costly system calls if the user never accesses it.
    set_own(
        shell,
        "GROUPS",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::IndexedArray,
            getter: |_shell| {
                let groups = get_current_user_gids();
                ShellValue::indexed_array_from_strings(
                    groups.into_iter().map(|gid| gid.to_string()),
                )
            },
            setter: |_, _, _| (),
        }),
    )?;

    // HISTCMD
    let mut histcmd_var = ShellVariable::new(ShellValue::Dynamic {
        array_type: ShellValueUnsetType::Untyped,
        getter: |shell| {
            let count = if shell.options().enable_command_history {
                shell.history().count()
            } else {
                0
            };
            count.to_string().into()
        },
        setter: |_, _, _| (),
    });
    histcmd_var.treat_as_integer();
    set_own(shell, "HISTCMD", histcmd_var)?;

    // HISTFILE (if not already set), which only an interactive shell has
    if shell.options().interactive
        && !shell.env().is_set("HISTFILE")
        && let Some(home_dir) = shell.home_dir()
    {
        let histfile = home_dir.join(".bash_history");
        set_own(
            shell,
            "HISTFILE",
            ShellVariable::new(ShellValue::String(histfile.to_string_lossy().to_string())),
        )?;
    }

    // HOSTNAME
    set_own(
        shell,
        "HOSTNAME",
        ShellVariable::new(
            sys::network::get_hostname()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string(),
        ),
    )?;

    // HOSTTYPE
    set_own(
        shell,
        "HOSTTYPE",
        ShellVariable::new(std::env::consts::ARCH.to_string()),
    )?;

    // IFS
    set_own(shell, "IFS", ShellVariable::new(" \t\n"))?;

    // LINENO
    set_own(
        shell,
        "LINENO",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::Untyped,
            getter: |shell| get_lineno(shell).to_string().into(),
            setter: |_, _, _| (),
        }),
    )?;

    // MACHTYPE
    set_own(shell, "MACHTYPE", ShellVariable::new(BASH_MACHINE))?;

    // OLDPWD (initialization)
    if !shell.env().is_set("OLDPWD") {
        let mut oldpwd_var =
            ShellVariable::new(ShellValue::Unset(variables::ShellValueUnsetType::Untyped));
        oldpwd_var.export();
        set_own(shell, "OLDPWD", oldpwd_var)?;
    }

    // OPTERR
    set_own(shell, "OPTERR", ShellVariable::new("1"))?;

    // OPTIND
    let mut optind_var = ShellVariable::new("1");
    optind_var.treat_as_integer();
    set_own(shell, "OPTIND", optind_var)?;

    // OSTYPE
    // Match bash's conventional OSTYPE on each platform so that shell scripts
    // branching on `[[ $OSTYPE == darwin* ]]` / `linux-gnu*` etc. (Homebrew
    // shellenv, nvm, asdf, ...) take the expected path. Real bash includes a
    // kernel-version suffix on macOS/BSDs (e.g. `darwin24`); we omit the
    // suffix for now since the common patterns all use prefix matching. On Windows it's that of
    // Git's bash, which scripts look for there (`msys*`).
    let os_type = match std::env::consts::OS {
        "linux" => "linux-gnu",
        "android" => "linux-android",
        "macos" | "ios" | "tvos" | "watchos" | "visionos" => "darwin",
        "freebsd" => "freebsd",
        "netbsd" => "netbsd",
        "openbsd" => "openbsd",
        "dragonfly" => "dragonfly",
        "solaris" | "illumos" => "solaris",
        "windows" => "msys",
        _ => "unknown",
    };
    set_own(shell, "OSTYPE", ShellVariable::new(os_type))?;

    // PATH (if not already set)
    if !shell.env().is_set("PATH") {
        let default_path_str = std::env::join_paths(sys::fs::get_default_executable_search_paths())
            .unwrap_or_else(|_| PathBuf::from("").into());
        set_own(shell, "PATH", ShellVariable::new(default_path_str))?;
    }

    // PIPESTATUS
    // TODO(well-known-vars): Investigate what happens if this gets unset.
    // TODO(well-known-vars): Investigate if this needs to be saved/preserved across prompt display.
    set_own(
        shell,
        "PIPESTATUS",
        ShellVariable::new(ShellValue::Dynamic {
            array_type: ShellValueUnsetType::IndexedArray,
            getter: |shell| {
                ShellValue::indexed_array_from_strings(
                    shell.last_pipeline_statuses().iter().map(|s| s.to_string()),
                )
            },
            setter: |_, _, _| (),
        }),
    )?;

    // PPID
    if let Some(ppid) = sys::terminal::get_parent_process_id() {
        let mut ppid_var = ShellVariable::new(ppid.to_string());
        ppid_var.treat_as_integer().set_readonly();
        set_own(shell, "PPID", ppid_var)?;
    }

    // RANDOM
    let mut random_var = ShellVariable::new(ShellValue::Dynamic {
        array_type: ShellValueUnsetType::Untyped,
        getter: get_random_value,
        setter: |shell, _, value| {
            let seed = value.parse::<i64>().unwrap_or(0);
            let bytes = seed.to_le_bytes();
            let seed = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            shell.random().restart(seed);
        },
    });
    random_var.treat_as_integer();
    set_own(shell, "RANDOM", random_var)?;

    // SECONDS
    let mut seconds_var = ShellVariable::new(ShellValue::Dynamic {
        array_type: ShellValueUnsetType::Untyped,
        getter: |shell| {
            let now = std::time::SystemTime::now();
            let since_last = now
                .duration_since(shell.last_stopwatch_time())
                .unwrap_or_default();
            let since_last = i64::try_from(since_last.as_secs()).unwrap_or(i64::MAX);
            let total_seconds = shell.last_stopwatch_offset().saturating_add(since_last);
            total_seconds.to_string().into()
        },
        setter: |shell, _, value| shell.restart_stopwatch(value.parse().unwrap_or(0)),
    });
    seconds_var.treat_as_integer();
    set_own(shell, "SECONDS", seconds_var)?;

    // SHELL (if not already set)
    if !shell.env().is_set("SHELL") {
        // Per docs, this should be the user's default login shell -- not the current shell.
        if let Some(default_shell) = sys::users::get_current_user_default_shell() {
            set_own(
                shell,
                "SHELL",
                ShellVariable::new(crate::rawbytes::path_text(&default_shell).into_owned()),
            )?;
        }
    }

    // SHELLOPTS
    let mut shellopts_var = ShellVariable::new(ShellValue::Dynamic {
        array_type: ShellValueUnsetType::Untyped,
        getter: |shell| shell.options().seto_optstr().into(),
        setter: |_, _, _| (),
    });
    shellopts_var.set_readonly();
    set_own(shell, "SHELLOPTS", shellopts_var)?;

    // SHLVL
    let given = shell.env_str("SHLVL").unwrap_or_default();
    let mut shlvl_var = ShellVariable::new(level(shell, &given, 1).to_string());
    shlvl_var.export();
    set_own(shell, "SHLVL", shlvl_var)?;

    // SRANDOM
    let mut random_var = ShellVariable::new(ShellValue::Dynamic {
        array_type: ShellValueUnsetType::Untyped,
        getter: get_srandom_value,
        setter: |_, _, _| (),
    });
    random_var.treat_as_integer();
    set_own(shell, "SRANDOM", random_var)?;

    // PS1 / PS2
    if shell.options().interactive {
        if !shell.env().is_set("PS1") {
            set_own(shell, "PS1", ShellVariable::new(r"\s-\v\$ "))?;
        }

        if !shell.env().is_set("PS2") {
            set_own(shell, "PS2", ShellVariable::new("> "))?;
        }
    }

    // PS4, which could hold commands: a shell of the superuser's doesn't take it from others.
    let is_superuser = sys::users::get_effective_uid().is_ok_and(|uid| uid == 0);
    if is_superuser || !shell.env().is_set("PS4") {
        set_own(shell, "PS4", ShellVariable::new("+ "))?;
    }

    // TERM (if not already set)
    if !shell.env().is_set("TERM") {
        set_own(shell, "TERM", ShellVariable::new("dumb"))?;
    }

    //
    // PWD
    //
    // Reflect our actual working directory. There's a chance
    // we inherited an out-of-sync version of the variable. Future updates
    // will be handled by set_working_dir().
    //
    let pwd = crate::rawbytes::path_text(shell.working_dir()).into_owned();
    let mut pwd_var = ShellVariable::new(pwd);
    pwd_var.export();
    set_own(shell, "PWD", pwd_var)?;

    // UID
    if let Ok(uid) = sys::users::get_current_uid() {
        let mut uid_var = ShellVariable::new(ShellValue::String(format!("{uid}")));
        uid_var.treat_as_integer().set_readonly();
        set_own(shell, "UID", uid_var)?;
    }

    Ok(())
}

/// Returns a list of the current user's group IDs, with the user's own at the front.
fn get_current_user_gids() -> Vec<u32> {
    let mut groups = sys::users::get_user_group_ids().unwrap_or_default();

    if let Ok(gid) = sys::users::get_current_gid() {
        match groups.iter().position(|&group| group == gid) {
            Some(index) => groups.swap(0, index),
            None => groups.insert(0, gid),
        }
    }

    groups
}

fn get_random_value(shell: &dyn ShellState) -> ShellValue {
    shell.random().next_number().to_string().into()
}

fn get_srandom_value(_shell: &dyn ShellState) -> ShellValue {
    let mut rng = rand::rng();
    let num: u32 = rng.random();
    let str = num.to_string();
    str.into()
}

/// The value of `FUNCNAME`: the functions and scripts being run, while there's a function.
fn get_funcname_value(shell: &dyn ShellState) -> variables::ShellValue {
    let stack = shell.call_stack();
    if stack.iter_function_calls().next().is_none() {
        return ShellValue::Unset(variables::ShellValueUnsetType::IndexedArray);
    }
    let names = stack.calls().map(|call| call.name.into_owned());
    names.collect::<Vec<_>>().into()
}

/// The value of `BASH_LINENO`: where each of those that `FUNCNAME` would show was called.
fn get_bash_lineno_value(shell: &dyn ShellState) -> variables::ShellValue {
    let lines = shell.call_stack().calls().map(|call| call.line.to_string());
    lines.collect::<Vec<_>>().into()
}

/// The value of `BASH_SOURCE`: where each of those that `FUNCNAME` would show comes from.
fn get_bash_source_value(shell: &dyn ShellState) -> variables::ShellValue {
    let sources = shell
        .call_stack()
        .calls()
        .map(|call| call.source.to_owned());
    sources.collect::<Vec<_>>().into()
}

/// Returns the positional arguments that the given call-stack frame contributes
/// to `BASH_ARGC`/`BASH_ARGV`, or `None` if the frame contributes nothing.
///
/// Even without extended debugging mode, bash tracks script-level frames (the
/// top-level invocation plus `source`/`.` calls); only *function* frames are
/// gated behind extended debugging mode. A sourced script invoked without
/// explicit positional arguments contributes its own name (the path passed to
/// `.`/`source`) as a single argument, matching bash.
fn frame_bash_args(
    frame: &crate::callstack::Frame,
    extdebug: bool,
) -> Option<std::borrow::Cow<'_, [String]>> {
    use std::borrow::Cow;
    match &frame.frame_type {
        crate::callstack::FrameType::Script(call) => {
            if matches!(call.call_type, crate::callstack::ScriptCallType::Source)
                && frame.parameters == crate::callstack::Parameters::Outer
            {
                Some(Cow::Owned(vec![call.name().into_owned()]))
            } else {
                Some(Cow::Borrowed(frame.args.as_slice()))
            }
        }
        crate::callstack::FrameType::CommandString
        | crate::callstack::FrameType::InteractiveSession => {
            Some(Cow::Borrowed(frame.args.as_slice()))
        }
        crate::callstack::FrameType::Function(..) => {
            extdebug.then_some(Cow::Borrowed(frame.args.as_slice()))
        }
        crate::callstack::FrameType::TrapHandler(_) | crate::callstack::FrameType::Eval => None,
    }
}

/// Returns `true` if `BASH_ARGC`/`BASH_ARGV` should report an empty stack.
///
/// Without extended debugging mode, bash leaves these arrays empty whenever a
/// function is active on the call stack.
fn bash_args_suppressed(shell: &dyn ShellState) -> bool {
    !shell.options().enable_debugger && shell.call_stack().in_function()
}

fn get_bash_argc_value(shell: &dyn ShellState) -> variables::ShellValue {
    if bash_args_suppressed(shell) {
        return ShellValue::indexed_array_from_strs(&[]);
    }

    let extdebug = shell.options().enable_debugger;
    shell
        .call_stack()
        .iter()
        .filter_map(|frame| frame_bash_args(frame, extdebug).map(|args| args.len().to_string()))
        .collect::<Vec<_>>()
        .into()
}

fn get_bash_argv_value(shell: &dyn ShellState) -> variables::ShellValue {
    if bash_args_suppressed(shell) {
        return ShellValue::indexed_array_from_strs(&[]);
    }

    let extdebug = shell.options().enable_debugger;
    let mut argv = Vec::new();

    for frame in shell.call_stack().iter() {
        if let Some(args) = frame_bash_args(frame, extdebug) {
            // Push args in reverse order per frame (last arg at lowest index = top of stack)
            argv.extend(args.iter().cloned().rev());
        }
    }

    argv.into()
}

fn get_lineno(shell: &dyn ShellState) -> usize {
    shell
        .call_stack()
        .current_frame()
        .and_then(|frame| frame.current_line())
        .unwrap_or(DEFAULT_LINENO)
}
