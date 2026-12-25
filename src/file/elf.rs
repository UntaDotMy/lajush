//! ELF programs, libraries and objects in the words of `file`.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

/// Types of parts of a program, of sections, and of entries of the dynamic one.
const PART_DYNAMIC: u32 = 2;
const PART_INTERPRETER: u32 = 3;
const SECTION_SYMBOLS: u32 = 2;
const SECTION_NOTE: u32 = 7;
const NEEDS: u64 = 1;
const FLAGS_1: u64 = 0x6fff_fffb;
const IS_PIE: u64 = 0x0800_0000;

/// The most that is read of a part or section: what one with more holds is not known here.
const LARGEST: u64 = 1 << 20;

/// A file in the layout that it says it has.
struct Elf<'a> {
    file: &'a mut File,
    is_64: bool,
    is_big: bool,
}

impl Elf<'_> {
    /// @param bytes: where a number is. @param at: from where. @param size: how many bytes it has.
    fn number(&self, bytes: &[u8], at: usize, size: usize) -> Option<u64> {
        let bytes = bytes.get(at..at + size)?;
        // @param number: the bytes before. @param byte: the next.
        let join = |number: u64, byte: &u8| number << 8 | u64::from(*byte);
        Some(if self.is_big { bytes.iter().fold(0, join) } else { bytes.iter().rev().fold(0, join) })
    }

    /// One of two places, by the size of an address. @param small: with 32 bits. @param large: with 64.
    const fn at(&self, small: usize, large: usize) -> usize {
        if self.is_64 { large } else { small }
    }

    /// A number as large as an address. @param bytes: where it is. @param small: where with 32 bits. @param large: where with 64.
    fn address(&self, bytes: &[u8], small: usize, large: usize) -> Option<u64> {
        self.number(bytes, self.at(small, large), self.at(4, 8))
    }

    /// Reads a piece of the file. @param from: where it begins. @param size: how long it is.
    fn read(&mut self, from: u64, size: u64) -> Option<Vec<u8>> {
        if size > LARGEST {
            return None;
        }
        let mut bytes = vec![0; usize::try_from(size).ok()?];
        self.file.seek(SeekFrom::Start(from)).ok()?;
        self.file.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }

    /// What the dynamic section says: whether it has flags, whether it needs other libraries, and whether it is a program that can be put anywhere. @param bytes: the section.
    fn dynamic(&self, bytes: &[u8]) -> Option<(bool, bool, bool)> {
        let (mut has_flags, mut is_needy, mut is_pie) = (false, false, false);
        for entry in bytes.chunks_exact(self.at(8, 16)) {
            match (self.address(entry, 0, 0)?, self.address(entry, 4, 8)?) {
                (0, _) => break,
                (NEEDS, _) => is_needy = true,
                (FLAGS_1, flags) => (has_flags, is_pie) = (true, flags & IS_PIE != 0),
                _ => {}
            }
        }
        Some((has_flags, is_needy, is_pie))
    }

    /// Notes in words; of the numbers that tell a build none is told behind the linker's. @param bytes: a section of them. @param align: what they are aligned to. @param words: gets them, and has those of the sections before. @returns nothing if one of them is unknown here.
    fn notes(&self, bytes: &[u8], align: usize, words: &mut String) -> Option<()> {
        let mut at = 0;
        while at + 12 <= bytes.len() {
            let mut sizes = [0; 3];
            for (index, size) in sizes.iter_mut().enumerate() {
                *size = usize::try_from(self.number(bytes, at + 4 * index, 4)?).ok()?;
            }
            let [name_size, size, kind] = sizes;
            let name = bytes.get(at + 12..at + 12 + name_size)?;
            let from = (at + 12 + name_size).next_multiple_of(align);
            let note = bytes.get(from..from + size)?;
            at = (from + size).next_multiple_of(align);
            match (name, kind, size) {
                (b"GNU\0", 1, 16) => {
                    let system =
                        ["GNU/Linux", "GNU", "Solaris", "kFreeBSD", "kNetBSD"].get(usize::try_from(self.number(note, 0, 4)?).ok()?)?;
                    let version: Option<Vec<_>> = (1..4).map(|part| Some(self.number(note, 4 * part, 4)?.to_string())).collect();
                    *words += &format!(", for {system} {}", version?.join("."));
                }
                (b"GNU\0", 3, _) | (b"Go\0\0", 4, _) if words.contains(", BuildID[") => {}
                (b"GNU\0", 3, 8 | 16 | 20) => {
                    let method = if size == 8 {
                        "xxHash"
                    } else if size == 16 {
                        "md5/uuid"
                    } else {
                        "sha1"
                    };
                    let digits: String = note.iter().map(|byte| format!("{byte:02x}")).collect();
                    *words += &format!(", BuildID[{method}]={digits}");
                }
                (b"Go\0\0", 4, _) => *words += &format!(", Go BuildID={}", std::str::from_utf8(note).ok()?),
                (b"GNU\0", 2 | 4 | 5, _) | (b"stapsdt\0" | b"FDO\0", ..) => {}
                _ => return None,
            }
        }
        Some(())
    }

    /// How a program is linked, in words, and whether it is one that can be put anywhere. @param head: the start of the file.
    fn linked(&mut self, head: &[u8]) -> Option<(String, bool)> {
        let (from, size, count) = self.table(head, (28, 32), (42, 54))?;
        let (mut is_dynamic, mut has_flags, mut is_needy, mut is_pie) = (false, false, false, false);
        let mut interpreter = String::new();
        for part in self.read(from, size * count)?.chunks_exact(usize::try_from(size).ok()?) {
            let kind = u32::try_from(self.number(part, 0, 4)?).ok()?;
            let (from, size) = (self.address(part, 4, 8)?, self.address(part, 16, 32)?);
            if kind == PART_DYNAMIC {
                let bytes = self.read(from, size)?;
                is_dynamic = true;
                let (flags, needs, pie) = self.dynamic(&bytes)?;
                (has_flags, is_needy, is_pie) = (has_flags | flags, is_needy | needs, pie);
            } else if kind == PART_INTERPRETER {
                is_needy = true;
                let bytes = self.read(from, size)?;
                interpreter = format!(", interpreter {}", std::str::from_utf8(bytes.split(|byte| *byte == 0).next()?).ok()?);
            }
        }
        let style = match is_dynamic {
            true if has_flags && !is_needy => "static-pie",
            true => "dynamically",
            false => "statically",
        };
        Some((format!(", {style} linked{interpreter}"), is_pie))
    }

    /// Where a table of the file is, how large an entry of it, and how many there are. @param head: the start of the file. @param place: where that stands, with 32 and with 64 bits. @param size: where the size stands, which the number is behind.
    fn table(&self, head: &[u8], place: (usize, usize), size: (usize, usize)) -> Option<(u64, u64, u64)> {
        let from = self.address(head, place.0, place.1)?;
        let at = self.at(size.0, size.1);
        let (size, count) = (self.number(head, at, 2)?, self.number(head, at + 2, 2)?);
        (count > 0 && size >= 32).then_some((from, size, count))
    }

    /// What the sections say, in words. @param head: the start of the file.
    fn sections(&mut self, head: &[u8]) -> Option<String> {
        let (from, size, count) = self.table(head, (32, 40), (46, 58))?;
        let table = self.read(from, size * count)?;
        let sections: Vec<&[u8]> = table.chunks_exact(usize::try_from(size).ok()?).collect();
        let names = sections.get(usize::try_from(self.number(head, self.at(50, 62), 2)?).ok()?)?;
        let (names_from, names_size) = (self.address(names, 16, 24)?, self.address(names, 20, 32)?);
        let names = self.read(names_from, names_size)?;
        let (mut words, mut has_symbols, mut has_debug) = (String::new(), false, false);
        for section in sections {
            let name = names.get(usize::try_from(self.number(section, 0, 4)?).ok()?..)?;
            has_debug |= name.starts_with(b".debug_info\0");
            let kind = u32::try_from(self.number(section, 4, 4)?).ok()?;
            has_symbols |= kind == SECTION_SYMBOLS;
            if kind == SECTION_NOTE {
                let (from, size) = (self.address(section, 16, 24)?, self.address(section, 20, 32)?);
                let align = usize::try_from(self.address(section, 32, 48)?).ok().filter(|align| matches!(align, 4 | 8))?;
                let bytes = self.read(from, size)?;
                self.notes(&bytes, align, &mut words)?;
            }
        }
        words += if has_debug { ", with debug_info" } else { "" };
        words += if has_debug || has_symbols { ", not stripped" } else { ", stripped" };
        Some(words)
    }
}

