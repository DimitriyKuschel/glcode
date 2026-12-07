//! Fast deterministic 64-bit content hashing for incremental indexing.
//!
//! Uses FNV-1a 64-bit mixed with length to detect modified files without
//! pulling external dependencies. Can be swapped for blake3/xxh3 behind
//! [`ContentHash`].

use serde::{Deserialize, Serialize};

/// 64-bit content fingerprint used as the incremental cache key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ContentHash(pub u64);

impl ContentHash {
    const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x00000100000001b3;

    /// Computes a deterministic 64-bit hash over `bytes`.
    pub fn of_bytes(bytes: &[u8]) -> Self {
        let mut h = Self::FNV_OFFSET_BASIS;
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(Self::FNV_PRIME);
        }
        // Mix in length to harden against simple collisions.
        h ^= bytes.len() as u64;
        h = h.wrapping_mul(Self::FNV_PRIME);
        h ^= h >> 33;
        Self(h)
    }

    pub fn to_hex(self) -> String {
        format!("{:016x}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_are_deterministic_and_distinct() {
        let a = ContentHash::of_bytes(b"package main\n");
        let b = ContentHash::of_bytes(b"package main\n");
        let c = ContentHash::of_bytes(b"package auth\n");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.to_hex().len(), 16);
    }
}
