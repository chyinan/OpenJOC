use openjoc_oamd::{
    OamdDecoderConfig, OamdElement, OamdError, OamdParseProfile, Position3 as OamdPosition3,
    ReferenceScreen,
};
use openjoc_scene::{
    JocFrameInput, PayloadDecodeError, PayloadDecoder, PayloadDecoderConfig, Position, Position3,
    SemanticBindingState,
};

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

fn absent_joc_payload(sequence_count: u16) -> Vec<u8> {
    let mut bits = Vec::new();
    push(&mut bits, 0, 3); // five-channel downmix
    push(&mut bits, 0, 6); // one object
    push(&mut bits, 0, 3); // no extension
    push(&mut bits, 0, 3 + 5); // clip fields
    push(&mut bits, u64::from(sequence_count), 10);
    push(&mut bits, 0, 1); // object side information absent
    pack(bits)
}

fn inactive_oamd_payload() -> Vec<u8> {
    inactive_oamd_payload_with_lfe(false)
}

fn inactive_oamd_payload_with_lfe(lfe_present: bool) -> Vec<u8> {
    let mut bits = Vec::new();
    push(&mut bits, 0, 2); // syntax version
    push(&mut bits, u64::from(lfe_present), 5); // one dynamic object plus optional LFE
    push(&mut bits, 1, 1); // dynamic-only
    push(&mut bits, u64::from(lfe_present), 1);
    push(&mut bits, 0, 1); // no alternate data
    push(&mut bits, 1, 4); // one element
    push(&mut bits, 1, 4); // object element ID
    push(&mut bits, 2, 4); // three-byte body minus one
    push(&mut bits, 0, 1); // variable-size continuation false
    push(&mut bits, 0, 1); // discard unknown false
    push(&mut bits, 0, 2); // sample offset zero
    push(&mut bits, 0, 3); // one metadata block
    push(&mut bits, 0, 6); // block start zero
    push(&mut bits, 0, 2); // no ramp
    push(&mut bits, 1, 1); // reserved data absent
    for _ in 0..=usize::from(lfe_present) {
        push(&mut bits, 1, 1); // object inactive
        push(&mut bits, 0, 1); // no additional data
    }
    push(&mut bits, 0, if lfe_present { 5 } else { 7 }); // pad the three-byte body
    pack(bits)
}

fn opaque_trim_oamd_payload() -> Vec<u8> {
    let mut bits = Vec::new();
    push(&mut bits, 0, 2); // syntax version
    push(&mut bits, 0, 5); // one object
    push(&mut bits, 1, 1); // dynamic-only
    push(&mut bits, 0, 1); // no LFE
    push(&mut bits, 0, 1); // no alternate data
    push(&mut bits, 2, 4); // two elements
    push(&mut bits, 1, 4); // object element ID
    push(&mut bits, 2, 4); // three-byte body minus one
    push(&mut bits, 0, 1); // variable-size continuation false
    push(&mut bits, 0, 1); // discard unknown false
    push(&mut bits, 0, 2); // sample offset zero
    push(&mut bits, 0, 3); // one metadata block
    push(&mut bits, 0, 6); // block start zero
    push(&mut bits, 0, 2); // no ramp
    push(&mut bits, 1, 1); // reserved data absent
    push(&mut bits, 1, 1); // object inactive
    push(&mut bits, 0, 1); // no additional data
    push(&mut bits, 0, 7); // object body padding
    push(&mut bits, 2, 4); // trim element ID
    push(&mut bits, 0, 4); // one-byte body minus one
    push(&mut bits, 0, 1); // variable-size continuation false
    push(&mut bits, 0b0110_0000, 8); // discard, raw warp 3, remaining opaque bits
    pack(bits)
}

