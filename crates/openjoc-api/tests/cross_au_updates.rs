use openjoc_api::{OpenJocConfig, OpenJocPacket, OpenJocSession, OpenJocStatus};

fn bits(out: &mut Vec<u8>, fields: &[(u8, u8)]) {
    for &(value, width) in fields {
        out.extend((0..width).rev().map(|shift| value >> shift & 1));
    }
}

// Keep identical checked-in nonzero compressed audio and one JOC reconstruction row.
// Replace OAMD, match the addbsi complexity to its two slots, and restore frame CRC.
fn packet(index: usize, points: &[(u8, u8, u8)]) -> Vec<u8> {
    packet_with_offset(index, points, 0)
}

fn packet_with_offset(index: usize, points: &[(u8, u8, u8)], offset: u8) -> Vec<u8> {
    packet_with_terminal_inactive(index, points, offset, false)
}

fn packet_with_terminal_inactive(
    index: usize,
    points: &[(u8, u8, u8)],
    offset: u8,
    terminal_inactive: bool,
) -> Vec<u8> {
    let source = include_bytes!("fixtures/joc.lifecycle.ec3");
    let mut frame = source[index * 4096..(index + 1) * 4096].to_vec();
    assert_eq!(frame[9] >> 4, 1);
    frame[9] = (frame[9] & 15) | 0x20; // advertise the two OAMD slots in addbsi

    let aux = openjoc_eac3::extract_auxdata(&frame).unwrap().unwrap();
    let trace = openjoc_emdf::parse_emdf_sync_with_bit_trace(&aux.bytes).unwrap();
    let span = trace.payloads.iter().find(|p| p.payload_id == 11).unwrap();
    let start = frame.len() * 8 - 32 - aux.bit_len + span.payload_body_start_bit;
    let end = start + span.payload_body_end_bit - span.payload_body_start_bit;
    let mut payload = Vec::new();
    // Independent LFE followed by one dynamic object: the ordinary binding profile.
    bits(
        &mut payload,
        &[
            (0, 2),
            (1, 5),
            (1, 1),
            (1, 1),
            (0, 1),
            (u8::from(!points.is_empty()), 4),
        ],
    );
    if !points.is_empty() {
        let mut body = Vec::new();
        bits(&mut body, &[(0, 1)]);
        if offset == 0 {
            bits(&mut body, &[(0, 2)]);
        } else {
            bits(&mut body, &[(2, 2), (offset, 5)]);
        }
        bits(&mut body, &[(u8::try_from(points.len() - 1).unwrap(), 3)]);
        for &(factor, _, ramp) in points {
            bits(&mut body, &[(factor, 6), (ramp, 2)]);
        }
        bits(&mut body, &[(1, 1)]); // no reserved data
        for i in 0..points.len() {
            // Independent LFE, active at 0 dB then reuse, no additional data.
            if i == 0 {
                bits(&mut body, &[(0, 1), (0, 2), (1, 1), (0, 1)]);
            } else {
                bits(&mut body, &[(0, 1), (2, 2), (0, 1)]);
            }
        }
        for (i, &(_, x, _)) in points.iter().enumerate() {
            if terminal_inactive && i + 1 == points.len() {
                bits(&mut body, &[(1, 1), (0, 1)]); // inactive; no properties or extras
                continue;
            }
            bits(&mut body, &[(0, 1)]); // active dynamic object
            if i == 0 {
                bits(&mut body, &[(0, 2), (1, 1)]); // 0 dB, default priority
            } else {
                bits(&mut body, &[(2, 2), (3, 2), (8, 4), (0, 1)]);
            } // reuse gain; change position
            bits(&mut body, &[(x, 6), (0, 6), (1, 1), (15, 4), (0, 1)]);
            if i == 0 {
                bits(&mut body, &[(0, 3), (1, 1), (0, 2), (0, 1)]);
            } // point, room anchor
            bits(&mut body, &[(0, 1), (0, 1)]);
        }
        let len = body.len().div_ceil(8);
        assert!(len <= 16);
        bits(
            &mut payload,
            &[(1, 4), (u8::try_from(len - 1).unwrap(), 4), (0, 1)],
        );
        body.resize(len * 8, 0);
        payload.extend(body);
    }
    assert!(payload.len() <= end - start);
    payload.resize(end - start, 0);
    for (i, bit) in (start..end).zip(payload) {
        let mask = 1 << (7 - i % 8);
        if bit == 1 {
            frame[i / 8] |= mask;
        } else {
            frame[i / 8] &= !mask;
        }
    }
    restore_crc(&mut frame);
    frame
}

