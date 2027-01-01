// pattern: Functional Core
use super::support::{emdf_payloads, five_channel_frame, pack, push};
use openjoc_inspect::positions::export_positions;
use std::io::{self, Read};

fn fields(bits: &mut Vec<bool>, pairs: &[(u64, u8)]) {
    for &(value, width) in pairs {
        push(bits, value, width);
    }
}

// One slot: absolute, differential (+1 X), exact same-time reuse, then inactive.
// Last event spills 384 samples into the next AU. The first three are muted.
fn animated() -> Vec<u8> {
    let mut bits = Vec::new();
    fields(&mut bits, &[(0, 2), (0, 5), (1, 1), (0, 1), (0, 1), (1, 4)]); // dynamic only
    let mut body = Vec::new();
    fields(&mut body, &[(0, 1), (0, 2), (3, 3)]); // discard, offset=0, four blocks
    for (factor, ramp) in [(0, 0), (2, 1), (2, 2), (60, 0)] {
        fields(&mut body, &[(factor, 6), (ramp, 2)]);
    }
    fields(
        &mut body,
        &[
            (1, 1), // no reserved data
            (0, 1),
            (1, 2),
            (1, 1), // active, negative infinity, default priority
            (31, 6),
            (15, 6),
            (1, 1),
            (8, 4),
            (0, 1), // absolute, no distance
            (0, 3),
            (0, 1),
            (2, 2),
            (1, 5),
            (7, 5),
            (31, 5), // zones, 3D extent
            (1, 1),
            (3, 3),
            (1, 2),
            (0, 1),
            (0, 1), // screen (0.5,0.5), lock, extras
            (0, 1),
            (2, 2),
            (3, 2),
            (8, 4),
            (1, 1),
            (1, 3),
            (0, 3),
            (0, 3),
            (1, 1),
            (1, 1),
            (0, 1),
            (0, 1), // differential, infinity
            (0, 1),
            (2, 2),
            (2, 2),
            (0, 1), // active, reuse
            (1, 1),
            (0, 1), // inactive, no extras
        ],
    );
    let bytes = body.len().div_ceil(8);
    let n = u64::try_from(bytes - 1).unwrap();
    push(&mut bits, 1, 4);
    if n >= 16 {
        fields(&mut bits, &[(n / 16 - 1, 4), (1, 1)]);
    }
    fields(&mut bits, &[(n % 16, 4), (0, 1)]);
    body.resize(bytes * 8, false);
    bits.extend(body);
    pack(bits)
}

fn frame() -> Vec<u8> {
    let data = animated();
    let emdf = emdf_payloads(&[(11, &data)], false);
    five_channel_frame(Some(&emdf), &[&emdf])
}

