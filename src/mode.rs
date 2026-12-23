//! File modes as `chmod` words them (`755`, `u=rwx,go-w`), for `find -perm` and `mkdir -m`.

/// Every bit of a mode.
const ALL: u32 = 0o7777;

/// The bits that a folder keeps unless they are named.
const KEPT_BY_FOLDERS: u32 = 0o6000;

/// One change to a mode. A number is one change of all bits.
#[derive(Debug)]
pub(crate) struct Change {
    op: char,
    /// Whose bits; none if nobody was named, and the umask then has its say.
    who: u32,
    bits: u32,
    /// `X`: also `x`, for folders and for what somebody may run.
    is_x_if_any: bool,
    /// The class whose bits are copied.
    copied: Option<char>,
    /// The bits that were named.
    named: u32,
}

/// Reads a mode; nothing if it is none. @param text: the mode.
pub(crate) fn read(text: &str) -> Option<Vec<Change>> {
    if !text.is_empty() && text.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        let bits = u32::from_str_radix(text, 8).ok().filter(|bits| *bits <= ALL)?;
        let named = if text.len() < 5 { (bits & 0o7000) | 0o777 } else { ALL };
        return Some(vec![Change { op: '=', who: ALL, bits, is_x_if_any: false, copied: None, named }]);
    }
    let mut changes = Vec::new();
    for clause in text.split(',') {
        let mut letters = clause.chars().peekable();
        let mut who = 0;
        while let Some(class) = letters.peek().and_then(|c| class(*c)) {
            who |= class;
            letters.next();
        }
        letters.peek().filter(|c| is_op(**c))?;
        while let Some(op) = letters.next() {
            if !is_op(op) {
                return None;
            }
            let copied = letters.next_if(|c| matches!(c, 'u' | 'g' | 'o'));
            let (mut bits, mut is_x_if_any) = (0, false);
            while let Some(letter) = letters.next_if(|c| copied.is_none() && !is_op(*c)) {
                match letter {
                    'r' => bits |= 0o444,
                    'w' => bits |= 0o222,
                    'x' => bits |= 0o111,
                    's' => bits |= 0o6000,
                    't' => bits |= 0o1000,
                    'X' => is_x_if_any = true,
                    _ => return None,
                }
            }
            changes.push(Change { op, who, bits, is_x_if_any, copied, named: if who == 0 { bits } else { who & bits } });
        }
    }
    Some(changes)
}

/// The bits of a class. @param letter: its letter.
fn class(letter: char) -> Option<u32> {
    Some(match letter {
        'u' => 0o4700,
        'g' => 0o2070,
        'o' => 0o1007,
        'a' => ALL,
        _ => return None,
    })
}

/// @param c: a letter of a mode.
fn is_op(c: char) -> bool {
    matches!(c, '+' | '-' | '=')
}

/// The mode that changes make of another.
/// @param mode: the mode before; @param is_folder: whether it is a folder's; @param umask: what a change for nobody in particular leaves alone; @param changes: the changes.
pub(crate) fn changed(mut mode: u32, is_folder: bool, umask: u32, changes: &[Change]) -> u32 {
    for change in changes {
        let left_alone = if is_folder { KEPT_BY_FOLDERS & !change.named } else { 0 };
        let mut bits = match change.copied {
            Some(class) => {
                let shift = if class == 'u' { 6 } else { 3 * u32::from(class == 'g') };
                ((mode >> shift) & 7) * 0o111
            }
            None if change.is_x_if_any && (is_folder || mode & 0o111 != 0) => change.bits | 0o111,
            None => change.bits,
        };
        bits &= if change.who == 0 { !umask } else { change.who } & !left_alone;
        mode = match change.op {
            '+' => mode | bits,
            '-' => mode & !bits,
            _ => {
                let others = if change.who == 0 { 0 } else { !change.who };
                (mode & (others | left_alone)) | bits
            }
        };
    }
    mode & ALL
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first five rows are `find`'s questions, the others `mkdir`'s.
    #[test]
    fn modes_change_as_chmod_changes_them() {
        for (text, mode, is_folder, umask, want) in [
            ("644", 0, false, 0, Some(0o644)),
            ("u+w", 0, false, 0, Some(0o200)),
            ("a=r,u+w", 0, false, 0, Some(0o644)),
            ("go+X", 0, true, 0, Some(0o011)),
            ("q", 0, false, 0, None),
            ("+w", 0o777, true, 0o22, Some(0o777)),
            ("=w", 0o777, true, 0o22, Some(0o200)),
            ("-w", 0o777, true, 0o22, Some(0o577)),
            ("g+s", 0o777, true, 0o22, Some(0o2777)),
            ("go-w,u=rx", 0o777, true, 0o22, Some(0o555)),
            ("o=u", 0o700, true, 0o22, Some(0o707)),
            ("a-x+X", 0o777, true, 0o22, Some(0o777)),
            ("a-x+X", 0o777, false, 0o22, Some(0o666)),
            ("755", 0o2777, true, 0, Some(0o2755)),
            ("00755", 0o2777, true, 0, Some(0o755)),
            ("4755", 0o2777, true, 0, Some(0o6755)),
            ("", 0, false, 0, None),
            ("u", 0, false, 0, None),
            ("8", 0, false, 0, None),
            ("77777", 0, false, 0, None),
            ("u+q", 0, false, 0, None),
            ("u=gr", 0, false, 0, None),
        ] {
            assert_eq!(read(text).map(|changes| changed(mode, is_folder, umask, &changes)), want, "{text} on {mode:o}");
        }
    }
}
