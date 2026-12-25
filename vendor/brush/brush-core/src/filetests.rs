//! What `test`, `[` and `[[` ask about files.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use brush_parser::ast::{BinaryPredicate, UnaryPredicate as Test};

use crate::openfiles::OpenFile;
use crate::sys::fs::PathExt;
use crate::{ExecutionParameters, Shell, extensions, sys};

/// What a name in a file test stands for.
enum Tested {
    /// A file that the system can be asked about by its path.
    Path(PathBuf),
    /// An open file that has no path: a pipe, or else a device such as Windows' null device.
    Open {
        /// Whether it's a device.
        is_device: bool,
    },
}

/// Returns what a name stands for: one such as `/dev/stdin` for what the command has open there.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The parameters of the command that asks.
/// * `name` - The name.
fn tested(
    shell: &Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    name: &str,
) -> Tested {
    let path = Path::new(name);
    let null = || sys::fs::try_open_special_file(path)?.ok();
    let open = params.named(shell, path);
    match open.or_else(|| null().map(OpenFile::from)) {
        Some(open) if sys::fs::path_of_open_file(&open).is_none() => Tested::Open {
            is_device: sys::fs::is_device(&open),
        },
        _ => Tested::Path(shell.absolute_path_for(path, params)),
    }
}

/// Applies a test of one file; returns `None` if the test is not about a file.
///
/// # Arguments
///
/// * `test` - The test.
/// * `shell` - The shell.
/// * `params` - The parameters of the command that asks.
/// * `name` - The file's name.
pub(crate) fn of_one(
    test: &Test,
    shell: &Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    name: &str,
) -> Option<bool> {
    let ask: fn(&Path) -> bool = match test {
        Test::FileExists | Test::FileExistsWrittenA => Path::exists,
        Test::FileExistsAndIsBlockSpecialFile => PathExt::exists_and_is_block_device,
        Test::FileExistsAndIsCharSpecialFile => PathExt::exists_and_is_char_device,
        Test::FileExistsAndIsDir => Path::is_dir,
        Test::FileExistsAndIsRegularFile => Path::is_file,
        Test::FileExistsAndIsSetgid => PathExt::exists_and_is_setgid,
        Test::FileExistsAndIsSymlink | Test::FileExistsAndIsSymlinkWrittenL => Path::is_symlink,
        Test::FileExistsAndHasStickyBit => PathExt::exists_and_is_sticky_bit,
        Test::FileExistsAndIsFifo => PathExt::exists_and_is_fifo,
        Test::FileExistsAndIsReadable => PathExt::readable,
        Test::FileExistsAndIsNotZeroLength => |path| path.metadata().is_ok_and(|it| it.len() > 0),
        Test::FileExistsAndIsSetuid => PathExt::exists_and_is_setuid,
        Test::FileExistsAndIsWritable => PathExt::writable,
        Test::FileExistsAndIsExecutable => PathExt::executable,
        Test::FileExistsAndOwnedByEffectiveGroupId => PathExt::exists_and_is_groups,
        Test::FileExistsAndModifiedSinceLastRead => is_changed,
        Test::FileExistsAndOwnedByEffectiveUserId => PathExt::exists_and_is_users,
        Test::FileExistsAndIsSocket => PathExt::exists_and_is_socket,
        Test::FdIsOpenTerminal
        | Test::ShellOptionEnabled
        | Test::ShellVariableIsSetAndAssigned
        | Test::ShellVariableIsSetAndNameRef
        | Test::StringHasNonZeroLength
        | Test::StringHasZeroLength => return None,
    };
    Some(match tested(shell, params, name) {
        Tested::Path(path) => ask(&path),
        Tested::Open { is_device } => match test {
            Test::FileExistsAndIsCharSpecialFile => is_device,
            Test::FileExistsAndIsFifo => !is_device,
            Test::FileExists
            | Test::FileExistsWrittenA
            | Test::FileExistsAndIsSymlink
            | Test::FileExistsAndIsSymlinkWrittenL
            | Test::FileExistsAndIsReadable
            | Test::FileExistsAndIsWritable => true,
            _ => false,
        },
    })
}

/// Returns whether a file was written to after it was last read.
///
/// # Arguments
///
/// * `path` - The file.
fn is_changed(path: &Path) -> bool {
    path.metadata().is_ok_and(|metadata| {
        let read = metadata.accessed().ok();
        read.is_some_and(|read| metadata.modified().is_ok_and(|written| written > read))
    })
}

/// Applies a test of two files; returns `None` if the test is not about files.
///
/// # Arguments
///
/// * `test` - The test.
/// * `shell` - The shell.
/// * `params` - The parameters of the command that asks.
/// * `left` - One file's name.
/// * `right` - The other's.
pub(crate) fn of_two(
    test: &BinaryPredicate,
    shell: &Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    left: &str,
    right: &str,
) -> Option<bool> {
    let ask: fn(&Path, &Path) -> bool = match test {
        BinaryPredicate::FilesReferToSameDeviceAndInodeNumbers => is_same,
        BinaryPredicate::LeftFileIsNewerOrExistsWhenRightDoesNot => is_newer,
        BinaryPredicate::LeftFileIsOlderOrDoesNotExistWhenRightDoes => {
            |left, right| is_newer(right, left)
        }
        _ => return None,
    };
    let path = |name: &str| shell.absolute_path_for(Path::new(name), params);
    Some(ask(&path(left), &path(right)))
}

/// Returns whether two paths lead to one file; no file is that of a path that leads to none.
///
/// # Arguments
///
/// * `left` - One path.
/// * `right` - The other.
fn is_same(left: &Path, right: &Path) -> bool {
    let of_left = left.get_device_and_inode();
    of_left.is_ok_and(|left| {
        right
            .get_device_and_inode()
            .is_ok_and(|right| left == right)
    })
}

/// Returns whether a file was written to after another, or is there where the other is not.
///
/// # Arguments
///
/// * `left` - The file.
/// * `right` - The other.
fn is_newer(left: &Path, right: &Path) -> bool {
    let written = |path: &Path| -> Option<SystemTime> { path.metadata().ok()?.modified().ok() };
    written(left).is_some_and(|left| written(right).is_none_or(|right| left > right))
}
