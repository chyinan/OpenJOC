// pattern: Imperative Shell
//! Streaming object updates from raw E-AC-3. No audio decoder or renderer is constructed.

use crate::reader::visit_raw_candidates;
use openjoc_eac3::{self as eac3, StreamType, SyncframeIndexEntry};
use openjoc_emdf::CarrierClassification;
use openjoc_oamd::{
    Distance, Gain, OamdDecoderConfig, OamdElement, OamdParseProfile, ObjectAnchor, ObjectUpdate,
    SpeakerLabel, parse_oamd_payload_with_config, parse_oamd_payload_with_profile,
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fmt::Display,
    io::{self, Read},
};

/// Schema 1: one resolved object slot at one source metadata block (not a rendered frame).
#[derive(Debug, Serialize)]
pub struct PositionEvent {
    pub schema_version: u8,
    pub au_index: u64,
    pub source_order: u64,
    pub sample: u64,
    pub sample_rate_hz: u32,
    pub ramp_duration_samples: u16,
    pub object_index: usize,
    pub topology_epoch: u64,
    pub object_kind: &'static str,
    pub anchor_label: Option<String>,
    pub active: bool,
    pub coordinate_space: Option<&'static str>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub z: Option<f64>,
    pub gain_state: &'static str,
    pub gain_db: Option<i16>,
    pub width: Option<f64>,
    pub depth: Option<f64>,
    pub height: Option<f64>,
    pub screen_anchor: Option<bool>,
    pub screen_factor: Option<f64>,
    pub depth_factor: Option<f64>,
    pub distance_kind: Option<&'static str>,
    pub distance_factor: Option<f64>,
}

/// Retention and uncertainty counters, never a trajectory or per-AU log.
#[derive(Debug, Default)]
pub struct PositionExportStats {
    pub access_units: u64,
    pub events: u64,
    pub max_candidate_bytes: usize,
    pub max_pending_events: usize,
    pub unresolved_skip_blocks: u64,
    pub opaque_elements: u64,
    pub topology_changes: u64,
}