fn splice(mut frame: Vec<u8>) -> Vec<u8> {
    let aux = openjoc_eac3::extract_auxdata(&frame).unwrap().unwrap();
    let trace = openjoc_emdf::parse_emdf_sync_with_bit_trace(&aux.bytes).unwrap();
    let joc = trace.payloads.iter().find(|p| p.payload_id == 14).unwrap();
    let seq = frame.len() * 8 - 32 - aux.bit_len + joc.payload_body_start_bit + 20;
    for bit in seq..seq + 10 {
        frame[bit / 8] &= !(1 << (7 - bit % 8));
    }
    restore_crc(&mut frame);
    frame
}

fn restore_crc(frame: &mut [u8]) {
    let crc_end = frame.len() - 2;
    let mut crc = 0u16;
    for &byte in &frame[2..crc_end] {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc & 0x8000 != 0 { 0x8005 } else { 0 };
        }
    }
    frame[crc_end..].copy_from_slice(&crc.to_be_bytes());
}

fn session() -> OpenJocSession {
    OpenJocSession::new(OpenJocConfig {
        speaker_layout: "7.1.4".to_owned(),
        ..OpenJocConfig::default()
    })
    .unwrap()
}

fn push(session: &mut OpenJocSession, data: &[u8]) {
    session
        .push_packet(OpenJocPacket {
            data,
            pts_samples: None,
            discontinuity: false,
            preroll: false,
        })
        .unwrap();
}

fn render(session: &mut OpenJocSession, frames: &[Vec<u8>]) -> Vec<[u32; 12]> {
    let mut pcm = Vec::new();
    let mut receive = |session: &mut OpenJocSession| {
        while let Some(frame) = session.receive_frame() {
            assert_eq!(frame.channel_labels.len(), 12);
            pcm.extend(
                frame
                    .interleaved_f32
                    .chunks_exact(12)
                    .map(|samples| std::array::from_fn(|i| samples[i].to_bits())),
            );
        }
    };
    for data in frames {
        push(session, data);
        receive(session);
    }
    loop {
        let status = session.drain().unwrap();
        receive(session);
        if status == OpenJocStatus::EndOfStream {
            break;
        }
    }
    pcm
}

#[test]
fn cross_au_update_matches_local_routing() {
    for (factor, ramp) in [(60, 0), (48, 0), (60, 1)] {
        let left = packet(0, &[(0, 0, 0)]);
        let blank1 = packet(1, &[]);
        let blank2 = packet(2, &[]);
        let control = render(
            &mut session(),
            &[left.clone(), blank1.clone(), blank2.clone()],
        );
        let local = render(
            &mut session(),
            &[left, packet(1, &[(factor - 48, 62, ramp)]), blank2.clone()],
        );
        let early = render(
            &mut session(),
            &[packet(0, &[(0, 0, 0), (factor, 62, ramp)]), blank1, blank2],
        );
        assert_eq!(early.len(), 3 * 1536 + 32);
        assert_eq!(early, local);
        // Same coordinates, audible JOC and 32-sample output lookahead. With a
        // ramp, its first sample retains the preceding position.
        let changed = usize::from(factor) * 32 + 32 + usize::from(ramp != 0);
        assert_eq!(
            local.iter().zip(&control).position(|(a, b)| a != b),
            Some(changed)
        );
        assert_ne!(control[changed][8], 0); // source TFL
        assert_ne!(local[changed][9], 0); // destination TFR
        assert_eq!(local[changed][3], control[changed][3]); // unrelated LFE
    }
}

#[test]
fn ties_follow_payload_order_and_reset_cancels_old_updates() {
    let early = packet(0, &[(0, 0, 0), (60, 62, 0)]);
    let local_left = packet(1, &[(12, 0, 0)]);
    let blank = packet(2, &[]);
    let unchanged = render(
        &mut session(),
        &[packet(0, &[(0, 0, 0)]), local_left.clone(), blank.clone()],
    );
    assert_eq!(
        render(
            &mut session(),
            &[early.clone(), local_left.clone(), blank.clone()]
        ),
        unchanged
    );
    let restart = [packet(0, &[(0, 0, 0)]), packet(1, &[]), blank];
    let unchanged = render(&mut session(), &restart);
    let mut reused = session();
    push(&mut reused, &early);
    reused.reset();
    assert_eq!(render(&mut reused, &restart), unchanged);
}

#[test]
fn eof_reports_an_announced_update_outside_the_entire_programme() {
    let mut s = session();
    push(&mut s, &packet(0, &[(0, 0, 0), (60, 62, 0)]));
    let err = s.drain().unwrap_err().to_string();
    assert!(err.contains("outside scene at sample 1920"), "{err}");
}

