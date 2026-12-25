//! GNU-style option scanning for the in-process builtins.
//!
//! Options may come anywhere before `--`; `-` alone is an operand. Short
//! options cluster (`-qn5`); one that takes a value uses the rest of its
//! cluster or the next argument, even one starting with `-`. Long options
//! match by any unambiguous prefix and take a value after `=` or as the next
//! argument (an optional value only after `=`). Errors are the message after
//! `<command>: `; an ambiguous prefix lists its possibilities in [`Spec::long`]'s
//! order, as glibc lists them in the order of a tool's `long_options`.

/// What a builtin accepts.
pub(crate) struct Spec {
    /// Short options that take no value.
    pub flags: &'static str,
    /// Short options that take a value; two colons after one say it is optional: given only in the same argument (`-i{}`).
    pub valued: &'static str,
    /// Long options: name, and whether it takes a value; in the order of the
    /// GNU tool's `long_options`, which ambiguity errors list them in.
    pub long: &'static [(&'static str, bool)],
    /// Long options (listed in `long` as taking no value) whose value is
    /// optional: given only after `=`, never as the next argument.
    pub optional: &'static [&'static str],
}

/// One scanned argument.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Short(char, Option<String>),
    /// The long option's full name, and its value if it takes one.
    Long(&'static str, Option<String>),
    Operand(String),
}

/// Long options with one meaning, so that a start of both is not ambiguous: `grep --col`, `rmdir --pa`.
const ALIASES: [(&str, &str); 9] = [
    ("color", "colour"),
    ("fixed-regexp", "fixed-strings"),
    ("path", "parents"),
    ("rfc-822", "rfc-2822"),
    ("rfc-email", "rfc-822"),
    ("rfc-email", "rfc-2822"),
    ("uct", "utc"),
    ("uct", "universal"),
    ("utc", "universal"),
];

/// Whether two long options mean the same. The list of an ambiguous one leaves out what means the same as its first, as glibc's does. @param a: one; @param b: the other.
fn is_alias(a: &str, b: &str) -> bool {
    ALIASES.contains(&(a, b)) || ALIASES.contains(&(b, a))
}

