//! `basename` and `dirname` built in, as GNU coreutils 9.12 has them, with gnulib's `last_component`, `base_len` and `dir_len`. On Windows a backslash counts as a slash; elsewhere it is part of a name.

use std::io::{self, Write};

use brush_core::ExecutionResult;
use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
use brush_core::commands::{CommandArg, ExecutionContext};
use brush_core::extensions::ShellExtensions;
use brush_core::rawbytes;

use crate::builtin_io::{BROKEN_PIPE_STATUS, describe, gnu_quote, is_separator_byte};
use crate::getopt::{Item, Spec, scan, scan_to_operand};

/// gnulib's `last_component`: where the last component starts (the end when `name` is all slashes).
/// @param name: it.
fn last_component(name: &[u8]) -> usize {
    let mut base = name.iter().take_while(|&&b| is_separator_byte(b)).count();
    let mut last_was_slash = false;
    for (i, &b) in name.iter().enumerate().skip(base) {
        if is_separator_byte(b) {
            last_was_slash = true;
        } else if last_was_slash {
            base = i;
            last_was_slash = false;
        }
    }
    base
}

/// gnulib's `base_len`: the length of `name` without trailing slashes, keeping one.
/// @param name: it.
fn base_len(name: &[u8]) -> usize {
    let mut len = name.len();
    while len > 1 && is_separator_byte(name[len - 1]) {
        len -= 1;
    }
    len
}

/// gnulib's `dir_len`: the length of the directory part of `name`, without the slashes before the last component (0 when there is none).
/// @param name: it.
pub(crate) fn dir_len(name: &[u8]) -> usize {
    let prefix = usize::from(name.first().is_some_and(|&b| is_separator_byte(b)));
    let mut length = last_component(name);
    while prefix < length && is_separator_byte(name[length - 1]) {
        length -= 1;
    }
    length
}

/// `basename NAME [SUFFIX]` for one name: `base_name`, its trailing slashes stripped, then `suffix` removed unless it is all of it.
/// @param name: the name; @param suffix: what to take off its end.
pub(crate) fn base_name<'n>(name: &'n [u8], suffix: Option<&[u8]>) -> &'n [u8] {
    let start = last_component(name);
    let base = if start == name.len() { &name[..base_len(name)] } else { &name[start..start + base_len(&name[start..])] };
    match suffix {
        Some(s) if !base.first().is_some_and(|&b| is_separator_byte(b)) && base.len() > s.len() && base.ends_with(s) => {
            &base[..base.len() - s.len()]
        }
        _ => base,
    }
}

const BASENAME_SPEC: Spec = Spec {
    flags: "az",
    valued: "s",
    optional: &[],
    long: &[("multiple", false), ("suffix", true), ("zero", false), ("help", false), ("version", false)],
};

const DIRNAME_SPEC: Spec = Spec { flags: "z", valued: "", optional: &[], long: &[("zero", false), ("help", false), ("version", false)] };

const BASENAME_USAGE: &str = "Usage: basename NAME [SUFFIX]
  or:  basename OPTION... NAME...
Print NAME with any leading directory components removed.
If specified, also remove a trailing SUFFIX.

Mandatory arguments to long options are mandatory for short options too.
  -a, --multiple       support multiple arguments and treat each as a NAME
  -s, --suffix=SUFFIX  remove a trailing SUFFIX; implies -a
  -z, --zero           end each output line with NUL, not newline
      --help        display this help and exit
      --version     output version information and exit

Examples:
  basename /usr/bin/sort          -> \"sort\"
  basename include/stdio.h .h     -> \"stdio\"
  basename -s .h include/stdio.h  -> \"stdio\"
  basename -a any/str1 any/str2   -> \"str1\" followed by \"str2\"
";

const DIRNAME_USAGE: &str = "Usage: dirname [OPTION] NAME...
Output each NAME with its last non-slash component and trailing slashes
removed; if NAME contains no /'s, output '.' (meaning the current directory).

  -z, --zero     end each output line with NUL, not newline
      --help        display this help and exit
      --version     output version information and exit

Examples:
  dirname /usr/bin/          -> \"/usr\"
  dirname dir1/str dir2/str  -> \"dir1\" followed by \"dir2\"
  dirname stdio.h            -> \".\"
";

/// What the arguments ask for: the output, or a message and status.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Print(Vec<u8>),
    /// Help or version text, status 0.
    Text(String),
    /// A message followed by the hint to try `--help`; status 1.
    Usage(String),
}

fn version(tool: &str) -> String {
    format!("{tool} (lajush) {}\n", env!("CARGO_PKG_VERSION"))
}

/// What `basename` prints.
/// @param args: what follows the name.
fn basename(args: &[&str]) -> Outcome {
    let (items, first) = scan_to_operand(args, &BASENAME_SPEC);
    let (mut multiple, mut zero, mut suffix) = (false, false, None);
    for item in items {
        match item {
            Err(e) => return Outcome::Usage(e),
            Ok(Item::Long("help", _)) => return Outcome::Text(BASENAME_USAGE.into()),
            Ok(Item::Long("version", _)) => return Outcome::Text(version("basename")),
            Ok(Item::Short('a', _) | Item::Long("multiple", _)) => multiple = true,
            Ok(Item::Short('z', _) | Item::Long("zero", _)) => zero = true,
            Ok(Item::Short('s', v) | Item::Long("suffix", v)) => (suffix, multiple) = (v, true),
            Ok(_) => {}
        }
    }
    let names = &args[first..];
    if names.is_empty() {
        return Outcome::Usage("missing operand".into());
    }
    if !multiple && names.len() > 2 {
        return Outcome::Usage(format!("extra operand {}", gnu_quote(names[2])));
    }
    let end = if zero { b'\0' } else { b'\n' };
    let (names, suffix) = if multiple { (names, suffix.as_deref()) } else { (&names[..1], names.get(1).copied()) };
    let mut out = Vec::new();
    for name in names {
        out.extend_from_slice(base_name(&rawbytes::encode(name), suffix.map(rawbytes::encode).as_deref()));
        out.push(end);
    }
    Outcome::Print(out)
}

