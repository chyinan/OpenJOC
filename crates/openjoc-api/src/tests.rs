use super::*;
use openjoc_render::{DynamicBinauralRenderer, DynamicBinauralSource};
use openjoc_scene::SpeakerGeometry;

const PHASE_OBJECT_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/admission/idx3.ec3");

fn decoded_object_fixture(bytes: &[u8]) -> (DecodedPayloadFrame, DecodedJocAccessUnitPcm) {
    let frames = index_syncframes(bytes).unwrap();
    let unit = group_access_units(&frames).unwrap()[0];
    let metadata = openjoc_eac3::extract_joc_access_unit(bytes, &frames, unit)
        .unwrap()
        .unwrap();
    let mut planes = JocAccessUnitPcmDecoder::new()
        .decode_pcm_planes_with_policy(
            bytes,
            &frames,
            unit,
            &dither_values(),
            InternalBasePolicy::CurrentDefault,
        )
        .unwrap();
    for plane in [&mut planes.joc_input_pcm, &mut planes.compatibility_pcm] {
        for channel in &mut plane.channels {
            channel.fill(0.0);
        }
        plane.lfe.as_mut().unwrap().fill(0.0);
        plane.dialnorm = DialnormState::default();
        plane.dialnorm_segments.clear();
        plane.downmix = DownmixMetadata::default();
    }
    let frame = PayloadDecoder::streaming(PayloadDecoderConfig {
        reference_screen: None,
        oamd: OamdDecoderConfig::default(),
    })
    .decode_frame(JocFrameInput {
        sample_rate: unit.sample_rate,
        downmix_pcm: &planes.joc_input_pcm.channels,
        base_lfe_pcm: planes.joc_input_pcm.lfe.as_deref(),
        joc_payload: &metadata.joc,
        oamd_payload: &metadata.oamd,
        frame_index: 0,
    })
    .unwrap();
    assert!(frame.admitted_decoded_joc_binding().is_some());
    (frame, planes)
}

fn stereo_speaker_fixture() -> SpeakerRenderer {
    let layout = SpeakerLayout::from_preset(SpeakerLayoutPreset::for_name("2.0").unwrap());
    SpeakerRenderer::new_with_linked_gain(layout, DownmixPolicy::Auto, None, false, true)
}

fn base_stereo_reference(source: &DecodedAccessUnitPcm) -> Vec<Vec<f64>> {
    let mut expected = vec![vec![0.0; usize::from(source.samples)]; 2];
    add_stereo_base_downmix(&mut expected, source, DownmixPolicy::Auto).unwrap();
    expected
}

fn render_object_stereo(
    frame: &DecodedPayloadFrame,
    planes: &DecodedJocAccessUnitPcm,
) -> Result<Vec<Vec<f64>>, OpenJocError> {
    let mut renderer = stereo_speaker_fixture();
    renderer.panning_policy = speaker::SpeakerPanning::Objects;
    render_object_fixture(&mut renderer, frame, planes)
}

fn render_object_fixture(
    renderer: &mut SpeakerRenderer,
    frame: &DecodedPayloadFrame,
    planes: &DecodedJocAccessUnitPcm,
) -> Result<Vec<Vec<f64>>, OpenJocError> {
    let mut blocks = renderer.render_frame_aligned(frame.clone(), planes, None)?;
    let tail = ReconstructionBasis {
        rows: vec![
            vec![0.0; renderer.qmf_latency_samples()];
            frame.decoded.reconstruction_basis.rows.len()
        ],
    };
    blocks.extend(renderer.finish_with_reconstruction_tail(&tail)?);
    assert_eq!(blocks.len(), 1);
    Ok(blocks.pop().unwrap().channels)
}