fn invalid(message: impl Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

/// Bounded position event stream fed complete, source-ordered raw access units.
/// This is the same event state used by the standalone export.
#[derive(Default)]
pub struct PositionEventStream {
    sample: u64,
    rate: Option<u32>,
    // Monotonic source_order breaks ties without dropping coincident same-slot updates.
    pending: BTreeMap<(u64, u64), PositionEvent>,
    anchors: Option<Vec<ObjectAnchor>>,
    stats: PositionExportStats,
}

impl PositionEventStream {
    fn carrier(
        &mut self,
        carrier: CarrierClassification,
        programme: u8,
        frame_offset: u16,
        rate: u32,
    ) -> io::Result<()> {
        let parsed = match carrier {
            CarrierClassification::NonEmdf => return Ok(()),
            CarrierClassification::Parsed(parsed) => parsed,
            CarrierClassification::Malformed(error) => return Err(invalid(error)),
            CarrierClassification::TrailingData { .. } => {
                return Err(invalid("trailing EMDF carrier data"));
            }
        };
        for p in parsed.container.payloads {
            if p.id != openjoc_oamd::OAMD_PAYLOAD_ID {
                continue;
            }
            if programme != 0 {
                return Err(invalid("OAMD outside programme 0 is not supported"));
            }
            let config = OamdDecoderConfig::default();
            let payload = parse_oamd_payload_with_config(&p.data, config)
                .or_else(|_| {
                    parse_oamd_payload_with_profile(
                        &p.data,
                        config,
                        OamdParseProfile::ObservedVendorCompat,
                        p.id,
                    )
                })
                .map_err(invalid)?;
            let anchors = payload.prefix.object_anchors().map_err(invalid)?;
            if self.anchors.as_ref().is_some_and(|old| *old != anchors) {
                self.stats.topology_changes += 1;
            }
            let anchors = self.anchors.insert(anchors);
            // Parser has already resolved reuse, differential codes and ID 5 precision.
            for element in payload.elements {
                match element.element {
                    OamdElement::Objects(objects) => {
                        for (index, (updates, anchor)) in
                            objects.objects.iter().zip(anchors.iter()).enumerate()
                        {
                            for (timing, update) in objects.timing.blocks.iter().zip(updates) {
                                let sample = self
                                    .sample
                                    .checked_add(
                                        u64::from(frame_offset)
                                            + u64::from(p.config.sample_offset.unwrap_or(0))
                                            + u64::from(timing.start_sample),
                                    )
                                    .ok_or_else(|| invalid("source sample overflow"))?;
                                let order = self.stats.events;
                                self.stats.events = order
                                    .checked_add(1)
                                    .ok_or_else(|| invalid("event count overflow"))?;
                                let event = PositionEvent::new(
                                    self.stats.access_units,
                                    order,
                                    sample,
                                    rate,
                                    timing.ramp_duration,
                                    self.stats.topology_changes,
                                    index,
                                    *anchor,
                                    update,
                                );
                                self.pending.insert((sample, order), event);
                            }
                        }
                    }
                    OamdElement::OpaqueObservedKnownElement(_) | OamdElement::Unknown(_) => {
                        self.stats.opaque_elements += 1;
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn push_candidate(&mut self, bytes: &[u8], frames: &[SyncframeIndexEntry]) -> io::Result<()> {
        // The standalone reader bounds its candidates. Admit the same
        // domain when a caller supplies a pre-framed AU.
        if frames.len() > 72 || bytes.len() > 72 * 4096 {
            return Err(invalid("Programme candidate exceeds supported AU bound"));
        }
        let mut next = 0usize;
        for entry in frames {
            if entry.offset != next || entry.header.frame_size > 4096 {
                return Err(invalid("invalid raw position AU frame extent"));
            }
            next = next
                .checked_add(entry.header.frame_size)
                .ok_or_else(|| invalid("raw position AU extent overflow"))?;
        }
        if next != bytes.len() {
            return Err(invalid("invalid raw position AU byte extent"));
        }
        let units = eac3::group_access_units(frames).map_err(invalid)?;
        let [unit] = units.as_slice() else {
            return Err(invalid("invalid programme AU grouping"));
        };
        eac3::validate_short_access_unit_convsync(bytes, frames, *unit).map_err(invalid)?;
        if self
            .rate
            .replace(unit.sample_rate)
            .is_some_and(|prior| prior != unit.sample_rate)
        {
            return Err(invalid(
                "source sample rate changed; split the stream at this discontinuity",
            ));
        }
        self.stats.max_candidate_bytes = self.stats.max_candidate_bytes.max(bytes.len());
        let mut programme = 0;
        let (mut frame_offset, mut next_frame_offset) = (0_u16, 0_u16);
        for entry in frames {
            let f = &bytes[entry.offset..entry.offset + entry.header.frame_size];
            eac3::parse_bsi(f).map_err(invalid)?;
            if entry.header.stream_type != StreamType::Dependent {
                programme = entry.header.substream_id;
                if programme == 0 {
                    // Annex H timing is relative to the carrier syncframe; dependent
                    // components of this time slice do not advance the programme clock.
                    frame_offset = next_frame_offset;
                    next_frame_offset += u16::from(entry.header.audio_blocks) * 256;
                }
            }
            // Physical source order: audio-block fields first, then frame-end auxiliary data.
            let skip = eac3::inspect_skip_field_carriers(f);
            for (_, classification) in skip.carriers() {
                self.carrier(classification, programme, frame_offset, unit.sample_rate)?;
            }
            self.stats.unresolved_skip_blocks += match skip.traversal {
                Ok(report) => report.unresolved_blocks as u64,
                Err(_) => u64::from(entry.header.audio_blocks),
            };
            if let Some(aux) = eac3::classify_aux_emdf(f).map_err(invalid)? {
                self.carrier(aux, programme, frame_offset, unit.sample_rate)?;
            }
        }
        self.stats.max_pending_events = self.stats.max_pending_events.max(self.pending.len());
        self.sample = self
            .sample
            .checked_add(u64::from(unit.samples))
            .ok_or_else(|| invalid("source sample overflow"))?;
        self.stats.access_units += 1;
        Ok(())
    }

    fn flush(
        &mut self,
        before: Option<u64>,
        emit: &mut impl FnMut(&PositionEvent) -> io::Result<()>,
    ) -> io::Result<()> {
        while self
            .pending
            .first_key_value()
            .is_some_and(|((sample, _), _)| before.is_none_or(|limit| *sample < limit))
        {
            let (_, event) = self.pending.pop_first().expect("first entry exists");
            emit(&event)?;
        }
        Ok(())
    }
}

impl PositionEventStream {
    /// Accept a complete raw AU with AU-relative frame offsets, in source order.
    /// Emits all events before the next AU boundary, retaining coincident and
    /// future events with their physical source order.
    pub fn push(
        &mut self,
        bytes: &[u8],
        frames: &[SyncframeIndexEntry],
        mut emit: impl FnMut(&PositionEvent) -> io::Result<()>,
    ) -> io::Result<()> {
        self.push_candidate(bytes, frames)
            .map_err(|e| invalid(format!("AU {}: {e}", self.stats.access_units)))?;
        self.flush(Some(self.sample), &mut emit)
    }

    /// Flush the final pending events at exact EOF.
    pub fn finish(
        mut self,
        mut emit: impl FnMut(&PositionEvent) -> io::Result<()>,
    ) -> io::Result<PositionExportStats> {
        if self.stats.access_units == 0 {
            return Err(invalid("empty raw E-AC-3 input"));
        }
        self.flush(None, &mut emit)?;
        Ok(self.stats)
    }
}

/// Streams parser-resolved native coordinates; never projects them into a reference screen or room.
/// `emit` is called synchronously in (sample, source_order) order; I/O errors stop the reader.
pub fn export_positions(
    reader: impl Read,
    mut emit: impl FnMut(&PositionEvent) -> io::Result<()>,
) -> io::Result<PositionExportStats> {
    let mut state = PositionEventStream::default();
    let failure =
        visit_raw_candidates(reader, |bytes, frames| state.push(bytes, frames, &mut emit))?;
    if let Some((message, _)) = failure {
        return Err(invalid(format!(
            "after {} complete AUs: {message}",
            state.stats.access_units
        )));
    }
    state.finish(emit)
}

impl PositionEvent {
    #[allow(clippy::too_many_arguments)]
    fn new(
        au_index: u64,
        source_order: u64,
        sample: u64,
        sample_rate_hz: u32,
        ramp_duration_samples: u16,
        topology_epoch: u64,
        object_index: usize,
        anchor: ObjectAnchor,
        update: &ObjectUpdate,
    ) -> Self {
        let (object_kind, anchor_label) = match anchor {
            ObjectAnchor::Dynamic => ("dynamic", None),
            ObjectAnchor::Speaker(s) => (
                if matches!(s, SpeakerLabel::RcLfe | SpeakerLabel::RcLfe2) {
                    "lfe"
                } else {
                    "bed"
                },
                Some(format!("{s:?}")),
            ),
            ObjectAnchor::IntermediateSpatial(label) => {
                ("isf", Some(format!("{:?}:{}", label.ring, label.index)))
            }
        };
        let render = (update.active && anchor == ObjectAnchor::Dynamic).then_some(update.render);
        let (gain_state, gain_db) = match update.active.then_some(update.basic.gain) {
            None => ("unknown", None),
            Some(Gain::NegativeInfinity) => ("mute", None),
            Some(Gain::Decibels(db)) => ("db", Some(db)),
        };
        let (distance_kind, distance_factor) = match render.map(|r| r.distance) {
            None => (None, None),
            Some(Distance::InsideRoom) => (Some("inside_room"), None),
            Some(Distance::Finite(factor)) => (Some("finite"), Some(factor)),
            Some(Distance::Infinity) => (Some("infinity"), None),
        };
        Self {
            schema_version: 1,
            au_index,
            source_order,
            sample,
            sample_rate_hz,
            ramp_duration_samples,
            topology_epoch,
            object_index,
            object_kind,
            anchor_label,
            active: update.active,
            coordinate_space: render.map(|r| {
                if r.screen_anchor {
                    "oamd_screen"
                } else {
                    "oamd_room"
                }
            }),
            x: render.map(|r| r.position.x),
            y: render.map(|r| r.position.y),
            z: render.map(|r| r.position.z),
            gain_state,
            gain_db,
            width: render.map(|r| r.size.width),
            depth: render.map(|r| r.size.depth),
            height: render.map(|r| r.size.height),
            screen_anchor: render.map(|r| r.screen_anchor),
            screen_factor: render.filter(|r| r.screen_anchor).map(|r| r.screen_factor),
            depth_factor: render.filter(|r| r.screen_anchor).map(|r| r.depth_factor),
            distance_kind,
            distance_factor,
        }
    }
}
