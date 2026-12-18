//! Causal PCM and OAMD adaptation for the Flat7 point renderer.

use crate::OpenJocError;
use openjoc_eac3::ChannelLocation;
use openjoc_joc::FLAT7_QMF_LATENCY_SAMPLES;
use openjoc_render::{
    CartesianPosition, FLAT7_POINT_CHANNEL_IDENTITIES, Flat7PointEvent, Flat7PointPanning,
    Flat7PointRenderer, Flat7PointRows, SampleDelay, flat7_point_channel_index,
    flat7_point_leaves_silent,
};
#[cfg(test)]
use openjoc_scene::SpeakerLayoutPreset;
use openjoc_scene::{
    DecodedPayloadFrame, MetadataUpdate, Position, SpeakerLabel, SpeakerLayout,
    metadata_updates_for_frame,
};

#[derive(Debug)]
pub(super) struct Flat7Speaker {
    renderer: Flat7PointRenderer,
    phase_requested: bool,
    lfe: SampleDelay,
    bed: Vec<SampleDelay>,
    row_delays: Vec<SampleDelay>,
}

impl Default for Flat7Speaker {
    fn default() -> Self {
        Self::new(Flat7PointRows::FullBed, FLAT7_QMF_LATENCY_SAMPLES, false)
    }
}

impl Flat7Speaker {
    /// Creates the presentation for the given speaker row set and latency.
    ///
    /// `latency` is the frame's own filterbank latency: the base LFE and the
    /// base bed wait for it, while the reconstruction rows already carry the
    /// QMF round trip and only need the remaining carrier displacement.
    pub(super) fn new(rows: Flat7PointRows, latency: usize, phase_requested: bool) -> Self {
        Self {
            phase_requested,
            renderer: match rows {
                Flat7PointRows::FullBed => Flat7PointRenderer::new(),
                Flat7PointRows::WithoutRearRow => Flat7PointRenderer::without_rear_row(),
                Flat7PointRows::FrontOnly => Flat7PointRenderer::front_only(),
            },
            lfe: SampleDelay::new(latency),
            bed: (0..FLAT7_POINT_CHANNEL_IDENTITIES.len())
                .map(|_| SampleDelay::new(latency))
                .collect(),
            // The reconstruction rows already arrive aligned with each other;
            // only the base LFE waits for the filterbank latency.
            row_delays: (0..15).map(|_| SampleDelay::new(0)).collect(),
        }
    }
}

/// Decodes the scoped Flat7 point presentation for one access unit.
///
/// Returns `None` when the access unit does not carry the single point update
/// per lane that the presentation is defined for.
pub(super) fn point_event(
    frame: &DecodedPayloadFrame,
    reference_screen: Option<openjoc_oamd::ReferenceScreen>,
) -> Option<Flat7PointEvent> {
    let updates = metadata_updates_for_frame(
        &frame.oamd,
        frame.sample_range.start_sample,
        reference_screen,
    )
    .ok()?;
    let (start_sample, positions) = point_positions(&updates)?;
    Some(Flat7PointEvent {
        start_sample,
        positions,
    })
}

/// The admitted metadata form: one update per lane sharing one ramp, no
/// divergence, size, channel lock, or gain trim.
fn point_positions(updates: &[MetadataUpdate]) -> Option<(usize, [CartesianPosition; 15])> {
    let [first, rest @ ..] = updates else {
        return None;
    };
    if rest.len() != 15 || first.position != Position::Speaker(SpeakerLabel::RcLfe) {
        return None;
    }
    let mut positions = [CartesianPosition::new(0.0, 0.0, 0.0); 15];
    for (i, update) in updates.iter().enumerate() {
        if update.object_id as usize != i
            || update.start_sample != first.start_sample
            || update.ramp_duration != 1536
            || !update.active
            || update.gain_db != Some(0.0)
            || update.channel_lock
            || update.divergence != 0.0
            || update.trim_disabled
            || update.size.width != 0.0
            || update.size.depth != 0.0
            || update.size.height != 0.0
        {
            return None;
        }
        if i != 0 {
            // This admission contract is for room-anchored point lanes, not
            // general screen anchors (even when their geometry is known).
            let Position::Room(position) = update.position else {
                return None;
            };
            positions[i - 1] = CartesianPosition::new(position.x, position.y, position.z);
        }
    }
    Some((usize::try_from(first.start_sample).ok()?, positions))
}

