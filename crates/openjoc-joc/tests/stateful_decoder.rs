// pattern: Functional Core

use num_complex::Complex64;
use openjoc_joc::{
    DecodedJocFrame, HuffmanCodeword, JocDataPoint, JocDecodeError, JocDecoderState, JocFrame,
    JocHeader, JocObjectFrame, JocPayloadData, QuantMode, ReconstructionStageTiming, Slope,
    all_huffman_tables, joc_clip_gain,
};
use openjoc_qmf::ReferenceQmf64F64;

fn push_bits(bits: &mut Vec<bool>, value: u64, width: u8) {
    for shift in (0..width).rev() {
        bits.push(value & (1_u64 << shift) != 0);
    }
}

fn pack_bits(mut bits: Vec<bool>) -> Vec<u8> {
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    let mut bytes = vec![0_u8; bits.len() / 8];
    for (index, bit) in bits.into_iter().enumerate() {
        if bit {
            bytes[index / 8] |= 0x80 >> (index % 8);
        }
    }
    bytes
}

fn codeword_for(nodes: &[[i16; 2]], wanted: u16) -> Vec<bool> {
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

fn synthetic_payload(
    downmix_index: u8,
    channel_count: u8,
    sparse: bool,
    sequence_count: u16,
    object_present: bool,
    clip_gain_bits: (u8, u8),
) -> Vec<u8> {
    assert!(sequence_count <= 1023);
    let tables = all_huffman_tables();
    let mut bits = Vec::new();
    push_bits(&mut bits, u64::from(downmix_index), 3);
    push_bits(&mut bits, 0, 6); // one object
    push_bits(&mut bits, 0, 3); // no extension
    push_bits(&mut bits, u64::from(clip_gain_bits.0), 3); // clip gain X
    push_bits(&mut bits, u64::from(clip_gain_bits.1), 5); // clip gain Y
    push_bits(&mut bits, u64::from(sequence_count), 10);
    push_bits(&mut bits, u64::from(object_present), 1);
    if !object_present {
        return pack_bits(bits);
    }
    push_bits(&mut bits, if sparse { 3 } else { 0 }, 3); // seven or one band
    push_bits(&mut bits, u64::from(sparse), 1);
    push_bits(&mut bits, 0, 1); // coarse 96-step quantizer
    push_bits(&mut bits, 0, 1); // smooth interpolation
    push_bits(&mut bits, 0, 1); // one data point

    if sparse {
        push_bits(&mut bits, 0, 3); // initial channel
        let index_table = tables[4 + usize::from(channel_count == 7)];
        for band in 1..7_u8 {
            let delta = u16::from(band < channel_count);
            bits.extend(codeword_for(index_table.nodes, delta));
        }
        for _ in 0..7 {
            bits.extend(codeword_for(tables[2].nodes, 1));
        }
    } else {
        for channel in 0..channel_count {
            bits.extend(codeword_for(tables[0].nodes, 49 + u16::from(channel)));
        }
    }
    pack_bits(bits)
}

fn synthetic_inputs(channel_count: u8) -> Vec<Vec<[Complex64; 64]>> {
    (0..usize::from(channel_count))
        .map(|channel| {
            vec![
                [Complex64::new(channel as f64 + 1.0, 0.25); 64],
                [Complex64::new(channel as f64 + 2.0, -0.5); 64],
            ]
        })
        .collect()
}

fn single_timeslot_inputs(channel_count: u8) -> Vec<Vec<[Complex64; 64]>> {
    (0..usize::from(channel_count))
        .map(|channel| vec![[Complex64::new(channel as f64 + 1.0, 0.25); 64]])
        .collect()
}

fn full_object(symbol: u16) -> JocObjectFrame {
    JocObjectFrame {
        present: true,
        band_index: Some(0),
        band_count: Some(1),
        sparse: Some(false),
        quant_mode: Some(QuantMode::Coarse96),
        slope: Some(Slope::Smooth),
        data_points: vec![JocDataPoint {
            offset_timeslot: None,
            payload: JocPayloadData::Full {
                matrix_symbols: (0..5)
                    .map(|_| {
                        vec![HuffmanCodeword {
                            bits: vec![],
                            symbol,
                        }]
                    })
                    .collect(),
            },
        }],
    }
}

fn absent_object() -> JocObjectFrame {
    JocObjectFrame {
        present: false,
        band_index: None,
        band_count: None,
        sparse: None,
        quant_mode: None,
        slope: None,
        data_points: vec![],
    }
}

fn frame(sequence_count: u16, object: JocObjectFrame) -> JocFrame {
    JocFrame {
        header: JocHeader {
            downmix_index: 0,
            channel_count: 5,
            object_count_bits: 0,
            object_count: 1,
            extension_index: 0,
        },
        // x = 4, y = 0 is unity under the adopted clip-gain formula.
        clip_gain_x_bits: 4,
        clip_gain_y_bits: 0,
        sequence_count,
        objects: vec![object],
    }
}

fn multi_frame(sequence_count: u16, objects: Vec<JocObjectFrame>) -> JocFrame {
    let object_count = u8::try_from(objects.len()).expect("test object count");
    JocFrame {
        header: JocHeader {
            downmix_index: 0,
            channel_count: 5,
            object_count_bits: object_count - 1,
            object_count,
            extension_index: 0,
        },
        clip_gain_x_bits: 4,
        clip_gain_y_bits: 0,
        sequence_count,
        objects,
    }
}

fn inputs() -> Vec<Vec<[Complex64; 64]>> {
    (1..=5)
        .map(|value| vec![[Complex64::new(f64::from(value), 0.0); 64]])
        .collect()
}

fn timed_object(slope: Slope, anchors: &[(u16, Option<u8>)]) -> JocObjectFrame {
    let mut object = full_object(0);
    object.slope = Some(slope);
    object.data_points = anchors
        .iter()
        .map(|&(symbol, offset)| {
            let mut point = full_object(symbol).data_points.remove(0);
            point.offset_timeslot = offset;
            point
        })
        .collect();
    object
}

fn matrix_slot_bits(frame: &DecodedJocFrame, time: usize) -> u32 {
    (frame.stages[0]
        .as_ref()
        .expect("matrix stages")
        .interpolated[time][0][0] as f32)
        .to_bits()
}

#[test]
fn single_precision_steep_uses_parsed_thresholds_and_tracks_valid_zero_history() {
    let mut state = JocDecoderState::with_single_precision_matrix_timing();
    let input = vec![vec![[Complex64::ZERO; 64]; 24]; 5];
    state
        .decode_frame(&frame(1, absent_object()), &input)
        .expect("initial absent row");
    let steep = timed_object(Slope::Steep, &[(5, Some(4)), (9, Some(8))]);
    let cold = state
        .decode_frame(&frame(2, steep.clone()), &input)
        .expect("cold steep row");
    assert_eq!(
        [0, 3, 6, 7].map(|t| matrix_slot_bits(&cold, t)),
        [0x3f80_2000, 0x3f80_2000, 0x3f80_2000, 0x3fe6_a000]
    );

    state
        .decode_frame(&frame(3, full_object(0)), &input)
        .expect("valid zero bank");
    state
        .decode_frame(&frame(4, absent_object()), &input)
        .expect("absent row retains zero bank");
    let steady = state
        .decode_frame(&frame(5, steep.clone()), &input)
        .expect("steady steep row");
    assert_eq!(
        [2, 3, 6, 7].map(|t| matrix_slot_bits(&steady, t)),
        [0, 0x3f80_2000, 0x3f80_2000, 0x3fe6_a000]
    );

    let spliced = state
        .decode_frame(&frame(9, steep.clone()), &input)
        .expect("sequence splice");
    assert!(spliced.state_reset);
    assert_eq!(matrix_slot_bits(&spliced, 0), 0x3f80_2000);
    state.reset();
    let restarted = state
        .decode_frame(&frame(1, steep), &input)
        .expect("explicit reset");
    assert_eq!(matrix_slot_bits(&restarted, 0), 0x3f80_2000);
}

#[test]
fn single_precision_smooth_rounds_both_products_and_starts_second_segment_after_midpoint() {
    let mut state = JocDecoderState::with_single_precision_matrix_timing();
    let input = vec![vec![[Complex64::ZERO; 64]; 24]; 5];
    let cold = state
        .decode_frame(&frame(1, full_object(5)), &input)
        .expect("cold smooth row");
    assert_eq!(
        [0, 23].map(|t| matrix_slot_bits(&cold, t)),
        [0x3f80_2000; 2]
    );
    let single = state
        .decode_frame(&frame(2, full_object(9)), &input)
        .expect("steady smooth row");
    assert_eq!(
        [6, 7, 23].map(|t| matrix_slot_bits(&single, t)),
        [0x3f9e_0556, 0x3fa2_4aaa, 0x3fe6_a000]
    );

    let dual = timed_object(Slope::Smooth, &[(3, None), (17, None)]);
    let two = state
        .decode_frame(&frame(3, dual), &input)
        .expect("dual smooth row");
    assert_eq!(
        [0, 11, 12, 13, 23].map(|t| matrix_slot_bits(&two, t)),
        [
            0x3fd9_d000,
            0x3f19_c000,
            0x3f19_c000,
            0x3f55_8aab,
            0x404a_dd56
        ]
    );
    let after_dual = state
        .decode_frame(&frame(4, full_object(17)), &input)
        .expect("second anchor carries");
    assert_eq!(matrix_slot_bits(&after_dual, 0), 0x4059_cfff);
}

#[test]
fn single_precision_timing_preserves_conformance_for_short_inputs() {
    let frame = frame(1, full_object(5));
    let input = synthetic_inputs(5);
    let scope = JocDecoderState::with_single_precision_matrix_timing()
        .decode_frame(&frame, &input)
        .expect("short opted-in frame");
    let standard = JocDecoderState::new()
        .decode_frame(&frame, &input)
        .expect("short conformance frame");
    assert_eq!(scope, standard);
}

#[test]
fn frame_pipeline_reuses_absent_state_and_resets_on_sequence_zero() {
    let mut state = JocDecoderState::new();
    let first = state
        .decode_frame(&frame(1, full_object(5)), &inputs())
        .expect("present frame");
    let coefficient = 5.0 * 820.0 / 4096.0;
    assert!((first.reconstruction_qmf[0][0][0].re - 15.0 * coefficient).abs() < 1.0e-12);
    assert!(!first.state_reset);
    assert_eq!(
        first.stages[0].as_ref().expect("stages").quantized[0][0][0],
        53
    );

    let reused = state
        .decode_frame(&frame(2, absent_object()), &inputs())
        .expect("absent frame reuses state");
    assert!(
        (reused.reconstruction_qmf[0][0][0].re - first.reconstruction_qmf[0][0][0].re).abs()
            < 1.0e-12
    );
    assert!(reused.stages[0].is_none());
    assert!(!reused.state_reset);

    let reset = state
        .decode_frame(&frame(0, absent_object()), &inputs())
        .expect("sequence zero resets state");
    assert!(reset.state_reset);
    assert!(
        reset.reconstruction_qmf[0][0]
            .iter()
            .all(|sample| *sample == Complex64::ZERO)
    );
}

#[test]
fn three_object_state_keeps_an_absent_middle_ordinal_through_decode_and_reset() {
    let mut state = JocDecoderState::new();
    let first = state
        .decode_frame(
            &multi_frame(1, vec![full_object(1), full_object(5), full_object(10)]),
            &inputs(),
        )
        .expect("three present objects");
    assert_eq!(first.stages.len(), 3);
    assert_eq!(
        first
            .stages
            .iter()
            .map(|stage| stage.as_ref().map(|stage| stage.quantized[0][0][0]))
            .collect::<Vec<_>>(),
        [Some(49), Some(53), Some(58)]
    );

    let next = state
        .decode_frame(
            &multi_frame(2, vec![full_object(2), absent_object(), full_object(11)]),
            &inputs(),
        )
        .expect("absent middle object reuses its own state");
    assert_eq!(
        next.stages.iter().map(Option::is_some).collect::<Vec<_>>(),
        [true, false, true]
    );
    assert_eq!(
        next.reconstruction_qmf[1], first.reconstruction_qmf[1],
        "the absent middle ordinal must retain matrix slot 1"
    );
    assert_ne!(next.reconstruction_qmf[0], first.reconstruction_qmf[0]);
    assert_ne!(next.reconstruction_qmf[2], first.reconstruction_qmf[2]);

    let reset = state
        .decode_frame(
            &multi_frame(0, vec![absent_object(), absent_object(), absent_object()]),
            &inputs(),
        )
        .expect("sequence reset");
    assert!(reset.state_reset);
    assert_eq!(reset.reconstruction_qmf.len(), 3);
    assert!(reset.reconstruction_qmf.iter().all(|row| {
        row.iter()
            .flatten()
            .all(|sample| *sample == Complex64::ZERO)
    }));
}

#[test]
fn discontinuous_sequence_resets_interpolation_origin() {
    let mut state = JocDecoderState::new();
    state
        .decode_frame(&frame(7, full_object(5)), &inputs())
        .expect("initial frame");
    let discontinuous = state
        .decode_frame(&frame(9, full_object(5)), &inputs())
        .expect("discontinuous frame");

    assert!(discontinuous.state_reset);
    let target = 5.0 * 820.0 / 4096.0;
    assert!(
        (discontinuous.stages[0]
            .as_ref()
            .expect("stages")
            .interpolated[0][0][0]
            - target)
            .abs()
            < 1.0e-12
    );
}

#[test]
fn clip_gain_scales_object_qmf_and_pcm_without_scaling_the_matrix() {
    let unity = frame(1, full_object(5));
    let mut attenuated = unity.clone();
    attenuated.clip_gain_x_bits = 0;
    attenuated.clip_gain_y_bits = 0;
    let gain = joc_clip_gain(0, 0);
    assert_eq!(gain, 0.0625);

    let mut unity_state = JocDecoderState::new();
    let unity_decoded = unity_state
        .decode_frame(&unity, &inputs())
        .expect("unity clip gain");
    let mut attenuated_state = JocDecoderState::new();
    let attenuated_decoded = attenuated_state
        .decode_frame(&attenuated, &inputs())
        .expect("attenuating clip gain");

    let coefficient = 5.0 * 820.0 / 4096.0;
    assert!((unity_decoded.reconstruction_qmf[0][0][0].re - 15.0 * coefficient).abs() < 1.0e-12);
    assert!(
        (attenuated_decoded.reconstruction_qmf[0][0][0].re
            - unity_decoded.reconstruction_qmf[0][0][0].re * gain)
            .abs()
            < 1.0e-12
    );
    assert_eq!(
        unity_decoded.stages[0]
            .as_ref()
            .expect("stages")
            .interpolated,
        attenuated_decoded.stages[0]
            .as_ref()
            .expect("stages")
            .interpolated
    );
    for (attenuated_sample, unity_sample) in attenuated_decoded.reconstruction_basis.rows[0]
        .iter()
        .zip(&unity_decoded.reconstruction_basis.rows[0])
    {
        assert!((attenuated_sample - unity_sample * gain).abs() < 1.0e-12);
    }
}

#[test]
fn reconstruction_qmf_is_synthesized_to_basis_rows_with_continuous_state() {
    let mut state = JocDecoderState::new();
    let first = state
        .decode_frame(&frame(1, full_object(5)), &inputs())
        .expect("first frame");
    let second = state
        .decode_frame(&frame(2, absent_object()), &inputs())
        .expect("continuous frame");

    let mut reference = ReferenceQmf64F64::new();
    let expected_first = reference.synthesize(&first.reconstruction_qmf[0][0]);
    let expected_second = reference.synthesize(&second.reconstruction_qmf[0][0]);
    assert_eq!(
        first.reconstruction_basis.rows,
        vec![expected_first.to_vec()]
    );
    assert_eq!(
        second.reconstruction_basis.rows,
        vec![expected_second.to_vec()]
    );

    let reset = state
        .decode_frame(&frame(0, absent_object()), &inputs())
        .expect("reset frame");
    assert_eq!(reset.reconstruction_basis.rows, vec![vec![0.0; 64]]);
}

#[test]
fn synthesis_history_survives_rejected_late_row_retry_wrap_and_reset() {
    use openjoc_joc::ReconstructionBasis;

    let pcm: Vec<Vec<f64>> = (0_u32..5)
        .map(|channel| {
            (0_u32..1536)
                .map(|sample| f64::from((channel * 13 + sample * 17) % 131) / 65536.0 - 0.001)
                .collect()
        })
        .collect();
    let assert_basis_bits = |left: &ReconstructionBasis, right: &ReconstructionBasis| {
        assert_eq!(left.rows.len(), right.rows.len());
        for (left, right) in left.rows.iter().zip(&right.rows) {
            assert_eq!(left.len(), right.len());
            assert!(
                left.iter()
                    .zip(right)
                    .all(|(a, b)| a.to_bits() == b.to_bits())
            );
        }
    };
    for index in [0, 3] {
        let make_frame = |sequence, objects| {
            let mut value = multi_frame(sequence, objects);
            value.header.downmix_index = index;
            value
        };
        let mut state = JocDecoderState::new();
        for sequence in [1023, 1] {
            let decoded = state
                .decode_pcm_frame(
                    &make_frame(
                        sequence,
                        vec![full_object(5), full_object(7), full_object(9)],
                    ),
                    &pcm,
                )
                .unwrap();
            assert!(!decoded.state_reset);
        }
        let mut expected = state.clone();
        let mut invalid = make_frame(2, vec![full_object(7), full_object(8), full_object(9)]);
        invalid.objects[2].slope = None;
        assert!(matches!(
            state.decode_pcm_frame(&invalid, &pcm),
            Err(JocDecodeError::MissingObjectField {
                object: 2,
                field: "slope"
            })
        ));
        // A rejected later row must not have consumed any committed history.
        let previous_tail = state.clone().flush_reconstruction();
        let expected_tail = expected.clone().flush_reconstruction();
        assert_basis_bits(&previous_tail, &expected_tail);
        assert!(previous_tail.rows.iter().flatten().any(|x| *x != 0.0));

        let valid = make_frame(2, vec![full_object(9), absent_object(), full_object(4)]);
        let actual = state.decode_pcm_frame(&valid, &pcm).unwrap();
        let baseline = expected.decode_pcm_frame(&valid, &pcm).unwrap();
        assert_eq!(actual, baseline);
        assert_basis_bits(&actual.reconstruction_basis, &baseline.reconstruction_basis);
        assert_basis_bits(&actual.quadrature_basis, &baseline.quadrature_basis);
        assert!(!actual.state_reset);

        // Independent clone/drain must not consume the original owner.
        let mut fork = state.clone();
        let tail = fork.flush_reconstruction();
        assert_basis_bits(&tail, &expected.clone().flush_reconstruction());
        assert_eq!(fork.flush_reconstruction(), ReconstructionBasis::default());
        let new_frame = make_frame(0, vec![full_object(5)]);
        let mut fresh = JocDecoderState::new();
        let reset = state.decode_pcm_frame(&new_frame, &pcm).unwrap();
        let fresh_pcm = fresh.decode_pcm_frame(&new_frame, &pcm).unwrap();
        assert!(reset.state_reset);
        assert_basis_bits(&reset.reconstruction_basis, &fresh_pcm.reconstruction_basis);
        assert_basis_bits(&reset.quadrature_basis, &fresh_pcm.quadrature_basis);
        assert_basis_bits(&state.flush_reconstruction(), &fresh.flush_reconstruction());
    }
}

#[test]
fn downmix_pcm_is_analyzed_before_object_reconstruction() {
    let joc_frame = frame(1, full_object(5));
    let downmix_pcm = (1..=5)
        .map(|channel| {
            (0..128)
                .map(|sample| f64::from(channel * 128 + sample) / 1024.0)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();

    let mut integrated = JocDecoderState::new();
    let actual = integrated
        .decode_pcm_frame(&joc_frame, &downmix_pcm)
        .expect("PCM frame");

    let mut analyzers = vec![ReferenceQmf64F64::new(); 5];
    let qmf = downmix_pcm
        .iter()
        .zip(&mut analyzers)
        .map(|(channel, analyzer)| {
            channel
                .chunks_exact(64)
                .map(|chunk| analyzer.analyze(chunk.try_into().expect("64 samples")))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let mut staged = JocDecoderState::new();
    let expected = staged.decode_frame(&joc_frame, &qmf).expect("QMF frame");

    assert_eq!(actual.reconstruction_qmf, expected.reconstruction_qmf);
    assert_eq!(actual.reconstruction_basis, expected.reconstruction_basis);
}

#[test]
fn downmix_pcm_rejects_partial_qmf_blocks_without_advancing_state() {
    let mut state = JocDecoderState::new();
    let invalid = vec![vec![0.0; 65]; 5];
    assert!(matches!(
        state.decode_pcm_frame(&frame(1, full_object(5)), &invalid),
        Err(JocDecodeError::InputSampleCountNotQmfAligned { samples: 65 })
    ));

    let valid = vec![vec![0.0; 64]; 5];
    let decoded = state
        .decode_pcm_frame(&frame(1, full_object(5)), &valid)
        .expect("state remains usable after rejected PCM");
    assert!(!decoded.state_reset);
}

#[test]
fn reconstruction_timing_is_opt_in_and_tracks_qmf_stages() {
    let mut state = JocDecoderState::new();
    state.enable_reconstruction_timing();
    state
        .decode_frame(&frame(1, full_object(5)), &inputs())
        .expect("timed frame");

    let timing = state.take_reconstruction_timing();
    assert!(timing.coefficient_decode > std::time::Duration::ZERO);
    assert!(timing.dequantization > std::time::Duration::ZERO);
    assert!(timing.interpolation > std::time::Duration::ZERO);
    assert!(timing.matrix_reconstruction > std::time::Duration::ZERO);
    assert!(timing.qmf_synthesis > std::time::Duration::ZERO);
    assert_eq!(
        state.take_reconstruction_timing(),
        ReconstructionStageTiming::default()
    );
}

#[test]
fn idx234_full_and_sparse_payloads_decode_the_declared_input_dimensions() {
    for (downmix_index, channel_count) in [(2, 7), (3, 5), (4, 7)] {
        for sparse in [false, true] {
            let payload = synthetic_payload(downmix_index, channel_count, sparse, 1, true, (0, 0));
            let inputs = synthetic_inputs(channel_count);
            let mut decoder_state = JocDecoderState::new();
            let (frame, decoded) = decoder_state
                .decode_payload(&payload, &inputs)
                .expect("synthetic idx2/idx3/idx4 payload");

            assert_eq!(frame.header.downmix_index, downmix_index);
            assert_eq!(frame.header.channel_count, channel_count);
            assert_eq!(decoded.reconstruction_basis.rows.len(), 1);
            assert!(
                decoded.reconstruction_basis.rows[0]
                    .iter()
                    .all(|sample| sample.is_finite())
            );
            let object_stages = decoded.stages[0].as_ref().expect("present object stages");
            assert_eq!(object_stages.quantized[0].len(), usize::from(channel_count));
            if sparse {
                assert_eq!(object_stages.quantized[0][0].len(), 7);
                assert!(
                    object_stages.quantized[0]
                        .iter()
                        .all(|bands| bands.iter().any(|value| *value != 48))
                );
            } else {
                assert!(
                    object_stages.quantized[0]
                        .iter()
                        .all(|bands| bands.len() == 1 && bands[0] != 50)
                );
            }

            for channel in 0..usize::from(channel_count) {
                let mut altered_inputs = inputs.clone();
                for sample in altered_inputs[channel]
                    .iter_mut()
                    .flat_map(|timeslot| timeslot.iter_mut())
                {
                    *sample = Complex64::ZERO;
                }
                let mut altered_state = JocDecoderState::new();
                let (_, altered) = altered_state
                    .decode_payload(&payload, &altered_inputs)
                    .expect("altered synthetic input");
                assert_ne!(
                    altered.reconstruction_qmf[0], decoded.reconstruction_qmf[0],
                    "idx {downmix_index} {channel_count}-channel input {channel} is causal"
                );
            }
        }
    }
}

#[test]
fn phase_shift_indices_do_not_rotate_pcm_again() {
    for (base_index, phase_index, channel_count) in [(0, 3, 5), (2, 4, 7)] {
        let inputs = synthetic_inputs(channel_count);
        let mut base_state = JocDecoderState::new();
        let (_, base) = base_state
            .decode_payload(
                &synthetic_payload(base_index, channel_count, false, 1, true, (0, 0)),
                &inputs,
            )
            .expect("base synthetic payload");
        let mut phase_state = JocDecoderState::new();
        let (_, phase) = phase_state
            .decode_payload(
                &synthetic_payload(phase_index, channel_count, false, 1, true, (0, 0)),
                &inputs,
            )
            .expect("phase-index synthetic payload");

        assert_eq!(
            base.reconstruction_qmf, phase.reconstruction_qmf,
            "idx {phase_index} is signaling-only at the JOC decoder stage"
        );
        assert_eq!(base.reconstruction_basis, phase.reconstruction_basis);
    }
}

#[test]
fn quadrature_pcm_preserves_history_until_a_splice_or_profile_change() {
    let downmix: Vec<_> = single_timeslot_inputs(5)
        .into_iter()
        .map(|slots| vec![slots[0]; 24])
        .collect();
    let mut state = JocDecoderState::new();
    let mut reference = ReferenceQmf64F64::new();
    for (sequence, profile) in [(1, 3), (2, 3), (0, 3), (1, 0), (2, 3)] {
        let (_, decoded) = state
            .decode_payload(
                &synthetic_payload(profile, 5, false, sequence, true, (0, 0)),
                &downmix,
            )
            .expect("valid access unit");
        if sequence == 0 || profile == 0 {
            reference = ReferenceQmf64F64::new();
        }
        if profile == 0 {
            assert_eq!(decoded.quadrature_basis.rows.len(), 0);
            continue;
        }
        let expected: Vec<_> = decoded.reconstruction_qmf[0]
            .iter()
            .flat_map(|slot| reference.synthesize(&openjoc_joc::quadrature_bands(slot)))
            .collect();
        assert!(
            decoded.quadrature_basis.rows[0] == expected,
            "quadrature PCM differs from continuous synthesis at sequence {sequence}"
        );
    }
}

#[test]
fn idx234_payload_state_reuses_absent_objects_resets_and_resets_on_topology_change() {
    for (downmix_index, channel_count) in [(2, 7), (3, 5), (4, 7)] {
        let inputs = single_timeslot_inputs(channel_count);
        let mut state = JocDecoderState::new();
        let (first_frame, first) = state
            .decode_payload(
                &synthetic_payload(downmix_index, channel_count, false, 1, true, (0, 0)),
                &inputs,
            )
            .expect("present idx2/idx3/idx4 payload");
        assert_eq!(first_frame.header.downmix_index, downmix_index);
        assert_eq!(first_frame.header.channel_count, channel_count);
        assert_eq!(first_frame.sequence_count, 1);
        assert!(first_frame.objects[0].present);

        let (reused_frame, reused) = state
            .decode_payload(
                &synthetic_payload(downmix_index, channel_count, false, 2, false, (0, 0)),
                &inputs,
            )
            .expect("absent idx2/idx3/idx4 payload");

        assert_eq!(reused_frame.sequence_count, 2);
        assert!(!reused_frame.objects[0].present);
        assert_eq!(reused.reconstruction_qmf, first.reconstruction_qmf);
        assert!(reused.stages[0].is_none());
        assert!(!reused.state_reset);

        let (reset_frame, reset) = state
            .decode_payload(
                &synthetic_payload(downmix_index, channel_count, false, 0, false, (0, 0)),
                &inputs,
            )
            .expect("sequence-zero idx2/idx3/idx4 payload");
        assert_eq!(reset_frame.sequence_count, 0);
        assert!(!reset_frame.objects[0].present);
        assert!(reset.state_reset);
        assert!(
            reset
                .reconstruction_qmf
                .iter()
                .flatten()
                .flatten()
                .all(|sample| *sample == Complex64::ZERO)
        );
        assert!(
            reset
                .reconstruction_basis
                .rows
                .iter()
                .flatten()
                .all(|sample| *sample == 0.0)
        );
    }

    let mut transition_state = JocDecoderState::new();
    transition_state
        .decode_payload(
            &synthetic_payload(3, 5, false, 1, true, (0, 0)),
            &single_timeslot_inputs(5),
        )
        .expect("5-channel idx3 transition source");
    let (_, transitioned) = transition_state
        .decode_payload(
            &synthetic_payload(2, 7, false, 2, true, (0, 0)),
            &single_timeslot_inputs(7),
        )
        .expect("7-channel idx2 transition target");
    assert!(transitioned.state_reset);
}

#[test]
fn eof_reconstruction_tail_preserves_the_last_committed_clip_gain() {
    use openjoc_joc::{
        FLAT7_QMF_LATENCY_SAMPLES, QMF_ROUNDTRIP_LATENCY_SAMPLES, parse_joc_payload,
    };

    // A valid inherited matrix on a zero-input continuation provides an
    // independent reference for the decoder-owned EOF tail. Exercise all
    // admitted JOC downmix indices, and both regular and Flat7 filterbanks.
    for (index, channel_count, single_precision) in [
        (0, 5, false),
        (1, 7, true),
        (2, 7, false),
        (3, 5, false),
        (3, 5, true),
        (4, 7, false),
    ] {
        let input: Vec<Vec<f64>> = (1..=channel_count)
            .map(|channel| {
                let mut pcm = vec![0.0; 1536];
                for sample in [0, 63, 575, 1024, 1510, 1535] {
                    pcm[sample] = f64::from(channel) * 0.001;
                }
                pcm
            })
            .collect();
        let silence = vec![vec![0.0; 1536]; usize::from(channel_count)];
        let decode = |decoder: &mut JocDecoderState, seq, present, gain, pcm: &[Vec<f64>]| {
            let payload = synthetic_payload(index, channel_count, false, seq, present, gain);
            let frame = parse_joc_payload(&payload).expect("valid payload");
            if index == 1 {
                decoder
                    .decode_flat7_pcm_frame(&frame, pcm)
                    .expect("Flat7 PCM")
            } else {
                decoder.decode_pcm_frame(&frame, pcm).expect("JOC PCM")
            }
        };
        let latency = if index == 1 {
            FLAT7_QMF_LATENCY_SAMPLES
        } else {
            QMF_ROUNDTRIP_LATENCY_SAMPLES
        };

        for gain in [(4, 0), (3, 0), (5, 0), (4, 7)] {
            let mut decoder = JocDecoderState::new();
            decoder.set_single_precision_matrix_timing(single_precision);
            decode(&mut decoder, 0, true, (4, 0), &input);
            decode(&mut decoder, 1, true, gain, &input);

            // Last (not first) frame's gain is authoritative. Flushing a
            // clone models the old state before an in-band splice.
            let mut eof = decoder.clone();
            let tail = eof.flush_reconstruction();
            assert_eq!(tail.rows.len(), 1);
            assert_eq!(tail.rows[0].len(), latency);
            assert_eq!(eof.flush_reconstruction().rows, [] as [Vec<f64>; 0]);

            let continuation = decode(&mut decoder.clone(), 2, false, gain, &silence);
            assert!(!continuation.state_reset);
            let expected = &continuation.reconstruction_basis.rows[0][..latency];
            assert!(expected.iter().any(|sample| *sample != 0.0));
            assert!(
                tail.rows[0]
                    .iter()
                    .zip(expected)
                    .all(|(a, b)| a.to_bits() == b.to_bits()),
                "idx {index}, precision {single_precision}, clip gain {gain:?}"
            );

            // New epoch at a different gain must use fresh state, while the
            // already obtained old tail remains attributable to old samples.
            let mut fresh = JocDecoderState::new();
            fresh.set_single_precision_matrix_timing(single_precision);
            let new_frame = decode(&mut fresh, 0, true, (4, 0), &input);
            let reset = decode(&mut decoder, 0, true, (4, 0), &input);
            assert!(reset.state_reset);
            assert_eq!(reset.reconstruction_basis, new_frame.reconstruction_basis);
            assert_eq!(decoder.flush_reconstruction(), fresh.flush_reconstruction());

            // Explicit reset clears the previous gain as well as filter state.
            decoder.reset();
            let mut fresh = JocDecoderState::new();
            fresh.set_single_precision_matrix_timing(single_precision);
            assert_eq!(
                decode(&mut decoder, 0, true, gain, &input).reconstruction_basis,
                decode(&mut fresh, 0, true, gain, &input).reconstruction_basis
            );
            assert_eq!(decoder.flush_reconstruction(), fresh.flush_reconstruction());
        }
    }
}

#[test]
fn held_nonzero_seven_carrier_rows_keep_diagnostics_and_rejected_input_state() {
    use openjoc_joc::{ReconstructionError, parse_joc_payload, reconstruct_basis_qmf};

    let input = synthetic_inputs(7);
    let mut state = JocDecoderState::new();
    let present = parse_joc_payload(&synthetic_payload(2, 7, false, 1, true, (4, 0)))
        .expect("present seven-carrier payload");
    let first = state
        .decode_frame(&present, &input)
        .expect("present matrix");
    let stages = first.stages[0]
        .as_ref()
        .expect("complete diagnostic stages");
    assert_eq!(stages.quantized.len(), 1);
    assert_eq!(stages.dequantized[0].len(), 7);
    assert_eq!(stages.interpolated.len(), input[0].len());
    let carried = stages.dequantized[0]
        .iter()
        .map(|channel| vec![[channel[0]; 64]; input[0].len()])
        .collect::<Vec<_>>();
    let expected = reconstruct_basis_qmf(&input, &[carried]).expect("held matrix reference");
    assert!(
        expected[0]
            .iter()
            .flatten()
            .any(|band| *band != Complex64::ZERO)
    );

    let absent = parse_joc_payload(&synthetic_payload(2, 7, false, 2, false, (4, 0)))
        .expect("absent continuation");
    let mut untouched = state.clone();
    assert!(matches!(
        state.decode_frame(&absent, &input[..6]),
        Err(JocDecodeError::InputChannelCount {
            expected: 7,
            actual: 6
        })
    ));
    let mut malformed = input.clone();
    malformed[0].pop();
    assert!(matches!(
        state.decode_frame(&absent, &malformed),
        Err(JocDecodeError::InputTimeslotMismatch)
    ));
    let mut invalid = absent.clone();
    invalid.header.channel_count = 0;
    assert!(matches!(
        state.decode_frame(&invalid, &[]),
        Err(JocDecodeError::Reconstruction(
            ReconstructionError::InvalidChannelCount { count: 0 }
        ))
    ));
    let decoded = state
        .decode_frame(&absent, &input)
        .expect("held continuation");
    let control = untouched
        .decode_frame(&absent, &input)
        .expect("unchanged continuation");
    assert_eq!(decoded, control);
    assert!(decoded.stages[0].is_none());
    for (actual, expected) in decoded.reconstruction_qmf[0]
        .iter()
        .flatten()
        .zip(expected[0].iter().flatten())
    {
        assert_eq!(actual.re.to_bits(), expected.re.to_bits());
        assert_eq!(actual.im.to_bits(), expected.im.to_bits());
    }
    assert_eq!(
        state.flush_reconstruction(),
        untouched.flush_reconstruction()
    );
}

#[test]
fn absent_rows_accept_empty_timeslots_but_present_rows_keep_validation() {
    use openjoc_joc::ReconstructionError;

    let mut state = JocDecoderState::new();
    let empty = vec![Vec::new(); 5];
    let decoded = state
        .decode_frame(&frame(1, absent_object()), &empty)
        .expect("empty held row");
    assert!(decoded.stages[0].is_none());
    assert_eq!(decoded.reconstruction_qmf[0].len(), 0);
    assert_eq!(decoded.reconstruction_basis.rows[0].len(), 0);
    assert!(matches!(
        state.decode_frame(&frame(2, full_object(5)), &empty),
        Err(JocDecodeError::Reconstruction(
            ReconstructionError::InvalidTimeslotCount { count: 0 }
        ))
    ));
}

#[test]
fn flat7_held_row_matches_the_same_explicit_steep_matrix_and_tail() {
    use openjoc_joc::parse_joc_payload;

    let pcm: Vec<Vec<f64>> = (0..7)
        .map(|channel| {
            (0..1536)
                .map(|sample| ((channel * 79 + sample * 13) % 101) as f64 / 501.0 - 0.1)
                .collect()
        })
        .collect();
    let mut present = parse_joc_payload(&synthetic_payload(1, 7, false, 1, true, (4, 0))).unwrap();
    present.objects[0].slope = Some(Slope::Steep);
    present.objects[0].data_points[0].offset_timeslot = Some(1);
    let mut held_state = JocDecoderState::with_single_precision_matrix_timing();
    let warm = held_state.decode_flat7_pcm_frame(&present, &pcm).unwrap();
    assert!(warm.stages[0].is_some());
    let mut explicit_state = held_state.clone();

    let absent = parse_joc_payload(&synthetic_payload(1, 7, false, 2, false, (4, 0))).unwrap();
    present.sequence_count = 2;
    let held = held_state.decode_flat7_pcm_frame(&absent, &pcm).unwrap();
    let explicit = explicit_state
        .decode_flat7_pcm_frame(&present, &pcm)
        .unwrap();
    assert!(held.stages[0].is_none());
    assert!(explicit.stages[0].is_some());
    assert!(
        held.reconstruction_basis.rows[0]
            .iter()
            .any(|sample| *sample != 0.0)
    );
    for (actual, expected) in held.reconstruction_qmf[0]
        .iter()
        .flatten()
        .zip(explicit.reconstruction_qmf[0].iter().flatten())
    {
        assert_eq!(actual.re.to_bits(), expected.re.to_bits());
        assert_eq!(actual.im.to_bits(), expected.im.to_bits());
    }
    for (actual, expected) in held.reconstruction_basis.rows[0]
        .iter()
        .zip(&explicit.reconstruction_basis.rows[0])
    {
        assert_eq!(actual.to_bits(), expected.to_bits());
    }
    assert_eq!(
        held_state.flush_reconstruction(),
        explicit_state.flush_reconstruction()
    );
}