/// What `dirname` prints.
/// @param args: what follows the name.
fn dirname(args: &[&str]) -> Outcome {
    let mut zero = false;
    let mut names = Vec::new();
    for item in scan(args, &DIRNAME_SPEC) {
        match item {
            Err(e) => return Outcome::Usage(e),
            Ok(Item::Long("help", _)) => return Outcome::Text(DIRNAME_USAGE.into()),
            Ok(Item::Long("version", _)) => return Outcome::Text(version("dirname")),
            Ok(Item::Short('z', _) | Item::Long("zero", _)) => zero = true,
            Ok(Item::Operand(name)) => names.push(name),
            Ok(_) => {}
        }
    }
    if names.is_empty() {
        return Outcome::Usage("missing operand".into());
    }
    let mut out = Vec::new();
    for name in &names {
        let name = rawbytes::encode(name);
        match dir_len(&name) {
            0 => out.push(b'.'),
            n => out.extend_from_slice(&name[..n]),
        }
        out.push(if zero { b'\0' } else { b'\n' });
    }
    Outcome::Print(out)
}

fn finish<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, tool: &str, outcome: Outcome) -> u8 {
    let bytes = match outcome {
        Outcome::Print(bytes) => bytes,
        Outcome::Text(text) => text.into_bytes(),
        Outcome::Usage(message) => {
            let _ = writeln!(context.stderr(), "{tool}: {message}\nTry '{tool} --help' for more information.");
            return 1;
        }
    };
    let mut out = context.stdout();
    match out.write_all(&bytes).and_then(|()| out.flush()) {
        Ok(()) => 0,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => BROKEN_PIPE_STATUS,
        Err(e) => {
            let _ = writeln!(context.stderr(), "{tool}: write error: {}", describe(&e));
            1
        }
    }
}

macro_rules! builtin {
    ($name:ident, $tool:literal, $what:literal, $run:ident) => {
        #[doc = concat!("The `", $tool, "` builtin.")]
        pub struct $name {
            args: Vec<CommandArg>,
        }

        impl ParseArgs for $name {
            fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
                Ok(match content_type {
                    ContentType::ShortDescription => format!("{name} - {}\n", $what),
                    _ => String::new(),
                })
            }

            fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
                Ok(Self { args: invocation.into_args() })
            }
        }

        impl<SE: ShellExtensions> Builtin<SE> for $name {
            type Error = brush_core::Error;

            async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
                let args = crate::builtin_io::arg_texts(&self.args);
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                Ok(ExecutionResult::new(finish(&context, $tool, $run(&args))))
            }
        }
    };
}

builtin!(Basename, "basename", "strip directory and suffix from file names", basename);
builtin!(Dirname, "dirname", "strip last component from file name", dirname);

#[cfg(test)]
mod tests {
    use super::*;

    fn out(o: Outcome) -> String {
        match o {
            Outcome::Print(b) => String::from_utf8(b).unwrap(),
            other => panic!("{other:?}"),
        }
    }

    /// A `\` is part of a name everywhere but on Windows.
    #[test]
    fn base_names_as_gnulib() {
        for (name, suffix, want) in [
            ("/a/b/c.txt", None, "c.txt"),
            ("/a/b/c.txt", Some(".txt"), "c"),
            ("c.txt", Some("c.txt"), "c.txt"),
            ("a//", None, "a"),
            ("/", None, "/"),
            ("///", Some("/"), "/"),
            ("", None, ""),
            ("C:\\dir\\f.txt", None, if cfg!(windows) { "f.txt" } else { "C:\\dir\\f.txt" }),
            ("x\\", None, if cfg!(windows) { "x" } else { "x\\" }),
        ] {
            assert_eq!(base_name(name.as_bytes(), suffix.map(str::as_bytes)), want.as_bytes(), "{name} {suffix:?}");
        }
    }

    #[test]
    fn dir_lengths_as_gnulib() {
        for (name, want) in [
            ("/a/b/c", "/a/b"),
            ("/a/b/", "/a"),
            ("a", ""),
            ("/", "/"),
            ("//a", "/"),
            ("//a//b//", "//a"),
            ("", ""),
            ("..", ""),
            ("C:\\d\\f", if cfg!(windows) { "C:\\d" } else { "" }),
        ] {
            assert_eq!(&name[..dir_len(name.as_bytes())], want, "{name}");
        }
    }

    #[test]
    fn options_and_operands() {
        assert_eq!(out(basename(&["-s", ".c", "a.c", "dir/d.c"])), "a\nd\n");
        assert_eq!(out(basename(&["a/b", "-a"])), "b\n", "options end at the first operand: -a is the suffix");
        assert_eq!(out(basename(&["-az", "a", "b"])), "a\0b\0");
        assert_eq!(basename(&["a", "b", "c"]), Outcome::Usage("extra operand 'c'".into()));
        assert_eq!(basename(&[]), Outcome::Usage("missing operand".into()));
        assert_eq!(out(dirname(&["a/b", "-z", "c"])), "a\0.\0");
        assert_eq!(dirname(&["-q"]), Outcome::Usage("invalid option -- 'q'".into()));
    }
}
