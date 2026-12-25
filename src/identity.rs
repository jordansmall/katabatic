//! Event identity: UUIDv7 (RFC 9562), a clock-and-counter sequence over OS randomness.

use std::fmt::Write as _;
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

/// Returns a UUIDv7 for `at` in canonical lower-case text, with random bits from the OS; errs
/// when `at` is outside the 48-bit millisecond range or the OS has no randomness.
pub fn v7(at: SystemTime) -> io::Result<String> {
    let millis = at
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|since| since.as_millis())
        .filter(|millis| *millis < 1 << 48)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "time outside UUIDv7 range"))?;
    let mut bytes = [0u8; 16];
    bytes[..6].copy_from_slice(&(millis as u64).to_be_bytes()[2..]);
    fill_random(&mut bytes[6..])?;
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format_canonical(&bytes))
}

/// Issues UUIDv7 identities that strictly increase within this generator.
///
/// The 12-bit counter in `rand_a` (RFC 9562 §6.2 method 1) orders identities within one
/// millisecond. A clock that stands still or steps back keeps counting from the last identity,
/// and a counter overflow borrows the next millisecond, so the clock never reorders identities.
#[derive(Default)]
pub struct Generator {
    /// Greatest identity issued or seeded.
    last: Option<(u64, u16)>,
    /// Greatest identity actually issued; unlike `last` it never holds a bad seed.
    issued: Option<(u64, u16)>,
}

const COUNTER_MAX: u16 = 0xfff;

impl Generator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Raises the generator to `id` when that is greater than anything it has issued. Text that is
    /// not a canonical lower-case UUIDv7 is ignored: the seed comes from a database that another
    /// version may have written.
    pub fn seed(&mut self, id: &str) {
        if let Some(seed) = parse_canonical_v7(id) {
            self.last = self.last.max(Some(seed));
        }
    }

    /// Returns an identity greater than every one this generator has issued or been seeded with.
    pub fn next(&mut self, at: SystemTime) -> io::Result<String> {
        let clock = millis_since_epoch(at)?;
        let (millis, counter) = match self.last {
            Some((last_millis, _)) if clock > last_millis => (clock, 0),
            Some((last_millis, COUNTER_MAX)) => (last_millis + 1, 0),
            Some((last_millis, last_counter)) => (last_millis, last_counter + 1),
            None => (clock, 0),
        };
        // An id this close to the end of the range can only come from bad database content (a real
        // clock reaches it in year 10889); restarting keeps writes going. Order holds against this
        // process's own identities but not against the bad seed.
        let (millis, counter) = if millis >= 1 << 48 {
            let after_issued = self.issued.map(successor).filter(|&(m, _)| m < 1 << 48);
            after_issued.map_or((clock, 0), |next| next.max((clock, 0)))
        } else {
            (millis, counter)
        };
        let id = encode(millis, counter)?;
        self.last = Some((millis, counter));
        self.issued = self.last;
        Ok(id)
    }
}

fn successor((millis, counter): (u64, u16)) -> (u64, u16) {
    if counter == COUNTER_MAX {
        (millis + 1, 0)
    } else {
        (millis, counter + 1)
    }
}

fn millis_since_epoch(at: SystemTime) -> io::Result<u64> {
    at.duration_since(UNIX_EPOCH)
        .ok()
        .map(|since| since.as_millis())
        .filter(|millis| *millis < 1 << 48)
        .map(|millis| millis as u64)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "time outside UUIDv7 range"))
}

fn encode(millis: u64, counter: u16) -> io::Result<String> {
    let mut bytes = [0u8; 16];
    bytes[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
    fill_random(&mut bytes[8..])?;
    bytes[6] = 0x70 | (counter >> 8) as u8;
    bytes[7] = counter as u8;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format_canonical(&bytes))
}

fn parse_canonical_v7(text: &str) -> Option<(u64, u16)> {
    let raw = text.as_bytes();
    let well_formed = raw.len() == 36
        && raw.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(b),
        });
    if !well_formed || raw[14] != b'7' || !matches!(raw[19], b'8' | b'9' | b'a' | b'b') {
        return None;
    }
    let hex: String = text.chars().filter(|c| *c != '-').collect();
    let millis = u64::from_str_radix(&hex[..12], 16).ok()?;
    let counter = u16::from_str_radix(&hex[13..16], 16).ok()?;
    Some((millis, counter))
}

fn format_canonical(bytes: &[u8; 16]) -> String {
    let mut text = String::with_capacity(36);
    for (i, byte) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        write!(text, "{byte:02x}").expect("writing to a String cannot fail");
    }
    text
}

