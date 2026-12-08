//! A command's output as the server keeps it: raw bytes with a size cap.
//!
//! Up to the cap everything is kept. Past it the first half and the last
//! half are kept and the middle is dropped, so an agent still sees how the
//! output started and how it ended. Bytes are decoded only at the end, so a
//! character split across chunks is never broken.

use std::collections::VecDeque;

/// One output stream, capped at a fixed number of bytes.
pub struct Capped {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    head_cap: usize,
    tail_cap: usize,
    total: u64,
}

impl Capped {
    /// Keeps at most `cap` bytes (at least one).
    pub fn new(cap: usize) -> Self {
        let head_cap = cap.max(1).div_ceil(2);
        Self { head: Vec::new(), tail: VecDeque::new(), head_cap, tail_cap: cap.max(1) - head_cap, total: 0 }
    }

    /// Adds bytes the command wrote.
    pub fn push(&mut self, mut bytes: &[u8]) {
        self.total += bytes.len() as u64;
        let room = self.head_cap - self.head.len();
        let (to_head, rest) = bytes.split_at(room.min(bytes.len()));
        self.head.extend_from_slice(to_head);
        bytes = rest;
        if bytes.len() >= self.tail_cap {
            self.tail.clear();
            self.tail.extend(&bytes[bytes.len() - self.tail_cap..]);
            return;
        }
        let over = (self.tail.len() + bytes.len()).saturating_sub(self.tail_cap);
        self.tail.drain(..over);
        self.tail.extend(bytes);
    }

    /// Bytes written so far, kept or not.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Bytes held now; never more than the cap.
    pub fn held(&self) -> usize {
        self.head.len() + self.tail.len()
    }

    /// The kept output as text. Invalid UTF-8 becomes U+FFFD. When bytes were
    /// dropped, a line saying how many stands where they were; the cut is
    /// moved to character boundaries on both sides.
    pub fn finish(self) -> String {
        let Self { mut head, tail, total, .. } = self;
        let mut tail = Vec::from(tail);
        let dropped = total - (head.len() + tail.len()) as u64;
        if dropped == 0 {
            head.append(&mut tail);
            return String::from_utf8_lossy(&head).into_owned();
        }
        let head_cut = incomplete_end(&head);
        head.truncate(head.len() - head_cut);
        let tail_cut = tail.iter().take(3).take_while(|&&b| is_continuation(b)).count();
        let tail = &tail[tail_cut..];
        let cut = dropped + (head_cut + tail_cut) as u64;
        format!("{}\n[... {cut} bytes cut ...]\n{}", String::from_utf8_lossy(&head), String::from_utf8_lossy(tail))
    }
}

fn is_continuation(b: u8) -> bool {
    b & 0xC0 == 0x80
}

/// How many bytes at the end of `b` start a character that is not complete.
fn incomplete_end(b: &[u8]) -> usize {
    for back in 1..=b.len().min(3) {
        let lead = b[b.len() - back];
        if is_continuation(lead) {
            continue;
        }
        let needs = match lead {
            0xF0.. => 4,
            0xE0.. => 3,
            0xC0.. => 2,
            _ => 1,
        };
        return if needs > back { back } else { 0 };
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(cap: usize, pieces: &[&[u8]]) -> Capped {
        let mut c = Capped::new(cap);
        for p in pieces {
            c.push(p);
        }
        c
    }

    #[test]
    fn output_under_the_cap_is_kept_whole() {
        let e = "é".as_bytes();
        let c = feed(16, &[b"ab", &e[..1], &e[1..], b"", b"cd"]);
        assert_eq!(c.total(), 6);
        assert_eq!(c.finish(), "abécd");
        assert_eq!(feed(6, &[b"abcdef"]).finish(), "abcdef");
        assert_eq!(feed(1, &[]).finish(), "");
    }

    #[test]
    fn a_character_across_the_half_way_point_is_not_cut() {
        // cap 4: head holds 2 bytes, tail 2; "aé" + "b" fills it exactly.
        let c = feed(4, &["aé".as_bytes(), b"b"]);
        assert_eq!(c.finish(), "aéb");
    }

    #[test]
    fn output_over_the_cap_keeps_both_ends() {
        let c = feed(10, &[b"0123456789", b"abcdefghij"]);
        assert_eq!(c.total(), 20);
        assert_eq!(c.finish(), "01234\n[... 10 bytes cut ...]\nfghij");
    }

    #[test]
    fn cuts_move_to_character_boundaries() {
        // A 6-byte cap over "ééé…" keeps 3 + 3 bytes: the head would end and
        // the tail start inside a character.
        let text = "é".repeat(20);
        let c = feed(6, &[text.as_bytes()]);
        let out = c.finish();
        assert!(!out.contains('\u{fffd}'), "{out:?}");
        let (head, rest) = out.split_once("\n[... ").unwrap();
        let (cut, tail) = rest.split_once(" bytes cut ...]\n").unwrap();
        assert!(head.chars().all(|ch| ch == 'é') && tail.chars().all(|ch| ch == 'é'));
        assert_eq!(head.len() + tail.len() + cut.parse::<usize>().unwrap(), 40);
    }

    #[test]
    fn invalid_bytes_become_replacement_characters() {
        assert_eq!(feed(8, &[b"a\xffb"]).finish(), "a\u{fffd}b");
    }

    #[test]
    fn memory_stays_bounded_for_huge_output() {
        let chunk = vec![b'x'; 65_527];
        let mut c = Capped::new(32 * 1024);
        for _ in 0..1600 {
            c.push(&chunk);
            assert!(c.held() <= 32 * 1024);
        }
        assert_eq!(c.total(), 65_527 * 1600);
        let out = c.finish();
        assert!(out.len() < 33 * 1024 && out.ends_with('x'));
    }
}