#[test]
fn last_in_range_samples_quantize_into_the_next_au_not_the_linked_gain_tail() {
    for offset in [17, 31] {
        let early = packet_with_offset(0, &[(0, 0, 0), (47, 62, 0)], offset);
        let left = packet_with_offset(0, &[(0, 0, 0)], offset);
        let blank = packet(2, &[]);
        let control = render(
            &mut session(),
            &[left.clone(), packet(1, &[]), blank.clone()],
        );
        let local = render(
            &mut session(),
            &[left, packet(1, &[(0, 62, 0)]), blank.clone()],
        );
        assert_eq!(
            render(&mut session(), &[early.clone(), packet(1, &[]), blank]),
            local
        );
        assert_eq!(
            local.iter().zip(&control).position(|(a, b)| a != b),
            Some(1536 + 32)
        );
        let mut s = session();
        push(&mut s, &early);
        let err = s.drain().unwrap_err().to_string();
        assert!(err.contains("bridge-control event at sample 1536"), "{err}");
    }
}

#[test]
fn in_band_splice_does_not_apply_old_updates_to_a_new_epoch() {
    let splice = splice(packet(1, &[(0, 0, 0)]));
    // Prove this exact splice is supported when there is no outstanding update.
    assert_eq!(
        render(&mut session(), &[packet(0, &[(0, 0, 0)]), splice.clone()]).len(),
        2 * 1536 + 32
    );
    for (first, message) in [
        (
            packet(0, &[(0, 0, 0), (60, 62, 0)]),
            "outside scene at sample 1920",
        ),
        (
            packet_with_offset(0, &[(0, 0, 0), (47, 62, 0)], 17),
            "bridge-control event at sample 1536",
        ),
    ] {
        let mut s = session();
        push(&mut s, &first);
        let err = s
            .push_packet(OpenJocPacket {
                data: &splice,
                pts_samples: None,
                discontinuity: false,
                preroll: false,
            })
            .unwrap_err()
            .to_string();
        assert!(err.contains(message), "{err}");
    }
}

#[test]
fn position_observer_keeps_announcement_time_separate_from_effective_sample() {
    let mut s = session();
    s.enable_object_positions();
    push(&mut s, &packet(0, &[(0, 0, 0), (60, 62, 1)]));
    let observed: Vec<_> = s
        .take_object_positions()
        .into_iter()
        .map(|p| (p.object_index, p.start_sample, p.ramp_samples))
        .collect();
    assert_eq!(observed, [(1, 0, 0), (1, 1920, 512)]);
    push(&mut s, &packet(1, &[]));
    assert_eq!(s.take_object_positions(), vec![]);
}

#[test]
fn observed_positions_and_pcm_survive_discarded_alignment_queue() {
    let frames = [
        packet(0, &[(0, 0, 0), (60, 62, 1)]),
        packet(1, &[]),
        packet(2, &[]),
    ];
    let expected = render(&mut session(), &frames);
    assert!(
        expected
            .iter()
            .flatten()
            .any(|bits| bits & 0x7fff_ffff != 0)
    );

    let mut observed = session();
    observed.enable_object_positions();
    // Observe both announcements before their aligned PCM is available.
    let push_observed = |s: &mut OpenJocSession, data: &[u8]| {
        s.push_packet(OpenJocPacket {
            data,
            pts_samples: None,
            discontinuity: false,
            preroll: false,
        })
        .unwrap()
    };
    assert_eq!(
        push_observed(&mut observed, &frames[0]),
        OpenJocStatus::NeedMoreInput
    );
    assert!(observed.receive_frame().is_none());
    let announcements = observed.take_object_positions();
    assert_eq!(announcements.len(), 2);
    assert_eq!(announcements[0].start_sample, 0);
    assert_eq!(announcements[1].start_sample, 1920);

    assert_eq!(
        push_observed(&mut observed, &frames[1]),
        OpenJocStatus::FrameAvailable
    );
    observed.try_flush().unwrap();
    assert!(observed.receive_frame().is_none());
    assert_eq!(observed.take_object_positions(), vec![]);

    // Flush discards the delayed frame and its queued future position update,
    // while keeping observation enabled for the next presentation.
    assert_eq!(render(&mut observed, &frames), expected);
    let replay = observed.take_object_positions();
    assert_eq!(replay, announcements);
    for (first, repeated) in announcements.iter().zip(&replay) {
        assert_eq!(
            [first.x.to_bits(), first.y.to_bits(), first.z.to_bits()],
            [
                repeated.x.to_bits(),
                repeated.y.to_bits(),
                repeated.z.to_bits()
            ],
        );
    }
    assert!(observed.is_drained());
    assert_eq!(observed.take_object_positions(), vec![]);
}

