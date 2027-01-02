use openjoc_api::{
    BinauralConfig, DialnormMode, OpenJocConfig, OpenJocPacket, OpenJocPcmFrame, OpenJocSession,
    OpenJocStatus, RenderMode, ValidationProfile,
};
use openjoc_joc::all_huffman_tables;
use openjoc_wave::{decode, encode_f64_channels};
use std::{
    collections::BTreeSet, fs, path::PathBuf, process::Command, sync::Mutex, time::SystemTime,
};

static ADM_EXPORT_TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn stream_inspector_json_is_stable_and_in_band() {
    let root =
        std::env::temp_dir().join(format!("openjoc-inspector-schema-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let input = root.join("synthetic.bin");
    fs::write(
        &input,
        joc_frame(&joc_emdf(&inactive_oamd(), &absent_joc()), 1),
    )
    .unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_openjoc"))
            .arg("inspect")
            .arg(&input)
            .args(["--json", "--aus", "--objects", "--emdf"])
            .output()
            .unwrap()
    };
    let first = run();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(first.stdout, run().stdout);
    let report: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(report["schema_version"], 1);
    for key in [
        "input",
        "container",
        "eac3",
        "joc",
        "carriage",
        "emdf",
        "scene",
        "validation",
        "diagnostics",
    ] {
        assert!(report[key].is_object(), "missing {key}");
    }
    assert_eq!(report["joc"]["present"], true);
    assert_eq!(report["eac3"]["total_samples"], 1536);
    assert!(!String::from_utf8_lossy(&first.stdout).contains(&root.to_string_lossy().to_string()));
    fs::remove_dir_all(root).unwrap();
}

#[derive(Default)]
struct Bits(Vec<bool>);

impl Bits {
    fn push(&mut self, value: u64, width: u8) {
        for shift in (0..width).rev() {
            self.0.push(value & (1_u64 << shift) != 0);
        }
    }

    fn set(&mut self, position: usize, value: u64, width: u8) {
        for index in 0..usize::from(width) {
            let shift = usize::from(width) - index - 1;
            self.0[position + index] = (value >> shift) & 1 != 0;
        }
    }

    fn padded_bytes(mut self) -> Vec<u8> {
        while self.0.len() % 8 != 0 {
            self.0.push(false);
        }
        let size = self.0.len() / 8;
        self.bytes(size)
    }

    fn bytes(self, size: usize) -> Vec<u8> {
        let mut bytes = vec![0_u8; size];
        for (index, bit) in self.0.into_iter().enumerate() {
            if bit {
                bytes[index / 8] |= 0x80 >> (index % 8);
            }
        }
        bytes
    }
}

fn joc_emdf_for_profile(oamd: &[u8], joc: &[u8], vendor_compat: bool) -> Vec<u8> {
    let mut container = Bits::default();
    container.push(0, 2);
    container.push(0, 3);
    for (id, payload) in [(11, oamd), (14, joc)] {
        container.push(id, 5);
        container.push(0, 1);
        container.push(0, 1);
        container.push(1, 1);
        container.push(1, 2);
        container.push(0, 1);
        container.push(u64::from(!vendor_compat), 1);
        if !vendor_compat {
            container.push(0, 8);
        }
        container.push(0, 1);
        if vendor_compat && id == 11 {
            container.push(0, 1);
        } else {
            container.push(1, 1);
            container.push(0, 1);
            container.push(0, 1);
            container.push(0, 5);
            container.push(0, 2);
        }
        container.push(u64::try_from(payload.len()).expect("payload length"), 8);
        container.push(0, 1);
        for byte in payload {
            container.push(u64::from(*byte), 8);
        }
    }
    container.push(0, 5);
    container.push(1, 2);
    container.push(0, 2);
    container.push(0, 8);
    let container = container.padded_bytes();
    let mut emdf = vec![0x58, 0x38];
    emdf.extend_from_slice(
        &u16::try_from(container.len())
            .expect("container length")
            .to_be_bytes(),
    );
    emdf.extend_from_slice(&container);
    emdf
}

fn joc_emdf(oamd: &[u8], joc: &[u8]) -> Vec<u8> {
    joc_emdf_for_profile(oamd, joc, false)
}

fn joc_frame(emdf: &[u8], complexity: u8) -> Vec<u8> {
    let size = 128;
    let mut bits = Bits::default();
    for (value, width) in [
        (0x0b77, 16),
        (0, 2),
        (0, 3),
        (63, 11),
        (0, 2),
        (3, 2),
        (2, 3),
        (0, 1),
        (16, 5),
        (31, 5),
        (0, 1),
        (0, 1),
        (0, 1),
        (1, 1),
        (1, 6),
        (0x01, 8),
        (u64::from(complexity), 8),
    ] {
        bits.push(value, width);
    }
    bits.0.resize(size * 8, false);
    let length_position = size * 8 - 32;
    bits.set(
        length_position,
        u64::try_from(emdf.len() * 8).expect("EMDF bits"),
        14,
    );
    bits.set(size * 8 - 18, 1, 1);
    let start = length_position - emdf.len() * 8;
    for (index, byte) in emdf.iter().copied().enumerate() {
        bits.set(start + index * 8, u64::from(byte), 8);
    }
    bits.bytes(size)
}

fn absent_joc() -> Vec<u8> {
    absent_joc_with_sequence(0)
}

fn absent_joc_with_sequence(sequence: u16) -> Vec<u8> {
    let mut bits = Vec::new();
    push(&mut bits, 0, 3); // joc_dmx_config_idx: 5.X
    push(&mut bits, 0, 6); // object count
    push(&mut bits, 0, 3); // extension count
    push(&mut bits, 0, 3 + 5); // clip fields
    push(&mut bits, u64::from(sequence), 10);
    push(&mut bits, 0, 1); // no matrix data
    pack(bits)
}

fn inactive_oamd() -> Vec<u8> {
    let mut bits = Vec::new();
    for (value, width) in [
        (0, 2),
        (0, 5),
        (1, 1),
        (0, 1),
        (0, 1),
        (1, 4),
        (1, 4),
        (2, 4),
        (0, 1),
        (0, 1),
        (0, 2),
        (0, 3),
        (0, 6),
        (0, 2),
        (1, 1),
        (1, 1),
        (0, 1),
        (0, 7),
    ] {
        push(&mut bits, value, width);
    }
    pack(bits)
}

fn vendor_reserved_trim_oamd() -> Vec<u8> {
    vendor_reserved_trim_oamd_with(0b10101)
}

fn vendor_reserved_trim_oamd_with(continuation: u8) -> Vec<u8> {
    let mut bits = Vec::new();
    push(&mut bits, 0, 2); // syntax version
    push(&mut bits, 0, 5); // one object
    push(&mut bits, 1, 1); // dynamic-only program
    push(&mut bits, 0, 1); // no LFE
    push(&mut bits, 0, 1); // no alternate object data
    push(&mut bits, 1, 4); // one element
    push(&mut bits, 2, 4); // trim element
    push(&mut bits, 0, 4); // one-byte body
    push(&mut bits, 0, 1); // variable_bits_max continuation false
    push(&mut bits, 0, 1); // discard_unknown false
    push(&mut bits, 3, 2); // observed reserved warp mode
    push(&mut bits, u64::from(continuation), 5); // opaque non-byte-aligned continuation
    pack(bits)
}

fn push_element(bits: &mut Vec<bool>, id: u8, size_bytes: u8, content: &[bool]) {
    push(bits, u64::from(id), 4);
    push(bits, u64::from(size_bytes - 1), 4);
    push(bits, 0, 1); // variable_bits_max continuation false
    bits.extend_from_slice(content);
    let target = usize::from(size_bytes) * 8;
    assert!(content.len() <= target);
    bits.resize(bits.len() + target - content.len(), false);
}

fn active_object_oamd(active: bool) -> Vec<u8> {
    let mut bits = Vec::new();
    push(&mut bits, 0, 2); // syntax version
    push(&mut bits, 0, 5); // one object
    push(&mut bits, 1, 1); // dynamic-only program
    push(&mut bits, 0, 1); // no LFE
    push(&mut bits, 0, 1); // no alternate object data
    push(&mut bits, 1, 4); // one element
    let mut content = vec![false]; // discard unknown false
    push(&mut content, 0, 2); // sample offset 0
    push(&mut content, 0, 3); // one update block
    push(&mut content, 0, 6); // block offset 0
    push(&mut content, 0, 2); // no ramp
    push(&mut content, 1, 1); // reserved data absent
    if active {
        push(&mut content, 1, 1); // object active
        push(&mut content, 2, 2); // gain index
        push(&mut content, 20, 6); // gain bits
        push(&mut content, 0, 1); // explicit priority
        push(&mut content, 16, 5); // standard position X
        push(&mut content, 31, 6); // standard position Y
        push(&mut content, 1, 1); // positive Z
        push(&mut content, 15, 4); // standard position Z
        push(&mut content, 0, 1); // no distance
        push(&mut content, 0, 3); // side zone excluded
        push(&mut content, 0, 1); // elevation excluded
        push(&mut content, 0, 2); // independent size
        push(&mut content, 0, 1); // no screen anchor
        push(&mut content, 0, 1); // no additional table data
    } else {
        push(&mut content, 0, 1); // object inactive
        push(&mut content, 0, 1); // no additional table data
    }
    push_element(&mut bits, 1, 10, &content);
    pack(bits)
}

fn huffman_codeword_for(nodes: &[[i16; 2]], wanted: u16) -> Vec<bool> {
    fn visit(nodes: &[[i16; 2]], node: usize, wanted: u16, path: &mut Vec<bool>) -> bool {
        for branch in 0..2 {
            path.push(branch != 0);
            let child = nodes[node][branch];
            if child > 0 {
                if visit(
                    nodes,
                    usize::try_from(child).expect("Huffman node"),
                    wanted,
                    path,
                ) {
                    return true;
                }
            } else if u16::try_from(-i32::from(child) - 1) == Ok(wanted) {
                return true;
            }
            path.pop();
        }
        false
    }
    let mut path = Vec::new();
    assert!(visit(nodes, 0, wanted, &mut path));
    path
}

fn one_object_joc() -> Vec<u8> {
    one_object_joc_with_huffman_value(48)
}

fn bounded_one_object_joc() -> Vec<u8> {
    one_object_joc_with_huffman_value(0)
}

fn one_object_joc_with_huffman_value(value: u16) -> Vec<u8> {
    let mut bits = Vec::new();
    for (value, width) in [(0, 3), (0, 6), (0, 3), (2, 3), (17, 5), (42, 10)] {
        push(&mut bits, value, width);
    }
    push(&mut bits, 1, 1); // object present
    push(&mut bits, 0, 3); // one band
    push(&mut bits, 0, 1); // full matrix
    push(&mut bits, 0, 1); // 96 steps
    push(&mut bits, 0, 1); // smooth
    push(&mut bits, 0, 1); // one data point
    let codeword = huffman_codeword_for(all_huffman_tables()[0].nodes, value);
    for _ in 0..5 {
        bits.extend_from_slice(&codeword);
    }
    pack(bits)
}

fn five_channel_audio_frame(emdf: &[u8]) -> Vec<u8> {
    audio_frame_with_metadata(emdf, &[0x01, 1], false)
}

fn audio_frame_with_metadata(emdf: &[u8], addbsi: &[u8], base_lfe: bool) -> Vec<u8> {
    audio_frame_with_metadata_and_lfe(emdf, addbsi, base_lfe, false)
}

// The optional LFE control uses ordinary allocated signed mantissas, not
// manually injected PCM; the full-band and LFE extents share normal grouping.
fn audio_frame_with_metadata_and_lfe(
    emdf: &[u8],
    addbsi: &[u8],
    base_lfe: bool,
    nonzero_lfe: bool,
) -> Vec<u8> {
    assert!(!nonzero_lfe || base_lfe);
    let coarse = if nonzero_lfe { 24 } else { 0 };
    let exponent = if nonzero_lfe { 6 } else { 0 };
    let parameters = openjoc_eac3::BitAllocationParameters {
        slow_decay_code: 2,
        fast_decay_code: 1,
        slow_gain_code: 1,
        db_per_bit_code: 2,
        floor_code: 7,
    };
    let baps = |n| {
        openjoc_eac3::compute_element_bap(
            &vec![exponent; n],
            0,
            n,
            parameters,
            4,
            coarse,
            0,
            0,
            None,
            None,
        )
        .unwrap()
    };
    let full_band_baps = if nonzero_lfe { baps(73) } else { vec![0; 73] };
    let lfe_baps = if nonzero_lfe { baps(7) } else { vec![0; 7] };
    assert!(
        !nonzero_lfe || lfe_baps.iter().any(|&bap| bap != 0),
        "LFE control must allocate nonzero bits: {lfe_baps:?}"
    );
    let write_mantissas = |bits: &mut Bits| {
        let mut used = [0_u8; 16];
        for &bap in (0..5)
            .flat_map(|_| full_band_baps.iter())
            .chain(lfe_baps.iter().take(if base_lfe { 7 } else { 0 }))
        {
            if bap == 0 {
                continue;
            }
            let q = openjoc_eac3::mantissa_quantizer(bap).unwrap();
            if used[usize::from(bap)] == 0 {
                // Code zero is a valid nonzero symmetric quantization group.
                // Asymmetric quantizers get a small positive signed value.
                let code = if q.symmetric {
                    0
                } else {
                    1_u64 << (q.group_bits - 2)
                };
                bits.push(code, q.group_bits);
            }
            used[usize::from(bap)] = (used[usize::from(bap)] + 1) % q.group_size;
        }
    };
    let size = 4096;
    let mut bits = Bits::default();
    for (value, width) in [
        (0x0b77, 16),
        (0, 2), // independent I0
        (0, 3),
        (2047, 11),
        (0, 2), // 48 kHz
        (3, 2), // six blocks
        (7, 3), // 3/2: five full-bandwidth channels
        (u64::from(base_lfe), 1),
        (16, 5),
        (31, 5),
        (0, 1), // no compression metadata
        (0, 1), // no mixing metadata
        (0, 1), // no informational metadata
        (1, 1), // addbsi exists
    ] {
        bits.push(value, width);
    }
    bits.push(u64::try_from(addbsi.len() - 1).unwrap(), 6);
    for &byte in addbsi {
        bits.push(u64::from(byte), 8);
    }

    bits.push(1, 1); // per-block exponent strategies
    bits.push(0, 1); // no AHT syntax
    bits.push(0, 2); // frame SNR strategy
    bits.push(0, 1); // no transient processing
    bits.push(0, 7); // all optional frame syntax disabled
    bits.push(0, 1); // coupling strategy absent in block 0
    for _ in 1..6 {
        bits.push(0, 1); // coupling strategy absent
    }
    for block in 0..6 {
        for _ in 0..5 {
            bits.push(u64::from(block == 0), 2); // D15, then reuse
        }
    }
    if base_lfe {
        bits.push(0b100000, 6); // LFE exponents in block zero, then reuse
    }
    for _ in 0..5 {
        bits.push(0, 5); // converter exponent strategy
    }
    bits.push(u64::from(coarse), 6); // frame coarse SNR
    bits.push(0, 4); // frame fine SNR
    bits.push(0, 1); // no block-start information

    // First audio block: zero-SNR controls omit mantissas; the nonzero
    // LFE control writes actual allocated mantissas for each element.
    bits.push(0, 1); // dynamic range absent
    bits.push(0, 1); // no SPX
    for _ in 0..5 {
        bits.push(0, 6); // channel bandwidth code
    }
    for _ in 0..5 {
        bits.push(u64::from(exponent), 4); // initial exponent
        for _ in 0..24 {
            bits.push(62, 7); // zero D15 exponent deltas
        }
        bits.push(0, 2); // gain range
    }
    if base_lfe {
        bits.push(u64::from(exponent), 4);
        bits.push(62, 7);
        bits.push(62, 7);
    }
    bits.push(0, 1); // converter SNR offset absent
    write_mantissas(&mut bits);

    // Following blocks reuse exponents and all optional state.
    for _ in 1..6 {
        bits.push(0, 1); // dynamic range absent
        bits.push(0, 1); // SPX strategy reused
        bits.push(0, 1); // converter SNR offset absent
        write_mantissas(&mut bits);
    }
    assert!(bits.0.len() + emdf.len() * 8 + 32 <= size * 8);

    bits.0.resize(size * 8, false);
    let auxdatae_position = size * 8 - 18;
    let length_position = auxdatae_position - 14;
    bits.set(
        length_position,
        u64::try_from(emdf.len() * 8).expect("EMDF bit length"),
        14,
    );
    bits.set(auxdatae_position, u64::from(!emdf.is_empty()), 1);
    let start = length_position - emdf.len() * 8;
    for (index, byte) in emdf.iter().copied().enumerate() {
        bits.set(start + index * 8, u64::from(byte), 8);
    }
    bits.bytes(size)
}

#[test]
fn census_distinguishes_generic_addbsi_from_valid_and_malformed_type_a() {
    let root = std::env::temp_dir().join(format!("openjoc-census-addbsi-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let generic = audio_frame_with_metadata(&[], &[0, 0x7f, 0x42], false);
    let malformed = audio_frame_with_metadata(&[], &[0x01], false);
    let valid = audio_frame_with_metadata(&[], &[0x01, 2], false);
    fs::write(root.join("generic.ec3"), &generic).unwrap();
    fs::write(root.join("malformed.ec3"), [generic, malformed].concat()).unwrap();
    fs::write(root.join("valid.ec3"), valid).unwrap();
    fs::write(
        root.join("manifest.json"),
        r#"[
        {"label":"generic","path":"generic.ec3"},
        {"label":"malformed","path":"malformed.ec3"},
        {"label":"valid","path":"valid.ec3"}
    ]"#,
    )
    .unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .current_dir(&root)
        .args(["census", "manifest.json", "-o", "out"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("out/census.json")).unwrap()).unwrap();
    fs::remove_dir_all(root).unwrap();
    let fixtures = report["fixtures"].as_array().unwrap();
    let [generic, malformed, valid] = fixtures.as_slice() else {
        panic!("expected three fixtures")
    };
    assert_eq!(generic["addbsi_presence_count"], 1);
    assert_eq!(generic["type_a_addbsi_count"], 0);
    assert_eq!(generic["addbsi_extension_distribution"]["00:7f:42"], 1);
    assert_eq!(generic["carrier_state"], "joc_extension_not_signaled");
    assert_eq!(generic["malformed_or_truncated_carrier_count"], 0);
    assert!(generic["first_failure"].is_null());
    assert_eq!(malformed["type_a_addbsi_count"], 1);
    assert_ne!(malformed["carrier_state"], "joc_extension_not_signaled");
    assert_eq!(malformed["malformed_or_truncated_carrier_count"], 1);
    assert_eq!(malformed["first_failure"]["phase"], "bsi");
    assert_eq!(malformed["first_failure"]["access_unit"], 1);
    assert_eq!(valid["type_a_addbsi_count"], 1);
    assert_eq!(valid["joc_complexity_distribution"]["2"], 1);
    assert_eq!(valid["malformed_or_truncated_carrier_count"], 0);
}

fn adm_temp_roots() -> BTreeSet<PathBuf> {
    fs::read_dir(std::env::temp_dir())
        .expect("read temporary directory")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("openjoc-adm-")
        })
        .map(|entry| entry.path())
        .collect()
}

