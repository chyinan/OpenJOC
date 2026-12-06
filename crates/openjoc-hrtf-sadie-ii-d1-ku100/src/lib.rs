//! SADIE II D1 / KU100 built-in HRTF bytes for OpenJOC.
//!
//! The crate archive stores a lossless signed-24-bit distribution payload.
//! This build restores the original `.ojhrtf` v2 bytes before they are exposed.

/// Original `sadie-ii-d1-ku100.ojhrtf` bytes.
pub const ASSET: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sadie-ii-d1-ku100.ojhrtf"));

pub const ASSET_SHA256: &str = "78d048a68f84d34051578c262e401e35baa0e718901f85349afe0232f985d4df";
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
            .join("../openjoc-sofa/assets/sadie-ii-d1-ku100.ojhrtf");
        if original.is_file() {
            assert_eq!(std::fs::read(original).unwrap(), ASSET);
        }
    }
}