impl Flat7Speaker {
    /// Renders one causal access unit in
    /// [`openjoc_render::FLAT7_POINT_CHANNEL_IDENTITIES`] order.
    pub(super) fn render(
        &mut self,
        rows: &[Vec<f64>],
        quadrature_rows: &[Vec<f64>],
        lfe: &[f64],
        bed_source: &[Vec<f64>],
        locations: &[ChannelLocation],
        event: &Flat7PointEvent,
    ) -> Result<Vec<Vec<f64>>, OpenJocError> {
        if rows.len() != 15 || lfe.len() != 1536 || rows.iter().any(|row| row.len() != lfe.len()) {
            return Err(OpenJocError::Render(
                "invalid Flat7 causal speaker frame".into(),
            ));
        }
        if !quadrature_rows.is_empty()
            && (quadrature_rows.len() != rows.len()
                || quadrature_rows.iter().any(|row| row.len() != lfe.len()))
        {
            return Err(OpenJocError::Render(
                "invalid quadrature rows for the Flat7 point presentation".into(),
            ));
        }
        if bed_source.len() != locations.len() || bed_source.iter().any(|ch| ch.len() != lfe.len())
        {
            return Err(OpenJocError::Render(
                "invalid base bed for the Flat7 point presentation".into(),
            ));
        }
        // The rows already carry the QMF round trip, so only the remaining
        // carrier displacement is added here; the base LFE and the base bed
        // need the whole filterbank latency.
        let Self {
            renderer,
            lfe: lfe_delay,
            bed: bed_delays,
            row_delays,
            ..
        } = self;
        let bed_index: Vec<Option<usize>> = locations
            .iter()
            .map(|location| bed_channel(*location))
            .collect();
        let mut bed = vec![[0.0_f32; FLAT7_POINT_CHANNEL_IDENTITIES.len()]; lfe.len()];
        for (channel, index) in bed_source.iter().zip(&bed_index) {
            let Some(index) = *index else { continue };
            let delay = &mut bed_delays[index];
            for (frame, sample) in bed.iter_mut().zip(channel.iter()) {
                frame[index] = delay.process_sample(*sample) as f32;
            }
        }
        let input: Vec<_> = lfe
            .iter()
            .enumerate()
            .map(|(i, &sample)| {
                let mut lanes = [0.0; 16];
                lanes[0] = lfe_delay.process_sample(sample) as f32;
                for (lane, (row, delay)) in lanes[1..]
                    .iter_mut()
                    .zip(rows.iter().zip(row_delays.iter_mut()))
                {
                    *lane = delay.process_sample(row[i]) as f32;
                }
                lanes
            })
            .collect();
        let quadrature = (!quadrature_rows.is_empty()).then(|| {
            lfe.iter()
                .enumerate()
                .map(|(i, _)| {
                    let mut lanes = [0.0; 16];
                    for (lane, row) in lanes[1..].iter_mut().zip(quadrature_rows) {
                        *lane = row[i] as f32;
                    }
                    lanes
                })
                .collect::<Vec<_>>()
        });
        // Experimental switch: render with the fitted phase matrix so its
        // weighting can be calibrated against the conformance fixtures.
        // The fitted weighting fixes one object-lane-to-speaker map. It holds
        // on the stream it was fitted for, but on a different phase-signaled
        // music stream it left the front right and centre channels 8 to 10 dB
        // below the core and raised the surround pair by 3 to 4 dB, while
        // bed-plane placement stayed within 0.2 dB of the core on every
        // channel. The profile is therefore opt-in: set
        // OPENJOC_POINT_PANNING=phase to select it.
        if quadrature.is_some() && self.phase_requested {
            renderer.set_panning(Flat7PointPanning::ObservedPhaseMatrix);
            let read = |name: &str, fallback: f32| {
                std::env::var(name)
                    .ok()
                    .and_then(|value| value.parse::<f32>().ok())
                    .unwrap_or(fallback)
            };
            renderer.set_panning_scales(
                read("OPENJOC_POINT_SCALE_FRONT", 2.0),
                read("OPENJOC_POINT_SCALE_SURROUND", 2.25),
            );
        }
        let output = renderer
            .render_access_unit_split(&input, quadrature.as_deref(), Some(&bed), Some(event))
            .map_err(|error| OpenJocError::Render(error.to_string()))?;
        let mut channels =
            vec![Vec::with_capacity(output.len()); FLAT7_POINT_CHANNEL_IDENTITIES.len()];
        for frame in output {
            for (channel, sample) in channels.iter_mut().zip(frame) {
                channel.push(f64::from(sample));
            }
        }
        Ok(channels)
    }
}

