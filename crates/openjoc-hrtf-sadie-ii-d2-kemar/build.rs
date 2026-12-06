use std::{env, fs, path::Path};

fn main() {
    println!("cargo:rerun-if-changed=assets/distribution.bin");
    let packed = include_bytes!("assets/distribution.bin");
    let restored = openjoc_hrtf_distribution::restore_ojhrtf(packed)
        .expect("packed SADIE II D2/KEMAR resource restores to .ojhrtf bytes");
    let out = Path::new(&env::var("OUT_DIR").expect("Cargo sets OUT_DIR"))
        .join("sadie-ii-d2-kemar.ojhrtf");
    fs::write(out, restored).expect("failed to write restored .ojhrtf");
}