#[cfg(target_os = "linux")]
fn fill_random(mut buf: &mut [u8]) -> io::Result<()> {
    while !buf.is_empty() {
        // SAFETY: the pointer and length describe the live, writable `buf`.
        let n = unsafe { libc::getrandom(buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        buf = &mut buf[n as usize..];
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn fill_random(buf: &mut [u8]) -> io::Result<()> {
    // getentropy rejects requests over 256 bytes.
    for chunk in buf.chunks_mut(256) {
        // SAFETY: the pointer and length describe the live, writable `chunk`.
        if unsafe { libc::getentropy(chunk.as_mut_ptr().cast(), chunk.len()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn is_canonical_lowercase_v7_with_rfc_variant() {
        let id = v7(UNIX_EPOCH + Duration::from_millis(1_700_000_000_123)).unwrap();
        assert_eq!(id.len(), 36);
        for (i, c) in id.chars().enumerate() {
            match i {
                8 | 13 | 18 | 23 => assert_eq!(c, '-', "{id}"),
                _ => assert!(
                    c.is_ascii_digit() || ('a'..='f').contains(&c),
                    "not lower-case hex at {i}: {id}"
                ),
            }
        }
        assert_eq!(id.as_bytes()[14], b'7', "{id}");
        assert!(
            matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
            "{id}"
        );
    }

    #[test]
    fn leading_48_bits_are_unix_milliseconds() {
        let ms: u64 = 1_700_000_000_123;
        let id = v7(UNIX_EPOCH + Duration::from_millis(ms)).unwrap();
        let hex: String = id.chars().filter(|c| *c != '-').take(12).collect();
        assert_eq!(u64::from_str_radix(&hex, 16).unwrap(), ms);
    }

    #[test]
    fn same_time_gives_different_ids() {
        let at = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        assert_ne!(v7(at).unwrap(), v7(at).unwrap());
    }

    fn assert_v7_text(id: &str) {
        assert_eq!(id.len(), 36, "{id}");
        for (i, c) in id.chars().enumerate() {
            match i {
                8 | 13 | 18 | 23 => assert_eq!(c, '-', "{id}"),
                _ => assert!(
                    c.is_ascii_digit() || ('a'..='f').contains(&c),
                    "not lower-case hex at {i}: {id}"
                ),
            }
        }
        assert_eq!(id.as_bytes()[14], b'7', "{id}");
        assert!(
            matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
            "{id}"
        );
    }

    #[test]
    fn generator_ids_within_one_millisecond_strictly_increase() {
        let at = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        let mut generator = Generator::new();
        let mut previous = generator.next(at).unwrap();
        assert_v7_text(&previous);
        // Well past the 4096 counter values of one millisecond.
        for _ in 0..10_000 {
            let id = generator.next(at).unwrap();
            assert_v7_text(&id);
            assert!(id > previous, "{id} <= {previous}");
            previous = id;
        }
    }

    #[test]
    fn generator_keeps_increasing_when_the_clock_steps_back() {
        let at = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        let mut generator = Generator::new();
        let mut previous = generator.next(at).unwrap();
        for back in [Duration::from_secs(5), Duration::from_secs(10)] {
            let id = generator.next(at - back).unwrap();
            assert!(id > previous, "{id} <= {previous}");
            previous = id;
        }
        let id = generator.next(at + Duration::from_secs(1)).unwrap();
        assert!(id > previous, "{id} <= {previous}");
    }

    #[test]
    fn seeded_generator_goes_past_a_seed_ahead_of_the_clock() {
        let now = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        let ahead = Generator::new()
            .next(now + Duration::from_secs(60))
            .unwrap();
        let mut generator = Generator::new();
        generator.seed(&ahead);
        let id = generator.next(now).unwrap();
        assert!(id > ahead, "{id} <= {ahead}");

        let smaller = Generator::new().next(now).unwrap();
        generator.seed(&smaller);
        generator.seed("not an identity");
        generator.seed(&ahead.to_uppercase());
        let next = generator.next(now).unwrap();
        assert!(next > id, "{next} <= {id}");
        assert!(
            next.starts_with(&id[..14]),
            "seeding moved the generator: {next} vs {id}"
        );
    }

    #[test]
    fn generator_restarts_from_the_clock_after_a_seed_at_the_end_of_the_range() {
        let now = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        let mut generator = Generator::new();
        generator.seed("ffffffff-ffff-7fff-bfff-ffffffffffff");
        let mut previous: Option<String> = None;
        for _ in 0..5 {
            let id = generator.next(now).unwrap();
            assert_v7_text(&id);
            if let Some(previous) = &previous {
                assert!(id > *previous, "{id} <= {previous}");
            }
            previous = Some(id);
        }
    }

    #[test]
    fn seed_ignores_text_without_the_rfc_variant_bits() {
        let now = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        let ahead = Generator::new()
            .next(now + Duration::from_secs(60))
            .unwrap();
        let mut bad_variant = ahead.clone();
        bad_variant.replace_range(19..20, "c");
        let mut generator = Generator::new();
        generator.seed(&bad_variant);
        let id = generator.next(now).unwrap();
        assert!(id < ahead, "seeding moved the generator: {id} vs {ahead}");
    }

    #[test]
    fn restart_after_a_bad_seed_stays_above_ids_this_generator_issued() {
        let at = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        let mut generator = Generator::new();
        generator.next(at).unwrap();
        let second = generator.next(at).unwrap();
        generator.seed("ffffffff-ffff-7fff-bfff-ffffffffffff");
        let third = generator.next(at).unwrap();
        assert!(third > second, "{third} <= {second}");
    }

    #[test]
    fn rejects_time_before_unix_epoch() {
        let err = v7(UNIX_EPOCH - Duration::from_secs(1)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
