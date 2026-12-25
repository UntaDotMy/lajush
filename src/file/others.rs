//! The files whose content only the system's own `file` tells apart: it is asked for these alone, several of it at the same time.

use std::io::Read;
use std::path::Path;

use brush_core::escape::{QuoteMode, force_quote};

use crate::tool::Io;

/// The least files that are worth a program of their own, and the most that one is given: its command line has an end.
const FEW: usize = 8;
const MOST: usize = 256;

/// Has the system's program tell what is not known yet. @param io: the command's streams. @param program: the program. @param options: how it is to tell it. @param names: the files. @param known: what each is; gets what is told.
/// @returns whether all was told.
pub(super) fn ask(io: &Io, program: &Path, options: Vec<&str>, names: &[&str], known: &mut [Option<String>]) -> bool {
    let (places, asked): (Vec<usize>, Vec<&str>) =
        known.iter().zip(names).enumerate().filter(|(_, (known, _))| known.is_none()).map(|(at, (_, name))| (at, *name)).unzip();
    let start = force_quote(&program.to_string_lossy(), QuoteMode::SingleQuote) + " -b " + &options.join(" ") + " --";
    let share = asked.len().div_ceil(crate::walk::threads()).clamp(FEW, MOST);
    let mut parts = asked.chunks(share);
    let mut told = Vec::with_capacity(asked.len());
    loop {
        let running: Vec<_> = parts
            .by_ref()
            .take(crate::walk::threads())
            .map(|names| {
                let line = names.iter().fold(start.clone(), |line, name| line + " " + &force_quote(name, QuoteMode::SingleQuote));
                ((io.read_from)(&line), names.len())
            })
            .collect();
        if running.is_empty() {
            break;
        }
        for (started, count) in running {
            let Ok((mut from, program)) = started else { return false };
            let mut text = Vec::new();
            let is_read = from.read_to_end(&mut text).is_ok();
            drop(from);
            let text = brush_core::rawbytes::decode(&text);
            let lines: Vec<String> = text.lines().map(str::to_owned).collect();
            if !is_read || program.wait() != Ok(0) || lines.len() != count {
                return false;
            }
            told.extend(lines);
        }
    }
    places.into_iter().zip(told).for_each(|(at, told)| known[at] = Some(told));
    true
}
