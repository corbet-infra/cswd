// SPDX-License-Identifier: LGPL-3.0-or-later
//! A credential that never leaks into logs: Debug and Display print `***`.

use std::fmt;

/// A secret held only in memory (filled from a `sops --decrypt --extract`
/// call, never from argv). Formatting always prints `***` so a stray
/// `{:?}` in an error path cannot leak the value.
pub struct Secret {
    bytes: Vec<u8>,
}

impl Secret {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    /// Borrow the raw value for signing. Callers must not copy it into
    /// strings that end up in errors or logs.
    pub fn expose(&self) -> &[u8] {
        &self.bytes
    }
}

// Zero the bytes on drop so the key does not linger in freed memory.
impl Drop for Secret {
    fn drop(&mut self) {
        for b in self.bytes.iter_mut() {
            *b = 0;
        }
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_debug_and_display() {
        let s = Secret::new(b"super-secret-value".to_vec());
        assert_eq!(format!("{s:?}"), "***");
        assert_eq!(format!("{s}"), "***");
        // The value itself is still usable for signing.
        assert_eq!(s.expose(), b"super-secret-value");
    }

    #[test]
    fn redacts_inside_other_structs() {
        #[derive(Debug)]
        struct Holder {
            #[allow(dead_code)]
            key: Secret,
        }
        let h = Holder {
            key: Secret::new(b"abc".to_vec()),
        };
        let dbg = format!("{h:?}");
        assert!(dbg.contains("***"));
        assert!(!dbg.contains("abc"));
    }
}