fn synthetic_joc_compressed_input() -> Vec<u8> {
    let emdf = joc_emdf(&inactive_oamd(), &bounded_one_object_joc());
    (0..8)
        .flat_map(|_| five_channel_audio_frame(&emdf))
        .collect()
}

fn consecutive_adm_fixture(value: u16, count: u16) -> Vec<u8> {
    (0..count)
        .flat_map(|offset| {
            let mut joc = one_object_joc_with_huffman_value(value);
            // The ten sequence bits occupy bit 20..30 in the legal JOC syntax.
            let seq = 42 + offset;
            for bit in 0..10 {
                let index = 20 + bit;
                let mask = 0x80 >> (index % 8);
                if seq & (1 << (9 - bit)) != 0 {
                    joc[index / 8] |= mask;
                } else {
                    joc[index / 8] &= !mask;
                }
            }
            five_channel_audio_frame(&joc_emdf(&inactive_oamd(), &joc))
        })
        .collect()
}

fn positioned_oamd(warp3: bool) -> Vec<u8> {
    // Two OAMD slots (base LFE, then one dynamic object) bind the single JOC row.
    let mut prefix = Vec::new();
    for (value, width) in [
        (0, 2),
        (1, 5),
        (1, 1),
        (1, 1),
        (0, 1),
        (1 + u64::from(warp3), 4),
    ] {
        push(&mut prefix, value, width);
    }
    let mut element = vec![false]; // discard_unknown
    for (value, width) in [
        (0, 2 + 3 + 6 + 2),
        (1, 1), // update at sample zero, no ramp or reserved data
        (1, 1),
        (0, 1), // inactive LFE, no additional data
        (0, 1),
        (0, 2),
        (1, 1), // active object, unity gain, default priority
        (16, 6),
        (31, 6),
        (1, 1),
        (12, 4),                        // absolute X, Y and positive Z
        (0, 1 + 3 + 1 + 2 + 1 + 1 + 1), // inside room, point source, no extra data
    ] {
        push(&mut element, value, width);
    }
    push_element(&mut prefix, 1, 8, &element);
    if warp3 {
        // discard_unknown = false, warp = 3, opaque continuation.
        push_element(
            &mut prefix,
            2,
            1,
            &[false, true, true, true, false, true, false, true],
        );
    }
    pack(prefix)
}