fn assert_pcm_bits(a: &openjoc_api::OpenJocPcmFrame, b: &openjoc_api::OpenJocPcmFrame) {
    assert_eq!(a, b);
    assert!(
        a.interleaved_f32
            .iter()
            .zip(&b.interleaved_f32)
            .all(|(x, y)| x.to_bits() == y.to_bits())
    );
}

#[test]
fn scene_observer_preserves_source_time_slot_and_pcm() {
    let packets = [packet(0, &[(0, 0, 0), (60, 62, 1)]), packet(1, &[])];
    let mut baseline = session();
    let mut telemetry = session();
    let mut old_observer = session();
    telemetry.enable_object_positions();
    old_observer.enable_object_positions();
    let mut observed = Vec::new();
    for data in &packets {
        push(&mut baseline, data);
        push(&mut telemetry, data);
        push(&mut old_observer, data);
        let expected = old_observer.take_object_positions();
        let records = telemetry.object_position_events().collect::<Vec<_>>();
        assert_eq!(
            records
                .iter()
                .map(|event| event.position)
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            telemetry.object_position_status().pending_positions,
            records.len()
        );
        observed.extend(records);
        telemetry.clear_object_position_events();
        assert!(telemetry.object_position_events().next().is_none());
        while let Some(frame) = baseline.receive_frame() {
            assert_pcm_bits(&telemetry.receive_frame().unwrap(), &frame);
            assert_pcm_bits(&old_observer.receive_frame().unwrap(), &frame);
        }
        assert!(telemetry.receive_frame().is_none());
    }
    assert_eq!(observed.len(), 2);
    assert_eq!(observed[0].position.object_index, 1);
    assert_eq!(observed[1].position.object_index, 1);
    assert_eq!(observed[1].position.start_sample, 1920);
    assert_eq!(observed[1].announcement_sample, 0);
    assert_eq!(observed[1].position.ramp_samples, 512);
    assert_eq!(observed[1].source_object_count, 2);
    assert_eq!(observed[0].topology_epoch, observed[1].topology_epoch);
    baseline.drain().unwrap();
    telemetry.drain().unwrap();
    old_observer.drain().unwrap();
    while let Some(frame) = baseline.receive_frame() {
        assert_pcm_bits(&telemetry.receive_frame().unwrap(), &frame);
        assert_pcm_bits(&old_observer.receive_frame().unwrap(), &frame);
    }
    assert!(telemetry.receive_frame().is_none());
    let initial = telemetry.object_position_status();
    assert_eq!(initial.dropped_positions, 0);
    assert_eq!(initial.unresolved_aus, 0);
    telemetry.try_reset().unwrap();
    let reset = telemetry.object_position_status();
    assert_eq!(reset.stream_epoch, initial.stream_epoch + 1);
    assert_eq!(reset.topology_epoch, 0);
    assert!(reset.enabled);
    assert_eq!(reset.pending_positions, 0);
    assert_eq!(reset.source_object_count, None);
}

#[test]
fn source_position_batches_distinguish_an_in_band_splice_without_renumbering_slots() {
    let mut s = session();
    s.enable_object_positions();
    push(&mut s, &packet(0, &[(0, 0, 0)]));
    while s.receive_frame().is_some() {}
    push(&mut s, &splice(packet(1, &[(0, 62, 0)])));
    let records = s.object_position_events().collect::<Vec<_>>();
    assert_eq!(records.len(), 2);
    assert!(
        records
            .iter()
            .all(|e| e.position.object_index == 1 && e.source_object_count == 2)
    );
    assert_eq!(records[0].announcement_sample, 0);
    assert_eq!(records[1].announcement_sample, 1536);
    assert_eq!(records[1].topology_epoch, records[0].topology_epoch + 1);
    assert_eq!(s.object_position_status().topology_start_sample, 1536);
    let before = s.object_position_status().stream_epoch;
    s.try_flush().unwrap();
    assert_eq!(s.object_position_status().stream_epoch, before + 1);
    assert!(s.object_position_events().next().is_none());
}

#[test]
fn c_abi_position_fixture_is_reproducible() {
    let input = [
        packet(0, &[(0, 0, 0), (60, 62, 1)]),
        packet(1, &[]),
        splice(packet_with_terminal_inactive(2, &[(0, 62, 0)], 0, true)),
    ];
    assert_eq!(input.concat(), include_bytes!("fixtures/positions-v1.ec3"));
}
