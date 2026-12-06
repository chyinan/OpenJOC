//! SADIE II D2 / KEMAR built-in HRTF bytes for OpenJOC.
//!
//! The crate archive stores a lossless signed-24-bit distribution payload.
//! This build restores the original `.ojhrtf` v2 bytes before they are exposed.

/// Original `sadie-ii-d2-kemar.ojhrtf` bytes.
pub const ASSET: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sadie-ii-d2-kemar.ojhrtf"));

pub const ASSET_SHA256: &str = "b2f42ca2ce9ef2dfa7e3eff263543c4f306d0ac95bd684cf5ca344c88d6bd461";
pub const ASSET_LEN: usize = 18_374_724;

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn restored_asset_matches_the_registered_digest_and_repository_file() {
        assert_eq!(ASSET.len(), ASSET_LEN);
        let digest = Sha256::digest(ASSET);
        let mut text = String::with_capacity(64);
        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(text, "{byte:02x}");
        }
        assert_eq!(text, ASSET_SHA256);
        let original = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../openjoc-sofa/assets/sadie-ii-d2-kemar.ojhrtf");
        if original.is_file() {
            assert_eq!(std::fs::read(original).unwrap(), ASSET);
        }
    }
}