#[test]
fn decodes_raw_payloads_and_downmix_into_an_object_scene() {
    let joc = absent_joc_payload(0);
    let oamd = inactive_oamd_payload();
    let downmix = vec![vec![1.0; 64]; 5];
    let mut decoder = PayloadDecoder::new(PayloadDecoderConfig {
        reference_screen: Some(ReferenceScreen {
            bottom_left: OamdPosition3 {
                x: 0.1,
                y: 0.0,
                z: -0.5,
            },
            width: 0.8,
            height: 1.0,
        }),
        oamd: OamdDecoderConfig::default(),
    });

    let frame_output = decoder
        .decode_frame(JocFrameInput {
            sample_rate: 48_000,
            downmix_pcm: &downmix,
            base_lfe_pcm: None,
            joc_payload: &joc,
            oamd_payload: &oamd,
            frame_index: 0,
        })
        .expect("valid payload frame");
    assert_eq!(frame_output.joc.header.object_count, 1);
    assert!(
        frame_output.decoded.reconstruction_basis.rows[0]
            .iter()
            .all(|sample| *sample == 0.0)
    );

    let scene = decoder.finish().expect("complete scene");
    assert_eq!(scene.duration_samples, 64);
    assert_eq!(
        scene.reconstruction_basis.as_ref().unwrap().rows[0],
        vec![0.0; 64]
    );
    assert!(!scene.metadata_timeline[0].active);
    assert_eq!(
        scene.metadata_timeline[0].position,
        Position::Room(Position3 {
            x: 0.5,
            y: 0.5,
            z: 0.0,
        })
    );
}

#[test]
fn consumes_a_decoded_frame_through_a_borrowed_sink() {
    let joc = absent_joc_payload(0);
    let oamd = inactive_oamd_payload();
    let downmix = vec![vec![1.0; 64]; 5];
    let mut decoder = PayloadDecoder::new(PayloadDecoderConfig {
        reference_screen: None,
        oamd: OamdDecoderConfig::default(),
    });
    let mut observed = Vec::new();

    decoder
        .decode_frame_with(
            JocFrameInput {
                sample_rate: 48_000,
                downmix_pcm: &downmix,
                base_lfe_pcm: None,
                joc_payload: &joc,
                oamd_payload: &oamd,
                frame_index: 0,
            },
            |frame| {
                observed.push((
                    frame.joc.header.object_count,
                    frame.decoded.reconstruction_basis.rows.len(),
                ));
                Ok::<(), PayloadDecodeError>(())
            },
        )
        .expect("valid payload frame");

    assert_eq!(observed, vec![(1, 1)]);
    assert_eq!(
        decoder.finish().expect("complete scene").duration_samples,
        64
    );
}

#[test]
fn streaming_sink_error_propagates_without_silent_continuation() {
    let joc = absent_joc_payload(0);
    let oamd = inactive_oamd_payload();
    let downmix = vec![vec![1.0; 64]; 5];
    let mut decoder = PayloadDecoder::streaming(PayloadDecoderConfig {
        reference_screen: None,
        oamd: OamdDecoderConfig::default(),
    });
    let result = decoder.decode_frame_with(
        JocFrameInput {
            sample_rate: 48_000,
            downmix_pcm: &downmix,
            base_lfe_pcm: None,
            joc_payload: &joc,
            oamd_payload: &oamd,
            frame_index: 0,
        },
        |_frame| Err::<(), PayloadDecodeError>(PayloadDecodeError::EmptyStream),
    );
    assert!(matches!(result, Err(PayloadDecodeError::EmptyStream)));
    assert_eq!(
        decoder.finish_streaming().expect("committed frame").frames,
        1
    );
}

