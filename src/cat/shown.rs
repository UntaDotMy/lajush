//! Text as `cat -v` shows it: what is printed as it is goes over 16 bytes at a time.

use super::Show;

/// How many bytes are looked at together.
const MANY: usize = 16;
/// The most that one byte becomes.
const MOST: usize = 4;

/// What each byte becomes, and room for a text.
pub(super) struct Bytes {
    each: [([u8; MOST], u8); 256],
    room: Vec<u8>,
}

impl Bytes {
    /// @param show: how to print; nothing in it may be about lines.
    pub(super) fn new(show: Show) -> Self {
        let each = std::array::from_fn(|byte| {
            let mut shown = Vec::with_capacity(MOST);
            match byte.to_le_bytes()[0] {
                b'\n' if show.ends => shown.extend(b"$\n"),
                b'\n' => shown.push(b'\n'),
                byte => push(byte, show.tabs, &mut shown),
            }
            let mut room = [0; MOST];
            room[..shown.len()].copy_from_slice(&shown);
            (room, shown.len() as u8)
        });
        Self { each, room: Vec::new() }
    }

    /// @param text: a text. @returns it as it is shown.
    pub(super) fn of(&mut self, text: &[u8]) -> &[u8] {
        let most = MOST * text.len() + MANY;
        if self.room.len() < most {
            self.room.resize(most, 0);
        }
        let room = &mut self.room[..most];
        let (mut from, mut to) = (0, 0);
        while from < text.len() {
            if let Some(many) = text[from..].first_chunk::<MANY>() {
                room[to..to + MANY].copy_from_slice(many);
                let plain = plain(many);
                from += plain;
                to += plain;
                if plain == MANY {
                    continue;
                }
            }
            let (shown, len) = &self.each[usize::from(text[from])];
            room[to..to + MOST].copy_from_slice(shown);
            from += 1;
            to += usize::from(*len);
        }
        &room[..to]
    }
}

/// How many bytes are printed as they are before the first that is not. In the sum a byte's highest bit is set where it, or what it is one more or 32 less than, has it: true of the first odd one, whatever it does to those behind it. @param many: the bytes.
#[inline]
fn plain(many: &[u8; MANY]) -> usize {
    const EACH: u128 = u128::MAX / 0xff;
    let many = u128::from_le_bytes(*many);
    let odd = (many | many.wrapping_add(EACH) | many.wrapping_sub(EACH * 32)) & (EACH << 7);
    (odd.trailing_zeros() / 8) as usize
}

/// Adds a byte as `-v` shows it. @param byte: it. @param tabs: whether a tab is shown. @param out: the text so far.
pub(super) fn push(byte: u8, tabs: bool, out: &mut Vec<u8>) {
    match byte {
        9 if !tabs => out.push(byte),
        0..=31 => out.extend([b'^', byte + 64]),
        32..=126 => out.push(byte),
        127 => out.extend(b"^?"),
        128..=159 => out.extend([b'M', b'-', b'^', byte - 64]),
        160..=254 => out.extend([b'M', b'-', byte - 128]),
        255 => out.extend(b"M-^?"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cat::Numbering;

    #[test]
    fn every_byte_is_shown_wherever_it_stands() {
        for (tabs, ends) in [(true, true), (false, true), (true, false), (false, false)] {
            let show = Show { number: Numbering::None, squeeze_blank: false, tabs, ends, nonprinting: true };
            let mut bytes = Bytes::new(show);
            for byte in 0..=255_u8 {
                for before in 0..40 {
                    let mut text = vec![b'a'; before];
                    text.extend([byte, byte, b'~', b' ', byte]);
                    text.resize(before + 24, b'z');
                    let mut want = Vec::new();
                    for byte in &text {
                        match byte {
                            b'\n' if ends => want.extend(b"$\n"),
                            b'\n' => want.push(b'\n'),
                            byte => push(*byte, tabs, &mut want),
                        }
                    }
                    assert_eq!(bytes.of(&text), want, "{byte} behind {before}");
                }
            }
        }
    }
}
