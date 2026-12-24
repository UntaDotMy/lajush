//! The system's users and groups.
//!
//! Linux keeps them in `/etc/passwd` and `/etc/group`, which are read here. A system may name
//! more sources in `/etc/nsswitch.conf` (a directory server, say). Whom the files don't list is
//! then looked up with the system's own `getent`: the C library would load the modules of those
//! sources into this process, and they have to be of the very version it was linked with.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

/// A user of the system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    /// The user's name.
    pub name: OsString,
    /// The user's number.
    pub uid: u32,
    /// The number of the user's own group.
    pub gid: u32,
    /// The user's home directory.
    pub home: PathBuf,
    /// The shell the user logs in with.
    pub shell: PathBuf,
}

/// A group of the system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    /// The group's name.
    pub name: OsString,
    /// The group's number.
    pub gid: u32,
}

#[cfg(target_os = "linux")]
pub use files::{
    Runner, all_groups, all_users, group_by_id, group_by_name, own_groups, run_with, sources,
    user_by_id, user_by_name,
};
#[cfg(not(target_os = "linux"))]
pub use library::{
    all_groups, all_users, group_by_id, group_by_name, own_groups, user_by_id, user_by_name,
};

#[cfg(target_os = "linux")]
mod files {
    use super::{Group, OsStr, OsString, PathBuf, User};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::process::{Command, Output, Stdio};
    use std::sync::OnceLock;

    /// How a program is run to its end.
    pub type Runner = fn(&mut Command) -> std::io::Result<Output>;

    /// How `getent` is run.
    static RUNNER: OnceLock<Runner> = OnceLock::new();

    /// Sets how `getent` is run, for a program that has to know of each process it starts. Only
    /// the first call counts.
    ///
    /// # Arguments
    ///
    /// * `runner` - What runs it.
    pub fn run_with(runner: Runner) {
        let _is_first = RUNNER.set(runner);
    }

    /// What someone is looked up by.
    #[derive(Clone, Copy)]
    enum Key<'a> {
        Name(&'a OsStr),
        Id(u32),
    }

    /// A line of one of the lists.
    trait Entry: Sized {
        /// What the list is called.
        const LIST: &'static str;
        /// The file it's in.
        const FILE: &'static str;

        /// Reads a line, if it's one that lists someone.
        ///
        /// # Arguments
        ///
        /// * `fields` - The parts of the line.
        fn read(fields: &[&[u8]]) -> Option<Self>;

        /// Returns the name and the number.
        fn key(&self) -> (&OsStr, u32);
    }

    impl Entry for User {
        const LIST: &'static str = "passwd";
        const FILE: &'static str = "/etc/passwd";

        fn read(fields: &[&[u8]]) -> Option<Self> {
            let path = |at: usize| OsString::from_vec(fields.get(at).unwrap_or(&&[][..]).to_vec());
            Some(Self {
                name: name(fields)?,
                uid: number(fields.get(2)?)?,
                gid: number(fields.get(3)?)?,
                home: path(5).into(),
                shell: path(6).into(),
            })
        }

        fn key(&self) -> (&OsStr, u32) {
            (&self.name, self.uid)
        }
    }

    impl Entry for Group {
        const LIST: &'static str = "group";
        const FILE: &'static str = "/etc/group";

        fn read(fields: &[&[u8]]) -> Option<Self> {
            Some(Self {
                name: name(fields)?,
                gid: number(fields.get(2)?)?,
            })
        }

        fn key(&self) -> (&OsStr, u32) {
            (&self.name, self.gid)
        }
    }

    /// The name a line starts with. One that starts with a sign only says that another source is
    /// to be read there.
    fn name(fields: &[&[u8]]) -> Option<OsString> {
        let name = fields.first()?.trim_ascii_start();
        let is_name = !matches!(name.first(), None | Some(b'#' | b'+' | b'-'));
        is_name.then(|| OsString::from_vec(name.to_vec()))
    }

    fn number(field: &[u8]) -> Option<u32> {
        std::str::from_utf8(field).ok()?.trim().parse().ok()
    }

    fn entries<T: Entry>(list: &[u8]) -> impl Iterator<Item = T> {
        list.split(|byte| *byte == b'\n')
            .filter_map(|line| T::read(&line.split(|byte| *byte == b':').collect::<Vec<_>>()))
    }

    fn find<T: Entry>(list: &[u8], key: Key<'_>) -> Option<T> {
        entries::<T>(list).find(|entry| match key {
            Key::Name(name) => entry.key().0 == name,
            Key::Id(id) => entry.key().1 == id,
        })
    }

