//! Event identity: UUIDv7 (RFC 9562) built from the OS's randomness.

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

    #[test]
    fn rejects_time_before_unix_epoch() {
        let err = v7(UNIX_EPOCH - Duration::from_secs(1)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
