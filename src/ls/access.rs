//! What stands behind a file's mode in the long format: a mark where more than the mode says who may use the file, as an access control list
//! or a security context does. Read from the file's extended attributes, so only Linux has any.

/// Whether more than its mode says who may use a file.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(super) enum Access {
    #[default]
    Mode,
    /// It has a security context.
    #[cfg(target_os = "linux")]
    Context,
    /// It has an access control list.
    #[cfg(target_os = "linux")]
    List,
    /// That could not be read.
    #[cfg(target_os = "linux")]
    Unknown,
}

impl Access {
    /// What the long format shows, where any file of the listing has a mark.
    pub(super) fn mark(self) -> u8 {
        match self {
            Self::Mode => b' ',
            #[cfg(target_os = "linux")]
            Self::Context => b'.',
            #[cfg(target_os = "linux")]
            Self::List => b'+',
            #[cfg(target_os = "linux")]
            Self::Unknown => b'?',
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) use linux::Reader;

#[cfg(target_os = "linux")]
mod linux {
    use super::Access;
    use std::ffi::{CStr, CString};
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    const ACCESS_LIST: &CStr = c"system.posix_acl_access";
    const DEFAULT_LIST: &CStr = c"system.posix_acl_default";
    const NFS_LIST: &CStr = c"system.nfs4_acl";
    const CONTEXT: &CStr = c"security.selinux";

    /// Reads the marks of files.
    #[derive(Default)]
    pub(crate) struct Reader {
        /// A device whose file system has no attributes; it isn't asked again.
        without: Option<u64>,
    }

    impl Reader {
        /// The mark of a file, and its security context if it has one.
        /// @param path: the file. @param dev: the device it is on, where known. @param follow: whether a symbolic link stands for its target. @param is_folder: whether it is a folder.
        pub(crate) fn read(
            &mut self,
            path: &Path,
            dev: Option<u64>,
            follow: bool,
            is_folder: bool,
        ) -> io::Result<(Access, Option<String>)> {
            if dev.is_some() && dev == self.without {
                return Ok((Access::Mode, None));
            }
            let path = CString::new(path.as_os_str().as_bytes())?;
            let names = match read(|room| list(&path, follow, room)) {
                Ok(names) => names,
                Err(err) => {
                    return match err.raw_os_error() {
                        Some(libc::ENOTSUP | libc::ENOSYS | libc::EINVAL) => {
                            self.without = dev;
                            Ok((Access::Mode, None))
                        }
                        Some(libc::EACCES | libc::ENOENT) => Ok((Access::Unknown, None)),
                        _ => Err(err),
                    };
                }
            };
            // @param wanted: the name of an attribute.
            let has = |wanted: &CStr| names.split(|b| *b == 0).any(|name| name == wanted.to_bytes());
            let context = if has(CONTEXT) { read(|room| get(&path, CONTEXT, follow, room)).ok() } else { None };
            let has_list = if has(NFS_LIST) {
                read(|room| get(&path, NFS_LIST, follow, room)).is_ok_and(|list| says_more_than_a_mode(&list))
            } else {
                has(ACCESS_LIST) || (is_folder && has(DEFAULT_LIST))
            };
            let access = match (has_list, &context) {
                (true, _) => Access::List,
                (false, Some(_)) => Access::Context,
                (false, None) => Access::Mode,
            };
            let context = context.map(|text| String::from_utf8_lossy(text.strip_suffix(b"\0").unwrap_or(&text)).into_owned());
            Ok((access, context))
        }
    }

    /// Reads what the system writes into the room given to it, in more room if that was too little. @param ask: asks the system, for the length it answers with.
    fn read(ask: impl Fn(&mut [u8]) -> isize) -> io::Result<Vec<u8>> {
        let mut room = [0; 256];
        let mut more = Vec::new();
        loop {
            let room = if more.is_empty() { &mut room[..] } else { &mut more[..] };
            if let Ok(length) = usize::try_from(ask(room)) {
                return Ok(room[..length].to_vec());
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ERANGE) {
                return Err(err);
            }
            let length = room.len() * 4;
            more.resize(length, 0);
        }
    }

    /// The names of a file's attributes. @param path: the file. @param follow: whether a link stands for its target. @param room: where to put them.
    fn list(path: &CStr, follow: bool, room: &mut [u8]) -> isize {
        let ask = if follow { libc::listxattr } else { libc::llistxattr };
        // SAFETY: the path ends in a NUL, and `room` is as long as it's said to be.
        unsafe { ask(path.as_ptr(), room.as_mut_ptr().cast(), room.len()) }
    }

    /// The value of a file's attribute. @param path: the file. @param name: the attribute. @param follow: whether a link stands for its target. @param room: where to put it.
    fn get(path: &CStr, name: &CStr, follow: bool, room: &mut [u8]) -> isize {
        let ask = if follow { libc::getxattr } else { libc::lgetxattr };
        // SAFETY: the path and the name end in a NUL, and `room` is as long as it's said to be.
        unsafe { ask(path.as_ptr(), name.as_ptr(), room.as_mut_ptr().cast(), room.len()) }
    }

    /// Whether a list of NFS version 4 holds more than a mode does: at most one entry that allows and one that denies for each of the owner, the
    /// group and everyone. @param list: its count and its entries, each a type, flags, a mask and a name, all in four-byte units.
    pub(super) fn says_more_than_a_mode(list: &[u8]) -> bool {
        const DENIES: u32 = 1;
        const IS_GROUP: u32 = 0x40;
        /// Takes a number off the front. @param left: what is left of the list.
        fn number(left: &mut &[u8]) -> Option<u32> {
            let (number, rest) = left.split_first_chunk::<4>()?;
            *left = rest;
            Some(u32::from_be_bytes(*number))
        }

        let mut left = list;
        let mut seen = Vec::new();
        for _ in 0..number(&mut left).unwrap_or(0) {
            let (Some(kind), Some(flags), Some(_mask), Some(length)) =
                (number(&mut left), number(&mut left), number(&mut left), number(&mut left))
            else {
                return false;
            };
            let length = length as usize;
            let Some((name, rest)) = left.split_at_checked(length.next_multiple_of(4)) else { return false };
            left = rest;
            let entry = (kind, &name[..length]);
            if kind > DENIES || flags & !IS_GROUP != 0 || !matches!(entry.1, b"OWNER@" | b"GROUP@" | b"EVERYONE@") || seen.contains(&entry)
            {
                return true;
            }
            seen.push(entry);
        }
        false
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::linux::says_more_than_a_mode;

    /// A list of NFS version 4. @param entries: the type, the flags and the name of each.
    fn list(entries: &[(u32, u32, &str)]) -> Vec<u8> {
        let mut list = u32::try_from(entries.len()).unwrap().to_be_bytes().to_vec();
        for (kind, flags, name) in entries {
            for number in [*kind, *flags, 0, u32::try_from(name.len()).unwrap()] {
                list.extend(number.to_be_bytes());
            }
            list.extend(name.as_bytes());
            list.resize(list.len().next_multiple_of(4), 0);
        }
        list
    }

    #[test]
    fn a_list_as_a_mode_makes_it_has_no_mark() {
        let plain = [(0, 0, "OWNER@"), (1, 0, "OWNER@"), (0, 0x40, "GROUP@"), (0, 0, "EVERYONE@")];
        assert!(!says_more_than_a_mode(&list(&plain)));
        for more in [(0, 0, "ada@example.org"), (0, 0, "OWNER@"), (2, 0, "GROUP@"), (1, 1, "GROUP@")] {
            assert!(says_more_than_a_mode(&list(&[&plain[..], &[more]].concat())), "{more:?}");
        }
        assert!(!says_more_than_a_mode(b""));
    }
}