#[test]
fn streaming_decoder_retains_only_bounded_frame_state() {
    let oamd = inactive_oamd_payload();
    let downmix = vec![vec![1.0; 64]; 5];
    let config = PayloadDecoderConfig {
        reference_screen: None,
        oamd: OamdDecoderConfig::default(),
    };
    let mut decoder = PayloadDecoder::streaming(config);
    let mut observed = Vec::new();
    for frame_index in 0..128_u16 {
        let joc = absent_joc_payload(frame_index);
        decoder
            .decode_frame_with(
                JocFrameInput {
                    sample_rate: 48_000,
                    downmix_pcm: &downmix,
                    base_lfe_pcm: None,
                    joc_payload: &joc,
                    oamd_payload: &oamd,
                    frame_index: u64::from(frame_index),
                },
                |frame| {
                    observed.push((
                        frame.decoded.reconstruction_basis.rows.len(),
                        frame.decoded.reconstruction_basis.rows[0].len(),
                    ));
                    Ok::<(), PayloadDecodeError>(())
                },
            )
            .expect("streaming frame is valid");
    }
    let summary = decoder
        .finish_streaming()
        .expect("streaming summary is valid");
    assert_eq!(summary.frames, 128);
    assert_eq!(summary.duration_samples, 128 * 64);
    assert_eq!(summary.object_count, 1);
    assert_eq!(summary.max_reconstruction_rows, 1);
    assert_eq!(summary.max_frame_samples, 64);
    assert_eq!(summary.metadata_events, 128);
    assert_eq!(summary.trim_events, 0);
    assert_eq!(observed.len(), 128);
}

#[test]
fn streaming_and_capture_frame_outputs_are_identical() {
    let oamd = inactive_oamd_payload();
    let downmix = vec![vec![1.0; 64]; 5];
    let config = PayloadDecoderConfig {
        reference_screen: None,
        oamd: OamdDecoderConfig::default(),
    };
    let mut capture = PayloadDecoder::new(config);
    let mut streaming = PayloadDecoder::streaming(config);
    let mut capture_rows = Vec::new();
    let mut streaming_rows = Vec::new();
    for frame_index in 0..3_u64 {
        let joc = absent_joc_payload(u16::try_from(frame_index).expect("small index"));
        capture
            .decode_frame_with(
                JocFrameInput {
                    sample_rate: 48_000,
                    downmix_pcm: &downmix,
                    base_lfe_pcm: None,
                    joc_payload: &joc,
                    oamd_payload: &oamd,
                    frame_index,
                },
                |frame| {
                    capture_rows.push(frame.decoded.reconstruction_basis.rows.clone());
                    Ok::<(), PayloadDecodeError>(())
                },
            )
            .expect("capture frame is valid");
        streaming
            .decode_frame_with(
                JocFrameInput {
                    sample_rate: 48_000,
                    downmix_pcm: &downmix,
                    base_lfe_pcm: None,
                    joc_payload: &joc,
                    oamd_payload: &oamd,
                    frame_index,
                },
                |frame| {
                    streaming_rows.push(frame.decoded.reconstruction_basis.rows.clone());
                    Ok::<(), PayloadDecodeError>(())
                },
            )
            .expect("streaming frame is valid");
    }
    assert_eq!(capture_rows, streaming_rows);
    assert_eq!(
        capture.finish().expect("capture finish").duration_samples,
        192
    );
    assert_eq!(
        streaming
            .finish_streaming()
            .expect("streaming finish")
            .duration_samples,
        192
    );
}

