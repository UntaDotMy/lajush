//! A long file read by a thread of its own, part by part, while what was read before is used.

use std::io::{self, Read};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};

use crate::input::{Room, Source};
use crate::stop::Here;

/// From how many bytes on that is worth a thread.
const LONG: u64 = 1 << 20;

/// How large a part is.
const PART: usize = 1 << 18;

/// How many parts may be read ahead.
const PARTS: usize = 3;

/// The parts of a file, one after another.
pub(crate) struct Parts {
    /// Gives a part's room back, to be read into again.
    empty: Sender<Room>,
    full: Receiver<io::Result<(Room, usize)>>,
    now: Option<Room>,
}

impl Parts {
    /// The next part; an empty one is the end. The reader says how it ended before it goes, unless it was told to stop, as this thread is then.
    pub(crate) fn next(&mut self) -> io::Result<&[u8]> {
        crate::stop::check();
        if let Some(room) = self.now.take() {
            let _ = self.empty.send(room);
        }
        let (room, got) = self.full.recv().map_err(|_| io::Error::from(io::ErrorKind::Interrupted))??;
        Ok(&self.now.insert(room)[..got])
    }
}

/// Uses a file while another thread reads it. @param source: the file. @param work: uses it. @returns what that gives, or the file where it is short or no thread can be had.
pub(crate) fn while_read<T, F>(source: Source, work: F) -> Result<T, Box<Source>>
where
    F: FnOnce(&mut Parts) -> T,
{
    if !source.is_regular() || source.metadata().len() < LONG || crate::walk::threads() < 2 {
        return Err(Box::new(source));
    }
    let here = Here::now();
    std::thread::scope(|scope| {
        let ((empty, to_read), (full, read), (give, given)) = (channel(), sync_channel(PARTS), channel());
        let reader = move || {
            if let Ok(source) = given.recv() {
                read_ahead(source, &to_read, &full, || here.is_told());
            }
        };
        if std::thread::Builder::new().spawn_scoped(scope, reader).is_err() {
            return Err(Box::new(source));
        }
        let _ = give.send(source);
        for _ in 0..PARTS {
            let mut room = Room::new();
            room.resize(PART, 0);
            let _ = empty.send(room);
        }
        Ok(work(&mut Parts { empty, full: read, now: None }))
    })
}

/// Reads a file into one room after another. @param source: the file. @param empty: gives rooms. @param full: gets each with how much was read, the last with nothing or why not. @param is_over: whether nobody wants it any more.
fn read_ahead(mut source: Source, empty: &Receiver<Room>, full: &SyncSender<io::Result<(Room, usize)>>, is_over: impl Fn() -> bool) {
    while let Ok(mut room) = empty.recv() {
        let got = loop {
            match source.read(&mut room) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                _ if is_over() => return,
                got => break got,
            }
        };
        let is_last = !matches!(got, Ok(1..));
        if full.send(got.map(|got| (room, got))).is_err() || is_last {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_file_comes_whole_and_in_order() {
        let folder = std::env::temp_dir().join(format!("lajush-parts-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("f");
        for size in [0, 1000, LONG as usize - 1, LONG as usize, 5 * PART, 5 * PART + 7] {
            let bytes: Vec<u8> = (0..size).map(|at| (at / 251 + at) as u8).collect();
            std::fs::write(&path, &bytes).unwrap();
            let read = while_read(Source::open(&path).unwrap(), |parts| {
                let mut all = vec![];
                loop {
                    let part = parts.next().unwrap();
                    if part.is_empty() {
                        return all;
                    }
                    all.extend_from_slice(part);
                }
            });
            match read {
                Ok(all) => assert!(all == bytes, "{size}"),
                Err(_) => assert!(size < LONG as usize || crate::walk::threads() < 2, "{size}"),
            }
            let _ = while_read(Source::open(&path).unwrap(), |parts| parts.next().unwrap().len());
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
