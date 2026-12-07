//! Fingerprints the sources whose output `.glcode/index.bin` stores (symbol, trigram, metadata
//! and framework extraction). The cache restores stat-unchanged files without parsing them
//! again, so without this a fixed extractor would keep serving old, wrong symbols forever.

use std::fs;

const ANALYZER_SOURCES: &[&str] = &[
    "src/lib.rs",
    "src/symbols.rs",
    "src/trigram.rs",
    "src/metadata.rs",
    "src/frameworks.rs",
    "src/hash.rs",
];

fn main() {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for path in ANALYZER_SOURCES {
        println!("cargo:rerun-if-changed={path}");
        let bytes = fs::read(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
        for b in path.bytes().chain(bytes) {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    println!("cargo:rustc-env=GLCODE_INDEX_ANALYZER_FINGERPRINT={hash:016x}");
}
