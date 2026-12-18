use openjoc_api::{OpenJocConfig, OpenJocPacket, OpenJocSession, Position3, ReferenceScreen};

const NEUTRAL: ReferenceScreen = ReferenceScreen {
    bottom_left: Position3 {
        x: 0.0,
        y: 0.0,
        z: -1.0,
    },
    width: 1.0,
    height: 2.0,
};
const CUSTOM: ReferenceScreen = ReferenceScreen {
    bottom_left: Position3 {
        x: -0.25,
        y: 0.125,
        z: -0.75,
    },
    width: 0.5,
    height: 1.0,
};

// Use the checked-in lifecycle stream for real compressed audio and JOC. Replace
// its bounded OAMD payload with one screen- or room-anchored point: an absolute update,
// followed 32 samples later by reuse of both basic and rendering metadata.
fn packet(index: usize, screen: bool, splice: bool) -> Vec<u8> {
    let source = include_bytes!("fixtures/joc.lifecycle.ec3");
    let mut frame = source[index * 4096..(index + 1) * 4096].to_vec();
    let aux = openjoc_eac3::extract_auxdata(&frame).unwrap().unwrap();
    let trace = openjoc_emdf::parse_emdf_sync_with_bit_trace(&aux.bytes).unwrap();
    let span = trace.payloads.iter().find(|p| p.payload_id == 11).unwrap();
    let start = frame.len() * 8 - 32 - aux.bit_len + span.payload_body_start_bit;
    let end = start + span.payload_body_end_bit - span.payload_body_start_bit;
    let mut bits = Vec::new();
    let mut put = |fields: &[(u8, u8)]| {
        for &(value, width) in fields {
            bits.extend((0..width).rev().map(|shift| value >> shift & 1));
        }
    };
    put(&[(0, 2), (0, 5), (1, 1), (0, 1), (0, 1), (1, 4)]); // one dynamic object, no LFE
    put(&[(1, 4), (9, 4), (0, 1), (0, 1)]); // one ten-byte object element
    put(&[(0, 2), (1, 3), (0, 6), (0, 2), (1, 6), (0, 2), (1, 1)]); // updates at 0 and 32
    put(&[(0, 1), (0, 2), (1, 1)]); // active, 0 dB, default priority
    put(&[(31, 6), (31, 6), (1, 1), (0, 4), (0, 1)]); // (.5, .5, 0), inside the room
    put(&[(0, 3), (1, 1), (0, 2), (u8::from(screen), 1)]); // zones, size, anchor
    if screen {
        put(&[(3, 3), (3, 2)]);
    } // screen factor 1/2, depth exponent 2
    put(&[(0, 1), (0, 1)]); // no channel lock or additional data
    put(&[(0, 1), (2, 2), (2, 2), (0, 1)]); // active, reuse basic/render, no extra data
    assert!(bits.len() <= 23 + 80 && bits.len() <= end - start);
    bits.resize(end - start, 0);
    for (i, bit) in (start..end).zip(bits) {
        let mask = 1 << (7 - i % 8);
        if bit == 1 {
            frame[i / 8] |= mask;
        } else {
            frame[i / 8] &= !mask;
        }
    }
    if splice {
        // TS 103 420 JOC header: sequence_count follows 20 fixed bits.
        let joc = trace.payloads.iter().find(|p| p.payload_id == 14).unwrap();
        let seq = frame.len() * 8 - 32 - aux.bit_len + joc.payload_body_start_bit + 20;
        for i in seq..seq + 10 {
            frame[i / 8] &= !(1 << (7 - i % 8));
        }
    }
    // Restore the E-AC-3 frame CRC after editing the auxiliary bits.
    let crc_end = frame.len() - 2;
    let mut crc = 0_u16;
    for &byte in &frame[2..crc_end] {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc & 0x8000 != 0 { 0x8005 } else { 0 };
        }
    }
    frame[crc_end..].copy_from_slice(&crc.to_be_bytes());
    frame
}

fn push(session: &mut OpenJocSession, data: &[u8]) -> Result<(), openjoc_api::OpenJocError> {
    session.push_packet(OpenJocPacket {
        data,
        pts_samples: None,
        discontinuity: false,
        preroll: false,
    })?;
    while session.receive_frame().is_some() {}
    Ok(())
}

