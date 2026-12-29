//! Writes the live ISO to a USB stick, with a config in the file that the ISO reserves for it.

use std::io::{self, Read, Seek, SeekFrom, Write};

use super::handover::{MARK, SPACE};

/// Windows only writes whole sectors to a disk, and larger pieces are faster.
const PIECE: usize = 1 << 20;
/// Files on an ISO start at a multiple of this.
const SECTOR: usize = 2048;

/// Returns where the ISO reserves space for a handover. `None` when it doesn't, or when something
/// is there already.
///
/// # Errors
///
/// Fails when the ISO can't be read.
pub(crate) fn reserved_place(iso: &mut (impl Read + Seek)) -> io::Result<Option<u64>> {
    iso.seek(SeekFrom::Start(0))?;
    let mut piece = vec![0; PIECE];
    let mut start = 0;
    let mut candidates = Vec::new();
    loop {
        let length = read_piece(iso, &mut piece)?;
        let sectors = piece[..length].chunks(SECTOR).enumerate();
        candidates.extend(
            sectors
                .filter(|(_, sector)| sector.starts_with(MARK))
                .map(|(number, _)| start + (number * SECTOR) as u64),
        );
        start += length as u64;
        if length < PIECE {
            break;
        }
    }
    let mut found = None;
    let mut file = vec![0; SPACE];
    for place in candidates {
        iso.seek(SeekFrom::Start(place))?;
        let length = read_piece(iso, &mut file)?;
        // The mark is also in tuxsculpt itself, but not with this after it.
        let is_empty = length == SPACE && file[MARK.len()..].iter().all(|byte| *byte == b'\n');
        if is_empty && found.replace(place).is_some() {
            return Ok(None);
        }
    }
    Ok(found)
}

/// An ISO with other bytes at one place.
pub(crate) struct Image<'a, R> {
    pub(crate) iso: &'a mut R,
    pub(crate) bytes: u64,
    /// The bytes that replace the ones at a place.
    pub(crate) handover: Option<(u64, &'a [u8])>,
}

impl<R: Read + Seek> Image<'_, R> {
    /// Reads the piece that starts at `start`. A last piece that isn't full ends with zeros.
    fn piece(&mut self, start: u64, piece: &mut [u8]) -> io::Result<()> {
        self.iso.seek(SeekFrom::Start(start))?;
        let length = read_piece(self.iso, piece)?;
        piece[length..].fill(0);
        let Some((place, bytes)) = self.handover else {
            return Ok(());
        };
        for (offset, byte) in (start..).zip(piece.iter_mut()) {
            let position = offset.checked_sub(place).map(usize::try_from);
            if let Some(Ok(position)) = position
                && let Some(new) = bytes.get(position)
            {
                *byte = *new;
            }
        }
        Ok(())
    }

    fn starts(&self) -> impl Iterator<Item = u64> + use<R> {
        (0..self.bytes).step_by(PIECE)
    }

    /// Writes everything to `device`. `progress` gets the share that's done, from 0 to 100.
    ///
    /// # Errors
    ///
    /// Fails when the ISO can't be read or the device can't be written.
    pub(crate) fn write(
        &mut self,
        device: &mut (impl Write + Seek),
        mut progress: impl FnMut(u64),
    ) -> io::Result<()> {
        let mut piece = vec![0; PIECE];
        // The start has the partition table. When it's written last, an interrupted stick never looks
        // complete, and Windows doesn't mount it in between.
        for start in self.starts().skip(1).chain([0]) {
            self.piece(start, &mut piece)?;
            device.seek(SeekFrom::Start(start))?;
            device.write_all(&piece)?;
            if start > 0 {
                progress(start * 100 / self.bytes);
            }
        }
        device.flush()
    }

    /// Returns whether `device` has everything.
    ///
    /// # Errors
    ///
    /// Fails when one of them can't be read.
    pub(crate) fn is_on(&mut self, device: &mut (impl Read + Seek)) -> io::Result<bool> {
        let (mut expected, mut found) = (vec![0; PIECE], vec![0; PIECE]);
        for start in self.starts() {
            self.piece(start, &mut expected)?;
            device.seek(SeekFrom::Start(start))?;
            device.read_exact(&mut found)?;
            if expected != found {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Reads until `piece` is full or nothing is left. Returns how much was read.
fn read_piece(from: &mut impl Read, piece: &mut [u8]) -> io::Result<usize> {
    let mut length = 0;
    while length < piece.len() {
        match from.read(&mut piece[length..]) {
            Ok(0) => break,
            Ok(read) => length += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(length)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    /// An ISO of 3.5 MiB whose reserved file crosses the border between 2 pieces.
    const PLACE: usize = PIECE / 2;

    fn iso() -> Vec<u8> {
        let mut iso: Vec<u8> = (0..PIECE * 7 / 2)
            .map(|at| u8::try_from(at % 251).unwrap())
            .collect();
        iso[PLACE..PLACE + SPACE].fill(b'\n');
        iso[PLACE..][..MARK.len()].copy_from_slice(MARK);
        iso
    }

    #[test]
    fn the_reserved_place_is_found_once() {
        let mut iso = iso();
        // tuxsculpt itself has the mark too, and it can be at the start of a sector.
        iso[PIECE * 3..][..MARK.len()].copy_from_slice(MARK);
        let found = reserved_place(&mut Cursor::new(&iso)).unwrap();
        assert_eq!(found, Some(PLACE as u64));
        iso[PLACE + SPACE - 1] = b'x';
        assert_eq!(reserved_place(&mut Cursor::new(&iso)).unwrap(), None);
    }

    #[test]
    fn a_stick_has_the_iso_with_the_config_in_it() {
        let original = iso();
        let handover = vec![b'h'; SPACE];
        let mut iso = Cursor::new(&original);
        let mut image = Image {
            iso: &mut iso,
            bytes: original.len() as u64,
            handover: Some((PLACE as u64, &handover)),
        };
        let mut stick = Cursor::new(vec![9; PIECE * 5]);
        let mut shown = Vec::new();
        image.write(&mut stick, |share| shown.push(share)).unwrap();
        assert!(shown.is_sorted() && shown.len() == 3, "{shown:?}");
        assert!(image.is_on(&mut stick).unwrap());
        let stick = stick.into_inner();
        let end = PLACE + SPACE;
        assert!(stick[..PLACE] == original[..PLACE] && stick[PLACE..end] == handover[..]);
        assert!(stick[end..original.len()] == original[end..]);
        // Only whole pieces are written.
        assert!(
            stick[original.len()..PIECE * 4]
                .iter()
                .all(|byte| *byte == 0)
        );
        assert_eq!(stick[PIECE * 4], 9);
        let mut damaged = Cursor::new(stick);
        damaged.get_mut()[PLACE + 7] = 0;
        assert!(!image.is_on(&mut damaged).unwrap());
    }

    /// Fails after a number of pieces.
    struct Unplugged(Cursor<Vec<u8>>, usize);

    impl Write for Unplugged {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.1 = self.1.checked_sub(1).ok_or(io::ErrorKind::NotConnected)?;
            self.0.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Seek for Unplugged {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.0.seek(to)
        }
    }

    #[test]
    fn an_interrupted_stick_does_not_start() {
        let original = iso();
        let mut image = Image {
            iso: &mut Cursor::new(&original),
            bytes: original.len() as u64,
            handover: None,
        };
        let mut stick = Unplugged(Cursor::new(vec![0; PIECE * 4]), 3);
        assert!(image.write(&mut stick, |_| ()).is_err());
        assert!(stick.0.get_ref()[..PIECE].iter().all(|byte| *byte == 0));
    }
}