#[test]
fn captured_adm_keeps_the_carrier_profile_without_guessing_for_legacy_scenes() {
    let root = std::env::temp_dir().join(format!("openjoc-capture-profile-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    for (warp3, profile) in [
        (true, "E_AC_3_JOC_OBSERVED_ORDINARY_COMPAT_WARP3_PROFILE"),
        (false, "E_AC_3_JOC_OBSERVED_ORDINARY_PROFILE"),
    ] {
        let input = root.join(format!("{warp3}.ec3"));
        let capture = root.join(format!("capture-{warp3}"));
        let metadata =
            joc_emdf_for_profile(&positioned_oamd(warp3), &bounded_one_object_joc(), warp3);
        fs::write(
            &input,
            audio_frame_with_metadata(&metadata, &[0x01, 2], true),
        )
        .unwrap();
        let run = |args: &[&str], source: &std::path::Path, output: &std::path::Path| {
            let result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
                .arg(args[0])
                .arg(source)
                .args(&args[1..])
                .arg("-o")
                .arg(output)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        };
        let export = |source: &std::path::Path, label: &str| {
            let wav = root.join(format!("{label}-{warp3}.wav"));
            run(&["export-adm", "--adm-policy", "strict"], source, &wav);
            let report: serde_json::Value =
                serde_json::from_slice(&fs::read(wav.with_extension("adm-report.json")).unwrap())
                    .unwrap();
            (fs::read(wav).unwrap(), report)
        };
        run(
            &["decode", "--internal-base", "--output-format", "f64"],
            &input,
            &capture,
        );
        let (wav, report) = export(&input, "direct");
        assert_eq!(report["decoded_joc_binding_profile"], profile);
        let (captured_wav, captured_report) = export(&capture, "captured");
        assert_eq!(captured_report["decoded_joc_binding_profile"], profile);
        assert!(captured_wav == wav);

        let path = capture.join("scene.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let stored = manifest
            .as_object_mut()
            .unwrap()
            .remove("decoded_joc_binding_profile")
            .unwrap();
        assert_eq!(stored, profile);
        fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let (legacy_wav, legacy) = export(&capture, "legacy");
        assert_eq!(
            legacy.get("decoded_joc_binding_profile"),
            Some(&serde_json::Value::Null)
        );
        assert_eq!(legacy["dynamic_metadata_exported"], true);
        assert!(legacy_wav == wav);

        // A stored label is never evidence that an unresolved scene is bound.
        manifest["decoded_joc_binding_profile"] = stored;
        manifest["semantic_binding"] = "unresolved".into();
        fs::write(path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let neutral = root.join(format!("neutral-{warp3}.wav"));
        run(&["export-adm"], &capture, &neutral);
        let neutral: serde_json::Value =
            serde_json::from_slice(&fs::read(neutral.with_extension("adm-report.json")).unwrap())
                .unwrap();
        assert_eq!(neutral["dynamic_metadata_exported"], false);
        assert!(neutral["decoded_joc_binding_profile"].is_null());
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn normalized_speaker_output_scales_the_default_object_render_by_one_linked_gain() {
    let root = std::env::temp_dir().join(format!("openjoc-speaker-level-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let input = root.join("positioned.ec3");
    let metadata = joc_emdf(&positioned_oamd(false), &one_object_joc());
    fs::write(
        &input,
        audio_frame_with_metadata(&metadata, &[0x01, 2], true),
    )
    .unwrap();
    let render = |label: &str, explicit_objects: bool, normalize: bool| {
        let output = root.join(format!("{label}.wav"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_openjoc"));
        command
            .env_remove("OPENJOC_POINT_PANNING")
            .arg("render-joc")
            .arg(&input)
            .args([
                "--layout",
                "7.1.4",
                "--output-format",
                "f64",
                "--no-progress",
                "--overwrite",
                "-o",
            ])
            .arg(&output);
        if explicit_objects {
            command.env("OPENJOC_POINT_PANNING", "objects");
            command
                .arg("--performance-report")
                .arg(root.join("timing.json"));
        }
        if normalize {
            command.args(["--normalize-peak", "-10"]);
        }
        let result = command.output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(
            String::from_utf8_lossy(&result.stdout)
                .contains("speaker panning: decoded objects at OAMD positions")
        );
        fs::read(output).unwrap()
    };
    let plain = decode(&render("plain", false, false)).unwrap();
    let normalized = render("normalized", false, true);
    assert!(
        normalized == render("explicit-profiled", true, true),
        "explicit object panning with timing must preserve the complete normalized file"
    );
    let normalized = decode(&normalized).unwrap();
    let peak = plain
        .channels
        .iter()
        .flatten()
        .copied()
        .map(f64::abs)
        .fold(0.0, f64::max);
    assert!(peak > 0.0);
    let gain = 10.0_f64.powf(-10.0 / 20.0) / peak;
    assert_eq!(normalized.channels.len(), plain.channels.len());
    for (actual, original) in normalized.channels.iter().zip(&plain.channels) {
        assert_eq!(actual.len(), original.len());
        for (&actual_sample, &original_sample) in actual.iter().zip(original) {
            assert_eq!(actual_sample, original_sample * gain);
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn speaker_sequence_resets_and_continuity_preserve_profiling_pcm_bits() {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-speaker-sequence-reset-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("test directory");

    for (name, sequences, drops_pending_interval) in [
        ("sequence-zero", [1, 2, 0, 1], false),
        ("sequence-gap", [1, 2, 7, 8], true),
        ("continuous", [1, 2, 3, 4], false),
        ("counter-wrap", [1022, 1023, 1, 2], false),
    ] {
        // The existing valid five-channel carrier has nonzero deterministic
        // dither PCM. Only the JOC sequence field changes between these cases.
        let bytes: Vec<u8> = sequences
            .into_iter()
            .flat_map(|sequence| {
                five_channel_audio_frame(&joc_emdf(
                    &inactive_oamd(),
                    &absent_joc_with_sequence(sequence),
                ))
            })
            .collect();
        let input = root.join(format!("{name}.ec3"));
        fs::write(&input, bytes).expect("valid encoded input");

        let inspection = Command::new(env!("CARGO_BIN_EXE_openjoc"))
            .arg("inspect")
            .arg(&input)
            .arg("--json")
            .output()
            .expect("inspect encoded input");
        assert!(inspection.status.success());
        let inspection: serde_json::Value =
            serde_json::from_slice(&inspection.stdout).expect("inspection JSON");
        assert_eq!(inspection["validation"]["etsi_strict"]["status"], "pass");
        assert_eq!(inspection["validation"]["etsi_strict"]["tested_aus"], 4);
        assert_eq!(
            inspection["validation"]["etsi_strict"]["deviations"],
            serde_json::json!([])
        );
        assert_eq!(inspection["validation"]["malformed_aus"], 0);

        for (layout, channels) in [("2.0", 2), ("5.1", 6)] {
            let render = |profiling: bool| {
                let output = root.join(format!("{name}-{layout}-{profiling}.wav"));
                let mut command = Command::new(env!("CARGO_BIN_EXE_openjoc"));
                command.arg("render-joc").arg(&input).args([
                    "--layout",
                    layout,
                    "--validation-profile",
                    "etsi-strict",
                    "--no-progress",
                ]);
                command.arg("--output").arg(&output);
                if profiling {
                    command
                        .arg("--performance-report")
                        .arg(root.join(format!("{name}-{layout}.json")));
                }
                let result = command.output().expect("render encoded input");
                assert!(
                    result.status.success(),
                    "{name}/{layout}/{profiling}: {}",
                    String::from_utf8_lossy(&result.stderr)
                );
                fs::read(output).expect("rendered WAV")
            };
            let reference = render(false);
            let profiled = render(true);
            let pcm = decode(&reference).expect("decode reference WAV");
            assert_eq!(pcm.channels.len(), channels);
            assert_eq!(pcm.sample_rate, 48_000);
            // Only an unmarked jump drops the pending previous interval. An
            // explicit splice preserves it, as do increment and 1023-to-1 wrap.
            // All cases include exactly one 32-sample final linked-gain drain.
            let intervals = if drops_pending_interval { 3 } else { 4 };
            let frames = intervals * 1536 + 32;
            assert!(
                pcm.channels.iter().all(|channel| channel.len() == frames),
                "{name}/{layout}: expected {frames} samples per channel"
            );
            assert!(pcm.channels.iter().flatten().any(|sample| *sample != 0.0));
            assert!(
                pcm.channels.iter().any(|channel| {
                    channel[1536 - 32..1536].iter().any(|sample| *sample != 0.0)
                })
            );
            assert!(
                pcm.channels
                    .iter()
                    .any(|channel| { channel[frames - 32..].iter().any(|sample| *sample != 0.0) })
            );
            // The epoch boundary follows one retained interval after a gap,
            // or two after an explicit splice. Check for the gain-reset hole
            // at the boundary itself, not one interval before the splice.
            let boundary = if drops_pending_interval {
                1536
            } else {
                2 * 1536
            };
            let boundary_has_audio = pcm.channels.iter().any(|channel| {
                channel[boundary..boundary + 32]
                    .iter()
                    .any(|sample| *sample != 0.0)
            });
            assert_eq!(
                boundary_has_audio, !drops_pending_interval,
                "{name}/{layout}: gain history boundary at sample {boundary}"
            );
            assert!(
                reference == profiled,
                "{name}/{layout}: enabling profiling must preserve every PCM bit through drain"
            );
        }
    }
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn binaural_hrtf_selection_survives_profiling_and_backend_selection() {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-hrtf-selection-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("test directory");
    let input = root.join("input.ec3");
    fs::write(&input, synthetic_joc_compressed_input()).expect("synthetic input");

    let render = |hrtf: &str, backend: &str, report: bool| {
        let name = format!("{hrtf}-{backend}-{report}");
        let output = root.join(format!("{name}.wav"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_openjoc"));
        command.arg("render-joc").arg(&input).args([
            "--binaural-hrtf",
            hrtf,
            "--backend",
            backend,
            "--no-progress",
        ]);
        command.arg("--output").arg(&output);
        if report {
            command
                .arg("--performance-report")
                .arg(root.join(format!("{name}.json")));
        }
        let result = command.output().expect("render binaural fixture");
        assert!(
            result.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        if report || backend == "partitioned" {
            let summary = String::from_utf8(result.stdout).expect("UTF-8 summary");
            let preset = if hrtf == "sadie-ii-d1-ku100" {
                openjoc_sofa::BuiltinHrtf::SadieD1Ku100
            } else {
                openjoc_sofa::BuiltinHrtf::SadieD2Kemar
            };
            let metadata = preset.metadata();
            assert!(summary.contains(&format!("HRTF source: built-in {}", metadata.id)));
            assert!(summary.contains(&format!(
                "HRTF dataset: {}; {}",
                metadata.dataset, metadata.subject
            )));
            assert!(
                !summary.contains("SOFA: "),
                "bundled preset is not a user SOFA file"
            );
        }
        fs::read(output).expect("rendered WAV")
    };

    let d1 = render("sadie-ii-d1-ku100", "direct", false);
    let d2 = render("sadie-ii-d2-kemar", "direct", false);
    assert_ne!(d1, d2, "fixture must distinguish the two HRTFs");
    for (hrtf, reference) in [("sadie-ii-d1-ku100", d1), ("sadie-ii-d2-kemar", d2)] {
        assert!(
            render(hrtf, "direct", true) == reference,
            "profiling must preserve the selected HRTF and PCM bits: {hrtf}"
        );
    }
    // FFT and direct convolution have different rounding contracts; each
    // backend must still preserve HRTF selection and its own PCM under profiling.
    let partitioned_d1 = render("sadie-ii-d1-ku100", "partitioned", false);
    let partitioned_d2 = render("sadie-ii-d2-kemar", "partitioned", false);
    assert_ne!(partitioned_d1, partitioned_d2);
    assert_eq!(
        partitioned_d2,
        render("sadie-ii-d2-kemar", "partitioned", true)
    );
    fs::remove_dir_all(root).expect("cleanup");
}

fn out_of_range_joc_compressed_input() -> Vec<u8> {
    let emdf = joc_emdf(&inactive_oamd(), &one_object_joc());
    (0..2)
        .flat_map(|_| five_channel_audio_frame(&emdf))
        .collect()
}

#[test]
fn render_reads_large_input_incrementally_and_preserves_existing_outputs_on_error() {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-render-large-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("test directory");
    let input = root.join("large.ec3");
    fs::write(&input, synthetic_joc_compressed_input()).expect("valid prefix");
    // A logical file larger than the former whole-programme cap. Its invalid
    // suffix must be reached through the bounded framer, without loading it all.
    fs::OpenOptions::new()
        .write(true)
        .open(&input)
        .unwrap()
        .set_len(openjoc_container::DEFAULT_MAX_EAC3_BYTES as u64 + 1)
        .unwrap();
    for mode in ["session", "profiling", "normalization"] {
        let output = root.join(format!("{mode}.wav"));
        let report = root.join(format!("{mode}.json"));
        fs::write(&output, b"previous output").unwrap();
        fs::write(&report, b"previous report").unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_openjoc"));
        command
            .arg("render-joc")
            .arg(&input)
            .args(["--layout", "7.1.4", "--overwrite", "--no-progress"])
            .arg("--output")
            .arg(&output);
        if mode == "profiling" {
            command.arg("--performance-report").arg(&report);
        } else if mode == "normalization" {
            command.args(["--normalize-peak", "-3"]);
        }
        let result = command.output().expect("large input render");
        assert!(!result.status.success());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("syncword"), "{mode}: {error}");
        assert_eq!(fs::read(output).unwrap(), b"previous output");
        assert_eq!(fs::read(report).unwrap(), b"previous report");
    }
    assert_eq!(fs::read_dir(&root).unwrap().count(), 7);
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn render_raw_and_iso_bmff_preserve_complete_pcm_bits() {
    for tool in ["ffmpeg", "ffprobe"] {
        if Command::new(tool).arg("-version").output().is_err() {
            eprintln!("skipping container render parity: {tool} is required");
            return;
        }
    }
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-render-container-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).unwrap();
    let raw = root.join("input.ec3");
    let mp4 = root.join("input.mp4");
    fs::write(&raw, synthetic_joc_compressed_input()).unwrap();
    let mux = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-f", "eac3", "-i"])
        .arg(&raw)
        .args(["-c:a", "copy"])
        .arg(&mp4)
        .output()
        .unwrap();
    assert!(
        mux.status.success(),
        "{}",
        String::from_utf8_lossy(&mux.stderr)
    );
    for mode in ["session", "profiling", "normalization"] {
        let mut outputs = Vec::new();
        for (kind, input) in [("raw", &raw), ("mp4", &mp4)] {
            let output = root.join(format!("{mode}-{kind}.wav"));
            let mut command = Command::new(env!("CARGO_BIN_EXE_openjoc"));
            command
                .arg("render-joc")
                .arg(input)
                .args(["--layout", "7.1.4", "--reference-f64", "--no-progress"])
                .arg("--output")
                .arg(&output);
            if mode == "profiling" {
                command
                    .arg("--performance-report")
                    .arg(root.join(format!("{kind}.json")));
            } else if mode == "normalization" {
                command.args(["--normalize-peak", "-3"]);
            }
            let result = command.output().unwrap();
            assert!(
                result.status.success(),
                "{mode}/{kind}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            outputs.push(fs::read(output).unwrap());
        }
        assert!(
            outputs[0] == outputs[1],
            "complete PCM/tail differs for {mode}"
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn render_preflight_preserves_global_auto_and_late_error_indices() {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-render-profile-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).unwrap();
    let input = root.join("mixed.ec3");
    let mut bytes = synthetic_joc_compressed_input();
    bytes.extend(five_channel_audio_frame(&joc_emdf_for_profile(
        &inactive_oamd(),
        &bounded_one_object_joc(),
        true,
    )));
    fs::write(&input, &bytes).unwrap();
    let render = |profile: &str| {
        let output = root.join(format!("{profile}.wav"));
        let result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
            .arg("render-joc")
            .arg(&input)
            .args([
                "--layout",
                "7.1.4",
                "--validation-profile",
                profile,
                "--no-progress",
                "--overwrite",
            ])
            .arg("--performance-report")
            .arg(root.join(format!("{profile}.json")))
            .arg("--output")
            .arg(&output)
            .output()
            .unwrap();
        (result, output)
    };
    let (auto, auto_output) = render("auto");
    let (compat, compat_output) = render("observed-vendor-compat");
    assert!(
        auto.status.success(),
        "{}",
        String::from_utf8_lossy(&auto.stderr)
    );
    assert!(
        compat.status.success(),
        "{}",
        String::from_utf8_lossy(&compat.stderr)
    );
    assert!(
        String::from_utf8_lossy(&auto.stdout).contains("selected profile: OBSERVED_VENDOR_COMPAT")
    );
    assert_eq!(
        fs::read(auto_output).unwrap(),
        fs::read(compat_output).unwrap()
    );
    let (strict, _) = render("etsi-strict");
    assert!(!strict.status.success());

    // A late missing carrier must retain the programme-wide frame index.
    bytes.truncate(synthetic_joc_compressed_input().len());
    bytes.extend(five_channel_audio_frame(&[]));
    fs::write(&input, bytes).unwrap();
    let (failed, _) = render("auto");
    assert!(!failed.status.success());
    let error = String::from_utf8_lossy(&failed.stderr);
    assert!(error.contains("required frame 8"), "{error}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn render_reader_errors_keep_programme_frame_and_byte_offsets() {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-render-error-offsets-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).unwrap();
    let original = include_bytes!("fixtures/joc.ec3");
    let frames = openjoc_eac3::index_syncframes(original).unwrap();
    assert_eq!(frames.len(), 8);
    let mut dependent = original[..frames[0].header.frame_size].to_vec();
    dependent[2] = (dependent[2] & 0x3f) | 0x40;
    dependent[4] = (dependent[4] & 0x3f) | 0x40;
    let mut mismatch = original.to_vec();
    mismatch.extend(dependent);
    let indexed = openjoc_eac3::index_syncframes(&mismatch).unwrap();
    let expected_mismatch = openjoc_eac3::group_access_units(&indexed)
        .expect_err("dependent frame must disagree with its independent frame")
        .to_string();
    assert!(expected_mismatch.contains("frame 8"));

    let mut truncated = original.to_vec();
    truncated.extend_from_slice(&original[..frames[0].header.frame_size - 1]);
    let expected_truncation = openjoc_eac3::index_syncframes(&truncated)
        .expect_err("last frame must be truncated")
        .to_string();
    for (name, bytes, expected) in [
        ("mismatch", mismatch, expected_mismatch),
        ("truncated", truncated, expected_truncation),
    ] {
        let input = root.join(format!("{name}.ec3"));
        fs::write(&input, bytes).unwrap();
        for mode in ["session", "profiling", "normalization"] {
            let output = root.join(format!("{name}-{mode}.wav"));
            let mut command = Command::new(env!("CARGO_BIN_EXE_openjoc"));
            command
                .arg("render-joc")
                .arg(&input)
                .args(["--layout", "7.1.4", "--no-progress"])
                .arg("--output")
                .arg(&output);
            if mode == "profiling" {
                command
                    .arg("--performance-report")
                    .arg(root.join(format!("{name}.json")));
            } else if mode == "normalization" {
                command.args(["--normalize-peak", "-3"]);
            }
            let result = command.output().unwrap();
            assert!(!result.status.success());
            let error = String::from_utf8_lossy(&result.stderr);
            assert!(error.contains(&expected), "{name}/{mode}: {error}");
            assert!(!output.exists());
        }
    }
    fs::remove_dir_all(root).unwrap();
}

fn collect_binaural_session_frames(
    stream: &[u8],
    receive_before_push: bool,
) -> Vec<OpenJocPcmFrame> {
    let frames = openjoc_eac3::index_syncframes(stream).expect("index synthetic stream");
    let units = openjoc_eac3::group_access_units(&frames).expect("group synthetic stream");
    let mut session = OpenJocSession::new(OpenJocConfig {
        render_mode: RenderMode::Binaural,
        speaker_layout: "5.1".to_owned(),
        validation_profile: ValidationProfile::ObservedVendorCompat,
        dialnorm: DialnormMode::Default,
        binaural: Some(BinauralConfig::builtin_generic("5.1")),
        ..OpenJocConfig::default()
    })
    .expect("synthetic binaural session");
    let mut output = Vec::new();
    for (index, unit) in units.iter().copied().enumerate() {
        if receive_before_push {
            assert!(session.receive_frame().is_none());
        }
        let first = frames[unit.first_frame];
        let last = frames[unit.first_frame + unit.frame_count - 1];
        let end = last.offset + last.header.frame_size;
        let status = session
            .push_packet(OpenJocPacket {
                data: &stream[first.offset..end],
                pts_samples: Some(i64::try_from(index * usize::from(unit.samples)).expect("PTS")),
                discontinuity: false,
                preroll: false,
            })
            .expect("push synthetic AU");
        assert_ne!(status, OpenJocStatus::OutputPending);
        if receive_before_push {
            assert_eq!(session.output_info().channel_count, 2);
        }
        while let Some(frame) = session.receive_frame() {
            output.push(frame);
        }
    }
    let _ = session.drain().expect("drain synthetic session");
    while let Some(frame) = session.receive_frame() {
        output.push(frame);
    }
    output
}

fn epoch_dynamic_oamd(count: u8, x: u64, warp3: bool) -> Vec<u8> {
    let mut prefix = Vec::new();
    for (value, width) in [
        (0, 2),
        (u64::from(count), 5),
        (1, 1),
        (1, 1),
        (0, 1),
        (1 + u64::from(warp3), 4),
    ] {
        push(&mut prefix, value, width);
    }
    let mut element = vec![false];
    for (value, width) in [(0, 2 + 3 + 6 + 2), (1, 1), (1, 1), (0, 1)] {
        push(&mut element, value, width);
    }
    for _ in 0..count {
        for (value, width) in [
            (0, 1),
            (0, 2),
            (1, 1),
            (x, 6),
            (31, 6),
            (1, 1),
            (12, 4),
            (0, 1 + 3 + 1 + 2 + 1 + 1 + 1),
        ] {
            push(&mut element, value, width);
        }
    }
    // OAMD variable_bits_max(width=4): larger legal object elements use
    // one continuation group before their final size nibble.
    let size = element.len().div_ceil(8);
    let n = (size - 1) as u64;
    push(&mut prefix, 1, 4);
    if n >= 16 {
        push(&mut prefix, n / 16 - 1, 4);
        push(&mut prefix, 1, 1);
    }
    push(&mut prefix, n % 16, 4);
    push(&mut prefix, 0, 1);
    element.resize(size * 8, false);
    prefix.extend(element);
    if warp3 {
        push_element(
            &mut prefix,
            2,
            1,
            &[false, true, true, true, false, true, false, true],
        );
    }
    pack(prefix)
}

fn epoch_joc(count: u8, sequence: u16, symbol: u16) -> Vec<u8> {
    let mut bits = Vec::new();
    for (value, width) in [
        (3, 3),
        (u64::from(count - 1), 6),
        (0, 3),
        (2, 3),
        (17, 5),
        (u64::from(sequence), 10),
    ] {
        push(&mut bits, value, width);
    }
    for _ in 0..count {
        push(&mut bits, 1, 1);
        push(&mut bits, 0, 7);
    }
    let codeword = huffman_codeword_for(all_huffman_tables()[0].nodes, symbol);
    for row in 0..count {
        for channel in 0..5 {
            if channel == row % 5 {
                bits.extend_from_slice(&codeword);
            } else {
                push(&mut bits, 0, 1);
            }
        }
    }
    pack(bits)
}

// Same legal standard-bed null/reset representation as the native
// PayloadDecoder's standard_bed_splice regression. Its zero matrix is
// independently verified by the ordinary decoder, not by the test label.
fn epoch_standard_bed(sequence: u16, live: bool) -> Vec<u8> {
    let mut j = Vec::new();
    for (n, w) in [
        (3, 3),
        (14, 6),
        (0, 3),
        (4, 3),
        (0, 5),
        (u64::from(sequence), 10),
    ] {
        push(&mut j, n, w);
    }
    for _ in 0..15 {
        push(&mut j, 1, 1);
        push(&mut j, 0, 7);
    }
    for i in 0..75 {
        if live && i == 0 {
            push(&mut j, 3, 2);
        } else {
            push(&mut j, 0, 1);
        }
    }
    let mut o = Vec::new();
    for (n, w) in [
        (0, 2),
        (15, 5),
        (0, 1),
        (1, 4),
        (9, 4),
        (511, 10),
        (0, 1),
        (1, 4),
        (1, 4),
        (11, 4),
        (0, 1),
    ] {
        push(&mut o, n, w);
    }
    push(&mut o, 0, 14);
    push(&mut o, 1, 1);
    for _ in 0..16 {
        push(&mut o, 2, 5);
    }
    push(&mut o, 0, 1);
    audio_frame_with_metadata_and_lfe(&joc_emdf(&pack(o), &pack(j)), &[0x01, 16], true, true)
}

fn epoch_dynamic_au(count: u8, sequence: u16, x: u64, warp3: bool) -> Vec<u8> {
    audio_frame_with_metadata_and_lfe(
        &joc_emdf_for_profile(
            &epoch_dynamic_oamd(count, x, warp3),
            &epoch_joc(count, sequence, 1),
            warp3,
        ),
        &[0x01, count + 1],
        true,
        true,
    )
}

fn adm_chunk(wave: &[u8], id: [u8; 4]) -> &[u8] {
    assert_eq!(&wave[..4], b"RIFF");
    let mut pos = 12;
    while pos + 8 <= wave.len() {
        let size = u32::from_le_bytes(wave[pos + 4..pos + 8].try_into().unwrap()) as usize;
        if wave[pos..pos + 4] == id {
            return &wave[pos + 8..pos + 8 + size];
        }
        pos += 8 + size + (size % 2);
    }
    panic!("missing ADM chunk {id:?}");
}

#[test]
fn diagnostic_capture_rolls_back_unrepresentable_scene_and_allows_retry() {
    let root = std::env::temp_dir().join(format!(
        "openjoc-decode-epoch-rollback-{}",
        std::process::id()
    ));
    fs::create_dir_all(&root).unwrap();
    let prefix = [
        epoch_dynamic_au(15, 1, 16, true),
        epoch_dynamic_au(15, 2, 24, true),
    ]
    .concat();
    let mixed = [
        prefix.clone(),
        epoch_standard_bed(0, false),
        epoch_standard_bed(0, false),
    ]
    .concat();
    let resumed = [
        mixed.clone(),
        epoch_dynamic_au(2, 0, 40, false),
        epoch_dynamic_au(2, 1, 36, false),
    ]
    .concat();
    let source = root.join("input.ec3");
    let capture = root.join("capture");
    let run = |input: &[u8], output: &std::path::Path, streaming: bool| {
        fs::write(&source, input).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_openjoc"));
        command
            .arg("decode")
            .arg(&source)
            .arg("--internal-base")
            .arg("-o")
            .arg(output);
        if streaming {
            command.arg("--streaming");
        }
        command.output().unwrap()
    };
    let no_staging = || {
        assert!(
            fs::read_dir(&root)
                .unwrap()
                .filter_map(Result::ok)
                .all(|entry| !entry.file_name().to_string_lossy().contains(".partial-"))
        );
    };
    // Capture cannot represent an admitted stream that changes its OAMD
    // topology. Keep the checked error but don't publish prefix artifacts.
    for _ in 0..2 {
        let rejected = run(&mixed, &capture, false);
        assert!(!rejected.status.success());
        let error = String::from_utf8_lossy(&rejected.stderr);
        assert!(error.contains("openjoc[unsupported-feature]"));
        assert!(
            error.contains("JOC dynamic output count 15 does not match OAMD dynamic slot count 0")
        );
        assert!(!capture.exists());
        no_staging();
    }
    let recovered = run(&prefix, &capture, false);
    assert!(
        recovered.status.success(),
        "{}",
        String::from_utf8_lossy(&recovered.stderr)
    );
    let manifest = fs::read(capture.join("scene.json")).unwrap();
    assert!(
        capture
            .join("diagnostics/reconstruction_rows/row_000.wav")
            .is_file()
    );
    assert!(!run(&mixed, &capture, false).status.success());
    assert_eq!(fs::read(capture.join("scene.json")).unwrap(), manifest);
    no_staging();

    // Streaming has no retained ObjectScene and can emit the constant
    // reconstruction-row population. A resumed different row count is
    // explicitly unsupported by those fixed diagnostic WAVs, not by ADM.
    let streaming = root.join("streaming");
    let streamed = run(&mixed, &streaming, true);
    assert!(
        streamed.status.success(),
        "{}",
        String::from_utf8_lossy(&streamed.stderr)
    );
    assert!(!streaming.join("scene.json").exists());
    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(streaming.join("debug/streaming_summary.json")).unwrap())
            .unwrap();
    assert_eq!(summary["duration_samples"], 6144);
    assert_eq!(summary["frames"], 4);
    let changed_rows = root.join("changed-rows");
    let rejected = run(&resumed, &changed_rows, true);
    assert!(!rejected.status.success());
    assert!(
        String::from_utf8_lossy(&rejected.stderr)
            .contains("reconstruction-basis row count changed during streaming decode")
    );
    assert!(!changed_rows.exists());
    no_staging();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn export_adm_explicit_source_epochs_keep_real_tails_and_transport_identity() {
    let _lock = ADM_EXPORT_TEST_LOCK.lock().expect("ADM export test lock");
    let root = std::env::temp_dir().join(format!("openjoc-adm-epochs-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let prefix = [
        epoch_dynamic_au(15, 1, 16, true),
        epoch_dynamic_au(15, 2, 24, true),
    ]
    .concat();
    let nulls = [epoch_standard_bed(0, false), epoch_standard_bed(0, false)].concat();
    let resumed = [
        epoch_dynamic_au(2, 0, 40, false),
        epoch_dynamic_au(2, 1, 36, false),
    ]
    .concat();
    let export = |name: &str, input: &[u8], policy: &str| {
        let source = root.join(format!("{name}.ec3"));
        let wave = root.join(format!("{name}.wav"));
        fs::write(&source, input).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_openjoc"));
        command.arg("export-adm").arg(&source).arg("-o").arg(&wave);
        if policy != "best-effort" {
            command.args(["--adm-policy", policy]);
        }
        let result = command.output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        // The joint raw positions sidecar must not change the ADM's resolved,
        // proven-null, or resumed transport epochs, or their source-time tails.
        let both = root.join(format!("{name}-both.wav"));
        let separate_positions = root.join(format!("{name}-positions.jsonl"));
        let both_positions = root.join(format!("{name}-both-positions.jsonl"));
        let positions = Command::new(env!("CARGO_BIN_EXE_openjoc"))
            .arg("export-positions")
            .arg(&source)
            .arg("-o")
            .arg(&separate_positions)
            .output()
            .unwrap();
        assert!(
            positions.status.success(),
            "{}",
            String::from_utf8_lossy(&positions.stderr)
        );
        let joint = Command::new(env!("CARGO_BIN_EXE_openjoc"))
            .arg("export-adm")
            .arg(&source)
            .arg("-o")
            .arg(&both)
            .arg("--adm-policy")
            .arg(policy)
            .arg("--positions")
            .arg(&both_positions)
            .output()
            .unwrap();
        assert!(
            joint.status.success(),
            "{}",
            String::from_utf8_lossy(&joint.stderr)
        );
        assert_eq!(fs::read(&wave).unwrap(), fs::read(&both).unwrap());
        assert_eq!(
            fs::read(wave.with_extension("adm-report.json")).unwrap(),
            fs::read(both.with_extension("adm-report.json")).unwrap()
        );
        assert_eq!(
            fs::read(separate_positions).unwrap(),
            fs::read(both_positions).unwrap()
        );
        // A viewer uses the same source epochs and exact late PCM tails without XML.
        let light = root.join(format!("{name}-rows.wav"));
        let light_side = root.join(format!("{name}-rows.jsonl"));
        let status = Command::new(env!("CARGO_BIN_EXE_openjoc"))
            .arg("export-reconstruction")
            .arg(&source)
            .arg("-o")
            .arg(&light)
            .arg("--positions")
            .arg(&light_side)
            .output()
            .unwrap();
        assert!(
            status.status.success(),
            "{}",
            String::from_utf8_lossy(&status.stderr)
        );
        assert!(
            adm_chunk(&fs::read(&light).unwrap(), *b"data")
                == adm_chunk(&fs::read(&wave).unwrap(), *b"data")
        );
        assert!(
            fs::read(&light_side).unwrap()
                == fs::read(root.join(format!("{name}-positions.jsonl"))).unwrap()
        );
        let l: serde_json::Value = serde_json::from_slice(
            &fs::read(light.with_extension("reconstruction-report.json")).unwrap(),
        )
        .unwrap();
        let periods = l["source_reconstruction_epochs"].as_array().unwrap();
        let pairs = l["epoch_carrier_bindings"].as_array().unwrap();
        for (index, period) in periods.iter().enumerate() {
            let found = pairs
                .iter()
                .filter(|p| p["epoch"].as_u64().unwrap() == index as u64)
                .count();
            if period["binding_state"] == "carrier_local_rows" {
                assert_eq!(
                    found as u64,
                    period["transport_row_count"].as_u64().unwrap()
                );
            } else {
                assert_eq!(found, 0);
            }
        }
        if name == "resume" {
            assert_eq!(periods.len(), 4);
            assert_eq!(periods[3]["first_transport_row"], 15);
            assert_eq!(periods[1]["binding_state"], "proven_null_reconstruction");
            assert_eq!(
                pairs
                    .iter()
                    .find(|p| p["epoch"] == 3 && p["local_row"] == 0)
                    .unwrap()["wave_channel"],
                21
            );
        }
        let validation = Command::new(env!("CARGO_BIN_EXE_openjoc"))
            .arg("validate-adm")
            .arg(&wave)
            .output()
            .unwrap();
        assert!(
            validation.status.success(),
            "{}",
            String::from_utf8_lossy(&validation.stderr)
        );
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(wave.with_extension("adm-report.json")).unwrap())
                .unwrap();
        (fs::read(wave).unwrap(), report)
    };
    let (standalone, pr) = export("prefix", &prefix, "strict");
    let frames = 3072;
    let bytes_per_sample = 3;
    let stride = 21 * bytes_per_sample;
    let reference = adm_chunk(&standalone, *b"data");
    assert_eq!(reference.len(), frames * stride);
    assert!(
        reference
            .chunks_exact(stride)
            .any(|f| f[6 * 3..].iter().any(|b| *b != 0))
    );
    assert_eq!(pr["reconstruction_pcm_time_domain"], "source_aligned");
    let mixed = [prefix.clone(), nulls.clone()].concat();
    let (wave, report) = export("mixed", &mixed, "best-effort");
    let data = adm_chunk(&wave, *b"data");
    assert_eq!(data.len(), 2 * frames * stride);
    assert_eq!(
        &data[..frames * stride],
        reference,
        "the previous epoch must include its real EOF-equivalent reconstruction tail"
    );
    assert!(
        data[frames * stride..]
            .chunks_exact(stride)
            .all(|f| f[6 * 3..].iter().all(|b| *b == 0))
    );
    let epochs = report["source_reconstruction_epochs"].as_array().unwrap();
    assert_eq!(epochs.len(), 3);
    assert_eq!(epochs[0]["binding_state"], "resolved_within_epoch");
    assert_eq!(epochs[0]["start_sample"], 0);
    assert_eq!(epochs[0]["end_sample"], 3072);
    for epoch in &epochs[1..] {
        assert_eq!(epoch["binding_state"], "proven_null_reconstruction");
        assert_eq!(epoch["transport_row_count"], 0);
    }
    assert_eq!(report["dynamic_objects_with_bound_pcm"], 15);
    assert_eq!(report["decoded_joc_object_binding_state"], "epoch_scoped");
    let xml = std::str::from_utf8(adm_chunk(&wave, *b"axml")).unwrap();
    assert!(xml.contains("AO_100B"));
    // A distinct future dynamic population does not inherit or overwrite the
    // prior epoch's object slots; source-time silence remains explicit.
    let resumed_stream = [mixed.clone(), resumed].concat();
    let (wave, report) = export("resume", &resumed_stream, "best-effort");
    let data = adm_chunk(&wave, *b"data");
    let stride2 = 23 * 3;
    assert_eq!(data.len(), 3 * frames * stride2);
    for (a, b) in data[..frames * stride2]
        .chunks_exact(stride2)
        .zip(reference.chunks_exact(stride))
    {
        assert_eq!(&a[..stride], b);
        assert!(a[stride..].iter().all(|v| *v == 0));
    }
    assert!(
        data[frames * stride2..2 * frames * stride2]
            .chunks_exact(stride2)
            .all(|f| f[6 * 3..].iter().all(|b| *b == 0))
    );
    assert!(
        data[2 * frames * stride2..]
            .chunks_exact(stride2)
            .all(|f| f[6 * 3..stride].iter().all(|b| *b == 0))
    );
    assert!(
        data[2 * frames * stride2..]
            .chunks_exact(stride2)
            .any(|f| f[stride..].iter().any(|b| *b != 0))
    );
    assert_eq!(
        report["source_reconstruction_epochs"][3]["first_transport_row"],
        15
    );
    assert_eq!(
        report["source_reconstruction_epochs"][3]["transport_row_count"],
        2
    );
    // ADM transport position blocks retain real update timing. The old
    // trajectory ends at its last position through the silent interval;
    // the distinct resumed object starts with its own initial position.
    let xml = std::str::from_utf8(adm_chunk(&wave, *b"axml")).unwrap();
    for (id, rtime, duration, x) in [
        (
            "AB_00031007_00000001",
            "00:00:00.000000000",
            "00:00:00.032000000",
            "-0.483871",
        ),
        (
            "AB_00031007_00000002",
            "00:00:00.032000000",
            "00:00:00.160000000",
            "-0.225806",
        ),
        (
            "AB_00031016_00000001",
            "00:00:00.000000000",
            "00:00:00.160000000",
            "0.290323",
        ),
        (
            "AB_00031016_00000002",
            "00:00:00.160000000",
            "00:00:00.032000000",
            "0.161290",
        ),
    ] {
        let header = format!(r#"audioBlockFormatID="{id}" rtime="{rtime}" duration="{duration}""#);
        let block = xml
            .split_once(&header)
            .unwrap()
            .1
            .split_once("</audioBlockFormat>")
            .unwrap()
            .0;
        assert!(block.contains(&format!(r#"<position coordinate="X">{x}</position>"#)));
    }
    let mut decoder = openjoc_eac3::JocAccessUnitPcmDecoder::new();
    let indexed = openjoc_eac3::index_syncframes(&resumed_stream).unwrap();
    let units = openjoc_eac3::group_access_units(&indexed).unwrap();
    let mut lfe_oracle = Vec::new();
    for unit in units {
        let pcm = decoder
            .decode_pcm_planes_with_policy(
                &resumed_stream,
                &indexed,
                unit,
                &vec![0.0; 32768],
                openjoc_eac3::InternalBasePolicy::CurrentDefault,
            )
            .unwrap();
        let lfe = pcm.compatibility_pcm.lfe.unwrap();
        assert_eq!(lfe, pcm.joc_input_pcm.lfe.unwrap());
        for value in lfe {
            let quantized = (value * 8_388_608.0)
                .round()
                .clamp(-8_388_608.0, 8_388_607.0) as i32;
            lfe_oracle.extend_from_slice(&quantized.to_le_bytes()[..3]);
        }
    }
    let exported_lfe = data
        .chunks_exact(stride2)
        .flat_map(|frame| frame[9..12].iter().copied())
        .collect::<Vec<_>>();
    assert_eq!(exported_lfe, lfe_oracle);
    assert!(
        exported_lfe
            .chunks_exact(1536 * 3)
            .all(|au| au.iter().any(|b| *b != 0))
    );
    assert_eq!(
        report["source_reconstruction_epochs"][0]["binding_profile"],
        "E_AC_3_JOC_OBSERVED_ORDINARY_COMPAT_WARP3_PROFILE"
    );
    // Strict retains its defined binding boundary; no nonzero unknown bed
    // row or unsignalled discontinuity is silently skipped or relabeled.
    for (name, bytes, policy) in [
        ("strict-null", mixed, "strict"),
        (
            "nonzero-bed",
            [prefix.clone(), epoch_standard_bed(0, true)].concat(),
            "best-effort",
        ),
        (
            "sequence-gap",
            out_of_range_joc_compressed_input(),
            "best-effort",
        ),
        (
            "ordinary-gap",
            synthetic_joc_compressed_input(),
            "best-effort",
        ),
    ] {
        let input = root.join(format!("{name}.ec3"));
        let wave = root.join(format!("{name}.wav"));
        fs::write(&input, bytes).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
            .arg("export-adm")
            .arg(&input)
            .arg("-o")
            .arg(&wave)
            .args(["--adm-policy", policy])
            .output()
            .unwrap();
        assert!(!result.status.success(), "unexpected export for {name}");
        assert!(!wave.exists());
        assert!(!wave.with_extension("adm-report.json").exists());
    }
    // A new continuous capture retains the old raw diagnostic rows plus its
    // actual QMF tail; export from it must equal the direct source exactly.
    let capture = root.join("capture");
    let input = root.join("prefix.ec3");
    let result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .arg("decode")
        .arg(&input)
        .args(["--internal-base", "--output-format", "f64", "-o"])
        .arg(&capture)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let captured = root.join("captured.wav");
    let result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .arg("export-adm")
        .arg(&capture)
        .args(["--adm-policy", "strict", "-o"])
        .arg(&captured)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read(&captured).unwrap(), standalone);
    // Independently compute source-time sample k from raw causal sample
    // k + the documented filterbank delay, concatenated with the actual tail.
    let basis: openjoc_joc::ReconstructionBasis = serde_json::from_slice(
        &fs::read(capture.join("diagnostics/reconstruction_basis.json")).unwrap(),
    )
    .unwrap();
    let timing: serde_json::Value = serde_json::from_slice(
        &fs::read(capture.join("diagnostics/reconstruction_tail.json")).unwrap(),
    )
    .unwrap();
    let latency = timing["qmf_latency_samples"].as_u64().unwrap() as usize;
    let tail: openjoc_joc::ReconstructionBasis =
        serde_json::from_value(timing["tail"].clone()).unwrap();
    assert_eq!(
        latency,
        openjoc_joc::ReconstructionOutputTimeline::qmf_latency_samples()
    );
    assert!(tail.rows.iter().flatten().any(|x| *x != 0.0));
    let mut expected = vec![vec![]; basis.rows.len()];
    let to_s24 = |v: f64| {
        let word = (v * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
        word.to_le_bytes()
    };
    for (row, raw) in basis.rows.iter().enumerate() {
        assert_eq!(raw.len(), frames);
        for &value in raw.iter().chain(&tail.rows[row]).skip(latency).take(frames) {
            expected[row].extend_from_slice(&to_s24(value)[..3]);
        }
    }
    for (sample, frame) in reference.chunks_exact(stride).enumerate() {
        for (row, aligned) in expected.iter().enumerate() {
            let offset = (6 + row) * 3;
            assert_eq!(
                &frame[offset..offset + 3],
                &aligned[sample * 3..sample * 3 + 3]
            );
        }
    }
    // Older diagnostic captures never carried the actual delayed tail.
    // Retain their existing raw samples instead of guessing or inventing it.
    let manifest_path = capture.join("scene.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    assert_eq!(
        manifest
            .as_object_mut()
            .unwrap()
            .remove("source_reconstruction_timing")
            .unwrap(),
        "openjoc.causal-qmf-tail.v1"
    );
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    fs::remove_file(capture.join("diagnostics/reconstruction_tail.json")).unwrap();
    let legacy = root.join("legacy.wav");
    let legacy_result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .arg("export-adm")
        .arg(&capture)
        .args(["--adm-policy", "strict", "-o"])
        .arg(&legacy)
        .output()
        .unwrap();
    assert!(
        legacy_result.status.success(),
        "{}",
        String::from_utf8_lossy(&legacy_result.stderr)
    );
    let legacy_bytes = fs::read(&legacy).unwrap();
    for (sample, frame) in adm_chunk(&legacy_bytes, *b"data")
        .chunks_exact(stride)
        .enumerate()
    {
        for (row, raw) in basis.rows.iter().enumerate() {
            let offset = (6 + row) * 3;
            assert_eq!(&frame[offset..offset + 3], &to_s24(raw[sample])[..3]);
        }
    }
    assert_ne!(legacy_bytes, standalone);
    let legacy_report: serde_json::Value =
        serde_json::from_slice(&fs::read(legacy.with_extension("adm-report.json")).unwrap())
            .unwrap();
    assert_eq!(
        legacy_report["reconstruction_pcm_time_domain"],
        "provided_capture_samples_unverified_alignment"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn export_adm_compressed_input_writes_report_validates_and_cleans_decode_root() {
    let _lock = ADM_EXPORT_TEST_LOCK.lock().expect("ADM export test lock");
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        eprintln!("skipping compressed ADM export test: ffmpeg is required");
        return;
    }
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-adm-export-e2e-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("test directory");
    let input = root.join("input.ec3");
    fs::write(&input, consecutive_adm_fixture(0, 8)).expect("synthetic compressed input");
    let wav_output = root.join("reconstructed.wav");
    let bw64_output = root.join("reconstructed.bw64");
    let report = root.join("reconstructed.adm-report.json");
    let before = adm_temp_roots();

    let run_export = |output: &PathBuf| {
        Command::new(env!("CARGO_BIN_EXE_openjoc"))
            .args([
                "export-adm",
                input.to_str().expect("input path"),
                "-o",
                output.to_str().expect("output path"),
            ])
            .output()
            .expect("run compressed ADM export")
    };
    let export = run_export(&wav_output);
    assert!(
        export.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&export.stdout),
        String::from_utf8_lossy(&export.stderr)
    );
    assert!(!String::from_utf8_lossy(&export.stderr).contains("Analyzing JOC stream"));
    assert!(!String::from_utf8_lossy(&export.stderr).contains("Exporting reconstructed ADM"));
    assert!(
        wav_output.is_file(),
        "WAV-named ADM BWF output was not written"
    );
    assert!(report.is_file(), "adjacent ADM report was not written");
    let report_bytes = fs::read(&report).expect("read report");
    let report_value: serde_json::Value =
        serde_json::from_slice(&report_bytes).expect("parse report");
    assert_eq!(report_value["source_is_lossy_e_ac_3_joc"], true);
    assert_eq!(report_value["adm_bwf_container"], "RIFF");
    assert_eq!(
        report_value["dolby_authorship_metadata_state"],
        "not-generated"
    );
    assert_eq!(report_value["original_adm_master_recovered"], false);
    assert_eq!(report_value["lossless_round_trip"], false);
    assert_eq!(report_value["semantic_binding_state"], "unresolved");
    assert_eq!(report_value["dynamic_objects_with_bound_pcm"], 0);

    let validation = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args(["validate-adm", wav_output.to_str().expect("output path")])
        .output()
        .expect("run ADM validation");
    assert!(
        validation.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&validation.stdout),
        String::from_utf8_lossy(&validation.stderr)
    );
    assert!(String::from_utf8_lossy(&validation.stdout).contains("RIFF ADM BWF STRUCTURE PASS"));
    let wav_bytes = fs::read(&wav_output).expect("read WAV-named ADM BWF output");
    assert_eq!(&wav_bytes[0..4], b"RIFF");
    assert_eq!(&wav_bytes[8..12], b"WAVE");
    for chunk in [
        b"JUNK".as_slice(),
        b"fmt ",
        b"data",
        b"axml",
        b"chna",
        b"dbmd",
    ] {
        assert!(
            wav_bytes
                .windows(chunk.len())
                .any(|candidate| candidate == chunk),
            "required ADM BWF chunk missing: {:?}",
            std::str::from_utf8(chunk).expect("chunk name")
        );
    }

    // Changing only the extension still targets the same sidecar report.
    let refused = run_export(&bw64_output);
    assert!(!refused.status.success());
    assert_eq!(fs::read(&report).unwrap(), report_bytes);
    assert!(!bw64_output.exists());
    let bw64_export = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .arg("export-adm")
        .arg(&input)
        .arg("-o")
        .arg(&bw64_output)
        .arg("--overwrite")
        .output()
        .expect("explicitly replace shared sidecar");
    assert!(
        bw64_export.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&bw64_export.stdout),
        String::from_utf8_lossy(&bw64_export.stderr)
    );
    let bw64_validation = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args(["validate-adm", bw64_output.to_str().expect("output path")])
        .output()
        .expect("validate .bw64-named ADM BWF output");
    assert!(bw64_validation.status.success());
    assert_eq!(
        wav_bytes,
        fs::read(&bw64_output).expect("read .bw64-named output")
    );
    assert_eq!(
        before,
        adm_temp_roots(),
        "ADM decode root leaked after success"
    );
    fs::remove_dir_all(&root).expect("remove test directory");
}

#[test]
fn export_adm_out_of_range_failure_preserves_existing_outputs_and_cleans_staging() {
    let _lock = ADM_EXPORT_TEST_LOCK.lock().expect("ADM export test lock");
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-adm-range-failure-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("test directory");
    let input = root.join("out-of-range.ec3");
    fs::write(&input, consecutive_adm_fixture(48, 2)).expect("synthetic compressed input");
    let output = root.join("reconstructed.wav");
    let report = root.join("reconstructed.adm-report.json");
    fs::write(&output, b"previous output").expect("prior output");
    fs::write(&report, b"previous report").expect("prior report");

    let export = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args([
            "export-adm",
            input.to_str().expect("input path"),
            "-o",
            output.to_str().expect("output path"),
            "--overwrite",
        ])
        .output()
        .expect("run failing compressed ADM export");
    assert!(!export.status.success());
    let stderr = String::from_utf8_lossy(&export.stderr);
    assert!(stderr.contains("openjoc[output-range]"), "{stderr}");
    assert!(!stderr.contains("openjoc[decode-failure]"), "{stderr}");
    assert!(
        stderr.contains("no clipping or normalization was applied"),
        "{stderr}"
    );
    assert!(
        stderr.contains("track ") && stderr.contains("sample "),
        "{stderr}"
    );
    assert!(
        String::from_utf8_lossy(&export.stderr).contains("requires [-1, 1]"),
        "stderr={}",
        String::from_utf8_lossy(&export.stderr)
    );
    assert_eq!(
        fs::read(&output).expect("preserved output"),
        b"previous output"
    );
    assert_eq!(
        fs::read(&report).expect("preserved report"),
        b"previous report"
    );
    assert!(
        fs::read_dir(&root)
            .expect("read test directory")
            .all(|entry| !entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .contains(".partial-")),
        "partial ADM artifact leaked"
    );
    fs::remove_dir_all(&root).expect("remove test directory");
}

#[test]
fn export_adm_decode_failure_cleans_decode_root_without_overwrite_bypass() {
    let _lock = ADM_EXPORT_TEST_LOCK.lock().expect("ADM export test lock");
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-adm-export-failure-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("test directory");
    let input = root.join("invalid.ec3");
    fs::write(&input, b"not a compressed JOC input").expect("invalid input");
    let output = root.join("reconstructed.bw64");
    let before = adm_temp_roots();

    let export = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args([
            "export-adm",
            input.to_str().expect("input path"),
            "-o",
            output.to_str().expect("output path"),
        ])
        .output()
        .expect("run failing compressed ADM export");
    assert!(!export.status.success());
    let stderr = String::from_utf8_lossy(&export.stderr);
    assert!(!stderr.contains("refusing to overwrite output directory"));
    assert!(!output.exists());
    assert!(!output.with_extension("adm-report.json").exists());
    assert!(
        fs::read_dir(&root)
            .expect("read test directory")
            .all(|entry| !entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .contains(".partial-")),
        "partial ADM artifact leaked"
    );
    assert_eq!(
        before,
        adm_temp_roots(),
        "ADM decode root leaked after decode failure"
    );
    fs::remove_dir_all(&root).expect("remove test directory");
}

#[test]
fn frontend_schedule_parity_survives_a_dynamic_metadata_transition() {
    let joc = one_object_joc();
    let first = joc_emdf_for_profile(&active_object_oamd(true), &joc, true);
    let second = joc_emdf_for_profile(&active_object_oamd(false), &joc, true);
    let stream = [
        five_channel_audio_frame(&first),
        five_channel_audio_frame(&second),
    ]
    .concat();
    let trace = openjoc_api::trace_access_units(&stream, Some(0)).expect("trace synthetic AUs");
    assert_eq!(trace.len(), 2);
    assert_eq!(trace[0].pts_samples, Some(0));
    assert_eq!(trace[1].pts_samples, Some(1536));
    assert_ne!(trace[0].sha256, trace[1].sha256);

    let schedule_a = collect_binaural_session_frames(&stream, false);
    let schedule_b = collect_binaural_session_frames(&stream, true);
    assert_eq!(schedule_a, schedule_b);
}

#[test]
fn inspect_command_reports_timing_profile_payloads_and_complexity() {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!("openjoc-inspect-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&root).expect("test directory");
    let input = root.join("profile.ec3");
    fs::write(&input, joc_frame(&joc_emdf(&[0xa5], &[0x5a]), 2)).expect("write input");

    let result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args(["inspect", input.to_str().expect("input path")])
        .output()
        .expect("run openjoc");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let output = String::from_utf8(result.stdout).expect("UTF-8 output");
    assert!(output.contains("Access units           1"));
    assert!(output.contains("Sample rates           [48000] Hz"));
    assert!(output.contains("Total samples          1536"));
    assert!(output.contains("Complexity index       [2]"));
    assert!(output.contains("Payload 11"));
    assert!(output.contains("Payload 14"));
    assert!(output.contains("1..1 bytes"));
    assert!(
        output
            .contains("audio-block skipfld: 0 observed in 0 reached prefixes; 6 blocks unresolved")
    );
    assert!(!output.contains("Open the objects"));
    assert!(!output.contains("\x1b["));

    fs::remove_dir_all(&root).expect("remove test directory");
}

#[test]
fn inspect_errors_expose_stable_input_categories() {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-inspect-errors-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("test directory");

    let unsupported = root.join("unsupported.bin");
    fs::write(&unsupported, b"not an audio container").expect("unsupported input");
    let result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args(["inspect", unsupported.to_str().expect("input path")])
        .output()
        .expect("run unsupported inspect");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).starts_with("openjoc[unsupported-input]:"));

    let truncated = root.join("truncated.ec3");
    fs::write(&truncated, [0x0b, 0x77, 0x00]).expect("truncated raw input");
    let result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args(["inspect", truncated.to_str().expect("input path")])
        .output()
        .expect("run truncated inspect");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).starts_with("openjoc[malformed-input]:"));

    fs::remove_dir_all(&root).expect("remove test directory");
}

#[test]
fn inspect_distinguishes_normative_failure_from_vendor_compatibility() {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-inspect-vendor-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("test directory");
    let input = root.join("vendor-profile.ec3");
    let oamd = vendor_reserved_trim_oamd();
    fs::write(
        &input,
        joc_frame(&joc_emdf_for_profile(&oamd, &[0x5a], true), 2),
    )
    .expect("write input");

    let result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args(["inspect", input.to_str().expect("input path")])
        .output()
        .expect("run openjoc");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let output = String::from_utf8(result.stdout).expect("UTF-8 output");
    assert!(output.contains("ETSI Strict            FAIL"));
    assert!(output.contains("payload 11 codecdatae: observed 0, expected 1"));
    assert!(output.contains("Deployed Compatibility PASS"));
    assert!(output.contains("payload 14 codecdatae: observed 0, expected 1"));
    assert!(output.contains("OAMD trim element: opaque unresolved"));
    assert!(!output.contains("not_attempted_without_trim_config_count"));

    fs::remove_dir_all(&root).expect("remove test directory");
}

#[test]
fn inspect_command_reports_non_emdf_frame_end_data_without_rejecting_it() {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-inspect-non-emdf-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("test directory");
    let input = root.join("non-emdf.ec3");
    fs::write(&input, joc_frame(&[0, 0, 0, 0], 2)).expect("write input");

    let result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args(["inspect", input.to_str().expect("input path")])
        .output()
        .expect("run openjoc");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let output = String::from_utf8(result.stdout).expect("UTF-8 output");
    assert!(output.contains("frame-end auxdatae: 1 present, 0 absent"));
    assert!(output.contains("frame-end EMDF: 0 parsed, 1 non-EMDF, 0 malformed"));

    fs::remove_dir_all(&root).expect("remove test directory");
}

fn push(bits: &mut Vec<bool>, value: u64, width: u8) {
    for shift in (0..width).rev() {
        bits.push(value & (1_u64 << shift) != 0);
    }
}

fn pack(mut bits: Vec<bool>) -> Vec<u8> {
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    let mut bytes = vec![0; bits.len() / 8];
    for (index, bit) in bits.into_iter().enumerate() {
        if bit {
            bytes[index / 8] |= 0x80 >> (index % 8);
        }
    }
    bytes
}

#[test]
fn decode_command_aligns_ec3_metadata_with_supplied_downmix_pcm() {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!("openjoc-decode-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&root).expect("test directory");
    let input = root.join("profile.ec3");
    let downmix = root.join("downmix.wav");
    let output = root.join("output");
    let oamd = inactive_oamd();
    let joc = absent_joc();
    fs::write(&input, joc_frame(&joc_emdf(&oamd, &joc), 1)).expect("write input");
    fs::write(
        &downmix,
        encode_f64_channels(48_000, &vec![vec![1.0; 1536]; 5]).expect("downmix WAV"),
    )
    .expect("write downmix");

    let result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args([
            "decode",
            input.to_str().expect("input path"),
            "--downmix",
            downmix.to_str().expect("downmix path"),
            "-o",
            output.to_str().expect("output path"),
        ])
        .output()
        .expect("run openjoc");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout, [] as [u8; 0]);
    assert!(output.join("scene.json").is_file());
    assert!(output.join("metadata/timeline.json").is_file());
    assert!(output.join("debug/frame_000/joc.txt").is_file());
    let stem = decode(
        &fs::read(output.join("diagnostics/reconstruction_rows/row_000.wav"))
            .expect("reconstruction row"),
    )
    .expect("decode reconstruction row");
    assert_eq!(stem.sample_rate, 48_000);
    assert_eq!(stem.channels, vec![vec![0.0; 1536]]);

    fs::remove_dir_all(&root).expect("remove test directory");
}

#[test]
fn decode_respects_explicit_profiles_and_auto_selects_existing_vendor_compat() {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-vendor-decode-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("test directory");
    let input = root.join("vendor-profile.ec3");
    let downmix = root.join("downmix.wav");
    let strict_output = root.join("strict-output");
    let auto_output = root.join("auto-output");
    let compat_output = root.join("compat-output");
    let oamd = vendor_reserved_trim_oamd();
    let joc = absent_joc();
    fs::write(
        &input,
        joc_frame(&joc_emdf_for_profile(&oamd, &joc, true), 1),
    )
    .expect("write input");
    fs::write(
        &downmix,
        encode_f64_channels(48_000, &vec![vec![1.0; 1536]; 5]).expect("downmix WAV"),
    )
    .expect("write downmix");

    let strict = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args([
            "decode",
            input.to_str().expect("input path"),
            "--downmix",
            downmix.to_str().expect("downmix path"),
            "--validation-profile",
            "etsi-strict",
            "--trim-config-count",
            "1",
            "-o",
            strict_output.to_str().expect("output path"),
        ])
        .output()
        .expect("run strict decode");
    assert!(!strict.status.success());
    let strict_stderr = String::from_utf8_lossy(&strict.stderr);
    assert!(strict_stderr.starts_with("openjoc[profile-rejection]:"));
    assert!(strict_stderr.contains("ETSI_STRICT validation failed"));
    assert!(strict_stderr.contains("requested profile was not relaxed"));
    assert!(strict_stderr.contains("partial/opaque scope"));

    let automatic = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args([
            "decode",
            input.to_str().expect("input path"),
            "--downmix",
            downmix.to_str().expect("downmix path"),
            "-o",
            auto_output.to_str().expect("output path"),
        ])
        .output()
        .expect("run automatic decode");
    assert!(
        automatic.status.success(),
        "{}",
        String::from_utf8_lossy(&automatic.stderr)
    );
    let auto_selection: serde_json::Value = serde_json::from_slice(
        &fs::read(auto_output.join("debug/frame_000/profile_validation.json"))
            .expect("automatic profile report"),
    )
    .expect("automatic profile JSON");
    assert_eq!(
        auto_selection["profile_selection"]["requested_profile"],
        "AUTO"
    );
    assert_eq!(
        auto_selection["profile_selection"]["selected_profile"],
        "OBSERVED_VENDOR_COMPAT"
    );
    assert_eq!(
        auto_selection["profile_selection"]["strict_status"],
        "failed"
    );

    let compatible = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args([
            "decode",
            input.to_str().expect("input path"),
            "--downmix",
            downmix.to_str().expect("downmix path"),
            "--validation-profile",
            "observed-vendor-compat",
            "--trim-config-count",
            "1",
            "-o",
            compat_output.to_str().expect("output path"),
        ])
        .output()
        .expect("run compatible decode");
    assert!(
        compatible.status.success(),
        "{}",
        String::from_utf8_lossy(&compatible.stderr)
    );
    let validation_path = compat_output.join("debug/frame_000/profile_validation.json");
    let validation: serde_json::Value =
        serde_json::from_slice(&fs::read(&validation_path).expect("validation report"))
            .expect("validation JSON");
    assert_eq!(validation["profile"], "OBSERVED_VENDOR_COMPAT");
    assert_eq!(validation["result"], "accepted_with_deviation");
    assert_eq!(
        validation["deviations"]
            .as_array()
            .expect("deviation array")
            .len(),
        7
    );
    let partial_status: serde_json::Value = serde_json::from_slice(
        &fs::read(compat_output.join("debug/frame_000/oamd_partial_status.json"))
            .expect("opaque status report"),
    )
    .expect("opaque status JSON");
    assert_eq!(partial_status["trim_metadata_status"], "opaque_unresolved");
    let opaque = partial_status["opaque_elements"]
        .as_array()
        .expect("opaque element array")
        .first()
        .expect("opaque element");
    assert_eq!(opaque["raw_warp"], 3);
    assert_eq!(opaque["raw_bits_available"], true);
    assert_eq!(opaque["preservation_status"], "opaque_lossless_bounded");
    assert_eq!(opaque["interpretation_status"], "unresolved");
    assert_eq!(opaque["continuation_bit_length"], 5);
    assert!(compat_output.join("debug/frame_000/emdf.txt").is_file());
    assert!(compat_output.join("scene.json").is_file());

    fs::remove_dir_all(&root).expect("remove test directory");
}

#[test]
fn decode_command_internal_base_reaches_object_scene_from_raw_eac3() {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-internal-decode-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("test directory");
    let input = root.join("profile.ec3");
    let output = root.join("output");
    let oamd = inactive_oamd();
    let joc = absent_joc();
    let emdf = joc_emdf(&oamd, &joc);
    let stream = five_channel_audio_frame(&emdf);
    fs::write(&input, stream).expect("write E-AC-3");

    let result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args([
            "decode",
            input.to_str().expect("input path"),
            "--internal-base",
            "-o",
            output.to_str().expect("output path"),
        ])
        .output()
        .expect("run openjoc");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout, [] as [u8; 0]);
    assert!(output.join("scene.json").is_file());
    assert!(output.join("metadata/timeline.json").is_file());
    assert!(output.join("debug/frame_000/reconstruction.txt").is_file());
    let stem = decode(
        &fs::read(output.join("diagnostics/reconstruction_rows/row_000.wav"))
            .expect("reconstruction row"),
    )
    .expect("decode reconstructed row");
    assert_eq!(stem.sample_rate, 48_000);
    assert_eq!(stem.channels, vec![vec![0.0; 1536]]);

    fs::remove_dir_all(&root).expect("remove test directory");
}

#[test]
fn streaming_decode_reports_raw_delivery_and_no_scene_capture() {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-streaming-contract-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("test directory");
    let input = root.join("profile.ec3");
    let output = root.join("output");
    let legacy_output = root.join("legacy-output");
    let emdf = joc_emdf(&inactive_oamd(), &absent_joc());
    fs::write(&input, five_channel_audio_frame(&emdf)).expect("write E-AC-3");

    let result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args([
            "decode",
            input.to_str().expect("input path"),
            "--internal-base",
            "--streaming",
            "--reference-f64",
            "-o",
            output.to_str().expect("output path"),
        ])
        .output()
        .expect("run streaming decode");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let summary: serde_json::Value = serde_json::from_slice(
        &fs::read(output.join("debug/streaming_summary.json")).expect("streaming summary"),
    )
    .expect("streaming JSON");
    assert_eq!(summary["input_kind"], "raw E-AC-3");
    assert_eq!(summary["input_delivery"], "direct sequential raw E-AC-3");
    assert_eq!(summary["semantic_binding_state"], "unresolved");
    assert_eq!(summary["authored_object_pcm_admissible"], false);
    assert!(
        summary["retention"]
            .as_str()
            .expect("retention text")
            .contains("no ObjectScene")
    );
    assert!(!output.join("scene.json").exists());
    assert!(
        output
            .join("diagnostics/reconstruction_rows/row_000.wav")
            .is_file()
    );
    assert!(output.join("diagnostics/components.json").is_file());
    let components: serde_json::Value = serde_json::from_slice(
        &fs::read(output.join("diagnostics/components.json")).expect("component manifest"),
    )
    .expect("component JSON");
    assert_eq!(components["semantic_binding"], "unresolved");
    assert_eq!(
        components["reconstruction_basis"][0]["component_role"],
        "reconstruction_basis"
    );
    assert!(
        components["reconstruction_basis"][0]["pcm_artifact"]
            .as_str()
            .expect("row artifact")
            .contains("reconstruction_rows/row_000.wav")
    );
    let retention: serde_json::Value = serde_json::from_slice(
        &fs::read(output.join("diagnostics/retention.json")).expect("retention report"),
    )
    .expect("retention JSON");
    assert_eq!(retention["max_buffered_output_chunks"], 1);

    let inventory: serde_json::Value = serde_json::from_slice(
        &fs::read(output.join("debug/internal_base_inventory.json"))
            .expect("internal base inventory"),
    )
    .expect("inventory JSON");
    assert_eq!(
        inventory["joc_input"]["channel_order"],
        serde_json::json!(["L", "R", "C", "Ls", "Rs"])
    );

    let legacy = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args([
            "decode",
            input.to_str().expect("input path"),
            "--internal-base",
            "--reference-f64",
            "-o",
            legacy_output.to_str().expect("legacy output path"),
        ])
        .output()
        .expect("run legacy decode");
    assert!(
        legacy.status.success(),
        "{}",
        String::from_utf8_lossy(&legacy.stderr)
    );
    for relative in [
        "diagnostics/reconstruction_rows/row_000.wav",
        "debug/internal_base_full.wav",
        "debug/internal_base_joc_input.wav",
    ] {
        assert_eq!(
            fs::read(output.join(relative)).expect("streaming output"),
            fs::read(legacy_output.join(relative)).expect("legacy output"),
            "streaming and legacy output differ for {relative}"
        );
    }

    fs::remove_dir_all(&root).expect("remove test directory");
}

#[test]
fn streaming_decode_removes_partial_output_after_input_failure() {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-streaming-transaction-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("test directory");
    let input = root.join("broken.ec3");
    let output = root.join("output");
    fs::write(&input, b"not-an-eac3-stream").expect("write broken input");

    let result = Command::new(env!("CARGO_BIN_EXE_openjoc"))
        .args([
            "decode",
            input.to_str().expect("input path"),
            "--internal-base",
            "--streaming",
            "-o",
            output.to_str().expect("output path"),
        ])
        .output()
        .expect("run streaming decode");
    assert!(!result.status.success());
    assert!(!output.exists());
    let partials = fs::read_dir(&root)
        .expect("list staging parent")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .contains(".output.partial-")
        })
        .count();
    assert_eq!(partials, 0, "failed decode left a partial output directory");
    fs::remove_dir_all(&root).expect("remove test directory");
}

#[test]
fn canonical_file_format_flags_preserve_legacy_render_bytes() {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "openjoc-file-format-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&root).unwrap();
    let input = root.join("input.ec3");
    fs::write(&input, synthetic_joc_compressed_input()).unwrap();
    for extension in ["wav", "caf"] {
        for profiled in [false, true] {
            let render = |label: &str, flags: &[&str]| {
                let output = root.join(format!("{label}-{profiled}.{extension}"));
                let mut command = Command::new(env!("CARGO_BIN_EXE_openjoc"));
                command
                    .arg("render-joc")
                    .arg(&input)
                    .args(["--layout", "7.1.4", "--no-progress"])
                    .args(flags)
                    .arg("--output")
                    .arg(&output);
                if profiled {
                    command
                        .arg("--performance-report")
                        .arg(root.join(format!("{label}-{extension}.json")));
                }
                let result = command.output().unwrap();
                assert!(
                    result.status.success(),
                    "{}",
                    String::from_utf8_lossy(&result.stderr)
                );
                fs::read(output).unwrap()
            };
            assert_eq!(
                render("default", &[]),
                render("f32", &["--output-format", "f32"])
            );
            assert_eq!(
                render("legacy", &["--reference-f64"]),
                render("f64", &["--output-format", "f64"])
            );
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn direct_binaural_profile_and_normalize_preserve_session_pcm_and_tail() {
    let root = std::env::temp_dir().join(format!("openjoc-binaural-level-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let input = root.join("input.ec3");
    fs::write(&input, synthetic_joc_compressed_input()).unwrap();
    let render = |name: &str, profile: bool, normalize: bool| {
        let output = root.join(format!("{name}.wav"));
        let report = root.join(format!("{name}.json"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_openjoc"));
        command
            .env_remove("OPENJOC_POINT_PANNING")
            .arg("render-joc")
            .arg(&input)
            .args([
                "--binaural",
                "--output-format",
                "f64",
                "--no-progress",
                "--overwrite",
                "-o",
            ])
            .arg(&output);
        if profile {
            command.arg("--performance-report").arg(&report);
        }
        if normalize {
            command.args(["--normalize-peak", "-10"]);
        }
        let result = command.output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let bytes = fs::read(output).unwrap();
        if profile {
            let timing: serde_json::Value =
                serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
            assert_eq!(timing["processed_access_units"], 8);
            assert_eq!(timing["rendered_frames"], 8);
            assert_eq!(
                timing["output_frames"],
                decode(&bytes).unwrap().channels[0].len()
            );
            assert_eq!(timing["output_bytes"], bytes.len());
            for stage in [
                "bridge_control_assembly",
                "spatial_bridge_render",
                "binaural_render",
            ] {
                assert!(timing["stage_timings_ms"][stage].as_f64().unwrap() > 0.0);
            }
        }
        bytes
    };
    let plain = render("plain", false, false);
    assert!(
        plain == render("report", true, false),
        "profiling changed PCM"
    );
    let normal = render("normal", false, true);
    assert!(
        normal == render("both", true, true),
        "profiling changed normalized PCM"
    );
    let plain = decode(&plain).unwrap();
    let normal = decode(&normal).unwrap();
    let peak = plain
        .channels
        .iter()
        .flatten()
        .copied()
        .map(f64::abs)
        .fold(0.0, f64::max);
    assert!(peak > 0.0);
    let gain = 10.0_f64.powf(-10.0 / 20.0) / peak;
    assert_eq!(plain.channels.len(), 2);
    assert_eq!(normal.channels.len(), 2);
    for (original, normalized) in plain.channels.iter().zip(&normal.channels) {
        assert_eq!(original.len(), normalized.len());
        for (&before, &after) in original.iter().zip(normalized) {
            assert_eq!(after.to_bits(), (before * gain).to_bits());
        }
    }
    fs::remove_dir_all(root).unwrap();
}