#[test]
fn null_bed_preserves_only_the_independent_lfe_without_claiming_objects() {
    // Original 16-slot V1.1.1 standard bed with all unity slot gains, and
    // an idx3, 15-row, one-band JOC frame of zero coefficients at a splice.
    let joc = [
        103, 8, 0, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    let oamd = [
        30, 25, 127, 194, 54, 0, 2, 33, 8, 66, 16, 132, 33, 8, 66, 16, 132,
    ];
    let (_, mut planes) = decoded_object_fixture(PHASE_OBJECT_FIXTURE);
    for plane in [&mut planes.joc_input_pcm, &mut planes.compatibility_pcm] {
        for ch in &mut plane.channels {
            ch.fill(0.75);
        }
        plane.lfe.as_mut().unwrap()[123] = 0.125;
    }
    let mut decoder = PayloadDecoder::streaming_with_oamd_profile(
        PayloadDecoderConfig {
            reference_screen: None,
            oamd: OamdDecoderConfig::default(),
        },
        OamdParseProfile::ObservedVendorCompat,
    );
    let frame = decoder
        .decode_frame(JocFrameInput {
            sample_rate: 48_000,
            frame_index: 0,
            downmix_pcm: &planes.joc_input_pcm.channels,
            base_lfe_pcm: planes.compatibility_pcm.lfe.as_deref(),
            joc_payload: &joc,
            oamd_payload: &oamd,
        })
        .unwrap();
    assert!(frame.is_null_spliced_standard_bed());
    let layout = SpeakerLayout::from_preset(SpeakerLayoutPreset::for_name("7.1.4").unwrap());
    let index = layout
        .spatial()
        .channels()
        .iter()
        .position(|c| c.lfe)
        .unwrap();
    let mut speaker =
        SpeakerRenderer::new_with_linked_gain(layout, DownmixPolicy::Auto, None, false, true);
    let channels = render_object_fixture(&mut speaker, &frame, &planes).unwrap();
    for (n, ch) in channels.iter().enumerate() {
        if n == index {
            assert_eq!(ch, planes.joc_input_pcm.lfe.as_ref().unwrap());
        } else {
            assert!(ch.iter().all(|x| *x == 0.0));
        }
    }
    assert!(!speaker.render_decoded_objects);
}

fn activate_object(frame: &mut DecodedPayloadFrame, row: usize, x: f64, y: f64, z: f64) {
    let OamdElement::Objects(element) = &mut frame.oamd.elements[0].element else {
        panic!("expected object updates");
    };
    let update = &mut element.objects[row + 1][0];
    update.active = true;
    update.basic.gain = openjoc_oamd::Gain::Decibels(0);
    update.render.position = openjoc_oamd::Position3 { x, y, z };
}

#[test]
fn decoded_objects_follow_position_and_keep_their_image_when_reordered() {
    let (frame, planes) = decoded_object_fixture(PHASE_OBJECT_FIXTURE);
    let image = |row: usize, x: f64| {
        let mut frame = frame.clone();
        activate_object(&mut frame, row, x, 0.0, 0.0);
        let sample = 512;
        frame.decoded.reconstruction_basis.rows[row]
            [sample + openjoc_joc::QMF_ROUNDTRIP_LATENCY_SAMPLES] = 0.25;
        let channels = render_object_stereo(&frame, &planes).unwrap();
        [channels[0][sample], channels[1][sample]]
    };
    let left = image(0, 0.0);
    let right = image(0, 1.0);
    let center = image(0, 0.5);
    assert!(left[0] > 0.0 && left[0] > left[1], "{left:?}");
    assert!((left[0] - right[1]).abs() < 1e-6, "{left:?}, {right:?}");
    assert!((left[1] - right[0]).abs() < 1e-6, "{left:?}, {right:?}");
    // The room coordinate is quantized to Q15 before projection.
    let expected_center = 0.25 * std::f64::consts::FRAC_1_SQRT_2;
    for sample in center {
        assert!((sample - expected_center).abs() < 1e-5, "{center:?}");
    }
    assert_eq!(left, image(12, 0.0));
}

#[test]
fn default_speakers_route_positioned_rows_to_wide_and_height_channels() {
    let (frame, mut planes) = decoded_object_fixture(PHASE_OBJECT_FIXTURE);
    let preset = SpeakerLayoutPreset::for_name("9.1.6").unwrap();
    let labels = preset.labels.clone();
    let mut renderer = SpeakerRenderer::new_with_linked_gain(
        SpeakerLayout::from_preset(preset),
        DownmixPolicy::Auto,
        None,
        false,
        true,
    );
    let sample = 512;
    planes.joc_input_pcm.channels[0][sample] = 0.5;
    planes.joc_input_pcm.lfe.as_mut().unwrap()[sample] = -0.125;
    for (label, x, y, z) in [("Lw", 0.0, 0.16, 0.0), ("Rtf", 0.76, 0.24, 1.0)] {
        renderer.reset();
        let mut frame = frame.clone();
        activate_object(&mut frame, 0, x, y, z);
        frame.decoded.reconstruction_basis.rows[0]
            [sample + openjoc_joc::QMF_ROUNDTRIP_LATENCY_SAMPLES] = 0.25;
        let channels = render_object_fixture(&mut renderer, &frame, &planes).unwrap();
        for (actual, channel) in labels.iter().zip(&channels) {
            let amplitude = channel[sample];
            match *actual {
                "LFE" => assert_eq!(amplitude, -0.125),
                name if name == label => assert!(amplitude > 0.24, "{name}: {amplitude}"),
                name => assert!(
                    amplitude.abs() < 0.015,
                    "{label} leaked into {name}: {amplitude}"
                ),
            }
        }
    }
    renderer.reset();
    let channels = render_object_fixture(&mut renderer, &frame, &planes).unwrap();
    for (label, channel) in labels.iter().zip(channels) {
        let expected = match *label {
            "FL" => 0.5,
            "LFE" => -0.125,
            _ => 0.0,
        };
        assert_eq!(channel[sample], expected, "base-only {label}");
    }
}

// Fully populated carrier-local point updates, independent of semantic binding.
fn unbound_point_fixture(bytes: &[u8]) -> (DecodedPayloadFrame, DecodedJocAccessUnitPcm) {
    let (mut frame, planes) = decoded_object_fixture(bytes);
    frame.decoded_joc_binding = None;
    let OamdElement::Objects(element) = &mut frame.oamd.elements[0].element else {
        panic!("expected point updates");
    };
    element.timing.blocks[0].ramp_duration = 1536;
    for updates in &mut element.objects {
        updates[0].active = true;
        updates[0].basic.gain = openjoc_oamd::Gain::Decibels(0);
    }
    assert!(flat7_speaker::point_event(&frame, None).is_some());
    (frame, planes)
}

// Model an assembled LFE absent from I0 at the decoded-plane boundary.
fn dependent_lfe_fixture(bytes: &[u8]) -> (DecodedPayloadFrame, DecodedJocAccessUnitPcm) {
    let (frame, mut planes) = unbound_point_fixture(bytes);
    planes.compatibility_pcm.lfe = None;
    planes.compatibility_pcm.lfe_location = None;
    (frame, planes)
}

#[test]
fn dependent_lfe_uses_decoded_channels_once_without_unbound_rows_or_object_ramps() {
    for (bytes, has_height) in [
        (
            &include_bytes!("../tests/fixtures/admission/idx2.ec3")[..],
            true,
        ),
        (PHASE_OBJECT_FIXTURE, false),
        (
            &include_bytes!("../tests/fixtures/admission/idx4.ec3")[..],
            true,
        ),
    ] {
        let (mut frame, mut planes) = dependent_lfe_fixture(bytes);
        let base = &mut planes.joc_input_pcm;
        let latency = openjoc_joc::QMF_ROUNDTRIP_LATENCY_SAMPLES;
        let samples = usize::from(base.samples);
        // Model the actual decoded D0 front-height planes at this boundary,
        // independently of which channels the stock admission fixture carries.
        for location in [
            ChannelLocation::TopFrontLeft,
            ChannelLocation::TopFrontRight,
        ] {
            match (
                has_height,
                base.channel_locations.iter().position(|&c| c == location),
            ) {
                (true, None) => {
                    base.channel_locations.push(location);
                    base.channels.push(vec![0.0; samples]);
                }
                (false, Some(index)) => {
                    base.channel_locations.remove(index);
                    base.channels.remove(index);
                }
                _ => {}
            }
        }
        let mut expected = vec![vec![0.0; samples]; 12];
        for (index, (&location, channel)) in base
            .channel_locations
            .iter()
            .zip(&mut base.channels)
            .enumerate()
        {
            let output = match location {
                ChannelLocation::Left => 0,
                ChannelLocation::Right => 1,
                ChannelLocation::Centre => 2,
                ChannelLocation::LeftBack => 4,
                ChannelLocation::RightBack => 5,
                ChannelLocation::LeftSurround => 6,
                ChannelLocation::RightSurround => 7,
                ChannelLocation::TopFrontLeft => 8,
                ChannelLocation::TopFrontRight => 9,
                other => panic!("unexpected decoded channel in fixture: {other:?}"),
            };
            channel[0] = 0.25;
            channel[192 + index] = -0.125;
            expected[output].clone_from(channel);
        }
        base.lfe.as_mut().unwrap()[96] = 0.125;
        base.downmix.lfe_mix_level_code = Some(10);
        expected[3][96] = 0.125;
        frame.decoded.reconstruction_basis.rows[0][192 + latency] = 0.375;
        let stereo = base_stereo_reference(base);
        // The source timing may be within the AU even when the object
        // bridge's 32-sample grid would put it at the start of the next AU.
        for (start, ramp) in [
            (0, 1536),
            (0, 512),
            (1520, 1536),
            (1528, 1536),
            (1535, 1536),
        ] {
            let OamdElement::Objects(element) = &mut frame.oamd.elements[0].element else {
                unreachable!();
            };
            element.timing.sample_offset = start % 32;
            element.timing.blocks[0].start_sample = start;
            element.timing.blocks[0].ramp_duration = ramp;
            assert_eq!(
                flat7_speaker::point_event(&frame, None).is_some(),
                ramp == 1536
            );
            let layout = SpeakerLayout::preset("7.1.4").unwrap();
            let mut renderer = SpeakerRenderer::new_with_linked_gain(
                layout,
                DownmixPolicy::Auto,
                None,
                false,
                true,
            );
            let channels = render_object_fixture(&mut renderer, &frame, &planes).unwrap();
            assert_eq!(channels, expected);
            assert!(!renderer.render_decoded_objects);
            assert!(renderer.flat7_point.is_none());
            let mut pair = stereo_speaker_fixture();
            let channels = render_object_fixture(&mut pair, &frame, &planes).unwrap();
            assert_eq!(channels, stereo);
            assert!(matches!(
                render_object_stereo(&frame, &planes),
                Err(OpenJocError::Unsupported(_))
            ));
        }
    }
}

#[test]
fn dependent_lfe_does_not_lend_unbound_positions_to_a_later_object_window() {
    let (mut first, mut planes) = dependent_lfe_fixture(PHASE_OBJECT_FIXTURE);
    let (mut next, mut bound) = decoded_object_fixture(PHASE_OBJECT_FIXTURE);
    let latency = openjoc_joc::QMF_ROUNDTRIP_LATENCY_SAMPLES;
    let samples = usize::from(planes.joc_input_pcm.samples);
    planes.joc_input_pcm.channels[0][127] = 0.25;
    first.decoded.reconstruction_basis.rows[0][127 + latency] = 0.125;
    let mut last = first.clone();
    next.frame_index = 1;
    next.sample_range.start_sample = samples as u64;
    next.sample_range.end_sample = 2 * samples as u64;
    next.decoded.state_reset = false;
    last.frame_index = 2;
    last.sample_range.start_sample = 2 * samples as u64;
    last.sample_range.end_sample = 3 * samples as u64;
    last.decoded.state_reset = false;
    activate_object(&mut next, 0, 1.0, 0.0, 0.0);
    let OamdElement::Objects(element) = &mut next.oamd.elements[0].element else {
        unreachable!();
    };
    element.timing.blocks[0].start_sample = 128;
    bound.compatibility_pcm.channels[0][127] = 0.375;
    next.decoded.reconstruction_basis.rows[0][128 + latency] = 0.25;
    let mut renderer = stereo_speaker_fixture();
    let mut blocks = renderer.render_frame_aligned(first, &planes, None).unwrap();
    blocks.extend(renderer.render_frame_aligned(next, &bound, None).unwrap());
    let tail = ReconstructionBasis {
        rows: vec![vec![0.0; latency]; last.decoded.reconstruction_basis.rows.len()],
    };
    blocks.extend(renderer.render_frame_aligned(last, &planes, None).unwrap());
    blocks.extend(renderer.finish_with_reconstruction_tail(&tail).unwrap());
    assert_eq!(blocks.len(), 3);
    let expected = base_stereo_reference(&planes.joc_input_pcm);
    assert_eq!(blocks[0].channels, expected);
    assert_eq!(blocks[2].channels, blocks[0].channels);
    let reference = base_stereo_reference(&bound.compatibility_pcm);
    for (actual, expected) in blocks[1].channels.iter().zip(reference) {
        assert_eq!(actual[..128], expected[..128]);
    }
    assert!(blocks[1].channels[0][128].abs() < 1e-5);
    assert!((blocks[1].channels[1][128] - 0.25).abs() < 1e-5);
}

#[test]
fn default_stereo_preserves_the_base_mix_for_unbound_and_inactive_presentations() {
    let (frame, mut planes) = decoded_object_fixture(PHASE_OBJECT_FIXTURE);
    let sample = 192;
    planes.compatibility_pcm.channels[0][sample] = 0.375;
    planes.joc_input_pcm.channels[0][sample] = 0.25;
    let mut renderer = stereo_speaker_fixture();
    for bound in [true, false] {
        renderer.reset();
        let mut frame = frame.clone();
        let OamdElement::Objects(element) = &mut frame.oamd.elements[0].element else {
            panic!("expected object updates");
        };
        element.objects[0][0].active = true;
        element.objects[0][0].basic.gain = openjoc_oamd::Gain::Decibels(0);
        if !bound {
            frame.decoded_joc_binding = None;
            activate_object(&mut frame, 0, 1.0, 0.0, 0.0);
        }
        let source = if bound {
            &planes.compatibility_pcm
        } else {
            &planes.joc_input_pcm
        };
        let expected = base_stereo_reference(source);
        assert!(expected[0][sample] > 0.0);
        let channels = render_object_fixture(&mut renderer, &frame, &planes).unwrap();
        assert_eq!(channels, expected, "common-profile binding {bound}");
    }
}

#[test]
fn default_stereo_hands_the_mix_to_objects_at_the_first_position_update() {
    let (mut frame, mut planes) = decoded_object_fixture(PHASE_OBJECT_FIXTURE);
    activate_object(&mut frame, 0, 1.0, 0.0, 0.0);
    let OamdElement::Objects(element) = &mut frame.oamd.elements[0].element else {
        panic!("expected object updates");
    };
    element.timing.blocks[0].start_sample = 128;
    let latency = openjoc_joc::QMF_ROUNDTRIP_LATENCY_SAMPLES;
    for sample in [127, 128] {
        planes.compatibility_pcm.channels[0][sample] = 0.375;
        frame.decoded.reconstruction_basis.rows[0][sample + latency] = 0.25;
    }
    let expected_base = base_stereo_reference(&planes.compatibility_pcm);
    let channels = render_object_fixture(&mut stereo_speaker_fixture(), &frame, &planes).unwrap();
    assert!(expected_base[0][127] > 0.0);
    for (output, base) in channels.iter().zip(expected_base) {
        assert_eq!(output[..128], base[..128]);
    }
    assert!(channels[0][128].abs() < 1e-5);
    assert!((channels[1][128] - 0.25).abs() < 1e-5);
}

#[test]
fn default_stereo_keeps_object_positions_across_access_units_and_drains_the_last_sample() {
    let (frame, mut planes) = decoded_object_fixture(PHASE_OBJECT_FIXTURE);
    let mut renderer = stereo_speaker_fixture();
    let mut blocks = Vec::new();
    let sample = 256;
    planes.compatibility_pcm.channels[0][sample] = 0.125;
    let latency = openjoc_joc::QMF_ROUNDTRIP_LATENCY_SAMPLES;
    let frame_samples = usize::from(planes.joc_input_pcm.samples);
    for index in 0..4 {
        let mut next = frame.clone();
        next.frame_index = index;
        next.sample_range.start_sample = index * frame_samples as u64;
        next.sample_range.end_sample = (index + 1) * frame_samples as u64;
        next.decoded.state_reset = index == 0;
        match index {
            0 | 2 => next.oamd.elements.clear(),
            1 => activate_object(&mut next, 0, 0.0, 0.0, 0.0),
            _ => activate_object(&mut next, 0, 1.0, 0.0, 0.0),
        }
        next.decoded.reconstruction_basis.rows[0][sample + latency] = 0.25;
        blocks.extend(renderer.render_frame_aligned(next, &planes, None).unwrap());
    }
    let mut tail = ReconstructionBasis {
        rows: vec![vec![0.0; latency]; frame.decoded.reconstruction_basis.rows.len()],
    };
    tail.rows[0][latency - 1] = 0.125;
    blocks.extend(renderer.finish_with_reconstruction_tail(&tail).unwrap());
    assert_eq!(blocks.len(), 4);
    let expected_base = base_stereo_reference(&planes.compatibility_pcm);
    assert_eq!(blocks[0].channels, expected_base);
    for (index, block) in blocks.iter().enumerate().skip(1) {
        assert_eq!(block.logical_start_sample, (index * frame_samples) as u64);
        assert_eq!(block.sample_count, frame_samples);
        let side = usize::from(index == 3);
        assert!(block.channels[side][sample] > 0.24, "access unit {index}");
        assert!(
            block.channels[1 - side][sample].abs() < 1e-5,
            "access unit {index}"
        );
    }
    assert!((blocks[3].channels[1][frame_samples - 1] - 0.125).abs() < 1e-5);

    renderer.reset();
    let channels = render_object_fixture(&mut renderer, &frame, &planes).unwrap();
    assert_eq!(channels, expected_base);
}

#[test]
fn screen_point_pcm_matches_its_room_equivalent_through_sparse_updates() {
    let (frame, planes) = decoded_object_fixture(PHASE_OBJECT_FIXTURE);
    let geometry = ReferenceScreen {
        bottom_left: Position3 {
            x: -0.25,
            y: 0.125,
            z: -0.75,
        },
        width: 0.5,
        height: 1.0,
    };
    for policy in [
        speaker::SpeakerPanning::Automatic,
        speaker::SpeakerPanning::Objects,
    ] {
        let render = |screen: bool, x: f64, z: f64| {
            let mut renderer = stereo_speaker_fixture();
            renderer.panning_policy = policy;
            renderer.reference_screen = screen.then_some(geometry);
            let latency = openjoc_joc::QMF_ROUNDTRIP_LATENCY_SAMPLES;
            let samples = u64::from(planes.joc_input_pcm.samples);
            let mut blocks = Vec::new();
            for index in 0..3 {
                let mut next = frame.clone();
                next.frame_index = index;
                next.sample_range.start_sample = index * samples;
                next.sample_range.end_sample = (index + 1) * samples;
                next.decoded.state_reset = index == 0;
                if index == 1 {
                    next.oamd.elements.clear();
                } else {
                    activate_object(&mut next, 0, x, 0.5, z);
                    let OamdElement::Objects(objects) = &mut next.oamd.elements[0].element else {
                        unreachable!()
                    };
                    let info = &mut objects.objects[1][0].render;
                    info.screen_anchor = screen;
                    info.screen_factor = 0.5;
                    info.depth_factor = 2.0;
                }
                next.decoded.reconstruction_basis.rows[0][256 + latency] = 0.25;
                blocks.extend(renderer.render_frame_aligned(next, &planes, None).unwrap());
            }
            blocks.extend(
                renderer
                    .finish_with_reconstruction_tail(&ReconstructionBasis {
                        rows: vec![
                            vec![0.0; latency];
                            frame.decoded.reconstruction_basis.rows.len()
                        ],
                    })
                    .unwrap(),
            );
            assert_eq!(blocks.len(), 3);
            assert!(
                blocks
                    .iter()
                    .all(|block| block.channels.iter().any(|c| c[256].abs() > 0.01))
            );
            blocks
                .into_iter()
                .flat_map(|b| b.channels.into_iter().flatten().map(f64::to_bits))
                .collect::<Vec<_>>()
        };
        // coded (.5,.5,0) -> full geometry (0,.5,-.25), blend weight (.5)^2*.5.
        let actual = render(true, 0.5, 0.0);
        assert_eq!(actual, render(false, 0.0625, -0.21875));
        assert_ne!(actual, render(false, 0.5, 0.0));
    }
}

#[test]
fn a_splice_finishes_the_previous_object_and_rechecks_the_new_presentation() {
    let (frame, mut planes) = decoded_object_fixture(PHASE_OBJECT_FIXTURE);
    let mut renderer = stereo_speaker_fixture();
    let mut first = frame.clone();
    activate_object(&mut first, 0, 1.0, 0.0, 0.0);
    let blocks = renderer.render_frame_aligned(first, &planes, None).unwrap();
    assert!(blocks.is_empty());
    let latency = renderer.qmf_latency_samples();
    let silence = ReconstructionBasis {
        rows: vec![vec![0.0; latency]; frame.decoded.reconstruction_basis.rows.len()],
    };
    let mut splice_tail = silence.clone();
    splice_tail.rows[0][latency - 1] = 0.125;

    let mut next = frame;
    let frame_samples = usize::from(planes.joc_input_pcm.samples);
    next.frame_index = 1;
    next.sample_range.start_sample = frame_samples as u64;
    next.sample_range.end_sample = 2 * frame_samples as u64;
    next.decoded.state_reset = true;
    planes.compatibility_pcm.channels[0][0] = 0.25;
    let mut blocks = renderer
        .render_frame_aligned(next, &planes, Some(&splice_tail))
        .unwrap();
    blocks.extend(renderer.finish_with_reconstruction_tail(&silence).unwrap());
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0].logical_start_sample, 0);
    assert_eq!(blocks[0].sample_count, frame_samples);
    assert!((blocks[0].channels[1][frame_samples - 1] - 0.125).abs() < 1e-5);
    assert_eq!(blocks[1].logical_start_sample, frame_samples as u64);
    let expected = base_stereo_reference(&planes.compatibility_pcm);
    assert!(expected[0][0] > 0.0);
    assert_eq!(blocks[1].channels, expected);
}