/// What a processor is called. @param number: the one that stands for it.
const fn machine(number: u64) -> Option<&'static str> {
    Some(match number {
        3 => "Intel 80386",
        62 => "x86-64",
        183 => "ARM aarch64",
        _ => return None,
    })
}

/// An ELF file in words, and its MIME type. @param file: it. @returns nothing if it is none, or has something that is not known here.
pub(super) fn kind(file: &mut File) -> Option<(String, &'static str)> {
    let mut head = [0; 64];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut head).ok()?;
    if !head.starts_with(b"\x7fELF") || !matches!((head[4], head[5]), (1 | 2, 1 | 2)) {
        return None;
    }
    let mut elf = Elf { file, is_64: head[4] == 2, is_big: head[5] == 2 };
    let (kind, processor, version) = (elf.number(&head, 16, 2)?, machine(elf.number(&head, 18, 2)?)?, elf.number(&head, 20, 4)?);
    let system = match head[7] {
        0 => "SYSV",
        3 => "GNU/Linux",
        _ => return None,
    };
    if version != 1 || head[8] != 0 {
        return None;
    }
    let (linked, is_pie) = if matches!(kind, 2 | 3) { elf.linked(&head)? } else { (String::new(), false) };
    let (name, mime) = match kind {
        1 => ("relocatable", "application/x-object"),
        2 => ("executable", "application/x-executable"),
        3 if is_pie => ("pie executable", "application/x-pie-executable"),
        3 => ("shared object", "application/x-sharedlib"),
        _ => return None,
    };
    let sections = elf.sections(&head)?;
    let (bits, order) = (if elf.is_64 { 64 } else { 32 }, if elf.is_big { "MSB" } else { "LSB" });
    Some((format!("ELF {bits}-bit {order} {name}, {processor}, version 1 ({system}){linked}{sections}"), mime))
}