#[test]
fn streaming_binding_recovers_at_joc_discontinuities_while_capture_is_cumulative() {
    let oamd = inactive_oamd_payload_with_lfe(true);
    let downmix = vec![vec![0.0; 64]; 5];
    let lfe = [0.0; 64];
    let config = PayloadDecoderConfig {
        reference_screen: None,
        oamd: OamdDecoderConfig::default(),
    };
    let mut streaming = PayloadDecoder::streaming(config);
    let mut capture = PayloadDecoder::new(config);
    let frames = [
        // Sequence, LFE present, expected JOC reset, expected streaming binding.
        (0, false, false, false),
        (1, true, false, false),
        (0, true, true, true),
        (1, true, false, true),
        (8, false, true, false),
        (9, true, false, false),
        (14, true, true, true),
    ];
    for (index, (sequence, has_lfe, reset, bound)) in frames.into_iter().enumerate() {
        let joc = absent_joc_payload(sequence);
        let input = JocFrameInput {
            sample_rate: 48_000,
            downmix_pcm: &downmix,
            base_lfe_pcm: has_lfe.then_some(&lfe),
            joc_payload: &joc,
            oamd_payload: &oamd,
            frame_index: index as u64,
        };
        let frame = streaming.decode_frame(input).unwrap();
        assert_eq!(frame.decoded.state_reset, reset, "frame {index}");
        assert_eq!(
            frame.admitted_decoded_joc_binding().is_some(),
            bound,
            "frame {index}"
        );

        // Capture has continuous PCM. Its first frame uses the compatibility
        // syntax profile, which supplies no independently verified binding.
        let profile = if index == 0 {
            OamdParseProfile::ObservedVendorCompat
        } else {
            OamdParseProfile::EtsiStrict
        };
        capture
            .decode_frame_with_profile(
                JocFrameInput {
                    base_lfe_pcm: Some(&lfe),
                    ..input
                },
                profile,
                |frame| {
                    assert!(frame.admitted_decoded_joc_binding().is_none());
                    Ok::<(), PayloadDecodeError>(())
                },
            )
            .unwrap();
    }
    assert_eq!(
        streaming.finish_streaming().unwrap().frames,
        frames.len() as u64
    );
    assert_eq!(
        capture.finish().unwrap().semantic_binding,
        SemanticBindingState::Unresolved
    );
}

#[test]
fn rejected_payload_frame_does_not_advance_decoder_or_scene_state() {
    let joc_zero = absent_joc_payload(0);
    let joc_one = absent_joc_payload(1);
    let oamd = inactive_oamd_payload();
    let downmix = vec![vec![1.0; 64]; 5];
    let config = PayloadDecoderConfig {
        reference_screen: Some(ReferenceScreen {
            bottom_left: OamdPosition3 {
                x: 0.1,
                y: 0.0,
                z: -0.5,
            },
            width: 0.8,
            height: 1.0,
        }),
        oamd: OamdDecoderConfig::default(),
    };
    let mut decoder = PayloadDecoder::new(config);
    decoder
        .decode_frame(JocFrameInput {
            sample_rate: 48_000,
            downmix_pcm: &downmix,
            base_lfe_pcm: None,
            joc_payload: &joc_zero,
            oamd_payload: &oamd,
            frame_index: 0,
        })
        .expect("first frame");

    assert!(
        decoder
            .decode_frame(JocFrameInput {
                sample_rate: 48_000,
                downmix_pcm: &downmix,
                base_lfe_pcm: None,
                joc_payload: &joc_one,
                oamd_payload: &[0],
                frame_index: 1,
            })
            .is_err()
    );
    decoder
        .decode_frame(JocFrameInput {
            sample_rate: 48_000,
            downmix_pcm: &downmix,
            base_lfe_pcm: None,
            joc_payload: &joc_one,
            oamd_payload: &oamd,
            frame_index: 1,
        })
        .expect("retry same frame");

    let scene = decoder.finish().expect("two committed frames");
    assert_eq!(scene.duration_samples, 128);
    assert_eq!(scene.metadata_timeline[1].start_sample, 64);
}

#[test]
fn explicit_vendor_profile_retains_opaque_trim_and_keeps_joc_chain_separate() {
    let joc = absent_joc_payload(0);
    let oamd = opaque_trim_oamd_payload();
    let downmix = vec![vec![1.0; 64]; 5];
    let config = PayloadDecoderConfig {
        reference_screen: None,
        oamd: OamdDecoderConfig {
            trim_configuration_count: Some(std::num::NonZeroU8::new(1).expect("nonzero")),
        },
    };
    let mut strict = PayloadDecoder::new(config);
    assert!(matches!(
        strict
            .decode_frame(JocFrameInput {
                sample_rate: 48_000,
                downmix_pcm: &downmix,
                base_lfe_pcm: None,
                joc_payload: &joc,
                oamd_payload: &oamd,
                frame_index: 0,
            })
            .expect_err("strict raw warp 3 rejection"),
        PayloadDecodeError::Oamd(OamdError::ReservedWarpMode { code: 3 })
    ));

    let mut vendor =
        PayloadDecoder::with_oamd_profile(config, OamdParseProfile::ObservedVendorCompat);
    let frame = vendor
        .decode_frame(JocFrameInput {
            sample_rate: 48_000,
            downmix_pcm: &downmix,
            base_lfe_pcm: None,
            joc_payload: &joc,
            oamd_payload: &oamd,
            frame_index: 0,
        })
        .expect("vendor opaque trim retention");
    assert!(matches!(
        frame.oamd.elements[1].element,
        OamdElement::OpaqueObservedKnownElement(_)
    ));
    assert_eq!(frame.joc.header.object_count, 1);
    assert!(vendor.finish().is_ok());
}