#[test]
fn custom_speaker_session_reports_rendered_objects_without_changing_configuration_identity() {
    let (mut frame, mut planes) = decoded_object_fixture(PHASE_OBJECT_FIXTURE);
    activate_object(&mut frame, 0, 0.0, 0.0, 0.0);
    let sample = 512;
    frame.decoded.reconstruction_basis.rows[0]
        [sample + openjoc_joc::QMF_ROUNDTRIP_LATENCY_SAMPLES] = 0.25;
    planes.joc_input_pcm.channels[1][sample] = 0.5;
    let custom = SpeakerLayout::custom(
        "studio-pair",
        vec![
            SpeakerGeometry::full_range("Left monitor", 45.0, 0.0),
            SpeakerGeometry::full_range("Right monitor", -45.0, 0.0),
        ],
    )
    .unwrap();
    let config = OpenJocConfig::default().with_speaker_layout(custom);
    let expected = config.effective_config_fingerprint();
    let mut session = OpenJocSession::new(config).unwrap();
    assert!(!session.renders_decoded_objects());
    assert_eq!(session.effective_config_fingerprint(), expected);

    let row_count = frame.decoded.reconstruction_basis.rows.len();
    let blocks = session
        .speaker
        .render_frame_aligned(frame, &planes, None)
        .unwrap();
    assert!(blocks.is_empty());
    assert!(!session.renders_decoded_objects());
    let tail = ReconstructionBasis {
        rows: vec![vec![0.0; session.qmf_latency_samples()]; row_count],
    };
    let blocks = session
        .speaker
        .finish_with_reconstruction_tail(&tail)
        .unwrap();
    assert_eq!(
        blocks[0].sample_count,
        usize::from(planes.joc_input_pcm.samples)
    );
    let peaks = blocks[0]
        .channels
        .iter()
        .map(|channel| {
            channel
                .iter()
                .map(|sample| sample.abs())
                .fold(0.0, f64::max)
        })
        .collect::<Vec<_>>();
    assert!(peaks[0] > 0.24 && peaks[1] < 1e-5, "{peaks:?}");
    assert!(session.renders_decoded_objects());
    assert_eq!(session.effective_config_fingerprint(), expected);
    session.reset();
    assert!(!session.renders_decoded_objects());
    assert_eq!(session.effective_config_fingerprint(), expected);
}

#[test]
fn decoded_objects_exclude_full_band_carriers_and_fold_the_selected_lfe_once() {
    let (frame, mut planes) = decoded_object_fixture(PHASE_OBJECT_FIXTURE);
    for plane in [&mut planes.joc_input_pcm, &mut planes.compatibility_pcm] {
        plane.channels[0][64] = 0.25;
        plane.channels[1][64] = -0.125;
        plane.lfe.as_mut().unwrap()[128] = 0.125;
    }
    let quiet = render_object_stereo(&frame, &planes).unwrap();
    assert!(quiet.iter().flatten().all(|sample| *sample == 0.0));

    planes.joc_input_pcm.downmix.lfe_mix_level_code = Some(10);
    let base = &planes.joc_input_pcm;
    let coefficient = stereo_downmix_matrix(
        StereoDownmixMode::Auto,
        base.downmix,
        &base.channel_locations,
    )
    .unwrap()
    .lfe_coefficient()
    .unwrap();
    let channels = render_object_stereo(&frame, &planes).unwrap();
    for channel in channels {
        assert_eq!(channel[64], 0.0);
        assert!((channel[128] - 0.125 * coefficient).abs() < 1e-8);
    }
}

#[test]
fn decoded_objects_require_a_binding_between_pcm_and_metadata() {
    let (mut frame, planes) = decoded_object_fixture(PHASE_OBJECT_FIXTURE);
    frame.decoded_joc_binding = None;
    assert!(matches!(
        render_object_stereo(&frame, &planes),
        Err(OpenJocError::Unsupported(_))
    ));
}

#[test]
fn decoded_objects_admit_the_complete_flat7_point_presentation_without_a_common_binding() {
    let (mut frame, planes) = decoded_object_fixture(include_bytes!(
        "../tests/fixtures/admission/legacy-flat7x.ec3"
    ));
    frame.decoded_joc_binding = None;
    assert!(frame.uses_flat7_qmf());
    // The fixture signals inactive objects. Only the full set of point updates
    // establishes their separate legacy Flat7 binding.
    assert!(matches!(
        render_object_stereo(&frame, &planes),
        Err(OpenJocError::Unsupported(_))
    ));
    let OamdElement::Objects(element) = &mut frame.oamd.elements[0].element else {
        panic!("expected Flat7 object metadata");
    };
    element.timing.blocks[0].ramp_duration = 1536;
    for updates in &mut element.objects {
        updates[0].active = true;
        updates[0].basic.gain = openjoc_oamd::Gain::Decibels(0);
    }
    let sample = 256;
    frame.decoded.reconstruction_basis.rows[0][sample + openjoc_joc::FLAT7_QMF_LATENCY_SAMPLES] =
        0.25;
    let channels = render_object_stereo(&frame, &planes).unwrap();
    assert!(channels[0][sample] > 0.0 && channels[1][sample] > 0.0);

    frame.decoded.reconstruction_basis.rows.pop();
    assert!(matches!(
        render_object_stereo(&frame, &planes),
        Err(OpenJocError::Unsupported(_))
    ));
}