#[test]
fn timed_native_updates_include_ties_inactive_gap_and_eof() {
    let f = frame();
    let blank = five_channel_frame(None, &[]);
    let source = [&f[..], &blank, &f].concat();
    let mut rows = vec![];
    let stats = export_positions(source.as_slice(), |row| {
        rows.push(serde_json::to_value(row)?);
        Ok(())
    })
    .unwrap();
    assert_eq!(stats.events, 16);
    assert_eq!(stats.access_units, 3);
    assert_eq!(stats.unresolved_skip_blocks, 0);
    assert_eq!(stats.max_candidate_bytes, 4096);
    let order = rows
        .iter()
        .map(|r| {
            (
                r["sample"].as_u64().unwrap(),
                r["source_order"].as_u64().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        &order[..8],
        &[
            (0, 0),
            (0, 4),
            (64, 1),
            (64, 2),
            (64, 5),
            (64, 6),
            (1920, 3),
            (1920, 7)
        ]
    );
    assert_eq!(
        &order[8..],
        &[
            (3072, 8),
            (3072, 12),
            (3136, 9),
            (3136, 10),
            (3136, 13),
            (3136, 14),
            (4992, 11),
            (4992, 15)
        ]
    );
    assert_eq!(rows[6]["au_index"], 0);
    assert_eq!(rows[15]["au_index"], 2);
    assert_eq!(rows[2]["ramp_duration_samples"], 512);
    assert_eq!(rows[3]["ramp_duration_samples"], 1536);
    for r in [&rows[0], &rows[2], &rows[3]] {
        assert_eq!(r["coordinate_space"], "oamd_screen");
        assert_eq!(r["gain_state"], "mute");
        assert!(r["gain_db"].is_null());
        assert_eq!(r["screen_factor"], 0.5);
        assert_eq!(r["depth_factor"], 0.5);
        assert_eq!(r["width"], 1. / 31.);
        assert_eq!(r["depth"], 7. / 31.);
        assert_eq!(r["height"], 1.);
    }
    assert_eq!(rows[0]["x"], 0.5);
    assert_eq!(rows[2]["x"], 32. / 62.);
    assert_eq!(rows[3]["x"], rows[2]["x"]);
    assert_eq!(rows[3]["distance_kind"], "infinity");
    assert_eq!(rows[6]["active"], false);
    assert_eq!(rows[6]["gain_state"], "unknown");
    assert!(rows[6]["x"].is_null());
}

struct Repeats {
    frame: Vec<u8>,
    offset: usize,
    remaining: usize,
}
impl Read for Repeats {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf
            .len()
            .min(self.remaining)
            .min(self.frame.len() - self.offset);
        buf[..n].copy_from_slice(&self.frame[self.offset..self.offset + n]);
        self.offset = (self.offset + n) % self.frame.len();
        self.remaining -= n;
        Ok(n)
    }
}

#[test]
fn retention_does_not_grow_with_stream_duration() {
    for count in [8_usize, 512] {
        let frame = frame();
        let remaining = frame.len() * count;
        let mut last = None;
        let stats = export_positions(
            Repeats {
                frame,
                offset: 0,
                remaining,
            },
            |r| {
                assert!(last.is_none_or(|k| k < (r.sample, r.source_order)));
                last = Some((r.sample, r.source_order));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(stats.access_units, count as u64);
        assert_eq!(stats.events, 8 * count as u64);
        assert_eq!(stats.max_candidate_bytes, 4096);
        assert_eq!(stats.max_pending_events, 10);
    }
}

#[test]
fn incomplete_stream_invalid_metadata_and_sink_errors_are_explicit() {
    let f = frame();
    let bad = emdf_payloads(&[(11, &[])], false);
    assert!(export_positions(&f[..f.len() - 3], |_| Ok(())).is_err());
    assert!(export_positions(five_channel_frame(Some(&bad), &[]).as_slice(), |_| Ok(())).is_err());
    let error =
        export_positions(f.as_slice(), |_| Err(io::ErrorKind::BrokenPipe.into())).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
}

#[test]
fn later_short_syncframe_has_its_own_clock_and_dependent_does_not_advance_it() {
    use super::support::{emdf_payloads_with_offset, short_mono_frame_with_options as short};
    let emdf = emdf_payloads_with_offset(&[(11, &animated())], false, Some(100));
    let source = [
        short(0, 3, true, None, None, None),
        short(1, 3, false, Some(0x100), None, None),
        short(0, 3, false, None, None, None),
        short(1, 3, false, Some(0x100), None, Some(&emdf)),
    ]
    .concat();
    let mut samples = vec![];
    export_positions(source.as_slice(), |r| {
        samples.push(r.sample);
        Ok(())
    })
    .unwrap();
    assert_eq!(samples, [868, 932, 932, 2788]); // 3*256 + explicit EMDF 100 + OAMD start
}

#[test]
fn topology_epoch_distinguishes_bed_isf_lfe_from_free_slots() {
    // Mixed programme: centre and LFE bed, four ISF slots, no dynamic slot.
    let mut bits = vec![];
    fields(
        &mut bits,
        &[
            (0, 2),
            (5, 5),
            (0, 1),
            (12, 4),
            (0, 1),
            (0, 1),
            (0, 1),
            (1, 1),
            ((1 << 7) | (1 << 8), 10),
            (0, 3),
            (0, 1),
            (1, 4),
        ],
    );
    let mut body = vec![];
    fields(&mut body, &[(0, 1), (0, 2), (0, 3), (0, 6), (0, 2), (1, 1)]);
    for _ in 0..6 {
        fields(&mut body, &[(0, 1), (0, 2), (1, 1), (0, 1)]);
    } // active, 0dB, default priority, no extras
    let bytes = body.len().div_ceil(8);
    fields(
        &mut bits,
        &[(1, 4), (u64::try_from(bytes - 1).unwrap(), 4), (0, 1)],
    );
    body.resize(bytes * 8, false);
    bits.extend(body);
    let static_data = emdf_payloads(&[(11, &pack(bits))], false);
    let stream = [five_channel_frame(Some(&static_data), &[]), frame()].concat();
    let mut rows = vec![];
    let stats = export_positions(stream.as_slice(), |r| {
        rows.push(serde_json::to_value(r)?);
        Ok(())
    })
    .unwrap();
    assert_eq!(stats.topology_changes, 1);
    assert_eq!(rows[0]["object_kind"], "lfe");
    assert_eq!(rows[0]["anchor_label"], "RcLfe");
    assert_eq!(rows[1]["object_kind"], "bed");
    assert_eq!(rows[1]["anchor_label"], "RcC");
    assert_eq!(rows[2]["object_kind"], "isf");
    assert_eq!(rows[2]["anchor_label"], "Middle:1");
    for r in &rows[..6] {
        assert_eq!(r["gain_db"], 0);
        assert_eq!(r["topology_epoch"], 0);
        assert!(r["x"].is_null());
        assert!(r["width"].is_null());
    }
    assert_eq!(rows[6]["topology_epoch"], 1);
}

#[test]
fn inspection_uses_carrier_clock_without_changing_tie_aggregation() {
    use super::support::{emdf_payloads_with_offset, short_mono_frame_with_options as short};
    for (offset, rate_bits, rate) in [(100, 0, 48_000), (1999, 1, 44_100)] {
        let emdf = emdf_payloads_with_offset(&[(11, &animated())], false, Some(offset));
        let mut frames = [
            short(0, 3, true, None, None, None),
            short(1, 3, false, Some(0x100), None, None),
            short(0, 3, false, None, None, None),
            short(1, 3, false, Some(0x100), None, Some(&emdf)),
        ];
        for frame in &mut frames {
            frame[4] = (frame[4] & 0x3f) | (rate_bits << 6);
        }
        let source = frames.concat();
        let mut events = Vec::new();
        export_positions(source.as_slice(), |row| {
            events.push(row.sample);
            Ok(())
        })
        .unwrap();
        let report = openjoc_inspect::inspect_reader(
            source.as_slice(),
            openjoc_inspect::InspectionOptions::default(),
        );
        let first = report.scene.first_change.unwrap();
        let last = report.scene.last_change.unwrap();
        let origin = 768 + u64::from(offset);
        assert_eq!(events, [origin, origin + 64, origin + 64, origin + 1920]);
        assert_eq!(first.sample, origin + 64);
        assert_eq!(first.au, 0);
        assert_eq!(last.sample, origin + 1920);
        assert!(
            (first.seconds - f64::from(u32::try_from(first.sample).unwrap()) / f64::from(rate))
                .abs()
                < 1e-12
        );
        assert_eq!(report.scene.metadata_update_count, 3);
    }
}

#[test]
fn late_change_becomes_visible_on_a_blank_au_and_cannot_cross_a_live_reset() {
    use openjoc_inspect::LiveInspectionObserver;
    let data = animated();
    let emdf = super::support::emdf_payloads_with_offset(&[(11, &data)], false, Some(1999));
    let first = five_channel_frame(Some(&emdf), &[]);
    let blank = five_channel_frame(None, &[]);
    let observe = |obs: &mut LiveInspectionObserver, frame: &[u8], n: u32| {
        let ix = openjoc_eac3::index_syncframes(frame).unwrap();
        obs.observe_access_unit(frame, &ix, 48_000, f64::from(n) * 0.032, u64::from(n));
    };
    let mut obs = LiveInspectionObserver::new();
    observe(&mut obs, &first, 0);
    assert!(obs.snapshot().first_observed_metadata_change.is_none());
    observe(&mut obs, &blank, 1);
    assert_eq!(
        obs.snapshot()
            .first_observed_metadata_change
            .unwrap()
            .sample,
        2063
    );
    obs.reset_for_discontinuity();
    observe(&mut obs, &first, 0);
    obs.reset_for_discontinuity();
    observe(&mut obs, &blank, 0);
    observe(&mut obs, &blank, 1);
    assert!(obs.snapshot().first_observed_metadata_change.is_none());
}

#[test]
fn complete_au_position_sink_matches_standalone_and_stays_bounded() {
    use openjoc_container::RawEac3AccessUnitReader;
    use openjoc_inspect::positions::PositionEventStream;
    let active = frame();
    let blank = five_channel_frame(None, &[]);
    let source = [active.as_slice(), blank.as_slice()].concat().repeat(32);
    let mut independent = Vec::new();
    let a = export_positions(source.as_slice(), |r| {
        serde_json::to_writer(&mut independent, r)?;
        independent.push(b'\n');
        Ok(())
    })
    .unwrap();
    let mut from_decoder = Vec::new();
    let mut state = PositionEventStream::default();
    let mut reader = RawEac3AccessUnitReader::new(source.as_slice(), 4096);
    let mut emit = |r: &openjoc_inspect::positions::PositionEvent| {
        serde_json::to_writer(&mut from_decoder, r)?;
        from_decoder.push(b'\n');
        Ok(())
    };
    while let Some(au) = reader.next_access_unit().unwrap() {
        state.push(&au.bytes, &au.frames, &mut emit).unwrap();
    }
    let b = state.finish(&mut emit).unwrap();
    assert_eq!(a.events, b.events);
    assert_eq!(a.access_units, 64);
    assert_eq!(a.max_pending_events, b.max_pending_events);
    assert!(a.max_pending_events < a.events as usize / 8);
    assert_eq!(a.opaque_elements, b.opaque_elements);
    assert_eq!(a.unresolved_skip_blocks, b.unresolved_skip_blocks);
    assert_eq!(a.topology_changes, b.topology_changes);
    assert_eq!(independent, from_decoder);
}