/// Whether the environment asks for the fitted phase-matrix panning. Bed-plane
/// placement is the default for every stream; only the exact value `phase`
/// selects the experimental profile.
pub(super) fn phase_panning_requested(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|value| value == "phase")
}

/// Maps a base channel identity onto the renderer bed channel.
fn bed_channel(location: ChannelLocation) -> Option<usize> {
    match location {
        ChannelLocation::Left => flat7_point_channel_index("FL"),
        ChannelLocation::Right => flat7_point_channel_index("FR"),
        ChannelLocation::Centre => flat7_point_channel_index("FC"),
        ChannelLocation::LeftSurround => flat7_point_channel_index("Ls"),
        ChannelLocation::RightSurround => flat7_point_channel_index("Rs"),
        ChannelLocation::LeftBack => flat7_point_channel_index("Lb"),
        ChannelLocation::RightBack => flat7_point_channel_index("Rb"),
        ChannelLocation::Lfe(_)
        | ChannelLocation::TopFrontLeft
        | ChannelLocation::TopFrontRight
        | ChannelLocation::Other(_) => None,
    }
}

/// Speaker-row plan for one layout.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PointLayout {
    /// Output channel to renderer channel, with `None` for silent extras.
    pub order: Vec<Option<usize>>,
    /// Speaker rows the presentation renders into.
    pub rows: Flat7PointRows,
}

/// Plans the point presentation for `layout`.
///
/// OpenJOC renders objects for every layout it can address: layouts that keep
/// the rear pair get the full three-row presentation, and layouts that only
/// carry a side pair fold rear positions into it. Layouts without a side pair,
/// or with identities the presentation does not own, are refused.
pub(super) fn point_layout(layout: &SpeakerLayout) -> Option<PointLayout> {
    let channels = layout.spatial().channels();
    // The 22.2 preset carries the seven floor positions the presentation can
    // address plus two LFE and fifteen further speakers. Route the presentation
    // onto the matching floor speakers and leave the rest silent, instead of
    // letting the general bridge distribute the same objects over speakers the
    // stream never addresses.
    if layout.is_system_h() {
        let mut order = Vec::with_capacity(channels.len());
        let mut seen = [false; FLAT7_POINT_CHANNEL_IDENTITIES.len()];
        for channel in channels {
            let index = match channel.identity.as_str() {
                "FL" => Some(0),
                "FR" => Some(1),
                "FC" => Some(2),
                "LFE1" => Some(3),
                "SiL" => Some(4),
                "SiR" => Some(5),
                "BL" => Some(6),
                "BR" => Some(7),
                "FLc" | "FRc" | "BC" | "LFE2" | "TpFL" | "TpFR" | "TpFC" | "TpC" | "TpBL"
                | "TpBR" | "TpSiL" | "TpSiR" | "TpBC" | "BtFC" | "BtFL" | "BtFR" => None,
                _ => return None,
            };
            if let Some(index) = index {
                if std::mem::replace(&mut seen[index], true) {
                    return None;
                }
            }
            order.push(index);
        }
        if seen.iter().any(|present| !present) {
            return None;
        }
        return Some(PointLayout {
            order,
            rows: Flat7PointRows::FullBed,
        });
    }
    let mut order = Vec::with_capacity(channels.len());
    let mut owned = [false; FLAT7_POINT_CHANNEL_IDENTITIES.len()];
    for channel in channels {
        if let Some(index) = flat7_point_channel_index(&channel.identity) {
            if std::mem::replace(&mut owned[index], true) {
                return None;
            }
            order.push(Some(index));
        } else if flat7_point_leaves_silent(&channel.identity) {
            order.push(None);
        } else {
            return None;
        }
    }
    // The front pair, centre, LFE, and the side pair are required; the rear
    // pair decides whether the presentation keeps three rows.
    // A front pair alone is the 2.0 target: every position folds into it.
    if owned[0] && owned[1] && owned[2..].iter().all(|present| !present) {
        return Some(PointLayout {
            order,
            rows: Flat7PointRows::FrontOnly,
        });
    }
    for required in [0, 1, 2, 3, 4, 5] {
        if !owned[required] {
            return None;
        }
    }
    let rows = if owned[6] && owned[7] {
        Flat7PointRows::FullBed
    } else if !owned[6] && !owned[7] {
        Flat7PointRows::WithoutRearRow
    } else {
        return None;
    };
    Some(PointLayout { order, rows })
}

