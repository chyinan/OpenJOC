use num_complex::Complex32;
use openjoc_qmf::SinglePrecisionQmf64;

// Each digest incorporates every f32 word in a complete slot, including zero
// signs. These came from the standalone Math.fround radix-4 arithmetic model.
fn digest(words: impl IntoIterator<Item = u32>) -> u64 {
    words.into_iter().fold(0xcbf2_9ce4_8422_2325, |hash, word| {
        (hash ^ u64::from(word)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[test]
fn analysis_matches_the_single_precision_model_across_slots() {
    let expected = [
        0x7099_c189_ec7c_ed25,
        0x0039_406e_0f62_12f0,
        0xe6fd_9eb0_7e25_ba82,
        0xd025_ac52_9516_5252,
        0x7284_69a4_007f_3a19,
        0xebc1_ea48_2990_1216,
        0xaa0d_9ae0_f34e_6012,
        0xdd51_766c_43ba_efbc,
        0x0a40_456e_c30d_b872,
        0xe483_63d6_afff_ea3d,
        0x574f_336b_87a0_494d,
        0xa828_8a21_2704_582e,
        0x1e32_cae5_4a33_404b,
        0xda0f_cade_9dc1_d811,
        0xbe27_39ad_1276_c96e,
        0xfa80_a1de_0ad1_646c,
        0xe61a_afe9_a000_5998,
        0x00c6_c4f1_c985_ed1d,
        0x4ed5_94ad_54cb_1ad9,
        0x9460_7ed5_a8fb_7f1d,
        0xfaee_4957_140e_be61,
        0x6514_eabd_eb72_2564,
        0x0fa9_564c_9f17_f4a5,
        0xda1d_81cc_8a51_431b,
    ];
    let mut qmf = SinglePrecisionQmf64::new();
    for (slot, expected) in expected.into_iter().enumerate() {
        let pcm = std::array::from_fn(|sample| {
            if slot == 0 || slot == 10 {
                0.0
            } else {
                (((slot * 97 + sample * 29) % 769) as f32 - 384.0) / 1024.0
            }
        });
        let output = qmf.analyze_slot(&pcm);
        let words = output
            .into_iter()
            .flat_map(|value| [value.re.to_bits(), value.im.to_bits()]);
        assert_eq!(digest(words), expected, "analysis slot {slot}");
    }
}

#[test]
fn synthesis_matches_the_single_precision_model_across_slots() {
    let expected = [
        0xb9b2_3f3a_46fd_0825,
        0x4cb9_c653_de0f_52c4,
        0x1600_cc51_a8b1_02fc,
        0xadbc_8377_7b0b_03bb,
        0xc2f0_1093_50c5_062b,
        0x4621_16fb_a5e2_ed92,
        0x56a5_da34_a776_ca90,
        0x6434_7ba6_109b_b2c2,
        0x4ec4_88b3_b47f_4122,
        0x7816_756b_a133_5a1e,
        0x8dc5_47e4_1bee_1633,
        0xfa7c_ed14_ae93_8659,
        0xd4e3_7cf3_56d2_0a24,
        0x30de_2b2b_9c76_2ec4,
        0xc44d_db3a_f6ce_6c90,
        0x24c2_12f5_9c4b_70dc,
        0x7df4_fca0_818c_f38e,
        0x2098_c0e3_1aa7_1838,
        0xeb80_2ca0_1b85_beee,
        0xc3b4_88b7_024a_6ee1,
        0x3f8a_c77c_c11e_3890,
        0x389d_e37f_40bb_614a,
        0x70f4_aced_0c20_c2b3,
        0x3c17_3743_3ac4_0014,
    ];
    let mut qmf = SinglePrecisionQmf64::default();
    for (slot, expected) in expected.into_iter().enumerate() {
        let component = |index: usize| {
            if slot == 0 || slot == 10 {
                0.0
            } else {
                (((slot * 43 + index * 19) % 509) as f32 - 254.0) / 1024.0
            }
        };
        let subbands = std::array::from_fn(|band| {
            Complex32::new(component(2 * band), component(2 * band + 1))
        });
        let output = qmf.synthesize_slot(&subbands);
        assert_eq!(
            digest(output.map(f32::to_bits)),
            expected,
            "synthesis slot {slot}"
        );
    }
}