#[test]
fn automatic_phase_points_do_not_add_the_carrier_to_reconstructed_speakers() {
    let (mut frame, mut planes) = unbound_point_fixture(PHASE_OBJECT_FIXTURE);
    activate_object(&mut frame, 0, 0.0, 0.0, 0.0);
    activate_object(&mut frame, 1, 1.0, 0.0, 1.0);
    frame.decoded.reconstruction_basis.rows[0].fill(0.125);
    frame.decoded.reconstruction_basis.rows[1].fill(0.25);
    planes.joc_input_pcm.lfe.as_mut().unwrap().fill(-0.0625);
    let render = |frame: &DecodedPayloadFrame, planes: &DecodedJocAccessUnitPcm| {
        let mut renderer = SpeakerRenderer::new_with_linked_gain(
            SpeakerLayout::preset("7.1.4").unwrap(),
            DownmixPolicy::Auto,
            None,
            false,
            true,
        );
        renderer.panning_policy = speaker::SpeakerPanning::Automatic;
        render_object_fixture(&mut renderer, frame, planes).unwrap()
    };
    let rows_only = render(&frame, &planes);
    assert!(rows_only[0].iter().any(|x| *x > 0.0));
    assert!(rows_only[9].iter().any(|x| *x > 0.0));
    assert!(rows_only[3].contains(&-0.0625));
    for channel in &mut planes.joc_input_pcm.channels {
        channel.fill(0.125);
    }
    assert!(
        render(&frame, &planes) == rows_only,
        "duplicated full-band carrier"
    );
    // An incomplete point presentation has no new admission. Keep its carrier.
    let OamdElement::Objects(element) = &mut frame.oamd.elements[0].element else {
        unreachable!()
    };
    element.objects[2][0].active = false;
    let with_carrier = render(&frame, &planes);
    for channel in &mut planes.joc_input_pcm.channels {
        channel.fill(0.0);
    }
    assert_ne!(render(&frame, &planes)[0], with_carrier[0]);
}

#[test]
fn automatic_phase_point_ownership_is_scoped_to_admitted_access_units() {
    let (prototype, mut planes) = unbound_point_fixture(PHASE_OBJECT_FIXTURE);
    planes.joc_input_pcm.channels[0].fill(0.125);
    let mut renderer = SpeakerRenderer::new_with_linked_gain(
        SpeakerLayout::preset("7.1.4").unwrap(),
        DownmixPolicy::Auto,
        None,
        false,
        true,
    );
    renderer.panning_policy = speaker::SpeakerPanning::Automatic;
    // Metadata at the start, inherited, explicitly incomplete, then an
    // unchanged incomplete state. A later first valid point must not lend
    // ownership to earlier samples of its AU.
    let mut blocks = Vec::new();
    for (index, event) in ["full", "hold", "partial", "hold", "delayed", "full", "hold"]
        .iter()
        .enumerate()
    {
        let mut frame = prototype.clone();
        frame.frame_index = index as u64;
        frame.sample_range.start_sample = index as u64 * 1536;
        frame.sample_range.end_sample = frame.sample_range.start_sample + 1536;
        frame.decoded.state_reset = index == 0;
        if *event == "hold" {
            frame.oamd.elements.clear();
        } else {
            let OamdElement::Objects(e) = &mut frame.oamd.elements[0].element else {
                unreachable!()
            };
            if *event == "partial" {
                e.objects[1][0].active = false;
            }
            if *event == "delayed" {
                e.timing.blocks[0].start_sample = 128;
            }
        }
        blocks.extend(renderer.render_frame_aligned(frame, &planes, None).unwrap());
    }
    let tail = ReconstructionBasis {
        rows: vec![
            vec![0.0; renderer.qmf_latency_samples()];
            prototype.decoded.reconstruction_basis.rows.len()
        ],
    };
    blocks.extend(renderer.finish_with_reconstruction_tail(&tail).unwrap());
    assert_eq!(blocks.len(), 7);
    for (block, carrier) in blocks
        .iter()
        .zip([false, false, true, true, true, false, false])
    {
        assert_eq!(
            block.channels[0][64] != 0.0,
            carrier,
            "sample {}",
            block.logical_start_sample + 64
        );
    }
}

#[test]
fn legacy_flat7_height_target_uses_spatial_rendering() {
    let (frame, planes) = decoded_object_fixture(include_bytes!(
        "../tests/fixtures/admission/legacy-flat7x.ec3"
    ));
    for (position, target) in [
        ((0.0, 0.0), "TFL"),
        ((1.0, 0.0), "TFR"),
        ((0.0, 1.0), "TBL"),
        ((1.0, 1.0), "TBR"),
    ] {
        let mut frame = frame.clone();
        frame.decoded_joc_binding = None;
        let OamdElement::Objects(element) = &mut frame.oamd.elements[0].element else {
            panic!("expected Flat7 object metadata");
        };
        element.timing.blocks[0].ramp_duration = 1536;
        for updates in &mut element.objects {
            updates[0].active = true;
            updates[0].basic.gain = openjoc_oamd::Gain::Decibels(0);
        }
        activate_object(&mut frame, 0, position.0, position.1, 1.0);
        frame.decoded.reconstruction_basis.rows[0].fill(0.25);

        let layout = SpeakerLayout::from_preset(SpeakerLayoutPreset::for_name("7.1.4").unwrap());
        let target_index = layout
            .spatial()
            .channels()
            .iter()
            .position(|channel| channel.identity == target)
            .unwrap();
        let mut renderer =
            SpeakerRenderer::new_with_linked_gain(layout, DownmixPolicy::Auto, None, false, true);
        renderer.panning_policy = speaker::SpeakerPanning::Legacy;
        let channels = render_object_fixture(&mut renderer, &frame, &planes).unwrap();
        let peak = channels[target_index]
            .iter()
            .map(|sample| sample.abs())
            .fold(0.0, f64::max);
        assert!(peak > 0.0, "{target} must not be unconditionally silent");
    }
}

#[test]
fn system_h_flat7_routes_height_and_independent_lfe_through_spatial_rendering() {
    let (mut frame, mut planes) = unbound_point_fixture(include_bytes!(
        "../tests/fixtures/admission/legacy-flat7x.ec3"
    ));
    assert!(frame.uses_flat7_qmf());
    for row in &mut frame.decoded.reconstruction_basis.rows {
        row.fill(0.0);
    }
    let layout = SpeakerLayout::preset("22.2").unwrap();
    let labels = layout.spatial().channels();
    let lfe_outputs = ["LFE1", "LFE2"].map(|name| {
        labels
            .iter()
            .position(|channel| channel.identity == name)
            .unwrap()
    });
    let height_outputs = labels
        .iter()
        .enumerate()
        .filter_map(|(i, ch)| ch.identity.starts_with("Tp").then_some(i))
        .collect::<Vec<_>>();
    assert_eq!(height_outputs.len(), 9);
    planes.joc_input_pcm.lfe.as_mut().unwrap()[10..40].fill(0.125);
    planes.compatibility_pcm.lfe.as_mut().unwrap()[10..40].fill(0.125);

    for policy in [
        speaker::SpeakerPanning::Legacy,
        speaker::SpeakerPanning::Phase,
        speaker::SpeakerPanning::Automatic,
    ] {
        for with_height in [true, false] {
            activate_object(&mut frame, 0, 0.0, 0.0, 1.0);
            frame.decoded.reconstruction_basis.rows[0][100..1400].fill(if with_height {
                0.25
            } else {
                0.0
            });
            let mut renderer = SpeakerRenderer::new_with_linked_gain(
                layout.clone(),
                DownmixPolicy::Auto,
                None,
                false,
                true,
            );
            renderer.panning_policy = policy;
            let channels = render_object_fixture(&mut renderer, &frame, &planes).unwrap();
            assert_eq!(channels.len(), 24);
            assert!(channels.iter().all(|c| c.len() == 1536));
            let height_present = height_outputs
                .iter()
                .any(|&i| channels[i].iter().any(|x| x.abs() > 0.0));
            assert_eq!(
                height_present, with_height,
                "System H height projection with {policy:?}"
            );
            for i in lfe_outputs {
                assert_eq!(
                    &channels[i][10..40],
                    &[0.125; 30],
                    "independent LFE at source samples"
                );
                assert!(
                    channels[i][..10]
                        .iter()
                        .chain(&channels[i][40..])
                        .all(|x| *x == 0.0)
                );
            }
            assert!(renderer.flat7_point.is_none());
        }
    }
}

fn binaural_probe_frame(channels: usize, count: usize, start: u64) -> RenderedBlock {
    RenderedBlock {
        sample_rate: 48_000,
        logical_start_sample: start,
        sample_count: count,
        channels: (0..channels)
            .map(|channel| {
                (0..count)
                    .map(|sample| {
                        ((sample as u64 + start + channel as u64 * 17) % 127) as f64 / 127.0 - 0.5
                    })
                    .collect()
            })
            .collect(),
    }
}

fn listener_orientation_session_at_epoch_max() -> OpenJocSession {
    let config = OpenJocConfig {
        render_mode: RenderMode::Binaural,
        speaker_layout: "7.1.4".to_owned(),
        binaural: Some(BinauralConfig::builtin_generic("7.1.4")),
        ..OpenJocConfig::default()
    };
    let mut session = OpenJocSession::new_with_listener_orientation(config).unwrap();
    let state = session.binaural.as_mut().unwrap();
    let preparer = state.orientation_preparer.clone().unwrap();
    let initial = preparer
        .prepare(ListenerOrientation::IDENTITY, u64::MAX, 0)
        .unwrap();
    let sources = initial
        .kernels()
        .iter()
        .map(|kernel| DynamicBinauralSource::new(kernel.source_id(), 1.0).unwrap())
        .collect();
    state.dynamic_engine = Some(
        DynamicBinauralRenderer::new(
            48_000,
            initial,
            sources,
            preparer.max_filter_taps(),
            MAX_DYNAMIC_BINAURAL_BLOCK_SAMPLES,
            DEFAULT_DYNAMIC_BINAURAL_TRANSITION_SAMPLES,
        )
        .unwrap(),
    );
    session
}