#[cfg(test)]
mod tests {
    use super::*;
    use openjoc_scene::{Extent3, MetadataUpdate, ZoneConstraint};

    type MetadataMutation = Box<dyn Fn(&mut Vec<MetadataUpdate>)>;

    fn layout(name: &str) -> SpeakerLayout {
        SpeakerLayout::from_preset(SpeakerLayoutPreset::for_name(name).unwrap())
    }

    fn update(object_id: u32, position: Position, start_sample: u64) -> MetadataUpdate {
        MetadataUpdate {
            object_id,
            start_sample,
            ramp_duration: 1536,
            active: true,
            position,
            size: Extent3 {
                width: 0.0,
                depth: 0.0,
                height: 0.0,
            },
            priority: 0.0,
            gain_db: Some(0.0),
            channel_lock: false,
            zones: [ZoneConstraint::Include; 6],
            divergence: 0.0,
            trim_disabled: false,
        }
    }

    fn admitted_updates() -> Vec<MetadataUpdate> {
        let mut updates = vec![update(0, Position::Speaker(SpeakerLabel::RcLfe), 0)];
        for lane in 1..16u32 {
            updates.push(update(
                lane,
                Position::Room(openjoc_scene::Position3 {
                    x: 0.0,
                    y: 0.0,
                    z: 0.0,
                }),
                0,
            ));
        }
        updates
    }

    #[test]
    fn the_admitted_metadata_form_is_one_point_update_per_lane() {
        let (start, positions) = point_positions(&admitted_updates()).expect("admitted form");
        assert_eq!(start, 0);
        assert_eq!(positions.len(), 15);
    }

    #[test]
    fn metadata_outside_the_point_form_is_rejected() {
        let rejected: Vec<(&str, MetadataMutation)> = vec![
            (
                "missing lane",
                Box::new(|u| {
                    u.pop();
                }),
            ),
            (
                "no LFE anchor",
                Box::new(|u| {
                    u[0] = update(
                        0,
                        Position::Room(openjoc_scene::Position3 {
                            x: 0.0,
                            y: 0.0,
                            z: 0.0,
                        }),
                        0,
                    );
                }),
            ),
            (
                "ramp is not 1536",
                Box::new(|u| {
                    u[3].ramp_duration = 2048;
                }),
            ),
            (
                "trimmed gain",
                Box::new(|u| {
                    u[4].gain_db = Some(-3.0);
                }),
            ),
            (
                "divergence",
                Box::new(|u| {
                    u[5].divergence = 0.5;
                }),
            ),
            (
                "channel lock",
                Box::new(|u| {
                    u[6].channel_lock = true;
                }),
            ),
            (
                "object size",
                Box::new(|u| {
                    u[7].size.width = 0.1;
                }),
            ),
            (
                "object order",
                Box::new(|u| {
                    u[8].object_id = 42;
                }),
            ),
            (
                "staggered start",
                Box::new(|u| {
                    u[9].start_sample = 1536;
                }),
            ),
            (
                "inactive lane",
                Box::new(|u| {
                    u[10].active = false;
                }),
            ),
        ];
        for (name, mutate) in rejected {
            let mut updates = admitted_updates();
            mutate(&mut updates);
            assert!(
                point_positions(&updates).is_none(),
                "{name} must not be admitted as the point presentation"
            );
        }
    }

    #[test]
    fn point_heights_are_admitted_without_an_upper_layer() {
        let mut updates = admitted_updates();
        updates[7].position = Position::Room(openjoc_scene::Position3 {
            x: 0.0,
            y: 0.5,
            z: 1.0,
        });
        let (_, positions) = point_positions(&updates).expect("heights are admitted");
        assert_eq!(positions[6].z, 1.0);
    }

    #[test]
    fn the_point_presentation_keeps_three_rows_when_the_rear_pair_exists() {
        assert_eq!(
            point_layout(&layout("7.1")).unwrap(),
            PointLayout {
                order: vec![
                    Some(0),
                    Some(1),
                    Some(2),
                    Some(3),
                    Some(6),
                    Some(7),
                    Some(4),
                    Some(5)
                ],
                rows: Flat7PointRows::FullBed,
            }
        );
        assert_eq!(
            point_layout(&layout("7.1.4")).unwrap().order,
            vec![
                Some(0),
                Some(1),
                Some(2),
                Some(3),
                Some(6),
                Some(7),
                Some(4),
                Some(5),
                None,
                None,
                None,
                None
            ]
        );
        for name in ["7.1.2", "7.1.6", "9.1", "9.1.2", "9.1.4", "9.1.6"] {
            let plan = point_layout(&layout(name)).expect("superset layout is admitted");
            assert_eq!(plan.rows, Flat7PointRows::FullBed, "{name}");
            assert_eq!(
                plan.order.iter().filter(|slot| slot.is_some()).count(),
                8,
                "{name} must map exactly the eight bed identities"
            );
            assert!(
                plan.order[8..].iter().all(Option::is_none),
                "{name} extras must stay silent"
            );
        }
    }