// Original, bit-written 16-slot bed: 15 full-band essences and one independent LFE.
fn standard_bed_splice(sequence: u16, live: bool) -> (Vec<u8>, Vec<u8>) {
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
    } // one band, smooth full coarse
    for i in 0..75 {
        if live && i == 0 {
            push(&mut j, 3, 2);
        } else {
            push(&mut j, 0, 1);
        } // generic table symbols 1 / 0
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
    push(&mut o, 1, 1); // discard flag, offset and reserved-data-absent
    for _ in 0..16 {
        push(&mut o, 2, 5);
    } // active, unity, default priority, no extension
    push(&mut o, 0, 1); // element boundary
    (pack(j), pack(o))
}

#[test]
fn streaming_splice_admits_only_an_explicit_null_bed_without_claiming_a_binding() {
    let (null, bed) = standard_bed_splice(0, false);
    let (live, _) = standard_bed_splice(0, true);
    let (not_a_splice, _) = standard_bed_splice(2, false);
    let c = PayloadDecoderConfig {
        reference_screen: None,
        oamd: OamdDecoderConfig::default(),
    };
    let mut decoder =
        PayloadDecoder::streaming_with_oamd_profile(c, OamdParseProfile::ObservedVendorCompat);
    let active_downmix = vec![vec![0.25; 1536]; 5];
    let silent_downmix = vec![vec![0.0; 1536]; 5];
    let lfe = vec![0.375; 1536];
    let frame = |idx, j, o, pcm| JocFrameInput {
        sample_rate: 48_000,
        frame_index: idx,
        joc_payload: j,
        oamd_payload: o,
        downmix_pcm: pcm,
        base_lfe_pcm: Some(&lfe),
    };
    let old_j = absent_joc_payload(1);
    let old_o = inactive_oamd_payload();
    decoder
        .decode_frame(frame(0, &old_j, &old_o, &active_downmix))
        .unwrap();
    // Zero output from zero input is not a proof of a zero matrix.
    let err = decoder
        .decode_frame(frame(1, &live, &bed, &silent_downmix))
        .unwrap_err();
    assert!(
        matches!(err, PayloadDecodeError::ProgrammeLayout(_)),
        "{err}"
    );
    assert!(matches!(
        decoder.decode_frame(frame(1, &not_a_splice, &bed, &active_downmix)),
        Err(PayloadDecodeError::ProgrammeLayout(_))
    ));
    for i in 1..=2 {
        let f = decoder
            .decode_frame(frame(i, &null, &bed, &active_downmix))
            .unwrap();
        assert!(f.is_null_spliced_standard_bed() && f.admitted_decoded_joc_binding().is_none());
        let mut residue = f.clone();
        residue.decoded.reconstruction_basis.rows[0][0] = f64::MIN_POSITIVE;
        assert!(!residue.is_null_spliced_standard_bed());
        let mut residue = f.clone();
        residue.decoded.quadrature_basis.rows[0][0] = f64::MIN_POSITIVE;
        assert!(!residue.is_null_spliced_standard_bed());
        let mut no_reset = f.clone();
        no_reset.decoded.state_reset = false;
        assert!(!no_reset.is_null_spliced_standard_bed());
        assert_eq!(f.sample_range.start_sample, i * 1536);
        assert!(
            f.decoded
                .reconstruction_basis
                .rows
                .iter()
                .flatten()
                .all(|x| *x == 0.0)
        );
    }
    let resume_j = absent_joc_payload(0);
    decoder
        .decode_frame(frame(3, &resume_j, &old_o, &active_downmix))
        .unwrap();
    let summary = decoder.finish_streaming().unwrap();
    assert_eq!(summary.frames, 4);
    assert_eq!(summary.duration_samples, 6144);
    let mut captured = PayloadDecoder::with_oamd_profile(c, OamdParseProfile::ObservedVendorCompat);
    assert!(matches!(
        captured.decode_frame(frame(0, &null, &bed, &active_downmix)),
        Err(PayloadDecodeError::ProgrammeLayout(_))
    ));
}