#[test]
fn screen_updates_remain_in_room_coordinates_across_reuse_splice_and_reset() {
    let config = OpenJocConfig::default();
    let frame = packet(0, true, false);
    let missing = |mut session| {
        let error = push(&mut session, &frame).unwrap_err();
        assert!(
            error.to_string().contains("reference-screen geometry"),
            "{error}"
        );
    };
    missing(OpenJocSession::new(config.clone()).unwrap());
    missing(OpenJocSession::new_with_reference_screen(config.clone(), None).unwrap());
    for (geometry, x, z) in [(NEUTRAL, 0.5, 0.0), (CUSTOM, 0.0625, -0.21875)] {
        let mut session =
            OpenJocSession::new_with_reference_screen(config.clone(), Some(geometry)).unwrap();
        session.enable_object_positions();
        for operation in 0..3 {
            if operation == 1 {
                session.flush();
            }
            if operation == 2 {
                session.reset();
            }
            // An explicit sequence-zero splice after ordinary packets resets the
            // reconstruction epoch without a caller reset.
            for (idx, splice) in [(0, false), (1, false), (2, true)] {
                push(&mut session, &packet(idx, true, splice)).unwrap();
                let positions = session.take_object_positions();
                assert_eq!(positions.len(), 2);
                assert_eq!(positions[1].start_sample - positions[0].start_sample, 32);
                for p in positions {
                    assert!(p.active);
                    assert_eq!((p.x, p.y, p.z), (x, 0.5, z));
                }
            }
            session.drain().unwrap();
            while session.receive_frame().is_some() {}
        }
    }
}

#[test]
fn validates_geometry_without_changing_its_existing_domain() {
    let create = |s| OpenJocSession::new_with_reference_screen(OpenJocConfig::default(), Some(s));
    assert!(
        create(ReferenceScreen {
            width: 0.0,
            height: 0.0,
            ..CUSTOM
        })
        .is_ok()
    );
    for bad in [
        ReferenceScreen {
            width: -0.1,
            ..CUSTOM
        },
        ReferenceScreen {
            height: -1.0,
            ..CUSTOM
        },
        ReferenceScreen {
            width: f64::NAN,
            ..CUSTOM
        },
        ReferenceScreen {
            height: f64::INFINITY,
            ..CUSTOM
        },
        ReferenceScreen {
            bottom_left: Position3 {
                x: f64::NEG_INFINITY,
                ..CUSTOM.bottom_left
            },
            ..CUSTOM
        },
        ReferenceScreen {
            bottom_left: Position3 {
                y: f64::NAN,
                ..CUSTOM.bottom_left
            },
            ..CUSTOM
        },
        ReferenceScreen {
            bottom_left: Position3 {
                z: f64::INFINITY,
                ..CUSTOM.bottom_left
            },
            ..CUSTOM
        },
    ] {
        assert!(
            matches!(create(bad),Err(openjoc_api::OpenJocError::InvalidConfig(s)) if s.contains("reference_screen"))
        );
    }
}

#[test]
fn room_audio_is_bit_exact_and_neutral_geometry_is_not_an_implicit_default() {
    let config = OpenJocConfig::default();
    let make = |s| OpenJocSession::new_with_reference_screen(config.clone(), s).unwrap();
    let capture = |mut session: OpenJocSession, anchored| {
        let mut frames = Vec::new();
        let mut bits = Vec::new();
        for i in 0..3 {
            let data = packet(i, anchored, false);
            session
                .push_packet(OpenJocPacket {
                    data: &data,
                    pts_samples: Some(1234 + 1536 * i64::try_from(i).unwrap()),
                    discontinuity: false,
                    preroll: false,
                })
                .unwrap();
            while let Some(mut frame) = session.receive_frame() {
                bits.extend(frame.interleaved_f32.drain(..).map(f32::to_bits));
                frames.push(frame);
            }
        }
        loop {
            let status = session.drain().unwrap();
            while let Some(mut frame) = session.receive_frame() {
                bits.extend(frame.interleaved_f32.drain(..).map(f32::to_bits));
                frames.push(frame);
            }
            if status == openjoc_api::OpenJocStatus::EndOfStream {
                break;
            }
        }
        assert!(bits.iter().any(|b| f32::from_bits(*b).abs() > 0.0));
        (frames, bits)
    };
    let before = capture(OpenJocSession::new(config.clone()).unwrap(), false);
    assert_eq!(capture(make(None), false), before);
    assert_eq!(capture(make(Some(CUSTOM)), false), before);
    assert_eq!(capture(make(Some(NEUTRAL)), true), before);
    assert_eq!(
        make(None).effective_config_fingerprint(),
        config.effective_config_fingerprint()
    );
    assert_ne!(
        make(Some(CUSTOM)).effective_config_fingerprint(),
        make(Some(NEUTRAL)).effective_config_fingerprint()
    );
}

#[cfg(feature = "embedded-builtin-hrtf")]
#[test]
fn static_binaural_uses_virtual_speaker_geometry_for_screen_anchors() {
    use openjoc_api::{BinauralConfig, BuiltinHrtf, RenderMode};
    let cfg = OpenJocConfig {
        render_mode: RenderMode::Binaural,
        binaural: Some(BinauralConfig::builtin(BuiltinHrtf::SadieD1Ku100, "7.1.4")),
        ..OpenJocConfig::default()
    };
    let mut session = OpenJocSession::new_with_reference_screen(cfg, Some(CUSTOM)).unwrap();
    let packet = packet(0, true, false);
    push(&mut session, &packet).unwrap();
    session.drain().unwrap();
    let frame = session.receive_frame().unwrap();
    assert_eq!(frame.channel_labels, ["Left Ear", "Right Ear"]);
    assert!(frame.interleaved_f32.iter().any(|x| x.abs() > 0.0));
}