thread_local! {
    /// Whether the command running now takes no options after its first operand.
    static IN_ORDER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the options of the command running now end at its first operand.
pub(crate) fn is_in_order() -> bool {
    IN_ORDER.get()
}

/// Runs a command whose options end at its first operand when `POSIXLY_CORRECT` is set, as getopt has it.
/// @param is_set: whether it is; @param work: the command.
pub(crate) fn in_order<T>(is_set: bool, work: impl FnOnce() -> T) -> T {
    let before = IN_ORDER.replace(is_set);
    let out = work();
    IN_ORDER.set(before);
    out
}

/// Scans `args` by `spec`, in order. Scanning stops at the first error,
/// which comes last, so a caller acting in order sees what came before it
/// (GNU tools act on `--help` even when a bad option follows).
pub(crate) fn scan(args: &[&str], spec: &Spec) -> Vec<Result<Item, String>> {
    scan_with_end(args, spec).0
}

/// [`scan`], also giving how many items came before the `--` that ended the options, if one did (some commands read an operand differently on each side of it).
/// @param args: the arguments. @param spec: the options.
pub(crate) fn scan_with_end(args: &[&str], spec: &Spec) -> (Vec<Result<Item, String>>, Option<usize>) {
    let mut items = Vec::with_capacity(args.len());
    let mut end = None;
    let error = scan_into(args, spec, &mut items, &mut Vec::new(), &mut end, Stop::Never).err();
    (items.into_iter().map(Ok).chain(error.map(Err)).collect(), end)
}

/// [`scan`], each item with the index in `args` of the argument it starts in (`-12` gives two items from one argument; `-n 5` one item).
/// @param args: the arguments. @param spec: the options.
pub(crate) fn scan_with_origins(args: &[&str], spec: &Spec) -> Vec<Result<(usize, Item), String>> {
    let mut items = Vec::with_capacity(args.len());
    let mut origins = Vec::with_capacity(args.len());
    let error = scan_into(args, spec, &mut items, &mut origins, &mut None, Stop::Never).err();
    origins.resize(items.len(), args.len());
    origins.into_iter().zip(items).map(Ok).chain(error.map(Err)).collect()
}

/// [`scan`] for a command whose options end at its first operand, as a leading `+` in a GNU option string makes them (`timeout 5 ls -l`: `-l` is `ls`'s). Also gives the index in `args` of that operand (after a `--` that ended the options), or `args.len()`.
/// @param args: the arguments. @param spec: the options.
pub(crate) fn scan_to_operand(args: &[&str], spec: &Spec) -> (Vec<Result<Item, String>>, usize) {
    let mut items = Vec::with_capacity(args.len());
    let (first, error) = match scan_into(args, spec, &mut items, &mut Vec::new(), &mut None, Stop::AtOperand) {
        Ok(first) => (first, None),
        Err(e) => (args.len(), Some(e)),
    };
    (items.into_iter().map(Ok).chain(error.map(Err)).collect(), first)
}

/// [`scan_to_operand`] for `env`, whose `-S` puts other arguments in its place: it stops after that option too, and the index is that of the next argument.
/// @param args: the arguments. @param spec: the options. @param last: the option's short and long name.
pub(crate) fn scan_to(args: &[&str], spec: &Spec, last: (char, &'static str)) -> (Vec<Result<Item, String>>, usize) {
    let mut items = Vec::new();
    let done = scan_into(args, spec, &mut items, &mut Vec::new(), &mut None, Stop::After(last));
    let (next, error) = done.map_or_else(|e| (args.len(), Some(e)), |next| (next, None));
    (items.into_iter().map(Ok).chain(error.map(Err)).collect(), next)
}

/// Where a scan ends before the last argument.
#[derive(Clone, Copy)]
enum Stop {
    Never,
    AtOperand,
    /// At an operand, or after this option.
    After((char, &'static str)),
}

impl Stop {
    /// Whether an option ends the scan. @param item: the option.
    fn is_after(self, item: Option<&Item>) -> bool {
        match (self, item) {
            (Self::After((short, _)), Some(Item::Short(c, _))) => *c == short,
            (Self::After((_, long)), Some(Item::Long(name, _))) => *name == long,
            _ => false,
        }
    }
}

/// `option`'s `value` looked up in `table` as GNU's argmatch does: a name or a prefix of names that all mean the same. The error lists every valid name, synonyms (neighbours with the same meaning) on one line. @param option: its name. @param value: what was given for it. @param table: the names, each with what it means.
pub(crate) fn argmatch<T: Copy + PartialEq>(option: &str, value: &str, table: &[(&str, T)]) -> Result<T, String> {
    if let Some(&(_, found)) = table.iter().find(|(name, _)| *name == value) {
        return Ok(found);
    }
    match_name(option, value, table)
}

/// As [`argmatch`], for a table whose names have to be written out. @param option: the option. @param value: what is given for it. @param table: the names.
pub(crate) fn argmatch_exact<T: Copy + PartialEq>(option: &str, value: &str, table: &[(&str, T)]) -> Result<T, String> {
    table.iter().find(|(name, _)| *name == value).map(|&(_, found)| found).ok_or_else(|| no_match("invalid", option, value, table))
}

/// @param option: the option. @param value: a part of a name. @param table: the names.
fn match_name<T: Copy + PartialEq>(option: &str, value: &str, table: &[(&str, T)]) -> Result<T, String> {
    let mut matches = table.iter().filter(|(name, _)| name.starts_with(value)).map(|&(_, t)| t);
    let problem = match matches.next() {
        Some(first) if matches.all(|t| t == first) => return Ok(first),
        Some(_) => "ambiguous",
        None => "invalid",
    };
    Err(no_match(problem, option, value, table))
}

/// What is said of a value that is no name. @param problem: what is wrong with it. @param option: the option. @param value: the value. @param table: the names.
fn no_match<T: PartialEq>(problem: &str, option: &str, value: &str, table: &[(&str, T)]) -> String {
    let mut valid = String::new();
    for (i, (name, t)) in table.iter().enumerate() {
        let synonym = i > 0 && table[i - 1].1 == *t;
        valid.push_str(&if synonym { format!(", '{name}'") } else { format!("\n  - '{name}'") });
    }
    format!("{problem} argument '{value}' for '{option}'\nValid arguments are:{valid}")
}

/// @param args: arguments. @param spec: option spec. @param items: scanned items.
/// @param origins: argument index per item. @param end: options end. @param stop: where it ends early.
fn scan_into(
    args: &[&str],
    spec: &Spec,
    items: &mut Vec<Item>,
    origins: &mut Vec<usize>,
    end: &mut Option<usize>,
    stop: Stop,
) -> Result<usize, String> {
    let mut i = 0;
    let mut start = 0;
    let mut options_ended = false;
    while i < args.len() {
        if stop.is_after(items.last()) {
            return Ok(i);
        }
        origins.resize(items.len(), start);
        start = i;
        let arg = args[i];
        i += 1;
        if !matches!(stop, Stop::Never) && (options_ended || arg == "-" || !arg.starts_with('-')) {
            return Ok(i - 1);
        } else if options_ended || arg == "-" || !arg.starts_with('-') {
            items.push(Item::Operand(arg.to_string()));
            options_ended |= is_in_order();
        } else if arg == "--" {
            options_ended = true;
            *end = Some(items.len());
        } else if let Some(long) = arg.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            let mut exact = None;
            for entry in spec.long {
                if entry.0 == name {
                    exact = Some(entry);
                    break;
                }
            }
            let mut matches: Vec<_> = Vec::new();
            for entry in spec.long {
                if entry.0.starts_with(name) {
                    matches.push(entry);
                }
            }
            let mut groups: Vec<&str> = Vec::new();
            for (l, _) in &matches {
                if !groups.iter().any(|g| is_alias(g, l)) {
                    groups.push(l);
                }
            }
            let &(full, takes_value) = match (exact, groups.as_slice()) {
                (Some(exact), _) => exact,
                (None, [_]) => matches[0],
                (None, []) => return Err(format!("unrecognized option '--{long}'")),
                (None, _) => {
                    let mut list = String::new();
                    for (l, _) in &matches {
                        if !is_alias(matches[0].0, l) {
                            list.push_str(&format!(" '--{l}'"));
                        }
                    }
                    return Err(format!("option '--{long}' is ambiguous; possibilities:{list}"));
                }
            };
            let value = match (takes_value, inline) {
                (true, Some(v)) => Some(v.to_string()),
                (true, None) => {
                    let Some(v) = args.get(i) else {
                        return Err(format!("option '--{full}' requires an argument"));
                    };
                    i += 1;
                    Some((*v).to_string())
                }
                (false, Some(v)) if spec.optional.contains(&full) => Some(v.to_string()),
                (false, Some(_)) => return Err(format!("option '--{full}' doesn't allow an argument")),
                (false, None) => None,
            };
            items.push(Item::Long(full, value));
        } else {
            let cluster = &arg[1..];
            for (at, c) in cluster.char_indices() {
                let valued = spec.valued.split_once(c).filter(|_| c != ':');
                if let Some((_, after)) = valued {
                    let attached = &cluster[at + c.len_utf8()..];
                    let value = if attached.is_empty() && after.starts_with("::") {
                        items.push(Item::Short(c, None));
                        break;
                    } else if attached.is_empty() {
                        let Some(v) = args.get(i) else {
                            return Err(format!("option requires an argument -- '{c}'"));
                        };
                        i += 1;
                        (*v).to_string()
                    } else {
                        attached.to_string()
                    };
                    items.push(Item::Short(c, Some(value)));
                    break;
                } else if spec.flags.contains(c) {
                    items.push(Item::Short(c, None));
                } else {
                    return Err(format!("invalid option -- '{c}'"));
                }
            }
        }
    }
    origins.resize(items.len(), start);
    Ok(args.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Item::{Long, Operand, Short};

    const SPEC: Spec = Spec {
        flags: "qv",
        valued: "n",
        optional: &["color"],
        long: &[("color", false), ("lines", true), ("quiet", false), ("verbose", false), ("version", false)],
    };

    fn s(c: char, v: Option<&str>) -> Item {
        Short(c, v.map(String::from))
    }

    fn all(args: &[&str]) -> Result<Vec<Item>, String> {
        scan(args, &SPEC).into_iter().collect()
    }

    /// With `POSIXLY_CORRECT` the options end at the first operand, for the one command that runs so.
    #[test]
    fn options_end_at_the_first_operand_where_posix_asks_for_it() {
        let args = ["-q", "a", "-v", "--", "b"];
        // @param name: the operand.
        let operand = |name: &str| Operand(name.to_string());
        let rest = ["a", "-v", "--", "b"].map(operand);
        assert_eq!(in_order(true, || all(&args)), Ok(std::iter::once(s('q', None)).chain(rest).collect()));
        assert!(!in_order(true, || in_order(false, is_in_order)));
        assert!(!is_in_order());
        assert_eq!(all(&args), Ok(vec![s('q', None), operand("a"), s('v', None), operand("b")]));
    }

    /// The start of two names of one option is that option; the start of a third as well is ambiguous.
    #[test]
    fn names_of_one_option_are_not_ambiguous() {
        const SAME: Spec = Spec {
            flags: "",
            valued: "",
            optional: &["color", "colour"],
            long: &[("color", false), ("colour", false), ("path", false), ("parents", false), ("count", false)],
        };
        // @param arg: the only argument.
        let one = |arg: &str| scan(&[arg], &SAME).into_iter().collect::<Result<Vec<_>, _>>();
        assert_eq!(one("--col"), Ok(vec![Long("color", None)]));
        assert_eq!(one("--colo=x"), Ok(vec![Long("color", Some("x".to_string()))]));
        assert_eq!(one("--pa"), Ok(vec![Long("path", None)]));
        assert_eq!(one("--co"), Err("option '--co' is ambiguous; possibilities: '--color' '--count'".to_string()));
    }

    /// Synonyms share a line in the error and do not make a prefix
    /// ambiguous; different meanings do.
    #[test]
    fn argmatch_groups_synonyms_as_gnu_does() {
        let table = [("quiet", 'C'), ("silent", 'C'), ("diagnose-first", 'c')];
        assert_eq!(argmatch("--check", "s", &table), Ok('C'));
        assert_eq!(argmatch("--check", "quiet", &table), Ok('C'));
        let both = [("silent", 'C'), ("sullen", 'C'), ("strict", 's')];
        assert_eq!(argmatch("--x", "su", &both), Ok('C'));
        assert_eq!(
            argmatch("--x", "s", &both),
            Err("ambiguous argument 's' for '--x'\nValid arguments are:\n  - 'silent', 'sullen'\n  - 'strict'".to_string())
        );
        assert_eq!(
            argmatch("--check", "foo", &table),
            Err("invalid argument 'foo' for '--check'\nValid arguments are:\n  - 'quiet', 'silent'\n  - 'diagnose-first'".to_string())
        );
    }

    #[test]
    fn scans_gnu_forms() {
        assert_eq!(
            all(&["-qn5", "f", "-n", "-2", "--lines=3", "--lin", "4", "--quiet", "-", "--", "-v"]),
            Ok(vec![
                s('q', None),
                s('n', Some("5")),
                Operand("f".into()),
                s('n', Some("-2")),
                Long("lines", Some("3".into())),
                Long("lines", Some("4".into())),
                Long("quiet", None),
                Operand("-".into()),
                Operand("-v".into()),
            ])
        );
        assert_eq!(all(&["--verbose"]), Ok(vec![Long("verbose", None)]));
    }

    /// With options ending at the first operand, what follows it is left
    /// unscanned, `--` included; a `--` before it ends the options.
    #[test]
    fn options_can_end_at_the_first_operand() {
        let (items, first) = scan_to_operand(&["-q", "--lines=2", "cmd", "-v", "--"], &SPEC);
        assert_eq!(items, vec![Ok(s('q', None)), Ok(Long("lines", Some("2".into())))]);
        assert_eq!(first, 2);
        assert_eq!(scan_to_operand(&["-v", "--", "-q"], &SPEC), (vec![Ok(s('v', None))], 2));
        assert_eq!(scan_to_operand(&["-", "-q"], &SPEC), (vec![], 0));
        assert_eq!(scan_to_operand(&["-q"], &SPEC), (vec![Ok(s('q', None))], 1));
        let (items, _) = scan_to_operand(&["-x", "cmd"], &SPEC);
        assert_eq!(items, vec![Err("invalid option -- 'x'".to_string())]);
    }

    /// An optional value comes only after `=`; the next argument stays an
    /// operand.
    #[test]
    fn optional_values_need_an_equals_sign() {
        assert_eq!(
            all(&["--color", "v", "--col=x", "--color="]),
            Ok(vec![Long("color", None), Operand("v".into()), Long("color", Some("x".into())), Long("color", Some(String::new())),])
        );
    }

    /// Where `--` ended the options, as a count of the items before it; a
    /// `--` taken as a value or after the end is no end.
    #[test]
    fn reports_where_options_ended() {
        let (items, end) = scan_with_end(&["-q", "a", "--", "-v", "b"], &SPEC);
        assert_eq!(items.len(), 4);
        assert_eq!(end, Some(2));
        assert_eq!(scan_with_end(&["-n", "--", "a"], &SPEC).1, None);
        assert_eq!(scan_with_end(&["a", "--", "--"], &SPEC).1, Some(1));
        assert_eq!(scan_with_end(&["a"], &SPEC).1, None);
    }

    /// Each item names the argument it starts in; a value taken from the next
    /// argument belongs to its option's.
    #[test]
    fn reports_which_argument_each_item_came_from() {
        let got: Vec<_> = scan_with_origins(&["-qv", "-n", "5", "a", "--color=x", "-qn6"], &SPEC).into_iter().map(Result::unwrap).collect();
        assert_eq!(
            got,
            [
                (0, Short('q', None)),
                (0, Short('v', None)),
                (1, Short('n', Some("5".into()))),
                (3, Operand("a".into())),
                (4, Long("color", Some("x".into()))),
                (5, Short('q', None)),
                (5, Short('n', Some("6".into()))),
            ]
        );
    }

    /// What came before an error is kept, in order, with the error last.
    #[test]
    fn stops_at_the_first_error() {
        assert_eq!(
            scan(&["-q", "f", "-x", "-v"], &SPEC),
            vec![Ok(s('q', None)), Ok(Operand("f".into())), Err("invalid option -- 'x'".to_string())]
        );
    }

    #[test]
    fn errors_name_the_problem() {
        for (args, want) in [
            (&["-n"][..], "option requires an argument -- 'n'"),
            (&["-x"], "invalid option -- 'x'"),
            (&["-qx"], "invalid option -- 'x'"),
            (&["--lines"], "option '--lines' requires an argument"),
            (&["--foo"], "unrecognized option '--foo'"),
            (&["--ver"], "option '--ver' is ambiguous; possibilities: '--verbose' '--version'"),
            (&["--quiet=1"], "option '--quiet' doesn't allow an argument"),
        ] {
            assert_eq!(all(args), Err(want.to_string()), "{args:?}");
        }
    }
}