#[test]
fn explicit_splice_tail_preserves_the_outgoing_clip_gain() {
    // One valid full-coarse matrix with a nonzero first coefficient. These
    // are actual parsed JOC payloads; the PCM is a numerical codec input,
    // not a rendered speaker signal. Inactive OAMD here exercises raw row
    // reconstruction without making any semantic object-audio claim.
    let joc = |sequence: u16, clip_x: u8, present: bool| {
        let mut bits = Vec::new();
        for (value, width) in [
            (0, 3),
            (0, 6),
            (0, 3),
            (u64::from(clip_x), 3),
            (0, 5),
            (u64::from(sequence), 10),
            (u64::from(present), 1),
        ] {
            push(&mut bits, value, width);
        }
        if present {
            push(&mut bits, 0, 7); // one-band full coarse smooth matrix
            push(&mut bits, 3, 2); // Huffman symbol 1
            for _ in 1..5 {
                push(&mut bits, 0, 1); // Huffman symbol 0
            }
        }
        pack(bits)
    };
    let config = PayloadDecoderConfig {
        reference_screen: None,
        oamd: OamdDecoderConfig::default(),
    };
    let oamd = inactive_oamd_payload();
    let mut input = vec![vec![0.0; 1536]; 5];
    input[0][1535] = 0.125;
    let silence = vec![vec![0.0; 1536]; 5];
    for (old_gain, new_gain) in [(3, 5), (5, 3), (4, 3)] {
        let first = joc(0, old_gain, true);
        let continued = joc(1, old_gain, false);
        let spliced = joc(0, new_gain, true);
        let frame = |idx, payload, pcm| JocFrameInput {
            sample_rate: 48_000,
            frame_index: idx,
            downmix_pcm: pcm,
            base_lfe_pcm: None,
            joc_payload: payload,
            oamd_payload: &oamd,
        };
        let mut reference = PayloadDecoder::streaming(config);
        reference.decode_frame(frame(0, &first, &input)).unwrap();
        let reference = reference
            .decode_frame(frame(1, &continued, &silence))
            .unwrap();
        let expected = &reference.decoded.reconstruction_basis.rows[0];
        let mut eof = PayloadDecoder::streaming(config);
        eof.decode_frame(frame(0, &first, &input)).unwrap();
        let (summary, eof_tail) = eof.finish_streaming_with_reconstruction_tail().unwrap();
        assert_eq!(summary.duration_samples, 1536);
        let mut joined = PayloadDecoder::streaming(config);
        joined.decode_frame(frame(0, &first, &input)).unwrap();
        let next = joined.decode_frame(frame(1, &spliced, &input)).unwrap();
        assert!(next.decoded.state_reset);
        assert_eq!(next.sample_range.start_sample, 1536);
        let tail = joined
            .take_splice_reconstruction_tail()
            .expect("old epoch tail");
        assert!(joined.take_splice_reconstruction_tail().is_none());
        assert_eq!(tail, eof_tail);
        assert!(tail.rows[0].iter().any(|sample| *sample != 0.0));
        assert!(
            tail.rows[0]
                .iter()
                .zip(expected)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }
}