    #[test]
    fn phase_panning_is_opt_in() {
        use std::ffi::OsStr;
        assert!(!super::phase_panning_requested(None));
        assert!(!super::phase_panning_requested(Some(OsStr::new(""))));
        assert!(!super::phase_panning_requested(Some(OsStr::new("bed"))));
        assert!(!super::phase_panning_requested(Some(OsStr::new("PHASE"))));
        assert!(super::phase_panning_requested(Some(OsStr::new("phase"))));
    }

    #[test]
    fn a_front_pair_layout_becomes_a_front_only_presentation() {
        let plan = point_layout(&layout("2.0")).expect("2.0 is admitted");
        assert_eq!(plan.rows, Flat7PointRows::FrontOnly);
        assert_eq!(plan.order, vec![Some(0), Some(1)]);
    }
    #[test]
    fn reduced_beds_fold_the_rear_row_into_the_side_pair() {
        // OpenJOC keeps object rendering for reduced beds; the rear row folds
        // into the side pair instead of a core passthrough.
        for (name, channels) in [("5.1", 6), ("5.1.2", 8), ("5.1.4", 10)] {
            let plan = point_layout(&layout(name)).expect("reduced bed is admitted");
            assert_eq!(plan.rows, Flat7PointRows::WithoutRearRow, "{name}");
            assert_eq!(plan.order.len(), channels, "{name}");
            assert_eq!(
                &plan.order[..6],
                &[Some(0), Some(1), Some(2), Some(3), Some(4), Some(5)],
                "{name} keeps the front row and side pair"
            );
            assert!(
                plan.order[6..].iter().all(Option::is_none),
                "{name} leftovers stay silent"
            );
        }
    }

    #[test]
    fn custom_layout_names_do_not_select_the_22_2_preset_mapping() {
        let layout = SpeakerLayout::from_json_str(
            r#"{"version":1, "name":"22.2", "speakers":[
                {"name":"FL","azimuth":52.5,"elevation":0},
                {"name":"FR","azimuth":-52.5,"elevation":0},
                {"name":"FC","azimuth":0,"elevation":0},
                {"name":"LFE1","azimuth":30,"elevation":-20,"role":"lfe"},
                {"name":"BL","azimuth":122.5,"elevation":0},
                {"name":"BR","azimuth":-122.5,"elevation":0},
                {"name":"LFE2","azimuth":-30,"elevation":-20,"role":"lfe"},
                {"name":"SiL","azimuth":90,"elevation":0},
                {"name":"SiR","azimuth":-90,"elevation":0}
            ]}"#,
        )
        .unwrap();
        // The generic bridge owns both LFEs. The preset-only floor mapping
        // would silently discard the second one.
        assert_eq!(point_layout(&layout), None);
    }

    #[test]
    fn the_22_2_preset_routes_the_presentation_onto_the_floor_speakers() {
        let plan = point_layout(&layout("22.2")).expect("22.2 is admitted");
        assert_eq!(plan.rows, Flat7PointRows::FullBed);
        assert_eq!(plan.order.len(), 24, "22.2 keeps its 24 channel slots");
        // FL, FR, FC, LFE1, BL, BR keep their own slots; the presentation's
        // side pair moves to SiL/SiR and its rear pair to BL/BR.
        assert_eq!(plan.order[0], Some(0));
        assert_eq!(plan.order[1], Some(1));
        assert_eq!(plan.order[2], Some(2));
        assert_eq!(plan.order[3], Some(3));
        assert_eq!(plan.order[4], Some(6), "BL carries the rear row");
        assert_eq!(plan.order[5], Some(7), "BR carries the rear row");
        assert_eq!(plan.order[10], Some(4), "SiL carries the side row");
        assert_eq!(plan.order[11], Some(5), "SiR carries the side row");
        for slot in [6, 7, 8, 9, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23] {
            assert_eq!(
                plan.order[slot], None,
                "slot {slot} stays silent because the stream never addresses it"
            );
        }
    }
}