#[test]
fn binaural_block_adapter_preserves_exact_direct_pcm_tail_and_reset() {
    for hrtf in [BuiltinHrtf::SadieD1Ku100, BuiltinHrtf::SadieD2Kemar] {
        for layout in ["7.1.4", "9.1.6", "22.2"] {
            for lfe_policy in [
                BinauralLfePolicy::Exclude,
                BinauralLfePolicy::EqualPowerDualMono,
            ] {
                let mut config = BinauralConfig::builtin(hrtf, layout);
                config.lfe_policy = lfe_policy;
                let mut state = BinauralState::new(&config, None, None).unwrap();
                let mut reference = state.ensure_engine(48_000).unwrap().clone();
                let channels = SpeakerLayoutPreset::for_name(layout).unwrap().labels.len();
                for _ in 0..2 {
                    let mut start = 0;
                    for count in [1, 97, 256, 1536, 17] {
                        let frame = binaural_probe_frame(channels, count, start);
                        let blocks: Vec<_> = state
                            .mappings
                            .iter()
                            .map(|mapping| {
                                BinauralSourceBlock::new(
                                    mapping.source_id,
                                    &frame.channels[mapping.channel_index],
                                )
                            })
                            .collect();
                        let mut left = vec![0.0; count];
                        let mut right = vec![0.0; count];
                        reference
                            .render_block(&blocks, &mut left, &mut right)
                            .unwrap();
                        if lfe_policy == BinauralLfePolicy::EqualPowerDualMono {
                            for i in 0..count {
                                let lfe = frame.channels[state.lfe_index.unwrap()][i]
                                    * std::f64::consts::FRAC_1_SQRT_2;
                                left[i] += lfe;
                                right[i] += lfe;
                            }
                        }
                        let actual = state.render(&frame).unwrap();
                        for (actual, expected) in actual
                            .channels
                            .iter()
                            .flatten()
                            .zip(left.iter().chain(&right))
                        {
                            assert_eq!(actual.to_bits(), expected.to_bits());
                        }
                        assert_eq!(actual.logical_start_sample, start);
                        assert_eq!(actual.sample_count, count);
                        start += count as u64;
                    }
                    let count = reference.remaining_tail_samples();
                    let mut left = vec![0.0; count];
                    let mut right = vec![0.0; count];
                    reference.drain_tail_block(&mut left, &mut right).unwrap();
                    let tail = state.drain_tail(48_000, start).unwrap();
                    for (channel, expected) in [left, right].iter().enumerate() {
                        let actual: Vec<_> = tail
                            .iter()
                            .flat_map(|block| block.channels[channel].iter().copied())
                            .collect();
                        assert_eq!(actual.len(), expected.len());
                        for (actual, expected) in actual.iter().zip(expected) {
                            assert_eq!(actual.to_bits(), expected.to_bits());
                        }
                    }
                    state.reset().unwrap();
                    reference.reset();
                }
            }
        }
    }
}

#[test]
fn dynamic_binaural_range_render_matches_static_across_pull_partitions() {
    for hrtf in [BuiltinHrtf::SadieD1Ku100, BuiltinHrtf::SadieD2Kemar] {
        for layout in ["7.1.4", "9.1.6", "22.2"] {
            for lfe_policy in [
                BinauralLfePolicy::Exclude,
                BinauralLfePolicy::EqualPowerDualMono,
            ] {
                let mut config = BinauralConfig::builtin(hrtf, layout);
                config.lfe_policy = lfe_policy;
                let mut static_state = BinauralState::new(&config, None, None).unwrap();
                let mut dynamic_state =
                    BinauralState::new_with_listener_orientation(&config, None, None).unwrap();
                let channels = SpeakerLayoutPreset::for_name(layout).unwrap().labels.len();
                let input = binaural_probe_frame(channels, 1536, 20_000);
                let reference = static_state.render(&input).unwrap();

                let mut actual_left = Vec::new();
                let mut actual_right = Vec::new();
                let partitions = [1, 17, 97, 128, 256];
                let mut offset = 0;
                let mut partition_index = 0;
                while offset < input.sample_count {
                    let count = partitions[partition_index % partitions.len()]
                        .min(input.sample_count - offset);
                    let actual = dynamic_state.render_range(&input, offset, count).unwrap();
                    assert_eq!(
                        actual.logical_start_sample,
                        input.logical_start_sample + offset as u64
                    );
                    actual_left.extend_from_slice(&actual.channels[0]);
                    actual_right.extend_from_slice(&actual.channels[1]);
                    offset += count;
                    partition_index += 1;
                }
                for (actual, expected) in actual_left.iter().zip(&reference.channels[0]) {
                    assert_eq!(actual.to_bits(), expected.to_bits());
                }
                for (actual, expected) in actual_right.iter().zip(&reference.channels[1]) {
                    assert_eq!(actual.to_bits(), expected.to_bits());
                }

                let static_tail = static_state.drain_tail(48_000, 21_536).unwrap();
                let mut dynamic_tail = Vec::new();
                let mut tail_start = 21_536;
                while let Some(block) = dynamic_state.drain_tail_chunk(128, tail_start).unwrap() {
                    tail_start += block.sample_count as u64;
                    dynamic_tail.push(block);
                }
                for channel in 0..2 {
                    let expected: Vec<_> = static_tail
                        .iter()
                        .flat_map(|block| block.channels[channel].iter().copied())
                        .collect();
                    let actual: Vec<_> = dynamic_tail
                        .iter()
                        .flat_map(|block| block.channels[channel].iter().copied())
                        .collect();
                    assert_eq!(actual.len(), expected.len());
                    for (actual, expected) in actual.iter().zip(expected) {
                        assert_eq!(actual.to_bits(), expected.to_bits());
                    }
                }
            }
        }
    }
}

#[test]
fn listener_orientation_is_explicit_opt_in_and_fingerprints_session_mode() {
    let config = OpenJocConfig {
        render_mode: RenderMode::Binaural,
        speaker_layout: "7.1.4".to_owned(),
        binaural: Some(BinauralConfig::builtin_generic("7.1.4")),
        ..OpenJocConfig::default()
    };
    let static_session = OpenJocSession::new(config.clone()).unwrap();
    assert!(static_session.listener_orientation_preparer().is_none());
    assert_eq!(
        static_session.effective_config_descriptor(),
        config.effective_config_descriptor()
    );
    let enabled = OpenJocSession::new_with_listener_orientation(config.clone()).unwrap();
    assert!(enabled.listener_orientation_preparer().is_some());
    assert_eq!(enabled.listener_orientation_stream_epoch(), Some(0));
    assert!(
        enabled
            .effective_config_descriptor()
            .contains("listener_orientation=enabled")
    );
    assert_ne!(
        enabled.effective_config_fingerprint(),
        static_session.effective_config_fingerprint()
    );

    assert!(matches!(
        OpenJocSession::new_with_listener_orientation_pull(config.clone(), 0),
        Err(OpenJocError::InvalidConfig(_))
    ));
    assert!(matches!(
        OpenJocSession::new_with_listener_orientation_pull(
            config.clone(),
            MAX_LISTENER_ORIENTATION_PULL_SAMPLES + 1
        ),
        Err(OpenJocError::InvalidConfig(_))
    ));
    let mut pull = OpenJocSession::new_with_listener_orientation_pull(config.clone(), 128).unwrap();
    assert!(
        pull.effective_config_descriptor()
            .contains("listener_orientation_pull_max_samples=128")
    );
    assert!(pull.receive_frame().is_none());
    assert!(pull.receive_binaural_frame().unwrap().is_none());

    let preparer = enabled.listener_orientation_preparer().unwrap();
    let update = preparer
        .prepare(ListenerOrientation::IDENTITY, 0, 1)
        .unwrap();
    let mut enabled = enabled;
    let receipt = enabled.apply_prepared_listener_orientation(update).unwrap();
    assert_eq!(receipt.accepted_sequence, 1);
    assert_eq!(enabled.drain().unwrap(), OpenJocStatus::EndOfStream);
    let post_drain_update = preparer
        .prepare(ListenerOrientation::IDENTITY, 0, 2)
        .unwrap();
    let failure = enabled
        .apply_prepared_listener_orientation(post_drain_update)
        .unwrap_err();
    assert_eq!(
        failure.error,
        openjoc_render::RenderError::BinauralInputAfterTailStart
    );
    assert_eq!(failure.update.sequence(), 2);
    enabled.try_flush().unwrap();
    assert_eq!(enabled.listener_orientation_stream_epoch(), Some(1));
    assert_eq!(enabled.last_applied_listener_orientation(), None);
    assert!(matches!(
        OpenJocSession::new_with_listener_orientation(OpenJocConfig::default()),
        Err(OpenJocError::InvalidConfig(_))
    ));
}

#[test]
fn failed_orientation_reset_clears_queued_pcm_and_fails_closed() {
    let mut session = listener_orientation_session_at_epoch_max();
    session.output_queue.push_back(OpenJocPcmFrame {
        sample_format: PCM_SAMPLE_FORMAT,
        sample_rate: 48_000,
        channel_count: 2,
        channel_labels: vec!["Left Ear".to_owned(), "Right Ear".to_owned()],
        layout_name: "Binaural stereo".to_owned(),
        render_mode: RenderMode::Binaural,
        sample_count: 1,
        pts_samples: Some(0),
        interleaved_f32: vec![0.0, 0.0],
    });
    let error = session.try_flush().unwrap_err();
    assert!(error.to_string().contains("epoch overflowed"));
    assert!(session.receive_frame().is_none());
    assert!(session.is_drained());
    assert!(session.terminal_error.is_some());

    let preparer = session.listener_orientation_preparer().unwrap();
    let rejected = preparer
        .prepare(ListenerOrientation::IDENTITY, u64::MAX, 1)
        .unwrap();
    let failure = session
        .apply_prepared_listener_orientation(rejected)
        .unwrap_err();
    assert_eq!(
        failure.error,
        openjoc_render::RenderError::BinauralRequiresReset
    );
    assert_eq!(failure.update.sequence(), 1);
}

#[test]
fn pull_failure_clears_deferred_pcm_and_rejects_further_receives() {
    let config = OpenJocConfig {
        render_mode: RenderMode::Binaural,
        speaker_layout: "7.1.4".to_owned(),
        binaural: Some(BinauralConfig::builtin_generic("7.1.4")),
        ..OpenJocConfig::default()
    };
    let mut session = OpenJocSession::new_with_listener_orientation_pull(config, 128).unwrap();
    session
        .pending_binaural_inputs
        .push_back(binaural_probe_frame(12, 4, 0));
    session.pending_binaural_input_samples = 4;
    session.current_binaural_input = Some((binaural_probe_frame(12, 8, 4), 0));
    session.pending_binaural_input_samples += 8;

    let failure = OpenJocError::Render("injected terminal pull failure".to_owned());
    session.fail_closed(&failure);
    assert_eq!(session.pending_binaural_input_samples(), Some(0));
    assert!(session.pending_binaural_inputs.is_empty());
    assert!(session.current_binaural_input.is_none());
    assert!(session.is_drained());
    assert!(
        session
            .receive_binaural_frame()
            .unwrap_err()
            .to_string()
            .contains("injected terminal pull failure")
    );
    assert!(session.receive_frame().is_none());
}