    /// Returns the sources that a configuration names for a list, without what is to be done
    /// after each (`[NOTFOUND=return]`).
    ///
    /// # Arguments
    ///
    /// * `config` - The text of `/etc/nsswitch.conf`.
    /// * `list` - The list, such as `passwd` or `hosts`.
    fn sources_in(config: &str, list: &str) -> Vec<String> {
        let line = config
            .lines()
            .filter_map(|line| line.split('#').next()?.split_once(':'))
            .rfind(|(name, _)| name.trim() == list);
        let (_, sources) = line.unwrap_or_default();
        sources
            .split('[')
            .enumerate()
            .flat_map(|(at, part)| {
                let named = if at == 0 {
                    part
                } else {
                    part.split_once(']').map_or("", |(_, rest)| rest)
                };
                named.split_whitespace()
            })
            .map(str::to_owned)
            .collect()
    }

    /// Returns where the system looks for a list's entries.
    ///
    /// # Arguments
    ///
    /// * `list` - The list, such as `passwd` or `hosts`.
    pub fn sources(list: &str) -> Vec<String> {
        let config = std::fs::read("/etc/nsswitch.conf").unwrap_or_default();
        sources_in(&String::from_utf8_lossy(&config), list)
    }

    /// Asks the system's `getent`, if the system has other sources than its files.
    ///
    /// # Arguments
    ///
    /// * `key` - Who is looked for, or `None` for everyone.
    fn ask<T: Entry>(key: Option<Key<'_>>) -> Option<Vec<u8>> {
        if sources(T::LIST).iter().all(|source| source == "files") {
            return None;
        }
        let mut getent = Command::new("getent");
        getent.arg(T::LIST).stdin(Stdio::null());
        match key {
            Some(Key::Name(name)) if name.is_empty() || name.as_bytes().starts_with(b"-") => {
                return None;
            }
            Some(Key::Name(name)) => _ = getent.arg(name),
            Some(Key::Id(id)) => _ = getent.arg(id.to_string()),
            None => {}
        }
        let run = RUNNER.get().copied().unwrap_or(Command::output);
        let output = run(&mut getent).ok()?;
        output.status.success().then_some(output.stdout)
    }

    fn look_up<T: Entry>(key: Key<'_>) -> Option<T> {
        let list = std::fs::read(T::FILE).unwrap_or_default();
        find(&list, key).or_else(|| find(&ask::<T>(Some(key))?, key))
    }

    fn all<T: Entry>() -> Vec<T> {
        let list = ask::<T>(None).or_else(|| std::fs::read(T::FILE).ok());
        entries(&list.unwrap_or_default()).collect()
    }

    /// Returns the user of a name, if there's one.
    ///
    /// # Arguments
    ///
    /// * `name` - The user's name.
    pub fn user_by_name(name: &OsStr) -> Option<User> {
        look_up(Key::Name(name))
    }

    /// Returns the user of a number, if there's one.
    ///
    /// # Arguments
    ///
    /// * `uid` - The user's number.
    pub fn user_by_id(uid: u32) -> Option<User> {
        look_up(Key::Id(uid))
    }

    /// Returns the group of a name, if there's one.
    ///
    /// # Arguments
    ///
    /// * `name` - The group's name.
    pub fn group_by_name(name: &OsStr) -> Option<Group> {
        look_up(Key::Name(name))
    }

    /// Returns the group of a number, if there's one.
    ///
    /// # Arguments
    ///
    /// * `gid` - The group's number.
    pub fn group_by_id(gid: u32) -> Option<Group> {
        look_up(Key::Id(gid))
    }

    /// Returns every user that the system lists.
    pub fn all_users() -> Vec<User> {
        all()
    }

    /// Returns every group that the system lists.
    pub fn all_groups() -> Vec<Group> {
        all()
    }

