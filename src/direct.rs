//! A command that is only a program with plain words, as `/usr/bin/python3 build.py --all`: what a new shell would start for it is known without one, and so the program starts at once. Any doubt leaves it to the shell, which also says what is wrong with a program that cannot be started.

use std::ffi::CString;
use std::os::unix::ffi::OsStringExt;

use brush_core::lone::{self, Lone};

/// A program, and all that it takes to start it.
pub(crate) struct Direct {
    pub(crate) program: CString,
    pub(crate) args: Vec<CString>,
    pub(crate) env: Vec<CString>,
    /// The command, as a shell shows it.
    pub(crate) text: String,
}

/// Lists for the system: where each text is, and nothing at the end. @param texts: the texts, which stay where they are.
pub(crate) fn pointers(texts: &[CString]) -> Vec<*const libc::c_char> {
    texts.iter().map(|text| text.as_ptr()).chain([std::ptr::null()]).collect()
}

impl Direct {
    /// What a new shell would start; nothing if it takes the shell to tell. @param command: the command.
    pub(crate) fn of(command: &str) -> Option<Self> {
        let lone = Lone::read(command)?;
        let name = lone.words.first()?;
        if crate::engine::COMMANDS.has(name) {
            return None;
        }
        let dir = std::env::current_dir().ok()?;
        let program = lone::find(name, &dir)?;
        let env = lone::environment(std::env::vars_os(), &program, &dir)?;
        // @param text: a word or variable.
        let text = |text: std::ffi::OsString| CString::new(text.into_vec()).ok();
        Some(Self {
            program: text(program.into_os_string())?,
            args: lone.words.iter().map(|word| text(brush_core::rawbytes::to_os(word).into_owned())).collect::<Option<_>>()?,
            env: env.into_iter().map(text).collect::<Option<_>>()?,
            text: lone.text,
        })
    }

    /// Has the program take this process's place. Returns only if it cannot be started.
    pub(crate) fn take_place(&self) {
        let (args, env) = (pointers(&self.args), pointers(&self.env));
        let ignores_pipe = crate::os_signals::is_pipe_ignored_at_start();
        // SAFETY: a set of zeros is a valid one, and everything lives until the program has taken over.
        unsafe {
            let none: libc::sigset_t = std::mem::zeroed();
            let mut before = none;
            libc::sigprocmask(libc::SIG_SETMASK, &raw const none, &raw mut before);
            if !ignores_pipe {
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            }
            libc::execve(self.program.as_ptr(), args.as_ptr(), env.as_ptr());
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            libc::sigprocmask(libc::SIG_SETMASK, &raw const before, std::ptr::null_mut());
        }
    }
}

/// Whether the system has this program trust its environment less than others: a shell looks at more then. @returns so.
pub(crate) fn is_guarded() -> bool {
    // SAFETY: a plain number.
    unsafe { libc::getauxval(libc::AT_SECURE) != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_certain_is_started_at_once() {
        for command in
            ["echo x", "/bin/echo $x", "/bin/echo *", "/bin/echo x; true", "A=1 /bin/echo", "no-such-program-here", "bash -c x", ""]
        {
            assert!(Direct::of(command).is_none(), "{command}");
        }
        let found = Direct::of(" /bin/echo  'a b' \"c\"d ").unwrap();
        assert_eq!(found.program.as_c_str(), c"/bin/echo");
        assert_eq!(found.args, [c"/bin/echo", c"a b", c"cd"].map(ToOwned::to_owned));
        assert_eq!(found.text, "/bin/echo 'a b' \"c\"d");
        assert!(found.env.contains(&c"_=/bin/echo".to_owned()));
    }
}