#[test]
fn dynamic_session_identity_pcm_and_applied_receipts_match_static_timeline() {
    let mut config = BinauralConfig::builtin(BuiltinHrtf::SadieD1Ku100, "7.1.4");
    config.lfe_policy = BinauralLfePolicy::EqualPowerDualMono;
    let mut static_state = BinauralState::new(&config, None, None).unwrap();
    let mut dynamic_state =
        BinauralState::new_with_listener_orientation(&config, None, None).unwrap();
    let channels = SpeakerLayoutPreset::for_name("7.1.4").unwrap().labels.len();

    let initial = binaural_probe_frame(channels, 128, 100_000);
    let static_output = static_state.render(&initial).unwrap();
    let dynamic_output = dynamic_state.render(&initial).unwrap();
    for (dynamic, static_sample) in dynamic_output
        .channels
        .iter()
        .flatten()
        .zip(static_output.channels.iter().flatten())
    {
        assert_eq!(dynamic.to_bits(), static_sample.to_bits());
    }
    assert_eq!(
        dynamic_state.last_applied_listener_orientation(),
        Some(AppliedBinauralUpdate {
            sequence: 0,
            logical_start_sample: 100_000,
        })
    );

    let preparer = dynamic_state.listener_orientation_preparer().unwrap();
    let first_angle = 5.0_f64.to_radians();
    let first = preparer
        .prepare(
            ListenerOrientation::new(
                0.0,
                0.0,
                (first_angle * 0.5).sin(),
                (first_angle * 0.5).cos(),
            )
            .unwrap(),
            0,
            1,
        )
        .unwrap();
    let accepted = dynamic_state
        .apply_prepared_listener_orientation(first)
        .unwrap();
    drop(accepted.retired_kernels);
    let first_rotated = binaural_probe_frame(channels, 128, 100_128);
    let _ = dynamic_state.render(&first_rotated).unwrap();
    assert_eq!(
        dynamic_state.last_applied_listener_orientation(),
        Some(AppliedBinauralUpdate {
            sequence: 1,
            logical_start_sample: 100_128,
        })
    );

    let second_angle = 10.0_f64.to_radians();
    let second = preparer
        .prepare(
            ListenerOrientation::new(
                0.0,
                0.0,
                (second_angle * 0.5).sin(),
                (second_angle * 0.5).cos(),
            )
            .unwrap(),
            0,
            2,
        )
        .unwrap();
    let accepted = dynamic_state
        .apply_prepared_listener_orientation(second)
        .unwrap();
    drop(accepted.retired_kernels);
    let second_rotated = binaural_probe_frame(channels, 256, 100_256);
    let _ = dynamic_state.render(&second_rotated).unwrap();
    assert_eq!(
        dynamic_state.last_applied_listener_orientation(),
        Some(AppliedBinauralUpdate {
            sequence: 2,
            logical_start_sample: 100_368,
        })
    );

    dynamic_state.reset().unwrap();
    assert_eq!(dynamic_state.listener_orientation_stream_epoch(), Some(1));
    assert_eq!(dynamic_state.last_applied_listener_orientation(), None);
    let stale = preparer
        .prepare(ListenerOrientation::IDENTITY, 0, 3)
        .unwrap();
    let failure = dynamic_state
        .apply_prepared_listener_orientation(stale)
        .unwrap_err();
    assert!(matches!(
        failure.error,
        openjoc_render::RenderError::BinauralUpdateEpochMismatch {
            expected: 1,
            actual: 0,
        }
    ));
    assert_eq!(failure.update.sequence(), 3);
}

#[test]
fn binaural_state_reconstruction_tail_keeps_waiting_pose_pending() {
    let config = BinauralConfig::builtin(BuiltinHrtf::SadieD1Ku100, "7.1.4");
    let mut state = BinauralState::new_with_listener_orientation(&config, None, None).unwrap();
    let preparer = state.listener_orientation_preparer().unwrap();
    let target = preparer
        .prepare(
            ListenerOrientation::new(
                0.0,
                0.0,
                (2.0_f64.to_radians() * 0.5).sin(),
                (2.0_f64.to_radians() * 0.5).cos(),
            )
            .unwrap(),
            0,
            1,
        )
        .unwrap();
    let accepted = state.apply_prepared_listener_orientation(target).unwrap();
    drop(accepted.retired_kernels);
    assert_eq!(state.pending_listener_orientation_sequence(), Some(1));

    state.begin_drain().unwrap();
    let channels = SpeakerLayoutPreset::for_name("7.1.4").unwrap().labels.len();
    let reconstruction_tail = binaural_probe_frame(channels, 128, 8_192);
    let _ = state.render(&reconstruction_tail).unwrap();
    assert_eq!(state.pending_listener_orientation_sequence(), Some(1));
    assert_eq!(
        state.last_applied_listener_orientation(),
        Some(AppliedBinauralUpdate {
            sequence: 0,
            logical_start_sample: 8_192,
        })
    );
}

fn timing_percentile_ns(samples: &mut [u128], percentile: usize) -> u128 {
    samples.sort_unstable();
    let rank = samples.len().saturating_mul(percentile).div_ceil(100);
    samples[rank.saturating_sub(1).min(samples.len() - 1)]
}

fn print_timing_distribution(label: &str, samples: &mut [u128]) {
    let total_ns: u128 = samples.iter().sum();
    let average_ns = total_ns / samples.len() as u128;
    let p50_ns = timing_percentile_ns(samples, 50);
    let p95_ns = timing_percentile_ns(samples, 95);
    let p99_ns = timing_percentile_ns(samples, 99);
    let max_ns = *samples.last().unwrap_or(&0);
    eprintln!(
        "{label}: avg={:.3} us p50={:.3} us p95={:.3} us p99={:.3} us max={:.3} us",
        average_ns as f64 / 1_000.0,
        p50_ns as f64 / 1_000.0,
        p95_ns as f64 / 1_000.0,
        p99_ns as f64 / 1_000.0,
        max_ns as f64 / 1_000.0,
    );
}

fn print_setup_timing_summary(label: &str, samples: &mut [u128]) {
    samples.sort_unstable();
    let min_ns = samples.first().copied().unwrap_or(0);
    let p50_ns = timing_percentile_ns(samples, 50);
    let max_ns = samples.last().copied().unwrap_or(0);
    eprintln!(
        "{label}: n={} min={:.3} us p50={:.3} us max={:.3} us (descriptive setup sample only)",
        samples.len(),
        min_ns as f64 / 1_000.0,
        p50_ns as f64 / 1_000.0,
        max_ns as f64 / 1_000.0,
    );
}

#[test]
#[ignore = "manual release-mode timing probe; no wall-clock CI threshold"]
fn binaural_adapter_benchmark() {
    const PREP_RUNS: usize = 7;
    const MEASURED_BLOCKS: usize = 1_024;
    const INDEPENDENT_RUNS: usize = 3;
    const BLOCK_SIZE_OPTIONS: [usize; 2] = [128, 256];

    for hrtf in [BuiltinHrtf::SadieD1Ku100, BuiltinHrtf::SadieD2Kemar] {
        for layout in ["7.1.4", "9.1.6"] {
            let config = BinauralConfig::builtin(hrtf, layout);
            let channels = SpeakerLayoutPreset::for_name(layout).unwrap().labels.len();
            let mut prepare_ns = Vec::with_capacity(PREP_RUNS);
            let mut prepared_payload_bytes = 0;
            for _ in 0..PREP_RUNS {
                let start = std::time::Instant::now();
                let state = BinauralState::new(&config, None, None).unwrap();
                prepare_ns.push(start.elapsed().as_nanos());
                prepared_payload_bytes = state.bank.as_ref().map_or(0, |bank| {
                    bank.entries()
                        .iter()
                        .map(|entry| {
                            (entry.pair().left_taps().len() + entry.pair().right_taps().len())
                                * std::mem::size_of::<f64>()
                        })
                        .sum()
                });
            }
            print_setup_timing_summary(
                &format!("{hrtf:?} {layout} prepare_binaural_state"),
                &mut prepare_ns,
            );
            eprintln!(
                "{hrtf:?} {layout}: selected-HRIR tap payload={prepared_payload_bytes} bytes (excludes transient full f32 bank, loader/allocator overhead, and peak init memory)"
            );

            for block_samples in BLOCK_SIZE_OPTIONS {
                for run in 0..INDEPENDENT_RUNS {
                    let mut state = BinauralState::new(&config, None, None).unwrap();
                    let first_frame = binaural_probe_frame(channels, block_samples, 0);
                    let first_start = std::time::Instant::now();
                    let _ = state.render(&first_frame).unwrap();
                    let first_render_ns = first_start.elapsed().as_nanos();
                    let renderer = state.engine.as_ref().expect("first render initializes FIR");
                    let kernel_storage_bytes = renderer.hrir_kernel_storage_bytes();
                    let history_storage_bytes = renderer.hrir_history_storage_bytes();
                    let mut block_ns = Vec::with_capacity(MEASURED_BLOCKS);
                    let mut digest = 0xcbf2_9ce4_8422_2325_u64;
                    for block in 0..MEASURED_BLOCKS {
                        let start_sample = ((block + 1) * block_samples) as u64;
                        let frame = binaural_probe_frame(channels, block_samples, start_sample);
                        let start = std::time::Instant::now();
                        let output = std::hint::black_box(
                            state.render(std::hint::black_box(&frame)).unwrap(),
                        );
                        block_ns.push(start.elapsed().as_nanos());
                        for sample in output.channels.iter().flatten() {
                            digest =
                                (digest ^ sample.to_bits()).wrapping_mul(0x0000_0100_0000_01b3);
                        }
                    }
                    let average_ns: u128 = block_ns.iter().sum::<u128>() / block_ns.len() as u128;
                    let block_period_ns =
                        (block_samples as u128 * 1_000_000_000_u128) / 48_000_u128;
                    let rtf = average_ns as f64 / block_period_ns as f64;
                    let half_period_exceedances = block_ns
                        .iter()
                        .filter(|&&elapsed_ns| elapsed_ns > block_period_ns / 2)
                        .count();
                    let period_exceedances = block_ns
                        .iter()
                        .filter(|&&elapsed_ns| elapsed_ns > block_period_ns)
                        .count();
                    print_timing_distribution(
                        &format!(
                            "{hrtf:?} {layout} {block_samples}-sample run {} render_block",
                            run + 1
                        ),
                        &mut block_ns,
                    );
                    eprintln!(
                        "{hrtf:?} {layout} {block_samples}-sample run {}: first_render={:.3} us block_RTF={rtf:.4} block_period={:.3} us >50%_budget={half_period_exceedances}/{MEASURED_BLOCKS} >period={period_exceedances}/{MEASURED_BLOCKS} (timing exceedances, not device underruns) kernel_storage={kernel_storage_bytes} bytes history_storage={history_storage_bytes} bytes PCM digest={digest:016x}",
                        run + 1,
                        first_render_ns as f64 / 1_000.0,
                        block_period_ns as f64 / 1_000.0,
                    );
                }
            }
        }
    }
}