    /// Returns the numbers of the groups this process is in, besides its own.
    pub fn own_groups() -> Vec<u32> {
        let groups = nix::unistd::getgroups().unwrap_or_default();
        groups.into_iter().map(nix::unistd::Gid::as_raw).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const USERS: &[u8] = b"root:x:0:0:root:/root:/bin/bash\n\
            # a note:x:7:7::/:\n\n+nis:x:8:8::/:\n\
            short:x:9:10\nbad:x:many:10::/:/bin/sh\n\
            na\xefme:x:1000:1000:Some, One:/home/na\xefme:/bin/zsh\nlast:x:1000:5::/l:/bin/sh";

        #[test]
        fn a_user_is_found_by_name_and_by_number() {
            let root: User = find(USERS, Key::Id(0)).unwrap();
            assert_eq!(root.name, "root");
            assert_eq!(root.home, PathBuf::from("/root"));
            assert_eq!(root.shell, PathBuf::from("/bin/bash"));
            assert_eq!(
                find::<User>(USERS, Key::Name(OsStr::new("root"))),
                Some(root)
            );

            let bytes = OsStr::from_bytes(b"na\xefme");
            let named: User = find(USERS, Key::Name(bytes)).unwrap();
            assert_eq!((named.uid, named.gid), (1000, 1000));
            assert_eq!(named.home.as_os_str().as_bytes(), b"/home/na\xefme");
            assert_eq!(find::<User>(USERS, Key::Id(1000)), Some(named));

            let short: User = find(USERS, Key::Id(9)).unwrap();
            assert_eq!((short.gid, short.shell), (10, PathBuf::new()));
        }

        #[test]
        fn what_is_no_entry_is_passed_over() {
            assert_eq!(entries::<User>(USERS).count(), 4);
            assert_eq!(find::<User>(USERS, Key::Name(OsStr::new("bad"))), None);
            assert_eq!(find::<User>(USERS, Key::Id(8)), None);
        }

        #[test]
        fn a_group_needs_no_members() {
            let list = b"root:x:0:\nstaff:x:50:a,b\nplain:x:60";
            let names: Vec<_> = entries::<Group>(list).map(|group| group.gid).collect();
            assert_eq!(names, [0, 50, 60]);
            assert_eq!(
                find::<Group>(list, Key::Name(OsStr::new("staff")))
                    .unwrap()
                    .gid,
                50
            );
        }

        #[test]
        fn the_sources_of_a_list_are_read_as_the_c_library_reads_them() {
            let config = "# passwd: no\npasswd:  files systemd\ngroup:files [SUCCESS=merge] sss # x\n\
                hosts: files mdns4_minimal [ NOTFOUND = return ] dns\n";
            assert_eq!(sources_in(config, "passwd"), ["files", "systemd"]);
            assert_eq!(sources_in(config, "group"), ["files", "sss"]);
            assert_eq!(
                sources_in(config, "hosts"),
                ["files", "mdns4_minimal", "dns"]
            );
            assert_eq!(sources_in(config, "shadow"), [""; 0]);
        }

        #[test]
        fn the_system_itself_is_read() {
            assert_eq!(user_by_id(0).unwrap().name, "root");
            assert_eq!(group_by_name(OsStr::new("root")).unwrap().gid, 0);
            assert!(all_users().iter().any(|user| user.name == "root"));
            assert!(all_groups().iter().any(|group| group.gid == 0));
            assert_eq!(user_by_name(OsStr::new("no one is called so")), None);
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod library {
    use super::{Group, OsStr, User};
    use std::sync::{Mutex, PoisonError};
    use uzers::os::unix::UserExt;

    /// Held by who goes through the system's users or groups: there's one place in each list for
    /// the whole process.
    static LISTING: Mutex<()> = Mutex::new(());

    fn user(found: &uzers::User) -> User {
        User {
            name: found.name().to_owned(),
            uid: found.uid(),
            gid: found.primary_group_id(),
            home: found.home_dir().to_owned(),
            shell: found.shell().to_owned(),
        }
    }

    fn group(found: &uzers::Group) -> Group {
        Group {
            name: found.name().to_owned(),
            gid: found.gid(),
        }
    }

    /// Returns the user of a name, if there's one.
    ///
    /// # Arguments
    ///
    /// * `name` - The user's name.
    pub fn user_by_name(name: &OsStr) -> Option<User> {
        uzers::get_user_by_name(name).as_ref().map(user)
    }

    /// Returns the user of a number, if there's one.
    ///
    /// # Arguments
    ///
    /// * `uid` - The user's number.
    pub fn user_by_id(uid: u32) -> Option<User> {
        uzers::get_user_by_uid(uid).as_ref().map(user)
    }

    /// Returns the group of a name, if there's one.
    ///
    /// # Arguments
    ///
    /// * `name` - The group's name.
    pub fn group_by_name(name: &OsStr) -> Option<Group> {
        uzers::get_group_by_name(name).as_ref().map(group)
    }

    /// Returns the group of a number, if there's one.
    ///
    /// # Arguments
    ///
    /// * `gid` - The group's number.
    pub fn group_by_id(gid: u32) -> Option<Group> {
        uzers::get_group_by_gid(gid).as_ref().map(group)
    }

    /// Returns every user that the system lists.
    pub fn all_users() -> Vec<User> {
        let _one = LISTING.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: nothing else in the process goes through the list meanwhile.
        let users = unsafe { uzers::all_users() };
        users.map(|found| user(&found)).collect()
    }

    /// Returns every group that the system lists.
    pub fn all_groups() -> Vec<Group> {
        let _one = LISTING.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: nothing else in the process goes through the list meanwhile.
        let groups = unsafe { uzers::all_groups() };
        groups.map(|found| group(&found)).collect()
    }

    /// Returns the numbers of the groups this process is in, besides its own.
    pub fn own_groups() -> Vec<u32> {
        let groups = uzers::group_access_list().unwrap_or_default();
        groups.iter().map(uzers::Group::gid).collect()
    }
}