#[test]
#[ignore = "manual release-mode comparison of static and dynamic direct FIR; no wall-clock CI threshold"]
fn dynamic_binaural_vs_static_release_probe() {
    const BLOCKS: usize = 256;
    const ACTIVE_BLOCKS: usize = 64;
    const BLOCK_SIZES: [usize; 2] = [128, 256];
    const FADE_SAMPLES: usize = 240;

    for hrtf in [BuiltinHrtf::SadieD1Ku100, BuiltinHrtf::SadieD2Kemar] {
        for layout in ["7.1.4", "9.1.6"] {
            let config = BinauralConfig::builtin(hrtf, layout);
            let preparer = ListenerOrientationPreparer::new(&config).unwrap();
            let channels = SpeakerLayoutPreset::for_name(layout).unwrap().labels.len();
            let source_count = preparer.source_count();

            let mut prepared_updates = Vec::with_capacity(ACTIVE_BLOCKS);
            let mut prepare_ns = Vec::with_capacity(ACTIVE_BLOCKS);
            for sequence in 1..=ACTIVE_BLOCKS {
                let angle = sequence as f64 * 0.25_f64.to_radians();
                let orientation =
                    ListenerOrientation::new(0.0, 0.0, (angle * 0.5).sin(), (angle * 0.5).cos())
                        .unwrap();
                let start = std::time::Instant::now();
                let update = preparer.prepare(orientation, 0, sequence as u64).unwrap();
                prepare_ns.push(start.elapsed().as_nanos());
                prepared_updates.push(update);
            }
            print_timing_distribution(
                &format!("{hrtf:?} {layout} HRIR preparation for active-transition probe"),
                &mut prepare_ns,
            );

            for block_samples in BLOCK_SIZES {
                let initial = preparer
                    .prepare(ListenerOrientation::IDENTITY, 0, 0)
                    .unwrap();
                let dynamic_sources = initial
                    .kernels()
                    .iter()
                    .map(|kernel| DynamicBinauralSource::new(kernel.source_id(), 1.0).unwrap())
                    .collect::<Vec<_>>();
                assert_eq!(dynamic_sources.len(), source_count);
                let mut static_state = BinauralState::new(&config, None, None).unwrap();
                let mappings = static_state.mappings.clone();
                let static_engine = static_state.ensure_engine(48_000).unwrap();
                let mut dynamic_engine = DynamicBinauralRenderer::new(
                    48_000,
                    initial,
                    dynamic_sources,
                    preparer.max_filter_taps(),
                    block_samples,
                    FADE_SAMPLES,
                )
                .unwrap();
                let frame = binaural_probe_frame(channels, block_samples, 0);
                let blocks = mappings
                    .iter()
                    .map(|mapping| {
                        BinauralSourceBlock::new(
                            mapping.source_id,
                            &frame.channels[mapping.channel_index],
                        )
                    })
                    .collect::<Vec<_>>();
                let mut static_left = vec![0.0; block_samples];
                let mut static_right = vec![0.0; block_samples];
                let mut dynamic_left = vec![0.0; block_samples];
                let mut dynamic_right = vec![0.0; block_samples];

                static_engine
                    .render_block(&blocks, &mut static_left, &mut static_right)
                    .unwrap();
                dynamic_engine
                    .render_block(&blocks, &mut dynamic_left, &mut dynamic_right)
                    .unwrap();
                assert_eq!(
                    static_left, dynamic_left,
                    "identity left PCM {hrtf:?} {layout}"
                );
                assert_eq!(
                    static_right, dynamic_right,
                    "identity right PCM {hrtf:?} {layout}"
                );

                let mut static_ns = Vec::with_capacity(BLOCKS);
                let mut dynamic_ns = Vec::with_capacity(BLOCKS);
                let mut static_digest = 0xcbf2_9ce4_8422_2325_u64;
                let mut dynamic_digest = 0xcbf2_9ce4_8422_2325_u64;
                for _ in 0..BLOCKS {
                    let start = std::time::Instant::now();
                    static_engine
                        .render_block(
                            std::hint::black_box(&blocks),
                            std::hint::black_box(&mut static_left),
                            std::hint::black_box(&mut static_right),
                        )
                        .unwrap();
                    static_ns.push(start.elapsed().as_nanos());
                    for sample in static_left.iter().chain(&static_right) {
                        static_digest =
                            (static_digest ^ sample.to_bits()).wrapping_mul(0x0000_0100_0000_01b3);
                    }

                    let start = std::time::Instant::now();
                    dynamic_engine
                        .render_block(
                            std::hint::black_box(&blocks),
                            std::hint::black_box(&mut dynamic_left),
                            std::hint::black_box(&mut dynamic_right),
                        )
                        .unwrap();
                    dynamic_ns.push(start.elapsed().as_nanos());
                    for sample in dynamic_left.iter().chain(&dynamic_right) {
                        dynamic_digest =
                            (dynamic_digest ^ sample.to_bits()).wrapping_mul(0x0000_0100_0000_01b3);
                    }
                }
                print_timing_distribution(
                    &format!("{hrtf:?} {layout} {block_samples} direct static FIR"),
                    &mut static_ns,
                );
                print_timing_distribution(
                    &format!("{hrtf:?} {layout} {block_samples} direct dynamic FIR, stable kernel"),
                    &mut dynamic_ns,
                );
                eprintln!(
                    "{hrtf:?} {layout} {block_samples}: sources={source_count} taps_bound={} static_kernel_bytes={} dynamic_kernel_bytes={} dynamic_history_bytes={} static_digest={static_digest:016x} dynamic_digest={dynamic_digest:016x}",
                    preparer.max_filter_taps(),
                    static_engine.hrir_kernel_storage_bytes(),
                    dynamic_engine.hrir_kernel_storage_bytes(),
                    dynamic_engine.hrir_history_storage_bytes(),
                );

                let mut active_ns = Vec::with_capacity(ACTIVE_BLOCKS);
                for update in prepared_updates.iter().cloned() {
                    let accepted = dynamic_engine.apply_prepared(update).unwrap();
                    drop(accepted.retired_kernels);
                    let start = std::time::Instant::now();
                    dynamic_engine
                        .render_block(
                            std::hint::black_box(&blocks),
                            std::hint::black_box(&mut dynamic_left),
                            std::hint::black_box(&mut dynamic_right),
                        )
                        .unwrap();
                    active_ns.push(start.elapsed().as_nanos());
                }
                print_timing_distribution(
                    &format!(
                        "{hrtf:?} {layout} {block_samples} direct dynamic FIR, active transitions"
                    ),
                    &mut active_ns,
                );
                let block_period_ns = (block_samples as u128 * 1_000_000_000_u128) / 48_000_u128;
                let over_period = active_ns
                    .iter()
                    .filter(|&&elapsed| elapsed > block_period_ns)
                    .count();
                eprintln!(
                    "{hrtf:?} {layout} {block_samples} active transitions: >period={over_period}/{ACTIVE_BLOCKS}, block_period={:.3} us (direct FIR only; no decode/device scheduling)",
                    block_period_ns as f64 / 1_000.0
                );
            }
        }
    }
}

fn push_bits(bytes: &mut [u8], cursor: &mut usize, value: u64, width: usize) {
    for shift in (0..width).rev() {
        if value & (1_u64 << shift) != 0 {
            bytes[*cursor / 8] |= 0x80 >> (*cursor % 8);
        }
        *cursor += 1;
    }
}

fn indexed_syncframe(stream_type: u8, size: usize, marker: u8) -> Vec<u8> {
    let mut bytes = vec![0_u8; size];
    let mut cursor = 0;
    push_bits(&mut bytes, &mut cursor, 0x0b77, 16);
    push_bits(&mut bytes, &mut cursor, u64::from(stream_type), 2);
    push_bits(&mut bytes, &mut cursor, 0, 3);
    push_bits(
        &mut bytes,
        &mut cursor,
        u64::try_from(size / 2 - 1).expect("frame words"),
        11,
    );
    push_bits(&mut bytes, &mut cursor, 0, 2);
    push_bits(&mut bytes, &mut cursor, 3, 2);
    push_bits(&mut bytes, &mut cursor, 2, 3);
    push_bits(&mut bytes, &mut cursor, 0, 1);
    push_bits(&mut bytes, &mut cursor, 16, 5);
    bytes[size - 1] = marker;
    bytes
}

#[test]
fn default_config_is_headless_and_has_stable_output_contract() {
    assert_eq!(OpenJocConfig::default().dialnorm, DialnormMode::Default);
    let session = OpenJocSession::new(OpenJocConfig::default()).expect("default config");
    let info = session.output_info();
    assert_eq!(info.sample_format, PcmSampleFormat::F32);
    assert_eq!(info.layout_name, "5.1");
    assert_eq!(info.channel_labels, ["FL", "FR", "FC", "LFE", "Ls", "Rs"]);
    assert_eq!(
        info.latency_samples,
        577 + FINAL_LINKED_GAIN_LATENCY_SAMPLES
    );
}

#[test]
fn native_twenty_two_two_is_available_through_the_rust_session_api() {
    let session = OpenJocSession::new(OpenJocConfig {
        speaker_layout: "22.2".to_owned(),
        ..OpenJocConfig::default()
    })
    .expect("22.2 session");
    let info = session.output_info();
    assert_eq!(info.layout_name, "22.2");
    assert_eq!(info.channel_labels.len(), 24);
    assert_eq!(info.channel_labels[3], "LFE1");
    assert_eq!(info.channel_labels[9], "LFE2");
}

#[test]
fn rust_session_accepts_custom_layout_without_json_or_cli() {
    let layout = SpeakerLayout::custom(
        "rust-studio",
        vec![
            SpeakerGeometry::full_range("A", -42.0, 0.0),
            SpeakerGeometry::full_range("B", 7.0, 9.0),
            SpeakerGeometry::full_range("C", 51.0, -3.0),
            SpeakerGeometry::lfe("Sub", 0.0, -20.0),
        ],
    )
    .expect("custom layout");
    let config = OpenJocConfig::default().with_speaker_layout(layout);
    let descriptor = config.effective_config_descriptor();
    assert!(descriptor.contains("custom_layout_channels=4:1:A:1:B:1:C:3:Sub"));
    let session = OpenJocSession::new(config).expect("custom session");
    let info = session.output_info();
    assert_eq!(info.layout_name, "rust-studio");
    assert_eq!(info.channel_count, 4);
    assert_eq!(info.channel_labels, ["A", "B", "C", "Sub"]);
}

#[test]
fn resampled_lfe_delay_survives_short_input_tail_and_reset() {
    let mut config = BinauralConfig::builtin_generic("5.1");
    config.lfe_policy = BinauralLfePolicy::EqualPowerDualMono;
    let mut state = BinauralState::new(&config, None, None).unwrap();
    state.lfe_delay = openjoc_render::SampleDelay::new(33);
    for _ in 0..2 {
        let mut actual = Vec::new();
        for start in [0, 1] {
            let mut channels = vec![vec![0.0]; 6];
            channels[3][0] = 1.0;
            let block = state
                .render(&RenderedBlock {
                    sample_rate: 48_000,
                    logical_start_sample: start,
                    sample_count: 1,
                    channels,
                })
                .unwrap();
            actual.extend(block.channels[0].iter().copied());
        }
        for block in state.drain_tail(48_000, 2).unwrap() {
            assert_eq!(block.channels[0], block.channels[1]);
            actual.extend(block.channels[0].iter().copied());
        }
        assert!(actual.len() >= 35);
        for (index, sample) in actual.into_iter().enumerate() {
            let expected = if index == 33 || index == 34 {
                std::f64::consts::FRAC_1_SQRT_2
            } else {
                0.0
            };
            assert!((sample - expected).abs() < 1e-12);
        }
        state.reset().unwrap();
    }
}

#[test]
fn builtin_generic_binaural_is_available_without_sofa_bytes() {
    assert_eq!(
        BinauralConfig::builtin_generic("7.1.4").builtin_hrtf,
        BuiltinHrtf::SadieD1Ku100
    );
    let config = OpenJocConfig {
        render_mode: RenderMode::Binaural,
        speaker_layout: "7.1.4".to_owned(),
        binaural: Some(BinauralConfig::builtin_generic("7.1.4")),
        ..OpenJocConfig::default()
    };
    let session = OpenJocSession::new(config).expect("built-in generic HRTF session");
    assert_eq!(session.latency_samples(), QMF_LATENCY_SAMPLES);
    assert!(!session.speaker.common_profile_stereo_enabled);
    let info = session.output_info();
    assert_eq!(info.layout_name, "Binaural stereo");
    assert_eq!(info.channel_labels, ["Left Ear", "Right Ear"]);
}

#[test]
fn external_builtin_asset_constructs_a_binaural_session() {
    let asset = openjoc_sofa::builtin_hrtf_asset_bytes(BuiltinHrtf::SadieD1Ku100)
        .expect("packaged D1 asset");
    let config = OpenJocConfig {
        render_mode: RenderMode::Binaural,
        speaker_layout: "7.1.4".to_owned(),
        binaural: Some(BinauralConfig::builtin(BuiltinHrtf::SadieD1Ku100, "7.1.4")),
        ..OpenJocConfig::default()
    };

    let session = OpenJocSession::new_with_hrtf_asset(config, asset)
        .expect("externally supplied built-in asset");
    assert_eq!(session.output_info().render_mode, RenderMode::Binaural);
}

#[test]
fn external_builtin_asset_rejects_corruption_before_session_creation() {
    let mut asset = openjoc_sofa::builtin_hrtf_asset_bytes(BuiltinHrtf::SadieD1Ku100)
        .expect("packaged D1 asset")
        .to_vec();
    *asset.last_mut().expect("asset payload") ^= 1;
    let config = OpenJocConfig {
        render_mode: RenderMode::Binaural,
        speaker_layout: "7.1.4".to_owned(),
        binaural: Some(BinauralConfig::builtin(BuiltinHrtf::SadieD1Ku100, "7.1.4")),
        ..OpenJocConfig::default()
    };

    assert!(OpenJocSession::new_with_hrtf_asset(config, &asset).is_err());
}

#[test]
fn non_default_built_in_presets_are_valid_session_configurations() {
    let config = OpenJocConfig {
        render_mode: RenderMode::Binaural,
        speaker_layout: "7.1.4".to_owned(),
        binaural: Some(BinauralConfig::builtin(BuiltinHrtf::SadieD2Kemar, "7.1.4")),
        ..OpenJocConfig::default()
    };
    let session = OpenJocSession::new(config).expect("built-in preset session");
    assert_eq!(
        session.output_info().channel_labels,
        ["Left Ear", "Right Ear"]
    );
}

#[test]
fn common_profile_stereo_composition_is_disabled_for_binaural_only() {
    let physical = OpenJocSession::new(OpenJocConfig {
        render_mode: RenderMode::Stereo,
        speaker_layout: "2.0".to_owned(),
        ..OpenJocConfig::default()
    })
    .expect("physical Stereo session");
    assert!(physical.speaker.common_profile_stereo_enabled);

    let binaural = OpenJocSession::new(OpenJocConfig {
        render_mode: RenderMode::Binaural,
        speaker_layout: "2.0".to_owned(),
        binaural: Some(BinauralConfig::builtin_generic("2.0")),
        ..OpenJocConfig::default()
    })
    .expect("virtual-2.0 binaural session");
    assert!(!binaural.speaker.common_profile_stereo_enabled);
}

#[test]
fn effective_config_fingerprint_ignores_non_effective_binaural_speaker_layout() {
    let cli_config = OpenJocConfig {
        render_mode: RenderMode::Binaural,
        speaker_layout: "7.1.4".to_owned(),
        binaural: Some(BinauralConfig::builtin_generic("7.1.4")),
        ..OpenJocConfig::default()
    };
    let gst_config = OpenJocConfig {
        render_mode: RenderMode::Binaural,
        speaker_layout: "5.1".to_owned(),
        binaural: Some(BinauralConfig::builtin_generic("7.1.4")),
        ..OpenJocConfig::default()
    };
    assert_eq!(
        cli_config.effective_config_descriptor(),
        gst_config.effective_config_descriptor()
    );
    assert_eq!(
        cli_config.effective_config_fingerprint(),
        gst_config.effective_config_fingerprint()
    );
}

#[test]
fn access_unit_trace_records_exact_bytes_counts_and_sample_pts() {
    let stream = [
        indexed_syncframe(0, 16, 0x10),
        indexed_syncframe(1, 16, 0x20),
        indexed_syncframe(0, 16, 0x30),
        indexed_syncframe(1, 16, 0x40),
    ]
    .concat();
    let trace = trace_access_units(&stream, Some(1000)).expect("trace access units");
    assert_eq!(trace.len(), 2);
    assert_eq!(trace[0].byte_length, 32);
    assert_eq!(trace[0].pts_samples, Some(1000));
    assert_eq!(trace[0].independent_frame_count, 1);
    assert_eq!(trace[0].dependent_frame_count, 1);
    assert_eq!(trace[1].pts_samples, Some(2536));
    assert_eq!(trace[1].sha256.len(), 64);
    assert_ne!(trace[0].sha256, trace[1].sha256);
}

#[test]
fn invalid_and_pending_lifecycle_is_structured() {
    let mut session = OpenJocSession::new(OpenJocConfig::default()).expect("session");
    assert_eq!(
        session.drain().expect("empty drain"),
        OpenJocStatus::EndOfStream
    );
    assert_eq!(
        session.drain().expect("second drain"),
        OpenJocStatus::EndOfStream
    );
    let error = session
        .push_packet(OpenJocPacket {
            data: &[0x0b],
            pts_samples: None,
            discontinuity: false,
            preroll: false,
        })
        .expect_err("drained session rejects input");
    assert_eq!(error, OpenJocError::AlreadyDrained);
}

#[test]
fn announced_position_queue_reports_the_bound_and_sticky_drops() {
    let fixture = include_bytes!("../tests/fixtures/positions-v1.ec3");
    let mut session = OpenJocSession::new(OpenJocConfig {
        speaker_layout: "7.1.4".to_owned(),
        ..OpenJocConfig::default()
    })
    .unwrap();
    session.enable_object_positions();
    // Use a real decoded position and its span, then prefill the private queue
    // to exercise its actual capacity without decoding 65,536 updates in CI.
    session
        .push_packet(OpenJocPacket {
            data: &fixture[..4096],
            pts_samples: None,
            discontinuity: false,
            preroll: false,
        })
        .unwrap();
    while session.receive_frame().is_some() {}
    assert_eq!(session.object_positions.len(), 2);
    let position = session.object_positions[1];
    session
        .object_positions
        .resize(MAX_PENDING_OBJECT_POSITIONS, position);
    session
        .object_position_presence
        .resize(MAX_PENDING_OBJECT_POSITIONS, true);
    for bytes in fixture[4096..].chunks_exact(4096) {
        session
            .push_packet(OpenJocPacket {
                data: bytes,
                pts_samples: None,
                discontinuity: false,
                preroll: false,
            })
            .unwrap();
        while session.receive_frame().is_some() {}
    }
    let full = session.object_position_status();
    assert_eq!(full.pending_positions, MAX_PENDING_OBJECT_POSITIONS);
    assert_eq!(full.dropped_positions, 1);
    assert_eq!(
        session.object_position_events().count(),
        MAX_PENDING_OBJECT_POSITIONS
    );
    session.clear_object_position_events();
    assert_eq!(session.object_position_status().pending_positions, 0);
    assert_eq!(session.object_position_status().dropped_positions, 1);
    session.try_reset().unwrap();
    let reset = session.object_position_status();
    assert_eq!(reset.stream_epoch, full.stream_epoch + 1);
    assert_eq!(reset.dropped_positions, 0);
    assert!(reset.enabled);
}
